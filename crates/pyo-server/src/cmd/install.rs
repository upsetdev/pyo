//! `pyo-server install`: installs Pyo on this machine, or updates it, in
//! place of install.sh (docs/pyo-server.md 2.3). The release is looked up
//! (the latest, or `--version`), its release.json checked against its
//! signature for exactly that tag, the update rules applied, k3s installed
//! or refreshed, every image the release runs pulled before anything
//! changes, the host's scripts and timers written, and the release's
//! upgrader run as a Job, as the agent runs it for the dashboard's
//! updates.
//!
//! The host's scripts (connect-this-machine.sh, tailnet-this-machine.sh,
//! addresses.sh, pyo-reset-login) are written as install.sh writes them:
//! the same files, kept in assets/host (a test keeps them equal).

use base64::Engine as _;
use pyo_verify::version::Version;
use serde_json::Value;

use crate::{
    cmd::{
        connect::{self, WebPorts},
        sandbox::{CONFIG as SANDBOX_CONFIG, UNIT as SANDBOX_UNIT},
    },
    host::{
        apparmor,
        k3s::{self, Pin},
        kube::{Kube, PYO_HERE},
        registries, tailscale,
    },
    release,
    steps,
    sys::{Ctx, Get, Problem, cannot_write},
    ui::Dot,
};

pub const NS: &str = "pyo-system";
const WORK: &str = "/var/lib/pyo-server/work";
pub const K3S_MARKER: &str = "/etc/pyo/k3s-installed";
pub const BOOTSTRAP_KEY: &str = "/etc/pyo/bootstrap-key";
const GITHUB: &str = "https://api.github.com/repos/upsetdev/pyo";
const COPIES: &str = "https://api.pyo.dev/v1/releases";
/// Larger than any release.json Pyo writes.
const MAX_RELEASE_JSON: usize = 4 * 1024 * 1024;

/// What install.sh writes on the machine, as it writes it.
pub const HOST_FILES: &[(&str, &str, u32)] = &[
    ("/usr/local/lib/pyo/connect-this-machine.sh", include_str!("../../assets/host/connect-this-machine.sh"), 0o755),
    ("/usr/local/lib/pyo/tailnet-this-machine.sh", include_str!("../../assets/host/tailnet-this-machine.sh"), 0o755),
    ("/usr/local/lib/pyo/addresses.sh", include_str!("../../assets/host/addresses.sh"), 0o644),
    ("/usr/local/lib/pyo/pyo-reset-login", include_str!("../../assets/host/pyo-reset-login"), 0o755),
    ("/etc/systemd/system/pyo-connect.service", include_str!("../../assets/host/pyo-connect.service"), 0o644),
    ("/etc/systemd/system/pyo-connect.timer", include_str!("../../assets/host/pyo-connect.timer"), 0o644),
    ("/etc/systemd/system/pyo-tailnet.service", include_str!("../../assets/host/pyo-tailnet.service"), 0o644),
    ("/etc/systemd/system/pyo-tailnet.timer", include_str!("../../assets/host/pyo-tailnet.timer"), 0o644),
];
/// The upgrader's account and role (pyo-agent's upgrade.rs upgrader_rbac).
pub const UPGRADER_RBAC: &str = include_str!("../../assets/host/upgrader-rbac.json");

#[derive(Debug, Default, Clone)]
pub struct Ask {
    /// `X.Y.Z`. None: the latest.
    pub version: Option<String>,
    pub yes: bool,
    /// `PYO_UPDATE_SOURCE`: a mirror, the only place asked.
    pub source: Option<String>,
    /// `PYO_TELEMETRY=off`.
    pub telemetry_off: bool,
}

/// The release to install, its release.json checked.
#[derive(Debug)]
pub struct Rel {
    pub version: Version,
    pub json: Value,
    pub agent: String,
    pub min_from: Option<Version>,
    pub manual: bool,
    pub notices: Vec<String>,
}

fn work(ctx: &Ctx) -> std::path::PathBuf {
    ctx.path(WORK)
}

/// GitHub's description of the release, with its assets' addresses: the
/// latest from api.pyo.dev's copy first, then GitHub; `--version`'s from
/// GitHub first, then api.pyo.dev's copy. A mirror is the only place
/// asked. A 404 isn't asked again.
fn release_meta(ctx: &Ctx, ask: &Ask) -> Result<Value, (bool, Vec<String>)> {
    let source = ask.source.as_deref().unwrap_or(GITHUB).trim_end_matches('/');
    let github = source == GITHUB;
    let urls: Vec<String> = match &ask.version {
        Some(v) => {
            let mut u = vec![format!("{source}/releases/tags/v{v}")];
            if github {
                u.push(format!("{COPIES}/tags/v{v}"));
            }
            u
        }
        None => {
            let mut u = Vec::new();
            if github {
                u.push(format!("{COPIES}/latest"));
            }
            u.push(format!("{source}/releases/latest"));
            u
        }
    };
    let mut why = Vec::new();
    let mut missing = false;
    for url in &urls {
        let mut get = Get::new(url);
        get.http = url.starts_with("http://");
        get.accept = Some("application/vnd.github+json");
        get.seconds = 30;
        get.retries = 2;
        match ctx.get(&get, None) {
            Ok(body) => match serde_json::from_slice::<Value>(&body) {
                Ok(v) if v["tag_name"].is_string() => return Ok(v),
                _ => why.push(format!("  {url}: not a release's description")),
            },
            Err(e) => {
                missing |= e.contains("error: 404");
                why.push(format!("  {url}: {}", e.lines().last().unwrap_or("no answer")));
            }
        }
    }
    Err((missing, why))
}

