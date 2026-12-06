//! Builders: where Git sources become images.
//!
//! A builder is a BuildKit daemon plus `pyo-builder`, as a pod pinned to one
//! server of a cluster (the agent runs it), on that cluster's server or a
//! build-only server that joined it. It dials out here with its own token: heartbeats, a long-poll for build jobs, build logs and the
//! result. See deploy.rs for what happens to a finished build.

use crate::error::Json;
use crate::error::Query;
use std::time::Duration;

use axum::{
    Router,
    extract::{FromRequestParts, Path, State},
    http::{StatusCode, request::Parts},
    routing::{get, post},
};
use pyo_proto::{BuildJob, BuildProgress, BuildResult, BuilderHeartbeat, DeploymentProgress};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState, deploy,
    error::{ApiError, ApiResult},
    ids::{secret_token, sha256_hex},
};

/// Bump when the cluster builder's pod spec changes (the agent builds it from
/// EnsureBuilder); builders on an older one get it re-sent. 2: unprivileged,
/// read-only pyo-builder. 3: BuildKit started on demand. 4: a key of its
/// own from the agent (agent_auth.rs), a token only to push to Pyo's door.
/// 5: BuildKit's memory limit. 6: pyo-builder told that limit, to say it
/// when a build runs out of memory.
pub const CLUSTER_BUILDER_SPEC: i32 = 6;

/// BuildKit's memory request and limit for every cluster builder
/// (`PYO_BUILDKIT_MEMORY_REQUEST`, `PYO_BUILDKIT_MEMORY_LIMIT`, like
/// "4Gi"). Unset, the agent sizes them by the builder's server.
fn buildkit_memory() -> (String, String) {
    let v = |k: &str| std::env::var(k).unwrap_or_default().trim().to_owned();
    (
        v("PYO_BUILDKIT_MEMORY_REQUEST"),
        v("PYO_BUILDKIT_MEMORY_LIMIT"),
    )
}

/// The builder's login at Pyo's registry door, when it pushes there (never
/// sent for a cluster's own registry, which needs none). Only its hash is
/// kept: a builder without one gets a hash of nothing anyone holds.
fn door_login(registry_host: &str) -> (String, String) {
    let token = secret_token();
    let hash = sha256_hex(&token);
    if registry_host.is_empty() || registry_host == deploy::INTERNAL_DEFAULT {
        (String::new(), hash)
    } else {
        (token, hash)
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/heartbeat", post(heartbeat))
        .route("/jobs", get(poll))
        .route("/jobs/{id}/progress", post(progress))
        .route("/jobs/{id}/result", post(result))
}

/// The builder a request came from: its key (agent_auth.rs), or its
/// bearer token while it has no key and agents may use tokens.
pub struct BuilderAuth {
    pub id: String,
    pub team_id: String,
}

impl FromRequestParts<AppState> for BuilderAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let gone = || ApiError::new(StatusCode::UNAUTHORIZED, "Pyo doesn't know this builder. If it was removed, add it again in Builders.");
        if let Some(v) = parts.extensions.get::<crate::agent_auth::VerifiedAgent>() {
            let Some(id) = v.builder_id.clone().filter(|_| v.component == crate::agent_auth::BUILDER) else {
                return Err(ApiError::new(StatusCode::FORBIDDEN, "This key isn't a builder's."));
            };
            let team_id: Option<String> = sqlx::query_scalar(
                "SELECT team_id FROM pyo.builders WHERE id = $1 AND cluster_id = $2 AND status <> 'removing'",
            )
            .bind(&id)
            .bind(&v.cluster_id)
            .fetch_optional(&state.db)
            .await?;
            return Ok(BuilderAuth { id, team_id: team_id.ok_or_else(gone)? });
        }
        if crate::agent_auth::refuse_tokens() {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "Builders sign their requests here."));
        }
        let token = parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "Missing builder token."))?;
        // A builder with a key no longer counts with its token (which stays
        // its registry door login).
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT b.id, b.team_id FROM pyo.builders b WHERE b.token_hash = $1 AND b.status <> 'removing'
                AND NOT EXISTS (SELECT 1 FROM pyo.agent_keys k WHERE k.builder_id = b.id AND k.revoked_at IS NULL AND k.expires_at > now())",
        )
        .bind(sha256_hex(token))
        .fetch_optional(&state.db)
        .await?;
        let (id, team_id) = row.ok_or_else(gone)?;
        Ok(BuilderAuth { id, team_id })
    }
}

