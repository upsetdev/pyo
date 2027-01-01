//! System bundles on a cluster: the WAF, Pyo Static and the databases
//! system, Pyo's own parts that run per cluster. One installer for all: the cluster's agent
//! applies the bundle (pyo-proto's bundles.rs; pyo-agent's bundles.rs), and
//! its state lives in `pyo.cluster_bundles`, one row per installed bundle.
//!
//! - The WAF: installed when the first service on the cluster turns its
//!   WAF on, removed when the last one turns it off or is deleted
//!   (`sync_waf`, from firewall.rs's `sync`), with the installation's
//!   images, and updated when they change.
//! - Pyo Static: the same, while the cluster has a static site
//!   (`sync_static`, from sites.rs's `sync`). Its sites' files are in Pyo
//!   Storage, or the old store in its own bundle (storage.rs).
//! - Outbound servers: there while a service on the cluster has one
//!   (`sync_outbound`), removed once none has and its servers are clean
//!   again (`outbound_heartbeat`, from outbound_server.rs).
//! - Databases: set up on a cluster when a team makes its first database
//!   there, and updated with Pyo (`sync_databases`, every heartbeat). Never
//!   removed.
//! - Pyo Storage: installed the first time the cluster needs it (a static
//!   site's files, a file import), kept current each heartbeat, and never
//!   removed (`sync_storage`, from storage.rs).

use std::collections::{BTreeMap, HashMap, HashSet};

use pyo_proto::{
    Command,
    bundles::{
        BundleReport, DATABASES_ID, OUTBOUND_ID, ObjectRef, POLICY_REFUSED, ReadyCheck, STATIC_ID, STORAGE_ID,
        SystemBundle, WAF_ID, never_pruned,
    },
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{deploy, error::ApiResult, ops::log_activity};

/// The WAF's bundle, with this installation's images.
fn waf_bundle() -> SystemBundle {
    pyo_proto::bundles::waf_bundle(
        &pyo_proto::system::waf_image_from_env(),
        &pyo_proto::system::geoip_image_from_env(),
    )
}

/// Pyo Static's bundle, with this installation's image, as a cluster
/// without its own store gets it (for its name).
fn static_bundle() -> SystemBundle {
    crate::storage::static_bundle(crate::storage::StaticStore::Storage)
}

/// The databases system's bundle, with this installation's images.
fn databases_bundle() -> SystemBundle {
    pyo_proto::bundles::databases_bundle(&pyo_proto::system::db_images_from_env())
}

/// The outbound servers' bundle, with this installation's agent image.
fn outbound_bundle() -> SystemBundle {
    pyo_proto::bundles::outbound_bundle(&pyo_proto::system::agent_image_from_env())
}

/// This Pyo's databases system: its version, and the images its databases
/// run (pyo-proto's `database_images`).
fn databases_now() -> &'static (String, BTreeMap<String, String>) {
    static NOW: std::sync::OnceLock<(String, BTreeMap<String, String>)> =
        std::sync::OnceLock::new();
    NOW.get_or_init(|| {
        let b = databases_bundle();
        let images = pyo_proto::bundles::database_images(&b);
        (b.version, images)
    })
}

/// A database, as far as the image it runs goes.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Runs {
    pub id: String,
    pub team_id: String,
    pub cluster_id: String,
    pub name: String,
    pub engine: String,
    pub version: String,
    /// A KV database that loads modules.
    pub modules: bool,
}

/// Every database with what it runs, then `$filter`.
macro_rules! runs {
    ($filter:literal) => {
        concat!(
            "SELECT id, team_id, cluster_id, name, engine, version,
                    (engine = 'valkey' AND jsonb_typeof(extensions) = 'array' AND jsonb_array_length(extensions) > 0) AS modules
               FROM pyo.databases WHERE state <> 'deleting'",
            $filter
        )
    };
}

/// Those of `dbs` that restart when their databases system goes from the
/// images `applied` to `new`. `applied` is None for a databases system set
/// up before Pyo kept its images: every database then.
pub fn restarting<'a>(
    dbs: &'a [Runs],
    applied: Option<&BTreeMap<String, String>>,
    new: &BTreeMap<String, String>,
) -> Vec<&'a Runs> {
    dbs.iter()
        .filter(|d| {
            applied.is_none_or(|old| {
                pyo_proto::bundles::database_restarts(&d.engine, &d.version, d.modules, old, new)
            })
        })
        .collect()
}

/// How many of the installation's databases restart when Pyo moves to a
/// release whose databases run `new` (`Release::database_images`).
pub async fn restart_count(db: &sqlx::PgPool, new: &BTreeMap<String, String>) -> ApiResult<usize> {
    let dbs: Vec<Runs> = sqlx::query_as(runs!("")).fetch_all(db).await?;
    Ok(restarting(&dbs, Some(&databases_now().1), new).len())
}

/// The clusters among these whose databases restart once their databases
/// system is this Pyo's: it's older there (it waits for the cluster's
/// install) and a database runs an image that changed.
pub async fn databases_restart(
    db: &mut sqlx::PgConnection,
    cluster_ids: &[String],
) -> ApiResult<HashSet<String>> {
    let (version, new) = databases_now();
    let behind: Vec<(String, Option<Value>)> = sqlx::query_as(
        "SELECT cluster_id, images FROM pyo.cluster_bundles WHERE bundle = $1 AND cluster_id = ANY($2) AND version <> $3",
    )
    .bind(DATABASES_ID)
    .bind(cluster_ids)
    .bind(version)
    .fetch_all(&mut *db)
    .await?;
    if behind.is_empty() {
        return Ok(HashSet::new());
    }
    let ids: Vec<String> = behind.iter().map(|(c, _)| c.clone()).collect();
    let dbs: Vec<Runs> = sqlx::query_as(runs!(" AND cluster_id = ANY($1)"))
        .bind(&ids)
        .fetch_all(&mut *db)
        .await?;
    let mut out = HashSet::new();
    for (c, images) in behind {
        let here: Vec<Runs> = dbs.iter().filter(|d| d.cluster_id == c).cloned().collect();
        if !restarting(&here, applied_images(images).await.as_ref(), new).is_empty() {
            out.insert(c);
        }
    }
    Ok(out)
}

