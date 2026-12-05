//! Pyo Storage on this cluster (pyo-proto system.rs `STORAGE_*`): one
//! Garage in `pyo-storage`, a bundle of its own that stays once installed.
//!
//! - Its secrets are made here and never leave the cluster. The agent may
//!   write the bundle's Secrets but not read them back, so it keeps its own
//!   copy in pyo-system ([`keys`]: the RPC secret, the admin token and the
//!   imports key) and fills the bundle's admin Secret from it before each
//!   apply ([`fill`]). The builders' and `pyo-static`'s keys are the ones
//!   the old store in pyo-static has (sitestore.rs), imported here too, so
//!   neither needs a new Secret.
//! - [`setup`] puts its node in the layout, imports the keys and makes the
//!   buckets: `pyo-sites` (the builders write, `pyo-static` reads) and
//!   `pyo-imports` (only the agent's imports key).
//! - [`keeper`] sets it up until it works, then checks its disk each
//!   minute. Each heartbeat reports both ([`report`]): Pyo refuses an
//!   upload bigger than the free disk.
//! - [`move_site_files`]: static sites' files move here from the old store
//!   beside `pyo-static` (sitestore.rs), once per cluster. Every file of
//!   the old store's bucket not here yet is copied (read from one, written
//!   to the other, within the cluster), again until a pass finds nothing
//!   new, then every one is checked: the same name, size and ETag, read
//!   with `pyo-static`'s key. Nothing is deleted: Pyo drops the old store
//!   later, only after a second run checked out (pyo-api's storage.rs).
//!   Removed folders aren't deleted meanwhile ([`moving`]).
//! - File imports ([`import_file`]): a dump goes into `pyo-imports` as a
//!   multipart upload, a part at a time, each over a socket the agent
//!   dials back to Pyo (as a terminal does), checked against its size and
//!   SHA-256 here and again by the store. Pyo keeps no copy. The import's
//!   Job reads it with a presigned URL the agent puts in the import's
//!   Secret ([`presigned_dump`]), and Pyo has it deleted afterwards
//!   ([`delete_import`]).

use std::sync::Mutex;
use std::time::Duration;

use k8s_openapi::api::apps::v1::StatefulSet;
use kube::Api;
use pyo_proto::{
    STORAGE_VERSION, StorageReport,
    bundles::SystemBundle,
    s3::{self, Key},
    system::{
        STORAGE_ADMIN, STORAGE_IMPORTS_BUCKET, STORAGE_KEYS, STORAGE_NAME, STORAGE_NS,
        STORAGE_SITES_BUCKET,
    },
};
use serde_json::{Map, Value, json};

use crate::{Agent, sitestore};

/// The S3 region both stores answer to.
const REGION: &str = pyo_proto::system::STATIC_STORE_REGION;

/// What the keeper found last.
static LAST: Mutex<Option<StorageReport>> = Mutex::new(None);

/// Held while static sites' files move into Pyo Storage, and while removed
/// folders are deleted (sitestore.rs): never both at once, so a folder
/// deleted from the old store isn't copied back.
pub(crate) fn moving() -> &'static tokio::sync::Mutex<()> {
    static M: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Pyo Storage as the heartbeat reports it.
pub fn report() -> StorageReport {
    LAST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or(StorageReport {
            version: STORAGE_VERSION,
            ..Default::default()
        })
}

fn set_report(r: StorageReport) {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
}

/// Its secrets, new: its RPC secret, admin token and the imports key.
fn fresh_keys() -> Map<String, Value> {
    let k = s3::new_key();
    let mut m = Map::new();
    m.insert("rpc-secret".into(), json!(s3::random_hex(32)));
    m.insert("admin-token".into(), json!(s3::random_hex(32)));
    m.insert("imports-key-id".into(), json!(k.id));
    m.insert("imports-secret".into(), json!(k.secret));
    m
}