async fn heartbeat(
    State(s): State<AppState>,
    b: BuilderAuth,
    Json(hb): Json<BuilderHeartbeat>,
) -> ApiResult<Json<Value>> {
    let (status, message) = if hb.buildkit {
        ("ready", None)
    } else {
        ("error", Some("BuildKit isn't answering on this builder."))
    };
    sqlx::query(
        "UPDATE pyo.builders SET status = $2, status_message = $3, last_seen_at = now(),
                info = (info - 'nodeKey') || $4 || CASE WHEN kind = 'server' AND $5::text IS NOT NULL THEN jsonb_build_object('hostname', $5::text) ELSE '{}' END
          WHERE id = $1 AND status <> 'removing'",
    )
    .bind(&b.id)
    .bind(status)
    .bind(message)
    .bind(json!({ "version": hb.version, "cpus": hb.cpus, "memoryGi": hb.memory_gi, "busyWith": hb.busy_with }))
    .bind(&hb.hostname)
    .execute(&s.db)
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PollQuery {
    wait: Option<u64>,
}

/// Whether a builder may build for another of its team's clusters, one
/// without a ready builder of its own. Only while every cluster pulls from
/// Pyo's registry: with in-cluster registries (Pyo Cloud) an image stays in
/// the cluster that built it, so a build goes to the deploy's own cluster.
pub fn builds_for_other_clusters() -> bool {
    !deploy::in_cluster_registries()
}

/// The oldest queued build this builder may take: one for its own cluster,
/// or ([`builds_for_other_clusters`]) for a cluster of its team that has no
/// ready builder. Claims it, and notes on its deployment which builder
/// built it. ($1 team, $2 builder, $3 its cluster, $4 other clusters too.)
const CLAIM_BUILD: &str = "WITH j AS (
       UPDATE pyo.build_jobs SET status = 'running', builder_id = $2, started_at = now()
        WHERE id = (SELECT q.id FROM pyo.build_jobs q JOIN pyo.deployments d ON d.id = q.deployment_id
                     WHERE q.team_id = $1 AND q.status = 'queued'
                       AND (d.cluster_id = $3
                            OR ($4 AND NOT EXISTS (SELECT 1 FROM pyo.builders o
                                                    WHERE o.team_id = q.team_id AND o.cluster_id = d.cluster_id AND o.status = 'ready')))
                     ORDER BY q.created_at LIMIT 1 FOR UPDATE OF q SKIP LOCKED)
        RETURNING job, deployment_id
     ), d AS (
       UPDATE pyo.deployments SET data = data || jsonb_build_object('builderId', $2::text) WHERE id = (SELECT deployment_id FROM j)
     )
     SELECT job FROM j";

/// Whether the builder is in the deployment's own cluster, and that
/// cluster's install takes this Pyo's bundles (bundles.rs
/// `install_current`): an older admission policy would refuse the store.
async fn on_deploys_cluster(db: &sqlx::PgPool, builder_id: &str, deployment_id: &str) -> ApiResult<bool> {
    let cluster: Option<String> = sqlx::query_scalar(
        "SELECT d.cluster_id FROM pyo.builders b JOIN pyo.deployments d ON d.cluster_id = b.cluster_id WHERE b.id = $1 AND d.id = $2",
    )
    .bind(builder_id)
    .bind(deployment_id)
    .fetch_optional(db)
    .await?;
    let Some(cluster) = cluster else {
        return Ok(false);
    };
    let mut tx = db.begin().await?;
    let current = crate::bundles::install_current(&mut tx, &cluster).await?;
    tx.commit().await?;
    Ok(current)
}

/// Hand the oldest queued build this builder may take to it, waiting up
/// to `wait` seconds for one.
async fn poll(
    State(s): State<AppState>,
    b: BuilderAuth,
    Query(q): Query<PollQuery>,
) -> ApiResult<Json<Option<BuildJob>>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(q.wait.unwrap_or(25).min(55));
    let waker = s.waker(&format!("builders:{}", b.team_id)).await;
    let cluster: Option<String> =
        sqlx::query_scalar("SELECT cluster_id FROM pyo.builders WHERE id = $1")
            .bind(&b.id)
            .fetch_one(&s.db)
            .await?;
    loop {
        let notified = waker.notified();
        let row: Option<(Value,)> = sqlx::query_as(CLAIM_BUILD)
            .bind(&b.team_id)
            .bind(&b.id)
            .bind(&cluster)
            .bind(builds_for_other_clusters())
            .fetch_optional(&s.db)
            .await?;
        if let Some((job,)) = row {
            let mut job: BuildJob = serde_json::from_value(job).map_err(anyhow::Error::from)?;
            // Pushed through this builder's way to the registry (its door).
            let host = match &cluster {
                Some(c) => registry_for(&s.db, c).await?,
                None => String::new(),
            };
            if let Some(rest) = job
                .push_repository
                .strip_prefix(&format!("{}/", job.registry_host))
            {
                job.push_repository = format!("{host}/{rest}");
            }
            job.registry_host = host;
            // A static build's files go to the cluster's own store when Pyo
            // has none, from a builder in that cluster (sites.rs).
            job.site_on_cluster = job.upload_site
                && crate::sites::store_on_cluster()
                && on_deploys_cluster(&s.db, &b.id, &job.deployment_id).await?;
            // Into Pyo Storage, or the old store while its files haven't
            // moved (storage.rs).
            if job.site_on_cluster {
                let mut tx = s.db.begin().await?;
                let deploy_cluster: String =
                    sqlx::query_scalar("SELECT cluster_id FROM pyo.deployments WHERE id = $1")
                        .bind(&job.deployment_id)
                        .fetch_one(&mut *tx)
                        .await?;
                job.site_storage = crate::storage::site_storage(&mut tx, &deploy_cluster).await?;
                tx.commit().await?;
            }
            crate::git::prepare_build(&s, &mut job).await;
            return Ok(Json(Some(job)));
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() || s.stopping() {
            return Ok(Json(None));
        }
        let _ = tokio::time::timeout(left.min(Duration::from_secs(5)), notified).await;
    }
}

/// The deployment and cluster of a job this builder is running.
async fn running_job(s: &AppState, b: &BuilderAuth, job_id: &str) -> ApiResult<(String, String)> {
    sqlx::query_as(
        "SELECT j.deployment_id, d.cluster_id FROM pyo.build_jobs j JOIN pyo.deployments d ON d.id = j.deployment_id
          WHERE j.id = $1 AND j.builder_id = $2 AND j.status = 'running'",
    )
    .bind(job_id)
    .bind(&b.id)
    .fetch_optional(&s.db)
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::GONE, "This build isn't running any more: it finished, failed or was cancelled."))
}

