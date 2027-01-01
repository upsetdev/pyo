//! Traffic splits: a new version of a service runs next to the current one
//! and a share of its visitors get it, before everyone does.
//!
//! - **The new version is a copy of the service** (`pyo.services`, with
//!   `preview_of` and `split`), like a pull request's preview: same project,
//!   namespace and cluster, variables and size, its own name and
//!   deployments. It has no domains, public ports or cron jobs of its own.
//! - **The routes** are the service's: while the split runs, they carry
//!   both versions with their weights ([`spec_for`], the agent's
//!   gateway.rs). A visitor stays on one version by IP address.
//! - **Finishing** deploys the exact image the new version runs to the
//!   service itself. Once that's live, the split ends as a stopped one
//!   does: the routes go back to one version first, then the copy goes.
//! - **Deploys** of the service wait for the split to end. A push goes to
//!   the new version and keeps the share.

use axum::extract::{Path, State};
use pyo_proto::{SplitSpec, now_ms};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};

use crate::{
    AppState,
    auth::{SessionUser, User},
    deploy::{self, DeployRequest},
    error::{ApiError, ApiResult, Json},
    ids::new_id,
    ops::{Role, log_activity, require_role, team_of},
};

/// What a deploy of a service with a split is told.
pub const DEPLOY_REFUSED: &str = "This service's traffic is split between two versions. Send everyone to the new version or stop the split, then deploy.";

/// What an agent needs to write splits (`Capabilities::gateway_rules`).
const RULES_LEVEL: i64 = 3;

/// A split: the new version's copy and its state.
#[derive(sqlx::FromRow, Debug, Clone)]
pub struct Split {
    /// The new version's service.
    pub id: String,
    pub service_id: String,
    pub split: Value,
    /// Its live deployment.
    pub live: Option<String>,
}

impl Split {
    /// "starting" (the new version isn't up yet, everyone gets the current
    /// one), "running", "finishing" (the service itself is getting the new
    /// version) or "stopping" (the routes are going back to one version).
    pub fn state(&self) -> &str {
        self.split["state"].as_str().unwrap_or("")
    }
}

const COLS: &str = "id, preview_of AS service_id, split, current_deployment_id AS live";

/// Holds a service for a change that also touches its split's other version:
/// the service first, then its new version, whichever of them it's given. In
/// any other order two changes can wait for each other.
pub async fn lock(tx: &mut PgConnection, service_id: &str) -> sqlx::Result<()> {
    sqlx::query(
        "SELECT 1 FROM pyo.services WHERE id = $1 OR id = (SELECT preview_of FROM pyo.services WHERE id = $1 AND split IS NOT NULL)
          ORDER BY preview_of NULLS FIRST FOR NO KEY UPDATE",
    )
    .bind(service_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// A service's split.
pub async fn of(tx: &mut PgConnection, service_id: &str) -> sqlx::Result<Option<Split>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM pyo.services WHERE preview_of = $1 AND split IS NOT NULL AND NOT deleting FOR UPDATE"
    )))
    .bind(service_id)
    .fetch_optional(tx)
    .await
}

/// The split a service is the new version of.
async fn of_copy(tx: &mut PgConnection, copy: &str) -> sqlx::Result<Option<Split>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM pyo.services WHERE id = $1 AND split IS NOT NULL AND NOT deleting FOR UPDATE"
    )))
    .bind(copy)
    .fetch_optional(tx)
    .await
}

/// Whether a service is a split's new version.
pub async fn is_copy(tx: &mut PgConnection, service_id: &str) -> sqlx::Result<bool> {
    Ok(of_copy(tx, service_id).await?.is_some())
}

/// The service whose image repository a deployment's builds go to: for a
/// split's new version the service itself, so the image it ends up running
/// is its own, and stays when the copy goes.
pub async fn image_owner(tx: &mut PgConnection, service_id: &str) -> sqlx::Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT CASE WHEN split IS NOT NULL THEN coalesce(preview_of, id) ELSE id END FROM pyo.services WHERE id = $1",
    )
    .bind(service_id)
    .fetch_optional(tx)
    .await?
    .unwrap_or_else(|| service_id.to_owned()))
}