/// Its secrets, kept in pyo-system ([`STORAGE_KEYS`]).
pub(crate) async fn keys(kube: &kube::Client) -> anyhow::Result<Map<String, Value>> {
    sitestore::kept(
        kube,
        STORAGE_KEYS,
        &["rpc-secret", "admin-token", "imports-key-id", "imports-secret"],
        fresh_keys,
    )
    .await
}

/// The agent's key to the imports bucket.
pub(crate) fn imports_key(keys: &Map<String, Value>) -> Key {
    Key {
        id: keys["imports-key-id"].as_str().unwrap_or("").to_owned(),
        secret: keys["imports-secret"].as_str().unwrap_or("").to_owned(),
    }
}

/// What the bundle's admin Secret holds, from the kept secrets.
fn admin_secret(keys: &Map<String, Value>) -> Value {
    json!({ "rpc-secret": keys["rpc-secret"], "admin-token": keys["admin-token"] })
}

/// Fills in the bundle's admin Secret from the kept secrets. Without them
/// (pyo-system unreadable) it stays empty, and Garage waits for it.
pub async fn fill(agent: &Agent, bundle: &mut SystemBundle) {
    let keys = match keys(&agent.kube).await {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "couldn't keep Pyo Storage's secrets");
            return;
        }
    };
    for o in &mut bundle.objects {
        if o["kind"] == "Secret" && o["metadata"]["name"] == STORAGE_ADMIN {
            o["stringData"] = admin_secret(&keys);
        }
    }
}

/// Its admin API, with its token.
fn admin(keys: &Map<String, Value>) -> sitestore::Admin {
    sitestore::Admin {
        http: reqwest::Client::new(),
        base: pyo_proto::system::storage_admin_url(),
        token: keys["admin-token"].as_str().unwrap_or("").to_owned(),
    }
}

/// Whether this cluster has Pyo Storage: its StatefulSet is there.
pub(crate) async fn installed(kube: &kube::Client) -> anyhow::Result<bool> {
    Ok(Api::<StatefulSet>::namespaced(kube.clone(), STORAGE_NS)
        .get_opt(STORAGE_NAME)
        .await?
        .is_some())
}

/// Sets it up: its node in the layout, the three keys imported, both
/// buckets made, each key allowed what it may do. Each step only when
/// needed, so it's safe to run again.
pub async fn setup(kube: &kube::Client) -> anyhow::Result<()> {
    let keys = keys(kube).await?;
    let old = sitestore::store_keys(kube).await?;
    let read = sitestore::read_key(&old);
    let write = sitestore::write_key(kube).await?;
    let imports = imports_key(&keys);
    sitestore::set_up(
        &admin(&keys),
        &[
            (&write, "pyo-builders"),
            (&read, "pyo-static"),
            (&imports, "pyo-imports"),
        ],
        &[
            (STORAGE_SITES_BUCKET, vec![(&write, true), (&read, false)]),
            (STORAGE_IMPORTS_BUCKET, vec![(&imports, true)]),
        ],
    )
    .await
}

/// How long the keeper waits between checks: often while it's coming up.
fn pause(ready: bool) -> Duration {
    Duration::from_secs(if ready { 60 } else { 10 })
}