async fn progress(
    State(s): State<AppState>,
    b: BuilderAuth,
    Path(id): Path<String>,
    Json(p): Json<BuildProgress>,
) -> ApiResult<Json<Value>> {
    let (deployment_id, cluster_id) = running_job(&s, &b, &id).await?;
    // A static build whose files go to the cluster's store: the store
    // starts while the image is built (sites.rs `wanted`).
    if p.static_site
        && crate::sites::store_on_cluster()
        && on_deploys_cluster(&s.db, &b.id, &deployment_id).await?
    {
        let mut tx = s.db.begin().await?;
        let marked = sqlx::query(
            "UPDATE pyo.deployments SET data = data || '{\"staticBuild\": true}' WHERE id = $1 AND NOT coalesce((data->>'staticBuild')::boolean, false)",
        )
        .bind(&deployment_id)
        .execute(&mut *tx)
        .await?;
        if marked.rows_affected() > 0 {
            crate::sites::sync(&mut tx, &cluster_id).await?;
        }
        tx.commit().await?;
    }
    if let Some(commit) = &p.commit {
        sqlx::query(
            "UPDATE pyo.deployments SET data = data || jsonb_build_object('revision', $2::text, 'revisionLabel', left($2::text, 7)) WHERE id = $1",
        )
        .bind(&deployment_id)
        .bind(commit)
        .execute(&s.db)
        .await?;
    }
    let dp = DeploymentProgress {
        status: p.stage.clone(),
        logs: p.logs,
        ..Default::default()
    };
    deploy::apply_progress(&s, &cluster_id, &deployment_id, dp).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn result(
    State(s): State<AppState>,
    b: BuilderAuth,
    Path(id): Path<String>,
    Json(r): Json<BuildResult>,
) -> ApiResult<Json<Value>> {
    crate::git::after_build(&s, &id).await;
    if let Some(cluster) = deploy::finish_build(&s, &id, &b.id, r).await? {
        s.wake(&cluster).await;
    }
    Ok(Json(json!({ "ok": true })))
}

/// Adds a builder on a server of one of the team's clusters (kind
/// "cluster") and asks its agent to start it.
pub async fn add_on_server(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    config: &crate::Config,
    id: &str,
    team_id: &str,
    name: &str,
    cluster_id: &str,
    node: &str,
) -> ApiResult<()> {
    let registry_host = registry_for(&mut **tx, cluster_id).await?;
    let (token, hash) = door_login(&registry_host);
    sqlx::query("INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, info) VALUES ($1, $2, $3, 'cluster', $4, $5, $6, jsonb_build_object('specVersion', $7::int, 'image', $8::text, 'agentVersion', (SELECT agent_version FROM pyo.clusters WHERE id = $4)))")
        .bind(id)
        .bind(team_id)
        .bind(name)
        .bind(cluster_id)
        .bind(node)
        .bind(hash)
        .bind(CLUSTER_BUILDER_SPEC)
        .bind(&config.builder_image)
        .execute(&mut **tx)
        .await?;
    let (buildkit_memory_request, buildkit_memory_limit) = buildkit_memory();
    let spec = pyo_proto::BuilderSpec {
        builder_id: id.to_owned(),
        server: node.to_owned(),
        api_url: config.agent_api_url.clone(),
        token,
        image: config.builder_image.clone(),
        registry_host,
        buildkit_memory_request,
        buildkit_memory_limit,
    };
    deploy::enqueue(
        tx,
        cluster_id,
        pyo_proto::Command::EnsureBuilder(Box::new(spec)),
    )
    .await?;
    Ok(())
}

/// Where a builder on this cluster pushes (deploy.rs `builder_registry`):
/// the registry door, logged in with the builder's own token. Empty when it
/// can't reach Pyo's registry (another cluster, without a tailnet).
async fn registry_for<'e>(db: impl sqlx::PgExecutor<'e>, cluster_id: &str) -> sqlx::Result<String> {
    let ours: bool = sqlx::query_scalar(
        "SELECT coalesce((SELECT same_cluster FROM pyo.clusters WHERE id = $1), false)",
    )
    .bind(cluster_id)
    .fetch_one(db)
    .await?;
    Ok(deploy::builder_registry(ours).unwrap_or_default())
}

/// The server a new team's first builder runs on: the control plane of the
/// server Pyo runs on (ready first), else any.
fn first_builder_server(nodes: &[pyo_proto::ServerReport]) -> Option<&str> {
    let cp = |n: &&pyo_proto::ServerReport| n.roles.iter().any(|r| r == "control-plane");
    nodes
        .iter()
        .find(|n| cp(n) && n.status == "ready")
        .or_else(|| nodes.iter().find(|n| n.status == "ready"))
        .or_else(|| nodes.iter().find(cp))
        .or(nodes.first())
        .map(|n| n.name.as_str())
}

/// The first time the server Pyo runs on connects (or, with in-cluster
/// registries, a team's cluster), a team without builders gets one there,
/// named after the server: Git deploys work from the start. With in-cluster
/// registries each cluster builds its own images, so each cluster without a
/// builder gets one. Only then, so a builder removed later stays removed.
/// Returns its name.
pub async fn first_on_this_server(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    config: &crate::Config,
    cluster_id: &str,
    team_id: &str,
    nodes: &[pyo_proto::ServerReport],
) -> ApiResult<Option<String>> {
    let Some(node) = first_builder_server(nodes) else {
        return Ok(None);
    };
    let have: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pyo.builders WHERE team_id = $1 AND ($3 OR cluster_id = $2))",
    )
    .bind(team_id)
    .bind(cluster_id)
    .bind(builds_for_other_clusters())
    .fetch_one(&mut **tx)
    .await?;
    if have {
        return Ok(None);
    }
    let name = crate::agent::host_label(node).unwrap_or_else(|| "local".into());
    let id = crate::ids::new_id("bld");
    add_on_server(tx, config, &id, team_id, &name, cluster_id, node).await?;
    crate::ops::log_activity(
        tx,
        team_id,
        "Pyo",
        "team.updated",
        "info",
        &format!("Added builder {name}"),
        json!({ "kind": "team", "id": team_id, "label": name }),
        json!({}),
    )
    .await?;
    Ok(Some(name))
}