/// The split a service's routes carry: only once the new version is up, and
/// until the split is stopped.
pub async fn spec_for(tx: &mut PgConnection, service_id: &str) -> anyhow::Result<Option<SplitSpec>> {
    let row: Option<(Value, Value)> = sqlx::query_as(
        "SELECT a.split, jsonb_build_object('service', d.spec->'service', 'ports', d.spec->'ports', 'site', d.spec->'site')
           FROM pyo.services a JOIN pyo.deployments d ON d.id = a.current_deployment_id
          WHERE a.preview_of = $1 AND NOT a.deleting AND a.split->>'state' IN ('running', 'finishing')",
    )
    .bind(service_id)
    .fetch_optional(tx)
    .await?;
    let Some((split, mut spec)) = row else {
        return Ok(None);
    };
    spec["percent"] = split["percent"].clone();
    Ok(Some(serde_json::from_value(spec)?))
}

async fn save(tx: &mut PgConnection, copy: &str, change: Value) -> sqlx::Result<()> {
    // A null takes the field away.
    sqlx::query("UPDATE pyo.services SET split = jsonb_strip_nulls(split || $2), updated_at = now() WHERE id = $1")
        .bind(copy)
        .bind(change)
        .execute(tx)
        .await?;
    Ok(())
}

fn check_percent(percent: i32) -> ApiResult<()> {
    if (1..=99).contains(&percent) {
        return Ok(());
    }
    Err(ApiError::bad_request(
        "Give the new version to 1% to 99% of visitors.",
    ))
}

/// The service's name, project and cluster, for activity entries.
async fn log(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    actor: &str,
    kind: &str,
    level: &str,
    title: impl FnOnce(&str) -> String,
) -> ApiResult<()> {
    let (team, name, project, cluster): (String, String, String, String) =
        sqlx::query_as("SELECT team_id, name, project_id, cluster_id FROM pyo.services WHERE id = $1")
            .bind(service_id)
            .fetch_one(&mut **tx)
            .await?;
    log_activity(
        tx,
        &team,
        actor,
        kind,
        level,
        &title(&name),
        json!({ "kind": "service", "id": service_id, "label": name }),
        json!({ "projectId": project, "serviceId": service_id, "clusterId": cluster }),
    )
    .await
}

/// A name for the copy in the service's project: "web-new", or with a few
/// random characters when that's taken.
async fn pick_name(tx: &mut PgConnection, project_id: &str, service: &str) -> ApiResult<String> {
    use crate::previews::naming::NAME_MAX;
    let salt = new_id("x");
    let salt = &salt[salt.len() - 5..];
    for tail in ["-new".to_owned(), format!("-new-{salt}")] {
        let head: String = service.chars().take(NAME_MAX - tail.len()).collect();
        let name = format!("{}{tail}", head.trim_end_matches('-'));
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pyo.services WHERE project_id = $1 AND name = $2)",
        )
        .bind(project_id)
        .bind(&name)
        .fetch_one(&mut *tx)
        .await?;
        if !taken {
            return Ok(name);
        }
    }
    Err(ApiError::conflict("Couldn't name the new version. Try again."))
}

/// The copy's configuration: the service's as it's saved now, without what
/// only one of the two may have (domains, public ports, cron jobs).
fn copy_spec(src: &Value, name: &str) -> Value {
    let mut spec = src.clone();
    let Some(o) = spec.as_object_mut() else {
        return spec;
    };
    for k in ["previews", "cronJobs", "description", "compose"] {
        o.remove(k);
    }
    o.insert("name".into(), json!(name));
    o.insert("domains".into(), json!([]));
    if let Some(src) = o.get_mut("source").and_then(Value::as_object_mut) {
        src.insert("autoDeploy".into(), json!(false));
    }
    for p in o
        .get_mut("ports")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        p.insert("exposure".into(), json!("internal"));
        p.remove("publicPort");
        p.remove("proxy");
    }
    spec
}