/// Sets Pyo Storage up once it runs (and again every 10 minutes, in case
/// something was missed), and checks its disk each minute.
pub async fn keeper(agent: Agent) {
    let mut set_up_at: Option<tokio::time::Instant> = None;
    let mut last_why = String::new();
    loop {
        let ready = match installed(&agent.kube).await {
            Ok(true) => {
                let due = set_up_at.is_none_or(|t| t.elapsed() > Duration::from_secs(600));
                let mut problem = None;
                if due {
                    match setup(&agent.kube).await {
                        Ok(()) => {
                            if set_up_at.is_none() {
                                tracing::info!("Pyo Storage is set up");
                            }
                            set_up_at = Some(tokio::time::Instant::now());
                        }
                        Err(e) => {
                            let why = format!("{e:#}");
                            if why != last_why {
                                tracing::info!(error = %why, "Pyo Storage isn't set up yet");
                            }
                            last_why = why;
                            // Ready again only once it's set up.
                            set_up_at = None;
                            problem = Some("Pyo Storage is starting.".to_owned());
                        }
                    }
                }
                let ready = set_up_at.is_some();
                let (free, total) = match keys(&agent.kube).await {
                    Ok(k) if ready => sitestore::disk(&admin(&k)).await.unwrap_or((0, 0)),
                    _ => (0, 0),
                };
                set_report(StorageReport {
                    version: STORAGE_VERSION,
                    ready,
                    free_bytes: free,
                    total_bytes: total,
                    problem,
                });
                ready
            }
            Ok(false) => {
                set_up_at = None;
                set_report(StorageReport {
                    version: STORAGE_VERSION,
                    ..Default::default()
                });
                false
            }
            // Not known: what was found last stays.
            Err(_) => false,
        };
        tokio::time::sleep(pause(ready)).await;
    }
}

// ── Moving static sites' files ─────────────────────────────────────────────

/// Every object of a bucket, page by page.
async fn list(
    http: &reqwest::Client,
    base: &str,
    bucket: &str,
    key: &Key,
) -> anyhow::Result<Vec<s3::Listed>> {
    let mut out = vec![];
    let mut token: Option<String> = None;
    loop {
        let mut q: Vec<(&str, &str)> = vec![("list-type", "2"), ("max-keys", "1000")];
        if let Some(t) = &token {
            q.push(("continuation-token", t.as_str()));
        }
        let (url, headers) =
            s3::signed_query("GET", base, bucket, "", &q, s3::EMPTY_SHA256, REGION, key);
        let res = headers
            .into_iter()
            .fold(http.get(&url), |r, (k, v)| r.header(k, v))
            .timeout(Duration::from_secs(60))
            .send()
            .await?;
        if !res.status().is_success() {
            anyhow::bail!("the store at {base} answered {} listing {bucket}", res.status());
        }
        let (page, next) = s3::parse_listing(&res.text().await?);
        out.extend(page);
        match next {
            Some(t) => token = Some(t),
            None => return Ok(out),
        }
    }
}

/// Whether `to` holds `from`'s object as it is: the same size, and the
/// same ETag (the content's MD5) unless one was uploaded in parts.
fn same(from: &s3::Listed, to: &s3::Listed) -> bool {
    from.size == to.size
        && (from.etag.contains('-') || to.etag.contains('-') || from.etag == to.etag)
}

/// The objects of `from` that `to` doesn't hold as they are.
fn missing<'a>(from: &'a [s3::Listed], to: &[s3::Listed]) -> Vec<&'a s3::Listed> {
    let there: std::collections::HashMap<&str, &s3::Listed> =
        to.iter().map(|o| (o.key.as_str(), o)).collect();
    from.iter()
        .filter(|o| there.get(o.key.as_str()).is_none_or(|t| !same(o, t)))
        .collect()
}

/// One object from the store at `from` to the one at `to`, streamed:
/// false when it was gone meanwhile.
async fn copy(
    http: &reqwest::Client,
    from: &str,
    to: &str,
    o: &s3::Listed,
    key: &Key,
) -> anyhow::Result<bool> {
    let (url, headers) = s3::signed(
        "GET",
        from,
        STORAGE_SITES_BUCKET,
        &o.key,
        s3::EMPTY_SHA256,
        REGION,
        key,
    );
    let res = headers
        .into_iter()
        .fold(http.get(&url), |r, (k, v)| r.header(k, v))
        .timeout(Duration::from_secs(600))
        .send()
        .await?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    if !res.status().is_success() {
        anyhow::bail!("the old store answered {} for {}", res.status(), o.key);
    }
    let len = res.content_length().unwrap_or(o.size);
    // Checked after by its ETag, which Garage makes from what it got.
    let (url, headers) = s3::signed(
        "PUT",
        to,
        STORAGE_SITES_BUCKET,
        &o.key,
        "UNSIGNED-PAYLOAD",
        REGION,
        key,
    );
    let put = headers
        .into_iter()
        .fold(http.put(&url), |r, (k, v)| r.header(k, v))
        .header("content-length", len)
        .body(reqwest::Body::wrap_stream(res.bytes_stream()))
        .timeout(Duration::from_secs(600))
        .send()
        .await?;
    if !put.status().is_success() {
        anyhow::bail!("Pyo Storage answered {} for {}", put.status(), o.key);
    }
    Ok(true)
}