/// Moves builders along: re-sends outdated builder specs, marks quiet
/// builders offline and fails builds nobody finished.
pub async fn watcher(s: AppState) {
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    loop {
        tick.tick().await;
        if let Some(Err(e)) =
            crate::bg::as_leader(&s.db, crate::bg::LOCK_BUILDERS, || watch_once(&s)).await
        {
            tracing::warn!(error = %format!("{e:#}"), "builder watcher");
        }
    }
}

/// Builders whose pod spec is re-sent: made with an older one, or with
/// another builder image (Pyo was updated), or by another version of the
/// cluster's agent (it picks BuildKit's image, so an agent updated after
/// Pyo has a newer one), or without a key of their own
/// where the agent gives them one (an agent updated since, or keys revoked
/// by a new connect command). Also builders on a new server, once it has
/// joined its cluster and is ready (they start at spec version 0). A
/// builder in the middle of a build moves after it. A keyless builder is
/// asked again at most every 10 minutes.
const OUTDATED_BUILDERS: &str = "SELECT b.id, b.cluster_id, b.server FROM pyo.builders b JOIN pyo.clusters c ON c.id = b.cluster_id
      WHERE b.kind IN ('cluster', 'server') AND b.status <> 'removing' AND b.server IS NOT NULL
        AND (coalesce((b.info->>'specVersion')::int, 1) < $1
             OR (b.info->>'image' IS DISTINCT FROM $2 AND b.info->>'busyWith' IS NULL AND b.status = 'ready')
             OR (c.agent_version IS NOT NULL AND b.info->>'agentVersion' IS DISTINCT FROM c.agent_version
                 AND b.info->>'busyWith' IS NULL AND b.status = 'ready')
             OR (coalesce((c.capabilities->>'componentKeys')::bool, false) AND b.info->>'busyWith' IS NULL
                 AND coalesce((b.info->>'keyAskedAt')::bigint, 0) < pyo.ms(now() - interval '10 minutes')
                 AND NOT EXISTS (SELECT 1 FROM pyo.agent_keys k WHERE k.builder_id = b.id AND k.revoked_at IS NULL AND k.expires_at > now())))
        AND (b.kind = 'cluster' OR EXISTS (
          SELECT 1 FROM pyo.servers n WHERE n.cluster_id = b.cluster_id AND n.name = b.server AND n.report->>'status' = 'ready'))";

/// Re-send the pod spec to builders that need it ([`OUTDATED_BUILDERS`]).
/// Only the door login's hash is stored, so each gets a fresh one with it.
async fn refresh_cluster_builders(s: &AppState) -> anyhow::Result<()> {
    let outdated: Vec<(String, String, String)> = sqlx::query_as(OUTDATED_BUILDERS)
        .bind(CLUSTER_BUILDER_SPEC)
        .bind(&s.config.builder_image)
        .fetch_all(&s.db)
        .await?;
    for (id, cluster_id, node) in outdated {
        let mut tx = s.db.begin().await?;
        let registry_host = registry_for(&mut *tx, &cluster_id).await?;
        let (token, hash) = door_login(&registry_host);
        sqlx::query(
            "UPDATE pyo.builders SET token_hash = $2, info = info || jsonb_build_object('specVersion', $3::int, 'image', $4::text, 'keyAskedAt', pyo.ms(now()),
                        'agentVersion', (SELECT agent_version FROM pyo.clusters c WHERE c.id = pyo.builders.cluster_id)),
                    status_message = CASE WHEN kind = 'server' THEN 'Starting the builder.' ELSE status_message END WHERE id = $1",
        )
            .bind(&id)
            .bind(hash)
            .bind(CLUSTER_BUILDER_SPEC)
            .bind(&s.config.builder_image)
            .execute(&mut *tx)
            .await?;
        let (buildkit_memory_request, buildkit_memory_limit) = buildkit_memory();
        let spec = pyo_proto::BuilderSpec {
            builder_id: id.clone(),
            server: node,
            api_url: s.config.agent_api_url.clone(),
            token,
            image: s.config.builder_image.clone(),
            registry_host,
            buildkit_memory_request,
            buildkit_memory_limit,
        };
        deploy::enqueue(
            &mut tx,
            &cluster_id,
            pyo_proto::Command::EnsureBuilder(Box::new(spec)),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
        tx.commit().await?;
        s.wake(&cluster_id).await;
        tracing::info!(builder = %id, "re-sent builder spec");
    }
    Ok(())
}

/// The longest a build may take, and wait for a builder before that:
/// `PYO_BUILD_TIMEOUT_MINUTES`, 60 by default (at least 5).
pub fn build_timeout_minutes() -> i32 {
    std::env::var("PYO_BUILD_TIMEOUT_MINUTES")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
        .map_or(60, |m| m.max(5))
}

