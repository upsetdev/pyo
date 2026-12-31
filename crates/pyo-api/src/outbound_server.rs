//! A service's outbound server: its internet traffic leaves from one chosen
//! server of its cluster, and from a backup while that one can't be reached
//! (pyo-proto's outbound.rs, pyo-agent's outbound/). Kept in its spec as
//! `"outbound": { "server": "...", "backup": "..." }`, absent for each
//! replica's own server. (outbound.rs is something else: where Pyo's own
//! requests may go.)
//!
//! It goes live in place, like where a service runs (placement.rs):
//!
//! - On or off changes the service's replicas (`Command::SetOutbound`): each
//!   new one waits for its route first.
//! - Which server is only in the heartbeat's reply ([`wanted`]), which the
//!   agent hands to the servers' pods. Nothing restarts.
//!
//! The servers' pods (`bundles::sync_outbound`) are there while a service of
//! the cluster has one, and until every server says it's clean after
//! ([`heartbeat`]).

use std::collections::BTreeMap;

use pyo_proto::{
    Command, CronTask,
    outbound::{Outbound, Report, State},
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{
    auth::User,
    error::{ApiError, ApiResult},
    ops::{Role, log_activity, require_role, team_of},
    placement::Server,
};

const AGENT_FIRST: &str =
    "This cluster's agent is too old for an outbound server. Update the agent first.";
const OTHER_NETWORK: &str = "This cluster's network doesn't support an outbound server. It needs the network k3s comes with.";
const TWO_SERVERS: &str = "An outbound server needs a cluster with at least two servers.";
const STATIC_SITE: &str = "This service is a static site, so nothing of it sends outbound traffic.";
const DEPLOY_RUNS: &str = "A deploy is running. Change the outbound server once it finishes.";
const AGENT_AFTER: &str = "This cluster's agent is too old to change it in place. Update the agent, then deploy the service again.";
const PREVIEW_RUNS: &str = "A preview or new version of this service is deploying. Change the outbound server once it finishes.";

/// A spec's outbound server.
pub fn of(spec: &Value) -> Option<Outbound> {
    let name = |k: &str| {
        let s = spec["outbound"][k].as_str()?.trim();
        (!s.is_empty()).then(|| s.to_owned())
    };
    Some(Outbound {
        server: name("server")?,
        backup: name("backup"),
    })
}

/// A spec's outbound server as it's kept: absent when it has none. `old`:
/// the saved spec's, kept when `spec` doesn't say. A client from before it
/// can't turn it off without knowing.
pub fn normalize(spec: &mut Value, old: Option<&Value>) -> ApiResult<()> {
    if spec.get("outbound").is_none()
        && let Some(kept) = old.and_then(|o| o.get("outbound"))
    {
        spec["outbound"] = kept.clone();
    }
    let o = of(spec);
    if o.is_none() && !spec["outbound"].is_null() {
        return Err(ApiError::bad_request(
            "An outbound server is {\"server\": \"server-1\"}, with a \"backup\" if you want one. Null turns it off.",
        ));
    }
    if o.as_ref()
        .is_some_and(|o| o.backup.as_ref() == Some(&o.server))
    {
        return Err(ApiError::bad_request(
            "The backup has to be another server than the outbound server.",
        ));
    }
    put(spec, o.as_ref());
    Ok(())
}

fn put(spec: &mut Value, outbound: Option<&Outbound>) {
    if let Some(s) = spec.as_object_mut() {
        s.remove("outbound");
        if let Some(o) = outbound {
            s.insert("outbound".into(), json!(o));
        }
    }
}

/// Whether a cluster can do it, and why not: "agent" (it, or its install,
/// is too old), "network" (not k3s's own) or "servers" (fewer than two a
/// service could pick).
/// `stored`: the cluster's capabilities as its heartbeat left them.
fn unavailable(stored: &Value, servers: usize) -> Option<&'static str> {
    let install = &stored["agentInstall"];
    match stored["outboundNetwork"].as_bool() {
        None => Some("agent"),
        _ if !crate::install::bundles_ready(
            install["state"].as_str(),
            install["bundles"].as_bool(),
        ) =>
        {
            Some("agent")
        }
        Some(false) => Some("network"),
        Some(true) if servers < 2 => Some("servers"),
        Some(true) => None,
    }
}

