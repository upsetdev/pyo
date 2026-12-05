//! Pyo Storage: each cluster's own object store (pyo-proto system.rs
//! `STORAGE_*`), one Garage in `pyo-storage`, run by the cluster's agent
//! (pyo-agent's storage.rs). Pyo keeps no files of it: they stay on the
//! cluster.
//!
//! - It's installed the first time the cluster needs it ([`ensure`]: a
//!   file import, a static site's files on a Pyo with no store of its
//!   own), once the cluster's install lets its namespace in, and kept
//!   current each heartbeat ([`heartbeat`]). It's never removed.
//! - It takes files once its bundle runs and the agent set its buckets up
//!   (the heartbeat's `storage.ready`). Until then a request that needs it
//!   gets a plain "starting" answer ([`Ready::error`]).
//! - The agent reports the free disk under it each heartbeat. Local-path
//!   volumes don't hold to their size, so that's the server's free disk.
//!
//! Static sites on a Pyo with no store of its own (sites.rs) keep their
//! files here. Pyo Static's bundle then comes without a store
//! ([`static_store`]), and builders put new folders here
//! ([`site_storage`]). A cluster whose agent is older than Pyo Storage, or
//! that still has the old store beside `pyo-static`, keeps that store.

use axum::http::StatusCode;
use sqlx::{Postgres, Transaction};

use crate::error::{ApiError, ApiResult};

/// Where Pyo Storage is on a cluster, for something that needs it.
#[derive(Debug, Clone, PartialEq)]
pub enum Ready {
    /// The agent is older than Pyo Storage.
    OldAgent,
    /// The cluster's install must be updated by its connect command first.
    NeedsConnect,
    /// The cluster's install is updating: it lets Pyo Storage in after.
    WaitingForInstall,
    /// Installed, not set up yet.
    Starting,
    /// It couldn't be installed (tried again by itself).
    Failed(String),
    /// It takes files: the free and total bytes of its disk.
    Ready { free: u64, total: u64 },
}

/// What a cluster's row, bundle and last heartbeat say about Pyo Storage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    /// The agent's `storage.version` (0: older than Pyo Storage).
    pub agent: u32,
    /// The cluster's install state ("current", "roles", "outdated"…).
    pub install: String,
    /// Its install lets this Pyo's bundles in (bundles.rs `install_current`).
    pub install_ok: bool,
    /// Its bundle's row state, when there is one.
    pub bundle: Option<String>,
    pub message: String,
    /// The bundle's workloads run (bundles.rs `ready_on`).
    pub running: bool,
    /// The agent set its buckets up.
    pub set_up: bool,
    pub free: u64,
    pub total: u64,
}

/// Where Pyo Storage is, from the facts.
pub fn readiness(f: &Facts) -> Ready {
    if f.agent < pyo_proto::STORAGE_VERSION {
        return Ready::OldAgent;
    }
    match f.bundle.as_deref() {
        None if f.install == "outdated" => Ready::NeedsConnect,
        None if !f.install_ok => Ready::WaitingForInstall,
        None => Ready::Starting,
        Some("failed") => Ready::Failed(f.message.clone()),
        Some(_) if f.running && f.set_up => Ready::Ready {
            free: f.free,
            total: f.total,
        },
        Some(_) => Ready::Starting,
    }
}

impl Ready {
    /// What a request that needs it gets while it can't take files: a
    /// plain sentence that says what to do.
    pub fn error(&self) -> Option<ApiError> {
        let unavailable = |m: &str| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, m);
        match self {
            Ready::Ready { .. } => None,
            Ready::OldAgent => Some(ApiError::conflict(
                "This cluster's agent is too old for Pyo Storage. Update the agent first, then try again.",
            )),
            Ready::NeedsConnect => Some(ApiError::conflict(
                "Pyo Storage needs this cluster's newer install. Run the cluster's connect command again, then try again.",
            )),
            Ready::WaitingForInstall => Some(unavailable(
                "Pyo Storage waits for this cluster's install to update. Try again in a few minutes.",
            )),
            Ready::Starting => Some(unavailable(STARTING)),
            Ready::Failed(why) => {
                let m = if why.is_empty() {
                    "Pyo Storage couldn't start on this cluster. Pyo tries again by itself. Try again in a few minutes.".to_owned()
                } else {
                    format!(
                        "Pyo Storage couldn't start on this cluster: {why} Pyo tries again by itself. Try again in a few minutes."
                    )
                };
                Some(unavailable(m.as_str()))
            }
        }
    }
}

/// What a request gets while Pyo Storage comes up.
pub const STARTING: &str = "Pyo Storage is starting on this cluster. Try again in a minute.";