/// An asset's download address.
fn asset(meta: &Value, name: &str) -> Option<String> {
    meta["assets"]
        .as_array()?
        .iter()
        .find(|a| a["name"] == name)
        .and_then(|a| a["browser_download_url"].as_str().map(str::to_owned))
}

/// One of the release's files: from its asset address, else api.pyo.dev's
/// copy.
fn release_file(ctx: &Ctx, ask: &Ask, meta: &Value, name: &str) -> Option<Vec<u8>> {
    let mut urls = Vec::new();
    if let Some(u) = asset(meta, name) {
        urls.push(u);
    }
    let tag = meta["tag_name"].as_str().unwrap_or("");
    if ask.source.is_none() && !tag.is_empty() && tag.len() < 48 {
        urls.push(format!("{COPIES}/download/{tag}/{name}"));
    }
    for url in urls {
        let mut get = Get::new(&url);
        get.seconds = 60;
        get.retries = 3;
        if let Ok(b) = ctx.get(&get, None) {
            return Some(b);
        }
    }
    None
}

pub fn fetch_release(ctx: &Ctx, ask: &Ask) -> Result<Rel, Problem> {
    let what = match &ask.version {
        Some(v) => format!("Pyo {v}"),
        None => "the latest Pyo release".to_owned(),
    };
    ctx.ui.say(&format!("Looking up {what}"));
    let meta = match release_meta(ctx, ask) {
        Ok(m) => m,
        Err((true, _)) if ask.version.is_some() => {
            return Err(Problem::new(format!(
                "There's no release {}. See https://github.com/upsetdev/pyo/releases.",
                ask.version.as_deref().unwrap_or("")
            )));
        }
        Err((_, why)) => {
            for l in &why {
                ctx.ui.err_line(l);
            }
            return Err(Problem::new(format!("Couldn't look up {what}. Tried the addresses above. Check this machine's internet connection and run the same command again.")));
        }
    };
    let tag = meta["tag_name"].as_str().unwrap_or("").trim_start_matches('v');
    let version = Version::parse(tag)
        .filter(|v| !v.is_rc())
        .ok_or_else(|| Problem::new(format!("{what} isn't a release this can install ({tag}).")))?;
    let manifest = release_file(ctx, ask, &meta, "release.json").ok_or_else(|| {
        Problem::new(format!("Couldn't download {what}'s release.json. Check this machine can reach github.com, then run the same command again."))
    })?;
    if manifest.len() >= MAX_RELEASE_JSON {
        return Err(Problem::new("release.json is too large."));
    }
    let bundle = release_file(ctx, ask, &meta, "release.json.sigstore.json").ok_or_else(|| {
        Problem::new(format!("Couldn't download {what}'s signature (release.json.sigstore.json). Check this machine can reach github.com, then run the same command again."))
    })?;
    let json = release::check_release_json(ctx, &version, &manifest, &bundle)?;
    if json["version"] != version.to_string() {
        return Err(Problem::new(format!(
            "The release.json of {version} says it's {}.",
            json["version"].as_str().unwrap_or("?")
        )));
    }
    let agent = json["images"]["agent"].as_str().unwrap_or("").to_owned();
    let pinned = agent.split_once("@sha256:").is_some_and(|(_, d)| {
        d.len() == 64 && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    if !pinned {
        return Err(Problem::new("release.json's agent image isn't pinned by digest."));
    }
    Ok(Rel {
        version,
        agent,
        min_from: json["minFrom"].as_str().and_then(Version::parse),
        manual: json["manualOnly"] == true,
        notices: json["beforeYouUpdate"]
            .as_array()
            .map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_owned)).collect())
            .unwrap_or_default(),
        json,
    })
}

/// Pyo runs here: k3s, and the Deployment `pyo`.
pub fn installed(ctx: &Ctx) -> bool {
    ctx.has("k3s") && Kube::K3s.has(ctx, &["-n", NS, "deployment", "pyo"])
}

/// The version that runs, from the `pyo` Deployment's image tag.
pub fn current_version(ctx: &Ctx) -> Option<Version> {
    let d = Kube::K3s.json(ctx, &["-n", NS, "deployment", "pyo"])?;
    let image = d["spec"]["template"]["spec"]["containers"][0]["image"].as_str()?;
    let image = image.split('@').next()?;
    Version::parse(image.rsplit(':').next()?).filter(|v| !v.is_rc())
}

/// On an update: whether to go on. False: the same version (nothing to
/// update). Older, `minFrom` and the notices stop it.
pub fn check_update(
    ctx: &Ctx,
    rel: &Rel,
    cur: Option<Version>,
    yes: bool,
    confirm: &dyn Fn(&str) -> Option<String>,
) -> Result<bool, Problem> {
    if cur == Some(rel.version) {
        return Ok(false);
    }
    if let Some(c) = cur
        && c > rel.version
    {
        return Err(Problem::new(format!(
            "This machine runs Pyo {c}, newer than {}. Going back isn't supported.",
            rel.version
        )));
    }
    if let Some(min) = rel.min_from {
        match cur {
            None => {
                ctx.ui.err_line(&format!(
                    "Pyo {} updates only from {min} or later, and the running version is unknown.",
                    rel.version
                ));
                if !yes {
                    return Err(Problem::new(format!(
                        "Update to {min} first (--version {min}), or run again with --yes if it's at least that."
                    )));
                }
            }
            Some(c) if c < min => {
                return Err(Problem::new(format!(
                    "Pyo {c} can't update straight to {}. Update to {min} first: install.sh --version {min}",
                    rel.version
                )));
            }
            _ => {}
        }
    }
    if !rel.notices.is_empty() || rel.manual {
        ctx.ui.line("");
        ctx.ui.line(&format!("Before you update to Pyo {}:", rel.version));
        for n in &rel.notices {
            ctx.ui.line(&format!("  - {n}"));
        }
        if rel.notices.is_empty() {
            ctx.ui.line("  - This release is meant to be updated by hand. Read its notes first.");
        }
        ctx.ui.line("");
        if !yes {
            match confirm("Update now? [y/N] ").as_deref().map(str::trim) {
                None => return Err(Problem::new("Read the above, then run again with --yes.")),
                Some("y" | "Y" | "yes") => {}
                Some(_) => return Err(Problem::new("Not updated.")),
            }
        }
    }
    Ok(true)
}

