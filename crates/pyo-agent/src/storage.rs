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

#[cfg(test)]
mod tests {
    use super::*;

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