/// Why a service can't have a split, from what's saved of it.
fn refusal(spec: &Value, volumes: bool) -> Option<&'static str> {
    if spec["workloadKind"] == json!("CronJob") {
        return Some("A cron job has no visitors to split.");
    }
    if volumes {
        return Some(
            "This service has a volume, which two versions can't use at the same time. Traffic can't be split.",
        );
    }
    let ports: Vec<&str> = spec["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["name"].as_str())
        .collect();
    let routed = spec["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|d| d["portName"].as_str().is_some_and(|p| ports.contains(&p)));
    if !routed {
        return Some("Only traffic to a domain can be split. Add a domain first.");
    }
    if spec["source"]["type"] == json!("upload") {
        return Some(
            "This service is built from an uploaded folder. Traffic can be split for services that run an image or build from Git.",
        );
    }
    None
}

/// startSplit: runs a new version next to the current one. Visitors get it
/// once it's ready.
pub async fn start(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    percent: i32,
    commit: Option<&str>,
    reference: Option<&str>,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let team_id = team_of(tx, "services", service_id).await?;
    require_role(tx, user, &team_id, Role::Developer).await?;
    check_percent(percent)?;
    let (name, project_id, cluster_id, spec, status, live, copy_of): (String, String, String, Value, String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT name, project_id, cluster_id, spec, status, current_deployment_id, preview_of FROM pyo.services WHERE id = $1 AND NOT deleting FOR UPDATE")
            .bind(service_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| ApiError::not_found("Service"))?;
    if copy_of.is_some() {
        return Err(ApiError::conflict("A preview's traffic can't be split."));
    }
    if of(tx, service_id).await?.is_some() {
        return Err(ApiError::conflict(
            "This service's traffic is already split. Send everyone to the new version or stop the split first.",
        ));
    }
    if live.is_none() || status == "stopped" {
        return Err(ApiError::conflict(
            "Traffic can be split once the service is running. Deploy it first.",
        ));
    }
    let busy: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.deployments WHERE service_id = $1 AND status NOT IN ('succeeded', 'failed', 'cancelled'))")
        .bind(service_id)
        .fetch_one(&mut **tx)
        .await?;
    if busy {
        return Err(ApiError::conflict(
            "A deployment of this service is already in progress. Wait for it or cancel it first.",
        ));
    }
    let volumes: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.volumes WHERE service_id = $1)")
        .bind(service_id)
        .fetch_one(&mut **tx)
        .await?;
    if let Some(why) = refusal(&spec, volumes) {
        return Err(ApiError::conflict(why));
    }
    let git = spec["source"]["type"] == json!("git");
    if commit.is_some() && !git {
        return Err(ApiError::bad_request(
            "This service runs an image. Send a reference, not a commit.",
        ));
    }
    if reference.is_some() && git {
        return Err(ApiError::bad_request(
            "This service builds from Git. Send a commit, not a reference.",
        ));
    }
    if let Some(c) = commit
        && !(c.len() == 40 && c.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    {
        return Err(ApiError::bad_request(
            "Send the whole commit: 40 characters, 0 to 9 and a to f.",
        ));
    }
    let (reported, level, balancer, proxy_protocol): (bool, i64, String, bool) = sqlx::query_as(
        "SELECT agent_version IS NOT NULL, coalesce((capabilities->>'gatewayRules')::bigint, 0),
                coalesce(capabilities->>'loadBalancer', ''), coalesce(web_proxy_protocol, false)
           FROM pyo.clusters WHERE id = $1",
    )
    .bind(&cluster_id)
    .fetch_one(&mut **tx)
    .await?;
    if reported && level < RULES_LEVEL {
        return Err(ApiError::conflict(
            "This cluster's agent can't split traffic yet. Update the agent first.",
        ));
    }
    if crate::install::state_of(&mut **tx, &cluster_id).await? == "outdated" {
        return Err(ApiError::conflict(crate::install::OUTDATED));
    }

    let copy = new_id("svc");
    let copy_name = pick_name(tx, &project_id, &name).await?;
    let split = json!({ "percent": percent, "state": "starting", "commit": commit });
    sqlx::query("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status, preview_of, split) VALUES ($1, $2, $3, $4, $5, $6, 'deploying', $7, jsonb_strip_nulls($8))")
        .bind(&copy)
        .bind(&team_id)
        .bind(&project_id)
        .bind(&cluster_id)
        .bind(&copy_name)
        .bind(copy_spec(&spec, &copy_name))
        .bind(service_id)
        .bind(&split)
        .execute(&mut **tx)
        .await?;
    let deployment = new_id("dpl");
    let cluster = deploy::create(
        tx,
        DeployRequest {
            deployment_id: &deployment,
            service_id: &copy,
            trigger: "split",
            actor: &user.name,
            rollback_of: None,
            retry_of: None,
            promote: None,
            commit,
            upload: None,
            reference,
        },
    )
    .await?;
    wake.push(cluster);
    log(tx, service_id, &user.name, "split.started", "info", |n| {
        format!("Splitting {n}'s traffic: {percent}% to a new version")
    })
    .await?;
    let mut warnings: Vec<String> =
        crate::ops::deploy_warning(tx, &copy, None, false).await?.into_iter().collect();
    warnings.extend(deploy::warning_of(tx, &deployment).await?);
    // Every visitor would have the load balancer's address.
    let direct = spec["domains"].as_array().into_iter().flatten().any(|d| {
        d["tunnel"].as_str().unwrap_or("").is_empty()
            && !pyo_proto::system::is_tailnet_host(d["hostname"].as_str().unwrap_or(""))
    });
    if direct && balancer == "none" && !proxy_protocol {
        warnings.push("If a load balancer is in front of this cluster, turn on PROXY protocol for it. Without it everyone has the same IP address and gets the same version.".into());
    }
    let mut out = json!({ "ok": true, "deploymentId": deployment, "newServiceId": copy });
    if let Some(w) = deploy::join_warnings(warnings) {
        out["warning"] = json!(w);
    }
    Ok(out)
}

/// The split of a service the user may change.
async fn owned(tx: &mut Transaction<'_, Postgres>, user: &User, service_id: &str) -> ApiResult<Split> {
    let team_id = team_of(tx, "services", service_id).await?;
    require_role(tx, user, &team_id, Role::Developer).await?;
    lock(tx, service_id).await?;
    of(tx, service_id)
        .await?
        .ok_or_else(|| ApiError::conflict("This service's traffic isn't split."))
}

/// setSplit: another share of visitors. Raising it moves only visitors from
/// the current version to the new one.
pub async fn set(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    percent: i32,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let s = owned(tx, user, service_id).await?;
    check_percent(percent)?;
    if !matches!(s.state(), "starting" | "running") {
        return Err(ApiError::conflict("This split is ending."));
    }
    save(tx, &s.id, json!({ "percent": percent, "error": null })).await?;
    if s.state() == "running" {
        wake.extend(crate::routes::changed(tx, service_id, true).await?);
    }
    log(tx, service_id, &user.name, "split.changed", "info", |n| {
        format!("{percent}% of {n}'s visitors get the new version")
    })
    .await?;
    Ok(json!({ "ok": true }))
}

/// stopSplit: everyone back to the current version, then the new one goes.
pub async fn stop(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let s = owned(tx, user, service_id).await?;
    if s.state() == "finishing" {
        return Err(ApiError::conflict(
            "Everyone is moving to the new version. Cancel that deployment first.",
        ));
    }
    // Deploy on push doesn't give everyone what was just taken back.
    let tried: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT c FROM (SELECT data->'source'->>'commit' AS c FROM pyo.deployments WHERE service_id = $1
                                 UNION ALL SELECT split->>'head' FROM pyo.services WHERE id = $1) x WHERE c IS NOT NULL AND c <> ''",
    )
    .bind(&s.id)
    .fetch_all(&mut **tx)
    .await?;
    sqlx::query("UPDATE pyo.services SET skip_commits = $2 WHERE id = $1")
        .bind(service_id)
        .bind(&tried)
        .execute(&mut **tx)
        .await?;
    end(tx, &s, wake).await?;
    log(tx, service_id, &user.name, "split.stopped", "info", |n| {
        format!("Stopped splitting {n}'s traffic. Everyone gets the current version")
    })
    .await?;
    Ok(json!({ "ok": true }))
}