/// A port something listens on.
fn listening(ctx: &Ctx, port: u16) -> bool {
    !ctx.run(&["ss", "-ltnH", &format!("( sport = :{port} )")]).text().is_empty()
}

/// A fresh install: the ports Pyo takes are free. 80 and 443 in use don't
/// stop it: Pyo goes on with public traffic off.
fn check_ports(ctx: &Ctx) -> Result<WebPorts, Problem> {
    let mut ports = vec![8000, 5005, 5006];
    if !ctx.has("k3s") {
        ports.push(6443);
    }
    let busy: Vec<String> = ports.into_iter().filter(|p| listening(ctx, *p)).map(|p| p.to_string()).collect();
    if !busy.is_empty() {
        ctx.ui.err_line(&format!("These ports are in use: {}", busy.join(" ")));
        return Err(Problem::new(
            "Pyo needs them (8000 for the dashboard, 5005 and 5006 for its registry, 6443 for k3s). Stop what holds them and run this again.",
        ));
    }
    let web = connect::web_ports(ctx);
    if web.busy() {
        ctx.ui.dot(Dot::Yellow, &web.line());
    }
    Ok(web)
}

/// The release's k3s pins (release.json's `k3s`, from deploy/k3s.env).
fn release_pin(json: &Value) -> Result<Pin, Problem> {
    let f = |k: &str| -> Result<&'static str, Problem> {
        let v = json["k3s"][k].as_str().unwrap_or("");
        if v.is_empty() {
            return Err(Problem::new("release.json doesn't say which k3s to install."));
        }
        Ok(Box::leak(v.to_owned().into_boxed_str()))
    };
    Ok(Pin {
        version: f("version")?,
        installer: f("installerSha256")?,
        amd64: f("amd64Sha256")?,
        arm64: f("arm64Sha256").unwrap_or(""),
    })
}

/// k3s with Pyo's settings: an existing one used as it is, apart from its
/// memory reserve and Pyo's entries in registries.yaml (one restart when
/// either changed), else the release's k3s.
fn install_k3s(ctx: &Ctx, rel: &Rel) -> Result<(), Problem> {
    if ctx.has("k3s") {
        ctx.ui.say("Using the k3s that's installed");
        let memory = k3s::memory_refresh(ctx, "k3s")?;
        let registries = registries::merge(ctx, registries::Mode::Plain).unwrap_or(false);
        if registries || memory {
            if !memory {
                ctx.ui.line("k3s restarts briefly. Services keep running.");
            }
            ctx.run(&["systemctl", "restart", "k3s"]);
        }
    } else {
        let pin = release_pin(&rel.json)?;
        let dir = work(ctx).join("k3s");
        ctx.ui.start("Downloading k3s…");
        if let Err(p) = k3s::fetch_pinned(ctx, &dir, pin.version, &pin) {
            ctx.ui.fail();
            return Err(p);
        }
        ctx.ui.ok();
        apparmor::workaround(ctx)?;
        ctx.write(
            connect::K3S_CONFIG,
            b"# Secrets are encrypted in the datastore with secretbox (XSalsa20-Poly1305).\nsecrets-encryption: true\nsecrets-encryption-provider: secretbox\n",
            0o644,
        )?;
        // Already on a tailnet: k3s runs over it from the start.
        if ctx.has("tailscale")
            && let Some(ip) = tailscale::ip(ctx)
        {
            let name = tailscale::me(ctx).map(|m| m.name).unwrap_or_default();
            let mut names = vec![ip.as_str()];
            if !name.is_empty() {
                names.push(&name);
            }
            k3s::tailnet_config(ctx, &ip, &names)?;
        }
        registries::merge(ctx, registries::Mode::Local)?;
        k3s::small_machine(ctx, "k3s")?;
        k3s::install(ctx, "Installing k3s…", &dir, &["server", "--disable", "traefik"], &[])?;
        // So an uninstall knows k3s is Pyo's to remove.
        let today = &pyo_verify::status::rfc3339(ctx.clock.now())[..10];
        ctx.write(K3S_MARKER, format!("k3s was installed by Pyo's install.sh on {today}.\n").as_bytes(), 0o644)?;
    }
    let mut up = || Kube::K3s.run(ctx, &["get", "nodes"]).ok;
    if !steps::wait_until(ctx, "Starting k3s…", 180, true, &mut up) {
        return Err(Problem::new("k3s didn't start. Restart this machine, then run the same command again."));
    }
    Ok(())
}