/// Files copied at once.
const PARALLEL: usize = 8;
/// Passes before the check: each copies what the one before didn't see.
const PASSES: usize = 5;

/// Moves static sites' files here from the old store, and checks them
/// (the `MoveSiteFiles` command).
pub async fn move_site_files(agent: &Agent) -> pyo_proto::CommandResult {
    match move_sites(agent).await {
        Ok(m) => {
            tracing::info!(files = m.files, copied = m.copied, "static sites' files are in Pyo Storage");
            pyo_proto::CommandResult {
                ok: true,
                message: Some(format!(
                    "{} files are in Pyo Storage ({} copied now).",
                    m.files, m.copied
                )),
                logs: vec![],
                data: serde_json::to_value(&m).ok(),
            }
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "couldn't move static sites' files to Pyo Storage");
            crate::failed(plain(
                &e,
                "Couldn't copy the static sites' files to Pyo Storage. The old store stays in use, and Pyo tries again in 6 hours.",
            ))
        }
    }
}

async fn move_sites(agent: &Agent) -> anyhow::Result<pyo_proto::SitesMoved> {
    use futures::StreamExt;
    let _moving = moving().lock().await;
    if !installed(&agent.kube).await? || !report().ready {
        return Err(Plain("Pyo Storage isn't set up on this cluster yet.".into()).into());
    }
    // Nothing to move.
    if !sitestore::installed(&agent.kube).await? {
        return Ok(pyo_proto::SitesMoved {
            version: STORAGE_VERSION,
            verified: true,
            ..Default::default()
        });
    }
    // The builders' key reads and writes both; pyo-static's reads both.
    let write = sitestore::write_key(&agent.kube).await?;
    let read = sitestore::read_key(&sitestore::store_keys(&agent.kube).await?);
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let (old, new) = (
        pyo_proto::system::static_store_url(),
        pyo_proto::system::storage_url(),
    );
    let mut copied = 0u64;
    for _ in 0..PASSES {
        let from = list(&http, &old, STORAGE_SITES_BUCKET, &write).await?;
        let to = list(&http, &new, STORAGE_SITES_BUCKET, &write).await?;
        // Owned, so each copy's future borrows nothing of the stream's
        // items (rustc can't prove that Send for every lifetime).
        let todo: Vec<s3::Listed> = missing(&from, &to).into_iter().cloned().collect();
        if todo.is_empty() {
            break;
        }
        let (h, from_url, to_url, w) = (&http, &old, &new, &write);
        let results: Vec<anyhow::Result<bool>> = futures::stream::iter(todo)
            .map(move |o| async move { copy(h, from_url, to_url, &o, w).await })
            .buffer_unordered(PARALLEL)
            .collect()
            .await;
        for r in results {
            if r? {
                copied += 1;
            }
        }
    }
    // The check, with pyo-static's key on Pyo Storage.
    let from = list(&http, &old, STORAGE_SITES_BUCKET, &write).await?;
    let to = list(&http, &new, STORAGE_SITES_BUCKET, &read).await?;
    let left = missing(&from, &to);
    if let Some(first) = left.first() {
        tracing::warn!(missing = left.len(), files = from.len(), first = %first.key, "files differ after the copy");
        return Err(Plain(format!(
            "{} of {} files didn't copy to Pyo Storage as they are. The old store stays in use, and Pyo tries again in 6 hours.",
            left.len(),
            from.len()
        ))
        .into());
    }
    Ok(pyo_proto::SitesMoved {
        version: STORAGE_VERSION,
        files: from.len() as u64,
        bytes: from.iter().map(|o| o.size).sum(),
        copied,
        verified: true,
    })
}