/// A row's `images` as kept.
async fn applied_images(images: Option<Value>) -> Option<BTreeMap<String, String>> {
    Some(opened(serde_json::from_value(images?).ok()?).await)
}

/// Images to compare: a queued command's are sealed like every env value
/// (never twice the same), and rows kept them that way before 0.59. One
/// that doesn't open is left out, so it isn't known to change.
async fn opened(images: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in images {
        if !crate::vault::Vault::is_sealed(&v) {
            out.insert(k, v);
        } else if let Ok(v) = crate::vault::get().open(&v).await {
            out.insert(k, v);
        }
    }
    out
}

/// A database's restart for new images, in its team's activity.
fn restart_title(d: &Runs) -> String {
    let kind = if d.engine == "valkey" { "KV database" } else { "database" };
    format!("Restarting the {kind} {} for an update", d.name)
}

/// The agent applied a databases system: its databases that now run another
/// image restart, which their team's activity says (not on first setup),
/// and the row keeps the images for the next update.
async fn databases_applied(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    command: &Value,
    first_setup: bool,
) -> ApiResult<()> {
    let Ok(b) = serde_json::from_value::<SystemBundle>(command["bundle"].clone()) else {
        return Ok(());
    };
    let new = opened(pyo_proto::bundles::database_images(&b)).await;
    if !first_setup {
        let applied: Option<Option<Value>> = sqlx::query_scalar(
            "SELECT images FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2",
        )
        .bind(cluster_id)
        .bind(DATABASES_ID)
        .fetch_optional(&mut **tx)
        .await?;
        let applied = applied_images(applied.flatten()).await;
        let dbs: Vec<Runs> =
            sqlx::query_as(runs!(" AND cluster_id = $1 ORDER BY created_at"))
                .bind(cluster_id)
                .fetch_all(&mut **tx)
                .await?;
        for d in restarting(&dbs, applied.as_ref(), &new) {
            log_activity(
                tx,
                &d.team_id,
                "pyo",
                "database.restarted",
                "info",
                &restart_title(d),
                json!({ "kind": "database", "id": d.id, "label": d.name }),
                json!({ "clusterId": cluster_id }),
            )
            .await?;
        }
    }
    sqlx::query("UPDATE pyo.cluster_bundles SET images = $3 WHERE cluster_id = $1 AND bundle = $2")
        .bind(cluster_id)
        .bind(DATABASES_ID)
        .bind(serde_json::to_value(&new).map_err(anyhow::Error::from)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn known(id: &str) -> Option<SystemBundle> {
    match id {
        WAF_ID => Some(waf_bundle()),
        STATIC_ID => Some(static_bundle()),
        DATABASES_ID => Some(databases_bundle()),
        STORAGE_ID => Some(pyo_proto::bundles::storage_bundle()),
        OUTBOUND_ID => Some(outbound_bundle()),
        _ => None,
    }
}

/// Its ready checks, each with its namespace.
fn ready_checks(b: &SystemBundle) -> Vec<ReadyCheck> {
    b.ready
        .iter()
        .map(|r| ReadyCheck {
            namespace: Some(r.namespace.clone().unwrap_or_else(|| b.namespace.clone())),
            ..r.clone()
        })
        .collect()
}

/// A row's state as shown: an applied bundle is "ready" once every ready
/// check's workload is healthy (from the agent's last heartbeat).
fn shown_state(state: &str, message: &str, ready: &Value, workloads: &Value) -> (String, String) {
    if state != "applied" {
        return (state.to_owned(), message.to_owned());
    }
    let checks: Vec<ReadyCheck> = serde_json::from_value(ready.clone()).unwrap_or_default();
    let ws = workloads.as_array().cloned().unwrap_or_default();
    for c in &checks {
        let w = ws.iter().find(|w| {
            w["kind"] == json!(c.kind)
                && w["name"] == json!(c.name)
                && w["namespace"] == json!(c.namespace.clone().unwrap_or_default())
        });
        // MySQL's operator goes by what it is, not its project's name.
        let what = if c.name == "moco-controller" {
            "the MySQL engine"
        } else {
            c.name.as_str()
        };
        match w {
            // Stopped: one of the databases system's operators while nothing
            // uses it (the agent's operators.rs starts it when needed).
            Some(w)
                if w["status"] == "healthy"
                    || (w["status"] == "stopped"
                        && pyo_proto::bundles::OPERATORS
                            .iter()
                            .any(|o| o.deployment == c.name)) => {}
            Some(_) => return ("installing".into(), format!("Starting {what}.")),
            None => return ("installing".into(), format!("Waiting for {what}.")),
        }
    }
    ("ready".into(), String::new())
}

/// Whether a bundle is installed and ready on a cluster.
pub async fn ready_on(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    bundle: &str,
) -> ApiResult<bool> {
    let row: Option<(String, String, Value, Value)> = sqlx::query_as(
        "SELECT a.state, a.message, a.ready, c.workloads FROM pyo.cluster_bundles a JOIN pyo.clusters c ON c.id = a.cluster_id WHERE a.cluster_id = $1 AND a.bundle = $2",
    )
    .bind(cluster_id)
    .bind(bundle)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some_and(|(state, message, ready, workloads)| {
        shown_state(&state, &message, &ready, &workloads).0 == "ready"
    }))
}

/// Where the WAF's engine is on each of these clusters: "installing",
/// "ready", "failed" (with a message) or "removing". None where it isn't
/// installed.
pub async fn waf_state(
    db: &mut sqlx::PgConnection,
    cluster_ids: &[String],
) -> ApiResult<HashMap<String, (String, String)>> {
    let rows: Vec<(String, String, String, Value, Value)> = sqlx::query_as(
        "SELECT a.cluster_id, a.state, a.message, a.ready, c.workloads
           FROM pyo.cluster_bundles a JOIN pyo.clusters c ON c.id = a.cluster_id WHERE a.bundle = $1 AND a.cluster_id = ANY($2)",
    )
    .bind(WAF_ID)
    .bind(cluster_ids)
    .fetch_all(&mut *db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(c, state, message, ready, workloads)| {
            let mut shown = shown_state(&state, &message, &ready, &workloads);
            // The dashboard says "Starting" while its processor starts.
            if state == "applied" && shown.0 == "installing" {
                shown.1.clear();
            }
            (c, shown)
        })
        .collect())
}

