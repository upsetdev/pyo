//! Pyo builder: turns Git sources (and folders sent with `pyo deploy`)
//! into images.
//!
//! Runs next to a BuildKit daemon (as a pod pinned to a server) and dials
//! out to the Pyo API: it long-polls for build jobs, resolves
//! the branch to a commit, checks the commit out into a temporary directory,
//! builds it (with the repository's Dockerfile or Containerfile, or
//! zero-config with Railpack), pushes to Pyo's registry, and streams the build output back
//! as the deployment's logs.
//!
//! With `PYO_BUILDKIT_WAKE` (a directory shared with BuildKit's container,
//! see the agent's builder.rs), BuildKit runs only while there are builds:
//! a build wakes it (a `wanted` file there; BuildKit's side marks it `up`)
//! and after `PYO_BUILDKIT_IDLE_SECS` (600) without one it's let go again.

mod git;
mod site;
mod source;
mod upload;

use std::{process::Stdio, time::Duration};

use anyhow::Context;
use pyo_proto::{
    AGENT_VERSION_HEADER, BuildJob, BuildProgress, BuildResult, BuilderHeartbeat, LogLine, now_ms,
};
use reqwest::header::{HeaderMap, HeaderValue};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{Mutex, mpsc},
};
use tracing_subscriber::EnvFilter;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How the builder proves who it is to Pyo.
pub enum Auth {
    /// Its own key, made by the agent in its cluster: every request signed
    /// (pyo-proto `agentauth`).
    Key(String, pyo_proto::agentauth::RequestKey),
    /// Its token, from an agent that gives builders no key (older).
    Token(String),
}

impl Auth {
    /// From `PYO_BUILDER_KEY_ID` and `PYO_BUILDER_KEY`, else `PYO_BUILDER_TOKEN`.
    fn from_env() -> anyhow::Result<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        if let (Some(id), Some(key)) = (var("PYO_BUILDER_KEY_ID"), var("PYO_BUILDER_KEY")) {
            use base64::Engine as _;
            let pkcs8 = base64::engine::general_purpose::STANDARD
                .decode(key.trim())
                .context("PYO_BUILDER_KEY isn't base64")?;
            let key = pyo_proto::agentauth::RequestKey::from_pkcs8(&pkcs8).map_err(anyhow::Error::msg)?;
            return Ok(Self::Key(id, key));
        }
        let token = var("PYO_BUILDER_TOKEN").context("PYO_BUILDER_KEY or PYO_BUILDER_TOKEN is required")?;
        Ok(Self::Token(token))
    }

    /// `req` to `url`, signed over its body (`body`), or with the token.
    pub fn sign(&self, req: reqwest::RequestBuilder, method: &str, url: &str, body: &[u8]) -> reqwest::RequestBuilder {
        self.sign_hashed(req, method, url, &pyo_proto::agentauth::body_sha256(body))
    }

    /// The same for a streamed body, given by its hex SHA-256 (sent in
    /// `x-pyo-sha256` too).
    pub fn sign_hashed(&self, req: reqwest::RequestBuilder, method: &str, url: &str, body_sha256: &str) -> reqwest::RequestBuilder {
        match self {
            Auth::Key(id, key) => {
                let path = reqwest::Url::parse(url)
                    .map(|u| match u.query() {
                        Some(q) => format!("{}?{q}", u.path()),
                        None => u.path().to_owned(),
                    })
                    .unwrap_or_default();
                key.sign_hashed(id, method, &path, body_sha256, now_ms() / 1000)
                    .into_iter()
                    .fold(req, |r, (k, v)| r.header(k, v))
            }
            Auth::Token(t) => req.bearer_auth(t),
        }
    }
}