/// finishSplit: the service itself gets what the new version runs, then
/// the split ends.
pub async fn finish(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let s = owned(tx, user, service_id).await?;
    let live = match (s.state(), &s.live) {
        ("running", Some(live)) => live.clone(),
        ("starting", _) => {
            return Err(ApiError::conflict("The new version isn't running yet."));
        }
        _ => return Err(ApiError::conflict("This split is already ending.")),
    };
    let deployment = new_id("dpl");
    let cluster = deploy::create(
        tx,
        DeployRequest {
            deployment_id: &deployment,
            service_id,
            trigger: "split",
            actor: &user.name,
            rollback_of: None,
            retry_of: None,
            promote: Some(&live),
            commit: None,
            upload: None,
            reference: None,
        },
    )
    .await?;
    save(tx, &s.id, json!({ "state": "finishing", "deployment": deployment, "error": null })).await?;
    wake.push(cluster);
    log(tx, service_id, &user.name, "split.finished", "info", |n| {
        format!("Sending everyone to {n}'s new version")
    })
    .await?;
    let mut out = json!({ "ok": true, "deploymentId": deployment });
    if let Some(w) = deploy::warning_of(tx, &deployment).await? {
        out["warning"] = json!(w);
    }
    Ok(out)
}

/// The routes go back to one version. The copy goes once they have
/// ([`routes_synced`]), so no visitor is sent to a version that's gone.
async fn end(tx: &mut Transaction<'_, Postgres>, s: &Split, wake: &mut Vec<String>) -> ApiResult<()> {
    if s.state() == "starting" {
        return crate::previews::delete_copy(tx, &s.id, wake).await;
    }
    save(tx, &s.id, json!({ "state": "stopping", "error": null })).await?;
    let queued = crate::routes::changed_waiting(tx, &s.service_id).await?;
    match queued.as_ref().and_then(|q| q.command.clone()) {
        Some(command) => save(tx, &s.id, json!({ "command": command })).await?,
        None => crate::previews::delete_copy(tx, &s.id, wake).await?,
    }
    wake.extend(queued.map(|q| q.cluster_id));
    Ok(())
}