// ── File imports ───────────────────────────────────────────────────────────

/// The imports bucket's address and the agent's key to it.
async fn imports(kube: &kube::Client) -> anyhow::Result<(reqwest::Client, String, Key)> {
    if !installed(kube).await? || !report().ready {
        return Err(Plain("Pyo Storage isn't set up on this cluster yet. Try again in a minute.".into()).into());
    }
    let key = imports_key(&keys(kube).await?);
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    Ok((http, pyo_proto::system::storage_url(), key))
}

/// A request to an upload's object in the imports bucket.
fn import_request(
    http: &reqwest::Client,
    method: reqwest::Method,
    base: &str,
    upload_id: &str,
    query: &[(&str, &str)],
    payload_sha256: &str,
    key: &Key,
) -> reqwest::RequestBuilder {
    let (url, headers) = s3::signed_query(
        method.as_str(),
        base,
        STORAGE_IMPORTS_BUCKET,
        &pyo_proto::system::storage_import_object(upload_id),
        query,
        payload_sha256,
        REGION,
        key,
    );
    headers
        .into_iter()
        .fold(http.request(method, url), |r, (k, v)| r.header(k, v))
}

/// The store's answer, or why it refused.
async fn checked(res: reqwest::Response, what: &str) -> anyhow::Result<reqwest::Response> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    anyhow::bail!(
        "Pyo Storage answered {status} to {what}: {}",
        text.chars().take(200).collect::<String>()
    )
}

/// A message meant for people, shown as it is. Any other error (the
/// store's status, its XML, a connection's) goes only to this agent's log,
/// and people get a plain message instead.
#[derive(Debug)]
struct Plain(String);

impl std::fmt::Display for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Plain {}

/// What people see of an error: its plain message, else `fallback`.
fn plain(e: &anyhow::Error, fallback: &str) -> String {
    e.chain()
        .find_map(|c| c.downcast_ref::<Plain>())
        .map_or_else(|| fallback.to_owned(), |p| p.0.clone())
}

/// A step of an import's upload (the `ImportFile` command).
pub async fn import_file(agent: &Agent, step: pyo_proto::ImportFileStep) -> pyo_proto::CommandResult {
    match import_step(agent, &step).await {
        Ok(data) => pyo_proto::CommandResult {
            ok: true,
            message: None,
            logs: vec![],
            data: Some(data),
        },
        Err(e) => {
            tracing::info!(upload = %step.upload_id, error = %format!("{e:#}"), "an import's upload step failed");
            crate::failed(plain(&e, "Pyo Storage couldn't store the file. Try again."))
        }
    }
}