struct Builder {
    http: reqwest::Client,
    auth: Auth,
    /// Its login at Pyo's registry door (username `pyo-builder`), when it
    /// pushes there; empty for a cluster's own registry.
    token: String,
    base: String,
    buildkit: String,
    buildctl: String,
    busy: Mutex<Option<String>>,
    /// Starting BuildKit on demand: where, and when it was last used.
    wake: Option<std::path::PathBuf>,
    last_used: Mutex<tokio::time::Instant>,
    idle: Duration,
    /// Its key to the cluster's store for static sites' files
    /// (`PYO_SITE_STORE_KEY_ID`, `PYO_SITE_STORE_SECRET`), from its agent.
    site_store: Option<pyo_proto::s3::Key>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "pyo_builder=info".into()),
        )
        .init();
    let url = std::env::var("PYO_API_URL").context("PYO_API_URL is required")?;
    let auth = Auth::from_env()?;
    let token = std::env::var("PYO_BUILDER_TOKEN").unwrap_or_default();
    let mut headers = HeaderMap::new();
    headers.insert(AGENT_VERSION_HEADER, HeaderValue::from_static(VERSION));
    let builder = std::sync::Arc::new(Builder {
        http: reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .build()?,
        auth,
        token,
        site_store: match (
            std::env::var("PYO_SITE_STORE_KEY_ID"),
            std::env::var("PYO_SITE_STORE_SECRET"),
        ) {
            (Ok(id), Ok(secret)) if !id.is_empty() && !secret.is_empty() => {
                Some(pyo_proto::s3::Key { id, secret })
            }
            _ => None,
        },
        base: format!("{}/api/builder/v1", url.trim_end_matches('/')),
        buildkit: std::env::var("BUILDKIT_HOST")
            .unwrap_or_else(|_| "unix:///run/buildkit/buildkitd.sock".into()),
        buildctl: std::env::var("BUILDCTL").unwrap_or_else(|_| "buildctl".into()),
        busy: Mutex::new(None),
        wake: std::env::var_os("PYO_BUILDKIT_WAKE")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from),
        last_used: Mutex::new(tokio::time::Instant::now()),
        idle: Duration::from_secs(
            std::env::var("PYO_BUILDKIT_IDLE_SECS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(600),
        ),
    });
    tracing::info!(version = VERSION, api = %url, on_demand = builder.wake.is_some(), "pyo builder starting");

    tokio::spawn(heartbeat_loop(builder.clone()));
    if builder.wake.is_some() {
        tokio::spawn(idle_loop(builder.clone()));
    }
    let mut backoff = Duration::from_secs(1);
    // Shutting down (a new version is replacing this pod, or the VM stops):
    // take no new jobs. BuildKit beside us is stopping too.
    let stopping = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let stopping = stopping.clone();
        tokio::spawn(async move {
            if let Ok(mut term) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                term.recv().await;
                tracing::info!("stopping: no new builds");
                stopping.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
    }
    loop {
        if stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        // Only take a job when BuildKit answers (it can start after us),
        // or is asleep until a build wakes it.
        if !builder.buildkit_ok().await {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        match builder.next_job().await {
            Ok(Some(job)) => {
                backoff = Duration::from_secs(1);
                *builder.busy.lock().await = Some(job.id.clone());
                let result = builder.build(&job).await.unwrap_or_else(|e| BuildResult {
                    ok: false,
                    message: Some(format!("{e:#}")),
                    ..Default::default()
                });
                *builder.busy.lock().await = None;
                if let Err(e) = builder
                    .post(&format!("/jobs/{}/result", job.id), &result)
                    .await
                {
                    tracing::warn!(job = %job.id, error = %e, "couldn't report the build result");
                }
            }
            Ok(None) => backoff = Duration::from_secs(1),
            Err(e) => {
                tracing::warn!(error = %e, retry_in = ?backoff, "couldn't reach the Pyo API");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

async fn heartbeat_loop(b: std::sync::Arc<Builder>) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    loop {
        tick.tick().await;
        let buildkit = b.buildkit_ok().await;
        let hb = BuilderHeartbeat {
            version: VERSION.into(),
            buildkit,
            cpus: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(1),
            memory_gi: memory_gi(),
            busy_with: b.busy.lock().await.clone(),
            hostname: std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_owned())
                .filter(|h| !h.is_empty()),
        };
        if let Err(e) = b.post("/heartbeat", &hb).await {
            tracing::warn!(error = %e, "heartbeat not accepted");
        }
    }
}

/// Lets BuildKit go after a while without builds. Under the busy lock, so
/// a build can't start in between; held a little longer, so BuildKit's
/// side has seen it (and taken `up` away) before the next build wakes it.
async fn idle_loop(b: std::sync::Arc<Builder>) {
    let Some(dir) = b.wake.clone() else { return };
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    loop {
        tick.tick().await;
        let busy = b.busy.lock().await;
        if busy.is_none()
            && dir.join("wanted").exists()
            && b.last_used.lock().await.elapsed() >= b.idle
        {
            match std::fs::remove_file(dir.join("wanted")) {
                Ok(()) => {
                    tracing::info!(idle = ?b.idle, "no builds for a while: stopping BuildKit");
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                Err(e) => tracing::warn!(error = %e, "couldn't stop BuildKit"),
            }
        }
        drop(busy);
    }
}

fn memory_gi() -> f64 {
    let kb = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| {
            m.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    (kb / 1048576.0 * 10.0).round() / 10.0
}

fn line(level: &str, source: &str, message: &str) -> LogLine {
    LogLine {
        at: now_ms(),
        level: level.into(),
        source: source.into(),
        message: message.chars().take(4000).collect(),
    }
}

/// A build that failed before it ran, and why.
fn fail(commit: &str, message: String) -> anyhow::Result<BuildResult> {
    Ok(BuildResult {
        ok: false,
        commit: commit.to_owned(),
        message: Some(message),
        ..Default::default()
    })
}

impl Builder {
    /// Does BuildKit answer? (`buildctl debug workers`, with a timeout.)
    async fn buildkit_ready(&self) -> bool {
        let check = Command::new(&self.buildctl)
            .args(["--addr", &self.buildkit, "debug", "workers"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status();
        matches!(tokio::time::timeout(Duration::from_secs(10), check).await, Ok(Ok(st)) if st.success())
    }

    /// Fine to take builds: BuildKit answers, or it's started on demand and
    /// isn't wanted right now (asleep), or a build is waking it.
    async fn buildkit_ok(&self) -> bool {
        if let Some(dir) = &self.wake
            && (!dir.join("wanted").exists() || self.busy.lock().await.is_some())
        {
            return true;
        }
        self.buildkit_ready().await
    }

    /// Wake BuildKit for a build. True if it was asleep (it's starting).
    async fn wake_buildkit(&self) -> anyhow::Result<bool> {
        let Some(dir) = &self.wake else {
            return Ok(false);
        };
        *self.last_used.lock().await = tokio::time::Instant::now();
        let wanted = dir.join("wanted");
        let asleep = !wanted.exists() || !dir.join("up").exists();
        if !wanted.exists() {
            std::fs::write(&wanted, b"")
                .with_context(|| format!("couldn't start BuildKit ({})", wanted.display()))?;
        }
        Ok(asleep)
    }

    /// Wait for BuildKit to answer: started (`up`) and ready, for up to 2 minutes.
    async fn wait_buildkit(&self) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            let up = self.wake.as_ref().is_none_or(|d| d.join("up").exists());
            if up && self.buildkit_ready().await {
                return true;
            }
            if tokio::time::Instant::now() > deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn post<T: serde::Serialize + ?Sized>(&self, path: &str, body: &T) -> anyhow::Result<()> {
        let url = format!("{}{path}", self.base);
        let bytes = serde_json::to_vec(body)?;
        let req = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(20))
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        let res = self.auth.sign(req, "POST", &url, &bytes).body(bytes).send().await?;
        if !res.status().is_success() {
            anyhow::bail!("{}: {}", res.status(), res.text().await.unwrap_or_default());
        }
        Ok(())
    }

    async fn next_job(&self) -> anyhow::Result<Option<BuildJob>> {
        let url = format!("{}/jobs?wait=25", self.base);
        let req = self.http.get(&url).timeout(Duration::from_secs(40));
        let res = self.auth.sign(req, "GET", &url, b"").send().await?;
        if !res.status().is_success() {
            anyhow::bail!("{}: {}", res.status(), res.text().await.unwrap_or_default());
        }
        Ok(res.json().await?)
    }

    async fn progress(&self, job: &str, p: BuildProgress) {
        if let Err(e) = self.post(&format!("/jobs/{job}/progress"), &p).await {
            tracing::warn!(%job, error = %e, "progress not delivered");
        }
    }

    async fn build(&self, job: &BuildJob) -> anyhow::Result<BuildResult> {
        tracing::info!(job = %job.id, repo = %job.repo_url, branch = %job.branch, "build");
        // BuildKit starts while the code is checked out.
        if self.wake_buildkit().await? {
            self.progress(
                &job.id,
                BuildProgress {
                    stage: "building".into(),
                    logs: vec![line("info", "builder", "Starting the builder…")],
                    ..Default::default()
                },
            )
            .await;
        }
        let result = self.build_inner(job).await;
        *self.last_used.lock().await = tokio::time::Instant::now();
        result
    }

    /// A folder sent with `pyo deploy`: fetched from Pyo into `dir`,
    /// checked, then Pyo is told it can let it go.
    async fn fetch_upload(
        &self,
        job: &BuildJob,
        up: &pyo_proto::SourceUpload,
        root: &std::path::Path,
        dir: &std::path::Path,
    ) -> anyhow::Result<u64> {
        use futures::StreamExt;
        use sha2::Digest;
        use tokio::io::AsyncWriteExt;
        let url = format!("{}/jobs/{}/source", self.base, job.id);
        let req = self.http.get(&url).timeout(Duration::from_secs(1800));
        let res = self.auth.sign(req, "GET", &url, b"").send().await?;
        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            let why = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| status.to_string());
            anyhow::bail!(why);
        }
        let path = root.join("source.tar.gz");
        let mut file = tokio::fs::File::create(&path).await?;
        let mut hash = sha2::Sha256::new();
        let mut got = 0u64;
        let mut body = res.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.context("the download broke off")?;
            got += chunk.len() as u64;
            if got > up.size {
                anyhow::bail!("it's bigger than it should be");
            }
            hash.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        drop(file);
        if got != up.size || hex::encode(hash.finalize()) != up.sha256 {
            anyhow::bail!("it isn't what was uploaded");
        }
        // Pyo deletes its copy now; a failure here only leaves it to expire.
        let req = self.http.delete(&url).timeout(Duration::from_secs(20));
        if let Err(e) = self.auth.sign(req, "DELETE", &url, b"").send().await {
            tracing::warn!(job = %job.id, error = %e, "couldn't tell Pyo the upload arrived");
        }
        let (path2, dir2) = (path.clone(), dir.to_owned());
        let files = tokio::task::spawn_blocking(move || upload::extract(&path2, &dir2)).await??;
        let _ = std::fs::remove_file(&path);
        Ok(files)
    }

    async fn build_inner(&self, job: &BuildJob) -> anyhow::Result<BuildResult> {
        if let Some(up) = &job.source_upload {
            return self.build_upload(job, up).await;
        }
        let commit = if job.commit.is_empty() {
            match git::resolve(&job.repo_url, &job.branch).await {
                Ok(c) => c,
                Err(e) => {
                    return Ok(BuildResult {
                        ok: false,
                        message: Some(format!("{e:#}")),
                        ..Default::default()
                    });
                }
            }
        } else {
            job.commit.clone()
        };
        let short = &commit[..commit.len().min(12)];
        self.progress(
            &job.id,
            BuildProgress {
                stage: "building".into(),
                commit: Some(commit.clone()),
                logs: vec![line(
                    "info",
                    "builder",
                    &format!("Building {}@{} ({})", job.repo_url, short, job.branch),
                )],
                ..Default::default()
            },
        )
        .await;

        // A temporary checkout, deleted when `ws` drops at the end of the build.
        let ws = source::Workspace::new(&job.id)?;
        if let Err(e) = source::checkout(
            &job.repo_url,
            &job.branch,
            &commit,
            &job.build_context,
            &ws.src(),
            job.clone_token
                .as_deref()
                .map(|t| (job.clone_username.as_deref().unwrap_or("x-access-token"), t)),
        )
        .await
        {
            return fail(&commit, format!("Couldn't get the code: {e:#}"));
        }
        let short = short.to_owned();
        self.build_source(job, &ws, commit, short).await
    }

    /// A folder sent with `pyo deploy`: fetched, then built like a checkout.
    async fn build_upload(
        &self,
        job: &BuildJob,
        up: &pyo_proto::SourceUpload,
    ) -> anyhow::Result<BuildResult> {
        tracing::info!(job = %job.id, upload = %up.id, size = up.size, "build of an uploaded folder");
        self.progress(
            &job.id,
            BuildProgress {
                stage: "building".into(),
                logs: vec![line(
                    "info",
                    "builder",
                    &format!(
                        "Getting the uploaded folder ({:.1} MB)",
                        up.size as f64 / 1_000_000.0
                    ),
                )],
                ..Default::default()
            },
        )
        .await;
        let ws = source::Workspace::new(&job.id)?;
        match self.fetch_upload(job, up, &ws.root, &ws.src()).await {
            Ok(files) => {
                self.progress(
                    &job.id,
                    BuildProgress {
                        logs: vec![line(
                            "info",
                            "builder",
                            &format!("Building the uploaded folder ({files} files)"),
                        )],
                        ..Default::default()
                    },
                )
                .await
            }
            Err(e) => return fail("", format!("Couldn't get the uploaded folder: {e:#}")),
        }
        let short = up.sha256.chars().take(12).collect();
        self.build_source(job, &ws, String::new(), short).await
    }

    /// Build what's in the workspace (`commit` empty for an upload; `short`
    /// tags the image).
    async fn build_source(
        &self,
        job: &BuildJob,
        ws: &source::Workspace,
        commit: String,
        short: String,
    ) -> anyhow::Result<BuildResult> {
        let short = short.as_str();
        let app_dir = match source::inside(&ws.src(), &job.build_context) {
            Ok(d) if d.is_dir() => d,
            Ok(_) => {
                let message = if job.source_upload.is_some() {
                    format!(
                        "The folder has no {} directory. Check the build context.",
                        job.build_context
                    )
                } else {
                    format!(
                        "The repository has no {} directory at this commit. Check the build context.",
                        job.build_context
                    )
                };
                return fail(&commit, message);
            }
            Err(e) => return fail(&commit, format!("{e:#}")),
        };
        // The path in the settings, or by default a Dockerfile, else a Containerfile.
        let build_file = match source::build_file(&app_dir, &job.dockerfile_path) {
            Ok(f) => f,
            Err(e) => return fail(&commit, format!("{e:#}")),
        };
        let default_dockerfile = source::default_path(&job.dockerfile_path);

        if !self.wait_buildkit().await {
            return fail(
                &commit,
                "The builder's BuildKit didn't start within 2 minutes. Try the build again.".into(),
            );
        }
        let tag = format!("{}:{short}", job.push_repository);
        let meta = ws.root.join("metadata.json");
        let mut cmd = Command::new(&self.buildctl);
        cmd.args(["--addr", &self.buildkit, "build", "--progress", "plain"])
            .arg("--local")
            .arg(format!("context={}", app_dir.display()));
        let detected: String;
        let mut static_site = false;
        if let Some(dockerfile) = build_file {
            // The repository says how to build it.
            let name = dockerfile
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Dockerfile".into());
            detected = if name == "Containerfile" {
                "Containerfile"
            } else {
                "Dockerfile"
            }
            .into();
            let shown = dockerfile
                .strip_prefix(&app_dir)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| name.clone());
            cmd.args(["--frontend", "dockerfile.v0"])
                .arg("--local")
                .arg(format!(
                    "dockerfile={}",
                    dockerfile.parent().unwrap_or(&app_dir).display()
                ))
                .args(["--opt", &format!("filename={name}")]);
            for a in &job.build_args {
                cmd.args(["--opt", &format!("build-arg:{}={}", a.key, a.value)]);
            }
            self.progress(
                &job.id,
                BuildProgress {
                    logs: vec![line(
                        "info",
                        "builder",
                        &format!("Using the {detected} at {shown}"),
                    )],
                    ..Default::default()
                },
            )
            .await;
        } else if default_dockerfile {
            // Zero config: Railpack reads the code and plans the build,
            // following links, so none may lead outside the repository.
            match source::remove_outside_links(&ws.src(), &app_dir) {
                Ok(removed) if !removed.is_empty() => {
                    let list = removed
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.progress(
                        &job.id,
                        BuildProgress {
                            logs: vec![line(
                                "warn",
                                "builder",
                                &format!(
                                    "Left out symbolic links to outside the repository: {list}"
                                ),
                            )],
                            ..Default::default()
                        },
                    )
                    .await;
                }
                Ok(_) => {}
                Err(e) => {
                    return fail(
                        &commit,
                        format!("Couldn't check the repository's links: {e:#}"),
                    );
                }
            }
            let plan = ws.plan().join("railpack-plan.json");
            let info = ws.plan().join("railpack-info.json");
            let mut prep = Command::new("railpack");
            prep.arg("prepare")
                .arg(&app_dir)
                .arg("--plan-out")
                .arg(&plan)
                .arg("--info-out")
                .arg(&info);
            // A static site generator whose start script is its development
            // server: its build's output, served as static files instead.
            let keys: Vec<String> = job.build_args.iter().map(|a| a.key.clone()).collect();
            let site = source::static_site(&app_dir, &keys);
            let settings = railpack_settings(&job.build_args, site.as_ref());
            if let Some(site) = &site {
                if let Err(e) = source::write_staticfile(&app_dir, site) {
                    tracing::warn!(error = %e, "couldn't turn off the index.html fallback");
                }
                self.progress(
                    &job.id,
                    BuildProgress {
                        logs: vec![line("info", "builder", &source::static_site_note(site))],
                        ..Default::default()
                    },
                )
                .await;
            }
            prep.args(prepare_env_args(&settings));
            let out = match tokio::time::timeout(
                Duration::from_secs(300),
                prep.stdin(Stdio::null()).output(),
            )
            .await
            {
                Ok(Ok(o)) => o,
                Ok(Err(e)) => return fail(&commit, format!("Couldn't run railpack: {e}")),
                Err(_) => {
                    return fail(
                        &commit,
                        "Detecting how to build the service took longer than 5 minutes.".into(),
                    );
                }
            };
            let printed: Vec<LogLine> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .chain(String::from_utf8_lossy(&out.stderr).lines())
                .filter(|l| !l.trim().is_empty())
                .map(|l| line("info", "railpack", l))
                .collect();
            self.progress(
                &job.id,
                BuildProgress {
                    logs: printed,
                    ..Default::default()
                },
            )
            .await;
            let info_json: serde_json::Value = std::fs::read_to_string(&info)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            if !out.status.success() || !plan.is_file() {
                return fail(
                    &commit,
                    "Pyo couldn't tell how to build this repository: there's no Dockerfile, and Railpack didn't recognize the language. Add a Dockerfile, or check the build context.".into(),
                );
            }
            detected = source::label(&info_json, &app_dir).unwrap_or_else(|| "Railpack".into());
            static_site = source::is_static(&info_json);
            // Its files go to the cluster's store: Pyo starts it meanwhile.
            if static_site && job.upload_site && job.site_on_cluster {
                self.progress(
                    &job.id,
                    BuildProgress {
                        static_site: true,
                        ..Default::default()
                    },
                )
                .await;
            }
            self.progress(
                &job.id,
                BuildProgress {
                    logs: vec![line(
                        "info",
                        "builder",
                        &format!("No Dockerfile. Building it as {detected} with Railpack"),
                    )],
                    ..Default::default()
                },
            )
            .await;
            let cache_key = job
                .push_repository
                .rsplit('/')
                .next()
                .unwrap_or("app")
                .to_owned();
            cmd.args([
                "--frontend",
                "gateway.v0",
                "--opt",
                &format!("source={}", source::railpack_frontend()),
            ])
            .arg("--local")
            .arg(format!("dockerfile={}", ws.plan().display()))
            .args([
                "--opt",
                "filename=railpack-plan.json",
                "--opt",
                &format!("build-arg:cache-key={cache_key}"),
            ]);
            // Build-time variables reach the plan as secrets.
            cmd.args(buildctl_secret_args(&settings));
            for (k, v) in &settings {
                cmd.env(k, v);
            }
        } else {
            return fail(
                &commit,
                format!(
                    "There's no Dockerfile at {}. Fix the path in the service's settings, or clear it to let Pyo detect how to build the service.",
                    job.dockerfile_path
                ),
            );
        }
        // A static build that may be served as static files: its image is
        // also exported to a folder, to upload what it serves (site.rs).
        // The image is pushed either way, so it can run as a service.
        let export = (static_site && job.upload_site).then(|| ws.root.join("site-export"));
        if let Some(dir) = &export {
            cmd.arg("--output")
                .arg(format!("type=local,dest={}", dir.display()));
        }
        cmd.args([
            "--output",
            &format!("type=image,name={tag},push=true,registry.insecure=true"),
        ])
        .arg("--metadata-file")
        .arg(&meta);
        // Pushed through Pyo's registry door, logged in as this builder.
        let docker = ws.root.join("docker");
        std::fs::create_dir_all(&docker)?;
        std::fs::write(
            docker.join("config.json"),
            docker_config(&job.registry_host, &self.token),
        )?;
        cmd.env("DOCKER_CONFIG", &docker);
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("couldn't start buildctl")?;

        // Merge stdout and stderr, forward in batches.
        let (tx, mut rx) = mpsc::channel::<String>(1024);
        for pipe in [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    if tx.send(l).await.is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(job.timeout_seconds.max(60));
        let mut batch: Vec<LogLine> = vec![];
        let mut pushing = false;
        let mut tail: Vec<String> = vec![];
        let mut flush = tokio::time::interval(Duration::from_millis(1000));
        loop {
            tokio::select! {
                l = rx.recv() => match l {
                    Some(l) => {
                        let plain = pyo_proto::ansi::strip(&l);
                        let level = if plain.contains("ERROR") || plain.starts_with("error:") { "error" } else { "info" };
                        if !pushing && (l.contains("pushing layers") || l.contains("exporting to image") || l.contains("pushing manifest")) {
                            pushing = true;
                            self.progress(&job.id, BuildProgress { stage: "pushing".into(), logs: std::mem::take(&mut batch), ..Default::default() }).await;
                        }
                        // For the failure's reason: words only.
                        tail.push(plain.into_owned());
                        if tail.len() > 30 { tail.remove(0); }
                        batch.push(line(level, "build", &l));
                        if batch.len() >= 200 {
                            self.progress(&job.id, BuildProgress { logs: std::mem::take(&mut batch), ..Default::default() }).await;
                        }
                    }
                    None => break,
                },
                _ = flush.tick() => {
                    if !batch.is_empty() {
                        self.progress(&job.id, BuildProgress { logs: std::mem::take(&mut batch), ..Default::default() }).await;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let _ = child.kill().await;
                    return Ok(BuildResult { ok: false, commit, message: Some(format!("The build took longer than {} minutes.", job.timeout_seconds / 60)), ..Default::default() });
                }
            }
        }
        if !batch.is_empty() {
            self.progress(
                &job.id,
                BuildProgress {
                    logs: batch,
                    ..Default::default()
                },
            )
            .await;
        }
        let status = child.wait().await?;
        if !status.success() {
            // Killed for memory: a step, or BuildKit itself (the build's
            // connection to it drops). BuildKit's own words don't say so.
            if let Some(why) = out_of_memory(&tail, &std::env::var("PYO_BUILDKIT_MEMORY_LIMIT").unwrap_or_default()) {
                return Ok(BuildResult { ok: false, commit, message: Some(why), ..Default::default() });
            }
            // BuildKit's last error line says why (missing Dockerfile, failed RUN, …).
            let why = tail
                .iter()
                .rev()
                .find(|l| l.contains("ERROR") || l.contains("error:"))
                .cloned()
                .unwrap_or_else(|| "The build failed.".into());
            return Ok(BuildResult {
                ok: false,
                commit,
                message: Some(explain(why.trim_start_matches("error: "))),
                ..Default::default()
            });
        }
        let meta_json = std::fs::read_to_string(&meta)
            .ok()
            .and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok())
            .unwrap_or_default();
        let digest = meta_json["containerimage.digest"]
            .as_str()
            .map(str::to_owned);
        let exposed_ports = match meta_json["containerimage.config.digest"].as_str() {
            Some(cfg) => {
                exposed_ports(&job.registry_host, &self.token, &job.push_repository, cfg).await
            }
            None => vec![],
        };
        let site = match (&export, &digest) {
            (Some(dir), Some(_)) => self.upload_site(job, dir).await,
            _ => None,
        };
        Ok(BuildResult {
            site,
            ok: digest.is_some(),
            commit: commit.clone(),
            digest,
            tag: Some(short.to_owned()),
            message: None,
            exposed_ports,
            detected: Some(detected),
            static_site,
        })
    }
}

impl Builder {
    /// Uploads a static build's output to be served as static files. None
    /// (said in the build log) when it can't be: then it runs as a service
    /// from its image.
    async fn upload_site(
        &self,
        build: &BuildJob,
        export: &std::path::Path,
    ) -> Option<pyo_proto::site::SiteUpload> {
        let job = build.id.as_str();
        let found = {
            let export = export.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let (root, fallback) = site::served_root(&export)?;
                site::manifest(&root, fallback)
            })
            .await
        };
        let (mut m, on_disk, warnings) = match found {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => {
                self.log(
                    job,
                    "warn",
                    &format!(
                        "Running it as a service: Pyo couldn't find the files it serves ({e:#})."
                    ),
                )
                .await;
                return None;
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn't read the output folder");
                return None;
            }
        };
        for w in warnings {
            self.log(job, "warn", &w).await;
        }
        let bytes: u64 = m.files.iter().map(|f| f.size).sum();
        self.log(
            job,
            "info",
            &format!(
                "Uploading the site: {} files, {}",
                m.files.len(),
                size_label(bytes)
            ),
        )
        .await;
        // Into the cluster's own store, where Pyo has none of its own.
        let uploaded = if build.site_on_cluster {
            match &self.site_store {
                Some(key) => {
                    m.on_cluster = true;
                    // Pyo Storage once Pyo says the cluster has it, else
                    // the old store beside pyo-static. The same key opens both.
                    let store = site::Store {
                        http: &self.http,
                        base: if build.site_storage {
                            pyo_proto::system::storage_url()
                        } else {
                            pyo_proto::system::static_store_url()
                        },
                        key,
                    };
                    site::upload_to_store(&self.http, &self.auth, &self.base, job, &build.deployment_id, &store, &m, &on_disk).await
                }
                None => Err(anyhow::anyhow!(
                    "this builder has no key to its cluster's store. Its agent may be older than Pyo"
                )),
            }
        } else {
            site::upload(&self.http, &self.auth, &self.base, job, &m, &on_disk).await
        };
        match uploaded {
            Ok(()) => Some(pyo_proto::site::SiteUpload {
                files: m.files.len() as u64,
                bytes,
                index_fallback: m.index_fallback,
            }),
            Err(e) => {
                self.log(
                    job,
                    "warn",
                    &format!(
                        "Running it as a service: the site's files couldn't be uploaded ({e:#})."
                    ),
                )
                .await;
                None
            }
        }
    }

    async fn log(&self, job: &str, level: &str, message: &str) {
        self.progress(
            job,
            BuildProgress {
                logs: vec![line(level, "builder", message)],
                ..Default::default()
            },
        )
        .await;
    }
}

/// "12 KiB", "3.4 MiB".
fn size_label(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MiB", bytes as f64 / 1024.0 / 1024.0)
    }
}

/// BuildKit's client login (`$DOCKER_CONFIG/config.json`) for the door.
/// What a Railpack build is given: the build arguments, and Pyo's own
/// settings for Railpack. Railpack's plan reads every setting given to
/// `prepare` as a build secret, so each one goes to `prepare`
/// ([`prepare_env_args`]) and to the build ([`buildctl_secret_args`]).
fn railpack_settings(
    build_args: &[pyo_proto::EnvVar],
    site: Option<&source::StaticSite>,
) -> Vec<(String, String)> {
    let mut settings: Vec<(String, String)> = build_args
        .iter()
        .map(|a| (a.key.clone(), a.value.clone()))
        .collect();
    if let Some(site) = site {
        let (k, v) = site.railpack_setting();
        settings.push((k.to_owned(), v));
    }
    settings
}

/// `railpack prepare`'s `--env` arguments for the settings.
fn prepare_env_args(settings: &[(String, String)]) -> Vec<String> {
    settings
        .iter()
        .flat_map(|(k, v)| ["--env".to_owned(), format!("{k}={v}")])
        .collect()
}

/// `buildctl`'s `--secret` arguments for the settings, each read from the
/// environment variable of the same name.
fn buildctl_secret_args(settings: &[(String, String)]) -> Vec<String> {
    settings
        .iter()
        .flat_map(|(k, _)| ["--secret".to_owned(), format!("id={k},env={k}")])
        .collect()
}

fn docker_config(registry: &str, token: &str) -> String {
    use base64::Engine;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("pyo-builder:{token}"));
    serde_json::json!({ "auths": { registry: { "auth": auth } } }).to_string()
}

