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
//!
//! A cluster with the old store moves its files here once
//! (`pyo.cluster_storage`, [`next_step`] each heartbeat):
//!
//! 1. Pyo Storage is installed (once the cluster's install lets it in)
//!    and set up, and `pyo-static` there is this Pyo's, which reads Pyo
//!    Storage first and the old store after.
//! 2. From then on builders put new folders into Pyo Storage, and the
//!    agent copies every file of the old store over and checks each one
//!    (`MoveSiteFiles`): same name, size and ETag, read with `pyo-static`'s
//!    key. A failed check stops here, and the old store stays in use.
//! 3. An hour later, once no build that started before step 2 still runs
//!    (it may write to the old store), the agent runs the same copy and
//!    check again.
//! 4. Only when that one checks out too does Pyo Static's bundle go out
//!    without the old store, which the agent then deletes. Its volume
//!    stays until Pyo Static is removed.
//!
//! Only an agent that knows Pyo Storage answers `MoveSiteFiles`, and Pyo
//! takes only its answer for the command it waits for ([`finished`]). An
//! older agent keeps the old store whatever the move's state
//! ([`static_store`]).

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
    Up { free: u64, total: u64 },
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
        Some(_) if f.running && f.set_up => Ready::Up {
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
            Ready::Up { .. } => None,
            Ready::OldAgent => Some(ApiError::conflict(
                "This cluster's agent is too old for Pyo Storage. Update the agent first, then try again.",
            )),
            Ready::NeedsConnect => Some(ApiError::conflict(
                "Pyo Storage needs this cluster's newer install. Run the cluster's connect command again, then try again.",
            )),
            Ready::WaitingForInstall => Some(unavailable(
                "Pyo Storage waits for this cluster's install to update. Try again once the update finishes.",
            )),
            Ready::Starting => Some(unavailable(STARTING)),
            Ready::Failed(why) => {
                // Kubernetes' own words stay out of it.
                let why = from_agent(Some(why), "");
                let m = if why.is_empty() {
                    "Pyo Storage couldn't start on this cluster. Pyo keeps trying to start it. Try again once it runs.".to_owned()
                } else {
                    format!(
                        "Pyo Storage couldn't start on this cluster: {why} Pyo keeps trying to start it. Try again once it runs."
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
/// The agent's storage version, the static bundle's version and state, and
/// whether its old store is there.
type StaticRow = (Option<i32>, Option<String>, Option<String>, bool);

/// `storage.version`, whether the old store is there (in the bundle's
/// objects, not being removed), and the bundle's version and state.
async fn static_facts(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
) -> ApiResult<(u32, bool, Option<(String, String)>)> {
    let row: Option<StaticRow> = sqlx::query_as(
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
    let moved = move_state(tx, cluster_id).await? == Move::Moved;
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
/// Once the move started, always Pyo Storage: nothing new may go to the
/// old store after its files are copied.
pub async fn site_storage(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<bool> {
    let kind = static_store_of(tx, cluster_id).await?;
    if kind != StaticStore::Old {
        return Ok(sites_to_storage(kind, false, false));
    }
    if move_state(tx, cluster_id).await? != Move::NotStarted {
        return Ok(true);
    }
    let (_, _, bundle) = static_facts(tx, cluster_id).await?;
    let current = bundle
        .is_some_and(|(v, st)| v == static_bundle(StaticStore::Old).version && st == "applied");
    let ready = matches!(readiness(&facts(tx, cluster_id).await?), Ready::Up { .. });
    Ok(sites_to_storage(kind, ready, current))
}

/// Each heartbeat: Pyo Storage kept current where it's installed, and the
/// cluster's static sites' files moved into it where they aren't yet.
pub async fn heartbeat(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<()> {
    crate::bundles::sync_storage(tx, cluster_id, false).await?;
    move_tick(tx, cluster_id).await
}

// ── Moving a cluster's static sites' files ─────────────────────────────────

/// Where a cluster's move is (`pyo.cluster_storage.sites_move`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    NotStarted,
    /// The first copy and check runs.
    Copying,
    /// It checked out: new folders go to Pyo Storage, the old store stays.
    Copied,
    /// The last copy and check before the old store goes.
    Finishing,
    /// The files are in Pyo Storage; the old store goes.
    Moved,
    /// A copy or check failed: the old store stays in use.
    Failed,
}

impl Move {
    pub fn parse(s: &str) -> Self {
        match s {
            "copying" => Move::Copying,
            "copied" => Move::Copied,
            "finishing" => Move::Finishing,
            "moved" => Move::Moved,
            "failed" => Move::Failed,
            _ => Move::NotStarted,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Move::NotStarted => "",
            Move::Copying => "copying",
            Move::Copied => "copied",
            Move::Finishing => "finishing",
            Move::Moved => "moved",
            Move::Failed => "failed",
        }
    }
}

/// What the next step of a move depends on.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveFacts {
    pub state: Move,
    /// The agent's `storage.version`.
    pub agent: u32,
    /// The old store is in Pyo Static's bundle (and not being removed).
    pub old_here: bool,
    /// Pyo Storage takes files.
    pub storage_ready: bool,
    /// `pyo-static` there is this Pyo's: it reads Pyo Storage first.
    pub static_current: bool,
    /// Seconds since the move's last change.
    pub since: i64,
    /// Builds still running that started before new folders went to Pyo
    /// Storage: they may write to the old store.
    pub old_builds: i64,
}

/// What to do next in a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Wait,
    /// Copy and check, the first time (or again after a failure).
    Copy,
    /// The last copy and check, before the old store goes.
    FinalCopy,
}

/// How long new folders go to Pyo Storage, the old store still there,
/// before the last copy.
pub const SETTLE_SECS: i64 = 3600;
/// How long after a failure the move starts again.
pub const RETRY_SECS: i64 = 6 * 3600;
/// A copy whose answer never came (the agent restarted) is sent again.
pub const STUCK_SECS: i64 = 6 * 3600;

/// The next step: nothing unless the agent knows Pyo Storage, the old store
/// is there and Pyo Storage takes files. The first copy once `pyo-static`
/// reads Pyo Storage; the last an hour after the first checked out, with no
/// build left that may still write to the old store.
pub fn next_step(f: &MoveFacts) -> Step {
    if f.agent < pyo_proto::STORAGE_VERSION || !f.old_here || !f.storage_ready {
        return Step::Wait;
    }
    match f.state {
        Move::NotStarted if f.static_current => Step::Copy,
        Move::Failed if f.since >= RETRY_SECS => Step::Copy,
        Move::Copying if f.since >= STUCK_SECS => Step::Copy,
        Move::Copied if f.since >= SETTLE_SECS && f.old_builds == 0 => Step::FinalCopy,
        Move::Finishing if f.since >= STUCK_SECS => Step::FinalCopy,
        _ => Step::Wait,
    }
}

/// The move after the agent's answer to the copy it waits for: copied
/// (first copy) or moved (last copy) only when the agent knows Pyo Storage
/// and checked every file out. Anything else stops it, the old store kept.
pub fn after(state: Move, ok: bool, moved: Option<&pyo_proto::SitesMoved>) -> Move {
    let good = ok
        && moved.is_some_and(|m| m.verified && m.version >= pyo_proto::STORAGE_VERSION);
    match (state, good) {
        (Move::Copying, true) => Move::Copied,
        (Move::Finishing, true) => Move::Moved,
        (Move::Copying | Move::Finishing, false) => Move::Failed,
        (s, _) => s,
    }
}

/// Where a cluster's move is.
pub async fn move_state(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<Move> {
    let s: Option<String> =
        sqlx::query_scalar("SELECT sites_move FROM pyo.cluster_storage WHERE cluster_id = $1")
            .bind(cluster_id)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(Move::parse(s.as_deref().unwrap_or("")))
}

/// A heartbeat's turn of a cluster's move (see the module's steps).
async fn move_tick(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<()> {
    if !crate::sites::store_on_cluster() {
        return Ok(());
    }
    let (agent, old_here, bundle) = static_facts(tx, cluster_id).await?;
    if agent < pyo_proto::STORAGE_VERSION || !old_here {
        return Ok(());
    }
    let row: Option<(String, i64, i64)> = sqlx::query_as(
        "SELECT s.sites_move, extract(epoch FROM now() - s.updated_at)::bigint,
                (SELECT count(*) FROM pyo.build_jobs j JOIN pyo.deployments d ON d.id = j.deployment_id
                  WHERE d.cluster_id = s.cluster_id AND j.status = 'running'
                    AND coalesce(j.started_at, j.created_at) < coalesce(s.sites_at, now()))
           FROM pyo.cluster_storage s WHERE s.cluster_id = $1",
    )
    .bind(cluster_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (state, since, old_builds) = row
        .map(|(st, since, n)| (Move::parse(&st), since, n))
        .unwrap_or((Move::NotStarted, 0, 0));
    if state == Move::Moved {
        return Ok(());
    }
    // Pyo Storage, installed for the move; pyo-static brought to this
    // Pyo's (an update that waits for a site's change otherwise).
    let ready = matches!(ensure(tx, cluster_id).await?, Ready::Up { .. });
    let old_version = static_bundle(StaticStore::Old).version;
    let static_current = bundle
        .as_ref()
        .is_some_and(|(v, st)| *v == old_version && st == "applied");
    if bundle.as_ref().is_some_and(|(v, _)| *v != old_version)
        && crate::sites::wanted(tx, cluster_id).await?
    {
        crate::sites::sync(tx, cluster_id).await?;
    }
    let step = next_step(&MoveFacts {
        state,
        agent,
        old_here,
        storage_ready: ready,
        static_current,
        since,
        old_builds,
    });
    let next = match step {
        Step::Wait => return Ok(()),
        Step::Copy => Move::Copying,
        Step::FinalCopy => Move::Finishing,
    };
    let command = crate::deploy::enqueue(tx, cluster_id, pyo_proto::Command::MoveSiteFiles {}).await?;
    sqlx::query(
        "INSERT INTO pyo.cluster_storage (cluster_id, sites_move, command_id, sites_at) VALUES ($1, $2, $3, now())
         ON CONFLICT (cluster_id) DO UPDATE SET sites_move = $2, command_id = $3, message = '',
                sites_at = coalesce(pyo.cluster_storage.sites_at, now()), updated_at = now()",
    )
    .bind(cluster_id)
    .bind(next.as_str())
    .bind(&command)
    .execute(&mut **tx)
    .await?;
    tracing::info!(cluster = cluster_id, step = next.as_str(), "moving static sites' files to Pyo Storage");
    Ok(())
}

/// The agent answered a command (or it couldn't be sent): a move's copy
/// moves it on, when it's the one the move waits for.
pub async fn finished(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    command_id: &str,
    command: &serde_json::Value,
    r: &pyo_proto::CommandResult,
) -> ApiResult<()> {
    if command["kind"] != serde_json::json!("move_site_files") {
        return Ok(());
    }
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT sites_move, command_id FROM pyo.cluster_storage WHERE cluster_id = $1 FOR UPDATE",
    )
    .bind(cluster_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((state, waits_for)) = row else {
        return Ok(());
    };
    if waits_for.as_deref() != Some(command_id) {
        return Ok(());
    }
    let state = Move::parse(&state);
    let moved: Option<pyo_proto::SitesMoved> = r
        .data
        .clone()
        .and_then(|d| serde_json::from_value(d).ok());
    let next = after(state, r.ok, moved.as_ref());
    if next == state {
        return Ok(());
    }
    let why = if next == Move::Failed {
        from_agent(
            r.message.as_deref(),
            "Couldn't copy the static sites' files to Pyo Storage. The old store stays in use, and Pyo tries again in 6 hours.",
        )
    } else {
        String::new()
    };
    sqlx::query(
        "UPDATE pyo.cluster_storage SET sites_move = $2, message = $3, updated_at = now(),
                copied_at = CASE WHEN $2 = 'copied' THEN now() ELSE copied_at END,
                moved_at = CASE WHEN $2 = 'moved' THEN now() ELSE moved_at END
          WHERE cluster_id = $1",
    )
    .bind(cluster_id)
    .bind(next.as_str())
    .bind(&why)
    .execute(&mut **tx)
    .await?;
    let (team_id, name): (String, String) =
        sqlx::query_as("SELECT team_id, name FROM pyo.clusters WHERE id = $1")
            .bind(cluster_id)
            .fetch_one(&mut **tx)
            .await?;
    let said = match next {
        Move::Moved => Some((
            "success",
            format!("Moved static sites' files to Pyo Storage on {name}"),
        )),
        Move::Failed => Some((
            "warning",
            format!(
                "Couldn't move static sites' files to Pyo Storage on {name}: {why} The old store stays in use, and Pyo tries again in 6 hours."
            ),
        )),
        _ => None,
    };
    if let Some((status, title)) = said {
        crate::ops::log_activity(
            tx,
            &team_id,
            "Pyo",
            "cluster.updated",
            status,
            &title,
            serde_json::json!({ "kind": "cluster", "id": cluster_id, "label": name }),
            serde_json::json!({ "clusterId": cluster_id, "bundle": pyo_proto::bundles::STORAGE_ID }),
        )
        .await?;
    }
    // Pyo Static without the old store: the agent deletes it.
    if next == Move::Moved {
        crate::sites::sync(tx, cluster_id).await?;
    }
    Ok(())
}

/// An agent's message about Pyo Storage, as people see it. Agents send
/// plain sentences, but one that looks like a store's own words (XML, a
/// status line, a connection error) is replaced by `fallback`.
pub fn from_agent(message: Option<&str>, fallback: &str) -> String {
    let m = message.unwrap_or("").trim();
    let raw = m.is_empty()
        || m.contains('<')
        || m.contains(" answered ")
        || m.contains("error sending request")
        || m.contains("connection")
        || m.len() > 300;
    if raw { fallback.to_owned() } else { m.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_raw_words_never_reach_people() {
        let f = "Couldn't store the file on the cluster. Try again.";
        for raw in [
            "Pyo Storage answered 500 Internal Server Error to starting the upload: <?xml version=\"1.0\"?><Error/>",
            "<Error><Code>NoSuchBucket</Code></Error>",
            "error sending request for url (http://pyo-storage:3900/)",
            "",
        ] {
            assert_eq!(from_agent(Some(raw), f), f, "{raw}");
        }
        assert_eq!(from_agent(None, f), f);
        assert_eq!(
            from_agent(Some("Part 3 arrived damaged. Send it again."), f),
            "Part 3 arrived damaged. Send it again."
        );
    }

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
        assert_eq!(readiness(&f), Ready::Up { free: 5, total: 9 });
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

    fn moving(state: Move) -> MoveFacts {
        MoveFacts {
            state,
            agent: 1,
            old_here: true,
            storage_ready: true,
            static_current: true,
            since: 0,
            old_builds: 0,
        }
    }

    #[test]
    fn a_move_starts_only_when_pyo_storage_and_pyo_static_are_ready() {
        assert_eq!(next_step(&moving(Move::NotStarted)), Step::Copy);
        let mut f = moving(Move::NotStarted);
        f.agent = 0;
        assert_eq!(next_step(&f), Step::Wait, "an agent older than Pyo Storage");
        let mut f = moving(Move::NotStarted);
        f.storage_ready = false;
        assert_eq!(next_step(&f), Step::Wait);
        let mut f = moving(Move::NotStarted);
        f.static_current = false;
        assert_eq!(next_step(&f), Step::Wait, "pyo-static doesn't read Pyo Storage yet");
        let mut f = moving(Move::NotStarted);
        f.old_here = false;
        assert_eq!(next_step(&f), Step::Wait, "nothing to move");
        // A copy under way is waited for, and sent again only when stuck.
        assert_eq!(next_step(&moving(Move::Copying)), Step::Wait);
        let mut f = moving(Move::Copying);
        f.since = STUCK_SECS;
        assert_eq!(next_step(&f), Step::Copy);
    }

    #[test]
    fn the_last_copy_waits_an_hour_and_for_older_builds() {
        let mut f = moving(Move::Copied);
        f.since = SETTLE_SECS - 1;
        assert_eq!(next_step(&f), Step::Wait);
        f.since = SETTLE_SECS;
        f.old_builds = 1;
        assert_eq!(next_step(&f), Step::Wait, "a build may still write to the old store");
        f.old_builds = 0;
        assert_eq!(next_step(&f), Step::FinalCopy);
        f.storage_ready = false;
        assert_eq!(next_step(&f), Step::Wait);
        // Done, or failed: nothing until it's time to try again.
        assert_eq!(next_step(&moving(Move::Moved)), Step::Wait);
        let mut f = moving(Move::Failed);
        assert_eq!(next_step(&f), Step::Wait);
        f.since = RETRY_SECS;
        assert_eq!(next_step(&f), Step::Copy);
    }

    #[test]
    fn the_old_store_goes_only_after_two_checked_copies() {
        let good = pyo_proto::SitesMoved {
            version: 1,
            files: 3,
            bytes: 10,
            copied: 3,
            verified: true,
        };
        assert_eq!(after(Move::Copying, true, Some(&good)), Move::Copied);
        assert_eq!(after(Move::Finishing, true, Some(&good)), Move::Moved);
        // Not checked, no data (an older agent), a failure: stopped.
        let unchecked = pyo_proto::SitesMoved {
            verified: false,
            ..good.clone()
        };
        assert_eq!(after(Move::Finishing, true, Some(&unchecked)), Move::Failed);
        assert_eq!(after(Move::Finishing, true, None), Move::Failed);
        assert_eq!(after(Move::Copying, false, Some(&good)), Move::Failed);
        let old_agent = pyo_proto::SitesMoved {
            version: 0,
            ..good.clone()
        };
        assert_eq!(after(Move::Finishing, true, Some(&old_agent)), Move::Failed);
        // An answer it doesn't wait for changes nothing.
        assert_eq!(after(Move::Copied, true, Some(&good)), Move::Copied);
        assert_eq!(after(Move::NotStarted, true, Some(&good)), Move::NotStarted);
        assert_eq!(after(Move::Moved, false, None), Move::Moved);
        // Only Moved lets Pyo Static's bundle drop the old store.
        for m in [Move::NotStarted, Move::Copying, Move::Copied, Move::Finishing, Move::Failed] {
            assert_eq!(static_store(false, 1, true, m == Move::Moved), StaticStore::Old);
            assert_eq!(Move::parse(m.as_str()), m);
        }
        assert_eq!(static_store(false, 1, true, true), StaticStore::Storage);
    }

    #[test]
    fn what_a_request_gets_meanwhile_is_plain() {
        assert!(Ready::Up { free: 1, total: 1 }.error().is_none());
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