async fn import_step(agent: &Agent, step: &pyo_proto::ImportFileStep) -> anyhow::Result<Value> {
    use pyo_proto::ImportFilePart;
    use sha2::Digest;
    let (http, base, key) = imports(&agent.kube).await?;
    let id = step.upload_id.as_str();
    match &step.step {
        ImportFilePart::Start => {
            let res = import_request(&http, reqwest::Method::POST, &base, id, &[("uploads", "")], s3::EMPTY_SHA256, &key)
                .timeout(Duration::from_secs(60))
                .send()
                .await?;
            let xml = checked(res, "starting the upload").await?.text().await?;
            let multipart = s3::upload_id_of(&xml)
                .ok_or_else(|| anyhow::anyhow!("Pyo Storage gave no upload id"))?;
            Ok(json!({ "multipart": multipart }))
        }
        ImportFilePart::Part {
            session_id,
            multipart,
            number,
            size,
            sha256,
        } => {
            let body = receive(agent, session_id, *size).await?;
            let got = hex::encode(sha2::Sha256::digest(&body));
            if body.len() as u64 != *size || !got.eq_ignore_ascii_case(sha256) {
                return Err(Plain(format!("Part {} arrived damaged. Send it again.", number.saturating_sub(1))).into());
            }
            let n = number.to_string();
            let res = import_request(
                &http,
                reqwest::Method::PUT,
                &base,
                id,
                &[("partNumber", n.as_str()), ("uploadId", multipart.as_str())],
                &got,
                &key,
            )
            .header("content-length", body.len())
            .body(body)
            .timeout(Duration::from_secs(600))
            .send()
            .await?;
            let res = checked(res, "a part").await?;
            let etag = res
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            Ok(json!({ "etag": etag }))
        }
        ImportFilePart::Complete { multipart, etags } => {
            let body = s3::complete_body(etags);
            let sha = hex::encode(sha2::Sha256::digest(body.as_bytes()));
            let res = import_request(&http, reqwest::Method::POST, &base, id, &[("uploadId", multipart.as_str())], &sha, &key)
                .body(body)
                .timeout(Duration::from_secs(600))
                .send()
                .await?;
            checked(res, "joining the parts").await?;
            Ok(json!({}))
        }
    }
}

/// The most a part may be: Pyo's parts are smaller.
const MAX_PART: u64 = 64 << 20;

/// A part's bytes, from the socket Pyo sends them on: binary frames, then
/// a text frame "end".
async fn receive(agent: &Agent, session_id: &str, size: u64) -> anyhow::Result<Vec<u8>> {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    anyhow::ensure!(size <= MAX_PART, "a part of {size} bytes is too big");
    let mut ws = agent
        .api
        .socket(&format!("/database-imports/transfers/{session_id}"))
        .await?;
    let mut body: Vec<u8> = Vec::with_capacity(size as usize);
    let read = async {
        while let Some(m) = ws.next().await {
            match m? {
                Message::Binary(b) => {
                    if (body.len() + b.len()) as u64 > size {
                        anyhow::bail!("the part is bigger than it should be");
                    }
                    body.extend_from_slice(&b);
                }
                Message::Text(t) if t.as_str() == "end" => return Ok(()),
                Message::Close(_) => break,
                _ => {}
            }
        }
        anyhow::bail!("the upload broke off")
    };
    tokio::time::timeout(Duration::from_secs(300), read)
        .await
        .map_err(|_| anyhow::anyhow!("the upload stalled"))??;
    let _ = ws.close(None).await;
    Ok(body)
}

/// An import's dump goes: its unfinished upload's parts, and its file
/// (the `DeleteImportFile` command).
pub async fn delete_import(agent: &Agent, upload_id: &str, multipart: &str) -> anyhow::Result<String> {
    // Without Pyo Storage there's nothing to delete.
    if !installed(&agent.kube).await? {
        return Ok("Nothing to delete.".into());
    }
    let (http, base, key) = imports(&agent.kube).await?;
    let gone = |r: &reqwest::Response| r.status().is_success() || r.status() == reqwest::StatusCode::NOT_FOUND;
    if !multipart.is_empty() {
        let r = import_request(&http, reqwest::Method::DELETE, &base, upload_id, &[("uploadId", multipart)], s3::EMPTY_SHA256, &key)
            .timeout(Duration::from_secs(60))
            .send()
            .await?;
        anyhow::ensure!(gone(&r), "Pyo Storage answered {} to dropping the upload", r.status());
    }
    let r = import_request(&http, reqwest::Method::DELETE, &base, upload_id, &[], s3::EMPTY_SHA256, &key)
        .timeout(Duration::from_secs(60))
        .send()
        .await?;
    anyhow::ensure!(gone(&r), "Pyo Storage answered {} to deleting the file", r.status());
    Ok(format!("Deleted the import's file {upload_id}."))
}