/// Whether a service could pick this server, by its report. Only builds run
/// on a build-only one.
pub fn pickable(report: &Value) -> bool {
    report["builder"] != json!(true)
}

/// `capabilities.outbound` as the dashboard gets it.
pub fn capability(stored: &Value, servers: usize) -> Value {
    let reason = unavailable(stored, servers);
    json!({ "available": reason.is_none(), "reason": reason })
}

/// `outboundState` as the dashboard gets it: null while it's off.
pub fn shown_state(spec: &Value, service_id: &str, stored: &Value) -> Value {
    if of(spec).is_none() {
        return Value::Null;
    }
    let s: State =
        serde_json::from_value(stored["outboundServices"][service_id].clone()).unwrap_or_default();
    json!({
        "state": if s.state.is_empty() { "starting" } else { &s.state },
        "server": s.server,
    })
}

fn names(o: &Outbound) -> impl Iterator<Item = &String> {
    [Some(&o.server), o.backup.as_ref()].into_iter().flatten()
}

/// Why these can't be a service's outbound servers, or None. One it has
/// already (`old`) isn't looked at: a backup can be added while the chosen
/// server is down.
fn refusal(o: &Outbound, old: Option<&Outbound>, servers: &[Server]) -> Option<String> {
    let had = |name: &String| old.is_some_and(|o| names(o).any(|n| n == name));
    for name in names(o).filter(|n| !had(n)) {
        let Some(s) = servers.iter().find(|s| s.name == *name) else {
            return Some(format!("{name} isn't a server of this cluster."));
        };
        if !pickable(&s.report) {
            return Some(format!("{name} only runs builds. Pick another server."));
        }
        if s.report["status"] != json!("ready") {
            return Some(format!("{name} is offline. Pick a server that's online."));
        }
    }
    None
}

/// Refuses an outbound server the cluster can't give the service with
/// `spec`. `old`: what it has now. Turning it off is never refused.
pub async fn check(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    spec: &Value,
    old: Option<&Outbound>,
) -> ApiResult<()> {
    let Some(o) = of(spec) else { return Ok(()) };
    let stored: Value =
        sqlx::query_scalar("SELECT coalesce(capabilities, '{}') FROM pyo.clusters WHERE id = $1")
            .bind(cluster_id)
            .fetch_one(&mut **tx)
            .await?;
    let servers = crate::placement::servers(tx, cluster_id).await?;
    let count = servers.iter().filter(|s| pickable(&s.report)).count();
    match unavailable(&stored, count) {
        Some("agent") => return Err(ApiError::conflict(AGENT_FIRST)),
        Some("network") => return Err(ApiError::conflict(OTHER_NETWORK)),
        Some(_) => return Err(ApiError::conflict(TWO_SERVERS)),
        None => {}
    }
    match refusal(&o, old, &servers) {
        Some(why) => Err(ApiError::bad_request(why)),
        None => Ok(()),
    }
}