/// Builds that fail now ($1: [`build_timeout_minutes`]), with why: one
/// running that long ("timeout"); one whose builder went quiet for 5
/// minutes, was removed, or has said since it started that it's busy with
/// something else (restarted, or its result never came) ("lost"); one
/// queued that long with no builder taking it ("queued"). A build that
/// takes long is fine while its builder says it's on it: a deployment's
/// own rollout timeout (deploy.rs `STALE_ROLLOUTS`) waits for its build.
pub(crate) const STALE_BUILDS: &str = "UPDATE pyo.build_jobs j SET status = 'failed', finished_at = now()
      FROM (SELECT j.id,
                   CASE WHEN j.status = 'queued' THEN 'queued'
                        WHEN j.started_at < now() - make_interval(mins => $1) THEN 'timeout'
                        ELSE 'lost' END AS why
              FROM pyo.build_jobs j LEFT JOIN pyo.builders b ON b.id = j.builder_id
             WHERE (j.status = 'queued' AND j.created_at < now() - make_interval(mins => $1))
                OR (j.status = 'running' AND (
                      j.started_at < now() - make_interval(mins => $1)
                      OR b.id IS NULL
                      OR coalesce(b.last_seen_at, j.started_at) < now() - interval '5 minutes'
                      OR (b.last_seen_at > j.started_at + interval '1 minute' AND b.info->>'busyWith' IS DISTINCT FROM j.id)))
             FOR UPDATE OF j SKIP LOCKED) w
     WHERE j.id = w.id
     RETURNING j.deployment_id, (SELECT cluster_id FROM pyo.deployments d WHERE d.id = j.deployment_id), w.why";

async fn watch_once(s: &AppState) -> anyhow::Result<()> {
    refresh_cluster_builders(s).await?;
    // Folders sent with `pyo deploy` that were never built in time.
    crate::source_uploads::sweep(&s.db).await?;
    sqlx::query("UPDATE pyo.builders SET status = 'offline' WHERE status = 'ready' AND last_seen_at < now() - interval '60 seconds'").execute(&s.db).await?;
    let minutes = build_timeout_minutes();
    let stale: Vec<(String, String, String)> = sqlx::query_as(STALE_BUILDS)
        .bind(minutes)
        .fetch_all(&s.db)
        .await?;
    for (dep, cluster, why) in stale {
        let (reason, message) = match why.as_str() {
            "timeout" => (
                "BuildTimeout",
                format!("The build took longer than {minutes} minutes."),
            ),
            "queued" => (
                "NoBuilder",
                format!("No builder started this build within {minutes} minutes."),
            ),
            _ => (
                "BuilderLost",
                "The builder stopped reporting on this build.".to_owned(),
            ),
        };
        let p = DeploymentProgress {
            status: "failed".into(),
            failure: Some(pyo_proto::Failure {
                stage: "building".into(),
                reason: reason.into(),
                message,
            }),
            ..Default::default()
        };
        let _ = deploy::apply_progress(s, &cluster, &dep, p).await;
    }

    Ok(())
}

#[cfg(test)]
pub(crate) mod first_builder_tests {
    use super::*;
    use crate::teamsec_tests::run_big;

    pub(crate) fn node(name: &str, roles: &[&str], status: &str) -> pyo_proto::ServerReport {
        serde_json::from_value(json!({
            "name": name, "roles": roles, "status": status, "schedulable": true, "maintenance": false,
            "kubeletVersion": "", "osImage": "", "arch": "amd64", "containerRuntime": "", "internalIP": "10.0.0.1", "externalIP": null,
            "capacity": pyo_proto::ServerCapacity::default(), "usage": pyo_proto::ServerUsage::default(), "podCount": 0, "conditions": [], "createdAt": 0,
        }))
        .unwrap()
    }

    #[test]
    fn the_first_builder_goes_on_the_control_plane() {
        let nodes = [
            node("w1", &["worker"], "ready"),
            node("server-1", &["control-plane", "worker"], "ready"),
        ];
        assert_eq!(first_builder_server(&nodes), Some("server-1"));
        // Not ready yet: a ready server first.
        let nodes = [
            node("w1", &["worker"], "ready"),
            node("server-1", &["control-plane"], "not_ready"),
        ];
        assert_eq!(first_builder_server(&nodes), Some("w1"));
        assert_eq!(
            first_builder_server(&[node("server-1", &["control-plane"], "unknown")]),
            Some("server-1")
        );
        assert_eq!(first_builder_server(&[]), None);
    }

    fn config() -> crate::Config {
        crate::Config {
            agent_api_url: "http://pyo.pyo-system:8000".into(),
            agent_image: String::new(),
            waf_image: String::new(),
            geoip_image: String::new(),
            cookie_secure: false,
            allow_signup: false,
            builder_image: "builder@sha256:00".into(),
            relay_addr: None,
        }
    }

    /// Against a real Postgres (DATABASE_URL, a throwaway one): a team
    /// without builders gets one on its server, named after it; a team
    /// that has one gets none.
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn a_new_team_gets_its_first_builder_on_this_server() {
        run_big(async {
            let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
                .await
                .unwrap();
            crate::migrate::run(&pool).await.unwrap();
            crate::vault::init(crate::vault::Vault::new(
                pool.clone(),
                crate::vault::Provider::from_env(),
            ));
            let run = crate::ids::new_id("t");
            let (team, cluster) = (format!("team_{run}"), format!("cl_{run}"));
            sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
                .bind(&team)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash) VALUES ($1, $2, 'local', $1)").bind(&cluster).bind(&team).execute(&pool).await.unwrap();
            let nodes = [node("Server-1.lan", &["control-plane", "worker"], "ready")];

            for _ in 0..2 {
                let mut tx = pool.begin().await.unwrap();
                first_on_this_server(&mut tx, &config(), &cluster, &team, &nodes)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            }
            let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
                "SELECT name, kind, status, server FROM pyo.builders WHERE team_id = $1",
            )
            .bind(&team)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                rows,
                vec![(
                    "server-1".into(),
                    "cluster".into(),
                    "provisioning".into(),
                    Some("Server-1.lan".into())
                )]
            );
            let sent: i64 = sqlx::query_scalar("SELECT count(*) FROM pyo.commands WHERE cluster_id = $1 AND command->>'kind' = 'ensure_builder'").bind(&cluster).fetch_one(&pool).await.unwrap();
            assert_eq!(sent, 1);