/// How long the import's Job may read its dump with the presigned URL.
const DUMP_URL_SECS: u64 = 24 * 3600;

/// An import's Secret value naming a dump in Pyo Storage
/// (`$PYO_STORAGE/<object>`, from Pyo's database_imports.rs): a presigned
/// URL to read it, from inside the cluster. Any other value as it is.
pub async fn presigned_dump(kube: &kube::Client, v: &str) -> anyhow::Result<String> {
    let Some(object) = v.strip_prefix(pyo_proto::system::STORAGE_DUMP_PREFIX) else {
        return Ok(v.to_owned());
    };
    let key = imports_key(&keys(kube).await?);
    Ok(s3::presigned_get(
        &pyo_proto::system::storage_url(),
        STORAGE_IMPORTS_BUCKET,
        object,
        REGION,
        &key,
        pyo_proto::now_ms(),
        DUMP_URL_SECS,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_never_see_the_stores_own_words() {
        // The store's status and XML stay in the log.
        let raw = anyhow::anyhow!(
            "Pyo Storage answered 500 Internal Server Error to starting the upload: <?xml version=\"1.0\"?><Error><Code>InternalError</Code></Error>"
        );
        let m = plain(&raw, "Pyo Storage couldn't store the file. Try again.");
        assert_eq!(m, "Pyo Storage couldn't store the file. Try again.");
        assert!(!m.contains('<') && !m.contains("500"));
        // A plain message is shown as it is, also with context around it.
        let ours = anyhow::Error::from(Plain("Part 3 arrived damaged. Send it again.".into())).context("a step");
        assert_eq!(plain(&ours, "x"), "Part 3 arrived damaged. Send it again.");
    }

    fn o(key: &str, size: u64, etag: &str) -> s3::Listed {
        s3::Listed {
            key: key.into(),
            size,
            etag: etag.into(),
        }
    }

    #[test]
    fn only_files_that_arent_there_as_they_are_are_copied() {
        let from = [
            o("sites/d1/index.html", 10, "aa"),
            o("sites/d1/app.js", 20, "bb"),
            o("sites/d1/big.bin", 30, "cc-2"),
            o("sites/d2/index.html", 5, "dd"),
        ];
        let to = [
            o("sites/d1/index.html", 10, "aa"),
            // Damaged on the way: copied again.
            o("sites/d1/app.js", 20, "xx"),
            // Uploaded in parts: its ETag isn't its MD5, the size says.
            o("sites/d1/big.bin", 30, "ee"),
            // Only here (a new folder): left alone.
            o("sites/d3/index.html", 1, "ff"),
        ];
        let keys: Vec<&str> = missing(&from, &to).iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, ["sites/d1/app.js", "sites/d2/index.html"]);
        assert!(missing(&from, &from).is_empty());
        assert!(missing(&[], &to).is_empty());
        assert!(!same(&o("k", 1, "a-2"), &o("k", 2, "a-2")), "sizes differ");
    }

    #[test]
    fn its_secrets_are_made_here_and_fill_its_admin_secret() {
        let keys = fresh_keys();
        assert_eq!(keys["rpc-secret"].as_str().unwrap().len(), 64);
        assert_eq!(keys["admin-token"].as_str().unwrap().len(), 64);
        let k = imports_key(&keys);
        assert!(k.id.starts_with("GK") && k.secret.len() == 64);
        assert_eq!(
            admin_secret(&keys),
            json!({ "rpc-secret": keys["rpc-secret"], "admin-token": keys["admin-token"] })
        );
        // Before the keeper's first look: this agent's version, not ready.
        let r = report();
        assert_eq!((r.version, r.ready), (STORAGE_VERSION, false));
        assert!(pause(false) < pause(true));
    }
}