/// Said when the gateway's routes couldn't change.
const ROUTES_FAILED: &str = "Couldn't change how visitors are shared between the versions. The activity log says why.";

/// The agent answered a routes sync: when it was a split's end, its copy
/// goes. When it failed, both versions keep running, and the split says so.
pub async fn routes_synced(
    tx: &mut Transaction<'_, Postgres>,
    command_id: &str,
    command: &Value,
    ok: bool,
    wake: &mut Vec<String>,
) -> ApiResult<()> {
    if command["kind"] != json!("sync_routes") {
        return Ok(());
    }
    let Some(s) = of(tx, command["service"]["serviceId"].as_str().unwrap_or("")).await? else {
        return Ok(());
    };
    let ending = s.state() == "stopping" && s.split["command"].as_str() == Some(command_id);
    let said = s.split["error"].as_str() == Some(ROUTES_FAILED);
    match (ending, ok) {
        (true, true) => crate::previews::delete_copy(tx, &s.id, wake).await?,
        (true, false) => {
            save(tx, &s.id, json!({ "state": "running", "command": null, "error": "Couldn't stop the split, so both versions keep running. Try again. The activity log says why." })).await?;
        }
        (false, false) => save(tx, &s.id, json!({ "error": ROUTES_FAILED })).await?,
        (false, true) if said => save(tx, &s.id, json!({ "error": null })).await?,
        (false, true) => {}
    }
    Ok(())
}