/// EXPOSE'd ports, from the image config blob in the registry we pushed to.
async fn exposed_ports(
    registry: &str,
    token: &str,
    repository: &str,
    config_digest: &str,
) -> Vec<u16> {
    let path = repository
        .strip_prefix(registry)
        .unwrap_or(repository)
        .trim_start_matches('/');
    let url = format!("http://{registry}/v2/{path}/blobs/{config_digest}");
    let Ok(res) = reqwest::Client::new()
        .get(&url)
        .basic_auth("pyo-builder", Some(token))
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        return vec![];
    };
    let Ok(cfg) = res.json::<serde_json::Value>().await else {
        return vec![];
    };
    let mut ports: Vec<u16> = cfg["config"]["ExposedPorts"]
        .as_object()
        .map(|o| {
            o.keys()
                .filter(|k| k.ends_with("/tcp") || !k.contains('/'))
                .filter_map(|k| k.split('/').next()?.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    ports.sort_unstable();
    ports
}

/// BuildKit's errors in plain words, for the ones people hit most.
fn explain(why: &str) -> String {
    // COPY/ADD of a path that isn't in the repository at this commit.
    if why.contains("failed to calculate checksum")
        && let Some(path) = why
            .rsplit_once("\": not found")
            .and_then(|(head, _)| head.rsplit_once('"'))
            .map(|(_, p)| p)
    {
        return format!(
            "The Dockerfile copies {path}, but the repository doesn't have it at this commit. Commit it, or check that .gitignore doesn't leave it out."
        );
    }
    if why.contains("failed to read dockerfile") || why.contains("Dockerfile: no such file") {
        return "There's no Dockerfile at the path set in the service's settings. Check the Dockerfile path and build context.".into();
    }
    why.to_owned()
}

#[cfg(test)]
mod login_tests {
    #[test]
    fn docker_config_logs_in_at_the_door() {
        let v: serde_json::Value =
            serde_json::from_str(&super::docker_config("100.64.0.1:5005", "abc")).unwrap();
        assert_eq!(
            v["auths"]["100.64.0.1:5005"]["auth"],
            "cHlvLWJ1aWxkZXI6YWJj"
        );
    }
}

/// Why a build stopped, when it ran out of memory: a step killed (exit
/// code 137), or BuildKit itself killed, which drops the build's
/// connection to it. `limit` is BuildKit's memory limit ("1843Mi"), when
/// it has one.
fn out_of_memory(tail: &[String], limit: &str) -> Option<String> {
    const KILLED: &[&str] = &["exit code: 137", "signal: killed", "OOMKilled"];
    const BUILDKIT_GONE: &[&str] = &[
        "error reading from server: EOF",
        "transport is closing",
        "closing transport",
        "connection reset by peer",
        "buildkitd.sock: connect: connection refused",
    ];
    let has = |words: &[&str]| tail.iter().any(|l| words.iter().any(|w| l.contains(w)));
    if !has(KILLED) && !has(BUILDKIT_GONE) {
        return None;
    }
    let at = match memory(limit) {
        Some(m) => format!(" BuildKit can use up to {m} on this server."),
        None => String::new(),
    };
    Some(format!(
        "The build ran out of memory.{at} Build on a server with more memory, or make the build use less (for Rust, fewer jobs: cargo build -j 1)."
    ))
}

/// A Kubernetes memory quantity in words: "1843Mi" is "1.8 GiB".
fn memory(q: &str) -> Option<String> {
    let q = q.trim();
    let (n, unit) = q.find(|c: char| !c.is_ascii_digit()).map_or((q, ""), |i| q.split_at(i));
    let n: f64 = n.parse().ok()?;
    let mib = match unit {
        "Mi" => n,
        "Gi" => n * 1024.0,
        "Ki" => n / 1024.0,
        "" => n / 1_048_576.0,
        _ => return None,
    };
    (mib >= 1.0).then(|| {
        if mib >= 1024.0 {
            let g = format!("{:.1}", mib / 1024.0);
            format!("{} GiB", g.trim_end_matches(".0"))
        } else {
            format!("{} MiB", mib.round())
        }
    })
}

#[cfg(test)]
mod out_of_memory_tests {
    use super::*;

    fn lines(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_step_killed_for_memory_says_so_with_the_limit() {
        let t = lines(&[
            "#27 55.15    Compiling tokio v1.54.1",
            "ERROR: process \"/bin/sh -c cargo build --release\" did not complete successfully: exit code: 137",
        ]);
        let why = out_of_memory(&t, "1843Mi").unwrap();
        assert!(why.starts_with("The build ran out of memory. BuildKit can use up to 1.8 GiB on this server."), "{why}");
        // No limit known: still says what happened.
        assert!(out_of_memory(&t, "").unwrap().starts_with("The build ran out of memory. Build on"));
    }

    #[test]
    fn buildkit_killed_mid_build_says_so() {
        let t = lines(&["error: failed to receive status: rpc error: code = Unavailable desc = error reading from server: EOF"]);
        assert!(out_of_memory(&t, "2Gi").unwrap().contains("up to 2 GiB"));
    }

    #[test]
    fn other_failures_keep_buildkits_reason() {
        let t = lines(&["ERROR: process \"/bin/sh -c npm ci\" did not complete successfully: exit code: 1"]);
        assert_eq!(out_of_memory(&t, "2Gi"), None);
    }

    #[test]
    fn memory_in_words() {
        assert_eq!(memory("1843Mi").as_deref(), Some("1.8 GiB"));
        assert_eq!(memory("512Mi").as_deref(), Some("512 MiB"));
        assert_eq!(memory("4Gi").as_deref(), Some("4 GiB"));
        assert_eq!(memory(""), None);
    }
}

#[cfg(test)]
mod explain_tests {
    #[test]
    fn explains_missing_copy_source() {
        let raw = r#"failed to solve: failed to compute cache key: failed to calculate checksum of ref x9kr::pfwk: "/data": not found"#;
        assert!(super::explain(raw).starts_with("The Dockerfile copies /data,"));
        assert_eq!(super::explain("something else"), "something else");
    }
}

#[cfg(test)]
mod railpack_tests {
    use super::*;

    fn secret_ids(args: &[String]) -> Vec<String> {
        args.windows(2)
            .filter(|w| w[0] == "--secret")
            .map(|w| {
                let id = w[1].split(',').next().unwrap();
                id.strip_prefix("id=").unwrap().to_owned()
            })
            .collect()
    }

    /// Every secret Railpack's plan reads is given to the build: what
    /// `railpack prepare` plans from the settings, with Railpack itself
    /// when it's on the PATH (CI installs the builder's version), else
    /// Railpack's rule that each `--env` is a secret of the plan.
    #[test]
    fn the_build_gets_every_secret_the_plan_reads() {
        let dir = std::env::temp_dir().join(format!("pyo-rp-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"scripts":{"build":"eleventy","start":"eleventy --serve"},"devDependencies":{"@11ty/eleventy":"3"}}"#,
        )
        .unwrap();
        let railpack = std::process::Command::new("railpack")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            railpack || std::env::var_os("CI").is_none(),
            "CI runs this with railpack on the PATH"
        );
        for args in [
            vec![],
            vec![pyo_proto::EnvVar {
                key: "SITE_URL".into(),
                value: "https://example.com".into(),
            }],
        ] {
            let keys: Vec<String> = args.iter().map(|a| a.key.clone()).collect();
            let site = source::static_site(&dir, &keys);
            assert!(site.is_some());
            let settings = railpack_settings(&args, site.as_ref());
            let env = prepare_env_args(&settings);
            let planned: Vec<String> = if railpack {
                let plan = dir.join("plan.json");
                let out = std::process::Command::new("railpack")
                    .arg("prepare")
                    .arg(&dir)
                    .arg("--plan-out")
                    .arg(&plan)
                    .args(&env)
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{out:?}");
                let plan: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&plan).unwrap()).unwrap();
                plan["secrets"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap().to_owned())
                    .collect()
            } else {
                env.windows(2)
                    .filter(|w| w[0] == "--env")
                    .map(|w| w[1].split('=').next().unwrap().to_owned())
                    .collect()
            };
            assert!(planned.contains(&"RAILPACK_SPA_OUTPUT_DIR".to_owned()));
            let given = secret_ids(&buildctl_secret_args(&settings));
            for s in &planned {
                assert!(
                    given.contains(s),
                    "the plan reads {s}, the build isn't given it"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// CI's Railpack is the builder image's.
    #[test]
    fn ci_installs_the_builders_railpack() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let dockerfile =
            std::fs::read_to_string(format!("{root}/deploy/images/pyo.Dockerfile")).unwrap();
        let script =
            std::fs::read_to_string(format!("{root}/scripts/install-railpack.sh")).unwrap();
        let pin = |text: &str, key: &str| {
            text.lines()
                .find_map(|l| l.trim().strip_prefix(key))
                .map(|v| v.split_whitespace().next().unwrap().to_owned())
        };
        assert_eq!(
            pin(&script, "sha256="),
            pin(&dockerfile, "ADD --checksum=sha256:")
        );
        assert_eq!(
            pin(&script, "url="),
            dockerfile
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with("https://github.com/railwayapp/railpack/"))
                .map(|l| l.split_whitespace().next().unwrap().to_owned())
        );
        // The frontend: the CLI's version, pinned by digest too.
        let frontend = source::railpack_frontend();
        let (tag, digest) = frontend.split_once('@').unwrap();
        assert!(tag.ends_with(pin(&script, "url=").unwrap().split('/').nth(7).unwrap()));
        assert!(digest.starts_with("sha256:") && digest.len() == 71, "{frontend}");
    }
}