/// The facts about Pyo Storage on a cluster.
pub async fn facts(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<Facts> {
    type Row = (
        Option<i32>,
        Option<bool>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT (c.capabilities->'storage'->>'version')::int, (c.capabilities->'storage'->>'ready')::boolean,
                (c.capabilities->'storage'->>'freeBytes')::bigint, (c.capabilities->'storage'->>'totalBytes')::bigint,
                b.state, b.message
           FROM pyo.clusters c LEFT JOIN pyo.cluster_bundles b ON b.cluster_id = c.id AND b.bundle = $2
          WHERE c.id = $1",
    )
    .bind(cluster_id)
    .bind(pyo_proto::bundles::STORAGE_ID)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((agent, set_up, free, total, bundle, message)) = row else {
        return Err(ApiError::not_found("Cluster"));
    };
    let install = crate::install::state_of(&mut **tx, cluster_id).await?;
    let install_ok = crate::bundles::install_current(tx, cluster_id).await?;
    let running = bundle.is_some()
        && crate::bundles::ready_on(tx, cluster_id, pyo_proto::bundles::STORAGE_ID).await?;
    Ok(Facts {
        agent: agent.unwrap_or(0).max(0) as u32,
        install,
        install_ok,
        bundle,
        message: message.unwrap_or_default(),
        running,
        set_up: set_up.unwrap_or(false),
        free: free.unwrap_or(0).max(0) as u64,
        total: total.unwrap_or(0).max(0) as u64,
    })
}

/// Pyo Storage for something on the cluster that needs it: installed when
/// it isn't (and the agent and install can take it), and where it is.
pub async fn ensure(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<Ready> {
    let before = facts(tx, cluster_id).await?;
    if readiness(&before) == Ready::OldAgent {
        return Ok(Ready::OldAgent);
    }
    crate::bundles::sync_storage(tx, cluster_id, true).await?;
    Ok(readiness(&facts(tx, cluster_id).await?))
}

/// Which of Pyo Static's bundles a cluster gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticStore {
    /// Files read through Pyo, from its own store: no store on the cluster.
    Pyo,
    /// The old store beside `pyo-static` (Garage in its bundle).
    Old,
    /// Pyo Storage: no store in Pyo Static's bundle.
    Storage,
}

/// Which one: Pyo's own store where it has one; else the old store while
/// the agent is older than Pyo Storage or the cluster still has it and its
/// files haven't moved (`moved`), else Pyo Storage.
pub fn static_store(pyo_has_store: bool, agent: u32, old_here: bool, moved: bool) -> StaticStore {
    if pyo_has_store {
        StaticStore::Pyo
    } else if agent < pyo_proto::STORAGE_VERSION || (old_here && !moved) {
        StaticStore::Old
    } else {
        StaticStore::Storage
    }
}

/// Pyo Static's bundle of that kind, with this installation's image.
pub fn static_bundle(kind: StaticStore) -> pyo_proto::bundles::SystemBundle {
    let image = pyo_proto::system::static_image_from_env();
    match kind {
        StaticStore::Pyo => pyo_proto::bundles::static_bundle(&image, false),
        StaticStore::Old => pyo_proto::bundles::static_bundle(&image, true),
        StaticStore::Storage => pyo_proto::bundles::static_bundle_on_storage(&image),
    }
}

/// What a cluster's row and Pyo Static's bundle say: the agent's
/// `storage.version`, whether the old store is there (in the bundle's
/// objects, not being removed), and the bundle's version and state.
async fn static_facts(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
) -> ApiResult<(u32, bool, Option<(String, String)>)> {
    let row: Option<(Option<i32>, Option<String>, Option<String>, bool)> = sqlx::query_as(
        "SELECT (c.capabilities->'storage'->>'version')::int, b.version, b.state,
                coalesce(b.state <> 'removing' AND EXISTS (SELECT 1 FROM jsonb_array_elements(b.objects) o
                  WHERE o->>'kind' = 'StatefulSet' AND o->>'name' = $3), false)
           FROM pyo.clusters c LEFT JOIN pyo.cluster_bundles b ON b.cluster_id = c.id AND b.bundle = $2
          WHERE c.id = $1",
    )
    .bind(cluster_id)
    .bind(pyo_proto::bundles::STATIC_ID)
    .bind(pyo_proto::system::STATIC_STORE_NAME)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((agent, version, state, old_here)) = row else {
        return Err(ApiError::not_found("Cluster"));
    };
    Ok((
        agent.unwrap_or(0).max(0) as u32,
        old_here,
        version.zip(state),
    ))
}

/// Which of Pyo Static's bundles the cluster gets now.
pub async fn static_store_of(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
) -> ApiResult<StaticStore> {
    let (agent, old_here, _) = static_facts(tx, cluster_id).await?;
    let moved = false;
    Ok(static_store(
        !crate::sites::store_on_cluster(),
        agent,
        old_here,
        moved,
    ))
}

/// Whether a static build's files go to Pyo Storage: where Pyo Static runs
/// on it, or, on a cluster that still has the old store, once Pyo Storage
/// takes files and `pyo-static` there is this Pyo's (it reads Pyo Storage
/// first, then the old store). From then on nothing new goes to the old
/// store, so its files can move.
pub fn sites_to_storage(kind: StaticStore, storage_ready: bool, static_current: bool) -> bool {
    match kind {
        StaticStore::Pyo => false,
        StaticStore::Storage => true,
        StaticStore::Old => storage_ready && static_current,
    }
}

/// [`sites_to_storage`] for a build of a static site on this cluster.
pub async fn site_storage(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<bool> {
    let kind = static_store_of(tx, cluster_id).await?;
    if kind != StaticStore::Old {
        return Ok(sites_to_storage(kind, false, false));
    }
    let (_, _, bundle) = static_facts(tx, cluster_id).await?;
    let current = bundle
        .is_some_and(|(v, st)| v == static_bundle(StaticStore::Old).version && st == "applied");
    let ready = matches!(readiness(&facts(tx, cluster_id).await?), Ready::Ready { .. });
    Ok(sites_to_storage(kind, ready, current))
}

/// Each heartbeat: Pyo Storage kept current where it's installed.
pub async fn heartbeat(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<()> {
    crate::bundles::sync_storage(tx, cluster_id, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(agent: u32, bundle: Option<&str>) -> Facts {
        Facts {
            agent,
            install: "current".into(),
            install_ok: true,
            bundle: bundle.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn it_takes_files_once_it_runs_and_is_set_up() {
        assert_eq!(readiness(&facts(0, None)), Ready::OldAgent);
        assert_eq!(readiness(&facts(0, Some("applied"))), Ready::OldAgent);
        assert_eq!(readiness(&facts(1, None)), Ready::Starting);
        let mut f = facts(1, None);
        f.install_ok = false;
        f.install = "updating".into();
        assert_eq!(readiness(&f), Ready::WaitingForInstall);
        f.install = "outdated".into();
        assert_eq!(readiness(&f), Ready::NeedsConnect);
        let mut f = facts(1, Some("applied"));
        f.running = true;
        assert_eq!(readiness(&f), Ready::Starting, "not set up yet");
        f.set_up = true;
        f.free = 5;
        f.total = 9;
        assert_eq!(readiness(&f), Ready::Ready { free: 5, total: 9 });
        let mut f = facts(1, Some("failed"));
        f.message = "Couldn't pull the image.".into();
        assert_eq!(readiness(&f), Ready::Failed("Couldn't pull the image.".into()));
    }

    #[test]
    fn pyo_static_moves_to_pyo_storage_only_when_it_may() {
        use StaticStore::*;
        // Pyo's own store: always that.
        assert_eq!(static_store(true, 1, false, false), Pyo);
        // An agent older than Pyo Storage keeps the old store.
        assert_eq!(static_store(false, 0, false, false), Old);
        assert_eq!(static_store(false, 0, true, true), Old);
        // A new cluster: Pyo Storage straight away.
        assert_eq!(static_store(false, 1, false, false), Storage);
        // One with the old store: kept until its files moved.
        assert_eq!(static_store(false, 1, true, false), Old);
        assert_eq!(static_store(false, 1, true, true), Storage);

        assert!(!sites_to_storage(Pyo, true, true));
        assert!(sites_to_storage(Storage, false, false));
        assert!(!sites_to_storage(Old, false, true), "Pyo Storage not ready");
        assert!(!sites_to_storage(Old, true, false), "an older pyo-static");
        assert!(sites_to_storage(Old, true, true));
    }

    #[test]
    fn what_a_request_gets_meanwhile_is_plain() {
        assert!(Ready::Ready { free: 1, total: 1 }.error().is_none());
        assert_eq!(
            Ready::Starting.error().unwrap().status,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(Ready::Starting.error().unwrap().message, STARTING);
        assert_eq!(Ready::OldAgent.error().unwrap().status, StatusCode::CONFLICT);
        assert!(
            Ready::OldAgent
                .error()
                .unwrap()
                .message
                .contains("Update the agent first")
        );
        for r in [
            Ready::OldAgent,
            Ready::NeedsConnect,
            Ready::WaitingForInstall,
            Ready::Starting,
            Ready::Failed(String::new()),
        ] {
            let m = r.error().unwrap().message;
            assert!(!m.contains(';') && !m.contains(" - "), "{m}");
        }
    }
}