/// A deployment ended: the new version's own (visitors get it from now
/// on), or the service's that finishes the split.
pub async fn deployment_settled(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    deployment_id: &str,
    outcome: &str,
    wake: &mut Vec<String>,
) -> ApiResult<()> {
    if let Some(s) = of_copy(tx, service_id).await? {
        let starting = s.state() == "starting";
        if outcome != "succeeded" {
            let error = match (starting, outcome) {
                (true, "cancelled") => "The new version's deploy was cancelled. Everyone gets the current version.",
                (true, _) => "The new version didn't start. Everyone gets the current version.",
                (false, "cancelled") => "The new version's last deploy was cancelled. It still runs the one before.",
                (false, _) => "The new version's last deploy failed. It still runs the one before.",
            };
            save(tx, &s.id, json!({ "error": error })).await?;
            return Ok(());
        }
        let now = now_ms();
        let mut change = json!({ "versionSince": now, "error": null });
        if starting {
            change["state"] = json!("running");
            change["startedAt"] = json!(now);
        }
        save(tx, &s.id, change).await?;
        // Its ports or files may have changed with it.
        wake.extend(crate::routes::changed(tx, &s.service_id, true).await?);
        return Ok(());
    }
    let Some(s) = of(tx, service_id).await? else {
        return Ok(());
    };
    if s.state() != "finishing" || s.split["deployment"].as_str() != Some(deployment_id) {
        return Ok(());
    }
    if outcome == "succeeded" {
        return end(tx, &s, wake).await;
    }
    let error = if outcome == "cancelled" {
        "Sending everyone to the new version was cancelled. The split goes on."
    } else {
        "Couldn't send everyone to the new version. The split goes on."
    };
    save(tx, &s.id, json!({ "state": "running", "deployment": null, "error": error })).await?;
    Ok(())
}