/// An install sent while the bundle's removal still runs: the agent runs
/// it once the removal is done.
const WAITING_FOR_REMOVAL: &str = "Waiting for removal";

/// A service's WAF as shown, for a service with it on: where the engine is
/// on its cluster (none yet: about to be installed), and not "ready" while
/// the gateway refuses the service's policy (the agent's heartbeat names
/// those services): its site passes unfiltered; nor while its policy isn't
/// in effect yet (`starting`: a firewall sync on its way to the cluster,
/// and the gateway hasn't accepted the service's policy).
pub fn waf_shown(
    engine: Option<&(String, String)>,
    rejected: bool,
    starting: bool,
) -> (String, String) {
    match engine {
        None => ("installing".into(), String::new()),
        // Turned on again while it's being removed: installed after.
        Some((st, _)) if st == "removing" => ("installing".into(), WAITING_FOR_REMOVAL.into()),
        Some((st, _)) if st == "ready" && rejected => (
            "failed".into(),
            "The gateway refused its policy, so requests aren't checked.".into(),
        ),
        Some((st, _)) if st == "ready" && starting => ("installing".into(), String::new()),
        Some(shown) => shown.clone(),
    }
}

/// Clusters with a firewall sync not done yet (sent or waiting): their
/// services' routes and WAF policies are about to change.
pub async fn syncing_firewall(
    db: &mut sqlx::PgConnection,
    cluster_ids: &[String],
) -> ApiResult<std::collections::HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT DISTINCT cluster_id FROM pyo.commands WHERE cluster_id = ANY($1) AND status IN ('pending', 'sent') AND command->>'kind' = 'sync_firewall'")
        .bind(cluster_ids)
        .fetch_all(&mut *db)
        .await?;
    Ok(rows.into_iter().collect())
}

type Installed = (String, String, Value, i32, bool);

/// The cluster's row for a bundle: version, state, objects, in use, and
/// whether a command for it has been out for over ten minutes.
async fn installed(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    bundle: &str,
) -> ApiResult<Option<Installed>> {
    Ok(sqlx::query_as("SELECT version, state, objects, in_use, updated_at < now() - interval '10 minutes' FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2 FOR UPDATE")
        .bind(cluster_id)
        .bind(bundle)
        .fetch_optional(&mut **tx)
        .await?)
}