/// setServiceOutbound: only this setting, live.
pub async fn set(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    outbound: Option<Choice>,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let team_id = team_of(tx, "services", service_id).await?;
    require_role(tx, user, &team_id, Role::Admin).await?;
    if crate::splits::is_copy(tx, service_id).await?
        || crate::previews::is_copy(&mut **tx, service_id).await?
    {
        return Err(ApiError::conflict(
            "This is a copy of a service. Change the service itself, and its copies follow.",
        ));
    }
    let (cluster_id, mut spec): (String, Value) =
        sqlx::query_as("SELECT cluster_id, spec FROM pyo.services WHERE id = $1 FOR UPDATE")
            .bind(service_id)
            .fetch_one(&mut **tx)
            .await?;
    let old = of(&spec);
    spec["outbound"] = json!(outbound.map(|o| Outbound {
        server: o.server,
        backup: o.backup
    }));
    normalize(&mut spec, None)?;
    if of(&spec) == old {
        return Ok(json!({ "ok": true }));
    }
    check(tx, &cluster_id, &spec, old.as_ref()).await?;
    sqlx::query("UPDATE pyo.services SET spec = $2, updated_at = now() WHERE id = $1")
        .bind(service_id)
        .bind(&spec)
        .execute(&mut **tx)
        .await?;
    let warning = changed(tx, user, service_id, &spec, true, wake).await?;
    Ok(crate::ops::with_warning(json!({ "ok": true }), warning))
}

/// A saved service's outbound server changed: live now unless a deploy
/// takes it out (`live`), in its activity, and in its running copies.
/// Returns what the user has to do for it to take effect, if anything.
pub async fn changed(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    spec: &Value,
    live: bool,
    wake: &mut Vec<String>,
) -> ApiResult<Option<String>> {
    let o = of(spec);
    let mut done = go_live(tx, service_id, spec, live.then_some(DEPLOY_RUNS), wake).await?;
    let (team_id, project_id, name): (String, String, String) =
        sqlx::query_as("SELECT team_id, project_id, name FROM pyo.services WHERE id = $1")
            .bind(service_id)
            .fetch_one(&mut **tx)
            .await?;
    let title = match &o {
        Some(Outbound {
            server,
            backup: Some(b),
        }) => {
            format!("Set {name}'s outbound server to {server}, with {b} as the backup")
        }
        Some(Outbound { server, .. }) => format!("Set {name}'s outbound server to {server}"),
        None => format!("Turned off {name}'s outbound server"),
    };
    log_activity(
        tx,
        &team_id,
        &user.name,
        "service.updated",
        "info",
        &title,
        json!({ "kind": "service", "id": service_id, "label": name }),
        json!({ "projectId": project_id, "serviceId": service_id }),
    )
    .await?;
    // Its previews and the new version of a split: the same traffic.
    let copies: Vec<(String, Value)> = sqlx::query_as(
        "SELECT id, spec FROM pyo.services WHERE preview_of = $1 AND NOT deleting FOR UPDATE",
    )
    .bind(service_id)
    .fetch_all(&mut **tx)
    .await?;
    for (copy, mut copied) in copies {
        put(&mut copied, o.as_ref());
        sqlx::query("UPDATE pyo.services SET spec = $2, updated_at = now() WHERE id = $1")
            .bind(&copy)
            .bind(&copied)
            .execute(&mut **tx)
            .await?;
        done &= go_live(tx, &copy, &copied, Some(PREVIEW_RUNS), wake).await?;
    }
    Ok((!done).then(|| AGENT_AFTER.to_owned()))
}