            sqlx::query("DELETE FROM pyo.teams WHERE id = $1")
                .bind(&team)
                .execute(&pool)
                .await
                .unwrap();
        })
    }

    /// Against a real Postgres: a long build isn't a stuck rollout while
    /// its builder says it's on it, and a rollout's timeout starts when it's
    /// sent, not when its deployment was made.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn long_builds_go_on_while_their_builder_reports() {
        let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
            .await
            .unwrap();
        crate::migrate::run(&pool).await.unwrap();
        let run = crate::ids::random_string(8);
        let (team, cluster, project, service) = (
            format!("team_l{run}"),
            format!("cl_l{run}"),
            format!("prj_l{run}"),
            format!("svc_l{run}"),
        );
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash) VALUES ($1, $2, $1, $1)")
            .bind(&cluster)
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'p', $1)")
            .bind(&project)
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
        q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec) VALUES ($1, $2, $3, $4, 'web', '{}')").bind(&service).bind(&team).bind(&project).bind(&cluster).execute(&pool).await.unwrap();
        // A deployment made `age` minutes ago, with its data.
        let deployment = |name: &str, status: &str, age: i32, data: Value| {
            let (pool, team, project, service, cluster) = (
                pool.clone(),
                team.clone(),
                project.clone(),
                service.clone(),
                cluster.clone(),
            );
            let (id, status) = (format!("dpl_{name}{run}"), status.to_owned());
            async move {
                sqlx::query("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, '{}', now() - make_interval(mins => $8))")
                    .bind(&id).bind(&team).bind(&project).bind(&service).bind(&cluster).bind(&status).bind(data).bind(age)
                    .execute(&pool).await.unwrap();
                id
            }
        };
        // A builder that last said it's busy with `busy`, `seen` minutes ago.
        let builder = |name: &str, busy: Option<String>, seen: i32| {
            let (pool, team, cluster) = (pool.clone(), team.clone(), cluster.clone());
            let id = format!("bld_{name}{run}");
            async move {
                sqlx::query("INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, status, info, last_seen_at) VALUES ($1, $2, $1, 'cluster', $3, 's', $1, 'ready', jsonb_build_object('busyWith', $4::text), now() - make_interval(mins => $5))")
                    .bind(&id).bind(&team).bind(&cluster).bind(busy).bind(seen)
                    .execute(&pool).await.unwrap();
                id
            }
        };
        // A build job of `dep`, `status` since `age` minutes ago.
        let job = |name: &str, dep: &str, status: &str, builder: Option<&str>, age: i32| {
            let (pool, team) = (pool.clone(), team.clone());
            let (id, dep, status, builder) = (
                format!("bj_{name}{run}"),
                dep.to_owned(),
                status.to_owned(),
                builder.map(str::to_owned),
            );
            async move {
                sqlx::query("INSERT INTO pyo.build_jobs (id, team_id, deployment_id, job, status, builder_id, created_at, started_at) VALUES ($1, $2, $3, '{}', $4, $5, now() - make_interval(mins => $6), CASE WHEN $4 = 'queued' THEN NULL ELSE now() - make_interval(mins => $6) END)")
                    .bind(&id).bind(&team).bind(&dep).bind(&status).bind(&builder).bind(age)
                    .execute(&pool).await.unwrap();
                id
            }
        };
        let ms_ago = |min: i64| json!(pyo_proto::now_ms() - min * 60_000);

        // Building for 30 minutes, its builder on it: neither stuck nor lost.
        let busy = deployment("busy", "building", 30, json!({})).await;
        let busy_job = job("busy", &busy, "running", None, 30).await;
        let b1 = builder("busy", Some(busy_job.clone()), 0).await;
        q("UPDATE pyo.build_jobs SET builder_id = $2 WHERE id = $1")
            .bind(&busy_job)
            .bind(&b1)
            .execute(&pool)
            .await
            .unwrap();
        // Its builder came back without it (restarted): lost.
        let gone = deployment("gone", "building", 10, json!({})).await;
        let b2 = builder("gone", None, 0).await;
        job("gone", &gone, "running", Some(&b2), 10).await;
        // Its builder went quiet: lost.
        let quiet = deployment("quiet", "building", 10, json!({})).await;
        let b3 = builder("quiet", None, 6).await;
        let quiet_job = job("quiet", &quiet, "running", Some(&b3), 10).await;
        q("UPDATE pyo.builders SET info = jsonb_build_object('busyWith', $2::text) WHERE id = $1")
            .bind(&b3)
            .bind(&quiet_job)
            .execute(&pool)
            .await
            .unwrap();
        // Building past the build timeout, its builder still on it.
        let long = deployment("long", "building", 70, json!({})).await;
        let long_job = job("long", &long, "running", None, 70).await;
        let b4 = builder("long", Some(long_job.clone()), 0).await;
        q("UPDATE pyo.build_jobs SET builder_id = $2 WHERE id = $1")
            .bind(&long_job)
            .bind(&b4)
            .execute(&pool)
            .await
            .unwrap();
        // No builder took it for the build timeout.
        let waited = deployment("waited", "building", 70, json!({})).await;
        job("waited", &waited, "queued", None, 70).await;
        // Built after 40 minutes, rolling out for 2: not stuck.
        let rolling = deployment("rolling", "deploying", 42, json!({ "sentAt": ms_ago(2) })).await;
        job("rolling", &rolling, "succeeded", None, 42).await;
        // Rolling out for 10 minutes without a word from the agent: stuck.
        let stuck = deployment("stuck", "deploying", 50, json!({ "sentAt": ms_ago(10) })).await;
        job("stuck", &stuck, "succeeded", None, 50).await;

        let stale: Vec<String> =
            sqlx::query_as::<_, (String, String)>(crate::deploy::STALE_ROLLOUTS)
                .bind((crate::deploy::ROLLOUT_TIMEOUT_SECS + 120) as f64)
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .map(|(id, _)| id)
                .filter(|id| id.ends_with(&run))
                .collect();
        assert_eq!(
            stale,
            std::slice::from_ref(&stuck),
            "only the rollout the agent went quiet on"
        );

        let mut failed: Vec<(String, String, String)> = sqlx::query_as(STALE_BUILDS)
            .bind(60)
            .fetch_all(&pool)
            .await
            .unwrap();
        failed.retain(|(d, _, _)| d.ends_with(&run));
        failed.sort();
        let want = |d: &str, why: &str| (d.to_owned(), cluster.clone(), why.to_owned());
        let mut expected = vec![
            want(&gone, "lost"),
            want(&quiet, "lost"),
            want(&long, "timeout"),
            want(&waited, "queued"),
        ];
        expected.sort();
        assert_eq!(failed, expected);
        assert!(!failed.iter().any(|(d, _, _)| *d == busy));

        q("DELETE FROM pyo.teams WHERE id = $1")
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
    }
    /// Against a real Postgres: a build goes to a builder of the deploy's
    /// own cluster. Another cluster's builder takes it only when images go
    /// to Pyo's registry and the deploy's cluster has no ready builder.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn builds_go_to_the_deploys_cluster() {
        let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
            .await
            .unwrap();
        crate::migrate::run(&pool).await.unwrap();
        let run = crate::ids::random_string(8);
        let team = format!("team_b{run}");
        let (one, two) = (format!("cl_1{run}"), format!("cl_2{run}"));
        let (b1, b2) = (format!("bld_1{run}"), format!("bld_2{run}"));
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
        for c in [&one, &two] {
            q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash) VALUES ($1, $2, $1, $1)").bind(c).bind(&team).execute(&pool).await.unwrap();
        }
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'p', $1)")
            .bind(format!("prj_{run}"))
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
        q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec) VALUES ($1, $2, $3, $4, 'web', '{}')").bind(format!("svc_{run}")).bind(&team).bind(format!("prj_{run}")).bind(&two).execute(&pool).await.unwrap();
        q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'building', '{}', '{}')").bind(format!("dpl_{run}")).bind(&team).bind(format!("prj_{run}")).bind(format!("svc_{run}")).bind(&two).execute(&pool).await.unwrap();
        for (b, c) in [(&b1, &one), (&b2, &two)] {
            q("INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, status) VALUES ($1, $2, $1, 'cluster', $3, 's', $1, 'ready')").bind(b).bind(&team).bind(c).execute(&pool).await.unwrap();
        }
        let job = format!("bj_{run}");
        let queue = || async {
            sqlx::query("DELETE FROM pyo.build_jobs WHERE id = $1")
                .bind(&job)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO pyo.build_jobs (id, team_id, deployment_id, job) VALUES ($1, $2, $3, '{}')").bind(&job).bind(&team).bind(format!("dpl_{run}")).execute(&pool).await.unwrap();
        };
        let claim = |builder: &str, cluster: &str, others: bool| {
            let (pool, team, builder, cluster) = (
                pool.clone(),
                team.clone(),
                builder.to_owned(),
                cluster.to_owned(),
            );
            async move {
                sqlx::query_scalar::<_, serde_json::Value>(CLAIM_BUILD)
                    .bind(&team)
                    .bind(&builder)
                    .bind(&cluster)
                    .bind(others)
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
                    .is_some()
            }
        };

        // In-cluster registries: cluster one's builder never builds for two.
        queue().await;
        assert!(!claim(&b1, &one, false).await);
        assert!(claim(&b2, &two, false).await);
        // Pyo's registry: two's own builder first, while it's ready.
        queue().await;
        assert!(!claim(&b1, &one, true).await);
        sqlx::query("UPDATE pyo.builders SET status = 'offline' WHERE id = $1")
            .bind(&b2)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            claim(&b1, &one, true).await,
            "two has none ready: one helps out"
        );
        // In-cluster registries wait for two's own.
        queue().await;
        assert!(!claim(&b1, &one, false).await);

        sqlx::query("DELETE FROM pyo.teams WHERE id = $1")
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;

    #[test]
    fn only_a_builder_pushing_to_pyos_door_gets_a_login() {
        let (t, h) = door_login(deploy::DOOR_IN_CLUSTER);
        assert!(!t.is_empty() && h == sha256_hex(&t));
        let (t, h) = door_login("100.64.0.1:5006");
        assert!(!t.is_empty() && h == sha256_hex(&t));
        // Its cluster's own registry needs none: nothing to send, a hash of nothing anyone holds.
        let (t, h) = door_login(deploy::INTERNAL_DEFAULT);
        assert!(t.is_empty() && h.len() == 64);
        assert!(door_login("").0.is_empty());
    }

    /// Against a throwaway Postgres: a builder without a key of its own gets
    /// its spec again once its agent gives builders keys, at most every 10
    /// minutes, and not mid-build; one with a key, or on an older agent, doesn't.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn builders_without_a_key_get_their_spec_again() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap()).await.unwrap();
        crate::migrate::run(&db).await.unwrap();
        let run = crate::ids::random_string(8);
        let team = format!("team_b{run}");
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
        let (new_agent, old_agent) = (format!("cl_n{run}"), format!("cl_o{run}"));
        for (c, keys) in [(&new_agent, true), (&old_agent, false)] {
            q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, capabilities) VALUES ($1, $2, $1, $1, $3)")
                .bind(c).bind(&team).bind(json!({ "componentKeys": keys })).execute(&db).await.unwrap();
        }
        let image = "builder@sha256:00";
        let add = |id: String, cluster: String, info: Value| {
            let (db, team) = (db.clone(), team.clone());
            async move {
                sqlx::query("INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, status, info) VALUES ($1, $2, $1, 'cluster', $3, 's', $1, 'ready', $4)")
                    .bind(&id).bind(&team).bind(&cluster).bind(info).execute(&db).await.unwrap();
                id
            }
        };
        let current = json!({ "specVersion": CLUSTER_BUILDER_SPEC, "image": image });
        let keyless = add(format!("bld_a{run}"), new_agent.clone(), current.clone()).await;
        let keyed = add(format!("bld_b{run}"), new_agent.clone(), current.clone()).await;
        let busy = add(format!("bld_c{run}"), new_agent.clone(), json!({ "specVersion": CLUSTER_BUILDER_SPEC, "image": image, "busyWith": "job_1" })).await;
        let asked = add(format!("bld_d{run}"), new_agent.clone(), json!({ "specVersion": CLUSTER_BUILDER_SPEC, "image": image, "keyAskedAt": pyo_proto::now_ms() })).await;
        let older = add(format!("bld_e{run}"), old_agent.clone(), current.clone()).await;
        let old_spec = add(format!("bld_f{run}"), old_agent.clone(), json!({ "specVersion": 3, "image": image })).await;
        q("INSERT INTO pyo.agent_keys (id, cluster_id, public_key, expires_at, component, builder_id) VALUES ($1, $2, 'k', 'infinity', 'builder', $3)")
            .bind(format!("akey_{run}")).bind(&new_agent).bind(&keyed).execute(&db).await.unwrap();
        let due: Vec<String> = sqlx::query_as::<_, (String, String, String)>(OUTDATED_BUILDERS)
            .bind(CLUSTER_BUILDER_SPEC)
            .bind(image)
            .fetch_all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.0)
            .filter(|id| id.ends_with(&run))
            .collect();
        assert!(due.contains(&keyless) && due.contains(&old_spec), "{due:?}");
        for not in [&keyed, &busy, &asked, &older] {
            assert!(!due.contains(not), "{not} isn't due: {due:?}");
        }
    }

    /// Against a throwaway Postgres: a builder whose spec an older agent
    /// applied gets it again once the cluster's agent is another version,
    /// as it picks BuildKit's image. Not mid-build, and not before the
    /// cluster says which agent it runs.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn builders_get_their_spec_again_from_an_updated_agent() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap()).await.unwrap();
        crate::migrate::run(&db).await.unwrap();
        let run = crate::ids::random_string(8);
        let team = format!("team_v{run}");
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
        let (known, unknown) = (format!("cl_k{run}"), format!("cl_u{run}"));
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, agent_version) VALUES ($1, $2, $1, $1, '0.52.1')")
            .bind(&known).bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash) VALUES ($1, $2, $1, $1)")
            .bind(&unknown).bind(&team).execute(&db).await.unwrap();
        let image = "builder@sha256:00";
        let add = |id: String, cluster: String, info: Value| {
            let (db, team) = (db.clone(), team.clone());
            async move {
                sqlx::query("INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, status, info) VALUES ($1, $2, $1, 'cluster', $3, 's', $1, 'ready', $4)")
                    .bind(&id).bind(&team).bind(&cluster).bind(info).execute(&db).await.unwrap();
                id
            }
        };
        let spec = |agent: Option<&str>, busy: bool| {
            let mut v = json!({ "specVersion": CLUSTER_BUILDER_SPEC, "image": image });
            if let Some(a) = agent {
                v["agentVersion"] = json!(a);
            }
            if busy {
                v["busyWith"] = json!("job_1");
            }
            v
        };
        let older = add(format!("bld_a{run}"), known.clone(), spec(Some("0.52.0"), false)).await;
        let never = add(format!("bld_b{run}"), known.clone(), spec(None, false)).await;
        let same = add(format!("bld_c{run}"), known.clone(), spec(Some("0.52.1"), false)).await;
        let busy = add(format!("bld_d{run}"), known.clone(), spec(Some("0.52.0"), true)).await;
        let not_said = add(format!("bld_e{run}"), unknown.clone(), spec(Some("0.52.0"), false)).await;
        let due: Vec<String> = sqlx::query_as::<_, (String, String, String)>(OUTDATED_BUILDERS)
            .bind(CLUSTER_BUILDER_SPEC)
            .bind(image)
            .fetch_all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.0)
            .filter(|id| id.ends_with(&run))
            .collect();
        assert!(due.contains(&older) && due.contains(&never), "{due:?}");
        for not in [&same, &busy, &not_said] {
            assert!(!due.contains(not), "{not} isn't due: {due:?}");
        }
    }
}