/// Whether the cluster's install lets this Pyo's bundles in, as its last
/// heartbeat found (install.rs `bundles_ready`): its admission policy is
/// this Pyo's, and so are the bundles' own roles. An older policy refuses
/// this Pyo's bundles, so updates wait for it. Other roles a refresh left
/// behind don't hold them back.
pub(crate) async fn install_current(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<bool> {
    let row: Option<(Option<String>, Option<bool>)> = sqlx::query_as("SELECT capabilities->'agentInstall'->>'state', (capabilities->'agentInstall'->>'bundles')::boolean FROM pyo.clusters WHERE id = $1")
        .bind(cluster_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.is_none_or(|(state, bundles)| crate::install::bundles_ready(state.as_deref(), bundles)))
}

fn busy(state: &str, stale: bool) -> bool {
    matches!(state, "installing" | "removing") && !stale
}

/// What the version before had (its row's objects) and this one doesn't:
/// pruned by the update, but never a CRD or the namespace.
fn dropped(b: &SystemBundle, objects: Value) -> Vec<ObjectRef> {
    let keep: HashSet<ObjectRef> = b.refs().into_iter().collect();
    let old: Vec<ObjectRef> = serde_json::from_value(objects).unwrap_or_default();
    old.into_iter()
        .filter(|r| !keep.contains(r) && !never_pruned(r))
        .collect()
}

/// Send a bundle and record it.
async fn send(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    b: &SystemBundle,
    prune: Vec<ObjectRef>,
) -> ApiResult<()> {
    let command = deploy::enqueue(
        tx,
        cluster_id,
        Command::ApplyBundle {
            bundle: Box::new(b.clone()),
            prune,
        },
    )
    .await?;
    let objects = serde_json::to_value(b.refs()).map_err(anyhow::Error::from)?;
    let ready = serde_json::to_value(ready_checks(b)).map_err(anyhow::Error::from)?;
    sqlx::query(
        "INSERT INTO pyo.cluster_bundles (cluster_id, bundle, version, state, objects, ready, command_id) VALUES ($1, $2, $3, 'installing', $4, $5, $6)
         ON CONFLICT (cluster_id, bundle) DO UPDATE SET version = $3, state = 'installing', message = '', objects = $4, ready = $5, command_id = $6, updated_at = now()",
    )
    .bind(cluster_id)
    .bind(&b.id)
    .bind(&b.version)
    .bind(objects)
    .bind(ready)
    .bind(command)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The WAF's bundle as the cluster's services need it: installed (and
/// current with this installation's images) while a service has its WAF
/// on, removed once none has.
pub async fn sync_waf(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    on: bool,
) -> ApiResult<()> {
    sync_on_demand(tx, cluster_id, waf_bundle(), on).await
}

/// Pyo Static's bundle as the cluster's sites need it (sites.rs): there
/// while the cluster has a static site, like the WAF. Where Pyo has no
/// store of its own, the sites' files are in Pyo Storage, or still in the
/// old store that comes with this bundle (storage.rs `static_store`).
pub async fn sync_static(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    on: bool,
) -> ApiResult<()> {
    let kind = crate::storage::static_store_of(tx, cluster_id).await?;
    sync_on_demand(tx, cluster_id, crate::storage::static_bundle(kind), on).await
}

/// The outbound servers' bundle: sent while a service there has one. It's
/// taken away by [`outbound_heartbeat`] only.
pub async fn sync_outbound(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    on: bool,
) -> ApiResult<()> {
    sync_on_demand(tx, cluster_id, outbound_bundle(), on).await
}

/// The outbound servers' bundle as each heartbeat finds it: installed and
/// current while a service has one (`wanted`), one that failed again after
/// ten minutes, and removed once none has and every server says nothing of
/// it is left (`idle`). Removed sooner, its rules would stay behind.
pub async fn outbound_heartbeat(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    wanted: bool,
    idle: bool,
) -> ApiResult<()> {
    let row = installed(tx, cluster_id, OUTBOUND_ID).await?;
    let on = match row.as_ref().map(|(_, state, _, _, stale)| (state.as_str(), *stale)) {
        None if wanted => install_current(tx, cluster_id).await?,
        None => return Ok(()),
        Some(("applied", _)) if !wanted => {
            if idle {
                sync_outbound(tx, cluster_id, false).await?;
            }
            return Ok(());
        }
        // Wanted or not: its pods have to run to clean up.
        Some(("failed", stale)) => stale,
        Some(_) => wanted,
    };
    if on {
        sync_outbound(tx, cluster_id, true).await?;
    }
    Ok(())
}

/// Whether a static deploy can't go to the cluster until its connect
/// command runs: its install is outdated (an older admission policy, which
/// refuses this Pyo's pyo-static) and pyo-static isn't running there yet.
/// Without this, the deploy would wait minutes for a server that never
/// starts.
pub async fn static_blocked(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
) -> ApiResult<bool> {
    let install = crate::install::state_of(&mut **tx, cluster_id).await?;
    let state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2",
    )
    .bind(cluster_id)
    .bind(STATIC_ID)
    .fetch_optional(&mut **tx)
    .await?;
    let ready = install_current(tx, cluster_id).await?;
    Ok(static_needs_connect(&install, ready, state.as_deref()))
}

/// [`static_blocked`]'s decision: an install that's updating itself gets
/// there by itself, one that's current except for roles the bundles don't
/// need (`ready`) takes pyo-static, and one that already runs pyo-static
/// keeps serving.
fn static_needs_connect(install: &str, ready: bool, bundle: Option<&str>) -> bool {
    (install == "outdated" || (install == "roles" && !ready)) && bundle != Some("applied")
}

/// A bundle that runs only while something on the cluster needs it:
/// installed (and kept current) while `on`, removed after.
async fn sync_on_demand(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    b: SystemBundle,
    on: bool,
) -> ApiResult<()> {
    let id = b.id.clone();
    let row: Option<(String, String, Value)> = sqlx::query_as("SELECT version, state, objects FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2").bind(cluster_id).bind(&id).fetch_optional(&mut **tx).await?;
    if on {
        match row {
            Some((v, st, _)) if v == b.version && st != "failed" && st != "removing" => {}
            // An update waits for the install that allows it (sent once it's there).
            Some((_, st, _)) if st != "removing" && !install_current(tx, cluster_id).await? => {}
            Some((_, st, objects)) => {
                send(tx, cluster_id, &b, dropped(&b, objects)).await?;
                // Wanted again while it's still being removed: the agent
                // runs the install after the removal (pyo-agent's
                // `ordered_keys`), and says so meanwhile.
                if st == "removing" {
                    sqlx::query("UPDATE pyo.cluster_bundles SET message = $3 WHERE cluster_id = $1 AND bundle = $2").bind(cluster_id).bind(&id).bind(WAITING_FOR_REMOVAL).execute(&mut **tx).await?;
                }
            }
            None => send(tx, cluster_id, &b, vec![]).await?,
        }
    } else if let Some((_, _, objects)) = row.filter(|(_, st, _)| st != "removing") {
        let objects: Vec<ObjectRef> = serde_json::from_value(objects).unwrap_or_default();
        let command = deploy::enqueue(
            tx,
            cluster_id,
            Command::RemoveBundle {
                id: id.clone(),
                objects,
            },
        )
        .await?;
        sqlx::query("UPDATE pyo.cluster_bundles SET state = 'removing', message = '', command_id = $3, updated_at = now() WHERE cluster_id = $1 AND bundle = $2").bind(cluster_id).bind(&id).bind(command).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Pyo Storage on a cluster (storage.rs): installed when `install` (the
/// first thing there that needs it) once the cluster's install lets it in
/// (an older admission policy refuses its namespace), and kept current
/// after: an update, or a failed install again after two minutes. Never
/// removed.
pub async fn sync_storage(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    install: bool,
) -> ApiResult<()> {
    let b = pyo_proto::bundles::storage_bundle();
    let row = installed(tx, cluster_id, STORAGE_ID).await?;
    if (row.is_none() && !install) || !install_current(tx, cluster_id).await? {
        return Ok(());
    }
    match row {
        None => send(tx, cluster_id, &b, vec![]).await,
        Some((version, state, objects, _, stale)) => {
            let current = version == b.version && state != "failed";
            let retry: bool = sqlx::query_scalar("SELECT updated_at < now() - interval '2 minutes' FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2").bind(cluster_id).bind(STORAGE_ID).fetch_one(&mut **tx).await?;
            if !current && !busy(&state, stale) && (state != "failed" || retry) {
                send(tx, cluster_id, &b, dropped(&b, objects)).await?;
            }
            Ok(())
        }
    }
}

/// The databases system on a cluster, as this Pyo has it: updated when it's
/// there and older (or failed over two minutes ago), once the cluster's
/// install is this Pyo's (right after an update of Pyo, the agent's
/// admission policy is still the old one's until it's refreshed), installed
/// when `install` (a team's first database there). Returns whether it's
/// ready.
pub async fn sync_databases(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    install: bool,
) -> ApiResult<bool> {
    let b = databases_bundle();
    match installed(tx, cluster_id, DATABASES_ID).await? {
        None if install => {
            send(tx, cluster_id, &b, vec![]).await?;
            Ok(false)
        }
        None => Ok(false),
        Some((version, state, objects, _, stale)) => {
            let current = version == b.version && state != "failed";
            let retry: bool = sqlx::query_scalar("SELECT updated_at < now() - interval '2 minutes' FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2").bind(cluster_id).bind(DATABASES_ID).fetch_one(&mut **tx).await?;
            if !current
                && !busy(&state, stale)
                && (state != "failed" || retry)
                && install_current(tx, cluster_id).await?
            {
                send(tx, cluster_id, &b, dropped(&b, objects)).await?;
                return Ok(false);
            }
            Ok(current && ready_on(tx, cluster_id, DATABASES_ID).await?)
        }
    }
}

/// Whether a cluster's databases system is this Pyo's, or not set up yet
/// (then it will be, with this Pyo's): its import Jobs read dumps from Pyo
/// Storage (storage.rs) only from this Pyo on.
pub async fn databases_current(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
) -> ApiResult<bool> {
    let version: Option<String> = sqlx::query_scalar(
        "SELECT version FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2",
    )
    .bind(cluster_id)
    .bind(DATABASES_ID)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(version.is_none_or(|v| v == databases_now().0))
}

/// Where the databases system is on each of these clusters, for the
/// dashboard: "ready", "installing" (being set up) or "failed" (with a
/// message). Ready once it runs a database there, so an update with Pyo
/// doesn't count as setting up. None where it was never set up.
pub async fn databases_state(
    db: &mut sqlx::PgConnection,
    cluster_ids: &[String],
) -> ApiResult<HashMap<String, (String, String)>> {
    let rows: Vec<(String, String, String, Value, Value, bool)> = sqlx::query_as(
        "SELECT a.cluster_id, a.state, a.message, a.ready, c.workloads,
                EXISTS (SELECT 1 FROM pyo.databases m WHERE m.cluster_id = a.cluster_id AND m.status ? 'phase')
           FROM pyo.cluster_bundles a JOIN pyo.clusters c ON c.id = a.cluster_id WHERE a.bundle = 'databases' AND a.cluster_id = ANY($1)",
    )
    .bind(cluster_ids)
    .fetch_all(&mut *db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(c, state, message, ready, workloads, running)| {
            (
                c,
                if running {
                    ("ready".to_owned(), String::new())
                } else {
                    shown_state(&state, &message, &ready, &workloads)
                },
            )
        })
        .collect())
}

/// What a database of `engine` waits for while the operators it needs
/// start (on a small cluster they're stopped while it has no databases of
/// their engines), from the cluster's last heartbeat: "Starting the
/// Postgres operator". None once they run, or when they aren't reported.
pub fn operator_starting(engine: &str, workloads: &Value) -> Option<String> {
    let ws = workloads.as_array()?;
    let mut ops: Vec<&pyo_proto::bundles::Operator> = pyo_proto::bundles::OPERATORS
        .iter()
        .filter(|o| o.engines.contains(&engine))
        .collect();
    // The engine's own operator first, the controller of every engine last.
    ops.sort_by_key(|o| o.engines.len());
    ops.into_iter().find_map(|o| {
        let w = ws.iter().find(|w| {
            w["kind"] == "Deployment"
                && w["name"] == o.deployment
                && w["namespace"] == "pyo-databases"
        })?;
        (w["status"] != "healthy").then(|| format!("Starting {}", o.label))
    })
}

/// Each cluster's workloads, as its last heartbeat reported them.
pub async fn workloads(
    db: &mut sqlx::PgConnection,
    cluster_ids: &[String],
) -> ApiResult<HashMap<String, Value>> {
    let rows: Vec<(String, Value)> =
        sqlx::query_as("SELECT id, workloads FROM pyo.clusters WHERE id = ANY($1)")
            .bind(cluster_ids)
            .fetch_all(&mut *db)
            .await?;
    Ok(rows.into_iter().collect())
}

/// The agent finished a bundle's command (only the latest one counts).
pub async fn finished(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    command_id: &str,
    command: &Value,
    ok: bool,
    message: Option<&str>,
) -> ApiResult<()> {
    let (bundle, removing) = match command["kind"].as_str() {
        Some("apply_bundle") => (command["bundle"]["id"].as_str().unwrap_or(""), false),
        Some("remove_bundle") => (command["id"].as_str().unwrap_or(""), true),
        _ => return Ok(()),
    };
    let current: Option<Option<String>> = sqlx::query_scalar(
        "SELECT command_id FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2",
    )
    .bind(cluster_id)
    .bind(bundle)
    .fetch_optional(&mut **tx)
    .await?;
    if current.flatten().as_deref() != Some(command_id) {
        // A removal an install was waiting for: the install runs now.
        if removing {
            sqlx::query("UPDATE pyo.cluster_bundles SET message = '' WHERE cluster_id = $1 AND bundle = $2 AND state = 'installing' AND message = $3")
                .bind(cluster_id)
                .bind(bundle)
                .bind(WAITING_FOR_REMOVAL)
                .execute(&mut **tx)
                .await?;
        }
        return Ok(());
    }
    let message = message.map(plain);
    // In the activity feed, like the request that started it.
    let (team_id, name): (String, String) =
        sqlx::query_as("SELECT team_id, name FROM pyo.clusters WHERE id = $1")
            .bind(cluster_id)
            .fetch_one(&mut **tx)
            .await?;
    let label = known(bundle).map_or(bundle.to_owned(), |b| b.name);
    // Databases are Pyo's own doing: only a failure to set them up is news
    // (an update that fails is tried again, and says why in the log).
    let first_setup = bundle == DATABASES_ID
        && {
            let reported: Option<Option<String>> = sqlx::query_scalar("SELECT reported_version FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2").bind(cluster_id).bind(bundle).fetch_optional(&mut **tx).await?;
            reported.flatten().is_none_or(|v| v.is_empty())
        };
    let message = match message {
        Some(m) if bundle == DATABASES_ID && m.contains(POLICY_REFUSED) => Some(
            "This cluster's agent was installed by an older Pyo. Run the cluster's connect command again, then databases update by themselves.",
        ),
        m => m,
    };
    let (status, title) = if bundle == DATABASES_ID {
        let why = message
            .filter(|m| !m.is_empty())
            .map(|m| format!(": {m}"))
            .unwrap_or_default();
        ("error", format!("Couldn't set up databases on {name}{why}"))
    } else {
        outcome(removing, ok, &label, &name, message)
    };
    if bundle == DATABASES_ID && !ok && !first_setup {
        tracing::warn!(
            cluster = cluster_id,
            message = message.unwrap_or(""),
            "couldn't update databases; trying again shortly"
        );
    }
    if bundle != DATABASES_ID || (!ok && first_setup) {
        log_activity(
            tx,
            &team_id,
            "Pyo",
            "cluster.updated",
            status,
            &title,
            json!({ "kind": "cluster", "id": cluster_id, "label": name }),
            json!({ "clusterId": cluster_id, "bundle": bundle }),
        )
        .await?;
    }
    if ok && removing {
        sqlx::query("DELETE FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = $2")
            .bind(cluster_id)
            .bind(bundle)
            .execute(&mut **tx)
            .await?;
        return Ok(());
    }
    if ok && bundle == DATABASES_ID && !removing {
        databases_applied(tx, cluster_id, command, first_setup).await?;
    }
    let (state, message) = if ok {
        ("applied", String::new())
    } else {
        (
            "failed",
            message.unwrap_or("The agent couldn't do it. Its log has the details.").to_owned(),
        )
    };
    sqlx::query("UPDATE pyo.cluster_bundles SET state = $3, message = $4, updated_at = now() WHERE cluster_id = $1 AND bundle = $2")
        .bind(cluster_id)
        .bind(bundle)
        .bind(state)
        .bind(message)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A bundle command's message as shown: the agent's own words, never a
/// Kubernetes API error's text (that stays in the agent's log).
fn plain(message: &str) -> &str {
    if [
        "ApiError",
        "ErrorResponse",
        "Status {",
        "HyperError",
        "ServiceError",
    ]
    .iter()
    .any(|raw| message.contains(raw))
    {
        "The agent couldn't do it. Its log has the details."
    } else {
        message
    }
}

/// A bundle command's outcome in the activity feed: (status, title).
fn outcome(
    removing: bool,
    ok: bool,
    bundle: &str,
    cluster: &str,
    message: Option<&str>,
) -> (&'static str, String) {
    let why = message
        .filter(|m| !m.is_empty())
        .map(|m| format!(": {m}"))
        .unwrap_or_default();
    match (removing, ok) {
        (false, true) => ("success", format!("Installed {bundle} on {cluster}")),
        (false, false) => (
            "error",
            format!("Couldn't install {bundle} on {cluster}{why}"),
        ),
        (true, true) => ("success", format!("Removed {bundle} from {cluster}")),
        (true, false) => (
            "error",
            format!("Couldn't remove {bundle} from {cluster}{why}"),
        ),
    }
}

/// What a heartbeat found: each bundle's version and how much uses it.
pub async fn reported(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    reports: &[BundleReport],
) -> ApiResult<()> {
    for r in reports {
        sqlx::query("UPDATE pyo.cluster_bundles SET reported_version = $3, in_use = $4 WHERE cluster_id = $1 AND bundle = $2")
            .bind(cluster_id)
            .bind(&r.id)
            .bind(&r.version)
            .bind(i32::try_from(r.in_use).unwrap_or(i32::MAX))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(name: &str, engine: &str, version: &str, modules: bool) -> Runs {
        Runs {
            id: format!("db_{name}"),
            team_id: "team_a".into(),
            cluster_id: "cl_a".into(),
            name: name.into(),
            engine: engine.into(),
            version: version.into(),
            modules,
        }
    }

    /// Only the databases whose image a new databases system changes
    /// restart, and their team's activity says so in these words.
    #[test]
    fn databases_restart_for_the_images_that_changed() {
        let dbs = [
            runs("pg18", "postgres", "18", false),
            runs("pg17", "postgres", "17", false),
            runs("shop", "mysql", "8.4", false),
            runs("cache", "valkey", "8.1", false),
            runs("search", "valkey", "8.1", true),
        ];
        let names = |v: Vec<&Runs>| v.iter().map(|d| d.name.clone()).collect::<Vec<_>>();
        let old = databases_now().1.clone();
        // This Pyo's own images: nothing restarts.
        assert!(restarting(&dbs, Some(&old), &old).is_empty());
        // A release with a new Postgres 18 and a new pyo-kv.
        let mut new = old.clone();
        new.insert("postgres18".into(), "pyo/postgres:18-9@sha256:1".into());
        new.insert("kv".into(), "pyo/kv:9@sha256:1".into());
        assert_eq!(names(restarting(&dbs, Some(&old), &new)), ["pg18", "cache", "search"]);
        // One that only names MySQL's (a release tells its pins).
        let mysql: BTreeMap<String, String> =
            [("mysql".to_owned(), "mysql:9@sha256:1".to_owned())].into();
        assert_eq!(names(restarting(&dbs, Some(&old), &mysql)), ["shop"]);
        // A release that names none of the images: not known to restart any.
        assert!(restarting(&dbs, Some(&old), &BTreeMap::new()).is_empty());
        // A databases system from before Pyo kept its images: every one.
        assert_eq!(restarting(&dbs, None, &old).len(), dbs.len());
        assert!(restarting(&[], None, &old).is_empty());

        assert_eq!(restart_title(&dbs[0]), "Restarting the database pg18 for an update");
        assert_eq!(restart_title(&dbs[3]), "Restarting the KV database cache for an update");
    }

    /// Against a real Postgres (DATABASE_URL, a throwaway one), with a secret
    /// key: an update says a database restarts only when its image changed.
    /// The commands hold the images sealed, and so do rows from before 0.59.
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres) and PYO_SECRET_KEY"]
    fn an_update_names_only_the_databases_that_restart() {
        crate::teamsec_tests::run_big(async {
            let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
                .await
                .unwrap();
            crate::migrate::run(&pool).await.unwrap();
            crate::vault::init(crate::vault::Vault::new(
                pool.clone(),
                crate::vault::Provider::from_env(),
            ));
            let run = crate::ids::random_string(8).to_lowercase();
            let (team, cluster) = (format!("team_{run}"), format!("cl_{run}"));
            sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash) VALUES ($1, $2, $1, $1)").bind(&cluster).bind(&team).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO pyo.cluster_bundles (cluster_id, bundle, version, state) VALUES ($1, 'databases', 'v1', 'installing')").bind(&cluster).execute(&pool).await.unwrap();
            for (name, engine, version) in [("main", "postgres", "18"), ("shop", "mysql", "8.4"), ("cache", "valkey", "8.1")] {
                sqlx::query("INSERT INTO pyo.databases (id, team_id, cluster_id, name, engine, version, size, storage_gi, instances, namespace, password, status) VALUES ($1, $2, $3, $4, $5, $6, 'medium', 5, 1, $7, '', '{}')")
                    .bind(format!("mdb_{run}{name}")).bind(&team).bind(&cluster).bind(name).bind(engine).bind(version).bind(&team)
                    .execute(&pool).await.unwrap();
            }
            let mut images = pyo_proto::system::db_images_from_env();
            // Set up, then an update with the same images, one with a new
            // Postgres 18 over a row as 0.58 left it, and one with a new pyo-kv.
            for (step, expected) in [("setup", vec![]), ("same", vec![]), ("postgres", vec!["main"]), ("kv", vec!["cache"])] {
                if step == "postgres" {
                    images.postgres[2] = "pyo/postgres:18-9@sha256:1".into();
                    let kept: Value = sqlx::query_scalar("SELECT images FROM pyo.cluster_bundles WHERE cluster_id = $1").bind(&cluster).fetch_one(&pool).await.unwrap();
                    let mut sealed = serde_json::Map::new();
                    for (k, v) in kept.as_object().unwrap() {
                        sealed.insert(k.clone(), json!(crate::vault::get().seal(&team, v.as_str().unwrap()).await.unwrap()));
                    }
                    sqlx::query("UPDATE pyo.cluster_bundles SET images = $2 WHERE cluster_id = $1").bind(&cluster).bind(Value::Object(sealed)).execute(&pool).await.unwrap();
                }
                if step == "kv" {
                    images.kv = "pyo/kv:9@sha256:1".into();
                }
                let mut tx = pool.begin().await.unwrap();
                let bundle = pyo_proto::bundles::databases_bundle(&images);
                let id = crate::deploy::enqueue(&mut tx, &cluster, Command::ApplyBundle { bundle: Box::new(bundle), prune: vec![] }).await.unwrap();
                sqlx::query("UPDATE pyo.cluster_bundles SET command_id = $2 WHERE cluster_id = $1").bind(&cluster).bind(&id).execute(&mut *tx).await.unwrap();
                let command: Value = sqlx::query_scalar("SELECT command FROM pyo.commands WHERE id = $1").bind(&id).fetch_one(&mut *tx).await.unwrap();
                assert!(command.to_string().contains("pyo1:"), "the test needs PYO_SECRET_KEY: without it nothing is sealed");
                sqlx::query("DELETE FROM pyo.activity WHERE team_id = $1").bind(&team).execute(&mut *tx).await.unwrap();
                crate::bundles::finished(&mut tx, &cluster, &id, &command, true, None).await.unwrap();
                let said: Vec<String> = sqlx::query_scalar("SELECT data->'target'->>'label' FROM pyo.activity WHERE team_id = $1 AND data->>'type' = 'database.restarted'").bind(&team).fetch_all(&mut *tx).await.unwrap();
                assert_eq!(said, expected, "{step}");
                sqlx::query("UPDATE pyo.cluster_bundles SET reported_version = 'v1' WHERE cluster_id = $1").bind(&cluster).execute(&mut *tx).await.unwrap();
                tx.commit().await.unwrap();
            }
        });
    }

    /// What an applied databases system leaves in its row: the images its
    /// own controller hands out, read back from the command as sent.
    #[test]
    fn an_applied_databases_system_names_its_images() {
        let b = databases_bundle();
        let command = serde_json::to_value(Command::ApplyBundle {
            bundle: Box::new(b.clone()),
            prune: vec![],
        })
        .unwrap();
        let back: SystemBundle = serde_json::from_value(command["bundle"].clone()).unwrap();
        assert_eq!(pyo_proto::bundles::database_images(&back), databases_now().1);
        assert_eq!(b.version, databases_now().0);
        assert!(databases_now().1.contains_key("postgres18"));
    }

    #[test]
    fn static_deploys_wait_for_the_connect_command_only_when_they_must() {
        assert!(static_needs_connect("outdated", false, None));
        assert!(static_needs_connect("outdated", false, Some("failed")));
        assert!(static_needs_connect("outdated", false, Some("installing")));
        // Current except for roles: only when those are the bundles' own.
        assert!(static_needs_connect("roles", false, None));
        assert!(!static_needs_connect("roles", true, None));
        assert!(!static_needs_connect("roles", false, Some("applied")));
        // pyo-static from before the update keeps serving.
        assert!(!static_needs_connect("outdated", false, Some("applied")));
        assert!(!static_needs_connect("current", true, None));
        assert!(!static_needs_connect("updating", false, None));
    }

    #[test]
    fn a_services_waf_shows_its_engine_and_its_policy() {
        let st = |s: &str, m: &str| (s.to_owned(), m.to_owned());
        // Not installed yet: about to be.
        assert_eq!(waf_shown(None, false, false), st("installing", ""));
        assert_eq!(
            waf_shown(Some(&st("installing", "")), false, false),
            st("installing", "")
        );
        assert_eq!(
            waf_shown(Some(&st("removing", "")), false, false),
            st("installing", "Waiting for removal")
        );
        assert_eq!(
            waf_shown(Some(&st("ready", "")), false, false),
            st("ready", "")
        );
        // The gateway refused this service's policy: not active here.
        assert_eq!(waf_shown(Some(&st("ready", "")), true, false).0, "failed");
        assert_eq!(
            waf_shown(Some(&st("installing", "")), true, false).0,
            "installing"
        );
        assert_eq!(
            waf_shown(
                Some(&st("failed", "Couldn't pull the image.")),
                false,
                false
            ),
            st("failed", "Couldn't pull the image.")
        );
        // The engine runs, but the service's policy isn't in effect yet.
        assert_eq!(
            waf_shown(Some(&st("ready", "")), false, true),
            st("installing", "")
        );
    }

    #[test]
    fn ready_once_its_workloads_are() {
        let b = known("databases").unwrap();
        let ready = serde_json::to_value(ready_checks(&b)).unwrap();
        assert!(
            ready
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["namespace"] == "pyo-databases")
        );
        let w = |name: &str, status: &str| json!({ "kind": "Deployment", "name": name, "namespace": "pyo-databases", "status": status });
        let none = json!([]);
        assert_eq!(shown_state("applied", "", &ready, &none).0, "installing");
        let half = json!([
            w("cnpg-controller-manager", "healthy"),
            w("moco-controller", "healthy"),
            w("pyo-db-controller", "progressing")
        ]);
        assert_eq!(
            shown_state("applied", "", &ready, &half),
            (
                "installing".to_owned(),
                "Starting pyo-db-controller.".to_owned()
            )
        );
        let mysql = json!([
            w("cnpg-controller-manager", "healthy"),
            w("moco-controller", "progressing")
        ]);
        assert_eq!(
            shown_state("applied", "", &ready, &mysql),
            (
                "installing".to_owned(),
                "Starting the MySQL engine.".to_owned()
            )
        );
        let all = json!([
            w("cnpg-controller-manager", "healthy"),
            w("moco-controller", "healthy"),
            w("pyo-db-controller", "healthy")
        ]);
        assert_eq!(shown_state("applied", "", &ready, &all).0, "ready");
        assert_eq!(
            shown_state("failed", "nope", &ready, &all),
            ("failed".to_owned(), "nope".to_owned())
        );
    }

    #[test]
    fn a_new_database_says_which_operator_it_waits_for() {
        let w = |name: &str, status: &str| json!({ "kind": "Deployment", "name": name, "namespace": "pyo-databases", "status": status });
        let idle = json!([
            w("cnpg-controller-manager", "stopped"),
            w("moco-controller", "stopped"),
            w("pyo-db-controller", "stopped")
        ]);
        assert_eq!(
            operator_starting("postgres", &idle).as_deref(),
            Some("Starting the Postgres operator")
        );
        assert_eq!(
            operator_starting("mysql", &idle).as_deref(),
            Some("Starting the MySQL operator")
        );
        assert_eq!(
            operator_starting("valkey", &idle).as_deref(),
            Some("Starting the database controller")
        );
        let pg_up = json!([
            w("cnpg-controller-manager", "healthy"),
            w("moco-controller", "stopped"),
            w("pyo-db-controller", "failed")
        ]);
        assert_eq!(
            operator_starting("postgres", &pg_up).as_deref(),
            Some("Starting the database controller")
        );
        let all = json!([
            w("cnpg-controller-manager", "healthy"),
            w("moco-controller", "stopped"),
            w("pyo-db-controller", "healthy")
        ]);
        assert_eq!(operator_starting("postgres", &all), None);
        // Not reported (yet): nothing said.
        assert_eq!(operator_starting("postgres", &json!([])), None);
        assert_eq!(operator_starting("postgres", &Value::Null), None);
        // A stopped operator doesn't keep the databases system from ready.
        let b = known("databases").unwrap();
        let ready = serde_json::to_value(ready_checks(&b)).unwrap();
        assert_eq!(shown_state("applied", "", &ready, &idle).0, "ready");
    }

    #[test]
    fn outcomes_say_what_happened() {
        assert_eq!(
            outcome(false, true, "Databases", "server-1", Some("Applied")),
            ("success", "Installed Databases on server-1".to_owned())
        );
        assert_eq!(
            outcome(false, false, "Databases", "server-1", Some("forbidden")),
            (
                "error",
                "Couldn't install Databases on server-1: forbidden".to_owned()
            )
        );
        assert_eq!(
            outcome(true, true, "Databases", "server-1", None),
            ("success", "Removed Databases from server-1".to_owned())
        );
        assert_eq!(
            outcome(true, false, "Databases", "server-1", Some("")),
            (
                "error",
                "Couldn't remove Databases from server-1".to_owned()
            )
        );
    }

    #[test]
    fn kubernetes_errors_arent_shown() {
        let raw = r#"ConfigMap pyo-waf: ApiError: configmaps "pyo-waf" is forbidden: unable to create new content in namespace pyo-waf because it is being terminated (ErrorResponse { status: "Failure", reason: "Forbidden", code: 403 })"#;
        assert_eq!(
            plain(raw),
            "The agent couldn't do it. Its log has the details."
        );
        let ours = "The previous removal hasn't finished yet. Try again in a minute.";
        assert_eq!(plain(ours), ours);
    }

    /// Only Pyo's own, in their own namespaces.
    #[test]
    fn only_pyos_own_bundles() {
        assert_eq!(known("waf").unwrap().namespace, "pyo-waf");
        assert_eq!(known("databases").unwrap().namespace, "pyo-databases");
        assert_eq!(known("storage").unwrap().namespace, "pyo-storage");
        assert_eq!(known("storage").unwrap().name, "Pyo Storage");
        assert!(known("minio").is_none());
    }
}