/// The live version takes it too, so a failed rollout that goes back to it
/// keeps it, and what runs of it is changed in place. Refused with `busy`
/// while a deploy runs: that one was sent with the old setting. No `busy`:
/// a deploy is about to take it out, so nothing is changed in place. False:
/// the agent is too old to be told (it would stop at a command it doesn't
/// know), so what runs stays as it is until the next deploy.
async fn go_live(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    spec: &Value,
    busy: Option<&str>,
    wake: &mut Vec<String>,
) -> ApiResult<bool> {
    let (cluster_id, current, in_flight, knows): (String, Option<String>, bool, bool) = sqlx::query_as(
        "SELECT s.cluster_id, s.current_deployment_id,
                EXISTS (SELECT 1 FROM pyo.deployments WHERE service_id = $1 AND status NOT IN ('succeeded', 'failed', 'cancelled')),
                coalesce(c.capabilities->>'outboundNetwork', '') <> ''
           FROM pyo.services s JOIN pyo.clusters c ON c.id = s.cluster_id WHERE s.id = $1",
    )
    .bind(service_id)
    .fetch_one(&mut **tx)
    .await?;
    if in_flight && let Some(busy) = busy {
        return Err(ApiError::conflict(busy));
    }
    let Some(current) = current else {
        return Ok(true);
    };
    let mut live: Value = sqlx::query_scalar("SELECT spec FROM pyo.deployments WHERE id = $1")
        .bind(&current)
        .fetch_one(&mut **tx)
        .await?;
    let o = of(spec);
    // A static site runs on the cluster's static server, not on its own.
    if !live["site"].is_null() {
        return match o {
            Some(_) => Err(ApiError::conflict(STATIC_SITE)),
            None => Ok(true),
        };
    }
    put(&mut live, o.as_ref());
    sqlx::query("UPDATE pyo.deployments SET spec = $2 WHERE id = $1")
        .bind(&current)
        .bind(&live)
        .execute(&mut **tx)
        .await?;
    if busy.is_none() {
        return Ok(true);
    }
    if !knows {
        return Ok(false);
    }
    // The servers' pods first: the replicas wait for them.
    if o.is_some() {
        crate::bundles::sync_outbound(tx, &cluster_id, true).await?;
    }
    let service = crate::ops::service_ref(tx, service_id).await?;
    let cron_jobs: Vec<CronTask> =
        serde_json::from_value(spec["cronJobs"].clone()).unwrap_or_default();
    crate::deploy::enqueue(
        tx,
        &cluster_id,
        Command::SetOutbound {
            service,
            outbound: o,
            cron_jobs,
        },
    )
    .await?;
    wake.push(cluster_id);
    Ok(true)
}

/// A deploy of a service with an outbound server: refused on a cluster
/// whose agent would leave it out (an older one, after a rollback), and
/// the servers' pods are sent with it if they aren't there.
pub async fn deploying(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<()> {
    let network: Option<bool> = sqlx::query_scalar(
        "SELECT (capabilities->>'outboundNetwork')::boolean FROM pyo.clusters WHERE id = $1",
    )
    .bind(cluster_id)
    .fetch_one(&mut **tx)
    .await?;
    match network {
        None => Err(ApiError::conflict(AGENT_FIRST)),
        Some(false) => Err(ApiError::conflict(OTHER_NETWORK)),
        Some(true) => crate::bundles::sync_outbound(tx, cluster_id, true).await,
    }
}

/// The services of a cluster with an outbound server, by id: what the
/// heartbeat's reply tells the agent.
pub async fn wanted(
    db: &mut sqlx::PgConnection,
    cluster_id: &str,
) -> ApiResult<BTreeMap<String, Outbound>> {
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT id, jsonb_build_object('outbound', spec->'outbound') FROM pyo.services
          WHERE cluster_id = $1 AND NOT deleting AND jsonb_typeof(spec->'outbound') = 'object'",
    )
    .bind(cluster_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, s)| Some((id, of(&s)?)))
        .collect())
}

/// The services that leave from a server, chosen or as the backup. Not
/// their previews: those follow.
async fn using(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    server: &str,
) -> ApiResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT name FROM pyo.services
          WHERE cluster_id = $1 AND NOT deleting AND preview_of IS NULL
            AND $2 IN (spec->'outbound'->>'server', spec->'outbound'->>'backup') ORDER BY name",
    )
    .bind(cluster_id)
    .bind(server)
    .fetch_all(&mut **tx)
    .await?)
}

/// Refuses to take a server away while a service leaves from it. By force
/// and offline too: their outbound traffic would stop, or has.
pub async fn not_in_use(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    server: &str,
) -> ApiResult<()> {
    let services = using(tx, cluster_id, server).await?;
    if services.is_empty() {
        return Ok(());
    }
    Err(ApiError::conflict(format!(
        "The outbound traffic of these services leaves from {server}, or falls back to it: {}. Change their outbound server first.",
        services.join(", ")
    )))
}