/// The images the release runs, once each. Not ClickHouse when it stays
/// stopped (a small server, or one where it's off).
pub fn release_images(ctx: &Ctx, json: &Value) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if k == "image"
                        && let Some(s) = x.as_str()
                    {
                        if !out.iter().any(|o| o == s) {
                            out.push(s.to_owned());
                        }
                    } else {
                        walk(x, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(&json["manifests"], &mut out);
    if clickhouse_off(ctx) {
        out.retain(|i| !i.starts_with("docker.io/clickhouse/clickhouse-server:"));
    }
    out
}

fn clickhouse_off(ctx: &Ctx) -> bool {
    if let Some(s) = Kube::K3s.json(ctx, &["-n", NS, "statefulset", "pyo-clickhouse"]) {
        return s["spec"]["replicas"] == 0;
    }
    let mib = ctx
        .read("/proc/meminfo")
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("MemTotal:"))
                .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        })
        .map_or(0, |kb| kb / 1024);
    mib > 0 && mib < 3584
}

/// What a registry said of an image.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Check {
    Ok,
    Missing,
    Limit(Option<u64>),
    Down,
    Failed,
}

/// Whether ghcr.io or Docker Hub has the image: an anonymous token, then
/// a HEAD (which Docker Hub doesn't count against its pull limit).
fn registry_check(ctx: &Ctx, reg: &str, path: &str, digest: &str) -> Check {
    let (realm, api) = match reg {
        "ghcr.io" => (format!("https://ghcr.io/token?scope=repository:{path}:pull"), "https://ghcr.io"),
        _ => (
            format!("https://auth.docker.io/token?service=registry.docker.io&scope=repository:{path}:pull"),
            "https://registry-1.docker.io",
        ),
    };
    let mut get = Get::new(&realm);
    get.seconds = 20;
    get.retries = 0;
    let token = ctx
        .get(&get, None)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["token"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let url = format!("{api}/v2/{path}/manifests/{digest}");
    let auth = format!("Authorization: Bearer {token}");
    let mut argv = vec![
        "curl", "-sS", "--proto", "=https", "--connect-timeout", "10", "--max-time", "30", "-I", "-o", "/dev/null",
        "-D", "-", "-w", "%{http_code}", "-H",
        "Accept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json",
    ];
    if !token.is_empty() {
        argv.extend(["-H", auth.as_str()]);
    }
    argv.push(&url);
    let out = ctx.run(&argv);
    let text = out.text();
    let code = text.lines().last().unwrap_or("").trim();
    match code {
        "200" => Check::Ok,
        "401" | "403" | "404" => Check::Missing,
        "429" => Check::Limit(text.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("retry-after").then(|| v.trim().parse().ok()).flatten()
        })),
        _ => Check::Down,
    }
}

/// k3s pulls the image (through registries.yaml).
fn crictl_pull(ctx: &Ctx, image: &str) -> (bool, String) {
    let out = ctx.run(&["timeout", "900", "k3s", "crictl", "pull", image]);
    (out.ok, out.all())
}

fn hub_limit_said(log: &str) -> bool {
    let l = log.to_ascii_lowercase();
    l.contains("toomanyrequests") || l.contains("429 too many requests") || l.contains("pull rate limit")
}

/// One image on this machine, or why it couldn't come. `down`: the
/// registries that didn't answer for an earlier image get one try.
fn pull_image(ctx: &Ctx, image: &str, down: &mut Vec<String>) -> Result<(), Problem> {
    if ctx.run(&["k3s", "crictl", "inspecti", image]).ok {
        return Ok(());
    }
    let (repo, digest) = image.split_once('@').unwrap_or((image, ""));
    let repo = match repo.rsplit_once(':') {
        Some((r, tag)) if !tag.contains('/') => r,
        _ => repo,
    };
    let name = repo.rsplit('/').next().unwrap_or(repo);
    let name = name.strip_prefix("pyo-").unwrap_or(name);
    let (sources, path): (Vec<&str>, &str) = if let Some(p) = repo.strip_prefix("ghcr.io/") {
        let flat = (p == "upsetdev/pyo" || p.starts_with("upsetdev/pyo-")) && p.matches('/').count() == 1;
        (if flat { vec!["ghcr.io", "docker.io"] } else { vec!["ghcr.io"] }, p)
    } else if let Some(p) = repo.strip_prefix("docker.io/") {
        (vec!["docker.io"], p)
    } else {
        (vec!["other"], repo)
    };
    ctx.ui.start(&format!("Pulling {name}…"));
    let mut reasons: Vec<String> = Vec::new();
    let mut said_ghcr = String::new();
    let mut limit_wait: Option<Option<u64>> = None;
    let mut last_log = String::new();
    let n = sources.len();
    for (si, reg) in sources.iter().enumerate() {
        let tries = if down.iter().any(|d| d.as_str() == *reg) { 1 } else { 3 };
        let mut check = Check::Down;
        for t in 1..=tries {
            check = if *reg == "other" { Check::Ok } else { registry_check(ctx, reg, path, digest) };
            if matches!(check, Check::Ok | Check::Limit(_)) {
                let (ok, log) = crictl_pull(ctx, image);
                if ok {
                    if said_ghcr.is_empty() {
                        ctx.ui.ok_as(&format!("Pulled {name}"));
                    } else {
                        ctx.ui.ok_as(&format!("Pulled {name} from Docker Hub ({said_ghcr})"));
                    }
                    return Ok(());
                }
                check = match check {
                    Check::Ok if !hub_limit_said(&log) => Check::Failed,
                    Check::Limit(w) => Check::Limit(w),
                    _ => Check::Limit(None),
                };
                last_log = log;
            }
            if check == Check::Missing {
                break;
            }
            if let Check::Limit(w) = check {
                limit_wait = Some(w);
            }
            let mut pause = 1u64 << t;
            if let Check::Limit(Some(w)) = check
                && w > pause
            {
                pause = w;
            }
            if pause > 60 || (t == tries && si + 1 == n) {
                break;
            }
            ctx.clock.sleep(std::time::Duration::from_secs(pause));
        }
        let label = match *reg {
            "docker.io" => "Docker Hub",
            "other" => "its registry",
            r => r,
        };
        let why = match check {
            Check::Down => {
                down.push((*reg).to_owned());
                format!("{label} didn't answer")
            }
            Check::Missing => format!("{label} doesn't have it"),
            Check::Limit(_) => "Docker Hub's pull limit is used up".to_owned(),
            _ => format!("the download from {label} failed"),
        };
        if *reg == "ghcr.io" {
            said_ghcr = why.clone();
        }
        reasons.push(why);
    }
    ctx.ui.fail();
    if let Some(w) = limit_wait {
        let when = match w {
            Some(s) => format!("Wait {} minutes", s.div_ceil(60)),
            None => "Wait a while".to_owned(),
        };
        return Err(Problem::new(format!(
            "Docker Hub's pull limit for this machine's address is used up, so {name} couldn't be downloaded. {when} and run the same command again, or add a Docker Hub login to this server's registries.yaml (see Pyo's install docs). Pyo wasn't changed."
        )));
    }
    for l in last_log.lines().filter(|l| !l.trim().is_empty()).rev().take(3).collect::<Vec<_>>().into_iter().rev() {
        ctx.ui.err_line(&format!("    {l}"));
    }
    Err(Problem::new(format!(
        "Couldn't download {name} ({repo}): {}. Check this machine's internet connection, then run the same command again. Pyo wasn't changed.",
        reasons.join(", and ")
    )))
}