/// The service is being deleted: its new version goes with it. A new
/// version deleted on its own ends the split: the routes first drop it.
pub async fn service_deleted(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    wake: &mut Vec<String>,
) -> ApiResult<()> {
    if let Some(s) = of(tx, service_id).await? {
        return crate::previews::delete_copy(tx, &s.id, wake).await;
    }
    // Already marked as being deleted, so its split isn't in the routes.
    let main: Option<String> = sqlx::query_scalar("SELECT preview_of FROM pyo.services WHERE id = $1 AND split IS NOT NULL")
        .bind(service_id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten();
    if let Some(main) = main {
        wake.extend(crate::routes::changed(tx, &main, true).await?);
    }
    Ok(())
}

/// Refused while the service's traffic is split.
pub async fn none_running(tx: &mut PgConnection, service_id: &str, otherwise: &'static str) -> ApiResult<()> {
    match of(tx, service_id).await? {
        Some(_) => Err(ApiError::conflict(otherwise)),
        None => Ok(()),
    }
}

/// The new version a deploy hook of the service replaces.
pub async fn replaceable(tx: &mut PgConnection, service_id: &str) -> ApiResult<Option<String>> {
    Ok(of(tx, service_id)
        .await?
        .filter(|s| matches!(s.state(), "starting" | "running"))
        .map(|s| s.id))
}

/// Where a push of `sha` goes: the service itself, or its split's new
/// version. None: nowhere (a stopped split tried it, or the split runs a
/// commit someone picked and `sha` was there before it). `polled`: found
/// by looking at the branch, not told by a webhook.
pub async fn push_target(
    tx: &mut PgConnection,
    service_id: &str,
    sha: &str,
    polled: bool,
) -> ApiResult<Option<String>> {
    let skip: bool = sqlx::query_scalar("SELECT $2 = ANY(skip_commits) FROM pyo.services WHERE id = $1")
        .bind(service_id)
        .bind(sha)
        .fetch_one(&mut *tx)
        .await?;
    let Some(s) = of(tx, service_id).await? else {
        return Ok((!skip).then(|| service_id.to_owned()));
    };
    if !matches!(s.state(), "starting" | "running") {
        return Ok(None);
    }
    // A commit picked by hand stays until the branch moves.
    if polled && s.split["commit"].is_string() {
        match s.split["head"].as_str() {
            None => {
                save(tx, &s.id, json!({ "head": sha })).await?;
                return Ok(None);
            }
            Some(head) if head == sha => return Ok(None),
            Some(_) => {}
        }
    }
    Ok(Some(s.id))
}

/// Whether the new version fails clearly more often than the current one:
/// from 50 requests on, at least 1 point more and twice as often.
fn worse(current: (f64, f64), new: (f64, f64)) -> bool {
    let rate = |(requests, errors): (f64, f64)| if requests > 0.0 { errors / requests } else { 0.0 };
    new.0 >= 50.0 && rate(new) >= rate(current) + 0.01 && rate(new) >= rate(current) * 2.0
}

/// A service's traffic split
///
/// The version some visitors get next to the current one, and how each does.
#[utoipa::path(get, path = "/services/{id}/split", operation_id = "getSplit", tag = "Deployments",
    params(("id" = String, Path, description = "The service.")),
    responses(
        (status = 200, description = "`split`, or null when the service's traffic isn't split. `state`: \"starting\" (the new version isn't up yet, everyone gets the current one), \"running\", \"finishing\" (everyone is moving to the new version) or \"stopping\". `percent`: the share of visitors who get the new version. `startedAt`: when they first did. `error`: what went wrong last. `worse`: the new version fails clearly more often than the current one. `current` and `new`: each version's `serviceId`, `deploymentId` and `status`, and its `requests`, `errors` (5xx answers), `errorRate` and `p95` (ms) since `countedFrom`, when the new version became live. Those are null while they aren't counted (request analytics is off). They come a minute or two late.", body = Object),
        (status = 404, description = "No such service, or it isn't yours to see.", body = crate::error::ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub async fn get(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut tx = crate::rls::begin(&s.db, &user).await?;
    let team_id = team_of(&mut tx, "services", &id).await?;
    require_role(&mut tx, &user, &team_id, Role::Viewer).await?;
    let row: Option<(String, Value, Option<String>, Value)> = sqlx::query_as(
        "SELECT c.id, c.split, a.current_deployment_id, coalesce(a.spec->'domains', '[]')
           FROM pyo.services c JOIN pyo.services a ON a.id = c.preview_of
          WHERE c.preview_of = $1 AND c.split IS NOT NULL AND NOT c.deleting",
    )
    .bind(&id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((copy, split, current, domains)) = row else {
        return Ok(Json(json!({ "split": null })));
    };
    // The new version's newest deployment, also while it isn't live yet.
    let newest: Option<(String, String)> = sqlx::query_as(
        "SELECT id, status FROM pyo.deployments WHERE service_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&copy)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let since = split["versionSince"].as_i64();
    let hosts: Vec<String> = domains
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["hostname"].as_str().map(str::to_lowercase))
        .collect();
    let counted = match since {
        Some(ms) => s.observability.split_versions(&team_id, &id, &hosts, ms / 1000).await?,
        None => None,
    };
    let of = |version: &str| {
        counted
            .as_ref()
            .map(|c| c[version].clone())
            .unwrap_or_else(|| json!({ "requests": null, "errors": null, "errorRate": null, "p95": null }))
    };
    let (mut old, mut new) = (of("current"), of("new"));
    let n = |v: &Value| (v["requests"].as_f64().unwrap_or(0.0), v["errors"].as_f64().unwrap_or(0.0));
    let worse = worse(n(&old), n(&new));
    old["serviceId"] = json!(id);
    old["deploymentId"] = json!(current);
    old["status"] = json!("succeeded");
    new["serviceId"] = json!(copy);
    new["deploymentId"] = json!(newest.as_ref().map(|d| &d.0));
    new["status"] = json!(newest.as_ref().map(|d| &d.1));
    Ok(Json(json!({ "split": {
        "percent": split["percent"], "state": split["state"], "startedAt": split["startedAt"], "error": split["error"],
        "countedFrom": counted.as_ref().and(since), "worse": worse, "current": old, "new": new,
    } })))
}

#[cfg(test)]
mod tests;