// ── The heartbeat ───────────────────────────────────────────────────────────

/// Which services are said to be blocked after this report, and what's new:
/// blocked now, and back. One nobody reports on (its replicas restart)
/// stays as it was.
fn alerts<'a>(
    said: &[String],
    services: &'a BTreeMap<String, State>,
    wanted: &BTreeMap<String, Outbound>,
) -> (Vec<String>, Vec<(&'a str, bool)>) {
    let mut now: Vec<String> = said
        .iter()
        .filter(|id| wanted.contains_key(*id))
        .cloned()
        .collect();
    let mut news = vec![];
    for (id, s) in services.iter().filter(|(id, _)| wanted.contains_key(*id)) {
        let was = now.contains(id);
        match s.state.as_str() {
            "blocked" if !was => {
                now.push(id.clone());
                news.push((id.as_str(), true));
            }
            "active" | "backup" if was => {
                now.retain(|x| x != id);
                news.push((id.as_str(), false));
            }
            _ => {}
        }
    }
    (now, news)
}

/// What a heartbeat says of it: kept with the cluster's capabilities
/// (`outboundServices`, `outboundBlocked`), alerts, and the servers' pods
/// as they're needed. `before`: the capabilities as they were.
pub async fn heartbeat(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    cluster_id: &str,
    before: &Value,
    report: Option<&Report>,
) -> ApiResult<()> {
    let wanted = wanted(tx, cluster_id).await?;
    let none = Report::default();
    let services = &report.unwrap_or(&none).services;
    let said: Vec<String> =
        serde_json::from_value(before["outboundBlocked"].clone()).unwrap_or_default();
    let (blocked, news) = alerts(&said, services, &wanted);
    if !services.is_empty() || !blocked.is_empty() {
        sqlx::query("UPDATE pyo.clusters SET capabilities = capabilities || jsonb_build_object('outboundServices', $2::jsonb, 'outboundBlocked', $3::jsonb) WHERE id = $1")
            .bind(cluster_id)
            .bind(json!(services))
            .bind(json!(blocked))
            .execute(&mut **tx)
            .await?;
    }
    for (id, blocked) in news {
        let Some((name, project_id)): Option<(String, String)> =
            sqlx::query_as("SELECT name, project_id FROM pyo.services WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
        else {
            continue;
        };
        let (kind, status, title) = if blocked {
            (
                "service.outbound_blocked",
                "failure",
                format!("{name}'s outbound traffic is stopped. {}", why(&wanted[id])),
            )
        } else {
            (
                "service.outbound_back",
                "success",
                format!("{name}'s outbound traffic is back"),
            )
        };
        log_activity(
            tx,
            team_id,
            "pyo",
            kind,
            status,
            &title,
            json!({ "kind": "service", "id": id, "label": name }),
            json!({ "projectId": project_id, "serviceId": id, "clusterId": cluster_id }),
        )
        .await?;
    }
    crate::bundles::outbound_heartbeat(
        tx,
        cluster_id,
        !wanted.is_empty(),
        report.is_some_and(|r| r.idle),
    )
    .await
}

/// "server-1 can't be reached."
pub fn why(o: &Outbound) -> String {
    match &o.backup {
        Some(b) => format!("{} and {b} can't be reached.", o.server),
        None => format!("{} can't be reached.", o.server),
    }
}

/// The setting as an operation takes it.
#[derive(Debug, Clone, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    /// The server its outbound traffic leaves from, by name.
    pub server: String,
    /// The server that takes over while that one can't be reached. Without one, outbound traffic stops until it's back.
    #[serde(default)]
    pub backup: Option<String>,
}

#[cfg(test)]
#[path = "outbound_server_tests.rs"]
mod tests;