/// Every image of the release, before the upgrader runs.
fn pull_release_images(ctx: &Ctx, rel: &Rel) -> Result<(), Problem> {
    let mut up = || ctx.run(&["k3s", "crictl", "info"]).ok;
    if !steps::wait_until(ctx, "Starting k3s…", 120, true, &mut up) {
        return Err(Problem::new("k3s didn't start. Restart this machine, then run the same command again."));
    }
    let mut down = Vec::new();
    for image in release_images(ctx, &rel.json) {
        pull_image(ctx, &image, &mut down)?;
    }
    Ok(())
}

/// The host's own helpers, as systemd timers, every minute: connecting
/// this machine as a cluster until it's done, putting it on the tailnet
/// once Tailscale is set up in Pyo, and refreshing its cluster after a
/// release that needs it.
pub fn host_units(ctx: &Ctx) -> Result<(), Problem> {
    for (path, text, mode) in HOST_FILES {
        ctx.write(path, text.as_bytes(), *mode)?;
    }
    let link = ctx.path("/usr/local/bin/pyo-reset-login");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink("/usr/local/lib/pyo/pyo-reset-login", &link)
        .map_err(|e| cannot_write("/usr/local/bin/pyo-reset-login", &e))?;
    ctx.run(&["systemctl", "daemon-reload"]);
    ctx.run(&["systemctl", "-q", "enable", "--now", "pyo-connect.timer", "pyo-tailnet.timer"]);
    Ok(())
}

fn random_hex(bytes: usize) -> Result<String, Problem> {
    let mut b = vec![0u8; bytes];
    let mut f = std::fs::File::open("/dev/urandom").map_err(|e| Problem::with("This machine has no /dev/urandom.", e.to_string()))?;
    std::io::Read::read_exact(&mut f, &mut b).map_err(|e| Problem::with("This machine has no /dev/urandom.", e.to_string()))?;
    Ok(hex::encode(b))
}

/// A Secret applied from a root-only file in the work directory: the
/// value is never in an argument, nor in anything a tool prints.
fn secret(ctx: &Ctx, name: &str, key: &str, value: &str) -> Result<(), Problem> {
    let manifest = serde_json::json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": {"name": name, "namespace": NS},
        "data": {key: base64::engine::general_purpose::STANDARD.encode(value)},
    });
    let file = work(ctx).join(format!("{name}.json"));
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::remove_file(&file);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
            .map_err(|e| cannot_write(name, &e))?;
        std::io::Write::write_all(&mut f, manifest.to_string().as_bytes()).map_err(|e| cannot_write(name, &e))?;
    }
    let out = Kube::K3s.run(ctx, &["apply", "-f", &file.to_string_lossy()]);
    let _ = std::fs::remove_file(&file);
    if !out.ok {
        return Err(Problem::new(format!("Couldn't save the Secret {name}. Run the same command again.")));
    }
    Ok(())
}

/// A value of a Secret in pyo-system.
pub fn secret_value(ctx: &Ctx, name: &str, key: &str) -> Option<String> {
    let out = ctx.run_secret(&["k3s", "kubectl", "-n", NS, "get", "secret", name, "-o", "json"]);
    if !out.ok {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let b = base64::engine::general_purpose::STANDARD.decode(v["data"][key].as_str()?).ok()?;
    String::from_utf8(b).ok().filter(|s| !s.is_empty())
}

/// The key the host proves itself with to Pyo (the Secret pyo-bootstrap).
/// Made once.
fn bootstrap_key(ctx: &Ctx) -> Result<(), Problem> {
    let key = match ctx.read(BOOTSTRAP_KEY).map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()) {
        Some(k) => k,
        None => {
            let k = random_hex(32)?;
            ctx.write(BOOTSTRAP_KEY, k.as_bytes(), 0o600)?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(ctx.path("/etc/pyo"), std::fs::Permissions::from_mode(0o700));
            k
        }
    };
    secret(ctx, "pyo-bootstrap", "key", &key)
}

/// A new install's first sign-in: Pyo creates the admin with it at its
/// first start. An install that stopped halfway keeps the same one.
fn first_sign_in(ctx: &Ctx) -> Result<String, Problem> {
    if let Some(p) = secret_value(ctx, "pyo-admin", "password") {
        return Ok(p);
    }
    let p = random_hex(16)?;
    secret(ctx, "pyo-admin", "password", &p)?;
    Ok(p)
}

/// The release's upgrader, as the agent runs it for the dashboard's
/// updates. Returns the first sign-in's password on a fresh install.
fn run_upgrader(ctx: &Ctx, rel: &Rel, fresh: bool, telemetry_off: bool) -> Result<String, Problem> {
    let k = Kube::K3s;
    let w = work(ctx);
    let id = format!("install-{}", ctx.clock.now());
    let name = format!("pyo-upgrade-{id}");
    let apply = |file: &str, text: &str, server_side: bool| -> Result<(), Problem> {
        let p = w.join(file);
        std::fs::write(&p, text).map_err(|e| cannot_write(file, &e))?;
        let path = p.to_string_lossy().into_owned();
        let mut args = vec!["apply"];
        if server_side {
            args.extend(["--server-side", "--force-conflicts", "--field-manager=pyo"]);
        }
        args.extend(["-f", path.as_str()]);
        let out = k.run(ctx, &args);
        if !out.ok {
            steps::show_tail(ctx, &out);
            return Err(Problem::new("Couldn't start Pyo's upgrader. Its errors are above. Run the same command again."));
        }
        Ok(())
    };
    apply(
        "namespace.json",
        &format!(r#"{{"apiVersion":"v1","kind":"Namespace","metadata":{{"name":"{NS}","labels":{{"app.kubernetes.io/part-of":"pyo"}}}}}}"#),
        false,
    )?;
    let password = first_sign_in(ctx)?;
    if fresh {
        if telemetry_off {
            apply(
                "install.json",
                &format!(r#"{{"apiVersion":"v1","kind":"ConfigMap","metadata":{{"name":"pyo-install","namespace":"{NS}"}},"data":{{"telemetry":"off"}}}}"#),
                false,
            )?;
        } else {
            k.run(ctx, &["-n", NS, "delete", "configmap", "pyo-install", "--ignore-not-found"]);
        }
    }
    bootstrap_key(ctx)?;
    let release = w.join("release.json");
    std::fs::write(&release, serde_json::to_vec_pretty(&rel.json).unwrap_or_default())
        .map_err(|e| cannot_write("release.json", &e))?;
    let from = format!("--from-file=release.json={}", release.to_string_lossy());
    k.run(ctx, &["-n", NS, "create", "configmap", &name, &from]);
    apply("upgrader-rbac.json", UPGRADER_RBAC, true)?;
    let job = serde_json::json!({
        "apiVersion": "batch/v1", "kind": "Job",
        "metadata": {"name": name, "namespace": NS, "labels": {"app.kubernetes.io/managed-by": "pyo", "app.kubernetes.io/name": "pyo-upgrade", "pyo/update-id": id}},
        "spec": {
            "backoffLimit": 0, "activeDeadlineSeconds": 1800, "ttlSecondsAfterFinished": 86400,
            "template": {
                "metadata": {"labels": {"app.kubernetes.io/managed-by": "pyo", "app.kubernetes.io/name": "pyo-upgrade", "pyo/update-id": id}},
                "spec": {
                    "serviceAccountName": "pyo-upgrade", "restartPolicy": "Never",
                    "containers": [{
                        "name": "upgrade", "image": rel.agent, "args": ["upgrade", "/release/release.json"],
                        "env": [{"name": "RUST_LOG", "value": "pyo_agent=info"}],
                        "volumeMounts": [{"name": "release", "mountPath": "/release", "readOnly": true}],
                        "resources": {"requests": {"cpu": "20m", "memory": "32Mi"}, "limits": {"memory": "256Mi"}},
                        "securityContext": {"runAsNonRoot": true, "runAsUser": 65532, "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": {"drop": ["ALL"]}}
                    }],
                    "volumes": [{"name": "release", "configMap": {"name": name}}]
                }
            }
        }
    });
    apply("job.json", &job.to_string(), true)?;
    ctx.ui.start(&format!(
        "Starting Pyo {}{}…",
        rel.version,
        if fresh { " (a few minutes the first time)" } else { "" }
    ));
    let stop = |why: &str| {
        k.run(ctx, &["-n", NS, "delete", "job", &name, "--wait=false"]);
        ctx.ui.fail();
        Err(Problem::new(why))
    };
    let mut state = (false, false);
    for i in 1..=380 {
        if let Some(j) = k.json(ctx, &["-n", NS, "job", &name]) {
            state = (j["status"]["succeeded"] == 1, j["status"]["failed"] == 1);
            if state.0 || state.1 {
                break;
            }
        }
        let pods = k.items(ctx, &["-n", NS, "pods", "-l", &format!("pyo/update-id={id}")]);
        if let Some(pod) = pods.first() {
            let why = pod["status"]["containerStatuses"][0]["state"]["waiting"]["reason"].as_str().unwrap_or("");
            if i > 60 && matches!(why, "ErrImagePull" | "ImagePullBackOff" | "InvalidImageName") {
                return stop("This machine can't download Pyo. Check its internet connection and run the same command again. Nothing was changed.");
            }
            let unschedulable = pod["status"]["conditions"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["type"] == "PodScheduled" && c["reason"] == "Unschedulable"));
            if i > 24 && unschedulable {
                return stop(&format!(
                    "This server has too little free CPU or memory to start Pyo {}. Free some up or use a bigger server, then run the same command again.",
                    rel.version
                ));
            }
        }
        ctx.clock.sleep(std::time::Duration::from_secs(5));
    }
    let logs = k.run(ctx, &["-n", NS, "logs", &format!("job/{name}")]).text();
    k.run(ctx, &["-n", NS, "delete", "configmap", &name]);
    let outcome = logs.lines().rfind(|l| l.contains("pyoUpgradeOutcome")).unwrap_or("");
    let show_log = || {
        for l in logs.lines().filter(|l| !l.contains("pyoUpgradeOutcome")).collect::<Vec<_>>().iter().rev().take(20).rev() {
            ctx.ui.err_line(&format!("    {l}"));
        }
    };
    let started = format!("Started Pyo {}", rel.version);
    if outcome.contains("\"ok\":true") || (outcome.is_empty() && state.0) {
        ctx.ui.ok_as(&started);
        return Ok(if fresh { password } else { String::new() });
    }
    ctx.ui.fail();
    show_log();
    if outcome.contains("\"ok\":false") {
        let why = outcome
            .split("\"message\":\"")
            .nth(1)
            .and_then(|r| r.split(['"', '\\']).next())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Pyo {} didn't start. The version that was running keeps running. Run the same command again to try again.", rel.version));
        return Err(Problem::new(why));
    }
    Err(Problem::new(if state.1 {
        format!("Pyo {} didn't start. The version that was running keeps running. Run the same command again to try again.", rel.version)
    } else {
        format!("Pyo {} didn't start in time. Run the same command again to try again.", rel.version)
    }))
}

/// Pyo's dashboard answers on this machine.
pub fn dashboard_up(ctx: &Ctx) -> bool {
    let Some(to) = Kube::K3s.pyo_here(ctx) else { return false };
    let url = format!("{PYO_HERE}/api/v1/meta");
    let mut get = Get::new(&url);
    get.connect_to = Some(&to);
    get.http = true;
    get.seconds = 5;
    get.retries = 0;
    ctx.get(&get, None).is_ok()
}

/// A fresh install counted at api.pyo.dev: the version, the OS and the
/// processor, nothing else. `PYO_TELEMETRY=off` skips it.
fn count_install(ctx: &Ctx, rel: &Rel, telemetry_off: bool) {
    if telemetry_off || !dashboard_up(ctx) {
        return;
    }
    let arch = match ctx.arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => return,
    };
    let body = format!(r#"{{"version":"{}","os":"linux","arch":"{arch}"}}"#, rel.version);
    ctx.run(&[
        "curl", "-fsS", "--proto", "=https", "-m", "5", "-o", "/dev/null", "-H", "Content-Type: application/json",
        "--data", &body, "https://api.pyo.dev/v1/installs",
    ]);
}

/// The agent on this machine's cluster moves along too.
fn update_local_agent(ctx: &Ctx, rel: &Rel) {
    let k = Kube::K3s;
    if !k.has(ctx, &["-n", NS, "deployment", "pyo-agent"]) {
        return;
    }
    k.run(ctx, &["-n", NS, "set", "image", "deployment/pyo-agent", &format!("agent={}", rel.agent)]);
    let out = steps::quietly(
        ctx,
        "Updating this machine's agent…",
        &["k3s", "kubectl", "-n", NS, "rollout", "status", "deployment/pyo-agent", "--timeout=180s"],
    );
    if !out.ok {
        ctx.ui.line("The agent is still starting. It shows in the dashboard when it's back.");
    }
}

/// Pyo's addresses, from addresses.sh as install.sh shows them: a wait of
/// up to `wait` seconds for the HTTPS address on the public IP, then the
/// list.
fn addresses(ctx: &Ctx, wait: i64, done: &str, starting: bool) {
    let lib = ctx.at("/usr/local/lib/pyo/addresses.sh");
    let sh = |f: &str| ctx.run(&["bash", "-c", &format!(". \"$0\" && {f}"), &lib]);
    if wait > 0 && sh("addr_wait_wanted").ok {
        let mut settled = || sh("addr_public_settled").ok;
        steps::wait_until(ctx, "Checking the HTTPS address…", wait.min(90), false, &mut settled);
    }
    ctx.ui.ok_line(done);
    ctx.ui.line("");
    if starting && !dashboard_up(ctx) {
        ctx.ui.dot(Dot::Yellow, "Pyo is still starting. It opens at these addresses in a minute or two.");
    }
    ctx.ui.line("Open Pyo:");
    let out = sh("ADDR_WAITED=1 addr_print open; [ -n \"$ADDR_HTTPS\" ] || echo \"For an HTTPS address, set up Tailscale in Pyo.\"");
    if out.ok {
        for l in out.text().lines() {
            ctx.ui.line(l);
        }
    } else {
        ctx.ui.line("  http://localhost:8000");
    }
}

/// Whether the first admin still has to sign in.
fn first_sign_in_pending(ctx: &Ctx) -> Option<bool> {
    let key = ctx.read(BOOTSTRAP_KEY)?.trim().to_owned();
    let to = Kube::K3s.pyo_here(ctx)?;
    let url = format!("{PYO_HERE}/install/first-sign-in?key={key}");
    let mut get = Get::new(&url);
    get.connect_to = Some(&to);
    get.http = true;
    get.seconds = 10;
    get.retries = 0;
    let v: Value = serde_json::from_slice(&ctx.get(&get, None).ok()?).ok()?;
    v["pending"].as_bool()
}

/// The first sign-in, while nobody has signed in with it.
fn print_sign_in(ctx: &Ctx, password: &str) {
    let mut password = password.to_owned();
    let mut pending = None;
    if password.is_empty() {
        pending = first_sign_in_pending(ctx);
        if pending == Some(true) {
            password = secret_value(ctx, "pyo-admin", "password").unwrap_or_default();
        }
    }
    ctx.ui.line("");
    let read = format!("  sudo k3s kubectl -n {NS} get secret pyo-admin -o jsonpath='{{.data.password}}' | base64 -d");
    if !password.is_empty() {
        ctx.ui.line("Sign in with this login, then choose your own email and password:");
        ctx.ui.line("  Email:    admin@pyo.local");
        ctx.ui.line(&format!("  Password: {password}"));
        ctx.ui.line("It stops working once you do. Lost it before signing in? On this machine:");
        ctx.ui.line(&read);
        return;
    }
    if pending.is_none() && Kube::K3s.has(ctx, &["-n", NS, "secret", "pyo-admin"]) {
        ctx.ui.line("Not signed in yet? Use the email admin@pyo.local and the password from:");
        ctx.ui.line(&read);
    }
    ctx.ui.line("To update later, run the same command again.");
}

fn check_system(ctx: &Ctx) -> Result<(), Problem> {
    if ctx.arch != "x86_64" {
        return Err(Problem::new(format!(
            "Pyo's images are for x86-64 (amd64), and this machine is {}.",
            ctx.arch
        )));
    }
    for tool in ["curl", "ss"] {
        if !ctx.has(tool) {
            return Err(Problem::new(format!("{tool} is missing. Install it and run this again.")));
        }
    }
    if ctx.path(SANDBOX_CONFIG).exists() || ctx.path(SANDBOX_UNIT).exists() {
        return Err(Problem::new(
            "This machine is a sandbox server. Sandbox servers run nothing else: use another machine, or take it off first with pyo-server uninstall.",
        ));
    }
    Ok(())
}

pub fn run(ctx: &Ctx, ask: Ask, confirm: &dyn Fn(&str) -> Option<String>) -> Result<(), Problem> {
    if let Some(v) = &ask.version
        && Version::parse(v).is_none_or(|v| v.is_rc())
    {
        return Err(Problem::new(format!("\"{v}\" isn't a release version, like 0.1.0.")));
    }
    check_system(ctx)?;
    let w = work(ctx);
    let _ = std::fs::remove_dir_all(&w);
    std::fs::create_dir_all(&w).map_err(|e| cannot_write(WORK, &e))?;
    let result = go(ctx, &ask, confirm);
    let _ = std::fs::remove_dir_all(&w);
    result
}

fn go(ctx: &Ctx, ask: &Ask, confirm: &dyn Fn(&str) -> Option<String>) -> Result<(), Problem> {
    // The release first: a bad --version fails before anything changes.
    let rel = fetch_release(ctx, ask)?;
    let fresh = !installed(ctx);
    let mut web = WebPorts::default();
    if !fresh {
        let cur = current_version(ctx);
        if !check_update(ctx, &rel, cur, ask.yes, confirm)? {
            install_k3s(ctx, &rel)?;
            host_units(ctx)?;
            addresses(ctx, 0, &format!("Pyo {} is already installed. Nothing to update", rel.version), false);
            print_sign_in(ctx, "");
            return Ok(());
        }
        ctx.ui.say(&format!(
            "Updating Pyo {} to {}",
            cur.map_or("(unknown version)".to_owned(), |c| c.to_string()),
            rel.version
        ));
    } else {
        web = check_ports(ctx)?;
        ctx.ui.say(&format!("Installing Pyo {}", rel.version));
    }
    let mut state = crate::state::State::load(ctx);
    state.set("kind", "pyo");
    state.save(ctx);
    install_k3s(ctx, &rel)?;
    pull_release_images(ctx, &rel)?;
    host_units(ctx)?;
    let password = run_upgrader(ctx, &rel, fresh, ask.telemetry_off)?;
    let mut up = || dashboard_up(ctx);
    let starting = !steps::wait_until(ctx, "Starting the dashboard…", 300, false, &mut up);
    if fresh {
        count_install(ctx, &rel, ask.telemetry_off);
    } else {
        update_local_agent(ctx, &rel);
    }
    // This machine as a cluster: its gateway serves Pyo over HTTPS on the
    // public IP. After an update, its cluster is refreshed for the new
    // release.
    let script = ctx.at("/usr/local/lib/pyo/connect-this-machine.sh");
    if fresh {
        if !steps::quietly(ctx, "Connecting this machine to Pyo…", &[script.as_str()]).ok {
            ctx.ui.line("Couldn't connect this machine to Pyo yet. Pyo tries again every minute.");
        }
    } else if !steps::quietly(ctx, "Refreshing this server…", &[script.as_str(), "refresh"]).ok {
        ctx.ui.line("Couldn't refresh this server yet. Pyo tries again in an hour.");
    }
    let mut state = crate::state::State::load(ctx);
    state.set("release", rel.version.to_string());
    state.save(ctx);
    if fresh {
        let wait = if web.busy() { 0 } else { 300 };
        addresses(ctx, wait, &format!("Pyo {} is installed", rel.version), starting);
    } else {
        addresses(ctx, 300, &format!("Pyo is updated to {}", rel.version), starting);
    }
    print_sign_in(ctx, &password);
    Ok(())
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
