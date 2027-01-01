//! The dashboard's API: one snapshot to read, one endpoint of typed
//! operations to write (mirroring the dashboard store's `api` methods), and
//! service logs on demand.
//!
//! The dashboard makes ids itself so it can update optimistically; they're
//! validated here and the database decides uniqueness.

use crate::error::Json;
use std::time::Duration;

use axum::{
    Router,
    extract::{Path, State},
    routing::{get, post},
};
use pyo_proto::{Command, CommandResult, ServiceRef, now_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{
    AppState,
    auth::{KeyAccess, SessionUser, User},
    deploy::{self, DeployRequest},
    error::{ApiError, ApiResult, ErrorBody},
    ids::{new_id, secret_token, sha256_hex, valid_client_id},
    mail, snapshot,
    util::{hostname, require_dns_label, require_text, slugify},
};

/// What this Pyo is.
#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Meta {
    /// The version of Pyo it runs.
    version: &'static str,
    /// Features a hosted Pyo turned on. None when self-hosted.
    #[schema(value_type = Vec<String>)]
    features: &'static [String],
    /// Pyo's HTTPS address: on the tailnet (https://pyo.<tailnet>.ts.net), else on its public IP. Null when it has neither.
    public_url: Option<String>,
}

/// What this Pyo is
///
/// Its version, and the features a hosted Pyo turned on (none when
/// self-hosted). No API key needed.
#[utoipa::path(get, path = "/meta", operation_id = "getMeta", tag = "Account", security(()),
    responses((status = 200, description = "The version and features.", body = Meta)),
    extensions(("x-pyo-access" = json!("none"))))]
pub(crate) async fn meta() -> Json<Meta> {
    Json(Meta {
        version: env!("CARGO_PKG_VERSION"),
        features: crate::features(),
        public_url: crate::web::public_url(),
    })
}

/// You
///
/// The account these credentials act as: an API key's owner, or the person
/// who connected an assistant.
#[utoipa::path(get, path = "/me", operation_id = "getMe", tag = "Account",
    responses((status = 200, description = "Your account.", body = User)),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn me(SessionUser(user): SessionUser) -> Json<User> {
    Json(user)
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct TeamQuery {
    /// The team's id.
    team: String,
}

/// Whether a team may add a server.
#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanAddServer {
    allowed: bool,
    /// Why not, when it may not. Null when it may.
    message: Option<String>,
}

/// Whether the team may add a server
///
/// The same check Pyo makes as a new server, cluster or builder server is
/// added. Always yes when self-hosted. On a hosted Pyo, no without a
/// subscription that covers one more server, with the reason.
#[utoipa::path(get, path = "/can-add-server", operation_id = "getCanAddServer", tag = "Servers",
    params(TeamQuery),
    responses(
        (status = 200, description = "Whether it may, and why not.", body = CanAddServer),
        (status = 404, description = "No such team, or you aren't in it.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn can_add_server(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    crate::error::Query(q): crate::error::Query<TeamQuery>,
) -> ApiResult<Json<CanAddServer>> {
    let mut tx = crate::rls::begin(&s.db, &user).await?;
    require_role(&mut tx, &user, &q.team, Role::Viewer).await?;
    let answer = match crate::check_add_server(&mut tx, &q.team).await {
        Ok(()) => CanAddServer {
            allowed: true,
            message: None,
        },
        Err(e) if e.status == axum::http::StatusCode::PAYMENT_REQUIRED => CanAddServer {
            allowed: false,
            message: Some(e.message),
        },
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(Json(answer))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/state", get(state))
        .route("/meta", get(meta))
        .route("/me", get(me))
        .route("/can-add-server", get(can_add_server))
        .route("/ops", post(run))
        .route("/services/{id}/logs", get(service_logs))
        .route("/volumes/{id}/snapshots", get(crate::volumes::snapshots))
        .route(
            "/volumes/{id}/snapshots/{snapshot_id}",
            axum::routing::delete(crate::volumes::delete_snapshot),
        )
        .route("/services/{id}/preview", get(service_preview))
        .route("/observability", get(observability))
        .route("/observability/domains", get(domain_traffic))
        .route("/access-logs", get(access_logs))
        .route("/metrics", get(metrics))
        // The dashboard's name for `/metrics`: ad blockers' lists block a
        // browser's request to `/api/v1/metrics` (EasyPrivacy). Not in the
        // API reference: scripts use `/metrics`.
        .route("/usage", get(metrics))
        .route("/observability/settings", get(observability_settings))
        .route("/cron-jobs", get(crate::cronruns::jobs))
        .route("/cron-runs", get(crate::cronruns::list))
        .route("/services/{id}/traffic", get(crate::traffic::get))
        .route("/services/{id}/split", get(crate::splits::get))
        .route("/services/{id}/connections", get(connections))
        .route("/firewall/blocked", get(firewall_blocked))
        .route("/firewall/me", get(firewall_me))
        .route("/waf/hits", get(waf_hits))
        .route("/mcp/calls", get(crate::mcp::calls))
        .route("/images", get(crate::images::list))
        .route("/registry", get(crate::images::registry))
        .route("/cloudflare", get(crate::cloudflare::get))
        .route(
            "/clusters/{id}/tunnel",
            get(crate::cloudflare::tunnel_ops::get),
        )
        .route("/databases", get(crate::databases::list))
        .route("/databases/{id}", get(crate::databases::get))
        .route("/database-extensions", get(crate::databases::extensions))
        .route("/databases/{id}/logs", get(crate::database_logs::logs))
        .route(
            "/databases/{id}/analytics",
            get(crate::database_analytics::analytics),
        )
        .route("/database-backups", post(crate::database_backups::add))
        .route("/compose/preview", post(crate::compose::preview))
        .route("/compose/sync-plan", post(crate::compose_sync::plan))
        .route("/cloud/options", get(crate::cloud::options))
        .route("/tailnet/lock", get(crate::tailscale::lock))
        .route("/audit-log", get(crate::audit::list))
}

/// Everything you can see
///
/// One snapshot of every team you're in (or the API key's teams): their
/// projects, services and deployments, clusters and servers, domains,
/// certificates, volumes, backups, registry logins, builders and recent
/// activity. The dashboard renders from this, and scripts can read it too.
#[utoipa::path(get, path = "/state", operation_id = "getState", tag = "State",
    responses((status = 200, description = "The snapshot: `user`, `teams`, `projects`, `services`, `deployments`, `clusters`, `servers` and the rest, each a list.", body = Object)),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn state(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        snapshot::build(&s.db, &user, &s.config.agent_api_url).await?,
    ))
}

// ── Roles ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Viewer,
    Developer,
    Admin,
    Owner,
}

fn parse_role(s: &str) -> ApiResult<Role> {
    match s {
        "owner" => Ok(Role::Owner),
        "admin" => Ok(Role::Admin),
        "developer" => Ok(Role::Developer),
        "viewer" => Ok(Role::Viewer),
        _ => Err(ApiError::bad_request("Unknown role.")),
    }
}

/// For routes outside an op: the team's owners and admins only.
pub async fn require_team_admin(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    team_id: &str,
) -> ApiResult<()> {
    require_role(tx, user, team_id, Role::Admin)
        .await
        .map(|_| ())
}

/// Installation-wide settings are for the installation's admin.
fn require_admin(user: &User) -> ApiResult<()> {
    if user.is_admin {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "Only the installation's admin can change this.",
        ))
    }
}

/// "Invalid credentials" rather than a chain of transport errors.
fn smtp_error(e: &anyhow::Error) -> String {
    let full = format!("{e:#}");
    full.rsplit(": ")
        .next()
        .unwrap_or(&full)
        .chars()
        .take(300)
        .collect()
}

/// Mail an invite when email is set up. The invite stands either way; the
/// result says whether it was emailed, and the link to share otherwise.
/// `invite`: the invite link's secret, for someone without an account yet.
async fn mail_invite(
    s: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    team_id: &str,
    email: &str,
    role: &str,
    invite: Option<&str>,
) -> ApiResult<Value> {
    // Each invite may be an email: a team sends so many an hour.
    op_limit(tx, crate::ratelimit::INVITES_TEAM, team_id, true).await?;
    let (team, slug): (String, String) =
        sqlx::query_as("SELECT name, slug FROM pyo.teams WHERE id = $1")
            .bind(team_id)
            .fetch_one(&mut **tx)
            .await?;
    let path = invite
        .map(crate::auth::invite_path)
        .unwrap_or_else(|| format!("/{slug}"));
    let Some(cfg) = mail::settings(&s.db).await? else {
        return Ok(json!({ "ok": true, "emailed": false, "link": path }));
    };
    let link = cfg.link(&path);
    let message = mail::invite(&user.name, &team, role, &link, invite.is_none());
    Ok(
        match mail::send(s, &cfg, email, &message).await {
            Ok(()) => json!({ "ok": true, "emailed": true, "link": link }),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "invite email not sent; retrying in the background");
                // Tried right away so the person gets an answer; retried as a job.
                // The link's secret waits in the job sealed (when there's a key).
                let sealed = invite.map(|t| s.sealer.seal(t).unwrap_or_else(|_| t.to_owned()));
                crate::jobs::enqueue(&mut **tx, "email.invite", json!({ "teamId": team_id, "email": email, "role": role, "inviter": user.name, "hasAccount": invite.is_none(), "invite": sealed })).await?;
                json!({ "ok": true, "emailed": false, "emailError": format!("The invite email wasn't sent ({}). Pyo retries up to 8 times over about an hour.", smtp_error(&e)), "link": link })
            }
        },
    )
}

/// The invite email, for the job that retries it.
pub async fn send_invite_email(
    s: &AppState,
    team_id: &str,
    email: &str,
    role: &str,
    inviter: &str,
    invite: Option<&str>,
) -> anyhow::Result<()> {
    let (team, slug): (String, String) =
        sqlx::query_as("SELECT name, slug FROM pyo.teams WHERE id = $1")
            .bind(team_id)
            .fetch_one(&s.db)
            .await?;
    let invite = match invite.filter(|t| !t.is_empty()) {
        Some(t) if t.starts_with("sb1:") => Some(s.sealer.open(t)?),
        t => t.map(str::to_owned),
    };
    // Joined, revoked or sent again with a new link meanwhile: nothing to send.
    let still: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.members WHERE team_id = $1 AND email = $2 AND (invite_token_hash = $3 AND status = 'invited' OR $3 IS NULL))")
        .bind(team_id)
        .bind(email)
        .bind(invite.as_deref().map(crate::ids::sha256_hex))
        .fetch_one(&s.db)
        .await?;
    if !still {
        return Ok(());
    }
    let cfg = mail::settings(&s.db)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e.message))?
        .ok_or_else(|| anyhow::anyhow!("email isn't set up"))?;
    let path = invite
        .as_deref()
        .map(crate::auth::invite_path)
        .unwrap_or_else(|| format!("/{slug}"));
    let message = mail::invite(inviter, &team, role, &cfg.link(&path), invite.is_none());
    mail::send(s, &cfg, email, &message).await
}

pub async fn require_role(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    team_id: &str,
    min: Role,
) -> ApiResult<Role> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM pyo.members WHERE team_id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(team_id)
    .bind(&user.id)
    .fetch_optional(&mut **tx)
    .await?;
    let role = parse_role(&role.ok_or_else(|| ApiError::not_found("Team"))?)?;
    // A team's operations together, all its members and keys.
    op_limit(tx, crate::ratelimit::OPS_TEAM, team_id, false).await?;
    if let Some(k) = &user.key {
        if k.teams
            .as_ref()
            .is_some_and(|ts| !ts.iter().any(|t| t == team_id))
        {
            return Err(ApiError::not_found("Team"));
        }
        // A sandboxes key changes nothing else (sandbox/ checks its own).
        if k.access == KeyAccess::Read && min > Role::Viewer {
            return Err(ApiError::forbidden("This API key can only read."));
        }
        if k.access == KeyAccess::Sandboxes && min > Role::Viewer {
            return Err(ApiError::forbidden("This API key can only use sandboxes."));
        }
    }
    if role < min {
        return Err(ApiError::forbidden(match min {
            Role::Owner => "Only the team owner can do this.",
            Role::Admin => "Only team owners and admins can do this.",
            _ => "Viewers can't make changes.",
        }));
    }
    Ok(role)
}

/// The team an entity belongs to, then the role check.
pub async fn team_of(
    tx: &mut Transaction<'_, Postgres>,
    table: &str,
    id: &str,
) -> ApiResult<String> {
    let sql = format!("SELECT team_id FROM pyo.{table} WHERE id = $1");
    let what = match table {
        "projects" => "Project",
        "services" => "Service",
        "clusters" => "Cluster",
        "deployments" => "Deployment",
        "certificates" | "origin_pull_certificates" => "Certificate",
        "secret_stores" => "Secret store",
        "alert_channels" => "Alert channel",
        "git_connections" => "Git connection",
        "members" => "Member",
        "deploy_hooks" => "Deploy hook",
        "volumes" => "Volume",
        "databases" => "Database",
        _ => "Item",
    };
    // `table` is one of a fixed set of names, never user input.
    sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| ApiError::not_found(what))
}

// ── Shared helpers ─────────────────────────────────────────────────────────

/// Top-level paths the dashboard owns can't be team slugs.
// "pyo": Pyo registry keeps Pyo's own builds under pyo/.
// "backups" to "updates": the installation's settings pages
// (SETTINGS_PAGES in dash/src/lib/pyo/paths.ts).
const RESERVED_SLUGS: [&str; 24] = [
    "profile",
    "settings",
    "backups",
    "email",
    "github",
    "observability",
    "security",
    "updates",
    "oauth",
    "api-keys",
    "mcp",
    "login",
    "signup",
    "logout",
    "api",
    "new",
    "teams",
    "assets",
    "install",
    "pyo",
    "invite",
    "cli-login",
    "forgot-password",
    "reset-password",
];

/// Replicas are a whole number from 0 up. Pyo sets no maximum: the servers
/// run as many as fit, and the rest wait for room. Kubernetes counts them
/// in 32 bits.
fn check_replicas(v: &Value) -> ApiResult<()> {
    match v {
        Value::Null => Ok(()),
        v => match v.as_i64() {
            Some(n) if n < 0 => Err(ApiError::bad_request("Replicas can't be below 0.")),
            Some(n) if n > i32::MAX as i64 => Err(ApiError::bad_request(TOO_MANY_REPLICAS)),
            Some(_) => Ok(()),
            None if v.as_u64().is_some() || v.as_f64().is_some_and(|f| f > i32::MAX as f64) => {
                Err(ApiError::bad_request(TOO_MANY_REPLICAS))
            }
            None => Err(ApiError::bad_request("Replicas is a whole number.")),
        },
    }
}

const TOO_MANY_REPLICAS: &str =
    "That's more replicas than Kubernetes can count. The most is 2147483647.";

/// `ok`, with `warning` when there is one.
pub(crate) fn with_warning(mut ok: Value, warning: Option<String>) -> Value {
    if let Some(w) = warning {
        ok["warning"] = json!(w);
    }
    ok
}

/// When the replicas a service is set to run don't fit on its servers.
/// `before`: what it was set to, for a change that asks first when it's
/// very large.
pub(crate) async fn deploy_warning(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    before: Option<i64>,
    confirm: bool,
) -> ApiResult<Option<String>> {
    crate::capacity::check(
        tx,
        service_id,
        crate::capacity::Ask::Run,
        None,
        before,
        confirm,
    )
    .await
}

/// The replicas a service's spec runs: autoscaling's minimum, or its setting.
fn set_replicas(spec: &Value) -> i64 {
    spec["autoscale"]["min"]
        .as_i64()
        .unwrap_or_else(|| spec["replicas"].as_i64().unwrap_or(1))
}

fn check_autoscale(a: &pyo_proto::Autoscale) -> ApiResult<()> {
    if a.min < 1 {
        return Err(ApiError::bad_request("Autoscale from at least 1 replica."));
    }
    if a.min >= a.max {
        return Err(ApiError::bad_request(
            "The maximum has to be above the minimum.",
        ));
    }
    if !(10..=95).contains(&a.target_cpu) {
        return Err(ApiError::bad_request(
            "Set the CPU target between 10% and 95%.",
        ));
    }
    if a.target_memory.is_some_and(|m| !(10..=95).contains(&m)) {
        return Err(ApiError::bad_request(
            "Set the memory target between 10% and 95%.",
        ));
    }
    Ok(())
}

pub async fn unique_team_slug(
    tx: &mut Transaction<'_, Postgres>,
    base: &str,
    except: Option<&str>,
) -> ApiResult<String> {
    let base = if base.is_empty() { "team" } else { base };
    let mut slug = base.to_owned();
    for i in 2.. {
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pyo.teams WHERE slug = $1 AND id IS DISTINCT FROM $2)",
        )
        .bind(&slug)
        .bind(except)
        .fetch_one(&mut **tx)
        .await?;
        if !taken && !RESERVED_SLUGS.contains(&slug.as_str()) {
            break;
        }
        slug = format!("{base}-{i}");
    }
    Ok(slug)
}

/// Makes `user` the owner of a team this transaction just created. Row
/// security accepts a membership only for a team the transaction may
/// already see, and a new team isn't one of the user's until this row
/// exists, so this one insert goes outside the scope. It adds a row only
/// to a team with no members yet: it can't put anyone into a team that
/// has some. Scope the transaction again ([`crate::rls::scope`]) to work
/// in the new team.
pub(crate) async fn add_first_owner(
    tx: &mut sqlx::PgConnection,
    team_id: &str,
    user: &User,
) -> ApiResult<()> {
    let lifted = crate::rls::lift(tx).await?;
    let added = sqlx::query(
        "INSERT INTO pyo.members (id, team_id, user_id, email, role, status)
         SELECT $1, $2, $3, $4, 'owner', 'active'
          WHERE NOT EXISTS (SELECT 1 FROM pyo.members WHERE team_id = $2)",
    )
    .bind(new_id("mem"))
    .bind(team_id)
    .bind(&user.id)
    .bind(&user.email)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    lifted.lower(tx).await?;
    if added == 0 {
        return Err(ApiError::conflict("This team already has members."));
    }
    Ok(())
}

/// One entry in the team's activity log (the dashboard's ActivityEvent).
#[allow(clippy::too_many_arguments)]
pub async fn log_activity(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    actor: &str,
    kind: &str,
    status: &str,
    title: &str,
    target: Value,
    context: Value,
) -> ApiResult<()> {
    let mut data = json!({
        "type": kind,
        "status": status,
        "title": title,
        "actor": { "name": actor, "kind": if actor == "pyo" { "system" } else { "user" } },
        "target": target,
        "details": {},
    });
    if let (Some(d), Some(c)) = (data.as_object_mut(), context.as_object()) {
        for (k, v) in c {
            d.insert(k.clone(), v.clone());
        }
    }
    sqlx::query("INSERT INTO pyo.activity (id, team_id, data) VALUES ($1, $2, $3)")
        .bind(new_id("evt"))
        .bind(team_id)
        .bind(&data)
        .execute(&mut **tx)
        .await?;
    // What a person did goes to the audit log too, with how and from where.
    crate::audit::from_activity(tx, team_id, actor, kind, title, &data["target"]).await?;
    // The important ones go to the team's alert channels too.
    crate::alerts::on_activity(tx, team_id, kind, &data["target"], &data).await;
    Ok(())
}

/// An install-wide setting an admin changed. It goes to the activity of
/// the team whose cluster Pyo runs on, like updates do, so there's a
/// record of who changed it. Never put a secret in `title`.
async fn log_setting(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    setting: &str,
    title: &str,
) -> ApiResult<()> {
    let team: Option<String> = sqlx::query_scalar(
        "SELECT team_id FROM pyo.clusters WHERE same_cluster ORDER BY last_seen_at DESC NULLS LAST LIMIT 1",
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(team) = team else { return Ok(()) };
    log_activity(
        tx,
        &team,
        &user.name,
        "settings.changed",
        "info",
        title,
        json!({ "kind": "settings", "id": setting, "label": setting }),
        json!({}),
    )
    .await
}

fn client_id(id: &str, prefix: &str) -> ApiResult<()> {
    if valid_client_id(id, prefix) {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "An ID here starts with {prefix}_ followed by 4 to 40 lowercase letters, digits, dashes or underscores."
        )))
    }
}

/// A new volume's id: valid, and never one of a deleted volume (its claim
/// may still be on a cluster, labelled with it).
async fn new_volume_id(tx: &mut Transaction<'_, Postgres>, id: &str) -> ApiResult<()> {
    client_id(id, "vol")?;
    let used: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.deleted_volumes WHERE id = $1)")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if used {
        return Err(ApiError::conflict(
            "That volume id was used before. Pick a new one.",
        ));
    }
    Ok(())
}

/// Fields the API owns; whatever the dashboard sends for them is dropped.
fn service_spec_from(service: &Value) -> Value {
    let mut spec = service.clone();
    if let Some(o) = spec.as_object_mut() {
        for k in [
            "id",
            "teamId",
            "projectId",
            "clusterId",
            "status",
            "runtime",
            "currentDeploymentId",
            "pendingChanges",
            "waf",
            "wafState",
            "behindCdn",
            "outboundState",
            "previewOf",
            "split",
            "createdAt",
            "updatedAt",
        ] {
            o.remove(k);
        }
        // Worked out for each response (template_source::show); not stored.
        if let Some(src) = o.get_mut("source").and_then(Value::as_object_mut) {
            src.remove("customized");
        }
        // The DNS record Pyo made, from its own table (cloudflare.rs); not stored.
        if let Some(ds) = o.get_mut("domains").and_then(Value::as_array_mut) {
            for d in ds.iter_mut().filter_map(Value::as_object_mut) {
                d.remove("dnsRecord");
            }
        }
        // The snapshot's marker for a secret that has a value; not stored.
        if let Some(env) = o.get_mut("env").and_then(Value::as_array_mut) {
            for e in env.iter_mut().filter_map(Value::as_object_mut) {
                e.remove("hasValue");
            }
        }
    }
    spec
}

/// A secret sent back blank keeps its stored value: matched by id, else key.
/// Returns the keys of secrets this makes plain without a new value, which
/// shows their stored value to everyone in the team: only admins may.
fn keep_secret_values(spec: &mut Value, old: &Value) -> Vec<String> {
    let old_env = old["env"].as_array().cloned().unwrap_or_default();
    let mut unhidden = vec![];
    let Some(env) = spec.get_mut("env").and_then(Value::as_array_mut) else {
        return unhidden;
    };
    for e in env.iter_mut() {
        // A secret, or one that was (made plain without a new value).
        let was_set = e["secret"] == json!(true) || e["hasValue"] == json!(true);
        if !was_set || e["value"].as_str().is_some_and(|v| !v.is_empty()) {
            continue;
        }
        let prev = old_env
            .iter()
            .find(|o| o["id"].is_string() && o["id"] == e["id"])
            .or_else(|| old_env.iter().find(|o| o["key"] == e["key"]));
        if let Some(o) = prev
            && let Some(v) = o["value"].as_str()
        {
            if o["secret"] == json!(true) && e["secret"] != json!(true) {
                unhidden.push(e["key"].as_str().unwrap_or("").to_owned());
            }
            e["value"] = json!(v);
        }
    }
    unhidden
}

/// A GitHub App source must name one of this team's installations, so a
/// team can't build with (and read) another team's private repositories.
fn one() -> u8 {
    1
}

fn is_in() -> String {
    "in".into()
}

fn yes() -> bool {
    true
}

/// Who changes a service's firewall and WAF: its team's developers.
/// Returns its team, cluster and name.
async fn fw_access(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
) -> ApiResult<(String, String, String)> {
    let team_id = team_of(tx, "services", service_id).await?;
    require_role(tx, user, &team_id, Role::Developer).await?;
    let (cluster_id, name): (String, String) =
        sqlx::query_as("SELECT cluster_id, name FROM pyo.services WHERE id = $1 AND NOT deleting")
            .bind(service_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| ApiError::not_found("Service"))?;
    Ok((team_id, cluster_id, name))
}

/// A service's custom WAF rules changed: applied now while its WAF is on
/// (they run only then).
async fn waf_changed(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    cluster_id: &str,
    wake: &mut Vec<String>,
) -> ApiResult<()> {
    let waf: Value = sqlx::query_scalar("SELECT waf FROM pyo.services WHERE id = $1")
        .bind(service_id)
        .fetch_one(&mut **tx)
        .await?;
    if crate::waf::is_on(&waf) {
        crate::firewall::sync(tx, cluster_id).await?;
        wake.push(cluster_id.to_owned());
    }
    Ok(())
}

/// New tailnet domains (`blog.<tailnet>.ts.net`) need Tailscale and a name
/// nothing else on the tailnet has (tailscale.rs `check_domain`). Ones Pyo
/// already hosts are left to its loop.
async fn tailnet_domains_ok(s: &AppState, cluster_id: &str, domains: &Value) -> ApiResult<()> {
    let hosts: Vec<String> = domains
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["hostname"].as_str())
        .map(|h| h.trim().to_lowercase())
        .filter(|h| pyo_proto::system::is_tailnet_host(h))
        .collect();
    for host in hosts {
        let label = host.split('.').next().unwrap_or("");
        let ours: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pyo.cluster_tailnet_names WHERE cluster_id = $1 AND name = $2 AND kind = 'domain' AND retired_at IS NULL AND error IS NULL)",
        )
        .bind(cluster_id)
        .bind(label)
        .fetch_one(&s.db)
        .await?;
        if !ours {
            crate::tailscale::check_domain(s, cluster_id, &host).await?;
        }
    }
    Ok(())
}

/// A hostname belongs to one team: two teams claiming it would fight over
/// the cluster's ingress. Checked across every team; another team's
/// service isn't named. Within a team, services share a hostname by path
/// (paths.rs `share`), which also settles which entry holds it.
async fn domains_unique(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    service_id: &str,
    cluster_id: &str,
    spec: &mut Value,
    old: &Value,
) -> ApiResult<()> {
    crate::paths::share(tx, team_id, service_id, cluster_id, spec, old).await?;
    // Other teams' services, and a takeover of a claim they can't prove.
    let lifted = crate::rls::lift(tx).await?;
    let out = Box::pin(domains_unique_across_teams(tx, team_id, service_id, spec)).await;
    lifted.lower(tx).await?;
    out
}

async fn domains_unique_across_teams(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    service_id: &str,
    spec: &Value,
) -> ApiResult<()> {
    let hosts: Vec<String> = spec["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["hostname"].as_str())
        .map(|h| h.trim().to_lowercase())
        .collect();
    if hosts.is_empty() {
        return Ok(());
    }
    let mut hosts = hosts;
    hosts.sort();
    hosts.dedup();
    // Teams that don't trust each other (hosted): a new hostname needs
    // proof of owning it, and one held without proof is taken over. One the
    // team already has (a path of it) is proven once.
    if crate::verify_domains() {
        let current: Vec<String> = sqlx::query_scalar(
            "SELECT lower(d->>'hostname') FROM pyo.services a, jsonb_array_elements(CASE WHEN jsonb_typeof(a.spec->'domains') = 'array' THEN a.spec->'domains' ELSE '[]' END) d
              WHERE (a.id = $1 OR (a.team_id = $2 AND NOT a.deleting))",
        )
        .bind(service_id)
        .bind(team_id)
        .fetch_all(&mut **tx)
        .await?;
        let new: Vec<String> = hosts.iter().filter(|h| !current.contains(h)).cloned().collect();
        crate::domainproof::check_claims(tx, team_id, service_id, &new).await?;
    }
    // Another team's.
    let taken: Option<String> = sqlx::query_scalar(
        "SELECT lower(d->>'hostname') FROM pyo.services a, jsonb_array_elements(CASE WHEN jsonb_typeof(a.spec->'domains') = 'array' THEN a.spec->'domains' ELSE '[]' END) d
          WHERE a.id <> $1 AND a.team_id <> $3 AND NOT a.deleting AND lower(d->>'hostname') = ANY($2) LIMIT 1",
    )
    .bind(service_id)
    .bind(&hosts)
    .bind(team_id)
    .fetch_optional(&mut **tx)
    .await?;
    match taken {
        Some(host) => Err(ApiError::conflict(format!(
            "{host} is already used by another service."
        ))),
        None => Ok(()),
    }
}

/// How a machine outside the cluster reaches Pyo: the API over the
/// tailnet, a fresh auth key for it (single-use, tag:pyo, an hour), and the
/// registry door for Pyo-built images with the cluster's pull token.
/// Tailnet addresses by Pyo's tailnet name when it has one. Refused without
/// Tailscale (Integrations › Tailscale), or while Pyo's own server isn't on
/// the tailnet yet.
async fn reach(
    tx: &mut Transaction<'_, Postgres>,
    s: &AppState,
    cluster_id: &str,
    what: &str,
) -> ApiResult<(String, String, Option<(String, String)>)> {
    let keys = crate::tailscale::key_cluster(&s.db, None).await?;
    let api = crate::web::tailnet_api_url().ok_or_else(|| {
        ApiError::conflict("Pyo's server isn't on your tailnet yet. Try again in a minute.")
    })?;
    let key = crate::tailscale::join_key(s, &keys, what, "this server").await?;
    let registry = registry_door(tx, s, cluster_id).await?;
    Ok((crate::join::friendly(&api), key, registry))
}

/// Pyo's registry door for Pyo-built images, with the cluster's pull
/// token, when Pyo has one on the tailnet.
async fn registry_door(
    tx: &mut Transaction<'_, Postgres>,
    s: &AppState,
    cluster_id: &str,
) -> ApiResult<Option<(String, String)>> {
    let door = crate::join::friendly(&deploy::registry_push());
    if door.is_empty() || crate::web::tailnet_api_url().is_none() {
        return Ok(None);
    }
    Ok(Some((door, registry_token(tx, s, cluster_id).await?)))
}

/// The cluster's pull token at Pyo's registry door (its servers'
/// registries.yaml): made on first use, then the same for every server.
pub(crate) async fn registry_token(
    tx: &mut Transaction<'_, Postgres>,
    s: &AppState,
    cluster_id: &str,
) -> ApiResult<String> {
    let sealed: Option<String> =
        sqlx::query_scalar("SELECT registry_token_sealed FROM pyo.clusters WHERE id = $1")
            .bind(cluster_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let v = crate::vault::get();
    if let Some(x) = sealed
        && let Ok(t) = v.open_credential(&s.sealer, &x).await
    {
        return Ok(t);
    }
    let team_id: String = sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
        .bind(cluster_id)
        .fetch_one(&mut **tx)
        .await?;
    let token = secret_token();
    sqlx::query("UPDATE pyo.clusters SET registry_token_hash = $2, registry_token_sealed = $3 WHERE id = $1")
        .bind(cluster_id)
        .bind(sha256_hex(&token))
        .bind(v.seal_credential(&team_id, &token).await?)
        .execute(&mut **tx)
        .await?;
    Ok(token)
}

/// The one-line command that sets up a machine as this cluster: the agent
/// reaches Pyo over the tailnet, pulls Pyo-built images from its registry,
/// and joins the tailnet with a fresh key ([`reach`]). With `public`, over
/// the public internet at that URL instead (no tailnet, so no registry).
/// Also whether it uses the tailnet.
async fn connect_command(
    tx: &mut Transaction<'_, Postgres>,
    s: &AppState,
    cluster_id: &str,
    token: &str,
    public: Option<&str>,
) -> ApiResult<(String, bool)> {
    // Agents over mTLS (hosted): machines install from Pyo's public
    // address (PYO_PUBLIC_API_URL, else the dashboard's), never a tailnet.
    let configured = crate::agent_tls::endpoint().and_then(|_| {
        std::env::var("PYO_PUBLIC_API_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
    });
    let public = configured.as_deref().or(public);
    if crate::agent_tls::endpoint().is_some() && public.is_none() {
        return Err(ApiError::bad_request(
            "Connect from the dashboard's address: Pyo has no public address set.",
        ));
    }
    if let Some(url) = public {
        let url = url.trim().trim_end_matches('/');
        if !(url.starts_with("https://") || url.starts_with("http://"))
            || url.contains(char::is_whitespace)
        {
            return Err(ApiError::bad_request(
                "The public address is an http(s) URL, where you use Pyo.",
            ));
        }
        // The agent's token and the secrets in its commands go this way.
        if !crate::join::secure_transport(url) {
            return Err(ApiError::bad_request(
                "Use https:// for a public address. Plain http:// works only on a private network or the tailnet.",
            ));
        }
        return Ok((
            crate::join::connect_command(
                &crate::join::scripts_url(Some(url)),
                url,
                token,
                None,
                None,
                crate::install::connect_expires_at(),
            ),
            false,
        ));
    }
    let (api, key, registry) = reach(tx, s, cluster_id, "Pyo: connect a cluster").await?;
    // The machine joins the tailnet in connect.sh (--tailscale-key), so it
    // fetches the script off the tailnet.
    Ok((
        crate::join::connect_command(
            &crate::join::scripts_url_before_tailnet(),
            &api,
            token,
            Some(&key),
            registry.as_ref().map(|(r, t)| (r.as_str(), t.as_str())),
            crate::install::connect_expires_at(),
        ),
        true,
    ))
}

/// What a new server of a cluster joins with (a k3s join token the agent
/// makes, valid an hour): join.sh's details and a fresh Tailscale key.
struct JoinParts {
    /// Where join.sh is for a server already on the tailnet. A command
    /// with the Tailscale key uses [`crate::join::scripts_url_before_tailnet`].
    base: String,
    server_ip: String,
    token: String,
    k3s_version: String,
    tailscale_key: String,
    registry: Option<(String, String)>,
    /// When `token` runs out (ms since 1970).
    expires_at: u64,
    /// The control-plane server isn't on the tailnet yet: its name, and a
    /// key to put it there first.
    tailnet_first: Option<(String, String)>,
}

impl JoinParts {
    /// join.sh's details, with the Tailscale key or without it (a server
    /// already on the tailnet).
    fn join<'a>(&'a self, name: &'a str, builder: bool, key: bool) -> crate::join::Join<'a> {
        crate::join::Join {
            server_ip: &self.server_ip,
            token: &self.token,
            server_name: name,
            k3s_version: &self.k3s_version,
            tailscale_key: key.then_some(self.tailscale_key.as_str()),
            builder,
            registry: self
                .registry
                .as_ref()
                .map(|(r, t)| (r.as_str(), t.as_str())),
            expires_at: self.expires_at,
        }
    }
}

/// A join command for a new server of a cluster (a k3s join token the agent
/// makes, valid an hour). `builder`: a build-only server (join.sh --builder).
async fn join_command(
    tx: &mut Transaction<'_, Postgres>,
    s: &AppState,
    team_id: &str,
    cluster_id: &str,
    server_name: &str,
    builder: bool,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let p = join_parts(tx, s, team_id, cluster_id, server_name, wake).await?;
    // The server joins the tailnet in pyo-server or join.sh (its Tailscale
    // key), so it fetches the script off the tailnet.
    let base = crate::join::scripts_url_before_tailnet();
    let command = crate::join::command(&base, &p.join(server_name, builder, true));
    let first = p.tailnet_first.as_ref().map(|(server, key)| {
        json!({ "server": server, "command": crate::join::tailnet_only_command(&base, key) })
    });
    Ok(
        json!({ "ok": true, "command": command, "scriptUrl": crate::join::script_url(&base, "join.sh"), "expiresAt": p.expires_at, "tailscale": true, "tailnetFirst": first }),
    )
}

/// [`JoinParts`] for a new server of a cluster.
async fn join_parts(
    tx: &mut Transaction<'_, Postgres>,
    s: &AppState,
    team_id: &str,
    cluster_id: &str,
    server_name: &str,
    wake: &mut Vec<String>,
) -> ApiResult<JoinParts> {
    crate::check_add_server(tx, team_id).await?;
    let (status, version): (String, String) =
        sqlx::query_as("SELECT status, coalesce(version, '') FROM pyo.clusters WHERE id = $1")
            .bind(cluster_id)
            .fetch_one(&mut **tx)
            .await?;
    if status != "connected" && status != "degraded" {
        return Err(ApiError::conflict(
            "The cluster's agent isn't connected, so it can't let a server in. Check the cluster first.",
        ));
    }
    // A new server installs the cluster's own k3s version (join.sh --k3s).
    if !crate::join::is_k3s_version(&version) {
        return Err(ApiError::conflict(if version.is_empty() {
            "The cluster hasn't reported its k3s version yet. Try again in a minute.".to_owned()
        } else {
            format!("Servers can only join a k3s cluster. This one runs Kubernetes {version}.")
        }));
    }
    // The control plane's address, which new servers join through: its
    // Tailscale address when it has one. It's on the tailnet only when its
    // k3s is too (its node address is the tailnet one): a machine on the
    // tailnet whose k3s keeps a private address (one connected with its
    // own k3s) lets new servers register, but they can't reach it after.
    let control: Option<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT name, coalesce(nullif(report->>'tailnetIp', ''), report->>'internalIP'),
                coalesce(report->>'tailnetIp', '') <> '' AND report->>'internalIP' = report->>'tailnetIp'
           FROM pyo.servers WHERE cluster_id = $1 AND report->'roles' ? 'control-plane'
          ORDER BY (report->>'status' = 'ready') DESC LIMIT 1",
    )
    .bind(cluster_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (control, server_ip, on_tailnet) = control
        .and_then(|(n, ip, t)| Some((n, ip.filter(|ip| !ip.is_empty())?, t)))
        .ok_or_else(|| {
            ApiError::conflict("The cluster has no control-plane server reported yet.")
        })?;
    // The cluster's own tailnet: its agent makes the key.
    let keys = crate::tailscale::key_cluster(&s.db, Some(cluster_id)).await?;
    let ts_key = crate::tailscale::join_key(
        s,
        &keys,
        &format!("Pyo: join {server_name}"),
        "this server",
    )
    .await?;
    let registry = registry_door(tx, s, cluster_id).await?;
    // A cluster connected without Tailscale (hosted), or whose k3s isn't
    // on the tailnet yet: its control-plane server and k3s move onto it
    // first (pyo-server tailnet), so new servers can reach it there.
    let tailnet_first = if on_tailnet {
        None
    } else {
        let key = crate::tailscale::join_key(
            s,
            &keys,
            &format!("Pyo: {control} onto the tailnet"),
            "this server",
        )
        .await?;
        Some((control, key))
    };
    let alnum = |n: usize| {
        crate::ids::secret_token()
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .take(n)
            .collect::<String>()
    };
    let (token_id, token_secret) = (alnum(6), alnum(16));
    let ttl = 3600;
    deploy::enqueue(
        tx,
        cluster_id,
        Command::CreateJoinToken {
            token_id: token_id.clone(),
            token_secret: token_secret.clone(),
            ttl_seconds: ttl,
        },
    )
    .await?;
    wake.push(cluster_id.to_owned());
    Ok(JoinParts {
        base: crate::join::scripts_url(None),
        server_ip: crate::join::friendly(&server_ip),
        token: format!("{token_id}.{token_secret}"),
        k3s_version: version,
        tailscale_key: ts_key,
        registry,
        expires_at: now_ms() as u64 + ttl * 1000,
        tailnet_first,
    })
}

/// Server names that are cluster pages (/clusters/<cluster>/<server>).
const CLUSTER_PAGES: [&str; 5] = ["servers", "workloads", "networking", "storage", "settings"];

/// The cloud providers there are: Hetzner.
fn cloud_provider(p: Option<&str>) -> ApiResult<()> {
    match p.unwrap_or("hetzner") {
        "hetzner" => Ok(()),
        _ => Err(ApiError::bad_request("The provider is \"hetzner\".")),
    }
}

/// An SSH key for a new server, when one is given.
fn cloud_ssh_key(k: Option<String>) -> ApiResult<Option<String>> {
    match k.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()) {
        Some(k) if crate::cloud::valid_ssh_key(&k) => Ok(Some(k)),
        Some(_) => Err(ApiError::bad_request(
            "Paste an OpenSSH public key on one line, like the contents of ~/.ssh/id_ed25519.pub.",
        )),
        None => Ok(None),
    }
}

/// A price as people read it: "€4.29".
pub(crate) fn money(currency: &str, amount: f64) -> String {
    match currency {
        "EUR" => format!("€{amount:.2}"),
        "USD" => format!("${amount:.2}"),
        c => format!("{amount:.2} {c}"),
    }
}

/// No server, or server being made, has the name in the cluster.
async fn cloud_name_free(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    name: &str,
) -> ApiResult<()> {
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pyo.servers WHERE cluster_id = $1 AND name = $2)
             OR EXISTS (SELECT 1 FROM pyo.cloud_servers WHERE cluster_id = $1 AND name = $2 AND state <> 'deleted')",
    )
    .bind(cluster_id)
    .bind(name)
    .fetch_one(&mut **tx)
    .await?;
    if taken {
        return Err(ApiError::conflict(format!(
            "{name} is already a server in this cluster."
        )));
    }
    Ok(())
}

/// A server to make at the provider.
pub(crate) struct CloudNew<'a> {
    pub id: &'a str,
    pub team_id: &'a str,
    /// Its cluster, or the sandbox server it becomes.
    pub owner: crate::cloud::Owner<'a>,
    pub name: &'a str,
    pub location: &'a str,
    pub server_type: &'a str,
    pub monthly: f64,
    pub currency: &'a str,
    /// The cluster's first server (connect.sh).
    pub first: bool,
    pub builder: bool,
    /// Single-use, for its user data.
    pub tailscale_key: &'a str,
    /// What its code opens: join.sh's, connect.sh's or sandbox.sh's details.
    pub material: crate::cloud::bootstrap::Material,
    pub ssh_key: Option<&'a str>,
    pub by: &'a str,
}

/// Makes the server at the provider, labelled as this installation's and
/// behind its firewall, with user data that holds only its Tailscale key
/// and a single-use code (cloud/bootstrap.rs), and keeps it to follow
/// (cloud/mod.rs `tick`). The last step before the operation commits.
pub(crate) async fn make_cloud_server<P: crate::cloud::Provider>(
    s: &AppState,
    p: &P,
    n: CloudNew<'_>,
    tx: &mut Transaction<'_, Postgres>,
) -> ApiResult<Value> {
    use crate::cloud::bootstrap;
    let door = deploy::registry_push();
    if door.is_empty() {
        return Err(ApiError::conflict(
            "Pyo's server isn't on your tailnet yet. Try again in a minute.",
        ));
    }
    use crate::cloud::Owner;
    let role = match n.owner {
        Owner::Sandbox(_) => bootstrap::Role::Sandbox,
        Owner::Cluster(_) if n.first => bootstrap::Role::Connect,
        Owner::Cluster(_) => bootstrap::Role::Join,
    };
    let (cluster_id, sandbox_server_id) = match n.owner {
        Owner::Cluster(c) => (Some(c), None),
        Owner::Sandbox(x) => (None, Some(x)),
    };
    // Checked before anything is made: its details are kept sealed.
    n.material.render()?;
    if !s.sealer.enabled() {
        return Err(ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "This installation has no PYO_SECRET_KEY, so it can't keep a new server's join details.",
        ));
    }
    let code = bootstrap::new_code();
    let user_data = crate::cloud::user_data(
        &crate::cloud::Boot {
            pyo: &format!("http://{door}"),
            server_id: n.id,
            cluster_id: n.owner.id(),
            role,
            name: n.name,
            tailscale_key: n.tailscale_key,
            code: &code,
        },
        n.ssh_key,
    )?;
    let install = crate::tailscale::install_id(&s.db).await?;
    let firewall = p.firewall(&install).await?;
    let made = p
        .create(&crate::cloud::Create {
            name: n.name,
            location: n.location,
            server_type: n.server_type,
            user_data: &user_data,
            labels: crate::cloud::labels(&install, n.owner),
            firewall: Some(&firewall),
        })
        .await?;
    tracing::info!(
        server = n.name,
        provider = p.title(),
        "cloud server created"
    );
    sqlx::query(
        "INSERT INTO pyo.cloud_servers (id, team_id, provider, cluster_id, sandbox_server_id, name, first_server, builder, location, server_type, monthly, currency, remote_id, ipv4, state, created_by)
         VALUES ($1, $2, 'hetzner', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 'creating', $14)",
    )
    .bind(n.id)
    .bind(n.team_id)
    .bind(cluster_id)
    .bind(sandbox_server_id)
    .bind(n.name)
    .bind(n.first)
    .bind(n.builder)
    .bind(n.location)
    .bind(n.server_type)
    .bind(n.monthly)
    .bind(n.currency)
    .bind(&made.id)
    .bind(&made.ipv4)
    .bind(n.by)
    .execute(&mut **tx)
    .await?;
    bootstrap::keep(tx, &s.sealer, &code, n.id, n.owner.id(), role, &n.material).await?;
    Ok(json!({
        "ok": true, "id": n.id, "clusterId": cluster_id, "sandboxServerId": sandbox_server_id,
        "name": n.name, "state": "creating", "monthly": n.monthly, "currency": n.currency,
    }))
}

/// Deletes a server Pyo made at a cloud provider: drained and taken out of
/// its cluster first (as RemoveServer does), then off the tailnet and
/// deleted there by cloud/mod.rs `tick`. A cluster's control plane only
/// once the cluster is removed.
async fn delete_cloud_server(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    id: &str,
    confirm: bool,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let (team_id, cluster_id, sandbox_server_id, name, first, state, monthly, currency): (
        String,
        Option<String>,
        Option<String>,
        String,
        bool,
        String,
        f64,
        String,
    ) = sqlx::query_as(
        "SELECT team_id, cluster_id, sandbox_server_id, name, first_server, state, monthly, currency FROM pyo.cloud_servers WHERE id = $1 AND state <> 'deleted'",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| ApiError::not_found("Server"))?;
    require_role(tx, user, &team_id, Role::Admin).await?;
    if state == "removing" {
        return Err(ApiError::conflict(format!(
            "{name} is already being deleted."
        )));
    }
    if !confirm {
        return Err(ApiError::needs_confirm(format!(
            "Deletes {name} at Hetzner. {} a month stops.",
            money(&currency, monthly)
        )));
    }
    if let Some(cluster_id) = &cluster_id {
        let cluster_status: Option<String> =
            sqlx::query_scalar("SELECT status FROM pyo.clusters WHERE id = $1")
                .bind(cluster_id)
                .fetch_optional(&mut **tx)
                .await?;
        let cluster_gone = matches!(
            cluster_status.as_deref(),
            None | Some("pending" | "disconnected")
        );
        let joined: Option<(String, Value, Option<Value>)> = sqlx::query_as(
            "SELECT id, report, removal FROM pyo.servers WHERE cluster_id = $1 AND name = $2",
        )
        .bind(cluster_id)
        .bind(&name)
        .fetch_optional(&mut **tx)
        .await?;
        let control = first
            || joined.as_ref().is_some_and(|(_, r, _)| {
                r["roles"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|x| x == "control-plane" || x == "master"))
            });
        if control && !cluster_gone {
            return Err(ApiError::bad_request(format!(
                "{name} runs the cluster. Remove the cluster first, then delete the server here."
            )));
        }
        if !cluster_gone {
            crate::outbound_server::not_in_use(tx, cluster_id, &name).await?;
        }
        if let Some((server_id, report, None)) = joined
            && !cluster_gone
        {
            let online = report["status"] == json!("ready");
            remove_node(tx, user, &server_id, !online, wake).await?;
        }
    }
    // A sandbox server goes with it: its sandboxes end with the server.
    if let Some(sbs) = &sandbox_server_id {
        crate::sandbox::forget_server(tx, sbs, "Its sandbox server was deleted at Hetzner.")
            .await?;
    }
    sqlx::query("UPDATE pyo.cloud_servers SET state = 'removing', error = NULL, sign_command = NULL, updated_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    crate::cloud::bootstrap::forget(tx, id).await?;
    log_activity(
        tx,
        &team_id,
        &user.name,
        "server.removed",
        "warning",
        &format!("Deleting {name} at Hetzner"),
        json!({ "kind": "server", "id": name, "label": name }),
        json!({ "clusterId": cluster_id, "cloudServerId": id }),
    )
    .await?;
    Ok(json!({ "ok": true }))
}

/// A machine runs at most one builder: they'd share its BuildKit cache and disk.
async fn one_builder_per_machine(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    cluster_id: &str,
    node: &str,
) -> ApiResult<()> {
    let other: Option<String> = sqlx::query_scalar("SELECT name FROM pyo.builders WHERE cluster_id = $1 AND server = $2 AND id <> $3 AND status <> 'removing' LIMIT 1")
        .bind(cluster_id)
        .bind(node)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    match other {
        Some(b) => Err(ApiError::conflict(format!(
            "{node} already runs builder {b}: one builder per machine."
        ))),
        None => Ok(()),
    }
}

/// Tags as given, checked and tidied: lowercase, no repeats, at most 10.
fn valid_tags(tags: &[String]) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for t in tags {
        let v = pyo_proto::valid_tag(t).ok_or_else(|| {
            ApiError::bad_request(format!(
                "\"{}\" isn't a valid tag: use lowercase letters, digits and dashes, up to 32.",
                t.trim()
            ))
        })?;
        if !out.contains(&v) {
            out.push(v);
        }
    }
    if out.len() > 10 {
        return Err(ApiError::bad_request("Up to 10 tags."));
    }
    Ok(out)
}

/// A server's tags, kept by name (it may not have joined yet).
async fn save_server_tags(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    name: &str,
    tags: &[String],
) -> ApiResult<()> {
    sqlx::query("INSERT INTO pyo.server_tags (cluster_id, name, tags) VALUES ($1, $2, $3) ON CONFLICT (cluster_id, name) DO UPDATE SET tags = $3")
        .bind(cluster_id)
        .bind(name)
        .bind(tags)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Names that are dashboard pages under /clusters.
/// Why a new service can't be called `name`: the project has one, or had
/// one that the cluster is still deleting.
fn name_taken_message(name: &str, deleting: bool) -> String {
    if deleting {
        format!("{name} is still being deleted. Try again after it's deleted, or use another name.")
    } else {
        format!("This project already has a service called {name}.")
    }
}

fn reserved_cluster_name(name: &str) -> ApiResult<()> {
    if ["new", "workloads", "networking", "storage"].contains(&name) {
        return Err(ApiError::bad_request(
            "That cluster name is used by a dashboard page. Pick another.",
        ));
    }
    Ok(())
}

/// A cluster's location: "City, CC" or "CC", CC an ISO country code (uppercased).
/// A region: "City, CC", "CC", or a name of its own ("US East").
fn require_location(location: &str) -> ApiResult<String> {
    let l = location.split_whitespace().collect::<Vec<_>>().join(" ");
    let (city, cc) = match l.rsplit_once(',') {
        Some((city, cc)) => (city.trim(), cc.trim()),
        None => ("", l.as_str()),
    };
    if cc.len() != 2 || !cc.bytes().all(|b| b.is_ascii_alphabetic()) {
        if l.chars().count() > 40 {
            return Err(ApiError::bad_request(
                "Keep the region's name under 40 characters.",
            ));
        }
        if pyo_proto::region_slug(&l).is_empty() {
            return Err(ApiError::bad_request(
                "Use letters or digits in the region's name, like Singapore or US East.",
            ));
        }
        return Ok(l);
    }
    if city.chars().count() > 80 {
        return Err(ApiError::bad_request("A city name can be at most 80 characters."));
    }
    let cc = cc.to_ascii_uppercase();
    Ok(if city.is_empty() {
        cc
    } else {
        format!("{city}, {cc}")
    })
}

async fn github_source_ok(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    spec: &Value,
) -> ApiResult<()> {
    let Some(inst) = spec["source"]["installationId"].as_i64() else {
        return Ok(());
    };
    let mine: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pyo.github_installations WHERE id = $1 AND team_id = $2)",
    )
    .bind(inst)
    .bind(team_id)
    .fetch_one(&mut **tx)
    .await?;
    if !mine {
        return Err(ApiError::bad_request(
            "That GitHub connection belongs to another team. Connect GitHub in this team's Integrations.",
        ));
    }
    if crate::github::full_name(spec["source"]["repoUrl"].as_str().unwrap_or("")).is_none() {
        return Err(ApiError::bad_request(
            "Repositories from a GitHub connection use their https://github.com/owner/name URL.",
        ));
    }
    Ok(())
}

/// Project namespaces and service names that would shadow a dashboard page in
/// /<project>/<service> URLs (kept in step with dash/src/lib/pyo/paths.ts).
pub(crate) const RESERVED_PROJECT_SLUGS: &[&str] = &[
    "activity",
    "analytics",
    "api-keys",
    "audit-log",
    "services",
    "backups",
    "builders",
    "certificates",
    "clusters",
    "cron-jobs",
    "databases",
    "deploy",
    "deployments",
    "domains",
    "images",
    "import",
    "integrations",
    "kv",
    "mcp",
    "members",
    "mtls",
    "mysql",
    "new",
    "notifications",
    "observability",
    "onboarding",
    "postgres",
    "projects",
    "registry",
    "sandboxes",
    "security",
    "servers",
    "services",
    "settings",
    "templates",
];
const RESERVED_SERVICE_NAMES: &[&str] = &[
    "analytics",
    "deployments",
    "networking",
    "services",
    "settings",
    "storage",
];

/// GPUs one service may ask for (they all have to be on one server).
const MAX_GPUS: u64 = 8;

/// A service asking for GPUs: the cluster has a server with that many, and
/// it doesn't autoscale (a new replica would need a spare GPU).
async fn gpu_ok(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    spec: &Value,
) -> ApiResult<()> {
    let gpus = spec["resources"]["gpu"].as_u64().unwrap_or(0);
    if gpus == 0 {
        return Ok(());
    }
    if spec.get("autoscale").is_some_and(|a| !a.is_null()) {
        return Err(ApiError::bad_request(
            "Services with GPUs can't autoscale yet. Turn autoscaling off first.",
        ));
    }
    let row: Option<(String, Value)> = sqlx::query_as(
        "SELECT name, coalesce(capabilities->'gpu', '{}') FROM pyo.clusters WHERE id = $1",
    )
    .bind(cluster_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (cluster, gpu) = row.ok_or_else(|| ApiError::not_found("Cluster"))?;
    let plural = |n: u64| {
        if n == 1 {
            "1 GPU".to_owned()
        } else {
            format!("{n} GPUs")
        }
    };
    let max = gpu["maxPerServer"].as_u64().unwrap_or(0);
    if gpu["servers"].as_u64().unwrap_or(0) == 0 {
        return Err(ApiError::bad_request(format!(
            "This service asks for {}, but {cluster} has no server with an NVIDIA GPU set up. Add one with Servers › Add server: the join script sets up its GPU.",
            plural(gpus)
        )));
    }
    if max == 0 {
        let plugin = gpu["devicePlugin"].as_str().unwrap_or("starting");
        return Err(ApiError::bad_request(format!(
            "{cluster}'s GPU servers aren't ready yet (NVIDIA device plugin: {plugin}). Try again in a minute."
        )));
    }
    if gpus > max {
        return Err(ApiError::bad_request(format!(
            "This service asks for {gpus} GPUs, but the most on one server in {cluster} is {max}. A service's GPUs all have to be on one server."
        )));
    }
    Ok(())
}

/// Five cron fields. The cluster has the last word on what they mean.
fn check_schedule(schedule: &str) -> ApiResult<()> {
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    let field = |f: &&str| {
        f.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '*' | '/' | ',' | '-'))
    };
    if fields.len() != 5 || !fields.iter().all(field) {
        return Err(ApiError::bad_request(
            "Enter a cron schedule with five fields, like 0 3 * * *.",
        ));
    }
    Ok(())
}

/// A service's health check: one of the kinds the agent knows.
fn check_health(h: &Value) -> ApiResult<()> {
    if h.is_null() {
        return Ok(());
    }
    match h["type"].as_str().unwrap_or("") {
        "" | "none" | "tcp" | "exec" => {}
        "http" => {
            if !h["path"].as_str().unwrap_or("/").starts_with('/') {
                return Err(ApiError::bad_request(
                    "A health check's path starts with /, like /healthz.",
                ));
            }
        }
        _ => {
            return Err(ApiError::bad_request(
                "A health check's type is http, tcp, exec or none.",
            ));
        }
    }
    match &h["auto"] {
        Value::Null => Ok(()),
        a if a == "default" || a == "static" => Ok(()),
        _ => Err(ApiError::bad_request(
            "A health check's auto is \"default\" or \"static\", or left out.",
        )),
    }
}

/// Build arguments reach the builder as KEY=value: a name can't hold `=`.
fn check_build_args(args: &Value) -> ApiResult<()> {
    for a in args.as_array().into_iter().flatten() {
        let key = a["key"].as_str().unwrap_or("");
        if !key.is_empty()
            && !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(ApiError::bad_request(format!(
                "Build argument {key}: use letters, digits and underscores."
            )));
        }
    }
    Ok(())
}

/// A service's settings, before they're saved. `old`: what's saved now, null
/// for a new service.
fn validate_service_spec(spec: &mut Value, old: &Value) -> ApiResult<()> {
    if spec["workloadKind"] == json!("CronJob") {
        check_schedule(spec["schedule"].as_str().unwrap_or(""))?;
        if spec["command"].as_str().is_some_and(|c| c.len() > 4096) {
            return Err(ApiError::bad_request("A cron job's command can be at most 4096 bytes."));
        }
        if spec["domains"].as_array().is_some_and(|d| !d.is_empty()) {
            return Err(ApiError::bad_request(
                "A cron job doesn't serve traffic, so it can't have a domain.",
            ));
        }
    }
    check_replicas(&spec["replicas"])?;
    check_request_timeout(&spec["requestTimeout"])?;
    // A static build: served as static files, or run as a service.
    if !matches!(&spec["serveAs"], Value::Null)
        && !matches!(spec["serveAs"].as_str(), Some("static" | "service"))
    {
        return Err(ApiError::bad_request(
            "serveAs is \"static\" (serve static builds as static files) or \"service\" (run them as a service).",
        ));
    }
    let name = spec["name"].as_str().unwrap_or("");
    require_dns_label(name, "Service name")?;
    if RESERVED_SERVICE_NAMES.contains(&name) {
        return Err(ApiError::bad_request(
            "That service name is used by a project page. Pick another.",
        ));
    }
    if name.starts_with(pyo_proto::PUBLIC_SERVICE_PREFIX) {
        return Err(ApiError::bad_request(format!(
            "Service names can't start with {}. Pyo uses those names itself.",
            pyo_proto::PUBLIC_SERVICE_PREFIX
        )));
    }
    if let Some(l) = spec["location"].as_str().filter(|l| !l.trim().is_empty()) {
        require_location(l)?;
    }
    deploy::image_ref(&spec["source"])?;
    // An image's tag or digest, by a deploy's rules: a deploy can't take
    // what a save could.
    if spec["source"]["type"] == json!("image")
        && let Some(r) = spec["source"]["reference"]
            .as_str()
            .map(str::trim)
            .filter(|r| !r.is_empty())
    {
        deploy::check_saved_reference(r)?;
    }
    crate::template_source::check(&spec["source"])?;
    check_health(&spec["healthCheck"])?;
    check_build_args(&spec["source"]["buildArgs"])?;
    if spec["resources"]["gpu"]
        .as_u64()
        .is_some_and(|g| g > MAX_GPUS)
    {
        return Err(ApiError::bad_request(format!(
            "A service can have at most {MAX_GPUS} GPUs."
        )));
    }
    let ports = spec["ports"].as_array().cloned().unwrap_or_default();
    for p in &ports {
        let port = p["containerPort"].as_i64().unwrap_or(0);
        if !(1..=65535).contains(&port) {
            return Err(ApiError::bad_request("Ports must be between 1 and 65535."));
        }
        require_dns_label(p["name"].as_str().unwrap_or(""), "Port name")?;
        validate_public_port(p)?;
    }
    // A list saved before this was checked stays until it's changed, so the
    // service's other settings still save (its next deploy says it).
    let listed = port_list(spec);
    if listed != port_list(old) {
        deploy::check_ports_once(&listed)?;
    }
    // Two proxied ports the proxy would listen on at the same place inside
    // (53 and 10053 both end up on 10053).
    let mut inside: Vec<(String, i32)> = vec![];
    for p in ports
        .iter()
        .filter_map(deploy::port_spec)
        .filter(|p| p.proxied())
    {
        let key = (
            p.transport().to_owned(),
            pyo_proto::proxy_listen_port(p.public()),
        );
        if inside.contains(&key) {
            return Err(ApiError::bad_request(format!(
                "Port {}/{} can't go through the gateway together with another of this service's ports: inside the gateway, ports below 1024 move up by 10000.",
                p.public(),
                p.transport()
            )));
        }
        inside.push(key);
    }
    for d in spec["domains"].as_array_mut().into_iter().flatten() {
        let host = d["hostname"].as_str().unwrap_or("").to_owned();
        if !hostname(&host) {
            return Err(ApiError::bad_request(format!(
                "{host} isn't a valid hostname."
            )));
        }
        let port = d["portName"].as_str().unwrap_or("");
        // A domain that only redirects has no port.
        let redirects = d["redirects"].as_array().is_some_and(|r| !r.is_empty());
        if port.is_empty() && !redirects {
            return Err(ApiError::bad_request(format!(
                "{host} needs a port to route to, or a redirect."
            )));
        }
        if !port.is_empty() && !ports.iter().any(|p| p["name"] == json!(port)) {
            return Err(ApiError::bad_request(format!(
                "{host} points at a port the service doesn't have."
            )));
        }
        crate::routes::tidy_rules(d).map_err(ApiError::bad_request)?;
    }
    for e in spec["env"].as_array().cloned().unwrap_or_default() {
        let key = e["key"].as_str().unwrap_or("");
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
            || key.as_bytes()[0].is_ascii_digit()
        {
            return Err(ApiError::bad_request(format!(
                "{key:?} isn't a valid environment variable name."
            )));
        }
    }
    Ok(())
}

/// A service's ports, to tell whether a save changes them. Exposure "http"
/// only says a domain uses the port.
fn port_list(spec: &Value) -> Vec<pyo_proto::PortSpec> {
    spec["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(deploy::port_spec)
        .map(|mut p| {
            if p.exposure == "http" {
                p.exposure = "internal".into();
            }
            p
        })
        .collect()
}

/// A service's request timeout: seconds, 0 for no limit, or unset for the
/// default.
fn check_request_timeout(v: &Value) -> ApiResult<()> {
    let max = pyo_proto::system::MAX_REQUEST_TIMEOUT_SECS;
    match v {
        Value::Null => Ok(()),
        v if v.as_u64().is_some_and(|n| n <= u64::from(max)) => Ok(()),
        _ => Err(ApiError::bad_request(format!(
            "requestTimeout is a number of seconds from 0 to {max}. 0 means no limit."
        ))),
    }
}

/// A public TCP or UDP port's settings: its number, and what the gateway
/// does for it (nothing of that for a port that bypasses the gateway, and
/// only the gateway itself for UDP).
pub(crate) fn validate_public_port(p: &Value) -> ApiResult<()> {
    let Some(port) = deploy::port_spec(p) else {
        return Ok(());
    };
    let label = format!("{}/{}", port.public(), port.transport());
    if port.exposure != "loadbalancer" {
        if p["ipFilter"].is_object()
            || p["connectionLimit"].is_number()
            || p["acceptProxyProtocol"] == json!(true)
            || p["sendProxyProtocol"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
        {
            return Err(ApiError::bad_request(format!(
                "Port {}: IP rules, connection limits and PROXY protocol are only for public TCP and UDP ports.",
                port.name
            )));
        }
        return Ok(());
    }
    if !(1..=65535).contains(&port.public()) {
        return Err(ApiError::bad_request(
            "Public ports must be between 1 and 65535.",
        ));
    }
    if let Some(why) = pyo_proto::reserved_public_port(port.transport(), port.public()) {
        return Err(ApiError::bad_request(format!("Port {label}: {why}")));
    }
    let Some(opts) = &port.proxy else {
        if p["ipFilter"].is_object()
            || p["connectionLimit"].is_number()
            || p["acceptProxyProtocol"] == json!(true)
            || p["sendProxyProtocol"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
        {
            return Err(ApiError::bad_request(format!(
                "Port {label} bypasses the gateway: IP rules, connection limits and PROXY protocol need it on."
            )));
        }
        return Ok(());
    };
    if port.transport() == "UDP" && *opts != pyo_proto::PortProxy::default() {
        return Err(ApiError::bad_request(format!(
            "Port {label}: IP rules, connection limits and PROXY protocol aren't available for UDP."
        )));
    }
    if let Some(f) = &opts.ip_filter {
        if f.mode != "allow" && f.mode != "deny" {
            return Err(ApiError::bad_request(
                "An IP rule either allows only its addresses (\"allow\") or blocks them (\"deny\").",
            ));
        }
        for c in &p["ipFilter"]["cidrs"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let c = c.as_str().unwrap_or("");
            if deploy::normalize_cidr(c).is_none() {
                return Err(ApiError::bad_request(format!(
                    "{c:?} isn't an IP address or range (like 203.0.113.7 or 198.51.100.0/24)."
                )));
            }
        }
        if f.cidrs.is_empty() {
            return Err(ApiError::bad_request(format!(
                "Port {label}: add at least one address to its IP rule, or turn the rule off."
            )));
        }
        if f.cidrs.len() > pyo_proto::system::MAX_IP_FILTER {
            return Err(ApiError::bad_request(format!(
                "An IP rule holds at most {} addresses.",
                pyo_proto::system::MAX_IP_FILTER
            )));
        }
    }
    if let Some(n) = opts.connection_limit
        && !(1..=1_000_000).contains(&n)
    {
        return Err(ApiError::bad_request(
            "A connection limit is between 1 and 1,000,000.",
        ));
    }
    if !matches!(opts.send_proxy_protocol.as_str(), "" | "V1" | "V2") {
        return Err(ApiError::bad_request(
            "PROXY protocol to the service is version \"V1\" or \"V2\".",
        ));
    }
    Ok(())
}

/// A public TCP or UDP port is one service's on its cluster (the servers
/// publish it, or the gateway listens on it); a port the proxy takes
/// can't land where another proxied port already listens inside it.
async fn ports_unique(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    service_id: &str,
    cluster_id: &str,
    spec: &Value,
) -> ApiResult<()> {
    let mine: Vec<pyo_proto::PortSpec> = spec["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(deploy::port_spec)
        .filter(|p| p.exposure == "loadbalancer")
        .collect();
    if mine.is_empty() {
        return Ok(());
    }
    let others: Vec<(String, String, Value)> = sqlx::query_as("SELECT team_id, name, spec->'ports' FROM pyo.services WHERE cluster_id = $1 AND id <> $2 AND NOT deleting").bind(cluster_id).bind(service_id).fetch_all(&mut **tx).await?;
    for (team, name, ports) in others {
        for theirs in ports
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(deploy::port_spec)
            .filter(|p| p.exposure == "loadbalancer")
        {
            for p in &mine {
                let same = p.transport() == theirs.transport() && p.public() == theirs.public();
                let inside = p.proxied()
                    && theirs.proxied()
                    && p.transport() == theirs.transport()
                    && pyo_proto::proxy_listen_port(p.public())
                        == pyo_proto::proxy_listen_port(theirs.public());
                if same || inside {
                    let who = if team == team_id {
                        name.clone()
                    } else {
                        "another service".to_owned()
                    };
                    let what = if same {
                        format!(
                            "Port {}/{} is already used by {who} on this cluster.",
                            p.public(),
                            p.transport()
                        )
                    } else {
                        format!(
                            "Port {}/{} would clash with port {}/{} of {who} inside the gateway (ports below 1024 move up by 10000 there).",
                            p.public(),
                            p.transport(),
                            theirs.public(),
                            theirs.transport()
                        )
                    };
                    return Err(ApiError::conflict(what));
                }
            }
        }
    }
    Ok(())
}

// ── Operations ─────────────────────────────────────────────────────────────

/// A database a new service is connected to (createService).
#[derive(Deserialize)]
pub(crate) struct ServiceDatabase {
    id: String,
    #[serde(default)]
    env: Option<crate::databases::EnvMap>,
}

// Omission keeps a setting. An explicit null clears it.
fn nullable_setting<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Some(Option::<T>::deserialize(d)?.unwrap_or_default()))
}

/// A change, posted to `/api/v1/ops` as `{"op": "<name>", …fields}`. The doc
/// comment on each variant is its description in the API reference
/// (`cargo run -p pyo-api --bin openapi`), so keep the first line plain.
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Op {
    /// Create a team. You become its owner.
    CreateTeam {
        /// A new id you choose: `team_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        name: String,
        #[serde(default)]
        description: String,
    },
    /// Rename a team, change its description, default cluster or preferences.
    UpdateTeam {
        id: String,
        name: Option<String>,
        description: Option<String>,
        default_cluster_id: Option<String>,
        /// The team's dashboard preferences, saved as given. Its `requestLogs` (`maxMb`, `maxDays`) still works but is deprecated: use `setTeamObservability`'s `requestLogMaxMb` and `requestLogMaxDays`.
        #[schema(value_type = Option<Object>)]
        preferences: Option<Value>,
        /// On a hosted Pyo: "auto" updates the team's agents when Pyo has a new version, "manual" leaves it to you.
        #[serde(default)]
        agent_updates: Option<String>,
        /// Deprecated: use `setTeamObservability`'s `analyticsMonths`. Keep the team's analytics 3, 6 or 12 months, at most as long as the installation. 0 keeps them as long as the installation does.
        #[serde(default)]
        #[schema(deprecated)]
        analytics_months: Option<u8>,
    },
    /// Delete a team and everything in it. Owners only.
    DeleteTeam { id: String },
    /// A team's security: whether its members must use two-factor authentication, and what its audit log keeps of addresses ("full", "anonymized" or "none"). Owners and admins, from the dashboard.
    SetTeamSecurity {
        team_id: String,
        #[serde(default)]
        require_two_factor: Option<bool>,
        #[serde(default)]
        audit_ips: Option<String>,
    },
    /// A team's observability: what its servers collect and keep. Owners and admins. Left out, a setting stays as it is.
    ///
    /// Address and query string settings are at most the installation's limit, and "default" follows the installation's default. Passwords, tokens and other sensitive query values are never kept.
    SetTeamObservability {
        team_id: String,
        /// Whether the team's servers collect analytics, request logs and usage history. Off keeps what was collected.
        #[serde(default)]
        enabled: Option<bool>,
        /// Whether the team's servers keep its requests and connections (the request log). Off still counts them in analytics.
        #[serde(default)]
        request_logs: Option<bool>,
        /// What's kept of visitors' IP addresses: "anonymized", "none", "full" or "default".
        #[serde(default)]
        ip_mode: Option<String>,
        /// What's kept of query strings: "names" (parameter names only), "keep", "none" or "default".
        #[serde(default)]
        query_strings: Option<String>,
        /// Most of the request log each of the team's clusters keeps, in MB: 100 to 20480.
        #[serde(default)]
        request_log_max_mb: Option<u64>,
        /// Most days of the request log each of the team's clusters keeps: 1 to 31.
        #[serde(default)]
        request_log_max_days: Option<u32>,
        /// Keep the team's analytics 3, 6 or 12 months, at most as long as the installation. 0 keeps them as long as the installation does.
        #[serde(default)]
        analytics_months: Option<u8>,
    },
    /// Invite someone to a team by email, as owner, admin, developer or viewer.
    InviteMember {
        /// A new id you choose: `mem_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        email: String,
        /// "owner", "admin", "developer" or "viewer".
        role: String,
    },
    /// Make a new invite link (the earlier one stops working) and mail it, or with `send: false` only return it to share.
    ResendInvite {
        id: String,
        /// Mail the new link (default true).
        #[serde(default)]
        send: Option<bool>,
    },
    /// Back up Pyo's own data (installation admins only): where, how often and how many to keep. A blank secret keeps the saved one.
    SaveBackupSettings {
        #[serde(default)]
        destination: Option<String>,
        enabled: bool,
        schedule: String,
        hour: u8,
        keep: u32,
        endpoint: String,
        region: String,
        bucket: String,
        prefix: String,
        access_key: String,
        secret_key: Option<String>,
    },
    /// Stop backing up Pyo's own data.
    RemoveBackupSettings {},
    /// Back up a team's volumes and databases: where, how often and how many to keep. A blank secret keeps the saved one.
    SaveTeamBackupSettings {
        team_id: String,
        /// "s3" (any S3-compatible storage) when given.
        #[serde(default)]
        destination: Option<String>,
        enabled: bool,
        /// "daily" or "weekly".
        schedule: String,
        /// The hour of day it runs, 0 to 23 (UTC).
        hour: u8,
        /// How many backups to keep, 1 to 365.
        keep: u32,
        endpoint: String,
        region: String,
        bucket: String,
        prefix: String,
        access_key: String,
        secret_key: Option<String>,
    },
    /// Stop a team's backups.
    RemoveTeamBackupSettings { team_id: String },
    /// Choose what a team backs up: "all" but `exceptions`, or only the "selected" ones.
    SetTeamBackupSelection {
        team_id: String,
        /// "all" or "selected".
        mode: String,
        /// Service and volume ids: left out with "all", the only ones with "selected".
        exceptions: Vec<String>,
    },
    /// Back up now: one service or volume (by id), or everything selected.
    RunTeamBackup {
        team_id: String,
        target: Option<String>,
    },
    /// Create a Postgres, MySQL or KV (Redis-compatible key-value, Valkey) database on one of the team's clusters. The first database on a cluster also sets up databases there, which takes a minute or two. `size` sets CPU and memory per instance: "small" (0.25 CPU, 512 MiB, 5 GiB), "medium" (0.5, 1 GiB, 10 GiB), "large" (1, 2 GiB, 20 GiB) or "xlarge" (2, 4 GiB, 50 GiB). MySQL needs 1 GiB, so "medium" or larger. `instances` is 1 for a single server with no automatic failover. For high availability, use a primary and 2 to 8 replicas for Postgres (instances 3 to 9), 2 to 4 for KV (3 to 5), or 2 or 4 for MySQL (3 or 5). A replica takes over when the primary's server is lost. MySQL has no pooler, read replicas or REST API. Developers and up.
    CreateDatabase {
        /// Servers by name or by tag. Null allows any server.
        #[serde(default)]
        placement: Option<crate::placement::Placement>,
        /// A location in this cluster, instead of names or tags.
        #[serde(default)]
        location: Option<String>,
        /// A new id you choose: `mdb_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        cluster_id: String,
        /// Lowercase letters, digits and dashes, unique in the team.
        name: String,
        /// "postgres", "mysql" or "valkey".
        engine: String,
        /// "small", "medium", "large", "xlarge", or "custom" with `cpuMillis` and `memoryMi`.
        size: String,
        /// 1 (a single server), or high availability: 3 to 9 for Postgres (2 to 8 replicas), 3 to 5 for KV (2 to 4), 3 or 5 for MySQL (2 or 4).
        instances: i32,
        /// Postgres "16", "17" or "18" (the default). MySQL "8.4". Valkey "8.0" or "8.1" (the default).
        #[serde(default)]
        version: Option<String>,
        /// Storage per instance in GiB. Defaults to the size's storage.
        #[serde(default)]
        storage_gi: Option<i32>,
        /// Postgres: a connection pooler in front (on by default).
        #[serde(default)]
        pooler: Option<bool>,
        /// KV: a REST API, for serverless and edge code.
        #[serde(default)]
        rest: bool,
        /// A custom size's CPU per instance in millicores: 125 to 8000, in steps of 125.
        #[serde(default)]
        cpu_millis: Option<i32>,
        /// A custom size's memory per instance in MiB: 512 (Postgres), 1024 (MySQL) or 256 (KV) to 32768, in steps of 256.
        #[serde(default)]
        memory_mi: Option<i32>,
        /// Dedicated read replicas: 0 (the default) to 5 for Postgres, or to 4 for KV. MySQL has none.
        #[serde(default)]
        read_replicas: Option<i32>,
        /// Postgres extensions or KV modules to turn on with it, from `listDatabaseExtensions` with `section` "pyo" for its engine. For example ["vector", "pg_cron"] or ["valkey-json"].
        #[serde(default)]
        extensions: Option<Vec<String>>,
    },
    /// Turn a Postgres database's extensions or a KV database's modules on and off. `extensions` is the full list to have on, from `listDatabaseExtensions` with `section` "pyo" for its engine. The database's owner adds Postgres's "additional" ones with CREATE EXTENSION. Some load a library, which restarts the database (`restart`). With high availability, it restarts one instance at a time and the primary hands over last. Every KV module restarts the database and needs KV 8.1. Turning a Postgres extension off drops it (DROP EXTENSION, without CASCADE). Postgres refuses while other objects depend on it, and the database's `extensions` shows this. Developers and up.
    SetDatabaseExtensions { id: String, extensions: Vec<String> },
    /// Start a Postgres database's failed setup over. Only while its status has `reason` "SetupFailed": setup failed before it held any data. It's made again with the same name, login and settings. Developers and up.
    RetryDatabaseSetup { id: String },
    /// Restart a database while it runs. With replicas they restart first, then the primary hands over. A single Postgres instance behind its pooler pauses the pooler meanwhile, so queries through it wait while it restarts instead of failing. `effect` says what happens to connections. Owners and admins.
    RestartDatabase { id: String },
    /// Move instances outside the saved placement. Owners and admins only.
    MoveDatabase { id: String },
    /// Change a database's size, instances, storage, version, pooler, REST API, read replicas or deletion protection. Instances are 1 for a single server, or for high availability 2 to 8 replicas for Postgres, 2 to 4 for KV, or 2 or 4 for MySQL. MySQL instances only grow. Storage only grows and the version only goes up. Only owners and admins can turn deletion protection off. Connected services get changed variables on their next deploy.
    UpdateDatabase {
        id: String,
        /// Save a rule for new instances. Null clears it. Moving is separate.
        #[serde(default, deserialize_with = "nullable_setting")]
        placement: Option<crate::placement::Placement>,
        /// A location in this cluster. Null clears it.
        #[serde(default, deserialize_with = "nullable_setting")]
        location: Option<String>,
        #[serde(default)]
        size: Option<String>,
        #[serde(default)]
        instances: Option<i32>,
        #[serde(default)]
        storage_gi: Option<i32>,
        #[serde(default)]
        version: Option<String>,
        #[serde(default)]
        pooler: Option<bool>,
        #[serde(default)]
        rest: Option<bool>,
        #[serde(default)]
        deletion_protection: Option<bool>,
        /// Dedicated read replicas, each the database's size: 1 to 5 for Postgres, or 1 to 4 for KV. 0 turns them off. They only serve reads and never become the primary. Postgres: connected services get DATABASE_URL_READ (through their own pooler) while they're on. KV: REDIS_URL sends reads to them automatically.
        #[serde(default)]
        read_replicas: Option<i32>,
        /// With size "custom": CPU per instance in millicores (125 to 8000, steps of 125).
        #[serde(default)]
        cpu_millis: Option<i32>,
        /// With size "custom": memory per instance in MiB, from 512 for Postgres, 1024 for MySQL or 256 for KV, up to 32768, in steps of 256.
        #[serde(default)]
        memory_mi: Option<i32>,
    },
    /// Delete a database and its data. Refused while deletion protection is on or a service is connected. Owners and admins.
    DeleteDatabase { id: String },
    /// Connect a service to a database on its cluster. Postgres adds DATABASE_URL (through the pooler when it's on) and DATABASE_URL_DIRECT, plus DATABASE_URL_READ with read replicas. MySQL adds DATABASE_URL (mysql://, to the primary), MYSQL_HOST, MYSQL_PORT, MYSQL_USER, MYSQL_PASSWORD and MYSQL_DATABASE. KV adds REDIS_URL (which follows failover and sends reads to read replicas), plus KV_REST_API_URL, KV_REST_API_TOKEN and KV_REST_API_READ_ONLY_TOKEN (reads only) with its REST API. With `env`, it adds only those, under the service's own names. With `prefix`, it adds all of them with that prefix, so two databases' variables don't clash. They're secret variables and apply on the service's next deploy.
    ConnectDatabase {
        id: String,
        service_id: String,
        /// The service's own names for them: `{"WORDPRESS_DB_HOST": "MYSQL_HOST", …}`, each a variable the database offers, or several joined by ":" (`MYSQL_HOST:MYSQL_PORT`). Under its own names, Postgres also offers POSTGRES_HOST, POSTGRES_PORT, POSTGRES_USER, POSTGRES_PASSWORD and POSTGRES_DATABASE (the primary, not the pooler), and KV REDIS_HOST, REDIS_PORT and REDIS_PASSWORD. Kept, so they follow its changes.
        #[serde(default)]
        #[schema(value_type = Option<Object>)]
        env: Option<crate::databases::EnvMap>,
        /// Instead of `env`: all its variables, each named with this prefix (`MYSQL` gives MYSQL_DATABASE_URL…), so a service can use databases whose variables would clash.
        #[serde(default)]
        prefix: Option<String>,
    },
    /// Disconnect a service from a database: removes the variables it added (on the next deploy).
    DisconnectDatabase { id: String, service_id: String },
    /// Show a database's password, and a KV database's REST token and read-only token. Owners and admins. Recorded in the activity log.
    RevealDatabasePassword { id: String },
    /// Turn a database's backups on or off, to the team's Backups destination. Postgres: every change archived continuously and a base backup daily, so it can be restored to any moment in the last `retentionDays`. MySQL: a full backup daily with the changes since the last one, so it can be restored to any moment in the last `retentionDays` up to its latest backup. Both are stored in the team's folder of the destination. KV: a snapshot `schedule`d daily or weekly, the last `keep` kept, listed in Backups with the team's other databases. Developers and up.
    SetDatabaseBackups {
        id: String,
        enabled: bool,
        /// Postgres and MySQL: 1 to 90, 7 by default.
        #[serde(default)]
        retention_days: Option<u32>,
        /// The hour backups run, 0 to 23 (UTC). Defaults to 3 for Postgres and MySQL, and 2 for KV.
        #[serde(default)]
        hour: Option<u8>,
        /// KV: "daily" (default) or "weekly".
        #[serde(default)]
        schedule: Option<String>,
        /// KV: how many snapshots to keep, 1 to 365, 14 by default.
        #[serde(default)]
        keep: Option<u32>,
    },
    /// Restore a Postgres or MySQL database into a new one, on the same cluster with the same size and availability: at `targetTime` (RFC 3339, within what its backups cover: from `status.backup.firstRecoverabilityPoint` to now for Postgres, to `status.backup.lastSuccessfulBackup` for MySQL) or the latest when omitted. Developers and up.
    RestoreDatabase {
        /// The new database's id you choose: `mdb_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        /// The database to restore.
        source_id: String,
        /// The new database's name.
        name: String,
        #[serde(default)]
        target_time: Option<String>,
    },
    /// Change a backed-up database's schedule, or pause its backups.
    UpdateDatabaseBackup {
        id: String,
        enabled: bool,
        schedule: String,
        hour: u8,
        keep: u32,
    },
    /// Stop backing up a database. Its existing backups stay in storage.
    DeleteDatabaseBackup { id: String },
    /// Back up a database now.
    RunDatabaseBackup { id: String },
    /// Show the team's backup repository password, to restore without Pyo. Logged.
    RevealBackupPassword { team_id: String },
    /// Back up Pyo's own data now.
    RunBackup {},
    /// Set up outgoing email for this installation (admins only). A missing password keeps the saved one.
    SaveEmailSettings {
        host: String,
        port: u16,
        security: String,
        username: String,
        password: Option<String>,
        from_email: String,
        from_name: String,
        public_url: String,
    },
    /// Turn off outgoing email.
    RemoveEmailSettings {},
    /// What teams keep of visitors' IP addresses and query strings: the default for teams that didn't choose, and the most a team may choose. Only the installation's admin can do this. Teams already above a lower limit keep less from now on and get an entry in their activity.
    SaveObservabilitySettings {
        /// The default for visitors' IP addresses: "none", "anonymized" or "full".
        ip_mode: crate::observability::IpMode,
        /// The most a team may keep of addresses. Left out, it stays as it is, and is raised to `ipMode` when that's above it.
        #[serde(default)]
        max_ip_mode: Option<crate::observability::IpMode>,
        /// The default for query strings: "keep", "names" or "none". Left out, it stays as it is.
        #[serde(default)]
        query_strings: Option<crate::teamobs::QueryStrings>,
        /// The most a team may keep of query strings. Left out, it stays as it is, and is raised to `queryStrings` when that's above it.
        #[serde(default)]
        max_query_strings: Option<crate::teamobs::QueryStrings>,
    },
    /// How long this installation keeps observability data: analytics 3, 6, 12 or 24 months, server, service and database metrics 7 to 90 days, build and deploy logs 30 to 365 days. A team can keep its analytics shorter (`updateTeam`'s `analyticsMonths`). Raw request logs are each team's own setting.
    SaveRetentionSettings {
        analytics_months: u8,
        metrics_days: u16,
        build_log_days: u16,
    },
    /// The installation's security: whether everyone must use two-factor authentication, and how long the audit log is kept (90, 180, 365 or 730 days). Only the installation's admin can do this. A hosted Pyo keeps the audit log a year.
    SaveSecuritySettings {
        require_two_factor: bool,
        audit_days: u16,
    },
    /// Where the installation's admins may sign in from: the tailnet, and addresses or ranges (IPv4 or IPv6, like 203.0.113.7 or 2001:db8::/48). Neither is anywhere. Only the installation's admin can do this, from the dashboard, and the address they save it from must stay allowed.
    SaveAdminSignIn {
        #[serde(default)]
        tailnet: bool,
        #[serde(default)]
        addresses: Vec<String>,
    },
    /// Turn observability (analytics, request logs, firewall and WAF history, usage history) on or off for the whole installation. Only the installation's admin can do this. Off stops storing and showing history and frees its memory. What was stored is kept for when it's back on. Live logs, current usage, deploys and the firewall keep working.
    SetObservability { enabled: bool },
    /// How Pyo updates itself: "manual" or "auto" in a weekly window (UTC).
    SaveUpdateSettings {
        mode: String,
        days: Vec<String>,
        hour: u8,
        check: bool,
        /// Send anonymous usage counts (a random install ID and Pyo's version) with the update check. Left out, it stays as it is.
        #[serde(default)]
        usage: Option<bool>,
    },
    /// Set a team's sandbox limits: how many sandboxes it may have at once, their CPUs, memory and disk together, and the longest lifetime (up to 365 days, or null for no limit). The team's owners and admins can do this when every sandbox server the team can use is its own. When the installation has sandbox servers that every team shares, only the installation's admin can.
    SetSandboxLimits {
        team_id: String,
        limits: crate::sandbox::limits::Limits,
    },
    /// Look for a new release now.
    CheckForUpdates {},
    /// Update to the latest release found (the version the admin saw).
    StartUpdate { version: String },
    /// Mail the signed-in admin a test message with the saved settings.
    SendTestEmail {},
    /// Create a personal API key. The key is returned only once.
    CreateApiToken {
        id: String,
        name: String,
        /// "read", "deploy", "sandboxes" or "full" (the default).
        access: Option<String>,
        /// Only these teams; all of yours when omitted.
        team_ids: Option<Vec<String>>,
        /// 30, 90 or 365. Never expires when omitted.
        #[serde(default)]
        expires_in_days: Option<u32>,
    },
    /// Revoke an API key.
    RevokeApiToken { id: String },
    /// Upload a certificate for the team's domains: the chain and its private key, PEM.
    UploadCertificate {
        /// A new id you choose: `crt_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        name: String,
        /// The certificate chain, PEM.
        certificate: String,
        /// Its private key, PEM.
        private_key: String,
    },
    /// Replace a certificate with a renewed one. Services using it switch over in place, without a redeploy.
    ReplaceCertificate {
        id: String,
        certificate: String,
        private_key: String,
    },
    /// Remove an uploaded certificate no domain uses.
    RemoveCertificate { id: String },
    /// A client certificate for a CDN. Its key is only ever in the response.
    CreateOriginPullCertificate {
        team_id: String,
        name: String,
        common_name: String,
        years: i64,
    },
    /// Remove a CDN client certificate.
    RemoveOriginPullCertificate { id: String },
    /// The client certificates a cluster requires on HTTPS; none turns the requirement off.
    SetClusterOriginPull {
        cluster_id: String,
        certificate_ids: Vec<String>,
    },
    /// "local" (keep traffic on the same server), "region" (within the same region) or "spread" (across all servers).
    SetClusterTrafficMode { cluster_id: String, mode: String },
    /// Read the visitor's address from a PROXY protocol header on the
    /// cluster's websites (ports 80 and 443), for a cluster behind another
    /// load balancer. Connections without one still work. Prefer setClusterPaths.
    SetClusterWebProxyProtocol { cluster_id: String, on: bool },
    /// Whether a cluster takes public traffic: the gateway answers on every
    /// server but build-only ones (ports 80 and 443, and public TCP and UDP
    /// ports through it). Off: services are only reachable inside the cluster. Prefer setClusterPaths.
    SetClusterPublicTraffic { cluster_id: String, on: bool },
    /// Where the cluster's free domains (`<name>.<ip>.nip.io`) point: "public" (its public IP, for everyone) or "tailscale" (its Tailscale IP, only from the tailnet). With "tailscale", services are reachable from your tailnet on ports 80 and 443 whether or not the cluster takes public traffic. Free domains on it move to the new address in place, except ones on the public IP, which stay there while the cluster has one. By default it's public when the cluster takes public traffic and a server has its public IP itself (on a network card or as its ExternalIP), a load balancer gives it one, or its cloud maps one to it and Let's Encrypt reached it there. Behind NAT, it's Tailscale.
    SetClusterFreeDomainAddress { cluster_id: String, address: String },
    /// Add an access rule to the end of a service's firewall. Allow and block rules are checked in order, and the first match decides. With no match, the client gets in. Rate limit rules then apply to websites, and each matching one counts the request, per client address and per server.
    AddFirewallRule {
        /// A new id you choose: `fwr_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        service_id: String,
        /// "allow", "block" or "rateLimit".
        action: String,
        /// "in" (the default) or "notIn": whether the client's address or country is in `sources`.
        #[serde(default = "is_in")]
        operator: String,
        /// Up to 50 IP addresses and ranges ("198.51.100.0/24", "2001:db8::/32") or two-letter country codes ("DE"), but not both. Presets go with addresses: a CDN's current ranges ("cloudflare", "fastly", "bunny", "cloudfront") or your networks ("tailnet" for Tailscale's addresses, "private" for private networks). None (with "in") matches any client. Countries apply to websites only, since TCP and UDP ports never see a client's country. Rate limits take no countries and no CDN, and only one range with "notIn".
        #[serde(default)]
        sources: Vec<String>,
        /// A rate limit's requests from each client address per `per`: 1 to 1,000,000.
        requests: Option<u32>,
        /// A rate limit's window: "second" or "minute" (the default).
        per: Option<String>,
        #[serde(default)]
        note: String,
    },
    /// A service's web application firewall (WAF) settings, for all its domains. "log" or "block" turns it on: the WAF starts on the service's cluster with the first service there that turns it on, and stops after the last one turns it off.
    SetServiceWaf {
        service_id: String,
        /// "off" (a new service's), "log" (log only) or "block".
        mode: String,
        /// How strict: 1 (Standard), 2 (Aggressive), 3 (Very aggressive) or 4 (Maximum), the Core Rule Set's paranoia level.
        #[serde(default = "one")]
        level: u8,
        /// Rule ids not applied to this service, e.g. 942100.
        #[serde(default)]
        exceptions: Vec<u32>,
        /// The inbound anomaly score at which a request is blocked: 5 (the default), 10, 20 or 50.
        #[serde(default)]
        threshold: Option<u32>,
    },
    /// Put a service's websites behind a CDN, or take them out of it. Behind Cloudflare, only Cloudflare's address ranges reach its websites, and the visitor is the address Cloudflare forwards (taken only from connections that come from those ranges): firewall rules, rate limits and analytics see that visitor. Over plain HTTP only Cloudflare's connections are checked, so set Cloudflare's SSL mode to Full (strict). Let's Encrypt's challenges always get through.
    SetServiceBehindCdn {
        service_id: String,
        /// "cloudflare", or null for none.
        cdn: Option<String>,
    },
    /// Choose the server a service's outbound traffic leaves from, so what it calls sees that server's IP address. Null: each replica's own server. The servers are of the service's cluster and online. It changes in place, without a deploy: turning it on or off replaces the replicas one at a time, and another server cuts open outbound connections. While neither the server nor the backup can be reached, outbound traffic stops, and never leaves from another server. Its previews and cron jobs follow. Team owners and admins.
    SetServiceOutbound {
        service_id: String,
        outbound: Option<crate::outbound_server::Choice>,
    },
    /// Add a custom web application firewall rule to a service. Custom rules run in order before the OWASP rules, while the service's WAF is on. It goes last in the list.
    AddWafRule {
        /// A new id you choose: `wfr_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        service_id: String,
        /// Up to 80 characters. Findings show it.
        name: String,
        /// "all" (every condition must match) or "any" (one is enough).
        #[serde(rename = "match")]
        matching: String,
        /// 1 to 10 tests on the request.
        conditions: Vec<crate::waf::ConditionInput>,
        /// "block" (403), "log", "allow" (skips later rules and the OWASP rules) or "skipOwasp" (later custom rules still run).
        action: String,
        #[serde(default = "yes")]
        enabled: bool,
    },
    /// Change a custom web application firewall rule. Omitted fields stay as they are.
    UpdateWafRule {
        id: String,
        name: Option<String>,
        #[serde(rename = "match")]
        matching: Option<String>,
        conditions: Option<Vec<crate::waf::ConditionInput>>,
        action: Option<String>,
        enabled: Option<bool>,
    },
    /// Put a service's custom web application firewall rules in this order. List every one of its rules.
    ReorderWafRules {
        service_id: String,
        ids: Vec<String>,
    },
    /// Remove a custom web application firewall rule.
    RemoveWafRule { id: String },
    /// Change a firewall access rule. Omitted fields stay as they are (as in `addFirewallRule`).
    UpdateFirewallRule {
        id: String,
        action: Option<String>,
        operator: Option<String>,
        sources: Option<Vec<String>>,
        requests: Option<u32>,
        per: Option<String>,
        note: Option<String>,
    },
    /// Put a service's firewall access rules in this order: allow and block rules are checked from the first. List every one of its rules.
    ReorderFirewallRules {
        service_id: String,
        ids: Vec<String>,
    },
    /// Remove a firewall access rule.
    RemoveFirewallRule { id: String },
    /// Disconnect an assistant connected over OAuth.
    RevokeOauthGrant { id: String },
    /// Start creating this installation's GitHub App (admins): returns the
    /// form to post to GitHub.
    GithubManifest {
        public_url: String,
        org: Option<String>,
    },
    /// Forget the GitHub App (and every team's installation of it).
    RemoveGithubApp {},
    /// Let people sign in with Google (admins): the OAuth client's ID and secret from Google Cloud, and where Pyo is reached (its redirect URI is {publicUrl}/api/auth/google/callback). A missing secret keeps the saved one.
    SaveGoogleSignIn {
        client_id: String,
        client_secret: Option<String>,
        public_url: String,
    },
    /// Turn off signing in with Google. Accounts made with it keep working with a password or another sign-in.
    RemoveGoogleSignIn {},
    /// The GitHub page where a team installs the GitHub App.
    GithubInstallUrl { team_id: String },
    /// Unlink a GitHub installation from a team.
    RemoveGithubInstallation { team_id: String, id: i64 },
    /// Connect GitLab (gitlab.com or your own) with an access token.
    /// Team owners and admins. Pyo checks the token first: it needs the
    /// `api` scope, and the Maintainer role on the projects to deploy. The
    /// token is sealed and never shown again. `warning` says what's missing,
    /// such as a token with no Maintainer role yet.
    AddGitConnection {
        /// A new id you choose: `gitc_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        /// "gitlab".
        provider: String,
        /// The GitLab address, like https://gitlab.example.com. https://gitlab.com when omitted.
        #[serde(default)]
        url: String,
        /// A group, project or personal access token.
        token: String,
        /// Where GitLab sends webhooks and where commit statuses link: this Pyo's address. Pyo's own setting when omitted.
        #[serde(default)]
        public_url: Option<String>,
    },
    /// Replace a Git connection's access token. Team owners and admins.
    ReplaceGitConnectionToken {
        id: String,
        token: String,
        /// This Pyo's address, for webhooks and links. Pyo's own setting when omitted.
        #[serde(default)]
        public_url: Option<String>,
    },
    /// Check what a Git connection's token can do now. `problems` says what's
    /// missing, and `working` whether it works at all. Team owners and admins.
    TestGitConnection { id: String },
    /// Disconnect a Git connection, and remove the webhooks Pyo made. Not
    /// while a service deploys from it. Team owners and admins.
    RemoveGitConnection { id: String },
    /// Create a deploy hook: a secret URL that deploys a service, or every service of a project.
    CreateDeployHook {
        /// A new id you choose: `hook_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        project_id: String,
        /// Only this service. Every service of the project when omitted.
        service_id: Option<String>,
        name: String,
    },
    /// Show a deploy hook's URL path (its secret token). Developers and up.
    RevealDeployHook { id: String },
    /// Remove a deploy hook. Its URL stops working.
    RemoveDeployHook { id: String },
    /// Change a member's role: "owner", "admin", "developer" or "viewer".
    UpdateMemberRole { id: String, role: String },
    /// Remove a member from a team, or revoke an invite.
    RemoveMember { id: String },
    /// Owners only: a one-time link for a member who lost their password, to choose a new one. It's emailed to them. Without email set up, it's returned to pass on, for an account in this team alone.
    ResetMemberSignIn { id: String },
    /// Create a project in a team.
    CreateProject {
        /// A new id you choose: `prj_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        name: String,
        /// The project's slug, used in service addresses: lowercase letters, digits and dashes, unique in the team.
        namespace: String,
        #[serde(default)]
        description: String,
    },
    /// Rename a project or change its description.
    UpdateProject {
        id: String,
        name: Option<String>,
        description: Option<String>,
    },
    /// Delete a project and its services. Its volumes are kept, detached, unless `deleteVolumes`.
    DeleteProject {
        id: String,
        /// Delete its volumes and their data too, for good. Admins only.
        #[serde(default)]
        delete_volumes: bool,
    },
    /// Remove a pull request's preview of a service now. The next push to the pull request brings it back.
    DeletePreview { id: String },
    /// Deploy a pull request's preview again from its head (a failed one tries again, a removed one comes back).
    RedeployPreview { id: String },
    /// Isolate a project's network: only its own services and the web server reach them.
    SetProjectIsolation { id: String, isolate: bool },
    /// Give the team a new data key and seal its stored secrets again with it.
    RotateDataKey { team_id: String },
    /// Create a service and deploy it.
    #[serde(rename = "createService")]
    CreateService {
        /// The service, as in the snapshot's services: id (`svc_…`), projectId, clusterId, name, source, ports, env and the rest.
        /// A template's service records where it came from in `source`: `templateVersion`, `appVersion`, `images` (each Compose service's image, `repository:tag@digest`, by name) and `fields` (the deploy form's values, with a secret one only as `{"secret": true, "set": …, "env": …}`). Saves keep them. Responses add `customized` when its image is no longer the template's.
        /// Its ports: `name`, `containerPort`, `protocol` ("HTTP", "TCP" or "UDP"), `exposure` ("internal", "http" for a website, "nodeport", or "loadbalancer" for a public TCP or UDP port) and `publicPort`. Each `containerPort` is listed once per protocol, and "HTTP" counts as TCP.
        /// A public TCP or UDP port goes through the gateway unless `proxy` is false. Then, for TCP only, it can have `ipFilter` (`{"mode": "allow" or "deny", "cidrs": [...]}`), `connectionLimit` (open connections on the port, from everyone together), `sendProxyProtocol` ("V1" or "V2", to the service) and `acceptProxyProtocol` (read the visitor's address from a header sent by a load balancer in front, while connections without one still work). Ports 22, 53, 80, 443 and a few others can't be public. Each public port belongs to one service on its cluster.
        /// Its `healthCheck`, which says when a replica is ready: `type` ("http" for a request to `path` on `port` answered with 2xx or 3xx, "tcp" for `port` accepting connections, "exec" to run `command`, or "none" so deploys don't wait for it), `initialDelaySeconds` (the start period: the check runs from the start, failures in this time don't count, and the replica is ready at the first pass) and `periodSeconds`. With `auto` ("default" or "static") Pyo picks it from what each build finds: a static site or single-page app gets an HTTP check of `/`. A check without `auto` is kept as it is.
        /// A Git `source` has `buildArgs` (`[{"key": …, "value": …}]`), used by its next build: Dockerfile build arguments, or Railpack settings such as `RAILPACK_BUILD_CMD`. They can end up in the image, so no secrets.
        /// Its `serveAs`, for a build Pyo detects as a static site: "static" (the default) serves the build's output as static files from the cluster's shared static server, "service" runs it as a service of its own. Takes effect with the next deploy.
        /// Its `domains`: `id`, `hostname`, `portName` (the HTTP port it routes to), `tlsMode`, `redirectHttps`, and its rules in Pyo Gateway. `redirects` (at most 15): `[{"path": "/old", "toHost": …, "toPath": "/new", "status": 301 or 302, "keepPath": true}]`, each sending requests under `path` to another hostname or path, query kept. A domain without a `portName` only redirects, with a redirect of "/" (like www.example.com to example.com). `headers`: `{"response": {"set": [{"name": …, "value": …}], "remove": [names]}, "request": {…}}`, at most 16 per list. Hop-by-hop headers, `Host`, `X-Forwarded-*`, `X-Real-Ip`, `X-Envoy-*`, `Cf-*` and `X-Pyo-*` can't be changed. `path` (like "/api") routes only that path of the hostname, and `stripPrefix` sends it to the service without the prefix: services of one team on one cluster can share a hostname by path, and the longest path wins. The first entry for a hostname holds it (its DNS record, certificate, tunnel, redirects and HTTPS settings). The others show `"primary": false` and follow it. Rules go live in place.
        /// Its `placement`, where it runs: `{"servers": [...], "tags": [...]}` runs it only on the servers named and on every server with one of the tags, tagged now or later. Absent or null: any server of its cluster. A service with a volume keeps its volume's server, and one with a GPU needs a GPU server. A change goes live without a deploy. The older `serverTags` is read as its tags. Its `outbound`, `{"server": "...", "backup": "..."}`: the server its outbound traffic leaves from (`setServiceOutbound`), which owners and admins change.
        #[schema(value_type = Object)]
        service: Value,
        /// A new id you choose for its first deployment: `dpl_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        deployment_id: String,
        /// Volumes to create with it.
        #[serde(default)]
        #[schema(value_type = Vec<Object>)]
        volumes: Vec<Value>,
        /// Databases to connect it to before its first deploy, as `connectDatabase` does: each `{"id": "mdb_…", "env": {"WORDPRESS_DB_HOST": "MYSQL_HOST", …}}` (`env` optional).
        #[serde(default)]
        #[schema(value_type = Vec<Object>)]
        databases: Vec<ServiceDatabase>,
        /// Go ahead with a very large replica change: without it, one that goes to 20 or more replicas and to more than 10 times what the service had, or more than twice what its servers have room for, is refused with 409 and `needsConfirm: true`. Ask the user before sending it.
        #[serde(default)]
        confirm: bool,
        /// A folder uploaded with `createSourceUpload`, for a service whose `source` is `{"type": "upload"}` (built from a folder with `pyo deploy`): its first deployment builds it.
        #[serde(default)]
        upload_id: Option<String>,
    },
    /// Save a service's configuration. With `deploymentId`, roll it out too. Changes to its `domains` go live without a deploy once it has been deployed. A variable sent back hidden (`•••`, as reads show it) keeps its saved value. `removeDomain` removes a domain without sending the whole service.
    #[serde(rename = "saveService")]
    SaveService {
        /// The whole service, as in the snapshot.
        /// Its ports: `name`, `containerPort`, `protocol` ("HTTP", "TCP" or "UDP"), `exposure` ("internal", "http" for a website, "nodeport", or "loadbalancer" for a public TCP or UDP port) and `publicPort`. Each `containerPort` is listed once per protocol, and "HTTP" counts as TCP.
        /// A public TCP or UDP port goes through the gateway unless `proxy` is false. Then, for TCP only, it can have `ipFilter` (`{"mode": "allow" or "deny", "cidrs": [...]}`), `connectionLimit` (open connections on the port, from everyone together), `sendProxyProtocol` ("V1" or "V2", to the service) and `acceptProxyProtocol` (read the visitor's address from a header sent by a load balancer in front, while connections without one still work). Ports 22, 53, 80, 443 and a few others can't be public. Each public port belongs to one service on its cluster.
        /// Its `healthCheck`, which says when a replica is ready: `type` ("http" for a request to `path` on `port` answered with 2xx or 3xx, "tcp" for `port` accepting connections, "exec" to run `command`, or "none" so deploys don't wait for it), `initialDelaySeconds` (the start period: the check runs from the start, failures in this time don't count, and the replica is ready at the first pass) and `periodSeconds`. With `auto` ("default" or "static") Pyo picks it from what each build finds: a static site or single-page app gets an HTTP check of `/`. A check without `auto` is kept as it is.
        /// A Git `source` has `buildArgs` (`[{"key": …, "value": …}]`), used by its next build: Dockerfile build arguments, or Railpack settings such as `RAILPACK_BUILD_CMD`. They can end up in the image, so no secrets.
        /// Its `serveAs`, for a build Pyo detects as a static site: "static" (the default) serves the build's output as static files from the cluster's shared static server, "service" runs it as a service of its own. Takes effect with the next deploy.
        /// Its `domains`: `id`, `hostname`, `portName` (the HTTP port it routes to), `tlsMode`, `redirectHttps`, and its rules in Pyo Gateway. `redirects` (at most 15): `[{"path": "/old", "toHost": …, "toPath": "/new", "status": 301 or 302, "keepPath": true}]`, each sending requests under `path` to another hostname or path, query kept. A domain without a `portName` only redirects, with a redirect of "/" (like www.example.com to example.com). `headers`: `{"response": {"set": [{"name": …, "value": …}], "remove": [names]}, "request": {…}}`, at most 16 per list. Hop-by-hop headers, `Host`, `X-Forwarded-*`, `X-Real-Ip`, `X-Envoy-*`, `Cf-*` and `X-Pyo-*` can't be changed. `path` (like "/api") routes only that path of the hostname, and `stripPrefix` sends it to the service without the prefix: services of one team on one cluster can share a hostname by path, and the longest path wins. The first entry for a hostname holds it (its DNS record, certificate, tunnel, redirects and HTTPS settings). The others show `"primary": false` and follow it. Rules go live in place.
        /// Its `placement`, where it runs: `{"servers": [...], "tags": [...]}` runs it only on the servers named and on every server with one of the tags, tagged now or later. Absent or null: any server of its cluster. A service with a volume keeps its volume's server, and one with a GPU needs a GPU server. A change goes live without a deploy. The older `serverTags` is read as its tags. Its `outbound`, `{"server": "...", "backup": "..."}`: the server its outbound traffic leaves from (`setServiceOutbound`), which owners and admins change.
        #[schema(value_type = Object)]
        service: Value,
        deployment_id: Option<String>,
        trigger: Option<String>,
        /// Go ahead with a very large replica change: without it, one that goes to 20 or more replicas and to more than 10 times what the service had, or more than twice what its servers have room for, is refused with 409 and `needsConfirm: true`. Ask the user before sending it.
        #[serde(default)]
        confirm: bool,
    },
    /// Delete a service and stop it everywhere. Its volumes are kept, detached, unless `deleteVolumes`.
    #[serde(rename = "deleteService")]
    DeleteService {
        id: String,
        /// Delete its volumes and their data too, for good, once the service is gone. Admins only.
        #[serde(default)]
        delete_volumes: bool,
    },
    /// Deploy a service, roll back to an earlier deployment, or retry a failed one.
    Deploy {
        service_id: String,
        /// A new id you choose: `dpl_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        deployment_id: String,
        /// What started it, shown in the history: "manual" (also for anything else), "redeploy", "rollback", "retry" or "config_change".
        trigger: String,
        /// The deployment to go back to.
        rollback_of: Option<String>,
        /// The failed deployment to try again.
        retry_of: Option<String>,
        /// A folder uploaded with `createSourceUpload` to build and deploy, instead of the service's source. For services built from Git or from a folder.
        #[serde(default)]
        upload_id: Option<String>,
        /// A tag (`v1.2.3`) or digest (`sha256:` and 64 hex characters) of the service's own image repository, to deploy and keep as its reference. The repository and registry stay as they are. For services that run an image, and not with `rollbackOf`, `retryOf` or `uploadId`. Deploy access is enough.
        #[serde(default)]
        reference: Option<String>,
    },
    /// Split a service's traffic: run a new version next to the current one and give it to a share of the visitors on its domains. They get it once it's ready. A visitor stays on one version by IP address. Both versions use the same variables and databases. While traffic is split the service itself can't be deployed, and a push or a deploy hook replaces the new version. Returns `deploymentId` (the new version's) and `newServiceId`. For services with a domain and no volumes, run from an image or built from Git.
    #[serde(rename = "startSplit")]
    StartSplit {
        service_id: String,
        /// How many of 100 visitors get the new version: 1 to 99.
        percent: i32,
        /// The commit to build, in full. The branch's latest without one. For services built from Git.
        #[serde(default)]
        commit: Option<String>,
        /// A tag or digest of the service's own image repository. The service's own without one. For services that run an image.
        #[serde(default)]
        reference: Option<String>,
    },
    /// Change how many visitors get a split's new version. Raising it moves nobody back to the current one.
    #[serde(rename = "setSplit")]
    SetSplit {
        service_id: String,
        /// How many of 100 visitors get the new version: 1 to 99.
        percent: i32,
    },
    /// Stop a split: everyone gets the current version again, and the new one is removed.
    #[serde(rename = "stopSplit")]
    StopSplit { service_id: String },
    /// Send everyone to a split's new version. The service is deployed with what the new version runs, then the split ends. Returns that `deploymentId`. If it fails, the split goes on.
    #[serde(rename = "finishSplit")]
    FinishSplit { service_id: String },
    /// Cancel a deployment that hasn't finished.
    Cancel { deployment_id: String },
    /// Restart a service's replicas one by one, with the same configuration.
    #[serde(rename = "restartService")]
    RestartService { id: String },
    /// Stop a service. Deploy it again to start it.
    #[serde(rename = "stopService")]
    StopService { id: String },
    /// Change a service's number of replicas without a new deployment: 1 or more, with no maximum. Replicas that don't fit on the servers wait until there's room, and the response's `warning` says so.
    #[serde(rename = "scaleService")]
    ScaleService {
        id: String,
        replicas: i32,
        /// Go ahead with a very large replica change: without it, one that goes to 20 or more replicas and to more than 10 times what the service had, or more than twice what its servers have room for, is refused with 409 and `needsConfirm: true`. Ask the user before sending it.
        #[serde(default)]
        confirm: bool,
    },
    /// Add a cron job to a service: a command it runs on a schedule, with its image and variables. With `id` it changes that one, and what's left out stays as it is, so `paused` alone pauses or resumes it.
    SaveCronJob {
        service_id: String,
        /// The cron job to change, from `listCronJobs`. Left out, a new one is added.
        id: Option<String>,
        /// Needed for a new one.
        name: Option<String>,
        /// Five fields, in UTC: minute, hour, day of month, month, day of week. Needed for a new one.
        schedule: Option<String>,
        /// What it runs, through `sh -c`, like npm run cleanup. Needed for a new one.
        command: Option<String>,
        /// Paused jobs don't run on their schedule. A new one isn't paused when left out.
        paused: Option<bool>,
    },
    /// Remove a cron job from a service.
    RemoveCronJob { service_id: String, id: String },
    /// Run a cron job now, outside its schedule. `listCronRuns` shows how it went.
    RunCronJob {
        service_id: String,
        /// The cron job's id. Left out for a service that is itself a cron job.
        id: Option<String>,
    },
    /// Turn autoscaling on or change it. Null turns it off.
    SetAutoscale {
        id: String,
        autoscale: Option<pyo_proto::Autoscale>,
        /// Go ahead with a very large replica change: without it, one that goes to 20 or more replicas and to more than 10 times what the service had, or more than twice what its servers have room for, is refused with 409 and `needsConfirm: true`. Ask the user before sending it.
        #[serde(default)]
        confirm: bool,
    },
    /// Add a persistent volume to a service, mounted at `mountPath` from its next deploy.
    AddVolume {
        /// A new id you choose: `vol_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        service_id: String,
        name: String,
        mount_path: String,
        size_gi: i64,
    },
    /// Detach a volume from its service: unmounted from the next deploy. The volume and its data stay, to attach again or delete.
    DetachVolume { id: String },
    /// Attach a detached volume to a service on its cluster, mounted at `mountPath` from the service's next deploy.
    /// A service of another project (or any project, for a volume whose project was deleted) gets the volume moved into its project first, data, id and backups kept: the volume shows `moving` until its cluster has moved it, then it's attached (or `moveError` says why not). A volume can't move to another cluster.
    /// A volume on a one-server storage class keeps its data on that server, so the service must be able to run there.
    AttachVolume {
        id: String,
        service_id: String,
        mount_path: String,
    },
    /// Restore a volume from one of its snapshots (see `listVolumeSnapshots`), replacing its data. Owners and admins.
    /// Its service stops while the restore runs and starts again afterwards, even when it fails. The snapshot is restored next to the data and swapped in only once complete, so a failed restore leaves the data as it was. The volume needs room for the snapshot while this runs.
    /// The volume shows `restore` while it runs, then `restoredAt`, or `restoreError` with why it failed.
    RestoreVolume {
        id: String,
        /// The snapshot's `id` (or its first 8 or more characters).
        snapshot_id: String,
    },
    /// Grow a volume to `sizeGi` GB (never shrink it). Owners and admins.
    /// Only on a storage class that can grow volumes (`allowVolumeExpansion`). A `local-path` volume has no size limit of its own, so there's nothing to grow. The volume shows `resizeTo` until its cluster reports the new size. Some storage classes finish when its service next starts.
    ResizeVolume { id: String, size_gi: i64 },
    /// Delete a detached volume and its data, for good. Admins only.
    /// The volume stays listed, being deleted, until its cluster confirms. Also deletes a volume Pyo has no record of, listed in its cluster's `strayVolumes`: pass that `volumeId` as `id`, with `clusterId`.
    DeleteVolume {
        id: String,
        /// Only for a volume from a cluster's `strayVolumes`.
        cluster_id: Option<String>,
    },
    /// Check a domain's DNS now.
    VerifyDomain {
        service_id: String,
        domain_id: String,
    },
    /// Show a secret environment variable's value. Admins only, and logged.
    RevealSecret { service_id: String, env_id: String },
    /// Add a cluster. The response has the command that connects its first server: `curl -fsSL <url>/server.sh | bash -s -- connect <token>`, which runs pyo-server with one token. On the machine Pyo itself runs on, it runs connect.sh from Pyo there.
    CreateCluster {
        /// A new id you choose: `cl_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        name: String,
        #[serde(default)]
        description: String,
        /// Where it is, "City, CC" or a region name.
        location: String,
        #[serde(default)]
        tags: Vec<String>,
        /// The machine Pyo itself runs on, connected with a command run there.
        #[serde(default)]
        this_machine: bool,
        /// Connect over the public internet instead of the tailnet: the agent reaches Pyo at this URL (where you use Pyo). Services Pyo builds can't run there (its registry is on the tailnet only).
        #[serde(default)]
        public_api_url: Option<String>,
    },
    /// Set the domain previews on a cluster use (`<service>-pr-<n>.<domain>`, a wildcard record pointing at the cluster), or null for nip.io. Admins only.
    SetClusterPreviewDomain { id: String, domain: Option<String> },
    /// Rename a cluster or change its description, location or tags.
    UpdateCluster {
        id: String,
        name: Option<String>,
        description: Option<String>,
        location: Option<String>,
        tags: Option<Vec<String>>,
    },
    /// Set a server's tags.
    SetServerTags {
        server_id: String,
        tags: Vec<String>,
    },
    /// On a GPU server: also run regular services, or keep it for GPU work. Null goes back to the default.
    SetServerRegularServices { server_id: String, on: Option<bool> },
    /// A new connect command for a cluster. The old one stops working.
    RotateAgentToken {
        id: String,
        #[serde(default)]
        this_machine: bool,
        /// As in `createCluster`: over the public internet, at this URL.
        #[serde(default)]
        public_api_url: Option<String>,
    },
    /// On a hosted Pyo: update a cluster's agent to Pyo's version now.
    UpdateClusterAgent { id: String },
    /// Discard a cluster that was added but never connected.
    DiscardClusterDraft { id: String },
    /// Remove a cluster from Pyo. Its servers keep running.
    RemoveCluster {
        id: String,
        /// For a cluster unreachable for 10 minutes, with services on it: Pyo forgets the cluster, its services, databases and volumes. Anything still running there is left alone.
        #[serde(default)]
        force: bool,
    },
    /// Whether new work may be placed on a server.
    SetServerSchedulable {
        server_id: String,
        schedulable: bool,
    },
    /// Put a server in maintenance (its services move elsewhere), or bring it back.
    SetServerMaintenance { server_id: String, on: bool },
    /// Take a server out of its cluster, moving its services off first. `force` removes it at once, for a machine that's gone.
    RemoveServer {
        server_id: String,
        #[serde(default)]
        force: bool,
    },
    /// Stop a server removal that's waiting or failed. The server takes work again.
    CancelServerRemoval { server_id: String },
    /// The command that joins a new server to a cluster: `curl -fsSL <url>/server.sh | bash -s -- join <token>`, which runs pyo-server with one token (valid for an hour).
    JoinServer {
        cluster_id: String,
        server_name: String,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// Set a server's region: a name ("US East", "Singapore, SG"), or "" to detect it again.
    SetServerLocation { server_id: String, location: String },
    /// Make a server at a cloud provider and join it to a cluster over your tailnet (team admins). Read the locations, server types and prices with getCloudOptions first. Its startup script holds only one-time keys: on its first boot it joins your tailnet, then fetches its join details from Pyo over the tailnet. Pyo labels it as this installation's and puts it behind a firewall that allows only the web (80 and 443) and Tailscale. Follow it in `cloudServers` of getState: creating, booting, joining, then ready. Without `confirm` it answers 409 with the monthly price. Confirm that with the user, then send it again with `confirm: true`.
    CreateCloudServer {
        /// A new id you choose: `cs_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        cluster_id: String,
        /// Its name in the cluster, on your tailnet and at the provider.
        name: String,
        /// "hetzner" (the default).
        #[serde(default)]
        provider: Option<String>,
        /// A location's `name` from getCloudOptions ("fsn1").
        location: String,
        /// A server type's `name` from getCloudOptions ("cx23").
        server_type: String,
        /// A build-only server: only Pyo's builder runs on it.
        #[serde(default)]
        builder: bool,
        /// Your OpenSSH public key, to sign in to it over your tailnet.
        #[serde(default)]
        ssh_key: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        confirm: bool,
    },
    /// Add a cluster whose first server Pyo makes at a cloud provider (team admins). pyo-server connects it there the way Add cluster's command does, over your tailnet. Without `confirm` it answers 409 with the monthly price. Confirm that with the user, then send it again with `confirm: true`.
    CreateCloudCluster {
        /// A new id you choose: `cl_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        /// The cluster's name. Its first server is named `<name>-1`.
        name: String,
        /// A new id you choose for its server: `cs_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        server_id: String,
        /// "hetzner" (the default).
        #[serde(default)]
        provider: Option<String>,
        location: String,
        server_type: String,
        #[serde(default)]
        ssh_key: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        confirm: bool,
    },
    /// Delete a server Pyo made at a cloud provider (team admins): its services move off it, it leaves the cluster and your tailnet, then it's deleted at the provider. Only servers with this installation's label are ever deleted there. A cluster's first server goes once the cluster is removed. Without `confirm` it answers 409 with the monthly cost that stops. Confirm that with the user, then send it again with `confirm: true`.
    DeleteCloudServer {
        /// The cloud server's id (`cs_…`), from `cloudServers` in getState.
        id: String,
        #[serde(default)]
        confirm: bool,
    },
    /// Change your name and time zone.
    UpdateProfile { name: String, timezone: String },
    /// Add a builder that builds images from Git on one of the team's servers (`kind` "cluster").
    CreateBuilder {
        id: String,
        team_id: String,
        name: String,
        /// "cluster".
        kind: String,
        cluster_id: Option<String>,
        /// The server it runs on.
        server: Option<String>,
    },
    /// Remove a builder.
    RemoveBuilder { id: String },
    /// A new token for a builder. The old one stops working.
    RotateBuilderToken { id: String },
    /// Set up the team's Tailscale (the team's admins) with an OAuth client with the scopes Devices › Core and Auth Keys (both with tag:pyo) and Services. One cluster of the team keeps it (the holder, picked by Pyo) and its agent checks it. Pyo never stores it. Every cluster of the team joins that tailnet, and Pyo gets names on it. `clusterId` instead of `teamId`: that cluster's team (older clients). Neither: the team of the cluster Pyo runs on.
    SaveTailscale {
        #[serde(default)]
        team_id: Option<String>,
        #[serde(default)]
        cluster_id: Option<String>,
        client_id: String,
        secret: Option<String>,
    },
    /// See what setting up the team's Tailscale with an API access token would change (the team's admins). Nothing changes yet. It runs on the cluster that keeps the team's Tailscale (`clusterId` in the answer). `clusterId` instead of `teamId`: that cluster's team (older clients).
    PlanTailscaleSetup {
        #[serde(default)]
        team_id: Option<String>,
        #[serde(default)]
        cluster_id: Option<String>,
        /// An API access token from the Tailscale console's Keys page. Passed to the holder's agent and never stored.
        #[schema(value_type = String)]
        token: crate::tailscale::Token,
    },
    /// Set up the team's Tailscale with an API access token (the team's admins): MagicDNS, HTTPS certificates, tag:pyo in the tailnet policy, and an OAuth client that one cluster of the team keeps. The agent deletes the token when it's done. Every cluster of the team joins that tailnet. `clusterId` instead of `teamId`: that cluster's team (older clients).
    SetUpTailscale {
        #[serde(default)]
        team_id: Option<String>,
        #[serde(default)]
        cluster_id: Option<String>,
        /// An API access token from the Tailscale console's Keys page. Passed to the holder's agent and never stored.
        #[schema(value_type = String)]
        token: crate::tailscale::Token,
        /// The `version` planTailscaleSetup returned. If the tailnet policy changed since, nothing changes and `reviewAgain` comes back.
        version: String,
    },
    /// Check the team's Tailscale OAuth client again, scope by scope. `clusterId` instead of `teamId`: the client that acts for that cluster (older clients).
    TestTailscale {
        #[serde(default)]
        team_id: Option<String>,
        #[serde(default)]
        cluster_id: Option<String>,
    },
    /// Disconnect the team's Tailscale: every cluster of the team leaves the tailnet in Pyo, Pyo's names there are deleted and the holder forgets the client. Servers stay on the tailnet. `clusterId` instead of `teamId`: that cluster's team, or a cluster on another tailnet alone (older clients).
    RemoveTailscale {
        #[serde(default)]
        team_id: Option<String>,
        #[serde(default)]
        cluster_id: Option<String>,
    },
    /// Move a single-server cluster on another tailnet to the team's (the team's admins). Pyo's names on the old tailnet are deleted and the cluster's own client is forgotten (delete it in that tailnet's console). Its tailnet domains move to the team's tailnet. Answers `commands`: for each server, the command to run on it (it leaves the old tailnet and joins the team's, with a key valid an hour). A cluster with more servers moves by hand (docs).
    MoveClusterToTailnet { cluster_id: String },
    /// Rename Pyo's own name on your tailnet: `kind` "dashboard" (pyo.<tailnet>.ts.net), "registry" or "sandboxes" (sandboxes' web pages, like the desktop).
    RenameTailscaleName { kind: String, name: String },
    /// Connect a team to Hetzner Cloud (team admins): a project API token with Read & Write, from the project's Security page. Pyo checks it by listing the locations, and keeps it encrypted. Servers join over your tailnet, so Tailscale comes first.
    SaveHetzner { team_id: String, token: String },
    /// List the locations the team's Hetzner token sees.
    TestHetzner { team_id: String },
    /// Forget the team's Hetzner token. Servers Pyo made there keep running.
    RemoveHetzner { team_id: String },
    /// Open or close Pyo's dashboard on the public IP (https://pyo.<public IP>.nip.io), admins only. Closing needs Pyo on your tailnet first.
    SetPublicDashboard { open: bool },
    /// Connect an external secret store, or change one. No credential keeps
    /// the saved one.
    SaveSecretStore {
        id: Option<String>,
        team_id: String,
        kind: String,
        name: String,
        addr: String,
        #[schema(value_type = Object)]
        options: Value,
        credential: Option<String>,
    },
    /// Disconnect a secret store.
    RemoveSecretStore { id: String },
    /// Send the team's alerts somewhere: `kind` "telegram" (a bot `token` and a `chatId`), "discord" or "slack" (the channel's `webhookUrl`), or "webhook" (your `webhookUrl`, and a `secret` to sign each request with). Pyo keeps it encrypted. Team owners and admins.
    AddAlertChannel {
        /// A new id you choose: `alc_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        /// "telegram", "discord", "slack" or "webhook".
        kind: String,
        name: String,
        /// What it gets: "deploy_failed", "server_offline" (and back online), "server_pressure" (low on disk space or memory, and fine again), "backup_failed" and "certificate" (expiring, or couldn't renew). All of them when omitted.
        #[serde(default)]
        events: Option<Vec<String>>,
        /// Discord's or Slack's webhook URL, or your own (https, or http to a private network address).
        #[serde(default)]
        webhook_url: Option<String>,
        /// The Telegram bot's token, from @BotFather.
        #[serde(default)]
        token: Option<String>,
        /// The Telegram chat: its id (negative for groups and channels) or a public channel's @name.
        #[serde(default)]
        chat_id: Option<String>,
        /// A webhook's signing secret: each request then has `X-Pyo-Signature`, HMAC-SHA256 of "<X-Pyo-Timestamp>.<body>" as "sha256=<hex>".
        #[serde(default)]
        secret: Option<String>,
    },
    /// Change an alert channel. What you leave out stays as it is. An empty `secret` stops signing. Team owners and admins.
    UpdateAlertChannel {
        id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        events: Option<Vec<String>>,
        #[serde(default)]
        webhook_url: Option<String>,
        #[serde(default)]
        token: Option<String>,
        #[serde(default)]
        chat_id: Option<String>,
        #[serde(default)]
        secret: Option<String>,
    },
    /// Send a test alert to a channel now. When it doesn't arrive, the error says why. Team owners and admins.
    TestAlertChannel { id: String },
    /// Remove an alert channel. Team owners and admins.
    RemoveAlertChannel { id: String },
    /// The key names at a path of a secret store, to check it before importing. Never values.
    CheckSecretImport { store_id: String, path: String },
    /// Save a login for a private registry, one per host. Pyo checks it with the registry first.
    SaveRegistryLogin {
        id: String,
        team_id: String,
        host: String,
        username: String,
        password: String,
    },
    /// Remove a registry login.
    RemoveRegistryLogin { id: String },
    /// Create a token to push (or only pull) the team's own images in Pyo registry, as `<host>/<team>/<project>/<service>:<tag>`. These are slugs, and `<host>` is the registry's name on the installation's tailnet (registry.<tailnet>.ts.net). A push needs that project and service to exist. It works over HTTPS from a device on the installation's tailnet. Team owners and admins. The token comes back only once, with the username, address and team path to log in and push with.
    CreateRegistryToken {
        /// A new id you choose: `rtk_` then 4 to 40 lowercase letters, digits, dashes or underscores.
        id: String,
        team_id: String,
        name: String,
        /// "push" (push and pull, the default) or "pull".
        #[serde(default)]
        scope: Option<String>,
        /// 30 or 90. Never expires when omitted.
        #[serde(default)]
        expires_in_days: Option<u32>,
    },
    /// Revoke a Pyo registry token. Team owners and admins.
    RevokeRegistryToken { id: String },
    /// Connect the team's Cloudflare account, or replace its token. The token needs Zone:Read and DNS:Edit on the zones Pyo may use, and for Cloudflare Tunnel also Cloudflare Tunnel:Edit and SSL and Certificates:Edit. Pyo lists its zones and their accounts, checks it can edit DNS in each (it makes and deletes a TXT record `_pyo-check.<zone>`), checks the tunnel permissions (it makes and deletes a tunnel `pyo-check-<installation id>-<hex>` once per account, and reads each zone's Origin CA certificates), then keeps it encrypted. It's never shown again. Each zone's `tunnel` says whether it can use Cloudflare Tunnel. Team owners and admins.
    ConnectCloudflare { team_id: String, token: String },
    /// Check the saved Cloudflare token again: the zones it covers now, whether each can use Cloudflare Tunnel, and what it's missing (`problems`). Team owners and admins.
    TestCloudflare { team_id: String },
    /// Forget the team's Cloudflare token. DNS records Pyo made stay in Cloudflare. Team owners and admins.
    RemoveCloudflare { team_id: String },
    /// Create a domain's DNS record in the team's Cloudflare account, when one of its connected zones covers the hostname: an A record to the cluster's public IP, with the comment "Made by Pyo (<installation id>)". Pyo never overwrites a record. When another A, AAAA or CNAME record has the name, `status` is "conflict" and `existing` lists them. Send it again with `replace` to delete those and create Pyo's (team owners and admins). `status` "exists" means it already points there. With `proxied`, Cloudflare proxies it once the domain's certificate is issued.
    CreateDnsRecord {
        service_id: String,
        domain_id: String,
        /// Proxied by Cloudflare. Off by default.
        #[serde(default)]
        proxied: bool,
        /// Replace the records in the way.
        #[serde(default)]
        replace: bool,
    },
    /// Delete the DNS record Pyo made for a domain in Cloudflare. Only a record Pyo made, still with its comment, is deleted. Refused while other paths of the hostname still use it. Remove the domain after this.
    DeleteDnsRecord {
        service_id: String,
        domain_id: String,
    },
    /// Remove a domain from a service. Traffic to it stops, in place, without a redeploy. A port no other domain uses stops being public. The DNS record Pyo made for it in Cloudflare is deleted too, unless `keepDnsRecord`. Only a record Pyo made, still with its comment, is deleted. For a domain through the Cloudflare Tunnel, `restoreRecords` puts back the records the tunnel replaced (team owners and admins).
    RemoveDomain {
        service_id: String,
        /// The domain's `id`, or its hostname.
        domain_id: String,
        /// Leave the DNS record Pyo made in Cloudflare.
        #[serde(default)]
        keep_dns_record: bool,
        /// Put back the records the tunnel replaced.
        #[serde(default)]
        restore_records: bool,
    },
    /// How a cluster takes web traffic: "public" (ports 80 and 443 on every server but build-only ones), "tailscale" (only from the tailnet, or only inside the cluster without Tailscale) or "tunnel" (through Cloudflare Tunnel, with no ports 80 and 443 open). For "tunnel", the team's Cloudflare token needs Cloudflare Tunnel:Edit and SSL and Certificates:Edit, and the cluster's install must be Pyo's (run its connect command first when it's older). Domains in zones of the tunnel's account move to the tunnel. Those with a DNS record Pyo didn't make wait for `setDomainTunnel` with `replace`. Pyo does the Cloudflare work in the background: the cluster's `tunnel` shows how it's going. Team owners and admins. Prefer setClusterPaths.
    SetClusterTraffic {
        cluster_id: String,
        mode: String,
        /// A zone of the token (its apex, like "example.com"): services get names under it, and `*.example.com` goes through the tunnel. Optional.
        #[serde(default)]
        default_domain: Option<String>,
        /// The Cloudflare account for the tunnel, when the token's zones are in more than one.
        #[serde(default)]
        account_id: Option<String>,
        /// Public TCP and UDP ports stay on the servers in tunnel mode (they don't go through the tunnel). On by default.
        #[serde(default)]
        ports_public: Option<bool>,
    },
    /// Serve a domain through the cluster's Cloudflare Tunnel (`on`), or move it back. Pyo adds the tunnel's route first, then points the name at the tunnel with a proxied CNAME, so both paths answer while it moves. When records Pyo didn't make have the name, the domain's `dnsRecord.status` turns "conflict" and `existing` lists them (at once, in the answer too, when Cloudflare can be asked). Send it again with `replace` to replace them (team owners and admins): Pyo keeps a copy. Moving back with `restore` puts that copy back (team owners and admins), or without one, points the name at the cluster's public IP. A name one level under the tunnel's default domain always goes through the tunnel, so moving it back is refused unless a record it replaced comes back. A new name one level under the default domain gets no record of its own when nothing else at Cloudflare answers for it: the default domain's wildcard record has it, and the answer is `status: "active"`. A name that's already only through the tunnel stays that way while its own record is made. After the record moves, both paths stay open until Cloudflare's edge sends the name through the tunnel. With `on` and `finish` (Finish now, team owners and admins), a domain whose record is on the tunnel goes only through the tunnel at once: the direct path closes, and visitors Cloudflare still sends the old way get 404.
    SetDomainTunnel {
        service_id: String,
        domain_id: String,
        on: bool,
        /// Replace the records in the way.
        #[serde(default)]
        replace: bool,
        /// With `on`: Finish now. Close the direct path without waiting for Cloudflare's edge.
        #[serde(default)]
        finish: bool,
        /// Moving back: put back the records the tunnel replaced. On by default.
        #[serde(default = "yes")]
        restore: bool,
    },
    /// Remove a cluster's Cloudflare Tunnel: its routes, the DNS records Pyo made (with `restoreRecords`, the ones they replaced come back), the connector in the cluster, its certificate and the tunnel itself. Pick Public ports or Tailscale only for the cluster first. Team owners and admins. Prefer setClusterPaths.
    RemoveClusterTunnel {
        cluster_id: String,
        #[serde(default = "yes")]
        restore_records: bool,
    },
    /// Turn a cluster's traffic paths on or off: public ports 80 and 443 (`public`), Cloudflare Tunnel (`tunnel`, with `defaultDomain` and `accountId` as for setClusterTraffic) and websites on the tailnet (`tailnet`: ts.net names and free domains on the servers' Tailscale addresses; the servers stay on the tailnet). Unset fields stay as they are. At least one path stays on. Each domain takes one path, and a domain whose path is off isn't served. When a path turned off still has domains, nothing changes: `status` is "confirm" and `domains` lists them, each with `outcome` "moves" or "stops". Send it again with `confirm` to go ahead. Turning public ports off with the tunnel on moves the domains in the tunnel's Cloudflare account to the tunnel first (`moveToTunnel`, on by default), and the ports close once every one of them is on it (`status` "moving"): its record has moved and Cloudflare has had time to serve it. Published TCP and UDP ports pause for a few seconds when public ports go on or off, as they move between Services. Turning the tunnel off with public ports on switches its domains back first, then removes the tunnel at Cloudflare. `dashboardDrops`: switching Tailnet drops open connections to Pyo's dashboard on the tailnet once (the cluster Pyo runs on, with ts.net names, until its connect command has run for this release). Team owners and admins.
    SetClusterPaths {
        cluster_id: String,
        #[serde(default)]
        public: Option<bool>,
        #[serde(default)]
        tunnel: Option<bool>,
        #[serde(default)]
        tailnet: Option<bool>,
        /// TCP and UDP ports on the servers while public ports are off.
        #[serde(default)]
        public_ports: Option<bool>,
        /// Read the visitor's address from a PROXY protocol header on ports 80 and 443. Saving drops open web connections once.
        #[serde(default)]
        proxy_protocol: Option<bool>,
        #[serde(default)]
        default_domain: Option<String>,
        #[serde(default)]
        account_id: Option<String>,
        #[serde(default)]
        move_to_tunnel: Option<bool>,
        /// With turning the tunnel off: put back the records its domains replaced. On by default.
        #[serde(default)]
        restore_records: Option<bool>,
        #[serde(default)]
        confirm: bool,
    },
    /// A cluster's gateway settings. Unset fields stay as they are. `http3`: HTTP/3 on UDP port 443 next to HTTPS. It needs public ports on and UDP port 443 free on the servers, and the servers' firewalls must let UDP 443 in. Turning it on or off drops open connections on each server's public ports once, one server at a time. `tlsMin`: "1.2" or "1.3". Changing it drops every open HTTPS connection once. `compression`: Zstd, Brotli and Gzip on services' HTTPS domains. `requestTimeout` (seconds, 1 to 3600, or 0 for no limit) and `idleTimeout` (how long a WebSocket or stream may stay quiet, 60 to 86400 seconds, at least the request timeout): the defaults for services without their own. Compression and the defaults change routes only, without dropping connections. `drops` in the answer says whether open connections drop once. Team owners and admins.
    SetClusterGateway {
        cluster_id: String,
        #[serde(default)]
        http3: Option<bool>,
        #[serde(default)]
        compression: Option<bool>,
        #[serde(default)]
        tls_min: Option<String>,
        #[serde(default)]
        request_timeout: Option<u32>,
        #[serde(default)]
        idle_timeout: Option<u32>,
    },
    /// Give the cluster's Cloudflare Tunnel a new token and a new certificate. The old token can't connect from then on. Its connectors still connected are cut once the new ones are, or after 5 minutes. Team owners and admins.
    RotateTunnelToken { cluster_id: String },
    /// Create a project and its services from a Docker Compose plan (from `POST /compose/preview`, edited if you like), and deploy them in order.
    ImportCompose {
        team_id: String,
        /// Where they run. The team's default cluster when omitted.
        cluster_id: Option<String>,
        /// Add them to this project instead of creating one.
        #[serde(default)]
        project_id: Option<String>,
        plan: crate::compose::ComposePlan,
    },
    /// Bring a project in line with a Docker Compose file: `file` from `POST /compose/sync-plan`, which shows what this does. Only what the file says differently changes, so settings changed in Pyo that the file doesn't mention stay, and a secret's value is never changed. An image's tag or digest follows the file only when the file changed it since the last sync, so one a deploy set stays. Services whose settings change are deployed. What can't change in place (a volume that would move, another kind of source) is left as it is.
    /// A service no longer in the file stays, unless `prune`.
    SyncCompose {
        project_id: String,
        /// Where services new in the file run. Where the project's services run when omitted.
        #[serde(default)]
        cluster_id: Option<String>,
        plan: crate::compose::ComposePlan,
        /// Delete the services made from this file that are no longer in it. Their volumes are kept, detached.
        #[serde(default)]
        prune: bool,
        /// Go ahead with a very large replica change: without it, one that goes to 20 or more replicas and to more than 10 times what the service had, or more than twice what its servers have room for, is refused with 409 and `needsConfirm: true`. Ask the user before sending it.
        #[serde(default)]
        confirm: bool,
    },
}

/// Make a change
///
/// Every change goes through here: one operation per request, named by
/// `op`, with its fields. Ids of new things are chosen by you (the kind's
/// prefix and `_`, then 4 to 40 lowercase letters, digits, dashes or
/// underscores), so a retried request can't create something twice. Each
/// operation says which API key access it needs. Operations on your account
/// and on this installation aren't open to API keys and aren't listed.
#[utoipa::path(post, path = "/ops", operation_id = "runOp", tag = "Operations",
    request_body(content = Op, description = "The operation: `op` and its fields."),
    responses(
        (status = 200, description = "Done. Always `ok: true`, and operations that make something return it, such as a new API key or a join command. A `warning` comes with a change that went through but won't fully take effect yet, such as more replicas than the servers have room for.", body = Object),
        (status = 400, description = "Not a known operation, a missing field, or a value Pyo can't accept.", body = ErrorBody),
        (status = 403, description = "Your role in the team, or the API key's access, doesn't allow it.", body = ErrorBody),
        (status = 404, description = "The team or the thing it names doesn't exist, or isn't yours to see.", body = ErrorBody),
        (status = 409, description = "It conflicts with what's there, such as a name already taken.", body = ErrorBody),
        (status = 502, description = "An outside service it needed (a secret store, a registry) refused or failed.", body = ErrorBody),
        (status = 503, description = "This installation isn't set up to store the secret it would save.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("varies"))))]
async fn run(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    Json(op): Json<Value>,
) -> ApiResult<Json<Value>> {
    Ok(Json(run_json(&s, &user, op).await?))
}

/// Run an operation as `user` from anywhere else (MCP tools): `op` is the
/// same JSON the dashboard sends, e.g. {"op": "scaleService", "id": …}.
pub async fn run_json(s: &AppState, user: &User, op: Value) -> ApiResult<Value> {
    crate::masked::no_hidden_credentials(&op)?;
    let op: Op =
        serde_json::from_value(op).map_err(|e| ApiError::bad_request(op_error(&e.to_string())))?;
    run_op(s, user, op).await
}

/// A request that isn't an operation, in one plain sentence: serde's own
/// text lists every operation there is, or names Rust types.
fn op_error(e: &str) -> String {
    let quoted = |s: &str| s.split('`').nth(1).unwrap_or("").to_owned();
    if let Some(rest) = e.strip_prefix("unknown variant ") {
        return format!("There's no operation named {}.", quoted(rest));
    }
    if e == "missing field `op`" {
        return "Name the operation in \"op\".".into();
    }
    if let Some(rest) = e.strip_prefix("missing field ") {
        return format!("The operation needs the field {}.", quoted(rest));
    }
    if let Some(rest) = e.strip_prefix("unknown field ") {
        return format!("The operation has no field {}.", quoted(rest));
    }
    // Replicas and other counts are kept in 32 bits.
    if e.contains("expected i32") || e.contains("expected u32") {
        return "A number is too large or not a whole number. Counts like replicas go up to 2147483647.".into();
    }
    if e.starts_with("invalid type") || e.starts_with("invalid value") {
        let expected = e.rsplit("expected ").next().unwrap_or("");
        let kind = if expected.contains("string") {
            "text"
        } else if expected.contains("bool") {
            "true or false"
        } else if [
            "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "f32", "f64", "integer", "number",
        ]
        .iter()
        .any(|n| expected.contains(n))
        {
            "a number"
        } else if expected.contains("sequence") {
            "a list"
        } else if expected.contains("map") || expected.contains("struct") {
            "an object"
        } else {
            ""
        };
        return if kind.is_empty() {
            "A field has a value Pyo can't accept.".into()
        } else {
            format!("A field has the wrong kind of value. Pyo expected {kind}.")
        };
    }
    "Pyo can't read this operation. Check its fields.".into()
}

/// A backup bucket that failed its probe: the whole chain goes to the log,
/// the user gets the outer reason ("couldn't write to the bucket"), or that
/// reason alone when it's a whole sentence already.
fn bucket_refused(e: anyhow::Error) -> ApiError {
    tracing::warn!(error = %format!("{e:#}"), "backup bucket probe failed");
    let reason = e.to_string();
    if reason.starts_with(|c: char| c.is_uppercase()) {
        return ApiError::bad_request(reason);
    }
    ApiError::bad_request(format!(
        "Couldn't use that bucket: {reason}. Check the endpoint, bucket and keys."
    ))
}

tokio::task_local! {
    /// What an operation counts against rate limits once its transaction
    /// is over (ratelimit.rs), so the count takes no other connection
    /// while it's open: (limit, key, counted only when it succeeded).
    static COUNT_AFTER: std::sync::Mutex<Vec<(crate::ratelimit::Limit, String, bool)>>;
}

/// Refuses with 429 when `key` used up `limit`, and counts this operation
/// against it once it's done. Outside an operation it does nothing.
async fn op_limit(
    tx: &mut sqlx::PgConnection,
    limit: crate::ratelimit::Limit,
    key: &str,
    only_success: bool,
) -> ApiResult<()> {
    let Ok(()) = COUNT_AFTER.try_with(|_| ()) else {
        return Ok(());
    };
    if let Some(retry) = crate::ratelimit::used_up(tx, &limit, key).await? {
        return Err(crate::ratelimit::too_many_for(&limit, retry));
    }
    let _ = COUNT_AFTER.try_with(|c| {
        let mut c = c.lock().unwrap_or_else(|e| e.into_inner());
        if !c.iter().any(|(l, k, _)| l.scope == limit.scope && k == key) {
            c.push((limit, key.to_owned(), only_success));
        }
    });
    Ok(())
}

async fn run_op(s: &AppState, user: &User, op: Op) -> ApiResult<Value> {
    key_allows(user, &op)?;
    crate::ratelimit::take(&s.db, &[(crate::ratelimit::OPS_USER, &user.id)]).await?;
    let counts = std::sync::Mutex::new(vec![]);
    let (out, counts) = COUNT_AFTER
        .scope(counts, async {
            let out = run_op_counted(s, user, op).await;
            let counts = COUNT_AFTER
                .try_with(|c| std::mem::take(&mut *c.lock().unwrap_or_else(|e| e.into_inner())))
                .unwrap_or_default();
            (out, counts)
        })
        .await;
    for (limit, key, only_success) in counts {
        if out.is_ok() || !only_success {
            crate::ratelimit::take_after(&s.db, &limit, &key).await;
        }
    }
    out
}

async fn run_op_counted(s: &AppState, user: &User, op: Op) -> ApiResult<Value> {
    let s = s.clone();
    // Long calls to outside services hold no transaction open.
    if matches!(
        op,
        Op::PlanTailscaleSetup { .. }
            | Op::SetUpTailscale { .. }
            | Op::SaveTailscale { .. }
            | Op::TestTailscale { .. }
            | Op::RemoveTailscale { .. }
            | Op::MoveClusterToTailnet { .. }
            | Op::RenameTailscaleName { .. }
            | Op::TestAlertChannel { .. }
    ) {
        return outside_tx(&s, user, op).await;
    }
    let mut tx = s.db.begin().await?;
    // Row security: the user's teams only (rls.rs). The installation's own
    // settings are its admin's, across every team.
    if !(user.is_admin && installation_wide(&op)) {
        crate::rls::scope(&mut tx, user).await?;
    }
    // Clusters whose agent should look for new work after this commits.
    let mut wake: Vec<String> = vec![];
    let out = apply(&s, &mut tx, user, op, &mut wake).await?;
    tx.commit().await?;
    for c in wake {
        s.wake(&c).await;
    }
    // A new deployment may have queued a build.
    s.wake("builders:*").await;
    Ok(out)
}

/// Operations on the installation itself rather than on a team: they go
/// across every team (an update reaches every cluster), so they run outside
/// row security, for its admin only. Sandbox limits are here for the
/// installation's admin, who sets any team's. A team's own owners and admins
/// set them inside row security.
fn installation_wide(op: &Op) -> bool {
    matches!(
        op,
        Op::SaveBackupSettings { .. }
            | Op::RemoveBackupSettings {}
            | Op::RunBackup {}
            | Op::SaveEmailSettings { .. }
            | Op::RemoveEmailSettings {}
            | Op::SendTestEmail {}
            | Op::SaveObservabilitySettings { .. }
            | Op::SaveRetentionSettings { .. }
            | Op::SaveSecuritySettings { .. }
            | Op::SaveAdminSignIn { .. }
            | Op::SaveUpdateSettings { .. }
            | Op::SetSandboxLimits { .. }
            | Op::CheckForUpdates {}
            | Op::StartUpdate { .. }
            | Op::GithubManifest { .. }
            | Op::RemoveGithubApp {}
            | Op::SaveGoogleSignIn { .. }
            | Op::RemoveGoogleSignIn {}
            | Op::SetPublicDashboard { .. }
    )
}

/// What a Tailscale op is for, and that the user may change it there: a
/// team's, for its admins (and the installation's admins too when it holds
/// the cluster Pyo runs on). `clusterId` (older clients): that cluster.
/// Neither: the team of the cluster Pyo runs on, for the installation's
/// admins. With the team, for the activity log.
async fn tailscale_scope(
    s: &AppState,
    user: &User,
    team_id: Option<String>,
    cluster_id: Option<String>,
) -> ApiResult<(crate::tailscale::Scope, String)> {
    use crate::tailscale::Scope;
    if let Some(c) = cluster_id.filter(|_| team_id.is_none()) {
        crate::tailscale::require_cluster_admin(s, user, &c).await?;
        let team: String = sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
            .bind(&c)
            .fetch_one(&s.db)
            .await?;
        return Ok((Scope::Cluster(c), team));
    }
    let team = match team_id {
        Some(t) => {
            let mut tx = s.db.begin().await?;
            crate::rls::scope(&mut tx, user).await?;
            require_role(&mut tx, user, &t, Role::Admin).await?;
            let id: String =
                sqlx::query_scalar("SELECT id FROM pyo.teams WHERE id = $1 OR slug = $1")
                    .bind(&t)
                    .fetch_one(&mut *tx)
                    .await?;
            tx.commit().await?;
            id
        }
        None => {
            require_admin(user)?;
            let host = crate::tailscale::host_cluster(&s.db)
                .await?
                .ok_or_else(|| ApiError::bad_request("Pick the team to set Tailscale up for."))?;
            sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
                .bind(&host)
                .fetch_one(&s.db)
                .await?
        }
    };
    // Pyo's own names live on the tailnet of the team that holds Pyo's cluster.
    let holds_host: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pyo.clusters WHERE team_id = $1 AND same_cluster)",
    )
    .bind(&team)
    .fetch_one(&s.db)
    .await?;
    if holds_host {
        require_admin(user)?;
    }
    Ok((Scope::Team(team.clone()), team))
}

/// Logs a Tailscale change on the team.
async fn log_tailscale(s: &AppState, user: &User, team: &str, title: &str) -> ApiResult<()> {
    let mut tx = s.db.begin().await?;
    log_activity(
        &mut tx,
        team,
        &user.name,
        "settings.changed",
        "info",
        title,
        json!({ "kind": "integration", "id": "tailscale", "label": "Tailscale" }),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Operations made of many calls to an outside API run here, before any
/// transaction: they read through the pool, make their calls, and write
/// what happened in a short transaction of their own. Every other op goes
/// through [`apply`].
async fn outside_tx(s: &AppState, user: &User, op: Op) -> ApiResult<Value> {
    match op {
        Op::TestAlertChannel { id } => {
            let mut tx = s.db.begin().await?;
            crate::rls::scope(&mut tx, user).await?;
            let team_id = team_of(&mut tx, "alert_channels", &id).await?;
            require_role(&mut tx, user, &team_id, Role::Admin).await?;
            tx.commit().await?;
            crate::alerts::test(s, &id).await?;
            Ok(json!({ "ok": true }))
        }
        Op::PlanTailscaleSetup {
            team_id,
            cluster_id,
            token,
        } => {
            let (scope, _) = tailscale_scope(s, user, team_id, cluster_id).await?;
            crate::tailscale::plan(s, &scope, token.into_inner()).await
        }
        Op::SetUpTailscale {
            team_id,
            cluster_id,
            token,
            version,
        } => {
            let (scope, team) = tailscale_scope(s, user, team_id, cluster_id).await?;
            let out = crate::tailscale::set_up(s, &scope, token.into_inner(), &version).await?;
            if out["changed"].as_array().is_some_and(|a| !a.is_empty()) {
                log_tailscale(s, user, &team, "Set up Tailscale with an access token").await?;
            }
            Ok(out)
        }
        Op::SaveTailscale {
            team_id,
            cluster_id,
            client_id,
            secret,
        } => {
            let (scope, team) = tailscale_scope(s, user, team_id, cluster_id).await?;
            let out =
                crate::tailscale::save_client(s, &scope, &client_id, secret.as_deref()).await?;
            log_tailscale(s, user, &team, "Connected Tailscale").await?;
            Ok(out)
        }
        Op::TestTailscale {
            team_id,
            cluster_id,
        } => {
            let (scope, _) = tailscale_scope(s, user, team_id, cluster_id).await?;
            crate::tailscale::test_saved(s, &scope).await
        }
        Op::RemoveTailscale {
            team_id,
            cluster_id,
        } => {
            let (scope, team) = tailscale_scope(s, user, team_id, cluster_id).await?;
            crate::tailscale::remove(s, &scope).await?;
            log_tailscale(s, user, &team, "Disconnected Tailscale").await?;
            Ok(json!({ "ok": true }))
        }
        Op::MoveClusterToTailnet { cluster_id } => {
            crate::tailscale::require_cluster_admin(s, user, &cluster_id).await?;
            let out = crate::tailscale::move_cluster(s, &cluster_id).await?;
            let mut tx = s.db.begin().await?;
            let (team, name): (String, String) =
                sqlx::query_as("SELECT team_id, name FROM pyo.clusters WHERE id = $1")
                    .bind(&cluster_id)
                    .fetch_one(&mut *tx)
                    .await?;
            log_activity(
                &mut tx,
                &team,
                &user.name,
                "settings.changed",
                "info",
                &format!("Moved {name} to your tailnet"),
                json!({ "kind": "cluster", "id": cluster_id, "label": name }),
                json!({}),
            )
            .await?;
            tx.commit().await?;
            Ok(out)
        }
        Op::RenameTailscaleName { kind, name } => {
            require_admin(user)?;
            crate::tailscale::rename(s, &kind, &name).await?;
            let mut tx = s.db.begin().await?;
            let what = match kind.as_str() {
                "registry" => "registry",
                "sandboxes" => "sandboxes' pages",
                _ => "dashboard",
            };
            log_setting(
                &mut tx,
                user,
                "tailscale",
                &format!(
                    "Renamed the {what} on the tailnet to {}",
                    name.trim().to_ascii_lowercase()
                ),
            )
            .await?;
            tx.commit().await?;
            Ok(json!({ "ok": true }))
        }
        _ => Err(anyhow::anyhow!("this operation runs in a transaction").into()),
    }
}

/// The least API key access an operation needs, or None when keys can't run
/// it at all: the account and the installation stay with the dashboard, so a
/// key can't make itself a broader key. The API reference shows this per
/// operation.
pub(crate) fn key_access_for(op: &Op) -> Option<KeyAccess> {
    if matches!(
        op,
        Op::CreateApiToken { .. }
            | Op::RevokeApiToken { .. }
            | Op::RevokeOauthGrant { .. }
            | Op::UpdateProfile { .. }
            | Op::SaveEmailSettings { .. }
            | Op::SaveBackupSettings { .. }
            | Op::RemoveBackupSettings {}
            | Op::RunBackup {}
            | Op::SaveObservabilitySettings { .. }
            | Op::SaveRetentionSettings { .. }
            | Op::SaveSecuritySettings { .. }
            | Op::SaveAdminSignIn { .. }
            | Op::SetTeamSecurity { .. }
            | Op::SaveUpdateSettings { .. }
            | Op::SetSandboxLimits { .. }
            | Op::CheckForUpdates {}
            | Op::StartUpdate { .. }
            | Op::RemoveEmailSettings {}
            | Op::SendTestEmail {}
            | Op::GithubManifest { .. }
            | Op::RemoveGithubApp {}
            | Op::SaveGoogleSignIn { .. }
            | Op::RemoveGoogleSignIn {}
            | Op::SaveTailscale { .. }
            | Op::PlanTailscaleSetup { .. }
            | Op::SetUpTailscale { .. }
            | Op::TestTailscale { .. }
            | Op::RemoveTailscale { .. }
            | Op::MoveClusterToTailnet { .. }
            | Op::RenameTailscaleName { .. }
            | Op::SetPublicDashboard { .. }
            | Op::CreateOriginPullCertificate { .. }
            | Op::RemoveOriginPullCertificate { .. }
            | Op::SetClusterOriginPull { .. }
            | Op::SetClusterTrafficMode { .. }
            | Op::SaveSecretStore { .. }
            | Op::RemoveSecretStore { .. }
            // They take a GitLab token: the dashboard only.
            | Op::AddGitConnection { .. }
            | Op::ReplaceGitConnectionToken { .. }
    ) {
        return None;
    }
    let deploy_op = matches!(
        op,
        Op::Deploy { .. }
            | Op::Cancel { .. }
            | Op::RedeployPreview { .. }
            | Op::StartSplit { .. }
            | Op::SetSplit { .. }
            | Op::StopSplit { .. }
            | Op::FinishSplit { .. }
            | Op::RestartService { .. }
            | Op::StopService { .. }
            | Op::SetAutoscale { .. }
            | Op::RunCronJob { .. }
            | Op::ScaleService { .. }
    );
    Some(if deploy_op {
        KeyAccess::Deploy
    } else {
        KeyAccess::Full
    })
}

/// Where an operation is listed in the API reference, and the prefix of the
/// ids its `id` field takes (for the examples there). A new operation must
/// be placed here.
pub(crate) fn op_doc(op: &Op) -> (&'static str, &'static str) {
    match op {
        Op::CreateTeam { .. }
        | Op::UpdateTeam { .. }
        | Op::DeleteTeam { .. }
        | Op::SetTeamSecurity { .. }
        | Op::SetTeamObservability { .. } => ("Teams", "team"),
        Op::InviteMember { .. }
        | Op::ResendInvite { .. }
        | Op::UpdateMemberRole { .. }
        | Op::RemoveMember { .. }
        | Op::ResetMemberSignIn { .. } => ("Teams", "mem"),
        Op::RotateDataKey { .. } => ("Teams", "team"),
        Op::CreateProject { .. }
        | Op::UpdateProject { .. }
        | Op::DeleteProject { .. }
        | Op::SetProjectIsolation { .. }
        | Op::ImportCompose { .. }
        | Op::SyncCompose { .. } => ("Projects", "prj"),
        Op::CreateService { .. }
        | Op::SaveService { .. }
        | Op::DeleteService { .. }
        | Op::RestartService { .. }
        | Op::StopService { .. }
        | Op::ScaleService { .. }
        | Op::SetAutoscale { .. }
        | Op::SetServiceOutbound { .. }
        | Op::RevealSecret { .. } => ("Services", "svc"),
        Op::Deploy { .. } | Op::Cancel { .. } => ("Deployments", "dpl"),
        Op::DeletePreview { .. } | Op::RedeployPreview { .. } => ("Deployments", "pvw"),
        Op::StartSplit { .. }
        | Op::SetSplit { .. }
        | Op::StopSplit { .. }
        | Op::FinishSplit { .. } => ("Deployments", "svc"),
        Op::CreateDeployHook { .. } | Op::RevealDeployHook { .. } | Op::RemoveDeployHook { .. } => {
            ("Deployments", "hook")
        }
        Op::SaveCronJob { .. } | Op::RemoveCronJob { .. } | Op::RunCronJob { .. } => {
            ("Cron jobs", "crn")
        }
        Op::VerifyDomain { .. }
        | Op::CreateDnsRecord { .. }
        | Op::DeleteDnsRecord { .. }
        | Op::RemoveDomain { .. }
        | Op::SetDomainTunnel { .. } => ("Domains", "dom"),
        Op::UploadCertificate { .. }
        | Op::ReplaceCertificate { .. }
        | Op::RemoveCertificate { .. } => ("Domains", "crt"),
        Op::CreateOriginPullCertificate { .. }
        | Op::RemoveOriginPullCertificate { .. }
        | Op::SetClusterOriginPull { .. } => ("Domains", "crt"),
        Op::AddVolume { .. }
        | Op::DetachVolume { .. }
        | Op::AttachVolume { .. }
        | Op::DeleteVolume { .. }
        | Op::RestoreVolume { .. }
        | Op::ResizeVolume { .. } => ("Volumes", "vol"),
        Op::UpdateDatabaseBackup { .. }
        | Op::DeleteDatabaseBackup { .. }
        | Op::RunDatabaseBackup { .. } => ("Databases", "db"),
        Op::CreateDatabase { .. }
        | Op::UpdateDatabase { .. }
        | Op::SetDatabaseExtensions { .. }
        | Op::RetryDatabaseSetup { .. }
        | Op::RestartDatabase { .. }
        | Op::MoveDatabase { .. }
        | Op::DeleteDatabase { .. }
        | Op::ConnectDatabase { .. }
        | Op::DisconnectDatabase { .. }
        | Op::RevealDatabasePassword { .. }
        | Op::SetDatabaseBackups { .. }
        | Op::RestoreDatabase { .. } => ("Databases", "mdb"),
        Op::SaveTeamBackupSettings { .. }
        | Op::RemoveTeamBackupSettings { .. }
        | Op::SetTeamBackupSelection { .. }
        | Op::RunTeamBackup { .. }
        | Op::RevealBackupPassword { .. } => ("Backups", "team"),
        Op::CreateCluster { .. }
        | Op::UpdateCluster { .. }
        | Op::SetClusterPreviewDomain { .. }
        | Op::RotateAgentToken { .. }
        | Op::UpdateClusterAgent { .. }
        | Op::DiscardClusterDraft { .. }
        | Op::RemoveCluster { .. }
        | Op::SetClusterTrafficMode { .. }
        | Op::SetClusterWebProxyProtocol { .. }
        | Op::SetClusterPublicTraffic { .. }
        | Op::SetClusterTraffic { .. }
        | Op::RemoveClusterTunnel { .. }
        | Op::SetClusterPaths { .. }
        | Op::SetClusterGateway { .. }
        | Op::RotateTunnelToken { .. }
        | Op::SetClusterFreeDomainAddress { .. } => ("Clusters", "cl"),
        Op::AddFirewallRule { .. }
        | Op::UpdateFirewallRule { .. }
        | Op::ReorderFirewallRules { .. }
        | Op::RemoveFirewallRule { .. } => ("Firewall", "fwr"),
        Op::SetServiceWaf { .. } | Op::SetServiceBehindCdn { .. } => ("Firewall", "svc"),
        Op::AddWafRule { .. }
        | Op::UpdateWafRule { .. }
        | Op::ReorderWafRules { .. }
        | Op::RemoveWafRule { .. } => ("Firewall", "wfr"),
        Op::JoinServer { .. }
        | Op::SetServerTags { .. }
        | Op::SetServerRegularServices { .. }
        | Op::SetServerSchedulable { .. }
        | Op::SetServerMaintenance { .. }
        | Op::RemoveServer { .. }
        | Op::CancelServerRemoval { .. }
        | Op::SetServerLocation { .. } => ("Servers", "srv"),
        Op::CreateCloudServer { .. } | Op::DeleteCloudServer { .. } => ("Servers", "cs"),
        Op::CreateCloudCluster { .. } => ("Clusters", "cl"),
        Op::SaveHetzner { .. } | Op::TestHetzner { .. } | Op::RemoveHetzner { .. } => {
            ("Integrations", "team")
        }
        Op::CreateBuilder { .. } | Op::RemoveBuilder { .. } | Op::RotateBuilderToken { .. } => {
            ("Builders", "bld")
        }
        Op::SaveRegistryLogin { .. } | Op::RemoveRegistryLogin { .. } => ("Images", "rgl"),
        Op::CreateRegistryToken { .. } | Op::RevokeRegistryToken { .. } => ("Images", "rtk"),
        Op::GithubInstallUrl { .. }
        | Op::RemoveGithubInstallation { .. }
        | Op::GithubManifest { .. }
        | Op::RemoveGithubApp {} => ("GitHub", "team"),
        Op::AddGitConnection { .. }
        | Op::ReplaceGitConnectionToken { .. }
        | Op::TestGitConnection { .. }
        | Op::RemoveGitConnection { .. } => ("Git providers", "gitc"),
        Op::SaveTailscale { .. }
        | Op::PlanTailscaleSetup { .. }
        | Op::SetUpTailscale { .. }
        | Op::TestTailscale { .. }
        | Op::RemoveTailscale { .. }
        | Op::MoveClusterToTailnet { .. }
        | Op::RenameTailscaleName { .. } => ("Integrations", ""),
        Op::SetPublicDashboard { .. } => ("Settings", ""),
        Op::ConnectCloudflare { .. }
        | Op::TestCloudflare { .. }
        | Op::RemoveCloudflare { .. }
        | Op::CheckSecretImport { .. }
        | Op::SaveSecretStore { .. }
        | Op::RemoveSecretStore { .. } => ("Integrations", "sst"),
        // Not for API keys, so not in the reference.
        Op::CreateApiToken { .. }
        | Op::RevokeApiToken { .. }
        | Op::RevokeOauthGrant { .. }
        | Op::UpdateProfile { .. } => ("Account", "tok"),
        Op::SaveBackupSettings { .. }
        | Op::RemoveBackupSettings {}
        | Op::RunBackup {}
        | Op::SaveEmailSettings { .. }
        | Op::RemoveEmailSettings {}
        | Op::SendTestEmail {}
        | Op::SaveObservabilitySettings { .. }
        | Op::SaveRetentionSettings { .. }
        | Op::SaveSecuritySettings { .. }
        | Op::SaveAdminSignIn { .. }
        | Op::SaveGoogleSignIn { .. }
        | Op::RemoveGoogleSignIn {}
        | Op::SaveUpdateSettings { .. }
        | Op::SetSandboxLimits { .. }
        | Op::CheckForUpdates {}
        | Op::StartUpdate { .. } => ("Settings", ""),
        Op::SetObservability { .. } => ("Observability", ""),
        Op::AddAlertChannel { .. }
        | Op::UpdateAlertChannel { .. }
        | Op::TestAlertChannel { .. }
        | Op::RemoveAlertChannel { .. } => ("Alerts", "alc"),
    }
}

/// What an API key may change; the team and role checks still apply on top.
fn key_allows(user: &User, op: &Op) -> ApiResult<()> {
    let Some(k) = &user.key else { return Ok(()) };
    let Some(need) = key_access_for(op) else {
        return Err(ApiError::forbidden(
            "API keys can't manage your account or this installation. Use the dashboard.",
        ));
    };
    match k.access {
        KeyAccess::Read => Err(ApiError::forbidden("This API key can only read.")),
        KeyAccess::Deploy if !k.access.allows(need) => Err(ApiError::forbidden(
            "This API key can only deploy, roll back, restart, stop and scale services.",
        )),
        KeyAccess::Sandboxes if !k.access.allows(need) => {
            Err(ApiError::forbidden("This API key can only use sandboxes."))
        }
        // A new team would be outside the key's teams.
        KeyAccess::Full if k.teams.is_some() && matches!(op, Op::CreateTeam { .. }) => Err(
            ApiError::forbidden("This API key is limited to specific teams, so it can't create teams."),
        ),
        _ => Ok(()),
    }
}

/// Another operation, run inside this one's transaction with its own
/// checks (a Compose sync saves, creates and deletes services this way).
pub(crate) fn nested<'a, 'c>(
    s: &'a AppState,
    tx: &'a mut Transaction<'c, Postgres>,
    user: &'a User,
    op: Op,
    wake: &'a mut Vec<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ApiResult<Value>> + Send + 'a>>
where
    'c: 'a,
{
    Box::pin(apply(s, tx, user, op, wake))
}

async fn apply(
    s: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    op: Op,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let ok = json!({ "ok": true });
    match op {
        // ── Teams and members ──
        Op::CreateTeam {
            id,
            name,
            description,
        } => {
            client_id(&id, "team")?;
            let name = require_text(&name, "Team name", 60)?;
            let slug = unique_team_slug(tx, &slugify(&name), None).await?;
            sqlx::query(
                "INSERT INTO pyo.teams (id, name, slug, description) VALUES ($1, $2, $3, $4)",
            )
            .bind(&id)
            .bind(&name)
            .bind(&slug)
            .bind(description.trim())
            .execute(&mut **tx)
            .await?;
            add_first_owner(tx, &id, user).await?;
            // The new team is one of theirs now.
            crate::rls::scope(tx, user).await?;
            if !crate::rls::team_ids(tx).await?.contains(&id) {
                // An account that must set up two-factor first has no teams yet.
                return Err(ApiError::forbidden(
                    "Set up two-factor authentication in your profile first.",
                ));
            }
            log_activity(
                tx,
                &id,
                &user.name,
                "team.created",
                "info",
                &format!("Created team {name}"),
                json!({ "kind": "team", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "slug": slug }))
        }
        Op::UpdateTeam {
            id,
            name,
            description,
            default_cluster_id,
            preferences,
            agent_updates,
            analytics_months,
        } => {
            require_role(tx, user, &id, Role::Admin).await?;
            if let Some(m) = analytics_months {
                let installation = crate::retention::load(&s.db).await?;
                crate::retention::check_team_months(m, &installation).map_err(ApiError::bad_request)?;
                sqlx::query("UPDATE pyo.teams SET analytics_months = $2 WHERE id = $1")
                    .bind(&id)
                    .bind((m != 0).then_some(i16::from(m)))
                    .execute(&mut **tx)
                    .await?;
            }
            if let Some(m) = agent_updates {
                if !crate::updates::AGENT_UPDATE_MODES.contains(&m.as_str()) {
                    return Err(ApiError::bad_request("Agent updates are \"auto\" or \"manual\"."));
                }
                sqlx::query("UPDATE pyo.teams SET agent_updates = $2 WHERE id = $1")
                    .bind(&id)
                    .bind(&m)
                    .execute(&mut **tx)
                    .await?;
            }
            let mut slug = None;
            if let Some(n) = name {
                let n = require_text(&n, "Team name", 60)?;
                let sl = unique_team_slug(tx, &slugify(&n), Some(&id)).await?;
                sqlx::query("UPDATE pyo.teams SET name = $2, slug = $3 WHERE id = $1")
                    .bind(&id)
                    .bind(&n)
                    .bind(&sl)
                    .execute(&mut **tx)
                    .await?;
                // Its images' path changed: so did its clusters' doors'.
                wake.extend(crate::registrydoor::sync_clusters(tx, &id, None).await?);
                slug = Some(sl);
            }
            if let Some(d) = description {
                sqlx::query("UPDATE pyo.teams SET description = $2 WHERE id = $1")
                    .bind(&id)
                    .bind(d.trim())
                    .execute(&mut **tx)
                    .await?;
            }
            if let Some(c) = default_cluster_id {
                let c = if c.is_empty() { None } else { Some(c) };
                sqlx::query("UPDATE pyo.teams SET default_cluster_id = $2 WHERE id = $1")
                    .bind(&id)
                    .bind(c)
                    .execute(&mut **tx)
                    .await?;
            }
            if let Some(p) = preferences {
                sqlx::query("UPDATE pyo.teams SET preferences = preferences || $2 WHERE id = $1")
                    .bind(&id)
                    .bind(p)
                    .execute(&mut **tx)
                    .await?;
            }
            log_activity(
                tx,
                &id,
                &user.name,
                "team.updated",
                "info",
                "Updated team settings",
                json!({ "kind": "team", "id": id, "label": "" }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "slug": slug }))
        }
        Op::DeleteTeam { id } => {
            require_role(tx, user, &id, Role::Owner).await?;
            let services: i64 =
                sqlx::query_scalar("SELECT count(*) FROM pyo.services WHERE team_id = $1")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            if services > 0 {
                return Err(ApiError::conflict(
                    "Delete the team's services first. Their workloads are still running.",
                ));
            }
            let teams: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pyo.members WHERE user_id = $1 AND status = 'active'",
            )
            .bind(&user.id)
            .fetch_one(&mut **tx)
            .await?;
            if teams <= 1 {
                return Err(ApiError::conflict(
                    "This is your only team. Create another one before deleting it.",
                ));
            }
            // Its Git connections go with it: their webhooks first.
            crate::git::forget_team(s, tx, &id).await?;
            sqlx::query("DELETE FROM pyo.teams WHERE id = $1")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            Ok(ok)
        }
        Op::InviteMember {
            id,
            team_id,
            email,
            role,
        } => {
            client_id(&id, "mem")?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let r = parse_role(&role)?;
            if r == Role::Owner {
                return Err(ApiError::bad_request(
                    "Invite as admin, developer or viewer.",
                ));
            }
            let email = email.trim().to_lowercase();
            if !email.contains('@') {
                return Err(ApiError::bad_request("Enter a valid email address."));
            }
            // An existing account joins right away; anyone else when they sign up.
            let existing: Option<String> =
                sqlx::query_scalar("SELECT id FROM pyo.users WHERE email = $1")
                    .bind(&email)
                    .fetch_optional(&mut **tx)
                    .await?;
            sqlx::query("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $4, $5, $6)")
                .bind(&id)
                .bind(&team_id)
                .bind(&existing)
                .bind(&email)
                .bind(&role)
                .bind(if existing.is_some() { "active" } else { "invited" })
                .execute(&mut **tx)
                .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "member.invited",
                "info",
                &format!("Invited {email} as {role}"),
                json!({ "kind": "team", "id": team_id, "label": email }),
                json!({}),
            )
            .await?;
            let invite = match existing {
                Some(_) => None,
                None => Some(crate::auth::new_invite(tx, &id).await?),
            };
            Ok(mail_invite(s, tx, user, &team_id, &email, &role, invite.as_deref()).await?)
        }
        Op::ResendInvite { id, send } => {
            let team_id = team_of(tx, "members", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let (email, role, status): (String, String, String) =
                sqlx::query_as("SELECT email, role, status FROM pyo.members WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            if status != "invited" {
                return Err(ApiError::bad_request("They already joined."));
            }
            // A new link each time; the one sent before stops working.
            let invite = crate::auth::new_invite(tx, &id).await?;
            if !send.unwrap_or(true) {
                return Ok(
                    json!({ "ok": true, "emailed": false, "link": crate::auth::invite_path(&invite) }),
                );
            }
            let out = mail_invite(s, tx, user, &team_id, &email, &role, Some(&invite)).await?;
            if out["emailed"] != json!(true) {
                return Err(ApiError::bad_request(
                    out["emailError"]
                        .as_str()
                        .unwrap_or(
                            "Email isn't set up. An admin can set it up in Settings, under Email.",
                        )
                        .to_owned(),
                ));
            }
            Ok(out)
        }
        Op::SaveBackupSettings {
            destination,
            enabled,
            schedule,
            hour,
            keep,
            endpoint,
            region,
            bucket,
            prefix,
            access_key,
            secret_key,
        } => {
            require_admin(user)?;
            if !s.sealer.enabled() {
                return Err(ApiError::bad_request(
                    "Set PYO_SECRET_KEY on the API first: backups are encrypted with it.",
                ));
            }
            let saved = crate::backup::settings(&s.db).await?;
            let secret = secret_key
                .filter(|k| !k.trim().is_empty())
                .map(|k| k.trim().to_owned());
            let cfg = crate::backup::Settings {
                destination: destination.unwrap_or_else(|| "local".into()),
                enabled,
                schedule,
                hour,
                keep,
                endpoint: endpoint.trim().trim_end_matches('/').to_owned(),
                region: region.trim().to_owned(),
                bucket: bucket.trim().to_owned(),
                prefix: prefix.trim().to_owned(),
                access_key: access_key.trim().to_owned(),
                secret_sealed: match &secret {
                    Some(k) => Some(s.sealer.seal(k)?),
                    None => saved.and_then(|x| x.secret_sealed),
                },
            };
            cfg.validate()
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            // Prove the destination works before relying on it.
            crate::backup::probe(
                s,
                &cfg,
                secret.as_deref(),
                crate::outbound::Reach::installation(),
            )
            .await
            .map_err(bucket_refused)?;
            sqlx::query("INSERT INTO pyo.settings (key, value) VALUES ('backup', $1) ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now()")
                .bind(serde_json::to_value(&cfg).map_err(anyhow::Error::from)?)
                .execute(&mut **tx)
                .await?;
            log_setting(tx, user, "backups", "Changed the backup settings").await?;
            Ok(ok)
        }
        Op::SaveTeamBackupSettings {
            team_id,
            destination,
            enabled,
            schedule,
            hour,
            keep,
            endpoint,
            region,
            bucket,
            prefix,
            access_key,
            secret_key,
        } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            if !s.sealer.enabled() {
                return Err(ApiError::bad_request(
                    "Set PYO_SECRET_KEY on the API first: backups are encrypted with it.",
                ));
            }
            let saved = crate::teambackup::settings(tx, &team_id).await?;
            let secret = secret_key
                .filter(|k| !k.trim().is_empty())
                .map(|k| k.trim().to_owned());
            let destination = destination.unwrap_or_else(|| "local".into());
            if destination == "local" && !crate::teambackup::store_on_pyo() {
                return Err(ApiError::bad_request(if crate::hosted() {
                    "This Pyo doesn't keep teams' backups. Add an S3 bucket."
                } else {
                    "This installation has no backup store. Add an S3 bucket."
                }));
            }
            let base = crate::backup::Settings {
                destination,
                enabled,
                schedule,
                hour,
                keep,
                endpoint: endpoint.trim().trim_end_matches('/').to_owned(),
                region: region.trim().to_owned(),
                bucket: bucket.trim().to_owned(),
                prefix: prefix.trim().to_owned(),
                access_key: access_key.trim().to_owned(),
                secret_sealed: match &secret {
                    Some(k) => Some(crate::vault::get().seal_credential(&team_id, k).await?),
                    None => saved.as_ref().and_then(|x| x.base.secret_sealed.clone()),
                },
            };
            base.validate()
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            if base.is_local() {
                // The team's own login to Pyo's store, made now: proves it works.
                crate::backup::team_login(&s.db, &team_id)
                    .await
                    .map_err(|e| {
                        tracing::warn!(error = %format!("{e:#}"), "team backup store login failed");
                        ApiError::bad_request(
                            "Couldn't use this server's backup store. Try again in a minute.",
                        )
                    })?;
            } else {
                // The key kept from before is the team's, sealed with its data key.
                let secret = match (&secret, &base.secret_sealed) {
                    (Some(k), _) => Some(k.clone()),
                    (None, Some(x)) => {
                        Some(crate::vault::get().open_credential(&s.sealer, x).await?)
                    }
                    (None, None) => None,
                };
                crate::backup::probe(s, &base, secret.as_deref(), crate::outbound::Reach::team())
                    .await
                    .map_err(bucket_refused)?;
            }
            let cfg = crate::teambackup::TeamSettings {
                repo_password_sealed: crate::teambackup::repo_password(&team_id, saved.as_ref())
                    .await?,
                // Saving the destination keeps what's picked.
                mode: saved
                    .as_ref()
                    .map(|x| x.mode.clone())
                    .unwrap_or_else(|| "all".into()),
                exceptions: saved.map(|x| x.exceptions).unwrap_or_default(),
                base,
            };
            crate::teambackup::save(&s.db, &team_id, &cfg).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "backup.settings",
                "info",
                "Set up backups",
                json!({ "kind": "team", "id": team_id, "label": "Backups" }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::SetTeamBackupSelection {
            team_id,
            mode,
            exceptions,
        } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            if !matches!(mode.as_str(), "all" | "selected") {
                return Err(ApiError::bad_request(
                    "Back up everything, or only what's selected.",
                ));
            }
            // Works on the default destination too (this server's store).
            let mut cfg = crate::teambackup::effective(&s.db, &team_id).await?;
            cfg.mode = mode;
            let mut exceptions = exceptions;
            exceptions.sort();
            exceptions.dedup();
            cfg.exceptions = exceptions;
            crate::teambackup::save(&s.db, &team_id, &cfg).await?;
            Ok(ok)
        }
        Op::RemoveTeamBackupSettings { team_id } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            sqlx::query("DELETE FROM pyo.team_backup_settings WHERE team_id = $1")
                .bind(&team_id)
                .execute(&mut **tx)
                .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "backup.settings",
                "warning",
                "Turned off backups",
                json!({ "kind": "team", "id": team_id, "label": "Backups" }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::RunTeamBackup { team_id, target } => {
            require_role(tx, user, &team_id, Role::Developer).await?;
            let n = crate::teambackup::queue(s, tx, &team_id, target.as_deref(), "manual").await?;
            if n == 0 {
                return Err(ApiError::bad_request(
                    "Nothing to back up right now: it's already running, or nothing is deployed with data.",
                ));
            }
            Ok(json!({ "ok": true, "queued": n }))
        }
        Op::UpdateDatabaseBackup {
            id,
            enabled,
            schedule,
            hour,
            keep,
        } => {
            let team_id = team_of(tx, "backup_databases", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            crate::database_backups::schedule_ok(&schedule, hour, keep)?;
            sqlx::query("UPDATE pyo.backup_databases SET enabled = $2, schedule = $3, hour = $4, keep = $5 WHERE id = $1")
                .bind(&id)
                .bind(enabled)
                .bind(&schedule)
                .bind(i32::from(hour))
                .bind(keep as i32)
                .execute(&mut **tx)
                .await?;
            Ok(ok)
        }
        Op::DeleteDatabaseBackup { id } => {
            let team_id = team_of(tx, "backup_databases", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let name: String =
                sqlx::query_scalar("DELETE FROM pyo.backup_databases WHERE id = $1 RETURNING name")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "backup.database",
                "warning",
                &format!("Stopped backing up {name}"),
                json!({ "kind": "database", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::RunDatabaseBackup { id } => {
            let team_id = team_of(tx, "backup_databases", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let backup = crate::database_backups::queue(s, tx, &id, "manual").await?;
            Ok(json!({ "ok": true, "id": backup }))
        }
        Op::RevealBackupPassword { team_id } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            let cfg = crate::teambackup::settings(tx, &team_id)
                .await?
                .ok_or_else(|| ApiError::not_found("Backup settings"))?;
            let password = crate::vault::get().open(&cfg.repo_password_sealed).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "secret.revealed",
                "warning",
                "Revealed the backup repository password",
                json!({ "kind": "team", "id": team_id, "label": "Backups" }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "password": password }))
        }
        Op::RemoveBackupSettings {} => {
            require_admin(user)?;
            sqlx::query("DELETE FROM pyo.settings WHERE key = 'backup'")
                .execute(&mut **tx)
                .await?;
            log_setting(tx, user, "backups", "Removed the backup settings").await?;
            Ok(ok)
        }
        Op::RunBackup {} => {
            require_admin(user)?;
            if crate::backup::settings(&s.db).await?.is_none()
                && crate::backup::local_store().is_none()
            {
                return Err(ApiError::bad_request("Set up a backup destination first."));
            }
            let id = crate::backup::queue(&s.db, "manual").await?;
            Ok(json!({ "ok": true, "id": id }))
        }
        Op::SaveEmailSettings {
            host,
            port,
            security,
            username,
            password,
            from_email,
            from_name,
            public_url,
        } => {
            require_admin(user)?;
            let saved = mail::settings(&s.db).await?.unwrap_or_default();
            let password_sealed = match password.filter(|p| !p.is_empty()) {
                Some(p) => {
                    if !s.sealer.enabled() {
                        return Err(ApiError::bad_request(
                            "This installation has no secret key (PYO_SECRET_KEY), so it can't store the password.",
                        ));
                    }
                    Some(s.sealer.seal(&p)?)
                }
                // Same login as before: keep the password.
                None if username.trim() == saved.username => saved.password_sealed,
                None => None,
            };
            let cfg = mail::EmailSettings {
                host: host.trim().to_owned(),
                port,
                security,
                username: username.trim().to_owned(),
                password_sealed,
                from_email: from_email.trim().to_owned(),
                from_name: from_name.trim().to_owned(),
                public_url: public_url.trim().trim_end_matches('/').to_owned(),
            };
            mail::validate(&cfg)?;
            sqlx::query("INSERT INTO pyo.settings (key, value) VALUES ('email', $1) ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now()")
                .bind(serde_json::to_value(&cfg).map_err(anyhow::Error::from)?)
                .execute(&mut **tx)
                .await?;
            log_setting(tx, user, "email", "Changed the email settings").await?;
            Ok(ok)
        }
        Op::SetSandboxLimits { team_id, limits } => {
            // The team's owners and admins, when every sandbox server it can
            // use is its own. Otherwise the installation's admin.
            if !user.is_admin {
                require_role(tx, user, &team_id, Role::Admin).await?;
                if crate::sandbox::limits::installation_sets(tx).await? {
                    return Err(ApiError::forbidden(
                        "This team's sandboxes can run on the installation's sandbox servers, so the installation's admin sets its limits.",
                    ));
                }
            }
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.teams WHERE id = $1)")
                    .bind(&team_id)
                    .fetch_one(&mut **tx)
                    .await?;
            if !exists {
                return Err(ApiError::not_found("Team"));
            }
            crate::sandbox::limits::save(tx, &team_id, &limits).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "sandbox.limits",
                "info",
                "Changed the team's sandbox limits",
                json!({ "kind": "team", "id": team_id, "label": "Sandbox limits" }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::SaveUpdateSettings {
            mode,
            days,
            hour,
            check,
            usage,
        } => {
            require_admin(user)?;
            let mut days = days;
            days.dedup();
            let before = crate::updates::settings(&s.db).await?;
            let after = crate::updates::Settings {
                mode,
                days,
                hour,
                check,
                usage: usage.unwrap_or(before.usage),
            };
            crate::updates::save_settings(tx, &after).await?;
            let on_off = |on: bool| if on { "on" } else { "off" };
            let mut changes = Vec::new();
            if after.check != before.check {
                changes.push(format!("Turned update checks {}", on_off(after.check)));
            }
            if after.usage != before.usage {
                changes.push(format!(
                    "Turned anonymous usage counts {}",
                    on_off(after.usage)
                ));
            }
            if after.mode != before.mode {
                changes.push(format!(
                    "Turned automatic updates {}",
                    on_off(after.mode == "auto")
                ));
            }
            if after.days != before.days || after.hour != before.hour {
                changes.push("Changed the update window".to_owned());
            }
            for title in changes {
                log_setting(tx, user, "updates", &title).await?;
            }
            Ok(ok)
        }
        Op::CheckForUpdates {} => {
            require_admin(user)?;
            if crate::updates::checks_off_by_env() {
                return Err(ApiError::bad_request(
                    "Update checks are off on this installation (PYO_UPDATE_CHECK=off).",
                ));
            }
            let c = crate::updates::check(&s.db).await?;
            Ok(
                json!({ "ok": c.error.is_none(), "error": c.error, "version": c.found.map(|f| f.release.version) }),
            )
        }
        Op::StartUpdate { version } => {
            require_admin(user)?;
            let id = crate::updates::start(s, &version, Some(user)).await?;
            Ok(json!({ "ok": true, "id": id }))
        }
        Op::SaveObservabilitySettings {
            ip_mode,
            max_ip_mode,
            query_strings,
            max_query_strings,
        } => {
            use crate::teamobs::{Installation, ip_min};
            require_admin(user)?;
            let mut v: Value =
                sqlx::query_scalar("SELECT value FROM pyo.settings WHERE key = 'observability'")
                    .fetch_optional(&mut **tx)
                    .await?
                    .unwrap_or_else(|| json!({}));
            let before = Installation::from_settings(&v);
            let changed = v.get("ipMode") != Some(&json!(ip_mode));
            v["ipMode"] = json!(ip_mode);
            // A limit left out stays as it is (a saved one is raised to a
            // default above it). One never saved follows the default.
            match max_ip_mode {
                Some(m) if ip_min(ip_mode, m) != ip_mode => {
                    return Err(ApiError::bad_request(
                        "The default for IP addresses can't keep more than the limit.",
                    ));
                }
                Some(m) => v["maxIpMode"] = json!(m),
                None if v.get("maxIpMode").is_some() && ip_min(ip_mode, before.max_ip_mode) != ip_mode => {
                    v["maxIpMode"] = json!(ip_mode)
                }
                None => {}
            }
            let qs = query_strings.unwrap_or(before.query_strings);
            if query_strings.is_some() {
                v["queryStrings"] = json!(qs);
            }
            match max_query_strings {
                Some(m) if qs.min(m) != qs => {
                    return Err(ApiError::bad_request(
                        "The default for query strings can't keep more than the limit.",
                    ));
                }
                Some(m) => v["maxQueryStrings"] = json!(m),
                None if qs.min(before.max_query_strings) != qs => v["maxQueryStrings"] = json!(qs),
                None => {}
            }
            let after = Installation::from_settings(&v);
            sqlx::query("INSERT INTO pyo.settings (key, value) VALUES ('observability', $1) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
                .bind(&v)
                .execute(&mut **tx)
                .await?;
            if after.max_ip_mode != before.max_ip_mode {
                log_setting(
                    tx,
                    user,
                    "observability",
                    &format!("Limit for teams' visitor IP addresses: {}", crate::teamobs::ip_label(after.max_ip_mode)),
                )
                .await?;
            }
            if after.query_strings != before.query_strings {
                log_setting(
                    tx,
                    user,
                    "observability",
                    &format!("Default for query strings: {}", crate::teamobs::query_label(after.query_strings)),
                )
                .await?;
            }
            if after.max_query_strings != before.max_query_strings {
                log_setting(
                    tx,
                    user,
                    "observability",
                    &format!("Limit for teams' query strings: {}", crate::teamobs::query_label(after.max_query_strings)),
                )
                .await?;
            }
            // Teams that keep less from now on hear of it in their activity.
            let teams = crate::teamobs::all_choices(&mut **tx).await?;
            for (team, ip, qs) in crate::teamobs::lowered(&before, &after, &teams) {
                for title in [ip.map(crate::teamobs::ip_title), qs.map(crate::teamobs::query_title)].into_iter().flatten() {
                    log_activity(
                        tx,
                        &team,
                        "pyo",
                        "team.observability_limited",
                        "info",
                        title,
                        json!({ "kind": "team", "id": team, "label": "Observability" }),
                        json!({}),
                    )
                    .await?;
                }
            }
            if changed {
                let title = match ip_mode {
                    crate::observability::IpMode::None => "Stopped storing visitor IP addresses",
                    crate::observability::IpMode::Anonymized => {
                        "Set visitor IP addresses to be stored anonymized"
                    }
                    crate::observability::IpMode::Full => {
                        "Set full visitor IP addresses to be stored"
                    }
                };
                log_setting(tx, user, "observability", title).await?;
            }
            Ok(ok)
        }
        Op::SaveRetentionSettings {
            analytics_months,
            metrics_days,
            build_log_days,
        } => {
            require_admin(user)?;
            let r = crate::retention::Retention {
                analytics_months,
                metrics_days,
                build_log_days,
            };
            if crate::retention::save(tx, &r).await? {
                log_setting(tx, user, "observability", "Changed how long observability data is kept")
                    .await?;
            }
            // ClickHouse's tables follow (and again at every start).
            let obs = s.observability.clone();
            tokio::spawn(async move { obs.apply_retention(r).await });
            Ok(ok)
        }
        Op::SaveSecuritySettings {
            require_two_factor,
            audit_days,
        } => {
            require_admin(user)?;
            if crate::hosted() {
                return Err(ApiError::bad_request(
                    "This Pyo keeps the audit log a year, and its staff always use two-factor.",
                ));
            }
            let before = crate::audit::settings(&mut **tx).await?;
            let after = crate::audit::SecuritySettings {
                require_two_factor,
                audit_days,
            };
            if require_two_factor && !before.require_two_factor && !crate::twofactor::enabled(&mut **tx, &user.id).await? {
                return Err(ApiError::bad_request(
                    "Turn on two-factor for your own account first, in your profile.",
                ));
            }
            crate::audit::save_settings(tx, &after).await?;
            if before.require_two_factor != require_two_factor {
                log_setting(
                    tx,
                    user,
                    "security",
                    if require_two_factor {
                        "Required two-factor authentication for everyone"
                    } else {
                        "Stopped requiring two-factor authentication for everyone"
                    },
                )
                .await?;
            }
            if before.audit_days != audit_days {
                log_setting(tx, user, "security", &format!("Keeps the audit log {audit_days} days"))
                    .await?;
            }
            Ok(ok)
        }
        Op::SaveAdminSignIn { tailnet, addresses } => {
            require_admin(user)?;
            let after = crate::admin_sign_in::checked(tailnet, &addresses)?;
            // Never one that shuts out the request saving it.
            crate::admin_sign_in::keeps(&after, &crate::audit::request_source())?;
            let before = crate::admin_sign_in::save(tx, &after).await?;
            if before != after {
                // The admin's teams hear of it, as of a two-factor change
                // (a hosted Pyo has no team of the installation's own).
                crate::twofactor::notify_teams(
                    tx,
                    user,
                    "auth.admin_sign_in_changed",
                    &crate::admin_sign_in::change_title(&after),
                )
                .await?;
            }
            Ok(json!({ "ok": true, "addresses": after.addresses }))
        }
        Op::SetObservability { enabled } => {
            require_admin(user)?;
            sqlx::query("INSERT INTO pyo.settings (key, value) VALUES ('observability', jsonb_build_object('enabled', $1)) ON CONFLICT (key) DO UPDATE SET value = pyo.settings.value || excluded.value, updated_at = now()")
                .bind(enabled)
                .execute(&mut **tx)
                .await?;
            log_setting(
                tx,
                user,
                "observability",
                if enabled {
                    "Turned observability on"
                } else {
                    "Turned observability off"
                },
            )
            .await?;
            // Each cluster's agent follows at its next heartbeat.
            s.observability.set_enabled(enabled).await;
            Ok(ok)
        }
        Op::RemoveEmailSettings {} => {
            require_admin(user)?;
            sqlx::query("DELETE FROM pyo.settings WHERE key = 'email'")
                .execute(&mut **tx)
                .await?;
            log_setting(tx, user, "email", "Removed the email settings").await?;
            Ok(ok)
        }
        Op::GithubManifest { public_url, org } => {
            require_admin(user)?;
            if !s.sealer.enabled() {
                return Err(ApiError::bad_request(
                    "This installation has no secret key (PYO_SECRET_KEY), so it can't store the app's keys.",
                ));
            }
            crate::github::manifest(&user.id, &public_url, org.as_deref()).await
        }
        Op::SaveGoogleSignIn {
            client_id,
            client_secret,
            public_url,
        } => {
            require_admin(user)?;
            let saved = crate::social::google(&s.db).await?.unwrap_or_default();
            let client_id = client_id.trim().to_owned();
            let client_secret_sealed = match client_secret
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                Some(secret) => {
                    if !s.sealer.enabled() {
                        return Err(ApiError::bad_request(
                            "This installation has no secret key (PYO_SECRET_KEY), so it can't store the client secret.",
                        ));
                    }
                    s.sealer.seal(secret)?
                }
                // Same client as before: keep its secret.
                None if client_id == saved.client_id => saved.client_secret_sealed,
                None => String::new(),
            };
            let cfg = crate::social::GoogleSettings {
                client_id,
                client_secret_sealed,
                public_url: crate::social::public_base(&public_url),
            };
            crate::social::validate_google(&cfg)?;
            sqlx::query("INSERT INTO pyo.settings (key, value) VALUES ('google', $1) ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now()")
                .bind(serde_json::to_value(&cfg).map_err(anyhow::Error::from)?)
                .execute(&mut **tx)
                .await?;
            log_setting(tx, user, "google", "Turned on signing in with Google").await?;
            Ok(ok)
        }
        Op::RemoveGoogleSignIn {} => {
            require_admin(user)?;
            sqlx::query("DELETE FROM pyo.settings WHERE key = 'google'")
                .execute(&mut **tx)
                .await?;
            log_setting(tx, user, "google", "Turned off signing in with Google").await?;
            Ok(ok)
        }
        Op::RemoveGithubApp {} => {
            require_admin(user)?;
            sqlx::query("DELETE FROM pyo.settings WHERE key = 'github'")
                .execute(&mut **tx)
                .await?;
            sqlx::query("DELETE FROM pyo.github_installations")
                .execute(&mut **tx)
                .await?;
            log_setting(tx, user, "github", "Removed the GitHub app").await?;
            Ok(ok)
        }
        Op::GithubInstallUrl { team_id } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            Ok(
                json!({ "ok": true, "url": crate::github::install_url(s, &user.id, &team_id).await? }),
            )
        }
        Op::RemoveGithubInstallation { team_id, id } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            sqlx::query("DELETE FROM pyo.github_installations WHERE id = $1 AND team_id = $2")
                .bind(id)
                .bind(&team_id)
                .execute(&mut **tx)
                .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.removed",
                "info",
                "Disconnected a GitHub account",
                json!({ "kind": "team", "id": team_id, "label": "GitHub" }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::AddGitConnection {
            id,
            team_id,
            provider,
            url,
            token,
            public_url,
        } => {
            client_id(&id, "gitc")?;
            crate::git::add(
                tx,
                user,
                &id,
                &team_id,
                &provider,
                &url,
                &token,
                public_url.as_deref(),
            )
            .await
        }
        Op::ReplaceGitConnectionToken {
            id,
            token,
            public_url,
        } => crate::git::replace(tx, user, &id, &token, public_url.as_deref()).await,
        Op::TestGitConnection { id } => crate::git::test(s, tx, user, &id).await,
        Op::RemoveGitConnection { id } => crate::git::remove(s, tx, user, &id).await,
        Op::CreateDeployHook {
            id,
            project_id,
            service_id,
            name,
        } => {
            client_id(&id, "hook")?;
            let team_id = team_of(tx, "projects", &project_id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let name = require_text(&name, "Hook name", 60)?;
            if let Some(a) = &service_id {
                let in_project: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pyo.services WHERE id = $1 AND project_id = $2)",
                )
                .bind(a)
                .bind(&project_id)
                .fetch_one(&mut **tx)
                .await?;
                if !in_project {
                    return Err(ApiError::bad_request("That service isn't in this project."));
                }
            }
            if !s.sealer.enabled() {
                return Err(ApiError::bad_request(
                    "This installation has no secret key (PYO_SECRET_KEY), so it can't store hook URLs.",
                ));
            }
            let token = format!("dh_{}", secret_token());
            sqlx::query("INSERT INTO pyo.deploy_hooks (id, team_id, project_id, service_id, name, token_hash, token_sealed, created_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)")
                .bind(&id)
                .bind(&team_id)
                .bind(&project_id)
                .bind(&service_id)
                .bind(&name)
                .bind(sha256_hex(&token))
                .bind(crate::vault::get().seal_credential(&team_id, &token).await?)
                .bind(&user.name)
                .execute(&mut **tx)
                .await?;
            Ok(json!({ "ok": true, "path": format!("/api/hooks/deploy/{token}") }))
        }
        Op::RevealDeployHook { id } => {
            let team_id = team_of(tx, "deploy_hooks", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let (sealed, name): (String, String) =
                sqlx::query_as("SELECT token_sealed, name FROM pyo.deploy_hooks WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "secret.revealed",
                "info",
                &format!("Revealed deploy hook {name}"),
                json!({ "kind": "deployHook", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(
                json!({ "ok": true, "path": format!("/api/hooks/deploy/{}", crate::vault::get().open_credential(&s.sealer, &sealed).await?) }),
            )
        }
        Op::RemoveDeployHook { id } => {
            let team_id = team_of(tx, "deploy_hooks", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            sqlx::query("DELETE FROM pyo.deploy_hooks WHERE id = $1")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            Ok(ok)
        }
        Op::CreateApiToken {
            id,
            name,
            access,
            team_ids,
            expires_in_days,
        } => {
            client_id(&id, "tok")?;
            let name = require_text(&name, "Key name", 60)?;
            let access = access.unwrap_or_else(|| "full".into());
            if KeyAccess::parse(&access).is_none() {
                return Err(ApiError::bad_request(
                    "Access is read, deploy, sandboxes or full.",
                ));
            }
            let days = crate::auth::key_lifetime(expires_in_days)?;
            let team_ids = team_ids.filter(|t| !t.is_empty());
            for t in team_ids.iter().flatten() {
                require_role(tx, user, t, Role::Viewer).await?;
            }
            let token = format!("{}{}", crate::auth::API_KEY_PREFIX, secret_token());
            sqlx::query(
                "INSERT INTO pyo.api_tokens (id, user_id, name, token_hash, prefix, access, team_ids, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, now() + make_interval(days => $8))",
            )
            .bind(&id)
            .bind(&user.id)
            .bind(&name)
            .bind(sha256_hex(&token))
            .bind(token.chars().take(10).collect::<String>())
            .bind(&access)
            .bind(&team_ids)
            .bind(days)
            .execute(&mut **tx)
            .await?;
            // Each team the key reaches hears of it, and its owner by email.
            crate::twofactor::notify_teams_in(
                tx,
                user,
                team_ids.as_deref(),
                "api_key.created",
                &format!("Made API key {name} ({access} access)"),
            )
            .await?;
            let (to, key_name) = (user.email.clone(), name.clone());
            let s2 = s.clone();
            tokio::spawn(async move {
                crate::twofactor::mail_user(&s2, &to, "/api-keys", |link| {
                    crate::mail::new_api_key(&key_name, link)
                })
                .await;
            });
            Ok(json!({ "ok": true, "token": token }))
        }
        Op::UploadCertificate {
            id,
            team_id,
            name,
            certificate,
            private_key,
        } => {
            client_id(&id, "crt")?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let p = crate::certs::parse(&certificate, &private_key, now_ms() / 1000)?;
            let name = match name.trim() {
                "" => p.hostnames[0].clone(),
                n => require_text(n, "Certificate name", 60)?,
            };
            let sealed = crate::vault::get()
                .seal_credential(&team_id, &p.key_pem)
                .await
                .map_err(|_| {
                    ApiError::bad_request("Set PYO_SECRET_KEY on the API to store private keys.")
                })?;
            sqlx::query(
                "INSERT INTO pyo.certificates (id, team_id, name, hostnames, issuer, not_before, not_after, fingerprint, chain_pem, key_sealed)
                 VALUES ($1, $2, $3, $4, $5, to_timestamp($6), to_timestamp($7), $8, $9, $10)",
            )
            .bind(&id)
            .bind(&team_id)
            .bind(&name)
            .bind(&p.hostnames)
            .bind(&p.issuer)
            .bind(p.not_before as f64)
            .bind(p.not_after as f64)
            .bind(&p.fingerprint)
            .bind(&p.chain_pem)
            .bind(&sealed)
            .execute(&mut **tx)
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "domain.certificate_uploaded",
                "info",
                &format!("Uploaded certificate {name}"),
                json!({ "kind": "certificate", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "hostnames": p.hostnames, "warnings": p.warnings }))
        }
        Op::CreateOriginPullCertificate {
            team_id,
            name,
            common_name,
            years,
        } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            let name = require_text(&name, "Certificate name", 60)?;
            let common_name = common_name.trim().to_owned();
            let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ');
            // The CA adds " CA", and X.509 allows 64 characters.
            if common_name.is_empty() || common_name.len() > 60 || !common_name.chars().all(valid) {
                return Err(ApiError::bad_request(
                    "Use up to 60 letters, numbers, dots, dashes and spaces for the common name.",
                ));
            }
            if !(1..=15).contains(&years) {
                return Err(ApiError::bad_request("Make it valid for 1 to 15 years."));
            }
            let id = new_id("opc");
            let g = crate::certs::generate_origin_pull(&common_name, years, now_ms() / 1000)?;
            sqlx::query(
                "INSERT INTO pyo.origin_pull_certificates (id, team_id, name, common_name, ca_pem, fingerprint, not_after)
                 VALUES ($1, $2, $3, $4, $5, $6, to_timestamp($7))",
            )
            .bind(&id)
            .bind(&team_id)
            .bind(&name)
            .bind(&common_name)
            .bind(&g.ca_pem)
            .bind(&g.fingerprint)
            .bind(g.not_after as f64)
            .execute(&mut **tx)
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "domain.certificate_uploaded",
                "info",
                &format!("Created mTLS certificate {name}"),
                json!({ "kind": "certificate", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(
                json!({ "ok": true, "id": id, "certificate": g.certificate_pem, "privateKey": g.private_key_pem, "caCertificate": g.ca_pem }),
            )
        }
        Op::RemoveOriginPullCertificate { id } => {
            let team_id = team_of(tx, "origin_pull_certificates", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let used: Option<String> = sqlx::query_scalar("SELECT name FROM pyo.clusters WHERE origin_pull->'enforcedIds' ? $1 OR (origin_pull->>'state' = 'applying' AND origin_pull->'certificateIds' ? $1) LIMIT 1").bind(&id).fetch_optional(&mut **tx).await?;
            if let Some(cluster) = used {
                return Err(ApiError::conflict(format!(
                    "{cluster} requires this certificate. Stop using it there first."
                )));
            }
            let name: String = sqlx::query_scalar(
                "DELETE FROM pyo.origin_pull_certificates WHERE id = $1 RETURNING name",
            )
            .bind(&id)
            .fetch_one(&mut **tx)
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "domain.certificate_removed",
                "info",
                &format!("Removed mTLS certificate {name}"),
                json!({ "kind": "certificate", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::SetClusterTrafficMode { cluster_id, mode } => {
            let team_id = team_of(tx, "clusters", &cluster_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            if ![
                pyo_proto::TRAFFIC_LOCAL,
                pyo_proto::TRAFFIC_REGION,
                pyo_proto::TRAFFIC_SPREAD,
            ]
            .contains(&mode.as_str())
            {
                return Err(ApiError::bad_request(
                    "Traffic routing is \"local\" (same server), \"region\" (same region) or \"spread\" (all servers).",
                ));
            }
            let (name, status, capable, local): (String, String, bool, bool) = sqlx::query_as(
                "SELECT name, status, coalesce((capabilities->>'trafficModes')::boolean, false), coalesce((capabilities->>'trafficLocal')::boolean, false) FROM pyo.clusters WHERE id = $1",
            )
            .bind(&cluster_id)
            .fetch_one(&mut **tx)
            .await?;
            if !capable || (mode == pyo_proto::TRAFFIC_LOCAL && !local) {
                return Err(ApiError::conflict(format!(
                    "{name}'s agent can't route traffic this way yet."
                )));
            }
            if status != "connected" && status != "degraded" {
                return Err(ApiError::conflict(format!(
                    "{name}'s agent isn't connected. Try again once it is."
                )));
            }
            sqlx::query("UPDATE pyo.clusters SET traffic_mode = $2 WHERE id = $1")
                .bind(&cluster_id)
                .bind(&mode)
                .execute(&mut **tx)
                .await?;
            // Every service switches now, without a redeploy; later deploys carry it.
            deploy::enqueue(
                tx,
                &cluster_id,
                Command::SetTrafficMode { mode: mode.clone() },
            )
            .await?;
            let title = match mode.as_str() {
                pyo_proto::TRAFFIC_SPREAD => format!("Set {name}'s traffic routing to Global"),
                pyo_proto::TRAFFIC_LOCAL => format!("Set {name}'s traffic routing to Local"),
                _ => format!("Set {name}'s traffic routing to Regional"),
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "cluster.updated",
                "info",
                &title,
                json!({ "kind": "cluster", "id": cluster_id, "label": name }),
                json!({ "clusterId": cluster_id }),
            )
            .await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::SetClusterWebProxyProtocol { cluster_id, on } => {
            let team_id = team_of(tx, "clusters", &cluster_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let (name, status): (String, String) =
                sqlx::query_as("SELECT name, status FROM pyo.clusters WHERE id = $1")
                    .bind(&cluster_id)
                    .fetch_one(&mut **tx)
                    .await?;
            if status != "connected" && status != "degraded" {
                return Err(ApiError::conflict(format!(
                    "{name}'s agent isn't connected. Try again once it is."
                )));
            }
            sqlx::query("UPDATE pyo.clusters SET web_proxy_protocol = $2 WHERE id = $1")
                .bind(&cluster_id)
                .bind(on)
                .execute(&mut **tx)
                .await?;
            deploy::enqueue(tx, &cluster_id, Command::SetWebProxyProtocol { on }).await?;
            let title = if on {
                format!("PROXY protocol on for {name}")
            } else {
                format!("PROXY protocol off for {name}")
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "cluster.updated",
                "info",
                &title,
                json!({ "kind": "cluster", "id": cluster_id, "label": name }),
                json!({ "clusterId": cluster_id }),
            )
            .await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::SetClusterPublicTraffic { cluster_id, on } => {
            let team_id = team_of(tx, "clusters", &cluster_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            // `public_traffic` follows `traffic` (a trigger keeps them in step).
            let name: String = sqlx::query_scalar(
                "UPDATE pyo.clusters SET traffic = CASE WHEN $2 THEN 'public' ELSE 'tailscale' END, public_ports = NULL, close_public_after = NULL
                  WHERE id = $1 RETURNING name",
            )
            .bind(&cluster_id)
            .bind(on)
            .fetch_one(&mut **tx)
            .await?;
            // The agent publishes the gateway or not on its next heartbeat.
            let title = if on {
                format!("{name} takes public traffic")
            } else {
                format!("{name} no longer takes public traffic")
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "cluster.updated",
                "info",
                &title,
                json!({ "kind": "cluster", "id": cluster_id, "label": name }),
                json!({ "clusterId": cluster_id }),
            )
            .await?;
            Ok(ok)
        }
        Op::SetClusterFreeDomainAddress {
            cluster_id,
            address,
        } => {
            let team_id = team_of(tx, "clusters", &cluster_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let mode = crate::freedomain::Mode::parse(&address).ok_or_else(|| {
                ApiError::bad_request("The address is \"public\" or \"tailscale\".")
            })?;
            let name: String = sqlx::query_scalar(
                "UPDATE pyo.clusters SET free_domain_address = $2 WHERE id = $1 RETURNING name",
            )
            .bind(&cluster_id)
            .bind(mode.as_str())
            .fetch_one(&mut **tx)
            .await?;
            // Its free domains move to the new address now.
            if crate::freedomain::rehome(tx, &cluster_id).await? {
                wake.push(cluster_id.clone());
            }
            let title = match mode {
                crate::freedomain::Mode::Public => {
                    format!("Free domains on {name} use its public IP")
                }
                crate::freedomain::Mode::Tailscale => {
                    format!("Free domains on {name} use its Tailscale IP")
                }
                // Never parsed from an address: it follows the cluster's traffic.
                crate::freedomain::Mode::Tunnel => {
                    format!("Domains on {name} go through its Cloudflare Tunnel")
                }
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "cluster.updated",
                "info",
                &title,
                json!({ "kind": "cluster", "id": cluster_id, "label": name }),
                json!({ "clusterId": cluster_id }),
            )
            .await?;
            Ok(ok)
        }
        Op::SetServiceWaf {
            service_id,
            mode,
            level,
            exceptions,
            threshold,
        } => {
            let (team_id, cluster_id, name) = fw_access(tx, user, &service_id).await?;
            crate::waf::check_settings(&mode, level, &exceptions)?;
            let threshold = threshold.unwrap_or(5);
            crate::waf::check_threshold(threshold)?;
            let mut exceptions = exceptions;
            exceptions.sort_unstable();
            exceptions.dedup();
            let settings = json!({ "mode": mode, "level": level, "exceptions": exceptions, "threshold": if threshold == 5 { 0 } else { threshold } });
            let was: Value =
                sqlx::query_scalar("SELECT waf FROM pyo.services WHERE id = $1 FOR UPDATE")
                    .bind(&service_id)
                    .fetch_one(&mut **tx)
                    .await?;
            sqlx::query("UPDATE pyo.services SET waf = $2 WHERE id = $1")
                .bind(&service_id)
                .bind(&settings)
                .execute(&mut **tx)
                .await?;
            let label = match mode.as_str() {
                "block" => "blocks attacks on",
                "log" => "logs attacks on",
                _ => "is off for",
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.updated",
                "info",
                &format!("The web application firewall {label} {name}"),
                json!({ "kind": "service", "id": service_id }),
                json!({ "serviceId": service_id, "clusterId": cluster_id }),
            )
            .await?;
            // On, or just turned off: the routes change, and the WAF's engine
            // may start (the first service there) or stop (the last one).
            if crate::waf::is_on(&was) || crate::waf::is_on(&settings) {
                crate::firewall::sync(tx, &cluster_id).await?;
                wake.push(cluster_id);
            }
            Ok(ok)
        }
        Op::SetServiceOutbound { service_id, outbound } => {
            crate::outbound_server::set(tx, user, &service_id, outbound, wake).await
        }
        Op::SetServiceBehindCdn { service_id, cdn } => {
            let (team_id, cluster_id, name) = fw_access(tx, user, &service_id).await?;
            let cdn = crate::firewall::check_behind(cdn.as_deref())?;
            let was: Option<String> =
                sqlx::query_scalar("SELECT behind_cdn FROM pyo.services WHERE id = $1 FOR UPDATE")
                    .bind(&service_id)
                    .fetch_one(&mut **tx)
                    .await?;
            if was == cdn {
                return Ok(ok);
            }
            let mut fw = crate::firewall::for_service(tx, &service_id).await?;
            fw.behind = cdn.clone();
            crate::firewall::with_presets(tx, &mut fw).await;
            crate::firewall::check_size(&fw)?;
            sqlx::query("UPDATE pyo.services SET behind_cdn = $2 WHERE id = $1")
                .bind(&service_id)
                .bind(&cdn)
                .execute(&mut **tx)
                .await?;
            let what = match cdn.as_deref().and_then(pyo_proto::firewall::preset) {
                Some(p) => format!("{name} is now behind {}", p.label),
                None => format!("{name} is no longer behind a CDN"),
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.updated",
                "info",
                &what,
                json!({ "kind": "service", "id": service_id }),
                json!({ "serviceId": service_id, "clusterId": cluster_id }),
            )
            .await?;
            crate::firewall::sync(tx, &cluster_id).await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::AddWafRule {
            id,
            service_id,
            name,
            matching,
            conditions,
            action,
            enabled,
        } => {
            client_id(&id, "wfr")?;
            let (team_id, cluster_id, service_name) = fw_access(tx, user, &service_id).await?;
            if sqlx::query_scalar::<_, i32>("SELECT 1 FROM pyo.waf_rules WHERE id = $1")
                .bind(&id)
                .fetch_optional(&mut **tx)
                .await?
                .is_some()
            {
                return Ok(ok);
            }
            let (name, conditions) = crate::waf::check_rule(&name, &matching, conditions, &action)?;
            let draft = pyo_proto::WafRule {
                id: 0,
                name: name.clone(),
                matching: matching.clone(),
                conditions: conditions.clone(),
                action: action.clone(),
            };
            crate::waf::check_rules(tx, &service_id, Some(&draft), None).await?;
            sqlx::query(
                "INSERT INTO pyo.waf_rules (id, team_id, service_id, name, enabled, position, matching, conditions, action, created_by)
                 VALUES ($1, $2, $3, $4, $5, (SELECT coalesce(max(position) + 1, 0) FROM pyo.waf_rules WHERE service_id = $3), $6, $7, $8, $9)",
            )
            .bind(&id)
            .bind(&team_id)
            .bind(&service_id)
            .bind(&name)
            .bind(enabled)
            .bind(&matching)
            .bind(json!(conditions))
            .bind(&action)
            .bind(&user.name)
            .execute(&mut **tx)
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.updated",
                "info",
                &format!("Added the WAF rule {name} to {service_name}"),
                json!({ "kind": "service", "id": service_id }),
                json!({ "clusterId": cluster_id, "serviceId": service_id }),
            )
            .await?;
            waf_changed(tx, &service_id, &cluster_id, wake).await?;
            Ok(ok)
        }
        Op::UpdateWafRule {
            id,
            name,
            matching,
            conditions,
            action,
            enabled,
        } => {
            type Stored = (String, String, String, Value, String);
            let row: Option<Stored> = sqlx::query_as("SELECT service_id, name, matching, conditions, action FROM pyo.waf_rules WHERE id = $1").bind(&id).fetch_optional(&mut **tx).await?;
            let (service_id, old_name, old_matching, old_conditions, old_action) =
                row.ok_or_else(|| ApiError::not_found("WAF rule"))?;
            let (team_id, cluster_id, service_name) = fw_access(tx, user, &service_id).await?;
            let matching = matching.unwrap_or(old_matching);
            let action = action.unwrap_or(old_action);
            // Stored conditions are checked again with the rest, so they go
            // through the same door as new ones.
            let conditions = conditions.unwrap_or_else(|| {
                serde_json::from_value::<Vec<pyo_proto::WafCondition>>(old_conditions)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| crate::waf::ConditionInput {
                        field: c.field,
                        name: c.name,
                        op: c.op,
                        value: None,
                        values: c.values,
                        negate: c.negate,
                    })
                    .collect()
            });
            let (name, conditions) = crate::waf::check_rule(
                name.as_deref().unwrap_or(&old_name),
                &matching,
                conditions,
                &action,
            )?;
            let draft = pyo_proto::WafRule {
                id: 0,
                name: name.clone(),
                matching: matching.clone(),
                conditions: conditions.clone(),
                action: action.clone(),
            };
            crate::waf::check_rules(tx, &service_id, Some(&draft), Some(&id)).await?;
            sqlx::query("UPDATE pyo.waf_rules SET name = $2, matching = $3, conditions = $4, action = $5, enabled = coalesce($6, enabled), updated_at = now() WHERE id = $1")
                .bind(&id)
                .bind(&name)
                .bind(&matching)
                .bind(json!(conditions))
                .bind(&action)
                .bind(enabled)
                .execute(&mut **tx)
                .await?;
            let what = match enabled {
                Some(true) => "Turned on",
                Some(false) => "Turned off",
                None => "Changed",
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.updated",
                "info",
                &format!("{what} the WAF rule {name} of {service_name}"),
                json!({ "kind": "service", "id": service_id }),
                json!({ "clusterId": cluster_id, "serviceId": service_id }),
            )
            .await?;
            waf_changed(tx, &service_id, &cluster_id, wake).await?;
            Ok(ok)
        }
        Op::ReorderWafRules { service_id, ids } => {
            let (_, cluster_id, _) = fw_access(tx, user, &service_id).await?;
            let mut have: Vec<String> = crate::waf::rules(tx, &service_id)
                .await?
                .into_iter()
                .map(|(.., id)| id)
                .collect();
            let mut want = ids.clone();
            have.sort();
            want.sort();
            if have != want {
                return Err(ApiError::conflict(
                    "List every rule of this service once (they may have changed: reload).",
                ));
            }
            for (i, id) in ids.iter().enumerate() {
                sqlx::query("UPDATE pyo.waf_rules SET position = $2 WHERE id = $1")
                    .bind(id)
                    .bind(i as i32)
                    .execute(&mut **tx)
                    .await?;
            }
            waf_changed(tx, &service_id, &cluster_id, wake).await?;
            Ok(ok)
        }
        Op::RemoveWafRule { id } => {
            let row: Option<(String, String)> =
                sqlx::query_as("SELECT service_id, name FROM pyo.waf_rules WHERE id = $1")
                    .bind(&id)
                    .fetch_optional(&mut **tx)
                    .await?;
            let Some((service_id, name)) = row else {
                return Ok(ok);
            };
            let (team_id, cluster_id, service_name) = fw_access(tx, user, &service_id).await?;
            sqlx::query("DELETE FROM pyo.waf_rules WHERE id = $1")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.updated",
                "info",
                &format!("Removed the WAF rule {name} from {service_name}"),
                json!({ "kind": "service", "id": service_id }),
                json!({ "clusterId": cluster_id, "serviceId": service_id }),
            )
            .await?;
            waf_changed(tx, &service_id, &cluster_id, wake).await?;
            Ok(ok)
        }
        Op::AddFirewallRule {
            id,
            service_id,
            action,
            operator,
            sources,
            requests,
            per,
            note,
        } => {
            client_id(&id, "fwr")?;
            let (team_id, cluster_id, name) = fw_access(tx, user, &service_id).await?;
            if sqlx::query_scalar::<_, i32>("SELECT 1 FROM pyo.firewall_rules WHERE id = $1")
                .bind(&id)
                .fetch_optional(&mut **tx)
                .await?
                .is_some()
            {
                return Ok(ok);
            }
            let rule = crate::firewall::check_rule(
                &action,
                &operator,
                &sources,
                requests,
                per.as_deref(),
            )?;
            if note.chars().count() > 200 {
                return Err(ApiError::bad_request("Keep the note under 200 characters."));
            }
            crate::firewall::check_count(tx, &service_id, &rule, None).await?;
            sqlx::query(
                "INSERT INTO pyo.firewall_rules (id, team_id, service_id, position, action, operator, sources, requests, per, note, created_by)
                 VALUES ($1, $2, $3, (SELECT coalesce(max(position) + 1, 0) FROM pyo.firewall_rules WHERE service_id = $3), $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(&id)
            .bind(&team_id)
            .bind(&service_id)
            .bind(&rule.action)
            .bind(&rule.operator)
            .bind(&rule.sources)
            .bind(rule.limit.as_ref().map(|l| l.requests as i32))
            .bind(rule.limit.as_ref().map(|l| l.per.as_str()))
            .bind(note.trim())
            .bind(&user.name)
            .execute(&mut **tx)
            .await?;
            let what = crate::firewall::describe(&rule);
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.rule_added",
                "info",
                &format!("{what} on {name}"),
                json!({ "kind": "service", "id": service_id }),
                json!({ "clusterId": cluster_id, "serviceId": service_id }),
            )
            .await?;
            crate::firewall::sync(tx, &cluster_id).await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::UpdateFirewallRule {
            id,
            action,
            operator,
            sources,
            requests,
            per,
            note,
        } => {
            let service_id: String =
                sqlx::query_scalar("SELECT service_id FROM pyo.firewall_rules WHERE id = $1")
                    .bind(&id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Firewall rule"))?;
            let (team_id, cluster_id, name) = fw_access(tx, user, &service_id).await?;
            if note.as_ref().is_some_and(|n| n.chars().count() > 200) {
                return Err(ApiError::bad_request("Keep the note under 200 characters."));
            }
            let old = crate::firewall::for_service(tx, &service_id)
                .await?
                .rules
                .into_iter()
                .find(|r| r.id == id)
                .ok_or_else(|| ApiError::not_found("Firewall rule"))?;
            let action = action.unwrap_or_else(|| old.action.clone());
            let rule = crate::firewall::check_rule(
                &action,
                operator.as_deref().unwrap_or(&old.operator),
                sources.as_deref().unwrap_or(&old.sources),
                requests.or(old.limit.as_ref().map(|l| l.requests)),
                per.as_deref()
                    .or(old.limit.as_ref().map(|l| l.per.as_str())),
            )?;
            crate::firewall::check_count(tx, &service_id, &rule, Some(&id)).await?;
            sqlx::query("UPDATE pyo.firewall_rules SET action = $2, operator = $3, sources = $4, requests = $5, per = $6, note = coalesce($7, note) WHERE id = $1")
                .bind(&id)
                .bind(&rule.action)
                .bind(&rule.operator)
                .bind(&rule.sources)
                .bind(rule.limit.as_ref().map(|l| l.requests as i32))
                .bind(rule.limit.as_ref().map(|l| l.per.as_str()))
                .bind(note.as_deref().map(str::trim))
                .execute(&mut **tx)
                .await?;
            let changed = rule
                != pyo_proto::firewall::FirewallRule {
                    id: String::new(),
                    ..old
                };
            if changed {
                let what = crate::firewall::describe(&rule);
                log_activity(
                    tx,
                    &team_id,
                    &user.name,
                    "firewall.updated",
                    "info",
                    &format!("Changed a firewall rule on {name}: {what}"),
                    json!({ "kind": "service", "id": service_id }),
                    json!({ "clusterId": cluster_id, "serviceId": service_id }),
                )
                .await?;
                crate::firewall::sync(tx, &cluster_id).await?;
                wake.push(cluster_id);
            }
            Ok(ok)
        }
        Op::ReorderFirewallRules { service_id, ids } => {
            let (team_id, cluster_id, name) = fw_access(tx, user, &service_id).await?;
            let rules = crate::firewall::for_service(tx, &service_id).await?.rules;
            let mut have: Vec<&str> = rules.iter().map(|r| r.id.as_str()).collect();
            let mut want: Vec<&str> = ids.iter().map(String::as_str).collect();
            have.sort();
            want.sort();
            if have != want {
                return Err(ApiError::conflict(
                    "List every rule of this service once (they may have changed: reload).",
                ));
            }
            for (i, id) in ids.iter().enumerate() {
                sqlx::query("UPDATE pyo.firewall_rules SET position = $2 WHERE id = $1")
                    .bind(id)
                    .bind(i as i32)
                    .execute(&mut **tx)
                    .await?;
            }
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.updated",
                "info",
                &format!("Reordered the firewall rules of {name}"),
                json!({ "kind": "service", "id": service_id }),
                json!({ "clusterId": cluster_id, "serviceId": service_id }),
            )
            .await?;
            crate::firewall::sync(tx, &cluster_id).await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::RemoveFirewallRule { id } => {
            let row: Option<String> =
                sqlx::query_scalar("SELECT service_id FROM pyo.firewall_rules WHERE id = $1")
                    .bind(&id)
                    .fetch_optional(&mut **tx)
                    .await?;
            let Some(service_id) = row else { return Ok(ok) };
            let (team_id, cluster_id, name) = fw_access(tx, user, &service_id).await?;
            let what = crate::firewall::for_service(tx, &service_id)
                .await?
                .rules
                .into_iter()
                .find(|r| r.id == id)
                .map(|r| crate::firewall::describe(&r))
                .unwrap_or_default();
            sqlx::query("DELETE FROM pyo.firewall_rules WHERE id = $1")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "firewall.rule_removed",
                "info",
                &format!("Removed the firewall rule \"{what}\" from {name}"),
                json!({ "kind": "service", "id": service_id }),
                json!({ "clusterId": cluster_id, "serviceId": service_id }),
            )
            .await?;
            crate::firewall::sync(tx, &cluster_id).await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::SetClusterOriginPull {
            cluster_id,
            certificate_ids,
        } => {
            let team_id = team_of(tx, "clusters", &cluster_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let (name, status): (String, String) =
                sqlx::query_as("SELECT name, status FROM pyo.clusters WHERE id = $1")
                    .bind(&cluster_id)
                    .fetch_one(&mut **tx)
                    .await?;
            let mut ids = certificate_ids;
            ids.sort();
            ids.dedup();
            let certs: Vec<(String, String, bool)> = sqlx::query_as("SELECT name, ca_pem, not_after <= now() FROM pyo.origin_pull_certificates WHERE team_id = $1 AND id = ANY($2)")
                .bind(&team_id)
                .bind(&ids)
                .fetch_all(&mut **tx)
                .await?;
            if certs.len() != ids.len() {
                return Err(ApiError::not_found("Certificate"));
            }
            if let Some((cert, ..)) = certs.iter().find(|c| c.2) {
                return Err(ApiError::conflict(format!(
                    "{cert} has expired, so nothing could connect with it."
                )));
            }
            // Turning it off can wait for the agent; turning it on shouldn't
            // take effect some time later, when nobody's watching.
            if !ids.is_empty() && status != "connected" && status != "degraded" {
                return Err(ApiError::conflict(format!(
                    "{name}'s agent isn't connected. Try again once it is."
                )));
            }
            let ca_pem = certs
                .iter()
                .map(|c| c.1.trim())
                .collect::<Vec<_>>()
                .join("\n");
            let revision = new_id("opr");
            sqlx::query("UPDATE pyo.clusters SET origin_pull = origin_pull || jsonb_build_object('certificateIds', to_jsonb($2::text[]), 'revision', $3::text, 'state', 'applying', 'error', null) WHERE id = $1")
                .bind(&cluster_id)
                .bind(&ids)
                .bind(&revision)
                .execute(&mut **tx)
                .await?;
            deploy::enqueue(tx, &cluster_id, Command::SetOriginPull { ca_pem, revision }).await?;
            let title = if ids.is_empty() {
                format!("Stopped requiring a CDN certificate on {name}")
            } else {
                format!("Required a CDN certificate on {name}")
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "cluster.updated",
                "warning",
                &title,
                json!({ "kind": "cluster", "id": cluster_id, "label": name }),
                json!({ "clusterId": cluster_id }),
            )
            .await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::ReplaceCertificate {
            id,
            certificate,
            private_key,
        } => {
            let team_id = team_of(tx, "certificates", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let p = crate::certs::parse(&certificate, &private_key, now_ms() / 1000)?;
            let users = crate::certs::used_by(tx, &id).await?;
            if let Some((_, host)) = users
                .iter()
                .find(|(_, h)| !crate::certs::covers(&p.hostnames, h))
            {
                return Err(ApiError::bad_request(format!(
                    "The new certificate isn't valid for {host}, which uses this one."
                )));
            }
            let sealed = crate::vault::get()
                .seal_credential(&team_id, &p.key_pem)
                .await
                .map_err(|_| {
                    ApiError::bad_request("Set PYO_SECRET_KEY on the API to store private keys.")
                })?;
            let name: String = sqlx::query_scalar(
                "UPDATE pyo.certificates SET hostnames = $2, issuer = $3, not_before = to_timestamp($4), not_after = to_timestamp($5), fingerprint = $6,
                        chain_pem = $7, key_sealed = $8, warned_days = NULL, updated_at = now() WHERE id = $1 RETURNING name",
            )
            .bind(&id)
            .bind(&p.hostnames)
            .bind(&p.issuer)
            .bind(p.not_before as f64)
            .bind(p.not_after as f64)
            .bind(&p.fingerprint)
            .bind(&p.chain_pem)
            .bind(&sealed)
            .fetch_one(&mut **tx)
            .await?;
            // Services using it get it in place, without a redeploy (a
            // service never deployed gets it with its first deploy).
            let mut services: Vec<String> = users.into_iter().map(|(a, _)| a).collect();
            services.sort();
            services.dedup();
            let mut updated = 0;
            for service_id in services {
                if let Some(c) = crate::routes::changed(tx, &service_id, true).await? {
                    wake.push(c);
                    updated += 1;
                }
            }
            log_activity(
                tx,
                &team_id,
                &user.name,
                "domain.certificate_replaced",
                "info",
                &format!("Replaced certificate {name}"),
                json!({ "kind": "certificate", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(
                json!({ "ok": true, "hostnames": p.hostnames, "warnings": p.warnings, "updated": updated }),
            )
        }
        Op::RemoveCertificate { id } => {
            let team_id = team_of(tx, "certificates", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let users = crate::certs::used_by(tx, &id).await?;
            if !users.is_empty() {
                let hosts: Vec<String> = users.into_iter().map(|(_, h)| h).collect();
                return Err(ApiError::conflict(format!(
                    "It's in use by {}. Switch those domains to another certificate first.",
                    hosts.join(", ")
                )));
            }
            sqlx::query("DELETE FROM pyo.certificates WHERE id = $1")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            Ok(ok)
        }
        Op::RevokeOauthGrant { id } => {
            sqlx::query("DELETE FROM pyo.oauth_grants WHERE id = $1 AND user_id = $2")
                .bind(&id)
                .bind(&user.id)
                .execute(&mut **tx)
                .await?;
            Ok(ok)
        }
        Op::RevokeApiToken { id } => {
            let gone: Option<(String, Option<Vec<String>>)> = sqlx::query_as(
                "DELETE FROM pyo.api_tokens WHERE id = $1 AND user_id = $2 RETURNING name, team_ids",
            )
            .bind(&id)
            .bind(&user.id)
            .fetch_optional(&mut **tx)
            .await?;
            if let Some((name, team_ids)) = gone {
                crate::twofactor::notify_teams_in(
                    tx,
                    user,
                    team_ids.as_deref(),
                    "api_key.revoked",
                    &format!("Revoked API key {name}"),
                )
                .await?;
            }
            Ok(ok)
        }
        Op::SendTestEmail {} => {
            require_admin(user)?;
            let cfg = mail::settings(&s.db)
                .await?
                .ok_or_else(|| ApiError::bad_request("Save the email settings first."))?;
            mail::send(s, &cfg, &user.email, &mail::test(&cfg.link("/")))
                .await
                .map_err(|e| ApiError::bad_request(format!("Couldn't send: {}", smtp_error(&e))))?;
            Ok(json!({ "ok": true, "to": user.email }))
        }
        Op::SetTeamSecurity {
            team_id,
            require_two_factor,
            audit_ips,
        } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            let (was_required, was_ips): (bool, String) = sqlx::query_as(
                "SELECT require_two_factor, audit_ips FROM pyo.teams WHERE id = $1",
            )
            .bind(&team_id)
            .fetch_one(&mut **tx)
            .await?;
            if let Some(req) = require_two_factor.filter(|r| *r != was_required) {
                // Whoever turns it on keeps their way in.
                if req && !crate::twofactor::enabled(&mut **tx, &user.id).await? {
                    return Err(ApiError::bad_request(
                        "Turn on two-factor for your own account first, in your profile.",
                    ));
                }
                sqlx::query("UPDATE pyo.teams SET require_two_factor = $2 WHERE id = $1")
                    .bind(&team_id)
                    .bind(req)
                    .execute(&mut **tx)
                    .await?;
                log_activity(
                    tx,
                    &team_id,
                    &user.name,
                    "team.two_factor_required",
                    "info",
                    if req {
                        "Required two-factor authentication for members"
                    } else {
                        "Stopped requiring two-factor authentication"
                    },
                    json!({ "kind": "team", "id": team_id, "label": "Security" }),
                    json!({}),
                )
                .await?;
            }
            if let Some(ips) = audit_ips.filter(|i| *i != was_ips) {
                let label = match ips.as_str() {
                    "full" => "full addresses",
                    "anonymized" => "anonymized addresses",
                    "none" => "no addresses",
                    _ => {
                        return Err(ApiError::bad_request(
                            "Keep full, anonymized or no addresses.",
                        ));
                    }
                };
                sqlx::query("UPDATE pyo.teams SET audit_ips = $2 WHERE id = $1")
                    .bind(&team_id)
                    .bind(&ips)
                    .execute(&mut **tx)
                    .await?;
                log_activity(
                    tx,
                    &team_id,
                    &user.name,
                    "team.updated",
                    "info",
                    &format!("The audit log keeps {label}"),
                    json!({ "kind": "team", "id": team_id, "label": "Security" }),
                    json!({}),
                )
                .await?;
            }
            Ok(ok)
        }
        Op::SetTeamObservability {
            team_id,
            enabled,
            request_logs,
            ip_mode,
            query_strings,
            request_log_max_mb,
            request_log_max_days,
            analytics_months,
        } => {
            use crate::teamobs::{QueryStrings, ip_label, ip_min, parse_ip, query_label, requested};
            require_role(tx, user, &team_id, Role::Admin).await?;
            let i = crate::teamobs::installation(&s.db).await?;
            let ip = requested(
                ip_mode.as_deref(),
                parse_ip,
                "Visitor IP addresses are \"none\", \"anonymized\", \"full\" or \"default\".",
            )?;
            let qs = requested(
                query_strings.as_deref(),
                QueryStrings::parse,
                "Query strings are \"keep\", \"names\", \"none\" or \"default\".",
            )?;
            // Never more than the installation allows: nobody should think
            // more is kept than is.
            if let Some(Some(m)) = ip
                && ip_min(m, i.max_ip_mode) != m
            {
                return Err(ApiError::bad_request(format!(
                    "This installation's limit for visitor IP addresses is \"{}\". Pick that or less.",
                    ip_label(i.max_ip_mode)
                )));
            }
            if let Some(Some(q)) = qs
                && q.min(i.max_query_strings) != q
            {
                return Err(ApiError::bad_request(format!(
                    "This installation's limit for query strings is \"{}\". Pick that or less.",
                    query_label(i.max_query_strings)
                )));
            }
            let (mb_range, days_range) = (pyo_proto::traffic::MAX_MB_RANGE, pyo_proto::traffic::MAX_DAYS_RANGE);
            if request_log_max_mb.is_some_and(|mb| !(mb_range.0..=mb_range.1).contains(&mb)) {
                return Err(ApiError::bad_request("Request logs keep 100 MB to 20 GB per cluster."));
            }
            if request_log_max_days.is_some_and(|d| !(days_range.0..=days_range.1).contains(&d)) {
                return Err(ApiError::bad_request("Request logs keep 1 to 31 days."));
            }
            let was = crate::teamobs::choices(&mut **tx, std::slice::from_ref(&team_id))
                .await?
                .remove(&team_id)
                .unwrap_or_default();
            let target = json!({ "kind": "team", "id": team_id, "label": "Observability" });
            let mut changes: Vec<String> = vec![];
            if let Some(on) = enabled.filter(|on| Some(*on) != was.on) {
                sqlx::query("UPDATE pyo.teams SET observability_on = $2 WHERE id = $1")
                    .bind(&team_id)
                    .bind(on)
                    .execute(&mut **tx)
                    .await?;
                changes.push((if on { "Turned observability on" } else { "Turned observability off" }).to_owned());
            }
            if let Some(on) = request_logs.filter(|on| Some(*on) != was.request_logs) {
                sqlx::query("UPDATE pyo.teams SET request_logs_on = $2 WHERE id = $1")
                    .bind(&team_id)
                    .bind(on)
                    .execute(&mut **tx)
                    .await?;
                changes.push((if on { "Turned request logs on" } else { "Turned request logs off" }).to_owned());
            }
            if let Some(m) = ip.filter(|m| *m != was.ip_mode) {
                sqlx::query("UPDATE pyo.teams SET ip_mode = $2 WHERE id = $1")
                    .bind(&team_id)
                    .bind(m.map(crate::teamobs::ip_str))
                    .execute(&mut **tx)
                    .await?;
                changes.push(match m {
                    None => "Visitor IP addresses follow the installation's default".into(),
                    Some(m) => format!("Visitor IP addresses: {}", ip_label(m)),
                });
            }
            if let Some(q) = qs.filter(|q| *q != was.query_strings) {
                sqlx::query("UPDATE pyo.teams SET query_strings = $2 WHERE id = $1")
                    .bind(&team_id)
                    .bind(q.map(QueryStrings::as_str))
                    .execute(&mut **tx)
                    .await?;
                changes.push(match q {
                    None => "Query strings follow the installation's default".into(),
                    Some(q) => format!("Query strings: {}", query_label(q)),
                });
            }
            if request_log_max_mb.is_some() || request_log_max_days.is_some() {
                let prefs: Value = sqlx::query_scalar("SELECT preferences FROM pyo.teams WHERE id = $1")
                    .bind(&team_id)
                    .fetch_one(&mut **tx)
                    .await?;
                let (mb, days) = pyo_proto::traffic::limits_from(&prefs);
                let (new_mb, new_days) = (request_log_max_mb.unwrap_or(mb), request_log_max_days.unwrap_or(days));
                if (new_mb, new_days) != (mb, days) || prefs["requestLogs"].is_null() {
                    sqlx::query("UPDATE pyo.teams SET preferences = preferences || jsonb_build_object('requestLogs', $2::jsonb) WHERE id = $1")
                        .bind(&team_id)
                        .bind(json!({ "maxMb": new_mb, "maxDays": new_days }))
                        .execute(&mut **tx)
                        .await?;
                    let size = if new_mb < 1024 { format!("{new_mb} MB") } else { format!("{} GB", new_mb as f64 / 1024.0) };
                    changes.push(format!("Request logs keep {size} or {new_days} days per cluster"));
                }
            }
            if let Some(m) = analytics_months {
                let installation = crate::retention::load(&s.db).await?;
                crate::retention::check_team_months(m, &installation).map_err(ApiError::bad_request)?;
                let before: Option<i16> = sqlx::query_scalar("SELECT analytics_months FROM pyo.teams WHERE id = $1")
                    .bind(&team_id)
                    .fetch_one(&mut **tx)
                    .await?;
                let after = (m != 0).then_some(i16::from(m));
                if before != after {
                    sqlx::query("UPDATE pyo.teams SET analytics_months = $2 WHERE id = $1")
                        .bind(&team_id)
                        .bind(after)
                        .execute(&mut **tx)
                        .await?;
                    changes.push(match after {
                        Some(m) => format!("Analytics are kept {m} months"),
                        None => "Analytics are kept as long as the installation keeps them".into(),
                    });
                }
            }
            for title in &changes {
                log_activity(tx, &team_id, &user.name, "team.updated", "info", title, target.clone(), json!({}))
                    .await?;
            }
            if let Some(on) = enabled {
                // Its clusters' agents follow at their next heartbeat, their
                // traffic stores with Pyo's next context.
                s.observability.set_team_on(&team_id, on).await;
            }
            Ok(ok)
        }
        Op::UpdateMemberRole { id, role } => {
            let team_id = team_of(tx, "members", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            parse_role(&role)?;
            let current: String = sqlx::query_scalar("SELECT role FROM pyo.members WHERE id = $1")
                .bind(&id)
                .fetch_one(&mut **tx)
                .await?;
            if current == "owner" || role == "owner" {
                return Err(ApiError::bad_request(
                    "Ownership can't be changed here yet.",
                ));
            }
            sqlx::query("UPDATE pyo.members SET role = $2 WHERE id = $1")
                .bind(&id)
                .bind(&role)
                .execute(&mut **tx)
                .await?;
            if current != role {
                let email: String = sqlx::query_scalar("SELECT email FROM pyo.members WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
                log_activity(
                    tx,
                    &team_id,
                    &user.name,
                    "member.role_changed",
                    "info",
                    &format!("Changed the role of {email} from {current} to {role}"),
                    json!({ "kind": "member", "id": id, "label": email }),
                    json!({}),
                )
                .await?;
            }
            Ok(ok)
        }
        Op::ResetMemberSignIn { id } => {
            let team_id = team_of(tx, "members", &id).await?;
            require_role(tx, user, &team_id, Role::Owner).await?;
            let (user_id, email, status): (Option<String>, String, String) =
                sqlx::query_as("SELECT user_id, email, status FROM pyo.members WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            let Some(user_id) = user_id.filter(|_| status == "active") else {
                return Err(ApiError::bad_request(
                    "They haven't joined yet. Send the invite again instead.",
                ));
            };
            if user_id == user.id {
                return Err(ApiError::bad_request(
                    "That's you. Change your password in your profile.",
                ));
            }
            let token = crate::recovery::new_link(tx, &user_id).await?;
            let path = crate::recovery::link_path(&token);
            log_activity(
                tx,
                &team_id,
                &user.name,
                "member.sign_in_reset",
                "info",
                &format!("Reset the sign-in of {email}"),
                json!({ "kind": "member", "id": id, "label": email }),
                json!({}),
            )
            .await?;
            if let Some(cfg) = mail::settings(&s.db).await? {
                let team: String = sqlx::query_scalar("SELECT name FROM pyo.teams WHERE id = $1")
                    .bind(&team_id)
                    .fetch_one(&mut **tx)
                    .await?;
                let message = mail::sign_in_link(
                    &cfg.link(&path),
                    crate::recovery::LINK_MINUTES,
                    Some((&user.name, &team)),
                );
                return match mail::send(s, &cfg, &email, &message).await {
                    Ok(()) => Ok(json!({ "ok": true, "emailed": true })),
                    Err(e) => Err(ApiError::bad_request(format!(
                        "The email to {email} didn't send ({}). Try again.",
                        smtp_error(&e)
                    ))),
                };
            }
            if !crate::recovery::owner_may_see(tx, &user_id, &team_id).await? {
                return Err(ApiError::bad_request(format!(
                    "Email isn't set up, so the link can't reach {email}. An admin can set it up in Settings, under Email."
                )));
            }
            Ok(json!({ "ok": true, "emailed": false, "link": path }))
        }
        Op::RemoveMember { id } => {
            let team_id = team_of(tx, "members", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let role: String = sqlx::query_scalar("SELECT role FROM pyo.members WHERE id = $1")
                .bind(&id)
                .fetch_one(&mut **tx)
                .await?;
            if role == "owner" {
                return Err(ApiError::bad_request("The owner can't be removed."));
            }
            let (email, status): (String, String) =
                sqlx::query_as("DELETE FROM pyo.members WHERE id = $1 RETURNING email, status")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "member.removed",
                "warning",
                &if status == "invited" {
                    format!("Revoked the invite of {email}")
                } else {
                    format!("Removed {email}")
                },
                json!({ "kind": "member", "id": id, "label": email }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }

        // ── Projects ──
        Op::ImportCompose {
            team_id,
            cluster_id,
            project_id,
            plan,
        } => {
            require_role(tx, user, &team_id, Role::Developer).await?;
            if plan.services.is_empty() || plan.services.len() > 40 {
                return Err(ApiError::bad_request(
                    "A Compose import has 1 to 40 services.",
                ));
            }
            for svc in &plan.services {
                require_dns_label(&svc.name, "Service name")?;
                if svc.source.kind == "git" && svc.source.repo_url.trim().is_empty() {
                    return Err(ApiError::bad_request(format!(
                        "{} is built from source: import from its repository, or give it an image.",
                        svc.name
                    )));
                }
            }
            let cluster_id = match cluster_id.filter(|c| !c.is_empty()) {
                Some(c) => c,
                None => sqlx::query_scalar::<_, Option<String>>(
                    "SELECT default_cluster_id FROM pyo.teams WHERE id = $1",
                )
                .bind(&team_id)
                .fetch_one(&mut **tx)
                .await?
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "This team has no cluster to deploy to. Add a server first.",
                    )
                })?,
            };
            if team_of(tx, "clusters", &cluster_id).await? != team_id {
                return Err(ApiError::not_found("Cluster"));
            }
            // The project: given, or made with a free namespace.
            let project_id = match project_id.filter(|p| !p.is_empty()) {
                Some(p) => {
                    if team_of(tx, "projects", &p).await? != team_id {
                        return Err(ApiError::not_found("Project"));
                    }
                    p
                }
                None => {
                    let base = crate::compose::dns_name(
                        if plan.project.namespace.is_empty() {
                            &plan.project.name
                        } else {
                            &plan.project.namespace
                        },
                        40,
                    );
                    let namespace = free_namespace(tx, &team_id, &base).await?;
                    let id = new_id("prj");
                    let name = if plan.project.name.trim().is_empty() {
                        namespace.clone()
                    } else {
                        plan.project.name.trim().chars().take(60).collect()
                    };
                    create_project(
                        tx,
                        user,
                        &id,
                        &team_id,
                        &name,
                        &namespace,
                        "Imported from Docker Compose",
                    )
                    .await?;
                    id
                }
            };
            // Each service, in the plan's order (dependencies first).
            let now = pyo_proto::now_ms();
            let mut made = vec![];
            for svc in &plan.services {
                let id = new_id("svc");
                let deployment_id = new_id("dpl");
                let service = crate::compose::service_spec(
                    svc,
                    Some(&plan.project.file),
                    &id,
                    &team_id,
                    &project_id,
                    &cluster_id,
                    now,
                    &new_id,
                );
                let volumes = crate::compose::volume_specs(svc, &new_id);
                create_service(
                    tx,
                    user,
                    service,
                    Some(&deployment_id),
                    volumes,
                    vec![],
                    wake,
                    None,
                )
                .await?;
                if let Some(cdn) = &svc.behind_cdn {
                    nested(
                        s,
                        tx,
                        user,
                        Op::SetServiceBehindCdn {
                            service_id: id.clone(),
                            cdn: Some(cdn.clone()),
                        },
                        wake,
                    )
                    .await?;
                }
                made.push(json!({ "name": svc.name, "id": id, "deploymentId": deployment_id }));
            }
            Ok(json!({ "ok": true, "projectId": project_id, "services": made }))
        }
        Op::SyncCompose {
            project_id,
            cluster_id,
            plan,
            prune,
            confirm,
        } => {
            crate::compose_sync::apply(
                s,
                tx,
                user,
                &project_id,
                cluster_id,
                plan,
                prune,
                confirm,
                wake,
            )
            .await
        }
        Op::CreateProject {
            id,
            team_id,
            name,
            namespace,
            description,
        } => {
            create_project(tx, user, &id, &team_id, &name, &namespace, &description).await?;
            Ok(ok)
        }
        Op::UpdateProject {
            id,
            name,
            description,
        } => {
            let team_id = team_of(tx, "projects", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            if let Some(n) = name {
                let n = require_text(&n, "Project name", 60)?;
                sqlx::query("UPDATE pyo.projects SET name = $2, updated_at = now() WHERE id = $1")
                    .bind(&id)
                    .bind(n)
                    .execute(&mut **tx)
                    .await?;
            }
            if let Some(d) = description {
                sqlx::query(
                    "UPDATE pyo.projects SET description = $2, updated_at = now() WHERE id = $1",
                )
                .bind(&id)
                .bind(d.trim())
                .execute(&mut **tx)
                .await?;
            }
            Ok(ok)
        }
        Op::DeletePreview { id } => crate::previews::delete(tx, user, &id, wake).await,
        Op::RedeployPreview { id } => crate::previews::redeploy(tx, user, &id).await,
        Op::SetClusterPreviewDomain { id, domain } => {
            crate::previews::domain::set(tx, user, &id, domain.as_deref()).await
        }
        Op::SetProjectIsolation { id, isolate } => {
            let team_id = team_of(tx, "projects", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let (name, namespace): (String, String) = sqlx::query_as("UPDATE pyo.projects SET network_isolation = $2, updated_at = now() WHERE id = $1 RETURNING name, namespace")
                .bind(&id)
                .bind(isolate)
                .fetch_one(&mut **tx)
                .await?;
            // Every cluster its services run on.
            let clusters: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT cluster_id FROM pyo.services WHERE project_id = $1",
            )
            .bind(&id)
            .fetch_all(&mut **tx)
            .await?;
            for c in &clusters {
                deploy::enqueue(
                    tx,
                    c,
                    Command::SetIsolation {
                        namespace: namespace.clone(),
                        isolate,
                    },
                )
                .await?;
            }
            let title = if isolate {
                format!("Isolated {name}'s network")
            } else {
                format!("Opened {name}'s network to other projects")
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "project.network",
                "info",
                &title,
                json!({ "kind": "project", "id": id, "label": name }),
                json!({ "projectId": id }),
            )
            .await?;
            Ok(ok)
        }
        Op::RotateDataKey { team_id } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            let resealed = crate::vault::get().rotate(&team_id).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "security.key_rotated",
                "info",
                "Rotated the team's encryption key",
                json!({ "kind": "team", "id": team_id, "label": "Team" }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "resealed": resealed }))
        }
        Op::DeleteProject { id, delete_volumes } => {
            let team_id = team_of(tx, "projects", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            crate::git::queue_sync_team(tx, &team_id).await?;
            let (namespace, name): (String, String) =
                sqlx::query_as("SELECT namespace, name FROM pyo.projects WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            // Their previews' pull requests say they're removed.
            let pulls: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT p.pull_id FROM pyo.previews p JOIN pyo.services a ON a.id = p.service_id WHERE a.project_id = $1",
            )
            .bind(&id)
            .fetch_all(&mut **tx)
            .await?;
            for p in pulls {
                crate::jobs::enqueue(&mut **tx, "preview.report", json!({ "pullId": p })).await?;
            }
            // Its services go first, each on its cluster (the agent runs a
            // namespace's deletions in order: services, volumes, namespace).
            let services: Vec<(String, String)> = sqlx::query_as(
                "SELECT id, cluster_id FROM pyo.services WHERE project_id = $1 ORDER BY id",
            )
            .bind(&id)
            .fetch_all(&mut **tx)
            .await?;
            // Their deploys that haven't reached the agent are withdrawn.
            sqlx::query(
                "UPDATE pyo.commands SET status = 'failed', done_at = now(), result = '{\"ok\":false,\"message\":\"Cancelled\",\"logs\":[]}'
                  WHERE status = 'pending' AND command->>'kind' = 'deploy'
                    AND command->>'deploymentId' IN (SELECT d.id FROM pyo.deployments d JOIN pyo.services a ON a.id = d.service_id WHERE a.project_id = $1)",
            )
            .bind(&id)
            .execute(&mut **tx)
            .await?;
            for (service_id, cluster_id) in &services {
                let service = service_ref(tx, service_id).await?;
                deploy::enqueue(tx, cluster_id, Command::DeleteService(service)).await?;
                wake.push(cluster_id.clone());
            }
            // Its volumes: deleted (each on its cluster), or kept.
            let volumes =
                crate::volumes::project_deleted(tx, &id, &namespace, delete_volumes).await?;
            // The rows go now: its services' with it, their volumes detached.
            sqlx::query("DELETE FROM pyo.projects WHERE id = $1")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            // Its namespace goes too, on each of the team's clusters that has
            // it (the agent deletes only this project's, and keeps one that
            // still has volumes; the last of them deleted lets it go).
            let clusters: Vec<String> = sqlx::query_scalar("SELECT id FROM pyo.clusters WHERE team_id = $1 AND last_seen_at IS NOT NULL ORDER BY id").bind(&team_id).fetch_all(&mut **tx).await?;
            for c in clusters {
                deploy::enqueue(
                    tx,
                    &c,
                    Command::DeleteNamespace {
                        namespace: namespace.clone(),
                        project_id: id.clone(),
                    },
                )
                .await?;
                wake.push(c);
            }
            let title = match (volumes.len(), delete_volumes) {
                (0, _) if !services.is_empty() => {
                    format!("Deleted project {name} and its services")
                }
                (0, _) => format!("Deleted project {name}"),
                (_, true) => format!("Deleted project {name} and its volumes"),
                (_, false) => format!(
                    "Deleted project {name}. Kept its volumes {}",
                    volumes.join(", ")
                ),
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "project.deleted",
                "warning",
                &title,
                json!({ "kind": "project", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(
                json!({ "ok": true, "services": services.len(), "volumes": volumes, "volumesDeleted": delete_volumes }),
            )
        }

        // ── Services ──
        Op::CreateService {
            service,
            deployment_id,
            volumes,
            databases,
            confirm,
            upload_id,
        } => {
            let id = service["id"].as_str().unwrap_or("").to_owned();
            tailnet_domains_ok(
                s,
                service["clusterId"].as_str().unwrap_or(""),
                &service["domains"],
            )
            .await?;
            let mut service = service;
            fill_in_source(&mut service).await;
            create_service(
                tx,
                user,
                service,
                Some(&deployment_id),
                volumes,
                databases,
                wake,
                upload_id.as_deref(),
            )
            .await?;
            Ok(with_warning(
                ok,
                deploy_warning(tx, &id, Some(0), confirm).await?,
            ))
        }
        Op::SaveService {
            service,
            deployment_id,
            trigger,
            confirm,
        } => {
            let id = service["id"].as_str().unwrap_or("").to_owned();
            let team_id = team_of(tx, "services", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let (old_name, current, old_spec, pending): (String, Option<String>, Value, bool) =
                sqlx::query_as("SELECT name, current_deployment_id, spec, pending_changes FROM pyo.services WHERE id = $1").bind(&id).fetch_one(&mut **tx).await?;
            // A preview's copy follows the service it previews.
            if crate::splits::is_copy(tx, &id).await? {
                return Err(ApiError::conflict(
                    "This is the new version of a split. Change the service itself. It gets the change once the split ends and it's deployed.",
                ));
            }
            if crate::previews::is_copy(&mut **tx, &id).await? {
                return Err(ApiError::conflict(
                    "This is a preview. Change the service it previews: the next push brings the change here.",
                ));
            }
            // The dashboard never gets secret values back, so a secret it
            // sends without one keeps the stored (sealed) value.
            let mut service = service;
            // A value sent back as a read showed it hidden (•••) keeps the
            // saved one. It's never stored as the value.
            let mut unhidden = crate::masked::keep_hidden_env(&mut service, &old_spec).await?;
            unhidden.extend(keep_secret_values(&mut service, &old_spec));
            // And the same for the previews' variables.
            if service["previews"].is_object() {
                unhidden.extend(keep_secret_values(
                    &mut service["previews"],
                    &old_spec["previews"],
                ));
            }
            if !unhidden.is_empty() {
                // Same as revealing it, for the whole team: admins, logged.
                if require_role(tx, user, &team_id, Role::Admin).await.is_err() {
                    return Err(ApiError::forbidden(format!(
                        "Only admins can make {} visible. Enter a new value to make it plain.",
                        unhidden.join(", ")
                    )));
                }
                let project_id: String =
                    sqlx::query_scalar("SELECT project_id FROM pyo.services WHERE id = $1")
                        .bind(&id)
                        .fetch_one(&mut **tx)
                        .await?;
                for key in &unhidden {
                    log_activity(
                        tx,
                        &team_id,
                        &user.name,
                        "secret.revealed",
                        "warning",
                        &format!("Made {key} of {old_name} visible"),
                        json!({ "kind": "service", "id": id, "label": old_name }),
                        json!({ "projectId": project_id, "serviceId": id }),
                    )
                    .await?;
                }
            }
            let mut spec = service_spec_from(&service);
            // Where it came from stays, and a secret field's value never does.
            crate::template_source::keep_record(&mut spec, &old_spec);
            // Which registry its image comes from, and with which login. A
            // label sent by a client, or saved by an older Pyo, is redone.
            crate::registry::label_source(tx, &team_id, &mut spec).await?;
            crate::template_source::scrub_fields(&mut spec);
            // What it remembers of the Compose file it was made from stays
            // when a client leaves it out.
            if spec.get("compose").is_none_or(Value::is_null)
                && let Some(c) = old_spec.get("compose").filter(|c| c.is_object())
            {
                spec["compose"] = c.clone();
            }
            // Autoscaling has its own op: a save from a tab that hasn't seen
            // the latest setting can't change it, or the size it manages.
            match old_spec.get("autoscale") {
                Some(a) => {
                    spec["autoscale"] = a.clone();
                    spec["replicas"] = old_spec["replicas"].clone();
                }
                None => {
                    if let Some(o) = spec.as_object_mut() {
                        o.remove("autoscale");
                    }
                }
            }
            // Cron jobs have their own ops too.
            match old_spec.get("cronJobs") {
                Some(jobs) => spec["cronJobs"] = jobs.clone(),
                None => {
                    if let Some(o) = spec.as_object_mut() {
                        o.remove("cronJobs");
                    }
                }
            }
            crate::placement::normalize(&mut spec)?;
            crate::outbound_server::normalize(&mut spec, Some(&old_spec))?;
            validate_service_spec(&mut spec, &old_spec)?;
            crate::previews::check_settings(&mut spec)?;
            let placed = crate::placement::Placement::of(&spec);
            let placement_changed = placed != crate::placement::Placement::of(&old_spec);
            // Only a change of GPUs is checked against the cluster: a save
            // of anything else shouldn't fail because a server is down.
            let gpu_changed = spec["resources"]["gpu"] != old_spec["resources"]["gpu"];
            if gpu_changed || placement_changed {
                let cluster_id: String =
                    sqlx::query_scalar("SELECT cluster_id FROM pyo.services WHERE id = $1")
                        .bind(&id)
                        .fetch_one(&mut **tx)
                        .await?;
                if gpu_changed {
                    gpu_ok(tx, &cluster_id, &spec).await?;
                }
                // Where it runs: a server picked has to be able to run it.
                // Room counts only when that's what changed.
                if placement_changed || !placed.any() {
                    crate::placement::check(tx, &cluster_id, Some(&id), &spec, placement_changed)
                        .await?;
                }
            }
            // Where its outbound traffic leaves from is up to admins, as in
            // setServiceOutbound.
            let outbound_changed =
                crate::outbound_server::of(&spec) != crate::outbound_server::of(&old_spec);
            if outbound_changed {
                require_role(tx, user, &team_id, Role::Admin).await?;
                let cluster_id: String =
                    sqlx::query_scalar("SELECT cluster_id FROM pyo.services WHERE id = $1")
                        .bind(&id)
                        .fetch_one(&mut **tx)
                        .await?;
                crate::outbound_server::check(tx, &cluster_id, &spec, crate::outbound_server::of(&old_spec).as_ref()).await?;
            }
            github_source_ok(tx, &team_id, &spec).await?;
            crate::git::source_ok(tx, &team_id, &spec).await?;
            crate::git::queue_sync_for(tx, &[&old_spec["source"], &spec["source"]]).await?;
            crate::certs::domains_ok(tx, &team_id, &spec).await?;
            let on: String = sqlx::query_scalar("SELECT cluster_id FROM pyo.services WHERE id = $1")
                .bind(&id)
                .fetch_one(&mut **tx)
                .await?;
            domains_unique(tx, &team_id, &id, &on, &mut spec, &old_spec).await?;
            tailnet_domains_ok(s, &on, &spec["domains"]).await?;
            crate::routes::rules_ok(tx, &on, &spec, &old_spec).await?;
            let cluster_id: String =
                sqlx::query_scalar("SELECT cluster_id FROM pyo.services WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            deploy::new_ports_ok(tx, &cluster_id, &port_list(&spec), &port_list(&old_spec)).await?;
            ports_unique(tx, &team_id, &id, &cluster_id, &spec).await?;
            let name = spec["name"].as_str().unwrap_or("").to_owned();
            let name = name.as_str();
            if name != old_name && current.is_some() {
                return Err(ApiError::bad_request(
                    "A deployed service can't be renamed yet, because its name is in use on the cluster.",
                ));
            }
            // Settings that don't change what runs need no redeploy, and nor
            // do domains and where it runs: they go live in place (routes.rs,
            // placement.rs), and a port's exposure "http" only says a domain
            // uses it.
            let rollout = |v: &Value| {
                let mut v = v.clone();
                if let Some(o) = v.as_object_mut() {
                    o.remove("description");
                    o.remove("autoRollback");
                    o.remove("compose");
                    o.remove("domains");
                    // Goes live with the domains (routes.rs).
                    o.remove("requestTimeout");
                    // Where it runs changes in place (placement.rs).
                    o.remove("placement");
                    o.remove("servers");
                    o.remove("serverTags");
                    // So does where its traffic leaves (outbound_server.rs).
                    o.remove("outbound");
                    if let Some(src) = o.get_mut("source").and_then(|x| x.as_object_mut()) {
                        src.remove("autoDeploy");
                        // An image's registry labels: deploys pick the login
                        // by its host.
                        if src.get("type") == Some(&json!("image")) {
                            src.remove("registryId");
                            src.remove("private");
                        }
                    }
                    for p in o
                        .get_mut("ports")
                        .and_then(Value::as_array_mut)
                        .into_iter()
                        .flatten()
                    {
                        if p["exposure"] == json!("http") {
                            p["exposure"] = json!("internal");
                        }
                    }
                }
                v
            };
            let domains_changed = crate::routes::differ(&spec["domains"], &old_spec["domains"])
                || crate::routes::request_timeout(&spec)
                    != crate::routes::request_timeout(&old_spec);
            // Compared in the clear: sealing the same value twice differs.
            // Only what the user sets counts, never what the API shows.
            let (mut a, mut b) = (spec.clone(), service_spec_from(&old_spec));
            crate::vault::get().open_env(&mut a).await?;
            crate::vault::get().open_env(&mut b).await?;
            let changed = rollout(&a) != rollout(&b);
            crate::vault::get().seal_env(&team_id, &mut spec).await?;
            sqlx::query("UPDATE pyo.services SET spec = $2, name = $3, pending_changes = $4, updated_at = now() WHERE id = $1")
                .bind(&id)
                .bind(&spec)
                .bind(name)
                .bind(deployment_id.is_none() && (pending || changed))
                .execute(&mut **tx)
                .await?;
            // A hostname it held that other services still route paths of:
            // one of those takes it over, with its DNS record (so it isn't
            // forgotten below).
            let gone = crate::paths::held_and_gone(&old_spec, &spec);
            wake.extend(crate::paths::settle(tx, &team_id, &id, &gone).await?);
            crate::cloudflare::forget_removed(tx, &id, &spec).await?;
            // Proof records Pyo made for domains the team no longer has.
            if crate::verify_domains() {
                let gone = crate::cloudflare::removed_hosts(&old_spec, &spec);
                let gone = crate::paths::unused(tx, &team_id, &gone).await?;
                crate::cloudflare::proofs_after_removal(tx, &team_id, &gone).await?;
            }
            // A new placement goes live now; with a deploy, it goes out with it.
            if placement_changed {
                if deployment_id.is_none()
                    && let Some(c) = crate::placement::go_live(tx, &id, &spec).await?
                {
                    wake.push(c);
                }
                let project_id: String =
                    sqlx::query_scalar("SELECT project_id FROM pyo.services WHERE id = $1")
                        .bind(&id)
                        .fetch_one(&mut **tx)
                        .await?;
                log_activity(
                    tx,
                    &team_id,
                    &user.name,
                    "service.updated",
                    "info",
                    &format!("Changed where {name} runs"),
                    json!({ "kind": "service", "id": id, "label": name }),
                    json!({ "projectId": project_id, "serviceId": id }),
                )
                .await?;
                // Its previews run where it does.
                if deployment_id.is_none() {
                    crate::previews::placement_changed(tx, &id, wake).await?;
                }
            }
            // And a new outbound server.
            let mut outbound_warning = None;
            if outbound_changed {
                outbound_warning = crate::outbound_server::changed(tx, user, &id, &spec, deployment_id.is_none(), wake).await?;
            }
            // Its previews follow the settings (and the repository).
            crate::previews::settings_saved(tx, &id, &old_spec, &spec).await?;
            // New domains go live now; with a deploy, they go out with it.
            if domains_changed
                && let Some(c) = crate::routes::changed(tx, &id, deployment_id.is_none()).await?
            {
                wake.push(c);
            }
            let mut deployed = None;
            if let Some(dep) = deployment_id {
                client_id(&dep, "dpl")?;
                let trigger = trigger.unwrap_or_else(|| "config_change".into());
                let c = deploy::create(
                    tx,
                    DeployRequest {
                        deployment_id: &dep,
                        service_id: &id,
                        trigger: &trigger,
                        actor: &user.name,
                        rollback_of: None,
                        retry_of: None,
                        promote: None,
                        commit: None,
                        upload: None,
                        reference: None,
                    },
                )
                .await?;
                wake.push(c);
                deployed = Some(dep);
            }
            let said = match &deployed {
                Some(dep) => deploy::warning_of(tx, dep).await?,
                None => None,
            };
            Ok(with_warning(
                ok,
                deploy::join_warnings(
                    deploy_warning(tx, &id, Some(set_replicas(&old_spec)), confirm)
                        .await?
                        .into_iter()
                        .chain(said)
                        .chain(outbound_warning),
                ),
            ))
        }
        Op::DeleteService { id, delete_volumes } => {
            let team_id = team_of(tx, "services", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let service = service_ref(tx, &id).await?;
            // Its volumes: deleted once its objects are gone, or kept, detached.
            let volumes: Vec<String> = if delete_volumes {
                crate::volumes::delete_with_service(tx, user, &team_id, &id).await?
            } else {
                sqlx::query_scalar("SELECT data->>'name' FROM pyo.volumes WHERE service_id = $1 ORDER BY data->>'name'").bind(&id).fetch_all(&mut **tx).await?
            };
            crate::splits::lock(tx, &id).await?;
            let (cluster_id, name, project_id): (String, String, String) = sqlx::query_as(
                "SELECT cluster_id, name, project_id FROM pyo.services WHERE id = $1",
            )
            .bind(&id)
            .fetch_one(&mut **tx)
            .await?;
            // The agent removes the objects; the row goes when it reports back.
            let source: Value = sqlx::query_scalar(
                "UPDATE pyo.services SET deleting = true, delete_error = NULL WHERE id = $1 RETURNING coalesce(spec->'source', 'null')",
            )
            .bind(&id)
            .fetch_one(&mut **tx)
            .await?;
            let spec: Value = sqlx::query_scalar("SELECT spec FROM pyo.services WHERE id = $1")
                .bind(&id)
                .fetch_one(&mut **tx)
                .await?;
            // Hostnames it held that other services route paths of: one of
            // those takes each over, with its DNS record.
            let held = crate::paths::held_and_gone(&spec, &json!({}));
            wake.extend(crate::paths::settle(tx, &team_id, &id, &held).await?);
            // Proof records Pyo made for its domains the team no longer has.
            if crate::verify_domains() {
                let gone = crate::cloudflare::removed_hosts(&spec, &json!({}));
                let gone = crate::paths::unused(tx, &team_id, &gone).await?;
                crate::cloudflare::proofs_after_removal(tx, &team_id, &gone).await?;
            }
            // Its repository's webhook goes when no other service follows it.
            crate::git::queue_sync_for(tx, &[&source]).await?;
            // Its previews go with it (or, for a preview's copy, its preview).
            crate::previews::service_deleted(tx, &id, wake).await?;
            crate::splits::service_deleted(tx, &id, wake).await?;
            sqlx::query("UPDATE pyo.deployments SET status = 'cancelled', finished_at = now() WHERE service_id = $1 AND status NOT IN ('succeeded', 'failed', 'cancelled')")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            let waf: Value = sqlx::query_scalar("SELECT waf FROM pyo.services WHERE id = $1")
                .bind(&id)
                .fetch_one(&mut **tx)
                .await?;
            // Never on its cluster (no command for it ever queued, so its
            // namespace may not even be there): gone now, no agent needed.
            let reached = reached_cluster(tx, &id).await?;
            if reached {
                deploy::enqueue(tx, &cluster_id, Command::DeleteService(service)).await?;
            } else {
                crate::volumes::service_deleted(tx, &cluster_id, &id, true).await?;
                sqlx::query("DELETE FROM pyo.services WHERE id = $1 AND deleting")
                    .bind(&id)
                    .execute(&mut **tx)
                    .await?;
            }
            // The last service there with its WAF on: the WAF's engine goes too.
            if crate::waf::is_on(&waf) && !crate::waf::wanted(tx, &cluster_id).await? {
                crate::firewall::sync(tx, &cluster_id).await?;
            }
            // The last static site there: pyo-static goes too, after it.
            crate::sites::sync(tx, &cluster_id).await?;
            let titles = delete_titles(&name, &volumes, delete_volumes);
            // "Deleting …" until the agent says it's gone (service_delete_finished).
            let (title, context) = if reached {
                (
                    titles.doing,
                    json!({ "projectId": project_id, DONE_TITLE: titles.done }),
                )
            } else {
                (titles.done, json!({ "projectId": project_id }))
            };
            log_activity(
                tx,
                &team_id,
                &user.name,
                "service.deleted",
                "warning",
                &title,
                json!({ "kind": "service", "id": id, "label": name }),
                context,
            )
            .await?;
            wake.push(cluster_id);
            Ok(json!({ "ok": true, "volumes": volumes, "volumesDeleted": delete_volumes, "deleted": !reached }))
        }
        Op::Deploy {
            service_id,
            deployment_id,
            trigger,
            rollback_of,
            retry_of,
            upload_id,
            reference,
        } => {
            client_id(&deployment_id, "dpl")?;
            if upload_id.is_some() && (rollback_of.is_some() || retry_of.is_some()) {
                return Err(ApiError::bad_request(
                    "An upload deploys on its own, not with a rollback or retry.",
                ));
            }
            let team_id = team_of(tx, "services", &service_id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let trigger = match trigger.as_str() {
                "manual" | "redeploy" | "rollback" | "retry" | "config_change" => trigger,
                _ => "manual".into(),
            };
            let c = deploy::create(
                tx,
                DeployRequest {
                    deployment_id: &deployment_id,
                    service_id: &service_id,
                    trigger: &trigger,
                    actor: &user.name,
                    rollback_of: rollback_of.as_deref(),
                    retry_of: retry_of.as_deref(),
                    promote: None,
                    commit: None,
                    upload: upload_id.as_deref(),
                    reference: reference.as_deref(),
                },
            )
            .await?;
            wake.push(c);
            // Replicas that don't fit, and what the deploy itself says (a
            // tag an older agent runs as a server has it).
            let warning = deploy::join_warnings(
                deploy_warning(tx, &service_id, None, false)
                    .await?
                    .into_iter()
                    .chain(deploy::warning_of(tx, &deployment_id).await?),
            );
            Ok(with_warning(ok, warning))
        }
        Op::StartSplit {
            service_id,
            percent,
            commit,
            reference,
        } => {
            crate::splits::start(
                tx,
                user,
                &service_id,
                percent,
                commit.as_deref(),
                reference.as_deref(),
                wake,
            )
            .await
        }
        Op::SetSplit {
            service_id,
            percent,
        } => crate::splits::set(tx, user, &service_id, percent, wake).await,
        Op::StopSplit { service_id } => crate::splits::stop(tx, user, &service_id, wake).await,
        Op::FinishSplit { service_id } => crate::splits::finish(tx, user, &service_id, wake).await,
        Op::Cancel { deployment_id } => {
            let team_id = team_of(tx, "deployments", &deployment_id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let (status, cluster_id): (String, String) =
                sqlx::query_as("SELECT status, cluster_id FROM pyo.deployments WHERE id = $1")
                    .bind(&deployment_id)
                    .fetch_one(&mut **tx)
                    .await?;
            if deploy::is_final(&status) {
                return Err(ApiError::conflict("This deployment already finished."));
            }
            deploy::cancel(tx, &deployment_id).await?;
            // Who stopped it, in its logs: a cancelled build says nothing else.
            let by = if user.key.is_some() {
                format!("Cancelled by {} with an API key.", user.name)
            } else {
                format!("Cancelled by {}.", user.name)
            };
            sqlx::query("INSERT INTO pyo.deployment_logs (deployment_id, at, level, source, message) VALUES ($1, now(), 'warn', 'pyo', $2)")
                .bind(&deployment_id)
                .bind(by)
                .execute(&mut **tx)
                .await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::RestartService { id } => service_command(tx, user, &id, wake, true).await,
        Op::StopService { id } => service_command(tx, user, &id, wake, false).await,
        Op::AddVolume {
            id,
            service_id,
            name,
            mount_path,
            size_gi,
        } => {
            new_volume_id(tx, &id).await?;
            let team_id = team_of(tx, "services", &service_id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            crate::volumes::target_ok(tx, &service_id, true).await?;
            let (service_name, project_id, cluster_id, namespace): (String, String, String, String) =
                sqlx::query_as("SELECT a.name, a.project_id, a.cluster_id, p.namespace FROM pyo.services a JOIN pyo.projects p ON p.id = a.project_id WHERE a.id = $1").bind(&service_id).fetch_one(&mut **tx).await?;
            // Named after the service, so two services of a project can't collide.
            let label = slugify(&name);
            if label.is_empty() {
                return Err(ApiError::bad_request(
                    "Name the volume, e.g. data or uploads.",
                ));
            }
            let full = format!("{service_name}-{label}");
            require_dns_label(&full, "Volume name")?;
            let path = crate::volumes::mount_path(&mount_path)?;
            if !(1..=1000).contains(&size_gi) {
                return Err(ApiError::bad_request("Pick a size between 1 and 1000 GB."));
            }
            // A name in use: a volume's, one being deleted, or a claim on the
            // cluster Pyo has no volume for (a new volume would take its data).
            let clash: Option<String> = sqlx::query_scalar(
                "SELECT CASE WHEN data->>'name' = $2 AND deleting THEN 'deleting' WHEN data->>'name' = $2 THEN 'name' ELSE 'path' END FROM pyo.volumes
                  WHERE (project_id = $1 AND data->>'name' = $2) OR (service_id = $3 AND data->>'mountPath' = $4)
                 UNION ALL
                 SELECT 'stray' FROM pyo.clusters c, jsonb_array_elements(c.stray_volumes) e WHERE c.id = $5 AND e->>'namespace' = $6 AND e->>'name' = $2
                 LIMIT 1",
            )
            .bind(&project_id)
            .bind(&full)
            .bind(&service_id)
            .bind(&path)
            .bind(&cluster_id)
            .bind(&namespace)
            .fetch_optional(&mut **tx)
            .await?;
            match clash.as_deref() {
                Some("name") => {
                    return Err(ApiError::conflict(format!(
                        "This project already has a volume named {full}."
                    )));
                }
                Some("deleting") => {
                    return Err(ApiError::conflict(format!(
                        "{full} is still being deleted. Try again in a minute, or pick another name."
                    )));
                }
                Some("stray") => {
                    return Err(ApiError::conflict(format!(
                        "The cluster has a volume named {full} that isn't in Pyo. Delete it on the cluster's Storage page, or pick another name."
                    )));
                }
                Some(_) => {
                    return Err(ApiError::conflict(format!(
                        "Another volume is already mounted at {path}."
                    )));
                }
                None => {}
            }
            let caps: Value =
                sqlx::query_scalar("SELECT capabilities FROM pyo.clusters WHERE id = $1")
                    .bind(&cluster_id)
                    .fetch_one(&mut **tx)
                    .await?;
            let class = caps["storageClasses"]
                .as_array()
                .and_then(|cs| cs.iter().find(|c| c["isDefault"] == json!(true)))
                .and_then(|c| c["name"].as_str())
                .unwrap_or("local-path")
                .to_owned();
            let data = json!({
                "name": full, "mountPath": path, "sizeGi": size_gi, "storageClass": class, "accessMode": "ReadWriteOnce",
                "status": "pending",
            });
            sqlx::query("INSERT INTO pyo.volumes (id, team_id, cluster_id, project_id, service_id, data, namespace) VALUES ($1, $2, $3, $4, $5, $6, $7)")
                .bind(&id)
                .bind(&team_id)
                .bind(&cluster_id)
                .bind(&project_id)
                .bind(&service_id)
                .bind(&data)
                .bind(&namespace)
                .execute(&mut **tx)
                .await?;
            sqlx::query(
                "UPDATE pyo.services SET pending_changes = true, updated_at = now() WHERE id = $1",
            )
            .bind(&service_id)
            .execute(&mut **tx)
            .await?;
            log_activity(tx, &team_id, &user.name, "volume.created", "info", &format!("Added volume {full} ({size_gi} GB at {path})"), json!({ "kind": "volume", "id": id, "label": full }), json!({ "projectId": project_id, "serviceId": service_id, "clusterId": cluster_id })).await?;
            Ok(ok)
        }
        Op::DetachVolume { id } => crate::volumes::detach(tx, user, &id).await,
        Op::AttachVolume {
            id,
            service_id,
            mount_path,
        } => crate::volumes::attach(tx, user, &id, &service_id, &mount_path, wake).await,
        Op::RestoreVolume { id, snapshot_id } => {
            crate::volumes::restore(s, tx, user, &id, &snapshot_id, wake).await
        }
        Op::ResizeVolume { id, size_gi } => {
            crate::volumes::resize(tx, user, &id, size_gi, wake).await
        }
        Op::DeleteVolume { id, cluster_id } => {
            crate::volumes::delete(tx, user, &id, cluster_id.as_deref(), wake).await
        }
        Op::ScaleService {
            id,
            replicas,
            confirm,
        } => {
            let team_id = team_of(tx, "services", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            if replicas < 1 {
                return Err(ApiError::bad_request(
                    "Scale to at least 1 replica. To scale to zero, stop the service.",
                ));
            }
            let (cluster_id, current, name, project_id, status, spec): (String, Option<String>, String, String, String, Value) =
                sqlx::query_as("SELECT cluster_id, current_deployment_id, name, project_id, status, spec FROM pyo.services WHERE id = $1").bind(&id).fetch_one(&mut **tx).await?;
            let Some(current) = current else {
                return Err(ApiError::conflict("Deploy the service before scaling it."));
            };
            crate::volumes::not_restoring(tx, &id).await?;
            if status == "deploying" {
                return Err(ApiError::conflict(
                    "A deploy is running. Scale once it finishes.",
                ));
            }
            // Autoscaled: only starting a stopped service sets a size.
            let replicas =
                match serde_json::from_value::<pyo_proto::Autoscale>(spec["autoscale"].clone()) {
                    Ok(a) if status == "stopped" => replicas.clamp(a.min, a.max),
                    Ok(_) => {
                        return Err(ApiError::conflict(
                            "Autoscaling is on. Turn it off to set the replicas yourself.",
                        ));
                    }
                    Err(_) => replicas,
                };
            // The setting, and the live deployment's spec so a rollback to
            // it (or an automatic one) keeps this size.
            sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{replicas}', to_jsonb($2::int)), updated_at = now() WHERE id = $1").bind(&id).bind(replicas).execute(&mut **tx).await?;
            sqlx::query(
                "UPDATE pyo.deployments SET spec = jsonb_set(spec, '{replicas}', to_jsonb($2::int)),
                        data = jsonb_set(data, '{config,replicas}', to_jsonb($2::int)) WHERE id = $1",
            )
            .bind(&current)
            .bind(replicas)
            .execute(&mut **tx)
            .await?;
            let service = service_ref(tx, &id).await?;
            deploy::enqueue(tx, &cluster_id, Command::Scale { service, replicas }).await?;
            if status == "stopped" {
                sqlx::query("UPDATE pyo.services SET status = 'degraded' WHERE id = $1")
                    .bind(&id)
                    .execute(&mut **tx)
                    .await?;
            }
            log_activity(
                tx,
                &team_id,
                &user.name,
                "service.scaled",
                "info",
                &format!("Scaled {name} to {replicas}"),
                json!({ "kind": "service", "id": id, "label": name }),
                json!({ "projectId": project_id, "serviceId": id, "clusterId": cluster_id }),
            )
            .await?;
            wake.push(cluster_id);
            let before = if status == "stopped" {
                0
            } else {
                spec["replicas"].as_i64().unwrap_or(1)
            };
            let warning = crate::capacity::check(
                tx,
                &id,
                crate::capacity::Ask::Run,
                Some(replicas.into()),
                Some(before),
                confirm,
            )
            .await?;
            Ok(with_warning(ok, warning))
        }
        Op::SaveCronJob {
            service_id,
            id,
            name,
            schedule,
            command,
            paused,
        } => {
            // An id with only some fields changes a job that has to be there.
            let partial = id.is_some() && (name.is_none() || schedule.is_none() || command.is_none());
            let id = id.unwrap_or_else(|| new_id("crn"));
            update_cron_jobs(tx, user, &service_id, wake, |jobs| {
                let at = jobs.iter().position(|j| j.id == id);
                if at.is_none() && partial {
                    return Err(ApiError::not_found("Cron job"));
                }
                let change = CronChange {
                    name,
                    schedule,
                    command,
                    paused,
                };
                let task = cron_task(&id, at.map(|i| &jobs[i]), change)?;
                let title = format!("Saved cron job {}", task.name);
                match at {
                    Some(i) => jobs[i] = task,
                    None if jobs.len() >= 20 => {
                        return Err(ApiError::bad_request(
                            "A service can have up to 20 cron jobs.",
                        ));
                    }
                    None => jobs.push(task),
                }
                Ok(title)
            })
            .await?;
            Ok(json!({ "ok": true, "id": id }))
        }
        Op::RemoveCronJob { service_id, id } => {
            update_cron_jobs(tx, user, &service_id, wake, |jobs| {
                let before = jobs.len();
                jobs.retain(|j| j.id != id);
                if jobs.len() == before {
                    Err(ApiError::not_found("Cron job"))
                } else {
                    Ok("Removed a cron job".to_owned())
                }
            })
            .await?;
            Ok(ok)
        }
        Op::RunCronJob { service_id, id } => {
            let team_id = team_of(tx, "services", &service_id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let (cluster_id, spec, name): (String, Value, String) =
                sqlx::query_as("SELECT cluster_id, spec, name FROM pyo.services WHERE id = $1")
                    .bind(&service_id)
                    .fetch_one(&mut **tx)
                    .await?;
            let Some(id) = id else {
                if spec["workloadKind"] != json!("CronJob") {
                    return Err(ApiError::bad_request(format!(
                        "Say which of {name}'s cron jobs to run, by its id."
                    )));
                }
                // The service is the cron job: a restart runs it now.
                return service_command(tx, user, &service_id, wake, true).await;
            };
            let jobs: Vec<pyo_proto::CronTask> =
                serde_json::from_value(spec["cronJobs"].clone()).unwrap_or_default();
            let job = jobs
                .iter()
                .find(|j| j.id == id)
                .ok_or_else(|| ApiError::not_found("Cron job"))?;
            let service = service_ref(tx, &service_id).await?;
            deploy::enqueue(
                tx,
                &cluster_id,
                Command::RunCronJob {
                    service,
                    id: id.clone(),
                },
            )
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "service.restarted",
                "info",
                &format!("Ran {} on {name}", job.name),
                json!({ "kind": "service", "id": service_id, "label": name }),
                json!({ "serviceId": service_id }),
            )
            .await?;
            wake.push(cluster_id);
            Ok(ok)
        }
        Op::SetAutoscale {
            id,
            autoscale,
            confirm,
        } => {
            let team_id = team_of(tx, "services", &id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let (cluster_id, current, name, project_id, status, spec, runtime): (String, Option<String>, String, String, String, Value, Value) =
                sqlx::query_as("SELECT cluster_id, current_deployment_id, name, project_id, status, spec, runtime FROM pyo.services WHERE id = $1").bind(&id).fetch_one(&mut **tx).await?;
            let Some(current) = current else {
                return Err(ApiError::conflict(
                    "Deploy the service before autoscaling it.",
                ));
            };
            if status == "deploying" {
                return Err(ApiError::conflict(
                    "A deploy is running. Change autoscaling once it finishes.",
                ));
            }
            let service = service_ref(tx, &id).await?;
            if let Some(a) = &autoscale {
                check_autoscale(a)?;
                let single_writer: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.volumes WHERE service_id = $1 AND data->>'accessMode' = 'ReadWriteOnce')").bind(&id).fetch_one(&mut **tx).await?;
                if service.workload_kind == "CronJob" {
                    return Err(ApiError::conflict(
                        "A cron job runs once per schedule, so there's nothing to autoscale.",
                    ));
                }
                if spec["resources"]["gpu"].as_u64().is_some_and(|g| g > 0) {
                    return Err(ApiError::conflict(
                        "Services with GPUs can't autoscale yet: each new replica would need a spare GPU.",
                    ));
                }
                if service.workload_kind == "StatefulSet" || single_writer {
                    return Err(ApiError::conflict(
                        "Services with a single-writer volume can't autoscale: they can only run one replica safely.",
                    ));
                }
                if spec["resources"]["cpuRequest"]
                    .as_i64()
                    .is_some_and(|c| c < 1)
                {
                    return Err(ApiError::conflict(
                        "Set a CPU request first: autoscaling measures use against it.",
                    ));
                }
            }
            // Turned off, it stays the size it reached.
            let stopped = status == "stopped";
            let reached = runtime["readyReplicas"]
                .as_i64()
                .unwrap_or(0)
                .clamp(1, i32::MAX as i64) as i32;
            let saved = match &autoscale {
                Some(a) => a.min,
                None if stopped => spec["replicas"].as_i64().unwrap_or(1) as i32,
                None => reached,
            };
            let mut change = json!({ "replicas": saved });
            if let Some(a) = &autoscale {
                change["autoscale"] = json!(a);
            }
            sqlx::query("UPDATE pyo.services SET spec = (spec - 'autoscale') || $2, updated_at = now() WHERE id = $1").bind(&id).bind(&change).execute(&mut **tx).await?;
            sqlx::query("UPDATE pyo.deployments SET spec = (spec - 'autoscale') || $2, data = jsonb_set(data, '{config,replicas}', $2->'replicas') WHERE id = $1")
                .bind(&current)
                .bind(&change)
                .execute(&mut **tx)
                .await?;
            let up_to = autoscale.as_ref().map(|a| a.max);
            let before = spec["autoscale"]["max"].as_i64().unwrap_or(if stopped {
                0
            } else {
                reached.into()
            });
            let title = match &autoscale {
                Some(a) => format!(
                    "Autoscaling {name} between {} and {} replicas",
                    a.min, a.max
                ),
                None => format!("Stopped autoscaling {name}"),
            };
            deploy::enqueue(
                tx,
                &cluster_id,
                Command::Autoscale {
                    service,
                    autoscale,
                    replicas: if stopped { 0 } else { saved },
                },
            )
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "service.scaled",
                "info",
                &title,
                json!({ "kind": "service", "id": id, "label": name }),
                json!({ "projectId": project_id, "serviceId": id, "clusterId": cluster_id }),
            )
            .await?;
            wake.push(cluster_id);
            let warning = match up_to {
                Some(max) => {
                    crate::capacity::check(
                        tx,
                        &id,
                        crate::capacity::Ask::UpTo,
                        Some(max.into()),
                        Some(before),
                        confirm,
                    )
                    .await?
                }
                None => None,
            };
            Ok(with_warning(ok, warning))
        }
        Op::CreateDatabase {
            placement,
            location,
            id,
            team_id,
            cluster_id,
            name,
            engine,
            size,
            instances,
            version,
            storage_gi,
            pooler,
            rest,
            cpu_millis,
            memory_mi,
            read_replicas,
            extensions,
        } => {
            let r = crate::databases::create(
                s,
                tx,
                user,
                crate::databases::Create {
                    placement,
                    location,
                    id,
                    team_id,
                    cluster_id,
                    name,
                    engine,
                    size,
                    instances,
                    version,
                    storage_gi,
                    pooler,
                    rest,
                    restore: None,
                    restored_from: None,
                    cpu_millis,
                    memory_mi,
                    read_replicas,
                    extensions: extensions.unwrap_or_default(),
                    imported_from: None,
                },
            )
            .await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::UpdateDatabase {
            placement,
            location,
            id,
            size,
            instances,
            storage_gi,
            version,
            pooler,
            rest,
            deletion_protection,
            read_replicas,
            cpu_millis,
            memory_mi,
        } => {
            let r = crate::databases::update(
                s,
                tx,
                user,
                crate::databases::Update {
                    placement,
                    location,
                    id,
                    size,
                    instances,
                    storage_gi,
                    version,
                    pooler,
                    rest,
                    deletion_protection,
                    read_replicas,
                    cpu_millis,
                    memory_mi,
                },
            )
            .await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::SetDatabaseExtensions { id, extensions } => {
            let r = crate::databases::set_extensions(s, tx, user, &id, extensions).await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::RetryDatabaseSetup { id } => {
            let r = crate::databases::retry_setup(s, tx, user, &id).await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::MoveDatabase { id } => {
            let r = crate::databases::move_instances(s, tx, user, &id).await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::RestartDatabase { id } => {
            let r = crate::databases::restart(s, tx, user, &id).await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::DeleteDatabase { id } => {
            let r = crate::databases::delete(tx, user, &id).await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::ConnectDatabase {
            id,
            service_id,
            env,
            prefix,
        } => {
            let env = match prefix.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                Some(_) if env.as_ref().is_some_and(|e| !e.is_empty()) => {
                    return Err(ApiError::bad_request(
                        "Give either a prefix or the variables' names, not both.",
                    ));
                }
                Some(p) => Some(crate::databases::prefixed(tx, &id, p).await?),
                None => env,
            };
            crate::databases::connect(tx, user, &id, &service_id, env).await
        }
        Op::DisconnectDatabase { id, service_id } => {
            crate::databases::disconnect(tx, user, &id, &service_id).await
        }
        Op::RevealDatabasePassword { id } => crate::databases::reveal(tx, user, &id).await,
        Op::SetDatabaseBackups {
            id,
            enabled,
            retention_days,
            hour,
            schedule,
            keep,
        } => {
            let r = crate::databases::set_backups(
                s,
                tx,
                user,
                &id,
                crate::databases::BackupInput {
                    enabled,
                    retention_days,
                    hour,
                    schedule,
                    keep,
                },
            )
            .await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::RestoreDatabase {
            id,
            source_id,
            name,
            target_time,
        } => {
            let r =
                crate::databases::restore(s, tx, user, id, &source_id, name, target_time).await?;
            wake.extend(r["clusterId"].as_str().map(str::to_owned));
            Ok(r)
        }
        Op::RevealSecret { service_id, env_id } => {
            let team_id = team_of(tx, "services", &service_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let (name, project_id, spec): (String, String, Value) =
                sqlx::query_as("SELECT name, project_id, spec FROM pyo.services WHERE id = $1")
                    .bind(&service_id)
                    .fetch_one(&mut **tx)
                    .await?;
            let e = spec["env"]
                .as_array()
                .and_then(|es| es.iter().find(|e| e["id"] == json!(env_id)))
                .ok_or_else(|| ApiError::not_found("Variable"))?;
            let key = e["key"].as_str().unwrap_or("").to_owned();
            let value = crate::vault::get()
                .open(e["value"].as_str().unwrap_or(""))
                .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "secret.revealed",
                "warning",
                &format!("Revealed {key} of {name}"),
                json!({ "kind": "service", "id": service_id, "label": name }),
                json!({ "projectId": project_id, "serviceId": service_id }),
            )
            .await?;
            Ok(json!({ "ok": true, "value": value }))
        }
        Op::VerifyDomain {
            service_id,
            domain_id,
        } => {
            let team_id = team_of(tx, "services", &service_id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let spec: Value = sqlx::query_scalar("SELECT spec FROM pyo.services WHERE id = $1")
                .bind(&service_id)
                .fetch_one(&mut **tx)
                .await?;
            let d = spec["domains"]
                .as_array()
                .and_then(|ds| ds.iter().find(|d| d["id"] == json!(domain_id)))
                .ok_or_else(|| ApiError::not_found("Domain"))?;
            let host = d["hostname"].as_str().unwrap_or_default().to_owned();
            // A tailnet domain has no DNS to check: it goes live once the
            // cluster serves it (tailscale.rs).
            if pyo_proto::system::is_tailnet_host(&host) {
                let live = d["status"] == json!("active");
                let message = (!live).then(|| {
                    d["error"].as_str().map(str::to_owned).unwrap_or_else(|| {
                        format!("{host} goes live once the cluster serves it on your tailnet.")
                    })
                });
                return Ok(json!({ "ok": live, "message": message, "addresses": [] }));
            }
            let resolved = deploy::resolve(&host).await;
            // Through the Cloudflare Tunnel: Cloudflare's addresses, and the
            // tunnel loop says when it's live (tunnel_loop.rs).
            match d["tunnel"].as_str() {
                Some(pyo_proto::TUNNEL_ON) => {
                    let cluster_id: String =
                        sqlx::query_scalar("SELECT cluster_id FROM pyo.services WHERE id = $1")
                            .bind(&service_id)
                            .fetch_one(&mut **tx)
                            .await?;
                    let found = if resolved.is_empty() {
                        Err(crate::traffic::NO_ADDRESS.to_owned())
                    } else {
                        Ok(resolved.clone())
                    };
                    let message = crate::traffic::tunnel_warning(
                        &host,
                        &found,
                        crate::traffic::tunnel_target(&s.db, &cluster_id).await.as_deref(),
                        &crate::traffic::cloudflare_ranges(&s.db).await,
                    );
                    if message.is_none() {
                        deploy::set_domain_dns(&s.db, &service_id, &domain_id, true, &host).await?;
                    }
                    return Ok(json!({ "ok": message.is_none(), "message": message, "addresses": resolved }));
                }
                Some(_) => {
                    return Ok(json!({ "ok": false, "message": format!("{host} is moving to the Cloudflare Tunnel. It's live once Cloudflare points it there."), "addresses": resolved }));
                }
                None => {}
            }
            // The DNS watcher does this on its own; this is the same check, now.
            deploy::set_domain_dns(&s.db, &service_id, &domain_id, !resolved.is_empty(), &host)
                .await?;
            let message = resolved.is_empty().then(|| deploy::not_resolving(&host));
            Ok(json!({ "ok": message.is_none(), "message": message, "addresses": resolved }))
        }

        // ── Clusters and servers ──
        Op::CreateCluster {
            id,
            team_id,
            name,
            description,
            location,
            tags,
            this_machine,
            public_api_url,
        } => {
            let tags = valid_tags(&tags)?;
            // Agents over mTLS (hosted): Pyo's own machine isn't a team's server.
            if this_machine && crate::agent_tls::endpoint().is_some() {
                return Err(ApiError::bad_request(
                    "Connect one of your own servers. Pyo doesn't run on them here.",
                ));
            }
            // One agent per machine: a second "This machine" would replace the first.
            if this_machine {
                let taken: Option<String> = sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE same_cluster OR from_host_setup LIMIT 1").fetch_optional(&mut **tx).await?;
                match taken {
                    Some(t) if t == team_id => {
                        return Err(ApiError::conflict(
                            "This machine is already connected in this team.",
                        ));
                    }
                    Some(_) => {
                        return Err(ApiError::conflict(
                            "This machine is already connected to another team. Add another machine instead.",
                        ));
                    }
                    None => {}
                }
            }
            client_id(&id, "cl")?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            // A new cluster is a server about to connect.
            crate::check_add_server(tx, &team_id).await?;
            // No name: a placeholder until the agent reports its server's
            // hostname (agent.rs heartbeat).
            let from_host = name.trim().is_empty();
            let name = if from_host {
                let tail: String = crate::ids::secret_token()
                    .chars()
                    .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    .take(6)
                    .collect();
                format!("cluster-{tail}")
            } else {
                require_dns_label(&name, "Cluster name")?;
                reserved_cluster_name(&name)?;
                name
            };
            // Detected per server from its public address; a cluster-wide one is optional.
            let location = if location.trim().is_empty() {
                String::new()
            } else {
                require_location(&location)?
            };
            // The agent's token is made when the connect command first
            // fetches its manifest (install.rs): none works before.
            sqlx::query("INSERT INTO pyo.clusters (id, team_id, name, description, location, agent_token_hash, tags, name_from_host) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)")
                .bind(&id)
                .bind(&team_id)
                .bind(&name)
                .bind(description.trim())
                .bind(&location)
                .bind(sha256_hex(&secret_token()))
                .bind(&tags)
                .bind(from_host)
                .execute(&mut **tx)
                .await?;
            let token = crate::install::new_connect_token(tx, &id, &team_id).await?;
            sqlx::query("UPDATE pyo.teams SET default_cluster_id = coalesce(default_cluster_id, $2) WHERE id = $1").bind(&team_id).bind(&id).execute(&mut **tx).await?;
            // Its registry's door gets the team's tokens once its agent is in.
            crate::registrydoor::sync_clusters(tx, &team_id, Some(&id)).await?;
            // Run on this machine, the installer reaches Pyo at localhost,
            // so the agent is given the in-cluster address (install.rs).
            let (command, tailnet) = if this_machine {
                (
                    crate::join::connect_command(
                        &crate::join::local_scripts_url(),
                        &crate::join::local_api_url(),
                        &token,
                        None,
                        None,
                        crate::install::connect_expires_at(),
                    ),
                    true,
                )
            } else {
                connect_command(tx, s, &id, &token, public_api_url.as_deref()).await?
            };
            Ok(
                json!({ "ok": true, "token": token, "command": command, "tailscale": tailnet, "tailnet": tailnet }),
            )
        }
        Op::RotateAgentToken {
            id,
            this_machine,
            public_api_url,
        } => {
            let team_id = team_of(tx, "clusters", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            if this_machine && crate::agent_tls::endpoint().is_some() {
                return Err(ApiError::bad_request(
                    "Connect one of your own servers. Pyo doesn't run on them here.",
                ));
            }
            // The agent's token, keys and certificates go: it connects again
            // with the new command, whose connect token makes its new token.
            crate::agent_auth::revoke(tx, &id).await?;
            sqlx::query("UPDATE pyo.clusters SET agent_token_hash = $2, agent_cert_serial = NULL, agent_cert_prev_serial = NULL WHERE id = $1")
                .bind(&id)
                .bind(sha256_hex(&secret_token()))
                .execute(&mut **tx)
                .await?;
            let token = crate::install::new_connect_token(tx, &id, &team_id).await?;
            // As in CreateCluster: run where Pyo runs, the agent dials the in-cluster address.
            let (command, tailnet) = if this_machine {
                (
                    crate::join::connect_command(
                        &crate::join::local_scripts_url(),
                        &crate::join::local_api_url(),
                        &token,
                        None,
                        None,
                        crate::install::connect_expires_at(),
                    ),
                    true,
                )
            } else {
                connect_command(tx, s, &id, &token, public_api_url.as_deref()).await?
            };
            Ok(
                json!({ "ok": true, "token": token, "command": command, "tailscale": tailnet, "tailnet": tailnet }),
            )
        }
        Op::UpdateClusterAgent { id } => {
            let team_id = team_of(tx, "clusters", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let command = crate::updates::update_cluster_agent(s, &id).await?;
            let name: String = sqlx::query_scalar("SELECT name FROM pyo.clusters WHERE id = $1")
                .bind(&id)
                .fetch_one(&mut **tx)
                .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "cluster.updated",
                "info",
                &format!("Updating the agent of {name} to {}", crate::updates::current()),
                json!({ "kind": "cluster", "id": id, "label": name }),
                json!({ "clusterId": id }),
            )
            .await?;
            Ok(json!({ "ok": true, "commandId": command }))
        }
        Op::UpdateCluster {
            id,
            name,
            description,
            location,
            tags,
        } => {
            let team_id = team_of(tx, "clusters", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            if let Some(n) = name {
                if n.trim().is_empty() {
                    // Back to "use the server's hostname", for a cluster that hasn't connected.
                    sqlx::query("UPDATE pyo.clusters SET name_from_host = true WHERE id = $1 AND status = 'pending'").bind(&id).execute(&mut **tx).await?;
                } else {
                    require_dns_label(&n, "Cluster name")?;
                    reserved_cluster_name(&n)?;
                    sqlx::query(
                        "UPDATE pyo.clusters SET name = $2, name_from_host = false WHERE id = $1",
                    )
                    .bind(&id)
                    .bind(n)
                    .execute(&mut **tx)
                    .await?;
                }
            }
            if let Some(d) = description {
                sqlx::query("UPDATE pyo.clusters SET description = $2 WHERE id = $1")
                    .bind(&id)
                    .bind(d.trim())
                    .execute(&mut **tx)
                    .await?;
            }
            if let Some(l) = location {
                let l = if l.trim().is_empty() {
                    String::new()
                } else {
                    require_location(&l)?
                };
                sqlx::query("UPDATE pyo.clusters SET location = $2 WHERE id = $1")
                    .bind(&id)
                    .bind(&l)
                    .execute(&mut **tx)
                    .await?;
            }
            if let Some(t) = tags {
                sqlx::query("UPDATE pyo.clusters SET tags = $2 WHERE id = $1")
                    .bind(&id)
                    .bind(valid_tags(&t)?)
                    .execute(&mut **tx)
                    .await?;
            }
            Ok(ok)
        }
        Op::SetServerTags { server_id, tags } => {
            let (cluster_id, team_id, name): (String, String, String) =
                sqlx::query_as("SELECT n.cluster_id, c.team_id, n.name FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id WHERE n.id = $1")
                    .bind(&server_id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Server"))?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            save_server_tags(tx, &cluster_id, &name, &valid_tags(&tags)?).await?;
            // Labelled on the cluster's next heartbeat; running services aren't moved.
            Ok(ok)
        }
        Op::SetServerRegularServices { server_id, on } => {
            let (cluster_id, team_id, name): (String, String, String) =
                sqlx::query_as("SELECT n.cluster_id, c.team_id, n.name FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id WHERE n.id = $1")
                    .bind(&server_id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Server"))?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            sqlx::query("INSERT INTO pyo.server_tags (cluster_id, name, regular_services) VALUES ($1, $2, $3) ON CONFLICT (cluster_id, name) DO UPDATE SET regular_services = $3")
                .bind(&cluster_id)
                .bind(&name)
                .bind(on)
                .execute(&mut **tx)
                .await?;
            // Tainted or untainted on the cluster's next heartbeat; pods already there stay.
            Ok(ok)
        }
        Op::DiscardClusterDraft { id } => {
            let Some(team_id): Option<String> =
                sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
                    .bind(&id)
                    .fetch_optional(&mut **tx)
                    .await?
            else {
                return Ok(ok);
            };
            require_role(tx, user, &team_id, Role::Admin).await?;
            let gone = sqlx::query(
                "DELETE FROM pyo.clusters c WHERE c.id = $1 AND c.status = 'pending'
                   AND NOT EXISTS (SELECT 1 FROM pyo.services a WHERE a.cluster_id = c.id)
                   AND NOT EXISTS (SELECT 1 FROM pyo.builders b WHERE b.cluster_id = c.id)",
            )
            .bind(&id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if gone > 0 {
                sqlx::query(
                    "UPDATE pyo.teams SET default_cluster_id = NULL WHERE default_cluster_id = $1",
                )
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            }
            Ok(ok)
        }
        Op::RemoveCluster { id, force } => remove_cluster(tx, user, &id, force).await,
        Op::SetServerSchedulable {
            server_id,
            schedulable,
        } => {
            node_command(tx, user, &server_id, wake, |server| {
                Command::SetSchedulable {
                    server,
                    schedulable,
                }
            })
            .await
        }
        Op::JoinServer {
            cluster_id,
            server_name,
            tags,
        } => {
            let team_id = team_of(tx, "clusters", &cluster_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            require_dns_label(&server_name, "Server name")?;
            // Its page is /clusters/<cluster>/<server>, beside the cluster's tabs.
            if CLUSTER_PAGES.contains(&server_name.as_str()) {
                return Err(ApiError::bad_request(
                    "That name is used by a cluster page. Pick another.",
                ));
            }
            let tags = valid_tags(&tags)?;
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pyo.servers WHERE cluster_id = $1 AND name = $2)",
            )
            .bind(&cluster_id)
            .bind(&server_name)
            .fetch_one(&mut **tx)
            .await?;
            if taken {
                return Err(ApiError::conflict(format!(
                    "{server_name} is already a server in this cluster."
                )));
            }
            save_server_tags(tx, &cluster_id, &server_name, &tags).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "server.join",
                "info",
                &format!("Made a join command for {server_name}"),
                json!({ "kind": "server", "id": server_name, "label": server_name }),
                json!({ "clusterId": cluster_id }),
            )
            .await?;
            join_command(tx, s, &team_id, &cluster_id, &server_name, false, wake).await
        }
        Op::SetServerLocation {
            server_id,
            location,
        } => {
            let (team_id,): (String,) = sqlx::query_as("SELECT c.team_id FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id WHERE n.id = $1")
                .bind(&server_id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(|| ApiError::not_found("Server"))?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            if location.trim().is_empty() {
                sqlx::query(
                    "UPDATE pyo.servers SET location = NULL, location_source = NULL WHERE id = $1",
                )
                .bind(&server_id)
                .execute(&mut **tx)
                .await?;
            } else {
                let l = require_location(&location)?;
                sqlx::query("UPDATE pyo.servers SET location = $2, location_source = 'manual' WHERE id = $1").bind(&server_id).bind(&l).execute(&mut **tx).await?;
            }
            Ok(ok)
        }
        Op::SetServerMaintenance { server_id, on } => {
            node_command(tx, user, &server_id, wake, |server| {
                Command::SetMaintenance { server, on }
            })
            .await
        }
        Op::RemoveServer { server_id, force } => {
            remove_node(tx, user, &server_id, force, wake).await
        }
        Op::CancelServerRemoval { server_id } => {
            let state: Option<String> =
                sqlx::query_scalar("SELECT removal->>'state' FROM pyo.servers WHERE id = $1")
                    .bind(&server_id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .flatten();
            if !matches!(state.as_deref(), Some("drained" | "failed")) {
                return Err(ApiError::bad_request(
                    "Only a removal that's waiting or failed can be cancelled.",
                ));
            }
            let out = node_command(tx, user, &server_id, wake, |server| {
                Command::SetSchedulable {
                    server,
                    schedulable: true,
                }
            })
            .await?;
            sqlx::query("UPDATE pyo.servers SET removal = NULL WHERE id = $1")
                .bind(&server_id)
                .execute(&mut **tx)
                .await?;
            Ok(out)
        }
        Op::CreateBuilder {
            id,
            team_id,
            name,
            kind,
            cluster_id,
            server: node,
        } => {
            client_id(&id, "bld")?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            require_dns_label(&name, "Builder name")?;
            let token = secret_token();
            // The add dialog re-issues the command as you edit it: a builder on
            // a new server whose server hasn't joined yet is replaced.
            let mut replaced = false;
            if kind == "server" {
                replaced = sqlx::query(
                    "DELETE FROM pyo.builders b WHERE b.id = $1 AND b.team_id = $2 AND b.kind = 'server' AND b.cluster_id IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM pyo.servers n WHERE n.cluster_id = b.cluster_id AND n.name = b.server)",
                )
                .bind(&id)
                .bind(&team_id)
                .execute(&mut **tx)
                .await?
                .rows_affected()
                    > 0;
            }
            if let (Some(c), Some(n)) = (&cluster_id, &node) {
                one_builder_per_machine(tx, &id, c, n).await?;
            }
            match kind.as_str() {
                "cluster" => {
                    let cluster_id =
                        cluster_id.ok_or_else(|| ApiError::bad_request("Pick a cluster."))?;
                    let node = node.ok_or_else(|| ApiError::bad_request("Pick a server."))?;
                    let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id WHERE c.id = $1 AND c.team_id = $2 AND n.name = $3)")
                        .bind(&cluster_id)
                        .bind(&team_id)
                        .bind(&node)
                        .fetch_one(&mut **tx)
                        .await?;
                    if !ok {
                        return Err(ApiError::bad_request(
                            "That server isn't in one of this team's clusters.",
                        ));
                    }
                    crate::builders::add_on_server(
                        tx,
                        &s.config,
                        &id,
                        &team_id,
                        &name,
                        &cluster_id,
                        &node,
                    )
                    .await?;
                    wake.push(cluster_id);
                }
                // A new server joins one of the team's clusters as a
                // build-only server; once it's ready, the builder starts on it
                // like a cluster builder (builders.rs refresh_cluster_builders).
                "server" => {
                    let cluster_id = cluster_id
                        .ok_or_else(|| ApiError::bad_request("Pick the cluster it joins."))?;
                    let node = node.ok_or_else(|| ApiError::bad_request("Name the server."))?;
                    require_dns_label(&node, "Server name")?;
                    let cluster_team: Option<String> =
                        sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
                            .bind(&cluster_id)
                            .fetch_optional(&mut **tx)
                            .await?;
                    if cluster_team.as_deref() != Some(team_id.as_str()) {
                        return Err(ApiError::bad_request("Pick one of this team's clusters."));
                    }
                    let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.servers WHERE cluster_id = $1 AND name = $2)").bind(&cluster_id).bind(&node).fetch_one(&mut **tx).await?;
                    if taken {
                        return Err(ApiError::conflict(format!(
                            "{node} is already a server in this cluster."
                        )));
                    }
                    let join =
                        join_command(tx, s, &team_id, &cluster_id, &node, true, wake).await?;
                    let cluster_name: String =
                        sqlx::query_scalar("SELECT name FROM pyo.clusters WHERE id = $1")
                            .bind(&cluster_id)
                            .fetch_one(&mut **tx)
                            .await?;
                    sqlx::query(
                        "INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, info, status_message)
                         VALUES ($1, $2, $3, 'server', $4, $5, $6, jsonb_build_object('specVersion', 0), $7)",
                    )
                    .bind(&id)
                    .bind(&team_id)
                    .bind(&name)
                    .bind(&cluster_id)
                    .bind(&node)
                    .bind(sha256_hex(&token))
                    .bind(format!("Waiting for {node} to join {cluster_name}."))
                    .execute(&mut **tx)
                    .await?;
                    if replaced {
                        return Ok(join);
                    }
                    log_activity(
                        tx,
                        &team_id,
                        &user.name,
                        "team.updated",
                        "info",
                        &format!("Added builder {name}"),
                        json!({ "kind": "team", "id": team_id, "label": name }),
                        json!({}),
                    )
                    .await?;
                    return Ok(join);
                }
                _ => return Err(ApiError::bad_request("Unknown builder kind.")),
            }
            log_activity(
                tx,
                &team_id,
                &user.name,
                "team.updated",
                "info",
                &format!("Added builder {name}"),
                json!({ "kind": "team", "id": team_id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::RemoveBuilder { id } => {
            let (team_id, kind, cluster_id, name): (String, String, Option<String>, String) =
                sqlx::query_as(
                    "SELECT team_id, kind, cluster_id, name FROM pyo.builders WHERE id = $1",
                )
                .bind(&id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(|| ApiError::not_found("Builder"))?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            if kind == "server" && cluster_id.is_none() {
                // Set up with Docker before servers joined clusters: its
                // containers stay until you remove them.
                sqlx::query("DELETE FROM pyo.builders WHERE id = $1")
                    .bind(&id)
                    .execute(&mut **tx)
                    .await?;
            } else {
                // The builder pod goes; a build-only server stays in its
                // cluster until it's removed there.
                if let Some(c) = cluster_id {
                    deploy::enqueue(
                        tx,
                        &c,
                        Command::RemoveBuilder {
                            builder_id: id.clone(),
                        },
                    )
                    .await?;
                    wake.push(c);
                }
                sqlx::query("DELETE FROM pyo.builders WHERE id = $1")
                    .bind(&id)
                    .execute(&mut **tx)
                    .await?;
            }
            log_activity(
                tx,
                &team_id,
                &user.name,
                "team.updated",
                "warning",
                &format!("Removed builder {name}"),
                json!({ "kind": "team", "id": team_id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::RotateBuilderToken { id } => {
            let (team_id, kind, cluster_id, node): (
                String,
                String,
                Option<String>,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT team_id, kind, cluster_id, server FROM pyo.builders WHERE id = $1",
            )
            .bind(&id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| ApiError::not_found("Builder"))?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            if kind != "server" {
                return Err(ApiError::bad_request(
                    "Only builders on a new server have an install command.",
                ));
            }
            // A server that joins a cluster: a fresh join command (they expire).
            if let (Some(c), Some(n)) = (cluster_id, node) {
                let joined: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pyo.servers WHERE cluster_id = $1 AND name = $2)",
                )
                .bind(&c)
                .bind(&n)
                .fetch_one(&mut **tx)
                .await?;
                if joined {
                    return Err(ApiError::bad_request(format!(
                        "{n} has already joined the cluster."
                    )));
                }
                return join_command(tx, s, &team_id, &c, &n, true, wake).await;
            }
            // Set up with Docker, before builders joined clusters.
            Err(ApiError::bad_request(
                "This builder was set up with Docker. Add a new one with \"New server\": it joins a cluster as a build-only server.",
            ))
        }
        Op::SaveRegistryLogin {
            id,
            team_id,
            host,
            username,
            password,
        } => {
            client_id(&id, "rgl")?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let host = host
                .trim()
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .to_lowercase();
            let host = crate::registry::image_host(&format!("{host}/x"));
            let username = require_text(&username, "Username", 200)?;
            if password.trim().is_empty() {
                return Err(ApiError::bad_request("Enter the password or access token."));
            }
            if !s.sealer.enabled() {
                return Err(ApiError::new(
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    "This installation has no PYO_SECRET_KEY, so it can't store logins.",
                ));
            }
            let verified = crate::registry::verify(&host, &username, password.trim())
                .await
                .map_err(ApiError::bad_request)?;
            let sealed = crate::vault::get()
                .seal_credential(&team_id, password.trim())
                .await?;
            sqlx::query(
                "INSERT INTO pyo.registry_logins (id, team_id, host, username, secret_sealed, verified) VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (team_id, host) DO UPDATE SET username = $4, secret_sealed = $5, verified = $6, created_at = now()",
            )
            .bind(&id)
            .bind(&team_id)
            .bind(&host)
            .bind(&username)
            .bind(&sealed)
            .bind(verified)
            .execute(&mut **tx)
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.registry",
                "info",
                &format!("Saved a login for {host}"),
                json!({ "kind": "integration", "id": id, "label": host }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "host": host, "verified": verified }))
        }
        Op::RemoveRegistryLogin { id } => {
            let team_id: String =
                sqlx::query_scalar("SELECT team_id FROM pyo.registry_logins WHERE id = $1")
                    .bind(&id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Registry login"))?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            sqlx::query("DELETE FROM pyo.registry_logins WHERE id = $1")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
            Ok(ok)
        }
        Op::CreateRegistryToken {
            id,
            team_id,
            name,
            scope,
            expires_in_days,
        } => {
            client_id(&id, "rtk")?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let name = require_text(&name, "Token name", 60)?;
            let scope = scope.unwrap_or_else(|| "push".into());
            if scope != "push" && scope != "pull" {
                return Err(ApiError::bad_request(
                    "A token's scope is \"push\" (push and pull) or \"pull\".",
                ));
            }
            if expires_in_days.is_some_and(|d| d != 30 && d != 90) {
                return Err(ApiError::bad_request(
                    "A token expires in 30 or 90 days, or never.",
                ));
            }
            let token = format!("pyr_{}", secret_token());
            sqlx::query(
                "INSERT INTO pyo.registry_tokens (id, team_id, name, token_hash, scope, created_by, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(days => $7))",
            )
            .bind(&id)
            .bind(&team_id)
            .bind(&name)
            .bind(sha256_hex(&token))
            .bind(&scope)
            .bind(&user.name)
            .bind(expires_in_days.map(|d| d as i32))
            .execute(&mut **tx)
            .await?;
            let slug: String = sqlx::query_scalar("SELECT slug FROM pyo.teams WHERE id = $1")
                .bind(&team_id)
                .fetch_one(&mut **tx)
                .await?;
            // Each cluster's own registry's door (hosted).
            wake.extend(crate::registrydoor::sync_clusters(tx, &team_id, None).await?);
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.registry",
                "info",
                &format!("Created a Pyo registry token, {name}"),
                json!({ "kind": "integration", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(
                json!({ "ok": true, "token": token, "username": slug, "address": crate::registrydoor::address(), "path": crate::registrydoor::team_path(&slug) }),
            )
        }
        Op::RevokeRegistryToken { id } => {
            let team_id: String =
                sqlx::query_scalar("SELECT team_id FROM pyo.registry_tokens WHERE id = $1")
                    .bind(&id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Registry token"))?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let name: String =
                sqlx::query_scalar("DELETE FROM pyo.registry_tokens WHERE id = $1 RETURNING name")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            wake.extend(crate::registrydoor::sync_clusters(tx, &team_id, None).await?);
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.registry",
                "info",
                &format!("Revoked the Pyo registry token {name}"),
                json!({ "kind": "integration", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::SaveSecretStore {
            id,
            team_id,
            kind,
            name,
            addr,
            options,
            credential,
        } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            if !matches!(
                kind.as_str(),
                "vault" | "openbao" | "infisical" | "aws" | "gcp" | "azure" | "doppler"
            ) {
                return Err(ApiError::bad_request("Choose a supported secret store."));
            }
            let name = require_text(&name, "Name", 60)?;
            let fixed = crate::secretstores::default_address(&kind, &options)?;
            let addr = if addr.trim().is_empty() {
                fixed.unwrap_or_default()
            } else {
                addr
            };
            let addr = crate::secretstores::check_address(&addr)
                .await?
                .as_str()
                .trim_end_matches('/')
                .to_owned();
            let saved = match &id {
                Some(id) => Some(crate::secretstores::load(tx, &team_id, id).await?),
                None => None,
            };
            let credential = match credential.filter(|c| !c.trim().is_empty()) {
                Some(c) => c.trim().to_owned(),
                None => saved
                    .map(|s| s.credential)
                    .ok_or_else(|| ApiError::bad_request("Enter the store's credential."))?,
            };
            let store = crate::secretstores::Store {
                name: name.clone(),
                kind: kind.clone(),
                addr: addr.clone(),
                options: options.clone(),
                credential,
            };
            crate::secretstores::check_connection(&store).await?;
            let sealed = crate::vault::get()
                .seal(&team_id, &store.credential)
                .await?;
            if !crate::vault::Vault::is_sealed(&sealed) {
                return Err(ApiError::new(
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    "This installation has no master key, so it can't store credentials.",
                ));
            }
            let id = id.unwrap_or_else(|| new_id("sst"));
            sqlx::query(
                "INSERT INTO pyo.secret_stores (id, team_id, kind, name, addr, options, credential) VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (id) DO UPDATE SET name = excluded.name, addr = excluded.addr, options = excluded.options, credential = excluded.credential",
            )
            .bind(&id)
            .bind(&team_id)
            .bind(&kind)
            .bind(&name)
            .bind(&addr)
            .bind(&options)
            .bind(&sealed)
            .execute(&mut **tx)
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.connected",
                "info",
                &format!("Connected secret store {name}"),
                json!({ "kind": "integration", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "id": id }))
        }
        Op::RemoveSecretStore { id } => {
            let team_id = team_of(tx, "secret_stores", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let used: Option<String> = sqlx::query_scalar("SELECT a.name FROM pyo.services a, jsonb_array_elements(a.spec->'secretImports') i WHERE a.team_id = $1 AND jsonb_typeof(a.spec->'secretImports') = 'array' AND i->>'storeId' = $2 AND NOT a.deleting LIMIT 1")
                .bind(&team_id)
                .bind(&id)
                .fetch_optional(&mut **tx)
                .await?;
            if let Some(service) = used {
                return Err(ApiError::conflict(format!(
                    "{service} imports from this store. Remove the import first."
                )));
            }
            let name: String =
                sqlx::query_scalar("DELETE FROM pyo.secret_stores WHERE id = $1 RETURNING name")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.removed",
                "info",
                &format!("Removed secret store {name}"),
                json!({ "kind": "integration", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::AddAlertChannel {
            id,
            team_id,
            kind,
            name,
            events,
            webhook_url,
            token,
            chat_id,
            secret,
        } => {
            client_id(&id, "alc")?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let given = crate::alerts::Given {
                webhook_url,
                token,
                chat_id,
                secret,
            };
            crate::alerts::add(tx, &id, &team_id, &kind, &name, events.as_deref(), &given).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.added",
                "info",
                &format!("Added alert channel {}", name.trim()),
                json!({ "kind": "integration", "id": id, "label": name.trim() }),
                json!({}),
            )
            .await?;
            Ok(json!({ "ok": true, "id": id }))
        }
        Op::UpdateAlertChannel {
            id,
            name,
            events,
            webhook_url,
            token,
            chat_id,
            secret,
        } => {
            let team_id = team_of(tx, "alert_channels", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let given = crate::alerts::Given {
                webhook_url,
                token,
                chat_id,
                secret,
            };
            let name = crate::alerts::update(
                tx,
                &id,
                &team_id,
                name.as_deref(),
                events.as_deref(),
                &given,
            )
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.saved",
                "info",
                &format!("Changed alert channel {name}"),
                json!({ "kind": "integration", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::RemoveAlertChannel { id } => {
            let team_id = team_of(tx, "alert_channels", &id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            let name: String =
                sqlx::query_scalar("DELETE FROM pyo.alert_channels WHERE id = $1 RETURNING name")
                    .bind(&id)
                    .fetch_one(&mut **tx)
                    .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.removed",
                "info",
                &format!("Removed alert channel {name}"),
                json!({ "kind": "integration", "id": id, "label": name }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::CheckSecretImport { store_id, path } => {
            let team_id = team_of(tx, "secret_stores", &store_id).await?;
            require_role(tx, user, &team_id, Role::Developer).await?;
            let store = crate::secretstores::load(tx, &team_id, &store_id).await?;
            let mut keys: Vec<String> = crate::secretstores::read(&store, &path)
                .await?
                .into_iter()
                .map(|(k, _)| k)
                .filter(|k| crate::secretstores::env_key(k))
                .collect();
            keys.sort();
            Ok(json!({ "ok": true, "keys": keys }))
        }
        Op::SaveHetzner { team_id, token } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            let out = crate::cloud::save(s, &team_id, &token).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.added",
                "info",
                "Connected Hetzner",
                json!({ "kind": "integration", "id": "hetzner", "label": "Hetzner" }),
                json!({}),
            )
            .await?;
            Ok(out)
        }
        Op::TestHetzner { team_id } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            crate::cloud::test(s, &team_id).await
        }
        Op::RemoveHetzner { team_id } => {
            require_role(tx, user, &team_id, Role::Admin).await?;
            crate::cloud::remove(&s.db, &team_id).await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "integration.removed",
                "info",
                "Disconnected Hetzner",
                json!({ "kind": "integration", "id": "hetzner", "label": "Hetzner" }),
                json!({}),
            )
            .await?;
            Ok(ok)
        }
        Op::CreateCloudServer {
            id,
            cluster_id,
            name,
            provider,
            location,
            server_type,
            builder,
            ssh_key,
            tags,
            confirm,
        } => {
            client_id(&id, "cs")?;
            let team_id = team_of(tx, "clusters", &cluster_id).await?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            cloud_provider(provider.as_deref())?;
            require_dns_label(&name, "Server name")?;
            if CLUSTER_PAGES.contains(&name.as_str()) {
                return Err(ApiError::bad_request(
                    "That name is used by a cluster page. Pick another.",
                ));
            }
            let tags = valid_tags(&tags)?;
            let ssh_key = cloud_ssh_key(ssh_key)?;
            cloud_name_free(tx, &cluster_id, &name).await?;
            crate::cloud::needs_tailscale(&s.db, Some(&cluster_id)).await?;
            let p = crate::cloud::provider(&s.db, &team_id).await?;
            let catalog = crate::cloud::catalog(&s.db, &team_id).await?;
            let monthly = catalog.pick(&location, &server_type)?;
            if !confirm {
                return Err(ApiError::needs_confirm(format!(
                    "{name} costs {} a month at Hetzner ({server_type} in {location}, before VAT).",
                    money(&catalog.currency, monthly)
                )));
            }
            save_server_tags(tx, &cluster_id, &name, &tags).await?;
            let parts = join_parts(tx, s, &team_id, &cluster_id, &name, wake).await?;
            // It's on the tailnet before it asks: no key in its details.
            let material = crate::cloud::bootstrap::Material::new(
                format!("{}/join.sh", parts.base),
                &crate::join::pinned(
                    &parts.base,
                    crate::join::args(&parts.join(&name, builder, false)),
                ),
            );
            if builder {
                let cluster_name: String =
                    sqlx::query_scalar("SELECT name FROM pyo.clusters WHERE id = $1")
                        .bind(&cluster_id)
                        .fetch_one(&mut **tx)
                        .await?;
                sqlx::query(
                    "INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, info, status_message)
                     VALUES ($1, $2, $3, 'server', $4, $5, $6, jsonb_build_object('specVersion', 0), $7)",
                )
                .bind(new_id("bld"))
                .bind(&team_id)
                .bind(&name)
                .bind(&cluster_id)
                .bind(&name)
                .bind(sha256_hex(&secret_token()))
                .bind(format!("Waiting for {name} to join {cluster_name}."))
                .execute(&mut **tx)
                .await?;
            }
            let made = make_cloud_server(
                s,
                &p,
                CloudNew {
                    id: &id,
                    team_id: &team_id,
                    owner: crate::cloud::Owner::Cluster(&cluster_id),
                    name: &name,
                    location: &location,
                    server_type: &server_type,
                    monthly,
                    currency: &catalog.currency,
                    first: false,
                    builder,
                    tailscale_key: &parts.tailscale_key,
                    material,
                    ssh_key: ssh_key.as_deref(),
                    by: &user.name,
                },
                tx,
            )
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "server.join",
                "info",
                &format!(
                    "Creating {name} at Hetzner ({server_type}, {} a month)",
                    money(&catalog.currency, monthly)
                ),
                json!({ "kind": "server", "id": name, "label": name }),
                json!({ "clusterId": cluster_id, "cloudServerId": id }),
            )
            .await?;
            Ok(made)
        }
        Op::CreateCloudCluster {
            id,
            team_id,
            name,
            server_id,
            provider,
            location,
            server_type,
            ssh_key,
            tags,
            confirm,
        } => {
            client_id(&id, "cl")?;
            client_id(&server_id, "cs")?;
            require_role(tx, user, &team_id, Role::Admin).await?;
            cloud_provider(provider.as_deref())?;
            require_dns_label(&name, "Cluster name")?;
            reserved_cluster_name(&name)?;
            let server = format!("{name}-1");
            require_dns_label(&server, "Cluster name")?;
            let tags = valid_tags(&tags)?;
            let ssh_key = cloud_ssh_key(ssh_key)?;
            crate::cloud::needs_tailscale(&s.db, None).await?;
            let p = crate::cloud::provider(&s.db, &team_id).await?;
            let catalog = crate::cloud::catalog(&s.db, &team_id).await?;
            let monthly = catalog.pick(&location, &server_type)?;
            if !confirm {
                return Err(ApiError::needs_confirm(format!(
                    "{server} costs {} a month at Hetzner ({server_type} in {location}, before VAT).",
                    money(&catalog.currency, monthly)
                )));
            }
            crate::check_add_server(tx, &team_id).await?;
            let token = secret_token();
            sqlx::query("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, tags) VALUES ($1, $2, $3, $4, $5)")
                .bind(&id)
                .bind(&team_id)
                .bind(&name)
                .bind(sha256_hex(&token))
                .bind(&tags)
                .execute(&mut **tx)
                .await?;
            sqlx::query("UPDATE pyo.teams SET default_cluster_id = coalesce(default_cluster_id, $2) WHERE id = $1").bind(&team_id).bind(&id).execute(&mut **tx).await?;
            let (api, tailscale_key, registry) =
                reach(tx, s, &id, "Pyo: connect a cluster").await?;
            // It's on the tailnet before it asks: no key in its details.
            let base = crate::join::scripts_url(Some(&api));
            let material = crate::cloud::bootstrap::Material::new(
                format!("{base}/connect.sh"),
                &crate::join::pinned(
                    &base,
                    crate::join::connect_args(
                        &api,
                        &token,
                        None,
                        registry.as_ref().map(|(r, t)| (r.as_str(), t.as_str())),
                    ),
                ),
            );
            let made = make_cloud_server(
                s,
                &p,
                CloudNew {
                    id: &server_id,
                    team_id: &team_id,
                    owner: crate::cloud::Owner::Cluster(&id),
                    name: &server,
                    location: &location,
                    server_type: &server_type,
                    monthly,
                    currency: &catalog.currency,
                    first: true,
                    builder: false,
                    tailscale_key: &tailscale_key,
                    material,
                    ssh_key: ssh_key.as_deref(),
                    by: &user.name,
                },
                tx,
            )
            .await?;
            log_activity(
                tx,
                &team_id,
                &user.name,
                "cluster.created",
                "info",
                &format!(
                    "Creating cluster {name} at Hetzner ({server_type}, {} a month)",
                    money(&catalog.currency, monthly)
                ),
                json!({ "kind": "cluster", "id": id, "label": name }),
                json!({ "cloudServerId": server_id }),
            )
            .await?;
            Ok(made)
        }
        Op::DeleteCloudServer { id, confirm } => {
            delete_cloud_server(tx, user, &id, confirm, wake).await
        }
        // Run by outside_tx, with no transaction open: each waits for the
        // cluster's agent.
        Op::PlanTailscaleSetup { .. }
        | Op::SetUpTailscale { .. }
        | Op::SaveTailscale { .. }
        | Op::TestTailscale { .. }
        | Op::RemoveTailscale { .. }
        | Op::MoveClusterToTailnet { .. }
        | Op::RenameTailscaleName { .. } => {
            Err(anyhow::anyhow!("tailscale runs outside the transaction").into())
        }
        Op::TestAlertChannel { .. } => {
            Err(anyhow::anyhow!("an alert test runs outside the transaction").into())
        }
        Op::SetPublicDashboard { open } => {
            require_admin(user)?;
            crate::publicdash::set_open(&s.db, open).await?;
            log_setting(
                tx,
                user,
                "public-dashboard",
                if open {
                    "Turned the public dashboard on"
                } else {
                    "Turned the public dashboard off"
                },
            )
            .await?;
            Ok(ok)
        }
        Op::ConnectCloudflare { team_id, token } => {
            crate::cloudflare::connect(s, tx, user, &team_id, &token).await
        }
        Op::TestCloudflare { team_id } => crate::cloudflare::test(s, tx, user, &team_id).await,
        Op::RemoveCloudflare { team_id } => crate::cloudflare::remove(tx, user, &team_id).await,
        Op::CreateDnsRecord {
            service_id,
            domain_id,
            proxied,
            replace,
        } => {
            crate::paths::held_here(tx, &service_id, &domain_id).await?;
            crate::cloudflare::create_record(s, tx, user, &service_id, &domain_id, proxied, replace)
                .await
        }
        Op::DeleteDnsRecord {
            service_id,
            domain_id,
        } => crate::cloudflare::delete_record(s, tx, user, &service_id, &domain_id).await,
        Op::RemoveDomain {
            service_id,
            domain_id,
            keep_dns_record,
            restore_records,
        } => {
            remove_domain(
                s,
                tx,
                user,
                &service_id,
                &domain_id,
                keep_dns_record,
                restore_records,
                wake,
            )
            .await
        }
        Op::SetClusterTraffic {
            cluster_id,
            mode,
            default_domain,
            account_id,
            ports_public,
        } => {
            crate::cloudflare::tunnel_ops::set_traffic(
                s,
                tx,
                user,
                &cluster_id,
                &mode,
                default_domain.as_deref(),
                account_id.as_deref(),
                ports_public,
                wake,
            )
            .await
        }
        Op::SetDomainTunnel {
            service_id,
            domain_id,
            on,
            replace,
            finish,
            restore,
        } => {
            crate::paths::held_here(tx, &service_id, &domain_id).await?;
            crate::cloudflare::tunnel_ops::set_domain(
                s,
                tx,
                user,
                &service_id,
                &domain_id,
                on,
                replace,
                finish,
                restore,
                wake,
            )
            .await
        }
        Op::RemoveClusterTunnel {
            cluster_id,
            restore_records,
        } => crate::cloudflare::tunnel_ops::remove(tx, user, &cluster_id, restore_records, wake).await,
        Op::SetClusterPaths {
            cluster_id,
            public,
            tunnel,
            tailnet,
            public_ports,
            proxy_protocol,
            default_domain,
            account_id,
            move_to_tunnel,
            restore_records,
            confirm,
        } => {
            let ask = crate::traffic_paths::Ask {
                public,
                tunnel,
                tailnet,
                public_ports,
                proxy_protocol,
                default_domain,
                account_id,
                move_to_tunnel,
                restore_records,
                confirm,
            };
            crate::traffic_paths::set(s, tx, user, &cluster_id, ask, wake).await
        }
        Op::SetClusterGateway {
            cluster_id,
            http3,
            compression,
            tls_min,
            request_timeout,
            idle_timeout,
        } => {
            let ask = crate::gateway_settings::Ask {
                http3,
                compression,
                tls_min,
                request_timeout,
                idle_timeout,
            };
            crate::gateway_settings::set(tx, user, &cluster_id, ask, wake).await
        }
        Op::RotateTunnelToken { cluster_id } => {
            crate::cloudflare::tunnel_ops::rotate(tx, user, &cluster_id).await
        }
        Op::UpdateProfile { name, timezone } => {
            let name = require_text(&name, "Name", 80)?;
            let tz = require_text(&timezone, "Time zone", 64)?;
            sqlx::query("UPDATE pyo.users SET name = $2, timezone = $3 WHERE id = $1")
                .bind(&user.id)
                .bind(name)
                .bind(tz)
                .execute(&mut **tx)
                .await?;
            Ok(ok)
        }
    }
}

/// `removeDomain`: what the dashboard does when a domain is removed. The
/// records first (put back, or Pyo's own deleted), then the service saved
/// without the domain, so it goes live in place.
#[allow(clippy::too_many_arguments)]
async fn remove_domain(
    s: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    domain: &str,
    keep_dns_record: bool,
    restore_records: bool,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let team_id = team_of(tx, "services", service_id).await?;
    require_role(tx, user, &team_id, Role::Developer).await?;
    let spec: Value =
        sqlx::query_scalar("SELECT spec FROM pyo.services WHERE id = $1 AND NOT deleting")
            .bind(service_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| ApiError::not_found("Service"))?;
    let want = domain.trim().to_lowercase();
    let d = spec["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| {
            d["id"] == json!(domain)
                || d["hostname"].as_str().map(str::to_lowercase).as_deref() == Some(&want)
        })
        .cloned()
        .ok_or_else(|| ApiError::not_found("Domain"))?;
    let domain_id = d["id"].as_str().unwrap_or("").to_owned();
    // Pyo's record of it in Cloudflare: whether Pyo made one, and what it replaced.
    let record: Option<(bool, Value)> = sqlx::query_as(
        "SELECT record_id IS NOT NULL, coalesce(previous, '[]'::jsonb) FROM pyo.dns_records WHERE service_id = $1 AND domain_id = $2",
    )
    .bind(service_id)
    .bind(&domain_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (mine, previous) = record.unwrap_or((false, json!([])));
    // Other services still route paths of its hostname: its record (and
    // the tunnel) stay, with the entry that takes it over.
    let host = d["hostname"].as_str().unwrap_or("").to_lowercase();
    let shared = crate::paths::shared(tx, &team_id, service_id, &domain_id, &host).await?;
    let restore =
        !shared && restore_records && previous.as_array().is_some_and(|p| !p.is_empty());
    if restore {
        // Putting back the old records replaces Pyo's own as well.
        nested(
            s,
            tx,
            user,
            Op::SetDomainTunnel {
                service_id: service_id.to_owned(),
                domain_id: domain_id.clone(),
                on: false,
                replace: false,
                finish: false,
                restore: true,
            },
            wake,
        )
        .await?;
    } else if mine && !keep_dns_record && !shared {
        nested(
            s,
            tx,
            user,
            Op::DeleteDnsRecord {
                service_id: service_id.to_owned(),
                domain_id: domain_id.clone(),
            },
            wake,
        )
        .await?;
    }
    // The service as saved, without the domain. A port no domain routes to
    // anymore isn't public.
    let mut service = spec;
    if let Some(ds) = service["domains"].as_array_mut() {
        ds.retain(|x| x["id"] != json!(domain_id));
    }
    let used: Vec<Value> = service["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| x["portName"].clone())
        .collect();
    for p in service["ports"].as_array_mut().into_iter().flatten() {
        if p["exposure"] == json!("http") && !used.contains(&p["name"]) {
            p["exposure"] = json!("internal");
        }
    }
    service["id"] = json!(service_id);
    nested(
        s,
        tx,
        user,
        Op::SaveService {
            service,
            deployment_id: None,
            trigger: None,
            confirm: false,
        },
        wake,
    )
    .await?;
    Ok(json!({ "ok": true, "removed": d["hostname"] }))
}

pub async fn service_ref(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
) -> ApiResult<ServiceRef> {
    let (id, name, namespace, spec): (String, String, String, Value) =
        sqlx::query_as("SELECT a.id, a.name, p.namespace, a.spec FROM pyo.services a JOIN pyo.projects p ON p.id = a.project_id WHERE a.id = $1")
            .bind(service_id)
            .fetch_one(&mut **tx)
            .await?;
    let kind = match spec["workloadKind"].as_str() {
        Some("StatefulSet") => "StatefulSet",
        Some("CronJob") => "CronJob",
        _ => "Deployment",
    };
    Ok(ServiceRef {
        service_id: id,
        name,
        namespace,
        workload_kind: kind.into(),
    })
}

/// A service delete's activity entry keeps the title it gets once the
/// agent says the service is gone, under this key, until then.
const DONE_TITLE: &str = "doneTitle";

/// A service delete's activity titles: while the agent removes it, and
/// once it's gone.
struct DeleteTitles {
    doing: String,
    done: String,
}

fn delete_titles(name: &str, volumes: &[String], delete_volumes: bool) -> DeleteTitles {
    match (volumes.len(), delete_volumes) {
        (0, _) => DeleteTitles {
            doing: format!("Deleting {name}"),
            done: format!("Deleted {name}"),
        },
        (_, true) => DeleteTitles {
            doing: format!("Deleting {name} and its volumes"),
            done: format!("Deleted {name} and its volumes"),
        },
        (_, false) => DeleteTitles {
            doing: format!("Deleting {name}. Keeping its volumes {}.", volumes.join(", ")),
            done: format!("Deleted {name}. Kept its volumes {}.", volumes.join(", ")),
        },
    }
}

/// What the team reads when the agent couldn't delete a service.
pub(crate) fn delete_failed_text(name: &str) -> String {
    format!("Couldn't delete {name}. Try again, or delete the project.")
}

/// Whether anything of a service may be on its cluster: it was deployed,
/// or a command for it was ever queued. One that never was (its first
/// deploy cancelled before it went out) has nothing there, maybe not
/// even its namespace.
async fn reached_cluster(tx: &mut Transaction<'_, Postgres>, service_id: &str) -> ApiResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT a.current_deployment_id IS NOT NULL OR EXISTS (
                  SELECT 1 FROM pyo.commands c WHERE c.cluster_id = a.cluster_id
                     AND (c.command->>'serviceId' = a.id OR c.command->'service'->>'serviceId' = a.id))
           FROM pyo.services a WHERE a.id = $1",
    )
    .bind(service_id)
    .fetch_one(&mut **tx)
    .await?)
}

/// The agent finished deleting a service (`delete_service`). Done: its
/// row goes, the volumes deleted with it go next, and the activity entry
/// says "Deleted …". Failed: it's back, its volumes are kept, and the
/// team reads why on the service and in the activity.
pub(crate) async fn service_delete_finished(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    service_id: &str,
    ok: bool,
    message: Option<&str>,
) -> ApiResult<()> {
    crate::volumes::service_deleted(tx, cluster_id, service_id, ok).await?;
    if ok {
        let gone: Option<String> = sqlx::query_scalar(
            "DELETE FROM pyo.services WHERE id = $1 AND cluster_id = $2 AND deleting RETURNING team_id",
        )
        .bind(service_id)
        .bind(cluster_id)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(team_id) = gone {
            settle_delete_entry(tx, &team_id, service_id, true).await?;
        }
        return Ok(());
    }
    let back: Option<(String, String, String)> = sqlx::query_as(
        "SELECT team_id, name, project_id FROM pyo.services WHERE id = $1 AND cluster_id = $2 AND deleting",
    )
    .bind(service_id)
    .bind(cluster_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((team_id, name, project_id)) = back else {
        return Ok(());
    };
    tracing::warn!(cluster = %cluster_id, service = %service_id, error = message.unwrap_or(""), "the agent couldn't delete the service");
    let why = delete_failed_text(&name);
    sqlx::query("UPDATE pyo.services SET deleting = false, delete_error = $2 WHERE id = $1")
        .bind(service_id)
        .bind(&why)
        .execute(&mut **tx)
        .await?;
    settle_delete_entry(tx, &team_id, service_id, false).await?;
    log_activity(
        tx,
        &team_id,
        "pyo",
        "service.delete_failed",
        "failure",
        &why,
        json!({ "kind": "service", "id": service_id, "label": name }),
        json!({ "projectId": project_id, "serviceId": service_id }),
    )
    .await?;
    Ok(())
}

/// A service delete's activity entry ("Deleting …"), once the agent
/// answered: its final title when `done`, else as it is.
async fn settle_delete_entry(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    service_id: &str,
    done: bool,
) -> ApiResult<()> {
    let set = if done {
        "(data - $3) || jsonb_build_object('title', data->$3)"
    } else {
        "data - $3"
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE pyo.activity SET data = {set}
          WHERE team_id = $1 AND data->>'type' = 'service.deleted' AND data->'target'->>'id' = $2 AND data ? $3"
    )))
    .bind(team_id)
    .bind(service_id)
    .bind(DONE_TITLE)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What a saveCronJob sets. None keeps what the job has.
struct CronChange {
    name: Option<String>,
    schedule: Option<String>,
    command: Option<String>,
    paused: Option<bool>,
}

/// A service's cron job with `c` on top of `old`, checked. A new one needs
/// its name, schedule and command.
fn cron_task(
    id: &str,
    old: Option<&pyo_proto::CronTask>,
    c: CronChange,
) -> ApiResult<pyo_proto::CronTask> {
    let name = c.name.or(old.map(|o| o.name.clone())).unwrap_or_default();
    let name = require_text(&name, "Name", 60)?;
    let schedule = c
        .schedule
        .or(old.map(|o| o.schedule.clone()))
        .unwrap_or_default();
    let schedule = schedule.split_whitespace().collect::<Vec<_>>().join(" ");
    check_schedule(&schedule)?;
    let command = c
        .command
        .or(old.map(|o| o.command.clone()))
        .unwrap_or_default();
    let command = command.trim().to_owned();
    if command.is_empty() || command.len() > 4096 {
        return Err(ApiError::bad_request(
            "Enter the command to run, like npm run cleanup.",
        ));
    }
    Ok(pyo_proto::CronTask {
        id: id.to_owned(),
        name,
        schedule,
        command,
        paused: c.paused.unwrap_or(old.is_some_and(|o| o.paused)),
    })
}

/// Change a service's cron jobs and send the whole list to its cluster.
/// `change` gives the activity's title.
async fn update_cron_jobs(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service_id: &str,
    wake: &mut Vec<String>,
    change: impl FnOnce(&mut Vec<pyo_proto::CronTask>) -> ApiResult<String>,
) -> ApiResult<()> {
    let team_id = team_of(tx, "services", service_id).await?;
    require_role(tx, user, &team_id, Role::Developer).await?;
    let (cluster_id, current, name, spec): (String, Option<String>, String, Value) =
        sqlx::query_as("SELECT cluster_id, current_deployment_id, name, spec FROM pyo.services WHERE id = $1 FOR UPDATE").bind(service_id).fetch_one(&mut **tx).await?;
    if spec["workloadKind"] == json!("CronJob") {
        return Err(ApiError::conflict(format!(
            "{name} is a cron job already. Change its schedule in its settings."
        )));
    }
    if current.is_none() {
        return Err(ApiError::conflict(format!(
            "Deploy {name} first: its cron jobs run with its image."
        )));
    }
    // Its runs would need the volume while the service holds it.
    let single_writer: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.volumes WHERE service_id = $1 AND data->>'accessMode' = 'ReadWriteOnce')").bind(service_id).fetch_one(&mut **tx).await?;
    if single_writer {
        return Err(ApiError::conflict(format!(
            "{name} has a volume only one server can use, so cron jobs can't run alongside it."
        )));
    }
    let mut jobs: Vec<pyo_proto::CronTask> =
        serde_json::from_value(spec["cronJobs"].clone()).unwrap_or_default();
    let title = change(&mut jobs)?;
    let value = json!(jobs);
    sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{cronJobs}', $2), updated_at = now() WHERE id = $1").bind(service_id).bind(&value).execute(&mut **tx).await?;
    if let Some(current) = &current {
        sqlx::query(
            "UPDATE pyo.deployments SET spec = jsonb_set(spec, '{cronJobs}', $2) WHERE id = $1",
        )
        .bind(current)
        .bind(&value)
        .execute(&mut **tx)
        .await?;
    }
    let service = service_ref(tx, service_id).await?;
    deploy::enqueue(tx, &cluster_id, Command::SyncCronJobs { service, jobs }).await?;
    log_activity(
        tx,
        &team_id,
        &user.name,
        "service.updated",
        "info",
        &format!("{title} on {name}"),
        json!({ "kind": "service", "id": service_id, "label": name }),
        json!({ "serviceId": service_id }),
    )
    .await?;
    wake.push(cluster_id);
    Ok(())
}

async fn service_command(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    id: &str,
    wake: &mut Vec<String>,
    restart: bool,
) -> ApiResult<Value> {
    let team_id = team_of(tx, "services", id).await?;
    require_role(tx, user, &team_id, Role::Developer).await?;
    let (cluster_id, current, name, project_id): (String, Option<String>, String, String) =
        sqlx::query_as("SELECT cluster_id, current_deployment_id, name, project_id FROM pyo.services WHERE id = $1").bind(id).fetch_one(&mut **tx).await?;
    if current.is_none() {
        return Err(ApiError::conflict("This service hasn't been deployed yet."));
    }
    crate::volumes::not_restoring(tx, id).await?;
    if !restart {
        crate::splits::none_running(
            tx,
            id,
            "This service's traffic is split between two versions. Stop the split first.",
        )
        .await?;
    }
    let service = service_ref(tx, id).await?;
    let cron = service.workload_kind == "CronJob";
    let (cmd, kind, title, status) = if restart {
        (
            Command::Restart(service),
            "service.restarted",
            if cron {
                format!("Ran {name}")
            } else {
                format!("Restarted {name}")
            },
            "running",
        )
    } else {
        (
            Command::Stop(service),
            "service.stopped",
            format!("Stopped {name}"),
            "stopped",
        )
    };
    deploy::enqueue(tx, &cluster_id, cmd).await?;
    if !restart {
        sqlx::query("UPDATE pyo.services SET status = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(status)
            .execute(&mut **tx)
            .await?;
    }
    log_activity(
        tx,
        &team_id,
        &user.name,
        kind,
        "info",
        &title,
        json!({ "kind": "service", "id": id, "label": name }),
        json!({ "projectId": project_id, "serviceId": id, "clusterId": cluster_id }),
    )
    .await?;
    wake.push(cluster_id);
    Ok(json!({ "ok": true }))
}

async fn node_command(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    server_id: &str,
    wake: &mut Vec<String>,
    make: impl FnOnce(String) -> Command,
) -> ApiResult<Value> {
    let (cluster_id, team_id, name): (String, String, String) =
        sqlx::query_as("SELECT n.cluster_id, c.team_id, n.name FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id WHERE n.id = $1")
            .bind(server_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| ApiError::not_found("Server"))?;
    require_role(tx, user, &team_id, Role::Admin).await?;
    deploy::enqueue(tx, &cluster_id, make(name)).await?;
    wake.push(cluster_id);
    Ok(json!({ "ok": true }))
}

/// Takes a cluster out of Pyo. Normally only one without services; `force`
/// also takes one that has been unreachable for a while, with its services
/// (their deployments and the rest go with them) — nothing is sent to the
/// cluster, so whatever still runs there is left alone. Its databases,
/// volumes, pending commands, rules and builders go with the cluster's row.
async fn remove_cluster(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    id: &str,
    force: bool,
) -> ApiResult<Value> {
    let team_id = team_of(tx, "clusters", id).await?;
    require_role(tx, user, &team_id, Role::Admin).await?;
    // Reachable: heard from in the last 10 minutes (its status turns
    // unreachable after one; this rides out restarts and short outages).
    let (name, reachable): (String, bool) = sqlx::query_as("SELECT name, coalesce(last_seen_at > now() - interval '10 minutes', false) FROM pyo.clusters WHERE id = $1 FOR UPDATE")
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if force && reachable {
        return Err(ApiError::conflict(
            "This cluster is reachable. Delete or move its services, then remove it.",
        ));
    }
    let services: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pyo.services WHERE cluster_id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if services > 0 && !force {
        return Err(ApiError::conflict(
            "Delete or move the services on this cluster first.",
        ));
    }
    // Backups that were waiting on it won't run; database backups set up on
    // it can't run anymore.
    sqlx::query("UPDATE pyo.backups SET status = 'failed', error = 'The cluster was removed.', finished_at = now() WHERE cluster_id = $1 AND status IN ('queued', 'running')")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM pyo.backup_databases WHERE cluster_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM pyo.services WHERE cluster_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE pyo.teams SET default_cluster_id = NULL WHERE default_cluster_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM pyo.clusters WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    if force {
        log_activity(
            tx,
            &team_id,
            &user.name,
            "cluster.removed",
            "warning",
            &format!("Removed unreachable cluster {name} and what Pyo had on it"),
            json!({ "kind": "cluster", "id": id, "label": name }),
            json!({}),
        )
        .await?;
    }
    Ok(json!({ "ok": true }))
}

/// Detached volumes whose data is on this server's disk, by name.
async fn detached_volumes_on(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    server: &str,
) -> ApiResult<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT data->>'name' FROM pyo.volumes WHERE cluster_id = $1 AND service_id IS NULL AND NOT deleting AND data->>'server' = $2 ORDER BY data->>'name'")
        .bind(cluster_id)
        .bind(server)
        .fetch_all(&mut **tx)
        .await?)
}

/// Start taking a server out of its cluster. Refused for the control plane,
/// the last server, and (unless forced) an offline server or one running
/// services or detached volumes that keep data on its disk or are pinned to its location alone.
/// Builders on it are removed with it.
async fn remove_node(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    server_id: &str,
    force: bool,
    wake: &mut Vec<String>,
) -> ApiResult<Value> {
    let (cluster_id, team_id, name, report, location, removal): (String, String, String, Value, String, Option<Value>) = sqlx::query_as(
        "SELECT n.cluster_id, c.team_id, n.name, n.report, coalesce(n.location, c.location), n.removal
           FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id WHERE n.id = $1",
    )
    .bind(server_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| ApiError::not_found("Server"))?;
    require_role(tx, user, &team_id, Role::Admin).await?;
    if removal
        .as_ref()
        .is_some_and(|r| matches!(r["state"].as_str(), Some("draining" | "removing")))
    {
        return Err(ApiError::conflict(format!(
            "{name} is already being removed."
        )));
    }
    if report["roles"]
        .as_array()
        .is_some_and(|r| r.iter().any(|x| x == "control-plane" || x == "master"))
    {
        return Err(ApiError::bad_request(format!(
            "{name} runs the cluster itself (control plane), so it can't be removed. Delete the cluster instead."
        )));
    }
    let others: Vec<(String, Value)> = sqlx::query_as("SELECT coalesce(n.location, c.location), n.report FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id WHERE n.cluster_id = $1 AND n.id <> $2 AND n.removal IS NULL")
        .bind(&cluster_id)
        .bind(server_id)
        .fetch_all(&mut **tx)
        .await?;
    if others.is_empty() {
        return Err(ApiError::bad_request(format!(
            "{name} is the cluster's only server. Delete the cluster instead."
        )));
    }
    // No service may leave from it.
    crate::outbound_server::not_in_use(tx, &cluster_id, &name).await?;
    let online = report["status"] == json!("ready");
    if !force {
        if !online {
            return Err(ApiError::bad_request(format!(
                "{name} is offline, so its services can't be moved off it gracefully. Remove it by force instead."
            )));
        }
        // Running services that keep data on its disk can't move.
        let stateful: Vec<String> = sqlx::query_scalar(
            "SELECT a.name FROM pyo.services a
              WHERE a.cluster_id = $1 AND EXISTS (SELECT 1 FROM pyo.volumes v WHERE v.service_id = a.id)
                AND EXISTS (SELECT 1 FROM jsonb_array_elements(coalesce(a.runtime->'replicas', '[]')) r WHERE r->>'server' = $2)
              ORDER BY a.name",
        )
        .bind(&cluster_id)
        .bind(&name)
        .fetch_all(&mut **tx)
        .await?;
        if !stateful.is_empty() {
            return Err(ApiError::bad_request(format!(
                "Move or delete these services first. Their volumes keep data on {name}'s disk: {}.",
                stateful.join(", ")
            )));
        }
        // So do detached volumes on a one-server storage class (`server`).
        let detached = detached_volumes_on(tx, &cluster_id, &name).await?;
        if !detached.is_empty() {
            return Err(ApiError::bad_request(format!(
                "Delete these volumes first. They keep data on {name}'s disk: {}.",
                detached.join(", ")
            )));
        }
        // Services pinned to a place only this server is in would have nowhere to run.
        let pinned: Vec<(String, String)> = sqlx::query_as("SELECT name, spec->>'location' FROM pyo.services WHERE cluster_id = $1 AND coalesce(spec->>'location', '') <> ''")
            .bind(&cluster_id)
            .fetch_all(&mut **tx)
            .await?;
        let in_place = |pin: &str, loc: &str| match (
            pyo_proto::location_labels(pin),
            pyo_proto::location_labels(loc),
        ) {
            (Some((cc, zone)), Some((ncc, nzone))) => {
                cc == ncc && (zone.is_none() || zone == nzone)
            }
            _ => false,
        };
        let stranded: Vec<String> = pinned
            .into_iter()
            .filter(|(_, pin)| {
                in_place(pin, &location)
                    && !others
                        .iter()
                        .any(|(loc, r)| r["status"] == json!("ready") && in_place(pin, loc))
            })
            .map(|(n, _)| n)
            .collect();
        if !stranded.is_empty() {
            return Err(ApiError::bad_request(format!(
                "These services are pinned to {}, and {name} is the only server there: {}. Change their location first.",
                location,
                stranded.join(", ")
            )));
        }
    }
    // Builders pinned to it go with it.
    let builders: Vec<String> = sqlx::query_scalar("DELETE FROM pyo.builders WHERE kind = 'cluster' AND cluster_id = $1 AND server = $2 RETURNING id").bind(&cluster_id).bind(&name).fetch_all(&mut **tx).await?;
    for builder_id in builders {
        deploy::enqueue(tx, &cluster_id, Command::RemoveBuilder { builder_id }).await?;
    }
    let state = if force { "removing" } else { "draining" };
    sqlx::query("UPDATE pyo.servers SET removal = $2 WHERE id = $1")
        .bind(server_id)
        .bind(json!({ "state": state, "force": force, "by": user.name, "startedAt": pyo_proto::now_ms() }))
        .execute(&mut **tx)
        .await?;
    deploy::enqueue(
        tx,
        &cluster_id,
        Command::RemoveServer {
            server: name.clone(),
            force,
        },
    )
    .await?;
    let title = if force {
        format!("Removing server {name} by force")
    } else {
        format!("Removing server {name}")
    };
    log_activity(
        tx,
        &team_id,
        &user.name,
        "server.removed",
        "warning",
        &title,
        json!({ "kind": "cluster", "id": cluster_id, "label": name }),
        json!({}),
    )
    .await?;
    wake.push(cluster_id);
    Ok(json!({ "ok": true }))
}

/// Whether a site can be shown in a frame.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct Preview {
    frameable: bool,
    /// Why not: "private" (no public domain), "unreachable", "refused" (it
    /// forbids framing) or "error" (it answered with a server error).
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

/// Can the site be previewed
///
/// Whether a service's site can be shown in the dashboard's preview frame:
/// it answers, and doesn't forbid framing (X-Frame-Options, CSP
/// frame-ancestors). Only the service's own first domain is asked, and never
/// a private address.
#[utoipa::path(get, path = "/services/{id}/preview", operation_id = "getServicePreview", tag = "Services",
    params(("id" = String, Path, description = "The service's id (`svc_…`).")),
    responses(
        (status = 200, description = "Whether it can be framed.", body = Preview),
        (status = 404, description = "No such service, or it isn't yours to see.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn service_preview(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Preview>> {
    let mut tx = crate::rls::begin(&s.db, &user).await?;
    let team_id = team_of(&mut tx, "services", &id).await?;
    require_role(&mut tx, &user, &team_id, Role::Viewer).await?;
    let spec: Value = sqlx::query_scalar("SELECT spec FROM pyo.services WHERE id = $1")
        .bind(&id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let host = spec["domains"]
        .as_array()
        .and_then(|d| d.first())
        .and_then(|d| d["hostname"].as_str())
        .unwrap_or_default()
        .to_lowercase();
    let no = |reason: &'static str| {
        Ok(Json(Preview {
            frameable: false,
            reason: Some(reason),
        }))
    };
    if host.is_empty() || deploy::private_host(&host) {
        return no("private");
    }
    let ips = deploy::resolve(&host).await;
    fn public_v4(v: std::net::Ipv4Addr) -> bool {
        !(v.is_private()
            || v.is_loopback()
            || v.is_link_local()
            || v.is_unspecified()
            || v.is_broadcast()
            || v.is_multicast()
            || v.octets()[0] == 0
            || v.octets()[0] == 100 && (64..128).contains(&v.octets()[1]))
    }
    let public = |ip: &std::net::IpAddr| match ip {
        std::net::IpAddr::V4(v) => public_v4(*v),
        std::net::IpAddr::V6(v) => match v.to_ipv4_mapped() {
            Some(m) => public_v4(m),
            None => {
                !(v.is_loopback()
                    || v.is_unspecified()
                    || v.is_multicast()
                    || (v.segments()[0] & 0xfe00) == 0xfc00
                    || (v.segments()[0] & 0xffc0) == 0xfe80)
            }
        },
    };
    let parsed: Vec<std::net::IpAddr> = ips.iter().filter_map(|ip| ip.parse().ok()).collect();
    if parsed.is_empty() || parsed.len() != ips.len() || !parsed.iter().all(public) {
        return no("unreachable");
    }
    // Connect to the address that was just checked, so a second DNS answer
    // can't point the request somewhere private.
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .resolve(&host, std::net::SocketAddr::new(parsed[0], 443))
        .build()
        .map_err(anyhow::Error::from)?;
    let Ok(r) = http.get(format!("https://{host}/")).send().await else {
        return no("unreachable");
    };
    let h = r.headers();
    let xfo = h
        .get("x-frame-options")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let csp = h
        .get_all("content-security-policy")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(";")
        .to_ascii_lowercase();
    let ancestors_block = csp
        .split(';')
        .map(str::trim)
        .find_map(|d| d.strip_prefix("frame-ancestors"))
        .is_some_and(|v| !v.split_whitespace().any(|x| x == "*"));
    if xfo.contains("deny") || xfo.contains("sameorigin") || ancestors_block {
        return no("refused");
    }
    if r.status().is_server_error() {
        return no("error");
    }
    Ok(Json(Preview {
        frameable: true,
        reason: None,
    }))
}

/// A service's recent output.
#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ServiceLogs {
    /// The last lines of each replica (300, or `tail`), oldest first. `source` is the replica.
    logs: Vec<pyo_proto::LogLine>,
    /// When they were read, in milliseconds since 1970.
    fetched_at: i64,
}

/// Which of a service's lines to read.
#[derive(Deserialize, Default, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LogsQuery {
    /// Only lines since this time, in milliseconds since 1970 (at most a week back).
    pub(crate) since: Option<i64>,
    /// Only this replica, by name (a log line's `source`).
    pub(crate) replica: Option<String>,
    /// How many lines of each replica, 1 to 2000. 300 by default.
    pub(crate) tail: Option<i64>,
}

/// Recent logs
///
/// The last lines each of a service's replicas printed, read from its
/// cluster on request. Takes up to 15 seconds. To follow them, open the
/// WebSocket at `/services/{id}/logs/follow` with the same query: it sends
/// these lines, then new ones as they're printed, each text frame
/// `{"type":"lines","lines":[…]}` (or `{"type":"error","message":…}`). It
/// closes after an hour, so open it again with `since` set to the newest
/// line's time.
#[utoipa::path(get, path = "/services/{id}/logs", operation_id = "getServiceLogs", tag = "Services",
    params(("id" = String, Path, description = "The service's id (`svc_…`)."), LogsQuery),
    responses(
        (status = 200, description = "The lines.", body = ServiceLogs),
        (status = 400, description = "Not a replica name.", body = ErrorBody),
        (status = 404, description = "No such service, or it isn't yours to see.", body = ErrorBody),
        (status = 502, description = "The cluster couldn't read them.", body = ErrorBody),
        (status = 504, description = "The cluster didn't answer within 15 seconds. Check that it's connected.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn service_logs(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    Path(id): Path<String>,
    crate::error::Query(q): crate::error::Query<LogsQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(fetch_service_logs(&s, &user, &id, q).await?))
}

/// Seconds back to read from `since` (ms), rounded up, a week at most.
pub(crate) fn since_seconds(since: Option<i64>, now: i64) -> Option<i64> {
    since.map(|t| ((now - t).max(0) / 1000 + 1).min(7 * 86400))
}

/// A replica's name from a query, checked. Empty: all of them.
pub(crate) fn replica_name(replica: Option<String>) -> ApiResult<String> {
    let replica = replica.unwrap_or_default();
    if replica.len() > 253
        || !replica
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
    {
        return Err(ApiError::bad_request("That isn't a replica name."));
    }
    Ok(replica)
}

/// Recent output of a service's replicas, read by its cluster's agent.
pub async fn fetch_service_logs(
    s: &AppState,
    user: &User,
    id: &str,
    q: LogsQuery,
) -> ApiResult<Value> {
    let replica = replica_name(q.replica)?;
    let id = id.to_owned();
    let mut tx = crate::rls::begin(&s.db, user).await?;
    let team_id = team_of(&mut tx, "services", &id).await?;
    require_role(&mut tx, user, &team_id, Role::Viewer).await?;
    let cluster_id: String =
        sqlx::query_scalar("SELECT cluster_id FROM pyo.services WHERE id = $1")
            .bind(&id)
            .fetch_one(&mut *tx)
            .await?;
    let service = service_ref(&mut tx, &id).await?;
    let cmd_id = deploy::enqueue(
        &mut tx,
        &cluster_id,
        Command::FetchLogs {
            service,
            tail_lines: q.tail.unwrap_or(300).clamp(1, 2000),
            since_seconds: since_seconds(q.since, now_ms()),
            replica,
        },
    )
    .await?;
    tx.commit().await?;
    s.wake(&cluster_id).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let row: Option<(String, Option<Value>)> =
            sqlx::query_as("SELECT status, result FROM pyo.commands WHERE id = $1")
                .bind(&cmd_id)
                .fetch_optional(&s.db)
                .await?;
        if let Some((status, result)) = row
            && (status == "done" || status == "failed")
        {
            let r: CommandResult = result
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            if !r.ok {
                return Err(ApiError::new(
                    axum::http::StatusCode::BAD_GATEWAY,
                    r.message
                        .unwrap_or_else(|| "The agent couldn't read the logs.".into()),
                ));
            }
            return Ok(serde_json::to_value(ServiceLogs {
                logs: r.logs,
                fetched_at: now_ms(),
            })
            .map_err(anyhow::Error::from)?);
        }
        if tokio::time::Instant::now() > deadline {
            return Err(ApiError::new(
                axum::http::StatusCode::GATEWAY_TIMEOUT,
                "The cluster's agent didn't answer in time. Check that it's connected, then try again.",
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct MetricsQuery {
    /// The team's id.
    team: String,
    /// A cluster's id, or "all" (the default).
    cluster: Option<String>,
    /// "1h", "24h" (the default), "7d" or "30d".
    range: Option<String>,
}

/// Observability settings
///
/// Whether observability is on for this installation (it's off on a new
/// install on a server with under 3.5 GB of memory). For the installation's
/// admin also what it keeps of visitors' IP addresses, how long it keeps
/// data (`retention`: `analyticsMonths`, `metricsDays`, `buildLogDays`) and
/// `small`: the server Pyo runs on has under 3.5 GB of memory now. The
/// installation's admin turns it on or off with `setObservability`.
#[utoipa::path(get, path = "/observability/settings", operation_id = "getObservabilitySettings", tag = "Observability",
    responses(
        (status = 200, description = "`enabled`. For the installation's admin also `ipMode`, `retention` and `small`.", body = Object),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn observability_settings(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
) -> ApiResult<Json<Value>> {
    Ok(Json(crate::observability::settings_for(&s.db, user.is_admin).await?))
}

/// Server and service usage
///
/// CPU, memory, disk and network over time for a team's servers and
/// services, sampled once a minute. Servers also get load and disk reads
/// and writes. Each series lines up with `times`, with `null` where nothing
/// was measured.
#[utoipa::path(get, path = "/metrics", operation_id = "getMetrics", tag = "Observability",
    params(MetricsQuery),
    responses(
        (status = 200, description = "`times` (milliseconds) and `servers`, `services` and `ingress`, each with its series.", body = Object),
        (status = 400, description = "No `team`.", body = ErrorBody),
        (status = 404, description = "No such team, or you aren't in it.", body = ErrorBody),
        (status = 503, description = "This installation doesn't store metrics.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn metrics(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    crate::error::Query(q): crate::error::Query<MetricsQuery>,
) -> ApiResult<Json<Value>> {
    let mut tx = crate::rls::begin(&s.db, &user).await?;
    require_role(&mut tx, &user, &q.team, Role::Viewer).await?;
    tx.commit().await?;
    let cluster = q.cluster.filter(|c| c != "all").unwrap_or_default();
    let range = q.range.as_deref().unwrap_or("24h");
    Ok(Json(
        s.observability.metrics(&q.team, &cluster, range).await?,
    ))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ObservabilityQuery {
    /// The team's id.
    team: String,
    /// Only this project's sites: its id, or "all".
    project: Option<String>,
    /// Only this domain: its id or hostname, or "all".
    site: Option<String>,
    /// Only this service's domains: its id or name.
    service: Option<String>,
    /// "1h", "24h", "7d" (the default) or "30d".
    range: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AccessLogQuery {
    /// The team's id.
    team: String,
    /// Only this project's sites: its id, or "all".
    project: Option<String>,
    /// Only this domain: its id or hostname, or "all".
    site: Option<String>,
    /// Only this service's domains: its id or name.
    service: Option<String>,
    /// "1h", "24h" (the default), "7d" or "30d".
    range: Option<String>,
    /// Only requests before this time, in milliseconds: for the next page.
    #[serde(default)]
    before: i64,
    /// At most this many, 1 to 500 (100 by default).
    limit: Option<u32>,
    /// Only one class of status: "1xx" to "5xx".
    status: Option<String>,
    /// Only this method, such as "POST".
    method: Option<String>,
    /// Only requests whose URL or host contains this (any case).
    q: Option<String>,
    /// Only requests whose path starts with this, such as "/api".
    path: Option<String>,
}

/// Request log
///
/// The web server's log of requests to a team's websites, newest first,
/// filtered like the traffic figures. Requests stay in each website's
/// cluster (1 GB or 7 days by default, the team's `requestLogs`
/// preference), which answers within seconds, up to 500 at a time.
#[utoipa::path(get, path = "/access-logs", operation_id = "getAccessLogs", tag = "Observability",
    params(AccessLogQuery),
    responses(
        (status = 200, description = "`logs` (newest first: time, method, host, path, status, duration, size, country, device and address as the IP setting allows), `next` (the `before` for the next page, or null), `ipMode`, `unavailable` (clusters that didn't answer, with why), and on the first page without filters a `summary` of the range: requests, bytes, errors and response times, counted per minute from `summary.from` to `summary.to` (ms). A minute is counted once it's over and its cluster has sent it, so the newest requests in `logs` come after `summary.to`, which is null until a minute is counted.", body = Object),
        (status = 400, description = "No `team`.", body = ErrorBody),
        (status = 404, description = "No such team, or you aren't in it.", body = ErrorBody),
        (status = 503, description = "Observability is off on this installation.", body = ErrorBody),
        (status = 504, description = "No cluster answered in time.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn access_logs(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    crate::error::Query(q): crate::error::Query<AccessLogQuery>,
) -> ApiResult<Json<Value>> {
    let (hosts, services) = team_hosts(
        &s,
        &user,
        &q.team,
        q.project.clone(),
        q.site.clone(),
        q.service.clone(),
    )
    .await?;
    let f = crate::observability::LogFilter {
        range: q.range.unwrap_or_else(|| "24h".into()),
        before: q.before,
        limit: q.limit.unwrap_or(100),
        status: q.status.filter(|v| !v.is_empty()),
        method: q.method.filter(|v| !v.is_empty()),
        q: q.q,
    };
    Ok(Json(
        crate::requests::access_logs(&s, &q.team, &hosts, &services, &f, q.path).await?,
    ))
}

/// A filter's value: none for "all" or empty (`site=`), which match
/// everything.
fn filter_value(v: Option<String>) -> Option<String> {
    v.filter(|p| !p.is_empty() && p != "all")
}

/// The hostnames of a team's websites: all, one project's, one domain, or
/// one service's. With a project or a service, also its services' ids: a
/// hostname whose paths go to several services counts only theirs.
async fn team_hosts(
    s: &AppState,
    user: &User,
    team: &str,
    project: Option<String>,
    site: Option<String>,
    service: Option<String>,
) -> ApiResult<(Vec<String>, Vec<String>)> {
    let mut tx = crate::rls::begin(&s.db, user).await?;
    require_role(&mut tx, user, team, Role::Viewer).await?;
    let (p, a) = (filter_value(project.clone()), filter_value(service.clone()));
    let hosts = hosts_of(&mut tx, team, project, site, service).await?;
    let services: Vec<String> = if p.is_none() && a.is_none() {
        vec![]
    } else {
        sqlx::query_scalar(
            "SELECT id FROM pyo.services WHERE team_id = $1 AND ($2::text IS NULL OR project_id = $2)
                AND ($3::text IS NULL OR id = $3 OR name = $3)",
        )
        .bind(team)
        .bind(&p)
        .bind(&a)
        .fetch_all(&mut *tx)
        .await?
    };
    tx.commit().await?;
    Ok((hosts, services))
}

/// [`team_hosts`]' filters: a project by id, a domain by id or hostname,
/// a service by id or name. One that names nothing of the team's is
/// refused, so a wrong value never reads as "no requests".
pub(crate) async fn hosts_of(
    conn: &mut sqlx::PgConnection,
    team: &str,
    project: Option<String>,
    site: Option<String>,
    service: Option<String>,
) -> ApiResult<Vec<String>> {
    let project = filter_value(project);
    let site = filter_value(site).map(|v| v.trim().trim_end_matches('.').to_owned());
    let service = filter_value(service).map(|v| v.trim().to_owned());
    if let Some(p) = &project {
        let found: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.projects WHERE team_id = $1 AND id = $2)")
            .bind(team)
            .bind(p)
            .fetch_one(&mut *conn)
            .await?;
        if !found {
            return Err(ApiError::not_found("Project"));
        }
    }
    if let Some(a) = &service {
        let found: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.services WHERE team_id = $1 AND (id = $2 OR name = $2))")
            .bind(team)
            .bind(a)
            .fetch_one(&mut *conn)
            .await?;
        if !found {
            return Err(ApiError::not_found("Service"));
        }
    }
    let hosts: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT lower(d->>'hostname')
           FROM pyo.services a, jsonb_array_elements(CASE WHEN jsonb_typeof(a.spec->'domains') = 'array' THEN a.spec->'domains' ELSE '[]' END) d
          WHERE a.team_id = $1 AND ($2::text IS NULL OR a.project_id = $2)
            AND ($3::text IS NULL OR d->>'id' = $3 OR lower(d->>'hostname') = lower($3))
            AND ($4::text IS NULL OR a.id = $4 OR a.name = $4)",
    )
    .bind(team)
    .bind(&project)
    .bind(&site)
    .bind(&service)
    .fetch_all(&mut *conn)
    .await?;
    if site.is_some() && hosts.is_empty() {
        return Err(ApiError::not_found("Domain"));
    }
    Ok(hosts)
}

/// Website traffic
///
/// Visitors, requests, errors, response times, countries, pages and
/// referrers for a team's websites: all of them, one project's, one
/// service's, or one domain. Read from per-minute totals each cluster
/// sends (kept 12 months by default), so it works with a cluster offline.
/// Top lists count page views (referrers, pages, devices, browsers) or
/// requests (paths, countries, query parameters).
#[utoipa::path(get, path = "/observability", operation_id = "getObservability", tag = "Observability",
    params(ObservabilityQuery),
    responses(
        (status = 200, description = "`summary` (totals and top lists for the range), `series` (over time) and `previous` (the period before).", body = Object),
        (status = 400, description = "No `team`.", body = ErrorBody),
        (status = 404, description = "No such team, or you aren't in it.", body = ErrorBody),
        (status = 503, description = "This installation doesn't store traffic.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn observability(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    crate::error::Query(q): crate::error::Query<ObservabilityQuery>,
) -> ApiResult<Json<Value>> {
    let (hosts, services) = team_hosts(&s, &user, &q.team, q.project, q.site, q.service).await?;
    let range = match q.range.as_deref() {
        Some(r @ ("1h" | "24h" | "7d" | "30d")) => r.to_owned(),
        _ => "7d".to_owned(),
    };
    Ok(Json(s.observability.query(&q.team, &hosts, &services, &range).await?))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct DomainTrafficQuery {
    /// The team's id.
    team: String,
    /// "1h", "24h" (the default), "7d" or "30d".
    range: Option<String>,
}

/// Domain traffic
///
/// Requests per domain of a team over a range, each with its series: a
/// point per minute for an hour, per half hour for a day, per four hours
/// for a week, per day for 30 days. Only domains that had requests are
/// listed, busiest first. No domains while observability is off.
#[utoipa::path(get, path = "/observability/domains", operation_id = "getDomainTraffic", tag = "Observability",
    params(DomainTrafficQuery),
    responses(
        (status = 200, description = "`range`, `step` (seconds per point), `start` (ms, the first point) and `domains`: `host`, `requests` and `series` for each.", body = Object),
        (status = 404, description = "No such team, or you aren't in it.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn domain_traffic(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    crate::error::Query(q): crate::error::Query<DomainTrafficQuery>,
) -> ApiResult<Json<Value>> {
    let (hosts, _) = team_hosts(&s, &user, &q.team, None, None, None).await?;
    let range = q
        .range
        .as_deref()
        .filter(|r| matches!(*r, "1h" | "7d" | "30d"))
        .unwrap_or("24h");
    Ok(Json(s.observability.domain_traffic(&q.team, &hosts, range).await?))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ConnectionsQuery {
    /// "1h", "24h", "7d" (the default) or "30d".
    range: Option<String>,
    /// Only this public port.
    port: Option<u16>,
    /// Only "TCP" or "UDP".
    protocol: Option<String>,
}

impl ConnectionsQuery {
    /// The port and protocol asked for, each None for any.
    fn only(&self) -> ApiResult<(Option<u16>, Option<&str>)> {
        if self.port == Some(0) {
            return Err(ApiError::bad_request("The port is between 1 and 65535."));
        }
        match self.protocol.as_deref() {
            None | Some("TCP" | "UDP") => Ok((self.port, self.protocol.as_deref())),
            Some(_) => Err(ApiError::bad_request("The protocol is \"TCP\" or \"UDP\".")),
        }
    }
}

/// Service connections
///
/// Connections to a service's public TCP and UDP ports through the
/// gateway: per port, over time, by country and outcome ("ok", "blocked" by an
/// IP rule, "limited" by the connection limit, "unreachable" when the service
/// didn't answer), and the latest 50. A connection is counted when it
/// closes (a UDP exchange after a minute without packets). Ports that bypass
/// the gateway aren't counted. `port` and `protocol` narrow everything but
/// `ports`, which always lists every port.
#[utoipa::path(get, path = "/services/{id}/connections", operation_id = "getServiceConnections", tag = "Observability",
    params(("id" = String, Path, description = "The service's id."), ConnectionsQuery),
    responses(
        (status = 200, description = "`ports`, `series`, `countries`, `outcomes`, and from the cluster `recent` (address as the IP setting allows), `ipMode` and `recentError` when it couldn't answer.", body = Object),
        (status = 404, description = "No such service, or you can't see it.", body = ErrorBody),
        (status = 503, description = "This installation doesn't store traffic.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn connections(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    axum::extract::Path(id): axum::extract::Path<String>,
    crate::error::Query(q): crate::error::Query<ConnectionsQuery>,
) -> ApiResult<Json<Value>> {
    let (port, protocol) = q.only()?;
    let mut tx = crate::rls::begin(&s.db, &user).await?;
    let team_id = team_of(&mut tx, "services", &id).await?;
    require_role(&mut tx, &user, &team_id, Role::Viewer).await?;
    tx.commit().await?;
    let range = match q.range.as_deref() {
        Some(r @ ("1h" | "24h" | "7d" | "30d")) => r.to_owned(),
        _ => "7d".to_owned(),
    };
    let mut out = s
        .observability
        .connections(&team_id, &id, &range, port, protocol)
        .await?;
    crate::requests::connections_recent(&s, &id, &range, port, protocol, &mut out).await?;
    Ok(Json(out))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct BlockedQuery {
    /// The service's id.
    service: String,
    /// "1h", "24h" (the default), "7d" or "30d".
    range: Option<String>,
}

/// Firewall refusals
///
/// What a service's firewall turned away: website requests (a 403, or a
/// 429 over a rate limit) and connections to TCP ports through the gateway.
/// It shows them over time (`series`), per rule, per source, country and
/// website path, and the latest 50. A rule is its id, or "blocked" or
/// "rate-limit" when no rule matches the source now. UDP ports and ports
/// that bypass the gateway aren't counted.
#[utoipa::path(get, path = "/firewall/blocked", operation_id = "getFirewallBlocked", tag = "Firewall",
    params(BlockedQuery),
    responses(
        (status = 200, description = "`total`, `series`, `rules`, `countries`, `paths`, and from the cluster `sources` (among the latest 500, address as the IP setting allows), `recent`, `ipMode` and `recentError` when it couldn't answer.", body = Object),
        (status = 404, description = "No such service, or you can't see it.", body = ErrorBody),
        (status = 503, description = "This installation doesn't store traffic.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn firewall_blocked(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    crate::error::Query(q): crate::error::Query<BlockedQuery>,
) -> ApiResult<Json<Value>> {
    let mut tx = crate::rls::begin(&s.db, &user).await?;
    let team_id = team_of(&mut tx, "services", &q.service).await?;
    require_role(&mut tx, &user, &team_id, Role::Viewer).await?;
    tx.commit().await?;
    let services = vec![q.service];
    let range = match q.range.as_deref() {
        Some(r @ ("1h" | "24h" | "7d" | "30d")) => r.to_owned(),
        _ => "24h".to_owned(),
    };
    let mut out = s.observability.blocked(&team_id, &services, &range).await?;
    crate::requests::blocked_recent(&s, &services[0], &range, &mut out).await?;
    Ok(Json(out))
}

/// WAF findings
///
/// What a service's web application firewall found: requests it blocked,
/// and ones it only logged in log-only mode. It shows them over time
/// (`series`), per rule, domain, source, country and path, and the latest
/// 50 with the rules that matched. `custom` shows how often each custom
/// rule matched, by its number. Query strings are kept with sensitive
/// values redacted.
#[utoipa::path(get, path = "/waf/hits", operation_id = "getWafHits", tag = "Firewall",
    params(BlockedQuery),
    responses(
        (status = 200, description = "`blocked`, `logged`, `clients`, `series`, `rules`, `hosts`, `countries`, `paths`, `custom`, and from the cluster `sources` (among the latest 500), `recent`, `ipMode` and `recentError` when it couldn't answer.", body = Object),
        (status = 404, description = "No such service, or you can't see it.", body = ErrorBody),
        (status = 503, description = "This installation doesn't store traffic.", body = ErrorBody),
    ),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn waf_hits(
    State(s): State<AppState>,
    SessionUser(user): SessionUser,
    crate::error::Query(q): crate::error::Query<BlockedQuery>,
) -> ApiResult<Json<Value>> {
    let mut tx = crate::rls::begin(&s.db, &user).await?;
    let team_id = team_of(&mut tx, "services", &q.service).await?;
    require_role(&mut tx, &user, &team_id, Role::Viewer).await?;
    tx.commit().await?;
    let services = vec![q.service];
    let range = match q.range.as_deref() {
        Some(r @ ("1h" | "24h" | "7d" | "30d")) => r.to_owned(),
        _ => "24h".to_owned(),
    };
    let mut out = s.observability.waf_hits(&team_id, &services, &range).await?;
    crate::requests::waf_recent(&s, &services[0], &range, &mut out).await?;
    Ok(Json(out))
}

/// Your address
///
/// The address (and its country) Pyo sees your requests come from, so the
/// dashboard can warn before a firewall rule would shut you out.
#[utoipa::path(get, path = "/firewall/me", operation_id = "getMyAddress", tag = "Firewall",
    responses((status = 200, description = "`ip` and `country` (a two-letter code, or empty when unknown).", body = Object)),
    extensions(("x-pyo-access" = json!("read"))))]
pub(crate) async fn firewall_me(
    State(s): State<AppState>,
    SessionUser(_user): SessionUser,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
) -> ApiResult<Json<Value>> {
    // As sign-in limits see it: the gateway's forwarded address, nothing a
    // client wrote itself.
    let ip = crate::ratelimit::visitor_of(&peer.ip().to_string(), &headers);
    Ok(Json(
        json!({ "ip": ip, "country": s.observability.country_of(&ip) }),
    ))
}

/// A new project (createProject, and a Compose import's project).
pub(crate) async fn create_project(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    id: &str,
    team_id: &str,
    name: &str,
    namespace: &str,
    description: &str,
) -> ApiResult<()> {
    client_id(id, "prj")?;
    require_role(tx, user, team_id, Role::Developer).await?;
    let name = require_text(name, "Project name", 60)?;
    require_dns_label(namespace, "Slug")?;
    // The cluster's namespaces and Pyo's own.
    if pyo_proto::rbac::system_namespace(namespace) {
        return Err(ApiError::bad_request("That name is reserved."));
    }
    // It's the project's address (/<namespace>/...), so it can't be a team page's.
    if RESERVED_PROJECT_SLUGS.contains(&namespace) {
        return Err(ApiError::bad_request(
            "That name is used by a dashboard page. Pick another.",
        ));
    }
    sqlx::query("INSERT INTO pyo.projects (id, team_id, name, namespace, description) VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(team_id)
        .bind(&name)
        .bind(namespace)
        .bind(description.trim())
        .execute(&mut **tx)
        .await?;
    log_activity(
        tx,
        team_id,
        &user.name,
        "project.created",
        "info",
        &format!("Created project {name}"),
        json!({ "kind": "project", "id": id, "label": name }),
        json!({ "projectId": id }),
    )
    .await?;
    Ok(())
}

/// A project slug nobody in the team has, from `base`: `base`, else
/// `base-2`, `base-3`… (Compose and platform imports).
pub(crate) async fn free_namespace(
    tx: &mut Transaction<'_, Postgres>,
    team_id: &str,
    base: &str,
) -> ApiResult<String> {
    let mut namespace = base.to_owned();
    let mut n = 2;
    loop {
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pyo.projects WHERE team_id = $1 AND namespace = $2)",
        )
        .bind(team_id)
        .bind(&namespace)
        .fetch_one(&mut **tx)
        .await?;
        let reserved = pyo_proto::rbac::system_namespace(&namespace)
            || RESERVED_PROJECT_SLUGS.contains(&namespace.as_str());
        if !taken && !reserved {
            return Ok(namespace);
        }
        namespace = format!("{base}-{n}");
        n += 1;
    }
}

/// What a new service's source leaves to Pyo, filled in before it's saved:
/// a Git source's branch (the repository's default branch, else main), and
/// an image's port while it's still the dashboard's guess (one port, 8080)
/// and the image EXPOSEs others, as a Git build's first deploy does.
async fn fill_in_source(service: &mut Value) {
    match service["source"]["type"].as_str() {
        Some("git")
            if service["source"]["branch"]
                .as_str()
                .unwrap_or("")
                .trim()
                .is_empty() =>
        {
            let url = service["source"]["repoUrl"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            let branch = crate::git::remote::default_branch(&url)
                .await
                .unwrap_or_else(|| "main".to_owned());
            service["source"]["branch"] = json!(branch);
        }
        Some("image") => {
            let guessed = service["ports"].as_array().is_some_and(|p| p.len() == 1)
                && service["ports"][0]["containerPort"] == json!(8080);
            if !guessed {
                return;
            }
            let Ok(image) = crate::deploy::image_ref(&service["source"]) else {
                return;
            };
            let exposed = crate::registry::exposed_ports(&image).await;
            let Some(&port) = exposed.first().filter(|_| !exposed.contains(&8080)) else {
                return;
            };
            service["ports"][0]["containerPort"] = json!(port);
            if service["healthCheck"]["port"] == json!(8080) {
                service["healthCheck"]["port"] = json!(port);
            }
        }
        _ => {}
    }
}

/// A new service and its first deployment (createService, and each of a
/// Compose import's services). Without a deployment id it's only saved,
/// stopped, until it's deployed (a platform import that doesn't deploy).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_service(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    service: Value,
    deployment_id: Option<&str>,
    volumes: Vec<Value>,
    databases: Vec<ServiceDatabase>,
    wake: &mut Vec<String>,
    upload: Option<&str>,
) -> ApiResult<()> {
    let id = service["id"].as_str().unwrap_or("").to_owned();
    if !crate::ids::valid_client_id(&id, "svc") {
        return Err(ApiError::bad_request("A service ID starts with svc_ followed by 4 to 40 lowercase letters, digits, dashes or underscores."));
    }
    if let Some(d) = deployment_id {
        client_id(d, "dpl")?;
    }
    let project_id = service["projectId"].as_str().unwrap_or("").to_owned();
    let cluster_id = service["clusterId"].as_str().unwrap_or("").to_owned();
    let team_id = team_of(tx, "projects", &project_id).await?;
    require_role(tx, user, &team_id, Role::Developer).await?;
    let cluster_team: Option<String> =
        sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
            .bind(&cluster_id)
            .fetch_optional(&mut **tx)
            .await?;
    if cluster_team.as_deref() != Some(team_id.as_str()) {
        return Err(ApiError::bad_request("Pick one of this team's clusters."));
    }
    let mut spec = service_spec_from(&service);
    // Nothing saved yet: a hidden value (•••) is refused.
    crate::masked::keep_hidden_env(&mut spec, &Value::Null).await?;
    // Which registry its image comes from, and with which login.
    crate::registry::label_source(tx, &team_id, &mut spec).await?;
    crate::template_source::scrub_fields(&mut spec);
    crate::placement::normalize(&mut spec)?;
    crate::outbound_server::normalize(&mut spec, None)?;
    validate_service_spec(&mut spec, &Value::Null)?;
    crate::previews::check_settings(&mut spec)?;
    gpu_ok(tx, &cluster_id, &spec).await?;
    crate::placement::check(tx, &cluster_id, None, &spec, true).await?;
    if crate::outbound_server::of(&spec).is_some() {
        require_role(tx, user, &team_id, Role::Admin).await?;
        crate::outbound_server::check(tx, &cluster_id, &spec, None).await?;
    }
    github_source_ok(tx, &team_id, &spec).await?;
    crate::git::source_ok(tx, &team_id, &spec).await?;
    crate::git::queue_sync_for(tx, &[&spec["source"]]).await?;
    crate::certs::domains_ok(tx, &team_id, &spec).await?;
    domains_unique(tx, &team_id, &id, &cluster_id, &mut spec, &Value::Null).await?;
    crate::routes::rules_ok(tx, &cluster_id, &spec, &Value::Null).await?;
    deploy::new_ports_ok(tx, &cluster_id, &port_list(&spec), &[]).await?;
    ports_unique(tx, &team_id, &id, &cluster_id, &spec).await?;
    crate::secretstores::imports_ok(tx, &team_id, &spec).await?;
    let name = spec["name"].as_str().unwrap_or("").to_owned();
    // A deleted service keeps its row (and name) until the cluster
    // has removed its objects, so a new one can't take them over.
    let existing: Option<bool> =
        sqlx::query_scalar("SELECT deleting FROM pyo.services WHERE project_id = $1 AND name = $2")
            .bind(&project_id)
            .bind(&name)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(deleting) = existing {
        return Err(ApiError::conflict(name_taken_message(&name, deleting)));
    }
    crate::vault::get().seal_env(&team_id, &mut spec).await?;
    sqlx::query("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, $5, $6, $7)")
        .bind(&id)
        .bind(&team_id)
        .bind(&project_id)
        .bind(&cluster_id)
        .bind(&name)
        .bind(&spec)
        .bind(if deployment_id.is_some() { "deploying" } else { "stopped" })
        .execute(&mut **tx)
        .await?;

    let namespace: String = sqlx::query_scalar("SELECT namespace FROM pyo.projects WHERE id = $1")
        .bind(&project_id)
        .fetch_one(&mut **tx)
        .await?;
    for v in volumes {
        let vid = v["id"].as_str().unwrap_or("").to_owned();
        new_volume_id(tx, &vid).await?;
        require_dns_label(v["name"].as_str().unwrap_or(""), "Volume name")?;
        let mut data = v.clone();
        if let Some(o) = data.as_object_mut() {
            // Its backup status is worked out when read (teambackup.rs).
            for k in [
                "id",
                "teamId",
                "clusterId",
                "projectId",
                "serviceId",
                "createdAt",
                "backup",
            ] {
                o.remove(k);
            }
            o.insert("status".into(), json!("pending"));
        }
        sqlx::query("INSERT INTO pyo.volumes (id, team_id, cluster_id, project_id, service_id, data, namespace) VALUES ($1, $2, $3, $4, $5, $6, $7)")
            .bind(&vid)
            .bind(&team_id)
            .bind(&cluster_id)
            .bind(&project_id)
            .bind(&id)
            .bind(data)
            .bind(&namespace)
            .execute(&mut **tx)
            .await?;
    }
    log_activity(
        tx,
        &team_id,
        &user.name,
        "service.created",
        "info",
        &format!("Created {name}"),
        json!({ "kind": "service", "id": id, "label": name }),
        json!({ "projectId": project_id, "serviceId": id, "clusterId": cluster_id }),
    )
    .await?;
    // Its databases' variables, in the first deploy.
    for db in databases {
        crate::databases::connect(tx, user, &db.id, &id, db.env).await?;
    }
    let Some(deployment_id) = deployment_id else {
        return Ok(());
    };
    let c = deploy::create(
        tx,
        DeployRequest {
            deployment_id,
            service_id: &id,
            trigger: "manual",
            actor: &user.name,
            rollback_of: None,
            retry_of: None,
            promote: None,
            commit: None,
            upload,
            reference: None,
        },
    )
    .await?;
    wake.push(c);
    Ok(())
}

#[cfg(test)]
mod op_error_tests {
    use super::*;

    #[test]
    fn logs_since_a_time_read_back_far_enough() {
        assert_eq!(since_seconds(None, 10_000), None);
        // Rounded up: nothing in the last partial second is missed.
        assert_eq!(since_seconds(Some(8_500), 10_000), Some(2));
        assert_eq!(since_seconds(Some(20_000), 10_000), Some(1));
        assert_eq!(since_seconds(Some(0), 30 * 86_400_000), Some(7 * 86400));
    }

    fn err(v: serde_json::Value) -> String {
        op_error(&serde_json::from_value::<Op>(v).err().unwrap().to_string())
    }

    #[test]
    fn plain_sentences() {
        assert_eq!(
            err(json!({ "op": "noSuchOp" })),
            "There's no operation named noSuchOp."
        );
        assert_eq!(err(json!({ "id": "x" })), "Name the operation in \"op\".");
        assert_eq!(
            err(json!({ "op": "scaleService" })),
            "The operation needs the field id."
        );
        assert_eq!(
            err(json!({ "op": "scaleService", "id": "a", "replicas": 4_000_000_000u64 })),
            "A number is too large or not a whole number. Counts like replicas go up to 2147483647."
        );
        assert_eq!(
            err(json!({ "op": "scaleService", "id": 3, "replicas": 1 })),
            "A field has the wrong kind of value. Pyo expected text."
        );
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    #[test]
    fn empty_or_all_matches_everything() {
        for v in [None, Some(""), Some("all")] {
            assert_eq!(filter_value(v.map(str::to_owned)), None, "{v:?}");
        }
        assert_eq!(filter_value(Some("p1".into())).as_deref(), Some("p1"));
    }
}

#[cfg(test)]
mod connections_query_tests {
    use super::*;

    fn query(v: serde_json::Value) -> ConnectionsQuery {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_port_and_a_protocol_are_optional() {
        assert_eq!(query(json!({})).only().unwrap(), (None, None));
        assert_eq!(
            query(json!({ "protocol": "TCP" })).only().unwrap(),
            (None, Some("TCP"))
        );
        assert_eq!(
            query(json!({ "port": 5353, "protocol": "UDP" }))
                .only()
                .unwrap(),
            (Some(5353), Some("UDP"))
        );
    }

    #[test]
    fn others_are_refused() {
        for v in [
            json!({ "protocol": "udp" }),
            json!({ "protocol": "HTTP" }),
            json!({ "protocol": "" }),
            json!({ "port": 0 }),
        ] {
            assert!(query(v.clone()).only().is_err(), "{v}");
        }
    }
}

#[cfg(test)]
mod location_tests {
    use super::*;

    #[test]
    fn locations() {
        assert_eq!(
            require_location("Yogyakarta, ID").unwrap(),
            "Yogyakarta, ID"
        );
        assert_eq!(
            require_location(" frankfurt , de ").unwrap(),
            "frankfurt, DE"
        );
        assert_eq!(require_location("sg").unwrap(), "SG");
        assert!(require_location("").is_err());
        assert!(require_location("!!").is_err());
        assert_eq!(require_location(" US  East ").unwrap(), "US East");
        assert_eq!(require_location("Frankfurt").unwrap(), "Frankfurt");
    }
}

#[cfg(test)]
mod replica_tests {
    use super::*;

    #[test]
    fn replicas_have_no_cap_beyond_kubernetes() {
        for ok in [
            json!(null),
            json!(0),
            json!(1),
            json!(50),
            json!(5000),
            json!(i32::MAX),
        ] {
            assert!(check_replicas(&ok).is_ok(), "{ok}");
        }
        assert_eq!(
            check_replicas(&json!(-1)).unwrap_err().message,
            "Replicas can't be below 0."
        );
        for big in [json!(i32::MAX as i64 + 1), json!(u64::MAX), json!(1e12)] {
            assert_eq!(
                check_replicas(&big).unwrap_err().message,
                TOO_MANY_REPLICAS,
                "{big}"
            );
        }
        assert!(check_replicas(&json!(2.5)).is_err());
        assert!(check_replicas(&json!("3")).is_err());
    }

    #[test]
    fn autoscaling_has_a_floor_and_no_ceiling() {
        let a = |min, max| pyo_proto::Autoscale {
            min,
            max,
            target_cpu: 70,
            target_memory: None,
        };
        assert!(check_autoscale(&a(1, 2)).is_ok());
        assert!(check_autoscale(&a(10, 500)).is_ok());
        assert!(check_autoscale(&a(1, i32::MAX)).is_ok());
        assert!(check_autoscale(&a(0, 5)).is_err());
        assert!(check_autoscale(&a(5, 5)).is_err());
    }

    #[test]
    fn counts_past_32_bits_say_so() {
        let Err(e) = serde_json::from_value::<Op>(
            json!({ "op": "scaleService", "id": "svc_a", "replicas": 3_000_000_000u64 }),
        ) else {
            panic!("3 billion replicas went through");
        };
        assert!(e.to_string().contains("expected i32"), "{e}");
    }

    #[test]
    fn confirm_is_off_unless_sent() {
        let op = |v| serde_json::from_value::<Op>(v).unwrap();
        assert!(matches!(
            op(json!({ "op": "scaleService", "id": "svc_a", "replicas": 3 })),
            Op::ScaleService { confirm: false, .. }
        ));
        assert!(matches!(
            op(json!({ "op": "scaleService", "id": "svc_a", "replicas": 3, "confirm": true })),
            Op::ScaleService { confirm: true, .. }
        ));
        assert!(matches!(
            op(json!({ "op": "setAutoscale", "id": "svc_a", "autoscale": null })),
            Op::SetAutoscale { confirm: false, .. }
        ));
    }

    #[test]
    fn a_warning_rides_along() {
        assert_eq!(
            with_warning(json!({ "ok": true }), None),
            json!({ "ok": true })
        );
        assert_eq!(
            with_warning(json!({ "ok": true }), Some("x".into())),
            json!({ "ok": true, "warning": "x" })
        );
    }
}

#[cfg(test)]
mod service_spec_tests {
    use super::*;

    #[test]
    fn health_checks_of_each_kind() {
        for h in [
            Value::Null,
            json!({ "type": "none" }),
            json!({ "type": "tcp", "port": 8080 }),
            json!({ "type": "http", "path": "/", "port": 8080, "auto": "static" }),
            json!({ "type": "tcp", "port": 8080, "auto": "default" }),
            json!({ "type": "exec", "command": "pg_isready" }),
        ] {
            assert!(check_health(&h).is_ok(), "{h}");
        }
        assert!(check_health(&json!({ "type": "grpc" })).is_err());
        assert!(check_health(&json!({ "type": "http", "path": "healthz" })).is_err());
        assert!(check_health(&json!({ "type": "tcp", "auto": true })).is_err());
    }

    #[test]
    fn build_arguments_are_names() {
        assert!(check_build_args(&json!([{ "key": "RAILPACK_SPA_OUTPUT_DIR", "value": "dist" }, { "key": "", "value": "" }])).is_ok());
        assert!(check_build_args(&Value::Null).is_ok());
        assert!(check_build_args(&json!([{ "key": "A=B", "value": "x" }])).is_err());
    }

    #[test]
    fn request_timeouts_are_seconds_up_to_an_hour() {
        for ok in [Value::Null, json!(0), json!(30), json!(3600)] {
            assert!(check_request_timeout(&ok).is_ok(), "{ok}");
        }
        for bad in [json!(-1), json!(3601), json!(2.5), json!("30s")] {
            assert!(check_request_timeout(&bad).is_err(), "{bad}");
        }
        // Unset is the default; set, it goes to the routes as it is.
        assert_eq!(crate::routes::request_timeout(&json!({})), None);
        assert_eq!(
            crate::routes::request_timeout(&json!({ "requestTimeout": 0 })),
            Some(0)
        );
        assert_eq!(
            deploy::build_spec("dpl_1", "svc_1", "prj_1", "shop", &json!({ "name": "web", "source": { "type": "image", "image": "nginx" }, "requestTimeout": 90 }), &[])
                .unwrap()
                .request_timeout,
            Some(90)
        );
    }
}

#[cfg(test)]
mod op_name_tests {
    use super::Op;
    use serde_json::json;

    #[test]
    fn cron_schedules_have_five_fields() {
        for ok in ["0 3 * * *", "*/5 * * * *", "0 0 1,15 * MON-FRI"] {
            assert!(super::check_schedule(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "0 3 * * ; rm -rf /",
            "$(whoami) * * * *",
        ] {
            assert!(super::check_schedule(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_service_names() {
        assert!(matches!(
            serde_json::from_value::<Op>(json!({ "op": "scaleService", "id": "a", "replicas": 2 }))
                .unwrap(),
            Op::ScaleService { replicas: 2, .. }
        ));
        assert!(
            matches!(serde_json::from_value::<Op>(json!({ "op": "deploy", "serviceId": "a", "deploymentId": "d", "trigger": "manual" })).unwrap(), Op::Deploy { service_id, .. } if service_id == "a")
        );
        assert!(matches!(
            serde_json::from_value::<Op>(
                json!({ "op": "createService", "service": {}, "deploymentId": "d" })
            )
            .unwrap(),
            Op::CreateService { .. }
        ));
        assert!(
            serde_json::from_value::<Op>(json!({ "op": "scaleApp", "id": "a", "replicas": 2 }))
                .is_err()
        );
    }

    #[test]
    fn a_name_still_being_deleted_says_so() {
        assert_eq!(
            super::name_taken_message("web", true),
            "web is still being deleted. Try again after it's deleted, or use another name."
        );
        assert_eq!(
            super::name_taken_message("web", false),
            "This project already has a service called web."
        );
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;
    use crate::teamsec_tests::run_big;

    /// Needs Postgres: DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::removal_tests
    #[test]
    #[ignore]
    fn removing_servers_and_clusters_in_the_database() {
        run_big(async {
            let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
            let pool = sqlx::PgPool::connect(&url).await.unwrap();
            crate::migrate::run(&pool).await.unwrap();
            crate::vault::init(crate::vault::Vault::new(
                pool.clone(),
                crate::vault::Provider::from_env(),
            ));
            let run = crate::ids::new_id("t");
            let (team, cluster, project, service) = (
                format!("team_{run}"),
                format!("cl_{run}"),
                format!("prj_{run}"),
                format!("svc_{run}"),
            );
            let user = User {
                id: format!("usr_{run}"),
                name: "T".into(),
                email: format!("{run}@t.test"),
                timezone: "UTC".into(),
                is_admin: false,
                must_set_up: false,
                key: None,
            };
            let mut tx = pool.begin().await.unwrap();
            sqlx::query(
                "INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, 'T', '')",
            )
            .bind(&user.id)
            .bind(&user.email)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
                .bind(&team)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $4, 'owner', 'active')").bind(format!("mem_{run}")).bind(&team).bind(&user.id).bind(&user.email).execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())").bind(&cluster).bind(&team).execute(&mut *tx).await.unwrap();
            sqlx::query("UPDATE pyo.teams SET default_cluster_id = $2 WHERE id = $1")
                .bind(&team)
                .bind(&cluster)
                .execute(&mut *tx)
                .await
                .unwrap();
            for n in ["a", "b"] {
                sqlx::query(
                    "INSERT INTO pyo.servers (id, cluster_id, name, report) VALUES ($1, $2, $3, $4)",
                )
                .bind(format!("nd_{n}{run}"))
                .bind(&cluster)
                .bind(n)
                .bind(json!({ "status": "ready", "roles": [] }))
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            sqlx::query(
                "INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)",
            )
            .bind(&project)
            .bind(&team)
            .bind(format!("shop-{run}"))
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec) VALUES ($1, $2, $3, $4, 'web', '{\"name\":\"web\"}')").bind(&service).bind(&team).bind(&project).bind(&cluster).execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', '{}')")
                .bind(format!("dpl_{run}"))
                .bind(&team)
                .bind(&project)
                .bind(&service)
                .bind(&cluster)
                .execute(&mut *tx)
                .await
                .unwrap();
            let vol = format!("vol_{run}");
            sqlx::query("INSERT INTO pyo.volumes (id, team_id, cluster_id, project_id, data, namespace) VALUES ($1, $2, $3, $4, $5, $6)")
                .bind(&vol)
                .bind(&team)
                .bind(&cluster)
                .bind(&project)
                .bind(json!({ "name": "old-data", "sizeGi": 5, "storageClass": "local-path", "server": "a" }))
                .bind(format!("shop-{run}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("INSERT INTO pyo.databases (id, team_id, cluster_id, name, engine, version, size, storage_gi, instances, namespace, password) VALUES ($1, $2, $3, 'main', 'postgres', '17', 'small', 5, 1, $4, '')")
                .bind(format!("mdb_{run}"))
                .bind(&team)
                .bind(&cluster)
                .bind(format!("shop-{run}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            deploy::enqueue(
                &mut tx,
                &cluster,
                Command::DeleteNamespace {
                    namespace: "x".into(),
                    project_id: "y".into(),
                },
            )
            .await
            .unwrap();

            // A detached volume's data is on server a: a can't go, b can.
            let mut wake = vec![];
            let err = remove_node(&mut tx, &user, &format!("nd_a{run}"), false, &mut wake)
                .await
                .unwrap_err();
            assert!(
                err.message.contains("Delete these volumes first") && err.message.contains("old-data"),
                "{}",
                err.message
            );
            assert_eq!(
                detached_volumes_on(&mut tx, &cluster, "b").await.unwrap(),
                Vec::<String>::new()
            );

            // Reachable: only the normal path, which waits for its services.
            assert!(
                remove_cluster(&mut tx, &user, &cluster, false)
                    .await
                    .unwrap_err()
                    .message
                    .contains("Delete or move")
            );
            assert!(
                remove_cluster(&mut tx, &user, &cluster, true)
                    .await
                    .unwrap_err()
                    .message
                    .contains("is reachable")
            );
            sqlx::query("UPDATE pyo.clusters SET status = 'unreachable', last_seen_at = now() - interval '9 minutes' WHERE id = $1").bind(&cluster).execute(&mut *tx).await.unwrap();
            assert!(
                remove_cluster(&mut tx, &user, &cluster, true)
                    .await
                    .is_err(),
                "not gone long enough"
            );

            // Gone for 10 minutes: forced, Pyo forgets all of it.
            sqlx::query(
                "UPDATE pyo.clusters SET last_seen_at = now() - interval '11 minutes' WHERE id = $1",
            )
            .bind(&cluster)
            .execute(&mut *tx)
            .await
            .unwrap();
            remove_cluster(&mut tx, &user, &cluster, true)
                .await
                .unwrap();
            for table in [
                "clusters",
                "services",
                "deployments",
                "volumes",
                "databases",
                "commands",
                "servers",
            ] {
                let col = if table == "clusters" {
                    "id"
                } else {
                    "cluster_id"
                };
                let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT count(*) FROM pyo.{table} WHERE {col} = $1"
                )))
                .bind(&cluster)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                assert_eq!(n, 0, "{table}");
            }
            let default: Option<String> =
                sqlx::query_scalar("SELECT default_cluster_id FROM pyo.teams WHERE id = $1")
                    .bind(&team)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            assert!(default.is_none());
            tx.rollback().await.unwrap();
        })
    }
}

#[cfg(test)]
mod secret_tests {
    use super::{keep_secret_values, service_spec_from};
    use serde_json::json;

    #[test]
    fn what_the_api_shows_is_never_stored() {
        let shown = json!({
            "id": "svc_1", "name": "web", "status": "running", "pendingChanges": false,
            "waf": { "mode": "block" }, "wafState": { "state": "ready", "message": "" },
            "behindCdn": "cloudflare", "replicas": 1,
            "domains": [{ "id": "dom_1", "hostname": "a.example.com", "dnsRecord": { "zone": "example.com" } }],
        });
        let spec = service_spec_from(&shown);
        assert_eq!(
            spec,
            json!({ "name": "web", "replicas": 1, "domains": [{ "id": "dom_1", "hostname": "a.example.com" }] })
        );
    }

    #[test]
    fn a_blank_secret_keeps_its_value() {
        let old = json!({ "env": [{ "id": "e1", "key": "TOKEN", "value": "pyo1:sealed", "secret": true }] });
        let mut spec = json!({ "env": [{ "id": "e1", "key": "TOKEN", "value": "", "secret": true, "hasValue": true }] });
        assert!(keep_secret_values(&mut spec, &old).is_empty());
        assert_eq!(spec["env"][0]["value"], "pyo1:sealed");
    }

    #[test]
    fn making_a_secret_plain_without_a_new_value_is_reported() {
        let old = json!({ "env": [{ "id": "e1", "key": "TOKEN", "value": "pyo1:sealed", "secret": true }] });
        // By id, and by key (a new row with the old key).
        for e in [
            json!({ "id": "e1", "key": "TOKEN", "value": "", "secret": false, "hasValue": true }),
            json!({ "id": "e9", "key": "TOKEN", "value": "", "hasValue": true }),
        ] {
            let mut spec = json!({ "env": [e] });
            assert_eq!(
                keep_secret_values(&mut spec, &old),
                vec!["TOKEN".to_owned()]
            );
        }
        // With a new value it's simply a new plain variable.
        let mut spec =
            json!({ "env": [{ "id": "e1", "key": "TOKEN", "value": "public", "secret": false }] });
        assert!(keep_secret_values(&mut spec, &old).is_empty());
        assert_eq!(spec["env"][0]["value"], "public");
        // A plain variable that stays plain isn't a reveal.
        let old =
            json!({ "env": [{ "id": "e1", "key": "MODE", "value": "pyo1:x", "secret": false }] });
        let mut spec =
            json!({ "env": [{ "id": "e1", "key": "MODE", "value": "", "hasValue": true }] });
        assert!(keep_secret_values(&mut spec, &old).is_empty());
    }
}

#[cfg(test)]
mod waf_lifecycle_tests {
    use super::*;
    use crate::teamsec_tests::run_big;

    /// The WAF's engine follows a cluster's services: installed with the
    /// first one that turns its WAF on, kept while any has it on, removed
    /// after the last one turns it off or is deleted; and the firewall and
    /// WAF rules belong to one service. Needs Postgres:
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::waf_lifecycle_tests
    #[test]
    #[ignore]
    fn the_waf_engine_follows_the_services_in_the_database() {
        // The operations' future is large: a roomier stack than a test's.
        run_big(lifecycle());
    }

    async fn lifecycle() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let db = sqlx::PgPool::connect(&url).await.unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let config = crate::Config {
            agent_api_url: String::new(),
            agent_image: String::new(),
            waf_image: pyo_proto::system::WAF_IMAGE_DEFAULT.into(),
            geoip_image: pyo_proto::system::GEOIP_IMAGE_DEFAULT.into(),
            cookie_secure: false,
            allow_signup: false,
            builder_image: String::new(),
            relay_addr: None,
        };
        let (_stop, stopping) = tokio::sync::watch::channel(false);
        let s = AppState {
            db: db.clone(),
            config: std::sync::Arc::new(config),
            observability: crate::observability::Observability::from_env(db.clone()),
            sealer: std::sync::Arc::new(crate::secrets::Sealer::from_env()),
            wakers: Default::default(),
            terminals: Default::default(),
            stopping,
        };
        let run = crate::ids::new_id("t");
        let (team, cluster, project) = (
            format!("team_{run}"),
            format!("cl_{run}"),
            format!("prj_{run}"),
        );
        let [a, b, c] = ["a", "b", "c"].map(|n| format!("svc_{n}{run}"));
        let user = User {
            id: format!("usr_{run}"),
            name: "T".into(),
            email: format!("{run}@t.test"),
            timezone: "UTC".into(),
            is_admin: false,
            must_set_up: false,
            key: None,
        };
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, 'T', '')",
        )
        .bind(&user.id)
        .bind(&user.email)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $4, 'developer', 'active')").bind(format!("mem_{run}")).bind(&team).bind(&user.id).bind(&user.email).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())").bind(&cluster).bind(&team).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)",
        )
        .bind(&project)
        .bind(&team)
        .bind(format!("shop-{run}"))
        .execute(&mut *tx)
        .await
        .unwrap();
        for (i, id) in [&a, &b, &c].into_iter().enumerate() {
            let name = format!("web{i}");
            sqlx::query("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec) VALUES ($1, $2, $3, $4, $5, $6)")
                .bind(id)
                .bind(&team)
                .bind(&project)
                .bind(&cluster)
                .bind(&name)
                .bind(json!({ "name": name }))
                .execute(&mut *tx)
                .await
                .unwrap();
            // Running: its live deployment's routes are what a sync sends.
            let dep = format!("dpl_{i}{run}");
            let spec = json!({ "service": { "serviceId": id, "name": name, "namespace": format!("shop-{run}"), "workloadKind": "Deployment" }, "projectId": project, "ports": [], "domains": [] });
            sqlx::query("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', $6)")
                .bind(&dep)
                .bind(&team)
                .bind(&project)
                .bind(id)
                .bind(&cluster)
                .bind(spec)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("UPDATE pyo.services SET current_deployment_id = $2 WHERE id = $1")
                .bind(id)
                .bind(&dep)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();

        // The commands queued since the last look, in the agent's order:
        // (kind, the sync's `waf`).
        let seen = std::sync::Mutex::new(0usize);
        let queued = || async {
            let all: Vec<Value> = sqlx::query_scalar(
                "SELECT command FROM pyo.commands WHERE cluster_id = $1 ORDER BY created_at",
            )
            .bind(&cluster)
            .fetch_all(&db)
            .await
            .unwrap();
            let mut n = seen.lock().unwrap();
            let new: Vec<(String, Option<bool>)> = all[*n..]
                .iter()
                .map(|c| (c["kind"].as_str().unwrap().to_owned(), c["waf"].as_bool()))
                .collect();
            *n = all.len();
            new
        };
        let engine = || async {
            sqlx::query_as::<_, (String, String)>("SELECT state, message FROM pyo.cluster_bundles WHERE cluster_id = $1 AND bundle = 'waf'").bind(&cluster).fetch_optional(&db).await.unwrap()
        };
        let set_waf = |service: &str, mode: &str| json!({ "op": "setServiceWaf", "serviceId": service, "mode": mode });
        let k = |kind: &str, waf: Option<bool>| (kind.to_owned(), waf);

        // A new service's WAF is off: no engine, and changing an off
        // service's custom rules sends nothing.
        assert_eq!(engine().await, None);
        let rule = json!({ "op": "addWafRule", "id": format!("wfr_a{run}"), "serviceId": a, "name": "No wp-admin", "match": "all", "conditions": [{ "field": "path", "op": "startsWith", "value": "/wp-admin" }], "action": "block" });
        run_json(&s, &user, rule).await.unwrap();
        assert_eq!(queued().await, []);
        // The old cluster default is gone.
        assert!(run_json(&s, &user, set_waf(&a, "default")).await.is_err());

        // The first service on: the engine's install, then the sync that
        // points its routes at it.
        run_json(&s, &user, set_waf(&a, "log")).await.unwrap();
        assert_eq!(
            queued().await,
            [k("apply_bundle", None), k("sync_firewall", Some(true))]
        );
        assert_eq!(engine().await.unwrap().0, "installing");
        let sync: Value = sqlx::query_scalar("SELECT command FROM pyo.commands WHERE cluster_id = $1 AND command->>'kind' = 'sync_firewall' ORDER BY created_at DESC LIMIT 1").bind(&cluster).fetch_one(&db).await.unwrap();
        let target = |id: &str| {
            sync["targets"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["service"]["serviceId"] == id)
                .cloned()
                .unwrap()
        };
        assert_eq!(target(&a)["waf"]["settings"]["mode"], "log");
        assert_eq!(
            target(&a)["waf"]["rules"][0]["name"],
            "No wp-admin",
            "its own rules"
        );
        assert_eq!(
            target(&b)["waf"]["settings"]["mode"],
            "off",
            "the others' WAF stays off"
        );
        assert!(target(&b)["waf"].get("rules").is_none());
        // The dashboard shows it starting on the service; no cluster WAF.
        let snap = crate::snapshot::build(&db, &user, "").await.unwrap();
        let shown = |id: &str| {
            snap["services"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == id)
                .cloned()
                .unwrap()
        };
        assert_eq!(
            shown(&a)["wafState"],
            json!({ "state": "installing", "message": "" })
        );
        assert!(shown(&b).get("wafState").is_none());
        let cl = snap["clusters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == json!(cluster))
            .cloned()
            .unwrap();
        assert!(cl.get("waf").is_none() && cl.get("firewall").is_none());
        assert_eq!(
            snap["wafRules"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["serviceId"] == json!(a))
                .count(),
            1
        );

        // Two more on, one after the other (the second while the engine is
        // still installing): no second install.
        run_json(&s, &user, set_waf(&b, "block")).await.unwrap();
        run_json(&s, &user, set_waf(&c, "log")).await.unwrap();
        assert_eq!(
            queued().await,
            [
                k("sync_firewall", Some(true)),
                k("sync_firewall", Some(true))
            ]
        );
        // Now on, a rule change is applied; an off service's settings
        // change alone sends nothing.
        run_json(
            &s,
            &user,
            json!({ "op": "removeWafRule", "id": format!("wfr_a{run}") }),
        )
        .await
        .unwrap();
        assert_eq!(queued().await, [k("sync_firewall", Some(true))]);

        // Off while others are on: the engine stays.
        run_json(&s, &user, set_waf(&a, "off")).await.unwrap();
        run_json(&s, &user, set_waf(&c, "off")).await.unwrap();
        assert_eq!(
            queued().await,
            [
                k("sync_firewall", Some(true)),
                k("sync_firewall", Some(true))
            ]
        );
        run_json(
            &s,
            &user,
            json!({ "op": "setServiceWaf", "serviceId": a, "mode": "off", "level": 2 }),
        )
        .await
        .unwrap();
        assert_eq!(queued().await, []);
        sqlx::query("UPDATE pyo.cluster_bundles SET state = 'applied' WHERE cluster_id = $1 AND bundle = 'waf'").bind(&cluster).execute(&db).await.unwrap();

        // The last one on is deleted: its delete, the sync that takes the
        // routes off the engine, then the engine's removal.
        run_json(&s, &user, json!({ "op": "deleteService", "id": b }))
            .await
            .unwrap();
        assert_eq!(
            queued().await,
            [
                k("delete_service", None),
                k("sync_firewall", Some(false)),
                k("remove_bundle", None)
            ]
        );
        assert_eq!(engine().await.unwrap().0, "removing");
        // And on again before the removal is done: installed after it.
        run_json(&s, &user, set_waf(&a, "block")).await.unwrap();
        assert_eq!(
            queued().await,
            [k("apply_bundle", None), k("sync_firewall", Some(true))]
        );
        assert_eq!(
            engine().await.unwrap(),
            ("installing".to_owned(), "Waiting for removal".to_owned())
        );
        // The gateway refused a's policy: shown on a.
        sqlx::query("UPDATE pyo.clusters SET capabilities = jsonb_build_object('wafRejected', jsonb_build_array($2::text)) WHERE id = $1").bind(&cluster).bind(&a).execute(&db).await.unwrap();
        sqlx::query("UPDATE pyo.cluster_bundles SET state = 'applied', message = '', ready = '[]' WHERE cluster_id = $1 AND bundle = 'waf'").bind(&cluster).execute(&db).await.unwrap();
        let snap = crate::snapshot::build(&db, &user, "").await.unwrap();
        let a_shown = snap["services"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == json!(a))
            .cloned()
            .unwrap();
        assert_eq!(a_shown["wafState"]["state"], "failed", "{a_shown}");
        // The last one off: the sync, then the removal.
        sqlx::query("UPDATE pyo.cluster_bundles SET state = 'applied', message = '' WHERE cluster_id = $1 AND bundle = 'waf'").bind(&cluster).execute(&db).await.unwrap();
        run_json(&s, &user, set_waf(&a, "off")).await.unwrap();
        assert_eq!(
            queued().await,
            [k("sync_firewall", Some(false)), k("remove_bundle", None)]
        );

        // The firewall is per service, its rules in order.
        let fw = |id: &str, service: &str, action: &str, operator: &str, sources: &[&str]| json!({ "op": "addFirewallRule", "id": id, "serviceId": service, "action": action, "operator": operator, "sources": sources });
        run_json(
            &s,
            &user,
            fw(
                &format!("fwr_a{run}"),
                &a,
                "block",
                "notIn",
                &["203.0.113.7"],
            ),
        )
        .await
        .unwrap();
        run_json(
            &s,
            &user,
            fw(
                &format!("fwr_b{run}"),
                &a,
                "allow",
                "in",
                &["203.0.113.7/32"],
            ),
        )
        .await
        .unwrap();
        run_json(
            &s,
            &user,
            fw(&format!("fwr_c{run}"), &c, "block", "in", &["203.0.113.7"]),
        )
        .await
        .unwrap();
        let mut limit = fw(&format!("fwr_r{run}"), &a, "rateLimit", "in", &[]);
        limit["requests"] = json!(120);
        run_json(&s, &user, limit).await.unwrap();
        let mut too_many = fw(
            &format!("fwr_t{run}"),
            &a,
            "rateLimit",
            "in",
            &[
                "10.0.0.1",
                "10.0.0.2",
                "10.0.0.3",
                "10.0.0.4",
                "10.0.0.5",
                "10.0.0.6",
                "10.0.0.7",
                "10.0.0.8",
                "10.0.0.9",
                "10.0.0.10",
                "10.0.0.11",
                "10.0.0.12",
                "10.0.0.13",
                "10.0.0.14",
                "10.0.0.15",
            ],
        );
        too_many["requests"] = json!(1);
        assert!(
            run_json(&s, &user, too_many)
                .await
                .unwrap_err()
                .message
                .contains("at most 16")
        );
        run_json(&s, &user, json!({ "op": "reorderFirewallRules", "serviceId": a, "ids": [format!("fwr_r{run}"), format!("fwr_b{run}"), format!("fwr_a{run}")] })).await.unwrap();
        run_json(
            &s,
            &user,
            json!({ "op": "updateFirewallRule", "id": format!("fwr_r{run}"), "per": "second" }),
        )
        .await
        .unwrap();
        let mut tx = db.begin().await.unwrap();
        let f = crate::firewall::for_service(&mut tx, &a).await.unwrap();
        let ids: Vec<String> = f.rules.iter().map(|r| r.id.clone()).collect();
        assert_eq!(
            ids,
            [
                format!("fwr_r{run}"),
                format!("fwr_b{run}"),
                format!("fwr_a{run}")
            ]
        );
        assert_eq!(
            f.rules[0].limit,
            Some(pyo_proto::firewall::RateLimit {
                requests: 120,
                per: "second".into()
            })
        );
        assert_eq!(f.rules[2].sources, ["203.0.113.7/32"]);
        assert_eq!(
            crate::firewall::for_service(&mut tx, &c)
                .await
                .unwrap()
                .rules
                .len(),
            1,
            "a's rules are a's"
        );
        tx.rollback().await.unwrap();
        // The cluster-wide operations are gone.
        assert!(
            run_json(
                &s,
                &user,
                json!({ "op": "setClusterWaf", "clusterId": cluster, "on": true })
            )
            .await
            .is_err()
        );
        assert!(run_json(&s, &user, json!({ "op": "addFirewallRule", "id": format!("fwr_d{run}"), "clusterId": cluster, "action": "block", "sources": ["DE"] })).await.is_err());

        // Presets: stored by name, sent with their current ranges.
        let _ = queued().await;
        run_json(
            &s,
            &user,
            fw(
                &format!("fwr_p{run}"),
                &c,
                "allow",
                "in",
                &["Tailnet", "fastly"],
            ),
        )
        .await
        .unwrap();
        let mut tx = db.begin().await.unwrap();
        let f = crate::firewall::for_service(&mut tx, &c).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(f.rules[1].sources, ["tailnet", "fastly"]);
        assert_eq!(
            f.presets.keys().collect::<Vec<_>>(),
            ["fastly"],
            "only the CDNs it names"
        );
        assert!(!f.presets["fastly"].is_empty());
        // Behind Cloudflare: one sync, with Cloudflare's ranges.
        run_json(
            &s,
            &user,
            json!({ "op": "setServiceBehindCdn", "serviceId": c, "cdn": "cloudflare" }),
        )
        .await
        .unwrap();
        assert_eq!(queued().await.last().unwrap().0, "sync_firewall");
        let sync: Value = sqlx::query_scalar("SELECT command FROM pyo.commands WHERE cluster_id = $1 AND command->>'kind' = 'sync_firewall' ORDER BY created_at DESC LIMIT 1").bind(&cluster).fetch_one(&db).await.unwrap();
        let t = sync["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["service"]["serviceId"] == json!(c))
            .cloned()
            .unwrap();
        assert_eq!(t["firewall"]["behind"], "cloudflare");
        assert!(
            t["firewall"]["presets"]["cloudflare"]
                .as_array()
                .unwrap()
                .len()
                > 10
        );
        // Again: nothing to do. Another CDN: not yet.
        run_json(
            &s,
            &user,
            json!({ "op": "setServiceBehindCdn", "serviceId": c, "cdn": "cloudflare" }),
        )
        .await
        .unwrap();
        assert_eq!(queued().await, []);
        assert!(
            run_json(
                &s,
                &user,
                json!({ "op": "setServiceBehindCdn", "serviceId": c, "cdn": "fastly" })
            )
            .await
            .is_err()
        );
        let snap = crate::snapshot::build(&db, &user, "").await.unwrap();
        let shown = snap["services"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == json!(c))
            .cloned()
            .unwrap();
        assert_eq!(shown["behindCdn"], "cloudflare");
        // A CDN's list can't be rate limited; more ranges than a firewall
        // takes are refused.
        let mut cdn_limit = fw(&format!("fwr_l{run}"), &c, "rateLimit", "in", &["bunny"]);
        cdn_limit["requests"] = json!(5);
        assert!(run_json(&s, &user, cdn_limit).await.is_err());
        for i in 0..20 {
            let r = run_json(
                &s,
                &user,
                fw(
                    &format!("fwr_n{i}{run}"),
                    &c,
                    "block",
                    "notIn",
                    &["bunny", "cloudfront"],
                ),
            )
            .await;
            if let Err(e) = r {
                assert!(e.message.contains("address ranges in all"), "{}", e.message);
                break;
            }
            assert!(i < 19, "never refused");
        }
        run_json(
            &s,
            &user,
            json!({ "op": "setServiceBehindCdn", "serviceId": c, "cdn": null }),
        )
        .await
        .unwrap();

        sqlx::query("DELETE FROM pyo.teams WHERE id = $1")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM pyo.users WHERE id = $1")
            .bind(&user.id)
            .execute(&db)
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod compose_import_tests {
    use super::*;
    use crate::teamsec_tests::run_big;

    /// A Compose import creates its project and services as createProject
    /// and createService would, in one transaction; on Tokio's default
    /// 2 MiB worker stacks, which re-entering `apply` overflowed in a debug
    /// build. Needs Postgres:
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::compose_import_tests
    #[test]
    #[ignore]
    fn a_compose_import_in_the_database() {
        run_big(async { tokio::spawn(import()).await.unwrap() });
    }

    async fn import() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let db = sqlx::PgPool::connect(&url).await.unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let config = crate::Config {
            agent_api_url: String::new(),
            agent_image: String::new(),
            waf_image: pyo_proto::system::WAF_IMAGE_DEFAULT.into(),
            geoip_image: pyo_proto::system::GEOIP_IMAGE_DEFAULT.into(),
            cookie_secure: false,
            allow_signup: false,
            builder_image: String::new(),
            relay_addr: None,
        };
        let (_stop, stopping) = tokio::sync::watch::channel(false);
        let s = AppState {
            db: db.clone(),
            config: std::sync::Arc::new(config),
            observability: crate::observability::Observability::from_env(db.clone()),
            sealer: std::sync::Arc::new(crate::secrets::Sealer::from_env()),
            wakers: Default::default(),
            terminals: Default::default(),
            stopping,
        };
        let run = crate::ids::new_id("t");
        let (team, cluster) = (format!("team_{run}"), format!("cl_{run}"));
        let user = User {
            id: format!("usr_{run}"),
            name: "T".into(),
            email: format!("{run}@t.test"),
            timezone: "UTC".into(),
            is_admin: false,
            must_set_up: false,
            key: None,
        };
        sqlx::query(
            "INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, 'T', '')",
        )
        .bind(&user.id)
        .bind(&user.email)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $4, 'developer', 'active')").bind(format!("mem_{run}")).bind(&team).bind(&user.id).bind(&user.email).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())").bind(&cluster).bind(&team).execute(&db).await.unwrap();
        sqlx::query("UPDATE pyo.teams SET default_cluster_id = $2 WHERE id = $1")
            .bind(&team)
            .bind(&cluster)
            .execute(&db)
            .await
            .unwrap();

        let file = "name: shop\nservices:\n  web:\n    image: nginx:1.27\n    ports: [\"8080:80\"]\n    depends_on: [db]\n  db:\n    image: postgres:18\n    volumes: [\"data:/var/lib/postgresql/data\"]\nvolumes:\n  data:\n";
        let plan = crate::compose::plan(&crate::compose::Input {
            file,
            name_hint: "shop",
            ..Default::default()
        })
        .unwrap();
        let import = |project_id: Option<&str>| json!({ "op": "importCompose", "teamId": team, "projectId": project_id, "plan": plan });

        // A new project, named after the file, and its services in order.
        let out = run_json(&s, &user, import(None)).await.unwrap();
        let project = out["projectId"].as_str().unwrap().to_owned();
        let (name, namespace, description): (String, String, String) =
            sqlx::query_as("SELECT name, namespace, description FROM pyo.projects WHERE id = $1")
                .bind(&project)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(
            (name.as_str(), namespace.as_str(), description.as_str()),
            ("shop", "shop", "Imported from Docker Compose")
        );
        let made: Vec<&str> = out["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        assert_eq!(made, ["db", "web"], "dependencies first");
        for v in out["services"].as_array().unwrap() {
            let (svc_cluster, svc_project): (String, String) =
                sqlx::query_as("SELECT cluster_id, project_id FROM pyo.services WHERE id = $1")
                    .bind(v["id"].as_str().unwrap())
                    .fetch_one(&db)
                    .await
                    .unwrap();
            assert_eq!(
                (svc_cluster.as_str(), svc_project.as_str()),
                (cluster.as_str(), project.as_str())
            );
            let service: String =
                sqlx::query_scalar("SELECT service_id FROM pyo.deployments WHERE id = $1")
                    .bind(v["deploymentId"].as_str().unwrap())
                    .fetch_one(&db)
                    .await
                    .unwrap();
            assert_eq!(service, v["id"].as_str().unwrap());
        }
        let volumes: Vec<String> =
            sqlx::query_scalar("SELECT namespace FROM pyo.volumes WHERE project_id = $1")
                .bind(&project)
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(volumes, ["shop"]);
        let events: Vec<String> = sqlx::query_scalar("SELECT data->>'type' FROM pyo.activity WHERE team_id = $1 AND data->>'type' IN ('project.created', 'service.created') ORDER BY data->>'type'").bind(&team).fetch_all(&db).await.unwrap();
        assert_eq!(
            events,
            ["project.created", "service.created", "service.created"]
        );

        // Again: a free namespace for the new project; into the first one,
        // the names are taken and nothing of it stays.
        let out = run_json(&s, &user, import(None)).await.unwrap();
        let ns: String = sqlx::query_scalar("SELECT namespace FROM pyo.projects WHERE id = $1")
            .bind(out["projectId"].as_str().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(ns, "shop-2");
        let err = run_json(&s, &user, import(Some(&project)))
            .await
            .unwrap_err();
        assert_eq!(err.message, "This project already has a service called db.");
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM pyo.services WHERE team_id = $1")
            .bind(&team)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(n, 4);

        // A reserved name is skipped, as createProject would refuse it.
        let mut reserved = plan.clone();
        reserved.project.namespace = "default".into();
        let out = run_json(
            &s,
            &user,
            json!({ "op": "importCompose", "teamId": team, "plan": reserved }),
        )
        .await
        .unwrap();
        let ns: String = sqlx::query_scalar("SELECT namespace FROM pyo.projects WHERE id = $1")
            .bind(out["projectId"].as_str().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(ns, "default-2");
        let err = run_json(&s, &user, json!({ "op": "createProject", "id": format!("prj_x{run}"), "teamId": team, "name": "x", "namespace": "default" })).await.unwrap_err();
        assert_eq!(err.message, "That name is reserved.");
    }
}

#[cfg(test)]
mod delete_service_tests {
    use super::*;
    use crate::teamsec_tests::run_big;

    /// Deleting a service: one that never reached its cluster goes at once;
    /// one that did goes when the agent says so, and comes back with why
    /// when it can't. Needs Postgres:
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::delete_service_tests
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn services_are_deleted_once_their_cluster_says_so() {
        // The operations' future is large: a roomier stack than a test's.
        run_big(deletes());
    }

    async fn deletes() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let db = sqlx::PgPool::connect(&url).await.unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let config = crate::Config {
            agent_api_url: String::new(),
            agent_image: String::new(),
            waf_image: pyo_proto::system::WAF_IMAGE_DEFAULT.into(),
            geoip_image: pyo_proto::system::GEOIP_IMAGE_DEFAULT.into(),
            cookie_secure: false,
            allow_signup: false,
            builder_image: String::new(),
            relay_addr: None,
        };
        let (_stop, stopping) = tokio::sync::watch::channel(false);
        let s = AppState {
            db: db.clone(),
            config: std::sync::Arc::new(config),
            observability: crate::observability::Observability::from_env(db.clone()),
            sealer: std::sync::Arc::new(crate::secrets::Sealer::from_env()),
            wakers: Default::default(),
            terminals: Default::default(),
            stopping,
        };
        let run = crate::ids::new_id("t");
        let (team, cluster, project) = (
            format!("team_{run}"),
            format!("cl_{run}"),
            format!("prj_{run}"),
        );
        let namespace = format!("shop-{run}");
        let [ghost, web] = ["ghost", "web"].map(|n| format!("svc_{n}{run}"));
        let user = User {
            id: format!("usr_{run}"),
            name: "T".into(),
            email: format!("{run}@t.test"),
            timezone: "UTC".into(),
            is_admin: false,
            must_set_up: false,
            key: None,
        };
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, 'T', '')")
            .bind(&user.id)
            .bind(&user.email)
            .execute(&db)
            .await
            .unwrap();
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $4, 'admin', 'active')").bind(format!("mem_{run}")).bind(&team).bind(&user.id).bind(&user.email).execute(&db).await.unwrap();
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())").bind(&cluster).bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
            .bind(&project)
            .bind(&team)
            .bind(&namespace)
            .execute(&db)
            .await
            .unwrap();
        for (id, name) in [(&ghost, "ghost"), (&web, "web")] {
            q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec) VALUES ($1, $2, $3, $4, $5, $6)")
                .bind(id)
                .bind(&team)
                .bind(&project)
                .bind(&cluster)
                .bind(name)
                .bind(json!({ "name": name }))
                .execute(&db)
                .await
                .unwrap();
            // Its first deploy, cancelled.
            q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'cancelled', '{}', '{}')")
                .bind(format!("dpl_{name}{run}"))
                .bind(&team)
                .bind(&project)
                .bind(id)
                .bind(&cluster)
                .execute(&db)
                .await
                .unwrap();
        }
        // ghost has a volume, never made on the cluster.
        let vol = format!("vol_g{run}");
        q("INSERT INTO pyo.volumes (id, team_id, cluster_id, project_id, service_id, data) VALUES ($1, $2, $3, $4, $5, '{\"name\":\"ghost-data\"}')")
            .bind(&vol)
            .bind(&team)
            .bind(&cluster)
            .bind(&project)
            .bind(&ghost)
            .execute(&db)
            .await
            .unwrap();
        // web's deploy went out to the agent before it was cancelled.
        let sent = json!({ "kind": "deploy", "deploymentId": format!("dpl_web{run}"), "service": { "serviceId": web, "name": "web", "namespace": namespace, "workloadKind": "Deployment" } });
        q("INSERT INTO pyo.commands (id, cluster_id, status, command, sent_at, done_at) VALUES ($1, $2, 'failed', $3, now(), now())")
            .bind(format!("cmd_w{run}"))
            .bind(&cluster)
            .bind(&sent)
            .execute(&db)
            .await
            .unwrap();

        let exists = |id: String| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM pyo.services WHERE id = $1)")
                    .bind(id)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let queued = || {
            let db = db.clone();
            let cluster = cluster.clone();
            async move {
                let rows: Vec<Value> = sqlx::query_scalar(
                    "UPDATE pyo.commands SET status = 'done' WHERE cluster_id = $1 AND status = 'pending' RETURNING command",
                )
                .bind(&cluster)
                .fetch_all(&db)
                .await
                .unwrap();
                rows
            }
        };
        let titles = |id: String| {
            let db = db.clone();
            let team = team.clone();
            async move {
                sqlx::query_as::<_, (String, String, bool)>(
                    "SELECT data->>'type', data->>'title', data ? 'doneTitle' FROM pyo.activity
                      WHERE team_id = $1 AND data->'target'->>'id' = $2 ORDER BY at, id",
                )
                .bind(&team)
                .bind(id)
                .fetch_all(&db)
                .await
                .unwrap()
            }
        };

        // Never on its cluster: gone at once, its volume deleted after it.
        let r = run_json(
            &s,
            &user,
            json!({ "op": "deleteService", "id": ghost, "deleteVolumes": true }),
        )
        .await
        .unwrap();
        assert_eq!(r["deleted"], true);
        assert!(!exists(ghost.clone()).await);
        let sent_now = queued().await;
        let kinds: Vec<&str> = sent_now.iter().filter_map(|c| c["kind"].as_str()).collect();
        assert!(!kinds.contains(&"delete_service"), "{kinds:?}");
        assert!(
            sent_now
                .iter()
                .any(|c| c["kind"] == "delete_volume" && c["volume_id"] == json!(vol)),
            "{sent_now:?}"
        );
        assert_eq!(
            titles(ghost.clone()).await,
            [(
                "service.deleted".to_owned(),
                "Deleted ghost and its volumes".to_owned(),
                false
            )]
        );

        // On its cluster: "Deleting" until the agent answers.
        let r = run_json(&s, &user, json!({ "op": "deleteService", "id": web }))
            .await
            .unwrap();
        assert_eq!(r["deleted"], false);
        assert!(exists(web.clone()).await);
        let sent_now = queued().await;
        assert!(sent_now.iter().any(|c| c["kind"] == "delete_service" && c["serviceId"] == json!(web)));
        assert_eq!(
            titles(web.clone()).await,
            [("service.deleted".to_owned(), "Deleting web".to_owned(), true)]
        );
        let shown = |snap: &Value, key: &str| -> Option<Value> {
            snap[key]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == json!(web))
                .cloned()
        };
        let snap = crate::snapshot::build(&db, &user, "").await.unwrap();
        assert!(shown(&snap, "services").is_none());
        assert_eq!(shown(&snap, "deletingServices").unwrap()["deleting"], true);

        // The agent couldn't: it's back, with why, and nothing says "Deleted".
        let mut tx = db.begin().await.unwrap();
        service_delete_finished(&mut tx, &cluster, &web, false, Some("deployments.apps is forbidden"))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let why = "Couldn't delete web. Try again, or delete the project.";
        let snap = crate::snapshot::build(&db, &user, "").await.unwrap();
        assert!(shown(&snap, "deletingServices").is_none());
        let back = shown(&snap, "services").unwrap();
        assert_eq!(back["deleteError"], why);
        assert!(back.get("deleting").is_none());
        assert_eq!(
            titles(web.clone()).await,
            [
                ("service.deleted".to_owned(), "Deleting web".to_owned(), false),
                ("service.delete_failed".to_owned(), why.to_owned(), false),
            ]
        );

        // Again: the agent did it this time. Gone, and said so.
        run_json(&s, &user, json!({ "op": "deleteService", "id": web }))
            .await
            .unwrap();
        let mut tx = db.begin().await.unwrap();
        service_delete_finished(&mut tx, &cluster, &web, true, Some("web is already gone"))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(!exists(web.clone()).await);
        assert_eq!(
            titles(web.clone()).await,
            [
                ("service.deleted".to_owned(), "Deleting web".to_owned(), false),
                ("service.delete_failed".to_owned(), why.to_owned(), false),
                ("service.deleted".to_owned(), "Deleted web".to_owned(), false),
            ]
        );

        for t in ["pyo.commands WHERE cluster_id", "pyo.volumes WHERE cluster_id"] {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {t} = $1")))
                .bind(&cluster)
                .execute(&db)
                .await
                .unwrap();
        }
        q("DELETE FROM pyo.teams WHERE id = $1")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        q("DELETE FROM pyo.users WHERE id = $1")
            .bind(&user.id)
            .execute(&db)
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod saved_reference_tests {
    use serde_json::json;

    fn saved(source: serde_json::Value) -> Result<(), String> {
        let mut spec = json!({ "name": "web", "replicas": 1, "source": source });
        match super::validate_service_spec(&mut spec, &serde_json::Value::Null) {
            Err(e) if e.message.contains("tag") || e.message.contains("digest") => Err(e.message),
            _ => Ok(()),
        }
    }

    #[test]
    fn an_image_services_tag_is_checked() {
        let image = |r: &str| json!({ "type": "image", "image": "registry.example.com/app", "reference": r });
        assert_eq!(saved(image("v1.2.3")), Ok(()));
        assert_eq!(saved(image("")), Ok(()));
        assert_eq!(
            saved(image("v1 beta")),
            Err("A tag is up to 128 letters, digits, '_', '.' or '-', and doesn't start with '.' or '-'.".into())
        );
        assert_eq!(saved(image("sha256:abc")), Err("A digest is sha256: and 64 lowercase hex characters.".into()));
        assert_eq!(
            saved(image("other/app:v1")),
            Err("The tag takes only a tag or a digest. Put the registry and repository in the image.".into())
        );
        // Other sources keep what they have.
        assert_eq!(
            saved(json!({ "type": "git", "repoUrl": "https://git.example.com/shop/site", "branch": "main", "reference": "x y" })),
            Ok(())
        );
    }
}

#[cfg(test)]
mod port_list_tests {
    use serde_json::{Value, json};

    fn port(name: &str, port: u16, protocol: &str, public: Option<u16>) -> Value {
        let exposure = if public.is_some() { "loadbalancer" } else { "internal" };
        json!({ "id": name, "name": name, "containerPort": port, "protocol": protocol, "exposure": exposure, "publicPort": public })
    }

    fn save(ports: &Value, old: &Value) -> Result<(), String> {
        let mut spec = json!({ "name": "dns", "replicas": 1, "source": { "type": "image", "image": "registry.example.com/dns" }, "ports": ports });
        super::validate_service_spec(&mut spec, old).map_err(|e| e.message)
    }

    #[test]
    fn a_port_is_listed_once_per_protocol() {
        let new = |ports: Value| save(&ports, &Value::Null);
        let twice = |port: &str| Err(format!("Port {port} is defined twice."));
        assert_eq!(
            new(json!([port("dns", 53, "TCP", Some(5353)), port("tls", 53, "TCP", Some(853))])),
            twice("53/TCP")
        );
        assert_eq!(new(json!([port("a", 53, "UDP", None), port("b", 53, "UDP", None)])), twice("53/UDP"));
        // HTTP is TCP underneath.
        assert_eq!(new(json!([port("web", 80, "HTTP", None), port("raw", 80, "TCP", None)])), twice("80/TCP"));
        // The same number on TCP and UDP is two ports.
        assert_eq!(new(json!([port("tcp", 53, "TCP", Some(5353)), port("udp", 53, "UDP", Some(5353))])), Ok(()));
        assert_eq!(new(json!([port("web", 80, "HTTP", None), port("quic", 80, "UDP", None)])), Ok(()));
    }

    #[test]
    fn a_list_saved_earlier_stays_until_its_changed() {
        let ports = json!([port("web", 80, "HTTP", None), port("raw", 80, "TCP", Some(8081))]);
        let old = json!({ "ports": ports });
        assert_eq!(save(&ports, &old), Ok(()));
        // A domain added to one of them leaves the list as it is.
        let mut routed = ports.clone();
        routed[0]["exposure"] = json!("http");
        assert_eq!(save(&routed, &old), Ok(()));
        // A change of the list has to fix it.
        let mut moved = ports.clone();
        moved[1]["publicPort"] = json!(8082);
        assert_eq!(save(&moved, &old), Err("Port 80/TCP is defined twice.".into()));
        assert_eq!(save(&json!([ports[0]]), &old), Ok(()));
    }

    /// Ports refused only for new ones: a service that has one keeps it.
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::port_list_tests
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn ports_pyo_needs_are_refused_and_old_ones_arent_stuck() {
        crate::teamsec_tests::run_big(ports_pyo_needs());
    }

    async fn ports_pyo_needs() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL")).await.unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(db.clone(), crate::vault::Provider::from_env()));
        let s = crate::sandbox::e2e::test_state(db.clone());
        let run = crate::ids::new_id("t");
        let id = |kind: &str| format!("{kind}_{run}");
        let (user, team, project) = (id("usr"), id("team"), id("prj"));
        // Pyo runs on the first one.
        let (here, away) = (id("cla"), id("clb"));
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@need.test', 'ci', '')").bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@need.test', 'admin', 'active')")
            .bind(id("mem")).bind(&team).bind(&user).execute(&db).await.unwrap();
        for (c, same) in [(&here, true), (&away, false)] {
            q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at, same_cluster, traffic, capabilities)
               VALUES ($1, $2, $1, $1, 'connected', now(), $3, 'public', '{\"gatewaySettings\": true, \"agentInstall\": {\"state\": \"current\"}}')")
                .bind(c).bind(&team).bind(same).execute(&db).await.unwrap();
        }
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
            .bind(&project).bind(&team).bind(project.replace('_', "-")).execute(&db).await.unwrap();
        let image = format!("sha256:{}", "1".repeat(64));
        let service = |id: &str, cluster: &str, ports: Value| json!({
            "id": id, "projectId": project, "clusterId": cluster, "name": id.replace('_', "-").to_lowercase(),
            "source": { "type": "image", "image": "registry.example.com/app", "reference": image },
            "replicas": 1, "env": [], "ports": ports, "domains": [], "resources": {}, "healthCheck": { "type": "none" },
        });
        let public = |n: u16, protocol: &str, gateway: bool| {
            let mut p = port("p", 9000, protocol, Some(n));
            p["proxy"] = json!(gateway);
            json!([p])
        };
        let who = crate::auth::User {
            id: user.clone(), name: "ci".into(), email: format!("{user}@need.test"), timezone: "UTC".into(),
            is_admin: false, must_set_up: false, key: None,
        };
        let op = |body: Value| {
            let (s, who) = (s.clone(), who.clone());
            async move { crate::ops::run_json(&s, &who, body).await.map_err(|e| e.message) }
        };
        let create = |id: &str, cluster: &str, ports: Value| op(json!({ "op": "createService", "service": service(id, cluster, ports), "deploymentId": format!("dpl_{id}") }));
        let save = |id: &str, cluster: &str, ports: Value| op(json!({ "op": "saveService", "service": service(id, cluster, ports) }));
        let deploy = |svc: &str, dep: &str| op(json!({ "op": "deploy", "serviceId": svc, "deploymentId": dep, "trigger": "manual" }));
        // As an older Pyo saved it, with a live deployment of the same ports.
        let older = async |svc: &str, cluster: &str, ports: Value| {
            let mut spec = service(svc, cluster, ports.clone());
            let name = spec["name"].clone();
            for k in ["id", "projectId", "clusterId"] {
                spec.as_object_mut().unwrap().remove(k);
            }
            let dep = format!("dpl_{svc}");
            let live = crate::deploy::build_spec(&dep, svc, &project, &project.replace('_', "-"), &spec, &[]).map_err(|e| e.message).unwrap();
            q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, $5, $6, 'running')")
                .bind(svc).bind(&team).bind(&project).bind(cluster).bind(name.as_str().unwrap()).bind(&spec).execute(&db).await.unwrap();
            q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', $6)")
                .bind(&dep).bind(&team).bind(&project).bind(svc).bind(cluster).bind(json!(live)).execute(&db).await.unwrap();
            q("UPDATE pyo.services SET current_deployment_id = $2 WHERE id = $1").bind(svc).bind(&dep).execute(&db).await.unwrap();
            dep
        };
        let done = async |svc: &str| {
            q("UPDATE pyo.deployments SET status = 'succeeded' WHERE service_id = $1 AND status <> 'failed'").bind(svc).execute(&db).await.unwrap();
        };
        let need = "Pyo and Kubernetes need this port on the servers. Pick another public port.";

        // The servers' own, on any cluster and either way out.
        for (i, n) in pyo_proto::MORE_SERVER_TCP_PORTS.into_iter().enumerate() {
            let e = create(&id(&format!("svc_s{i}")), &away, public(n as u16, "TCP", i % 2 == 0)).await.unwrap_err();
            assert_eq!(e, format!("Port {n}/TCP: {need}"));
        }
        // One saved before: settings still save, a deploy names the port,
        // and another port deploys with the old one in its rollback.
        let old = id("svc_old");
        let first = older(&old, &away, public(5005, "TCP", true)).await;
        let mut more = service(&old, &away, public(5005, "TCP", true));
        more["replicas"] = json!(2);
        op(json!({ "op": "saveService", "service": more })).await.unwrap();
        assert_eq!(deploy(&old, &id("dpl_o1")).await.unwrap_err(), format!("Port 5005/TCP: {need}"));
        let (status, live): (String, Option<String>) = sqlx::query_as("SELECT status, current_deployment_id FROM pyo.services WHERE id = $1")
            .bind(&old).fetch_one(&db).await.unwrap();
        assert_eq!((status.as_str(), live.as_deref()), ("running", Some(first.as_str())));
        save(&old, &away, public(5007, "TCP", true)).await.unwrap();
        deploy(&old, &id("dpl_o2")).await.unwrap();
        let sent: Value = sqlx::query_scalar("SELECT command FROM pyo.commands WHERE cluster_id = $1 AND command->>'deploymentId' = $2")
            .bind(&away).bind(id("dpl_o2")).fetch_one(&db).await.unwrap();
        assert_eq!(sent["ports"][0]["publicPort"], json!(5007));
        assert_eq!(sent["fallback"]["ports"][0]["publicPort"], json!(5005), "its rollback has the old port");

        // The outbound servers' port is no different: settings save, a deploy
        // names it, and the way off it has it in its rollback.
        let out = id("svc_out");
        older(&out, &away, public(8977, "TCP", true)).await;
        let mut more = service(&out, &away, public(8977, "TCP", true));
        more["replicas"] = json!(2);
        op(json!({ "op": "saveService", "service": more })).await.unwrap();
        assert_eq!(deploy(&out, &id("dpl_u1")).await.unwrap_err(), format!("Port 8977/TCP: {need}"));
        save(&out, &away, public(8978, "TCP", true)).await.unwrap();
        deploy(&out, &id("dpl_u2")).await.unwrap();
        let sent: Value = sqlx::query_scalar("SELECT command FROM pyo.commands WHERE cluster_id = $1 AND command->>'deploymentId' = $2")
            .bind(&away).bind(id("dpl_u2")).fetch_one(&db).await.unwrap();
        assert_eq!(sent["fallback"]["ports"][0]["publicPort"], json!(8977), "its rollback has the old port");

        // From Git, its deployment fails once it's built and says why, for a
        // push too. What's live stays.
        let (git, builder) = (id("svc_git"), id("bld"));
        let was = older(&git, &away, public(6444, "TCP", true)).await;
        q("UPDATE pyo.services SET spec = jsonb_set(spec, '{source}', '{\"type\": \"git\", \"repoUrl\": \"https://git.example.com/shop/app\", \"branch\": \"main\"}') WHERE id = $1")
            .bind(&git).execute(&db).await.unwrap();
        q("INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, status) VALUES ($1, $2, $1, 'cluster', $3, 's', $1, 'ready')")
            .bind(&builder).bind(&team).bind(&away).execute(&db).await.unwrap();
        deploy(&git, &id("dpl_g1")).await.unwrap();
        let job: String = sqlx::query_scalar("UPDATE pyo.build_jobs SET status = 'running', builder_id = $2 WHERE deployment_id = $1 RETURNING id")
            .bind(id("dpl_g1")).bind(&builder).fetch_one(&db).await.unwrap();
        let built = serde_json::from_value(json!({ "ok": true, "commit": "", "digest": format!("sha256:{}", "2".repeat(64)) })).unwrap();
        assert_eq!(crate::deploy::finish_build(&s, &job, &builder, built).await.unwrap(), None, "nothing goes to the cluster");
        let (status, why, live): (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT d.status, d.data->'failure'->>'message', a.current_deployment_id FROM pyo.deployments d JOIN pyo.services a ON a.id = d.service_id WHERE d.id = $1")
            .bind(id("dpl_g1")).fetch_one(&db).await.unwrap();
        assert_eq!((status.as_str(), why), ("failed", Some(format!("Port 6444/TCP: {need}"))));
        assert_eq!(live.as_deref(), Some(was.as_str()));

        // Port 8000: not for a new one where Pyo runs, and fine elsewhere.
        let pyo = "Port 8000/TCP: Pyo itself uses this port on this cluster. Pick another public port.";
        for gateway in [true, false] {
            assert_eq!(create(&id("svc_n"), &here, public(8000, "TCP", gateway)).await.unwrap_err(), pyo);
        }
        create(&id("svc_away"), &away, public(8000, "TCP", true)).await.unwrap();
        let had = id("svc_had");
        let before = older(&had, &here, public(8000, "TCP", true)).await;
        save(&had, &here, public(8000, "TCP", false)).await.unwrap();
        deploy(&had, &id("dpl_h1")).await.unwrap();
        done(&had).await;
        q("UPDATE pyo.services SET status = 'running' WHERE id = $1").bind(&had).execute(&db).await.unwrap();
        // Once it's off 8000, a rollback can't bring it back.
        save(&had, &here, public(8001, "TCP", true)).await.unwrap();
        deploy(&had, &id("dpl_h2")).await.unwrap();
        done(&had).await;
        q("UPDATE pyo.services SET status = 'running', current_deployment_id = $2 WHERE id = $1").bind(&had).bind(id("dpl_h2")).execute(&db).await.unwrap();
        assert_eq!(save(&had, &here, public(8000, "TCP", true)).await.unwrap_err(), pyo);
        let back = op(json!({ "op": "deploy", "serviceId": had, "deploymentId": id("dpl_h3"), "trigger": "rollback", "rollbackOf": before })).await;
        assert_eq!(back.unwrap_err(), pyo);

        // UDP 443 and 10443 through the gateway.
        for n in [443, 10443] {
            let e = create(&id("svc_q"), &here, public(n, "UDP", true)).await.unwrap_err();
            assert!(e.starts_with(&format!("Port {n}/UDP: HTTP/3 uses this port")), "{e}");
        }
        create(&id("svc_direct"), &here, public(443, "UDP", false)).await.unwrap();
        assert!(save(&id("svc_direct"), &here, public(443, "UDP", true)).await.is_err(), "not onto the gateway either");
        let quic = id("svc_quic");
        older(&quic, &away, public(443, "UDP", true)).await;
        save(&quic, &away, public(443, "UDP", true)).await.unwrap();
        deploy(&quic, &id("dpl_q1")).await.unwrap();
        // HTTP/3 stays off while it has the port, saved or live.
        let http3 = || op(json!({ "op": "setClusterGateway", "clusterId": away, "http3": true }));
        let e = http3().await.unwrap_err();
        assert!(e.contains("uses UDP port 443 through the gateway"), "{e}");
        save(&quic, &away, public(4433, "UDP", true)).await.unwrap();
        assert!(http3().await.is_err(), "it's still live");
        q("UPDATE pyo.services SET current_deployment_id = NULL WHERE id = $1").bind(&quic).execute(&db).await.unwrap();
        http3().await.unwrap();

        // A Compose plan for that cluster says so, and one for another doesn't.
        let file = "services:\n  app:\n    image: redis:8\n    ports: [\"8000:6379\", \"5005:5432\"]\n";
        for (pyo_here, public) in [(true, 0), (false, 1)] {
            let plan = crate::compose::plan(&crate::compose::Input { file, name_hint: "shop", pyo_here, ..Default::default() }).unwrap();
            assert_eq!(plan.services[0].ports.iter().filter(|p| p.public).count(), public, "{:?}", plan.services[0].ports);
        }

        q("DELETE FROM pyo.commands WHERE cluster_id = ANY($1)").bind(vec![here, away]).execute(&db).await.unwrap();
        q("DELETE FROM pyo.teams WHERE id = $1").bind(&team).execute(&db).await.unwrap();
        q("DELETE FROM pyo.users WHERE id = $1").bind(&user).execute(&db).await.unwrap();
    }

    /// A service saved with a repeated port before this was checked: its
    /// other settings still save, and a deploy says what's wrong.
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::port_list_tests
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn a_service_saved_earlier_isnt_stuck() {
        crate::teamsec_tests::run_big(saved_earlier());
    }

    async fn saved_earlier() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL"))
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let s = crate::sandbox::e2e::test_state(db.clone());
        let run = crate::ids::new_id("t");
        let id = |kind: &str| format!("{kind}_{run}");
        let (user, team, cluster, project, dns) = (id("usr"), id("team"), id("cl"), id("prj"), id("svc"));
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@ports.test', 'ci', '')").bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@ports.test', 'developer', 'active')")
            .bind(id("mem")).bind(&team).bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())")
            .bind(&cluster).bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
            .bind(&project).bind(&team).bind(project.replace('_', "-")).execute(&db).await.unwrap();
        let service = |id: &str, name: &str, ports: Value| json!({
            "id": id, "projectId": project, "clusterId": cluster, "name": name,
            "source": { "type": "image", "image": "registry.example.com/dns", "reference": format!("sha256:{}", "1".repeat(64)) },
            "replicas": 1, "env": [], "ports": ports, "domains": [], "resources": {}, "healthCheck": { "type": "none" },
        });
        let ports = json!([port("dns", 53, "TCP", Some(5353)), port("tls", 53, "TCP", Some(853))]);
        let mut spec = service(&dns, "dns", ports.clone());
        for k in ["id", "projectId", "clusterId"] {
            spec.as_object_mut().unwrap().remove(k);
        }
        q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, 'dns', $5, 'stopped')")
            .bind(&dns).bind(&team).bind(&project).bind(&cluster).bind(&spec).execute(&db).await.unwrap();
        let who = crate::auth::User {
            id: user.clone(),
            name: "ci".into(),
            email: format!("{user}@ports.test"),
            timezone: "UTC".into(),
            is_admin: false,
            must_set_up: false,
            key: None,
        };
        let op = |body: Value| {
            let (s, who) = (s.clone(), who.clone());
            async move { crate::ops::run_json(&s, &who, body).await.map_err(|e| e.message) }
        };
        let twice = "Port 53/TCP is defined twice.";

        // A new one is refused.
        let new = service(&id("svc_new"), "dns-2", ports.clone());
        let e = op(json!({ "op": "createService", "service": new, "deploymentId": id("dpl_new") })).await.unwrap_err();
        assert_eq!(e, twice);
        // Another setting of the saved one still saves, but it doesn't deploy.
        let mut more = service(&dns, "dns", ports.clone());
        more["replicas"] = json!(2);
        op(json!({ "op": "saveService", "service": more })).await.unwrap();
        let deploy = |n: &str| json!({ "op": "deploy", "serviceId": dns, "deploymentId": id(n), "trigger": "manual" });
        assert_eq!(op(deploy("dpl_a")).await.unwrap_err(), twice);
        // With the repeat gone, it does.
        more["ports"] = json!([ports[0]]);
        op(json!({ "op": "saveService", "service": more })).await.unwrap();
        op(deploy("dpl_b")).await.unwrap();

        // From Git, what it is shows once it's built. A container fails with
        // the message on the deployment, and a static site deploys.
        let (site, builder) = (id("svc_site"), id("bld"));
        spec["name"] = json!("site");
        spec["source"] = json!({ "type": "git", "repoUrl": "https://git.example.com/shop/site", "branch": "main" });
        spec["ports"] = json!([port("http", 80, "HTTP", None), port("raw", 80, "TCP", None)]);
        q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, 'site', $5, 'stopped')")
            .bind(&site).bind(&team).bind(&project).bind(&cluster).bind(&spec).execute(&db).await.unwrap();
        q("INSERT INTO pyo.builders (id, team_id, name, kind, cluster_id, server, token_hash, status) VALUES ($1, $2, $1, 'cluster', $3, 's', $1, 'ready')")
            .bind(&builder).bind(&team).bind(&cluster).execute(&db).await.unwrap();
        q("INSERT INTO pyo.cluster_bundles (cluster_id, bundle, version, state) VALUES ($1, $2, '1', 'applied')")
            .bind(&cluster).bind(pyo_proto::bundles::STATIC_ID).execute(&db).await.unwrap();
        for (dep, is_static) in [(id("dpl_c"), false), (id("dpl_d"), true)] {
            op(json!({ "op": "deploy", "serviceId": site, "deploymentId": dep, "trigger": "manual" })).await.unwrap();
            let job: String = sqlx::query_scalar("UPDATE pyo.build_jobs SET status = 'running', builder_id = $2 WHERE deployment_id = $1 RETURNING id")
                .bind(&dep).bind(&builder).fetch_one(&db).await.unwrap();
            if is_static {
                q("INSERT INTO pyo.static_sites (deployment_id, team_id, service_id, cluster_id, manifest, files, bytes, complete) VALUES ($1, $2, $3, $4, '{\"files\": []}', 1, 1, true)")
                    .bind(&dep).bind(&team).bind(&site).bind(&cluster).execute(&db).await.unwrap();
            }
            let built = serde_json::from_value(json!({
                "ok": true, "commit": "", "digest": format!("sha256:{}", "2".repeat(64)), "staticSite": is_static,
                "site": is_static.then(|| json!({ "files": 1, "bytes": 1 })),
            })).unwrap();
            let sent = crate::deploy::finish_build(&s, &job, &builder, built).await.unwrap();
            let (status, data): (String, Value) = sqlx::query_as("SELECT status, data FROM pyo.deployments WHERE id = $1")
                .bind(&dep).fetch_one(&db).await.unwrap();
            if is_static {
                assert_eq!((sent.as_deref(), &data["failure"]), (Some(cluster.as_str()), &Value::Null));
                assert_ne!(status, "failed");
            } else {
                assert_eq!((sent, status.as_str()), (None, "failed"));
                assert_eq!(data["failure"]["message"], "Port 80/TCP is defined twice.");
            }
        }

        q("DELETE FROM pyo.commands WHERE cluster_id = $1").bind(&cluster).execute(&db).await.unwrap();
        q("DELETE FROM pyo.teams WHERE id = $1").bind(&team).execute(&db).await.unwrap();
        q("DELETE FROM pyo.users WHERE id = $1").bind(&user).execute(&db).await.unwrap();
    }
}

#[cfg(test)]
mod usage_route_tests {
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use crate::teamsec_tests::run_big;

    /// The dashboard reads usage at `/usage`, since ad blockers' lists block
    /// a browser's request to `/api/v1/metrics`. It's the same handler, so
    /// it asks for a session like `/metrics`. A path nothing serves is 404.
    #[test]
    fn usage_is_served_beside_metrics() {
        run_big(async {
            let db = sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_millis(200))
                .connect_lazy("postgres://nobody@127.0.0.1:1/none")
                .unwrap();
            let app = Router::new()
                .nest("/api/v1", super::routes())
                .with_state(crate::sandbox::e2e::test_state(db));
            for (path, expected) in [
                ("/api/v1/usage?team=team_1", StatusCode::UNAUTHORIZED),
                ("/api/v1/metrics?team=team_1", StatusCode::UNAUTHORIZED),
                ("/api/v1/no-such-path?team=team_1", StatusCode::NOT_FOUND),
            ] {
                let req = Request::builder().uri(path).body(Body::empty()).unwrap();
                let res = app.clone().oneshot(req).await.unwrap();
                assert_eq!(res.status(), expected, "{path}");
            }
        });
    }
}

#[cfg(test)]
mod cron_job_tests {
    use super::*;
    use crate::auth::{KeyAccess, KeyScope};

    fn change(name: Option<&str>, schedule: Option<&str>, command: Option<&str>, paused: Option<bool>) -> CronChange {
        let own = |v: Option<&str>| v.map(str::to_owned);
        CronChange { name: own(name), schedule: own(schedule), command: own(command), paused }
    }

    #[test]
    fn what_a_save_leaves_out_stays() {
        let new = cron_task("crn_1", None, change(Some("nightly"), Some("0  3 * * *"), Some(" npm run cleanup "), None)).unwrap();
        assert_eq!((new.schedule.as_str(), new.command.as_str(), new.paused), ("0 3 * * *", "npm run cleanup", false));
        let paused = cron_task("crn_1", Some(&new), change(None, None, None, Some(true))).unwrap();
        assert_eq!((paused.name.as_str(), paused.command.as_str(), paused.paused), ("nightly", "npm run cleanup", true));
        // Another change doesn't resume it.
        let later = cron_task("crn_1", Some(&paused), change(None, Some("0 4 * * *"), None, None)).unwrap();
        assert_eq!((later.schedule.as_str(), later.paused), ("0 4 * * *", true));
        // A new one needs all three, and a change is checked too.
        for c in [
            change(None, Some("0 3 * * *"), Some("true"), None),
            change(Some("n"), None, Some("true"), None),
            change(Some("n"), Some("0 3 * * *"), None, None),
        ] {
            assert!(cron_task("crn_1", None, c).is_err());
        }
        assert!(cron_task("crn_1", Some(&new), change(None, Some("daily"), None, None)).is_err());
        assert!(cron_task("crn_1", Some(&new), change(None, None, Some(" "), None)).is_err());
    }

    /// Through MCP, as an assistant does it: add, list, pause, run and
    /// remove, with each access's limits, and never another team's.
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::cron_job_tests
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn assistants_manage_cron_jobs() {
        crate::teamsec_tests::run_big(manage());
    }

    async fn manage() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL"))
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let state = crate::sandbox::e2e::test_state(db.clone());
        let run = new_id("t");
        let id = |kind: &str, who: &str| format!("{kind}_{who}{run}");
        let q = |sql: &'static str| sqlx::query(sql);
        for who in ["a", "b"] {
            let (user, team, cluster, project) = (id("usr", who), id("team", who), id("cl", who), id("prj", who));
            q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@cron.test', 'ci', '')").bind(&user).execute(&db).await.unwrap();
            q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
            q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@cron.test', 'developer', 'active')")
                .bind(id("mem", who)).bind(&team).bind(&user).execute(&db).await.unwrap();
            q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())")
                .bind(&cluster).bind(&team).execute(&db).await.unwrap();
            q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
                .bind(&project).bind(&team).bind(project.replace('_', "-")).execute(&db).await.unwrap();
            for (kind, name, spec) in [
                ("svc_w", "web", json!({ "workloadKind": "Deployment" })),
                ("svc_r", "report", json!({ "workloadKind": "CronJob", "schedule": "0 5 * * *", "command": "true" })),
            ] {
                let (service, dep) = (id(kind, who), id(&format!("dpl_{name}"), who));
                q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, $5, $6, 'running')")
                    .bind(&service).bind(&team).bind(&project).bind(&cluster).bind(name).bind(&spec).execute(&db).await.unwrap();
                q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', $6)")
                    .bind(&dep).bind(&team).bind(&project).bind(&service).bind(&cluster).bind(&spec).execute(&db).await.unwrap();
                q("UPDATE pyo.services SET current_deployment_id = $2 WHERE id = $1").bind(&service).bind(&dep).execute(&db).await.unwrap();
            }
        }
        let user = |access: KeyAccess| User {
            id: id("usr", "a"),
            name: "ci".into(),
            email: format!("{}@cron.test", id("usr", "a")),
            timezone: "UTC".into(),
            is_admin: false,
            must_set_up: false,
            key: Some(KeyScope { access, teams: None }),
        };
        let (full, deploy, read) = (user(KeyAccess::Full), user(KeyAccess::Deploy), user(KeyAccess::Read));
        let (web, report, team) = (id("svc_w", "a"), id("svc_r", "a"), id("team", "a"));
        let tool = |who: &User, name: &'static str, args: Value| {
            let (state, who) = (state.clone(), who.clone());
            async move { crate::mcp::dispatch(&state, &who, name, &args).await }
        };
        let commands = |kind: &'static str| {
            let (db, cluster) = (db.clone(), id("cl", "a"));
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pyo.commands WHERE cluster_id = $1 AND command->>'kind' = $2")
                    .bind(cluster).bind(kind).fetch_one(&db).await.unwrap()
            }
        };

        // Add one, with only what a new one needs.
        let added = tool(&full, "save_cron_job", json!({ "serviceId": web, "name": "nightly", "schedule": "0 3 * * *", "command": "npm run cleanup" })).await.unwrap();
        let job = added["id"].as_str().unwrap().to_owned();
        // Pause it by its id alone.
        tool(&full, "save_cron_job", json!({ "serviceId": web, "id": job, "paused": true })).await.unwrap();
        assert_eq!(commands("sync_cron_jobs").await, 2);
        let jobs = tool(&read, "list_cron_jobs", json!({ "team": team })).await.unwrap()["jobs"].clone();
        assert_eq!(jobs, json!([
            { "id": null, "serviceId": report, "service": "report", "name": "report", "schedule": "0 5 * * *", "command": "true", "paused": false, "lastRun": null },
            { "id": job, "serviceId": web, "service": "web", "name": "nightly", "schedule": "0 3 * * *", "command": "npm run cleanup", "paused": true, "lastRun": null },
        ]));
        let one = tool(&read, "list_cron_jobs", json!({ "team": team, "service": report })).await.unwrap();
        assert_eq!(one["jobs"].as_array().unwrap().len(), 1);

        // Run both kinds with deploy access.
        tool(&deploy, "run_cron_job", json!({ "serviceId": web, "id": job })).await.unwrap();
        assert_eq!(commands("run_cron_job").await, 1);
        tool(&deploy, "run_cron_job", json!({ "serviceId": report })).await.unwrap();
        assert_eq!(commands("restart").await, 1);
        // Without an id, a service that isn't a cron job is never restarted.
        let e = tool(&deploy, "run_cron_job", json!({ "serviceId": web })).await.unwrap_err();
        assert!(e.contains("by its id"), "{e}");
        assert_eq!(commands("restart").await, 1);

        // Each access's limits.
        assert!(tool(&deploy, "save_cron_job", json!({ "serviceId": web, "id": job, "paused": false })).await.is_err());
        assert!(tool(&read, "run_cron_job", json!({ "serviceId": web, "id": job })).await.is_err());
        // A change to one that isn't there adds nothing.
        assert!(tool(&full, "save_cron_job", json!({ "serviceId": web, "id": "crn_none", "paused": true })).await.is_err());
        // Another team's stay out of reach.
        assert!(tool(&full, "list_cron_jobs", json!({ "team": id("team", "b") })).await.is_err());
        let theirs = tool(&full, "list_cron_jobs", json!({ "team": team, "service": id("svc_r", "b") })).await.unwrap();
        assert_eq!(theirs, json!({ "jobs": [] }));
        assert!(tool(&full, "run_cron_job", json!({ "serviceId": id("svc_r", "b") })).await.is_err());
        assert!(tool(&full, "save_cron_job", json!({ "serviceId": id("svc_w", "b"), "name": "n", "schedule": "0 3 * * *", "command": "true" })).await.is_err());

        // Database logs too: the range is read, and another team's database isn't found.
        q("INSERT INTO pyo.databases (id, team_id, cluster_id, name, engine, version, size, storage_gi, instances, namespace, password, token) VALUES ($1, $2, $3, 'main', 'postgres', '18', 'small', 1, 1, 'shop', '', '')")
            .bind(id("db", "b")).bind(id("team", "b")).bind(id("cl", "b")).execute(&db).await.unwrap();
        let e = tool(&read, "get_database_logs", json!({ "id": id("db", "b"), "range": "1h" })).await.unwrap_err();
        assert!(e.contains("not found") || e.contains("No such"), "{e}");
        let e = tool(&read, "get_database_logs", json!({ "id": id("db", "b"), "range": "2h" })).await.unwrap_err();
        assert!(e.contains("The range is"), "{e}");

        tool(&full, "remove_cron_job", json!({ "serviceId": web, "id": job })).await.unwrap();
        let left = tool(&read, "list_cron_jobs", json!({ "team": team, "service": web })).await.unwrap();
        assert_eq!(left, json!({ "jobs": [] }));

        for who in ["a", "b"] {
            q("DELETE FROM pyo.commands WHERE cluster_id = $1").bind(id("cl", who)).execute(&db).await.unwrap();
            q("DELETE FROM pyo.teams WHERE id = $1").bind(id("team", who)).execute(&db).await.unwrap();
            q("DELETE FROM pyo.users WHERE id = $1").bind(id("usr", who)).execute(&db).await.unwrap();
        }
    }
}

#[cfg(test)]
mod deploy_reference_tests {
    use std::net::SocketAddr;

    use axum::{
        Router,
        body::Body,
        extract::ConnectInfo,
        http::{Method, Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::ids::{new_id, sha256_hex};
    use crate::teamsec_tests::{fresh_ip, run_big};

    const D1: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const D2: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
    const REPO: &str = "registry.example.com/app";

    /// One request, as a script sends it: a key or no credential at all.
    async fn call(
        app: &Router,
        ip: &str,
        method: Method,
        path: &str,
        key: Option<&str>,
        body: Option<String>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(k) = key {
            req = req.header(header::AUTHORIZATION, format!("Bearer {k}"));
        }
        let mut req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        req.extensions_mut()
            .insert(ConnectInfo(format!("{ip}:4000").parse::<SocketAddr>().unwrap()));
        let res = app.clone().oneshot(req).await.unwrap();
        let st = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Deploys with a tag or digest, through the API with a deploy key and
    /// through a service's hook, with the hook's status, the checks that
    /// keep the service on its own repository, and a rollback after.
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::deploy_reference_tests
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn references_deploy_only_the_services_own_image() {
        run_big(references());
    }

    async fn references() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL"))
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let state = crate::sandbox::e2e::test_state(db.clone());
        let app = Router::new()
            .nest("/api/hooks", crate::hooks::routes())
            .nest("/api/v1", crate::ops::routes())
            .layer(axum::middleware::from_fn(crate::audit::middleware))
            .with_state(state.clone());
        let ip = fresh_ip();
        let run = new_id("t");
        let label = run.replace('_', "-");
        let (user, team, cluster, project) = (
            format!("usr_{run}"),
            format!("team_{run}"),
            format!("cl_{run}"),
            format!("prj_{run}"),
        );
        let (web, site) = (format!("svc_w{run}"), format!("svc_s{run}"));
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@ref.test', 'ci', '')")
            .bind(&user)
            .execute(&db)
            .await
            .unwrap();
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@ref.test', 'developer', 'active')")
            .bind(format!("mem_{run}")).bind(&team).bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())")
            .bind(&cluster).bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
            .bind(&project)
            .bind(&team)
            .bind(format!("shop-{label}"))
            .execute(&db)
            .await
            .unwrap();
        let spec = |id: &str, name: &str, source: Value| {
            json!({
                "id": id, "projectId": project, "clusterId": cluster, "name": name, "source": source,
                "replicas": 1, "env": [], "ports": [{ "id": "port_1", "name": "http", "protocol": "HTTP", "containerPort": 80, "exposure": "internal" }],
                "domains": [], "resources": {}, "healthCheck": { "type": "none" },
            })
        };
        for (id, name, source) in [
            (&web, "web", json!({ "type": "image", "image": REPO, "reference": "v1" })),
            (&site, "site", json!({ "type": "git", "repoUrl": "https://git.example.com/shop/site", "branch": "main" })),
        ] {
            q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, $5, $6, 'running')")
                .bind(id).bind(&team).bind(&project).bind(&cluster).bind(name).bind(spec(id, name, source)).execute(&db).await.unwrap();
        }
        let key = |access: &'static str| {
            let (db, user, run) = (db.clone(), user.clone(), run.clone());
            async move {
                let k = format!("pyo_{access}{run}");
                sqlx::query("INSERT INTO pyo.api_tokens (id, user_id, name, prefix, token_hash, access) VALUES ($1, $2, $3, 'pyo_', $4, $3)")
                    .bind(format!("tok_{access}{run}"))
                    .bind(&user)
                    .bind(access)
                    .bind(sha256_hex(&k))
                    .execute(&db)
                    .await
                    .unwrap();
                k
            }
        };
        let (deploy_key, read_key) = (key("deploy").await, key("read").await);
        let hook = |id: &str, service: Option<&str>| {
            let (db, team, project) = (db.clone(), team.clone(), project.clone());
            let (id, service) = (id.to_owned(), service.map(str::to_owned));
            async move {
                let token = format!("dh_{}", crate::ids::secret_token());
                sqlx::query("INSERT INTO pyo.deploy_hooks (id, team_id, project_id, service_id, name, token_hash, token_sealed, created_by) VALUES ($1, $2, $3, $4, 'ci', $5, 'sealed', 'ci')")
                    .bind(&id).bind(&team).bind(&project).bind(&service).bind(sha256_hex(&token)).execute(&db).await.unwrap();
                token
            }
        };
        let deploy = |service: &str, extra: Value| {
            let mut op = json!({ "op": "deploy", "serviceId": service, "deploymentId": new_id("dpl"), "trigger": "manual" });
            for (k, v) in extra.as_object().unwrap() {
                op[k] = v.clone();
            }
            (op["deploymentId"].as_str().unwrap().to_owned(), op.to_string())
        };
        let reference = || {
            let (db, web) = (db.clone(), web.clone());
            async move {
                sqlx::query_scalar::<_, String>("SELECT spec->'source'->>'reference' FROM pyo.services WHERE id = $1")
                    .bind(web)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let deployed = |dep: String| {
            let db = db.clone();
            async move {
                sqlx::query_as::<_, (String, Value)>("SELECT spec->>'image', data FROM pyo.deployments WHERE id = $1")
                    .bind(dep)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        // What the agent would report: live, pinned to what it pulled.
        let settle = |dep: String, digest: &'static str| {
            let (db, web) = (db.clone(), web.clone());
            async move {
                sqlx::query("UPDATE pyo.deployments SET status = 'succeeded', data = data || jsonb_build_object('pinnedImage', $2::text, 'imageId', $2::text) WHERE id = $1")
                    .bind(&dep)
                    .bind(format!("{REPO}@{digest}"))
                    .execute(&db)
                    .await
                    .unwrap();
                sqlx::query("UPDATE pyo.services SET status = 'running', current_deployment_id = $2 WHERE id = $1")
                    .bind(&web)
                    .bind(&dep)
                    .execute(&db)
                    .await
                    .unwrap();
            }
        };
        let ops = |key: &str, body: String| {
            let (app, key) = (app.clone(), key.to_owned());
            async move { call(&app, ip, Method::POST, "/api/v1/ops", Some(&key), Some(body)).await }
        };
        // The command the agent gets for a deployment.
        let command = |dep: String| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Value>("SELECT command FROM pyo.commands WHERE command->>'kind' = 'deploy' AND command->>'deploymentId' = $1")
                    .bind(dep)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };

        // Made from a Compose file synced before 0.52.1: it doesn't
        // remember the file's image yet.
        q("UPDATE pyo.services SET spec = spec || '{\"compose\": {\"file\": \"compose.yaml\", \"service\": \"web\"}}' WHERE id = $1")
            .bind(&web)
            .execute(&db)
            .await
            .unwrap();
        // A tag, with a deploy key: that tag of the service's repository, kept.
        let (tagged, body) = deploy(&web, json!({ "reference": "v2" }));
        let (st, r) = ops(&deploy_key, body).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        assert_eq!(reference().await, "v2");
        // What the file named is the image it had until now, so a sync of
        // the same file keeps v2.
        let file_image: String = sqlx::query_scalar("SELECT spec->'compose'->>'image' FROM pyo.services WHERE id = $1")
            .bind(&web)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(file_image, format!("{REPO}:v1"));
        let (image, data) = deployed(tagged.clone()).await;
        assert_eq!(image, format!("{REPO}:v2"));
        assert_eq!(data["source"]["reference"], "v2");
        assert_eq!(data["revisionLabel"], "v2");
        // Named in the activity and the audit log, as the key's.
        let audited: Vec<(String, String)> = sqlx::query_as("SELECT title, via FROM pyo.audit_events WHERE team_id = $1 AND action = 'deployment.started' ORDER BY at")
            .bind(&team)
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(audited, [("Deploying web with tag v2".to_owned(), "api".to_owned())]);
        // The agent asks the registry what v2 is now and runs that digest,
        // never an older image a server has by the same tag.
        assert_eq!(
            command(tagged.clone()).await["resolveTag"],
            json!({ "registry": "https://registry.example.com", "repository": "app", "tag": "v2" })
        );
        settle(tagged.clone(), D1).await;

        // A digest.
        let (pinned, body) = deploy(&web, json!({ "reference": D2 }));
        let (st, r) = ops(&deploy_key, body).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        assert_eq!(reference().await, D2);
        assert_eq!(deployed(pinned.clone()).await.0, format!("{REPO}@{D2}"));
        // A digest isn't looked up. What it falls back to is what ran: v2's
        // digest then, even if v2 has moved since.
        let c = command(pinned.clone()).await;
        assert!(c.get("resolveTag").is_none(), "{c}");
        assert_eq!(c["fallback"]["image"], format!("{REPO}@{D1}"));
        assert!(c["fallback"].get("resolveTag").is_none(), "{c}");
        settle(pinned.clone(), D2).await;

        // Refused, and nothing changes: not a reference, another repository,
        // a service that doesn't run an image, a read key, with a rollback.
        for (service, extra, key, status, says) in [
            (&web, json!({ "reference": "v2 beta" }), &deploy_key, StatusCode::BAD_REQUEST, "A tag is"),
            (&web, json!({ "reference": "sha256:abc" }), &deploy_key, StatusCode::BAD_REQUEST, "A digest is"),
            (&web, json!({ "reference": "registry.example.com/other:v1" }), &deploy_key, StatusCode::BAD_REQUEST, "can't change the service's image repository"),
            (&web, json!({ "reference": format!("other@{D1}") }), &deploy_key, StatusCode::BAD_REQUEST, "can't change the service's image repository"),
            (&site, json!({ "reference": "v1" }), &deploy_key, StatusCode::BAD_REQUEST, "Only a service that runs an image"),
            (&web, json!({ "reference": "v3" }), &read_key, StatusCode::FORBIDDEN, "only read"),
            (&web, json!({ "reference": "v3", "rollbackOf": tagged }), &deploy_key, StatusCode::BAD_REQUEST, "deploys on its own"),
        ] {
            let (dep, body) = deploy(service, extra);
            let (st, r) = ops(key, body).await;
            assert_eq!(st, status, "{r}");
            assert!(r["error"].as_str().unwrap_or("").contains(says), "{r}");
            let made: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.deployments WHERE id = $1)")
                .bind(&dep)
                .fetch_one(&db)
                .await
                .unwrap();
            assert!(!made, "{r}");
        }
        assert_eq!(reference().await, D2);

        // A rollback after them: the first one's image, as it ran.
        let (back, body) = deploy(&web, json!({ "trigger": "rollback", "rollbackOf": tagged }));
        let (st, r) = ops(&deploy_key, body).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        assert_eq!(deployed(back.clone()).await.0, format!("{REPO}@{D1}"));
        assert!(command(back.clone()).await.get("resolveTag").is_none());
        // And the reference it ran with, so the next plain deploy runs v2
        // again, not the digest rolled back from.
        assert_eq!(reference().await, "v2");
        settle(back.clone(), D1).await;
        let (again, body) = deploy(&web, json!({}));
        let (st, r) = ops(&deploy_key, body).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        assert_eq!(deployed(again.clone()).await.0, format!("{REPO}:v2"));
        settle(again.clone(), D1).await;

        // MCP's deploy_service, with a deploy key: the same rules.
        let as_key = crate::auth::User {
            id: user.clone(),
            name: "ci".into(),
            email: format!("{user}@ref.test"),
            timezone: "UTC".into(),
            is_admin: false,
            must_set_up: false,
            key: Some(crate::auth::KeyScope { access: crate::auth::KeyAccess::Deploy, teams: None }),
        };
        let e = crate::mcp::run_tool(&state, &as_key, "deploy_service", &json!({ "service_id": web, "reference": "../other" }))
            .await
            .unwrap_err();
        assert!(e.contains("can't change the service's image repository"), "{e}");
        let e = crate::mcp::run_tool(&state, &as_key, "deploy_service", &json!({ "service_id": site, "reference": "v1" }))
            .await
            .unwrap_err();
        assert!(e.contains("Only a service that runs an image"), "{e}");
        let r = crate::mcp::run_tool(&state, &as_key, "deploy_service", &json!({ "service_id": web, "reference": "v2.1" }))
            .await
            .unwrap();
        let by_mcp = r["deploymentId"].as_str().unwrap().to_owned();
        assert_eq!(reference().await, "v2.1");
        assert_eq!(deployed(by_mcp.clone()).await.0, format!("{REPO}:v2.1"));
        settle(by_mcp, D1).await;

        // A service's hook, with a tag.
        let token = hook(&format!("hook_w{run}"), Some(web.as_str())).await;
        let url = format!("/api/hooks/deploy/{token}");
        let (st, r) = call(&app, ip, Method::POST, &url, None, Some(json!({ "reference": "v3" }).to_string())).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{r}");
        let by_hook = r["deployments"][0]["deploymentId"].as_str().unwrap().to_owned();
        assert_eq!(reference().await, "v3");
        assert_eq!(deployed(by_hook.clone()).await.0, format!("{REPO}:v3"));
        let titles: Vec<String> = sqlx::query_scalar("SELECT data->>'title' FROM pyo.activity WHERE team_id = $1 AND data->>'type' = 'deployment.started' ORDER BY at, id")
            .bind(&team)
            .fetch_all(&db)
            .await
            .unwrap();
        assert!(titles.contains(&"Deploy hook \"ci\" started 1 of the service's deploys with tag v3".to_owned()), "{titles:?}");

        // Its status, with its own token.
        let (st, r) = call(&app, ip, Method::GET, &format!("{url}/{by_hook}"), None, None).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        assert_eq!((r["status"].as_str(), r["done"].as_bool()), (Some("queued"), Some(false)));
        settle(by_hook.clone(), D1).await;
        let (_, r) = call(&app, ip, Method::GET, &format!("{url}/{by_hook}"), None, None).await;
        assert_eq!(
            r,
            json!({ "deploymentId": by_hook, "serviceId": web, "status": "succeeded", "done": true, "imageDigest": D1, "failure": null, "warnings": [] })
        );
        // Nothing for a wrong token, another hook's token, or a deploy the
        // hook didn't start (even of its own service).
        let other = hook(&format!("hook_p{run}"), None).await;
        for path in [
            format!("/api/hooks/deploy/dh_wrong{run}/{by_hook}"),
            format!("/api/hooks/deploy/{other}/{by_hook}"),
            format!("{url}/{tagged}"),
            format!("{url}/dpl_none{run}"),
        ] {
            let (st, r) = call(&app, ip, Method::GET, &path, None, None).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{path}: {r}");
            assert!(r.get("status").is_none(), "{r}");
        }

        // A hook refuses what isn't a reference of the service's own image.
        let site_hook = hook(&format!("hook_s{run}"), Some(site.as_str())).await;
        for (token, body, says) in [
            (&token, json!({ "reference": "../other" }), "can't change the service's image repository"),
            (&token, json!({ "reference": "v4", "image": "registry.example.com/other" }), "only a reference"),
            (&other, json!({ "reference": "v4" }), "deploys a whole project"),
            (&site_hook, json!({ "reference": "v4" }), "Only a service that runs an image"),
        ] {
            let (st, r) = call(&app, ip, Method::POST, &format!("/api/hooks/deploy/{token}"), None, Some(body.to_string())).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{r}");
            assert!(r["error"].as_str().unwrap_or("").contains(says), "{r}");
        }
        assert_eq!(reference().await, "v3");
        // And without one, as before: the service's current reference.
        let (st, r) = call(&app, ip, Method::POST, &url, None, None).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{r}");
        let plain = r["deployments"][0]["deploymentId"].as_str().unwrap().to_owned();
        assert_eq!(deployed(plain.clone()).await.0, format!("{REPO}:v3"));
        settle(plain, D2).await;

        // A rollback to a version of another repository leaves the
        // reference: it would name an image the service never had.
        q("UPDATE pyo.services SET spec = jsonb_set(jsonb_set(spec, '{source,image}', '\"registry.example.com/other\"'), '{source,reference}', '\"x1\"') WHERE id = $1")
            .bind(&web)
            .execute(&db)
            .await
            .unwrap();
        let (_, body) = deploy(&web, json!({ "trigger": "rollback", "rollbackOf": tagged }));
        let (st, r) = ops(&deploy_key, body).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        assert_eq!(reference().await, "x1");

        q("DELETE FROM pyo.commands WHERE cluster_id = $1").bind(&cluster).execute(&db).await.unwrap();
        q("DELETE FROM pyo.teams WHERE id = $1").bind(&team).execute(&db).await.unwrap();
        q("DELETE FROM pyo.users WHERE id = $1").bind(&user).execute(&db).await.unwrap();
    }
    /// The edges of a tag deploy: an agent before 0.52.1 (said, not
    /// refused), a registry that can't be reached (pulled fresh, pinned
    /// once it runs), and a deploy with a new reference that doesn't
    /// succeed (the one before comes back).
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored ops::deploy_reference_tests
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn tag_deploys_warn_pull_fresh_and_put_the_reference_back() {
        run_big(edges());
    }

    async fn edges() {
        use pyo_proto::DeploymentProgress;
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL"))
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let state = crate::sandbox::e2e::test_state(db.clone());
        let app = Router::new()
            .nest("/api/hooks", crate::hooks::routes())
            .nest("/api/v1", crate::ops::routes())
            .layer(axum::middleware::from_fn(crate::audit::middleware))
            .with_state(state.clone());
        let ip = fresh_ip();
        let run = new_id("t");
        let label = run.replace('_', "-");
        let (user, team, cluster, project, web) = (
            format!("usr_{run}"),
            format!("team_{run}"),
            format!("cl_{run}"),
            format!("prj_{run}"),
            format!("svc_w{run}"),
        );
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@edge.test', 'ci', '')")
            .bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@edge.test', 'developer', 'active')")
            .bind(format!("mem_{run}")).bind(&team).bind(&user).execute(&db).await.unwrap();
        // An agent before 0.52.1: it reports, without resolveTag.
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at, capabilities) VALUES ($1, $2, $1, $1, 'connected', now(), '{\"ingressController\": \"envoy\", \"tunnel\": true}')")
            .bind(&cluster).bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
            .bind(&project).bind(&team).bind(format!("shop-{label}")).execute(&db).await.unwrap();
        let spec = json!({
            "id": web, "projectId": project, "clusterId": cluster, "name": "web",
            "source": { "type": "image", "image": REPO, "reference": "v1" },
            "replicas": 1, "env": [], "ports": [{ "id": "port_1", "name": "http", "protocol": "HTTP", "containerPort": 80, "exposure": "internal" }],
            "domains": [], "resources": {}, "healthCheck": { "type": "none" },
        });
        q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, 'web', $5, 'running')")
            .bind(&web).bind(&team).bind(&project).bind(&cluster).bind(&spec).execute(&db).await.unwrap();
        let k = format!("pyo_deploy{run}");
        q("INSERT INTO pyo.api_tokens (id, user_id, name, prefix, token_hash, access) VALUES ($1, $2, 'deploy', 'pyo_', $3, 'deploy')")
            .bind(format!("tok_{run}")).bind(&user).bind(sha256_hex(&k)).execute(&db).await.unwrap();
        let deploy = |extra: Value| {
            let mut op = json!({ "op": "deploy", "serviceId": web, "deploymentId": new_id("dpl"), "trigger": "manual" });
            for (k, v) in extra.as_object().unwrap() {
                op[k] = v.clone();
            }
            let dep = op["deploymentId"].as_str().unwrap().to_owned();
            let (app, k) = (app.clone(), k.clone());
            async move {
                let (st, r) = call(&app, ip, Method::POST, "/api/v1/ops", Some(&k), Some(op.to_string())).await;
                assert_eq!(st, StatusCode::OK, "{r}");
                (dep, r)
            }
        };
        let reference = || {
            let (db, web) = (db.clone(), web.clone());
            async move {
                sqlx::query_scalar::<_, Option<String>>("SELECT spec->'source'->>'reference' FROM pyo.services WHERE id = $1")
                    .bind(web).fetch_one(&db).await.unwrap()
            }
        };
        let data = |dep: String| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Value>("SELECT data FROM pyo.deployments WHERE id = $1")
                    .bind(dep).fetch_one(&db).await.unwrap()
            }
        };
        let command = |dep: String| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Value>("SELECT command FROM pyo.commands WHERE command->>'kind' = 'deploy' AND command->>'deploymentId' = $1")
                    .bind(dep).fetch_one(&db).await.unwrap()
            }
        };
        // What the agent reports.
        let report = |dep: String, p: DeploymentProgress| {
            let (state, cluster) = (state.clone(), cluster.clone());
            async move { crate::deploy::apply_progress(&state, &cluster, &dep, p).await.unwrap() }
        };
        let end = |status: &str, rolled_back: Option<bool>| DeploymentProgress {
            status: status.into(),
            failure: (status == "failed").then(|| pyo_proto::Failure {
                stage: "pulling".into(),
                reason: "ImagePullBackOff".into(),
                message: "The image couldn't be pulled.".into(),
            }),
            rolled_back,
            ..Default::default()
        };
        let ran = |digest: &str| DeploymentProgress {
            status: "succeeded".into(),
            revision: Some(format!("{REPO}@{digest}")),
            ..Default::default()
        };

        // 1. An agent before 0.52.1: the tag deploy goes ahead, and says so.
        let (old, r) = deploy(json!({ "reference": "v2" })).await;
        assert_eq!(r["warning"], crate::deploy::OLD_AGENT_TAG, "{r}");
        assert_eq!(data(old.clone()).await["warnings"], json!([crate::deploy::OLD_AGENT_TAG]));
        assert!(command(old.clone()).await["resolveTag"].is_object());
        report(old.clone(), ran(D1)).await;
        assert_eq!(reference().await.as_deref(), Some("v2"));
        // A digest runs what it names on any agent: nothing to say.
        let (by_digest, r) = deploy(json!({ "reference": D2 })).await;
        assert!(r.get("warning").is_none(), "{r}");
        assert!(data(by_digest.clone()).await.get("warnings").is_none());
        report(by_digest, ran(D2)).await;
        // Through a hook, the same words with the deploy it started.
        let token = format!("dh_{}", crate::ids::secret_token());
        q("INSERT INTO pyo.deploy_hooks (id, team_id, project_id, service_id, name, token_hash, token_sealed, created_by) VALUES ($1, $2, $3, $4, 'ci', $5, 'sealed', 'ci')")
            .bind(format!("hook_{run}")).bind(&team).bind(&project).bind(&web).bind(sha256_hex(&token)).execute(&db).await.unwrap();
        let (st, r) = call(&app, ip, Method::POST, &format!("/api/hooks/deploy/{token}"), None, Some(json!({ "reference": "v2" }).to_string())).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{r}");
        assert_eq!(r["deployments"][0]["warning"], crate::deploy::OLD_AGENT_TAG, "{r}");
        let by_hook = r["deployments"][0]["deploymentId"].as_str().unwrap().to_owned();
        let (_, s) = call(&app, ip, Method::GET, &format!("/api/hooks/deploy/{token}/{by_hook}"), None, None).await;
        assert_eq!(s["warnings"], json!([crate::deploy::OLD_AGENT_TAG]), "{s}");
        report(by_hook, ran(D1)).await;

        // Updated to 0.52.1: nothing to say.
        q("UPDATE pyo.clusters SET capabilities = capabilities || '{\"resolveTag\": true}' WHERE id = $1")
            .bind(&cluster).execute(&db).await.unwrap();
        let (new_agent, r) = deploy(json!({ "reference": "v2" })).await;
        assert!(r.get("warning").is_none(), "{r}");

        // 2. The registry couldn't be reached from the agent: it goes on,
        // pulls the tag fresh, and the digest is recorded once it runs.
        let why = pyo_proto::TagProblem::pulled_fresh(REPO, "v2", "it couldn't be reached");
        report(new_agent.clone(), DeploymentProgress { tag_unresolved: Some(why.clone()), ..Default::default() }).await;
        let d = data(new_agent.clone()).await;
        assert_eq!((&d["tagUnresolved"], &d["warnings"]), (&json!(true), &json!([why])));
        assert!(d.get("imageId").is_none(), "{d}");
        report(new_agent.clone(), ran(D2)).await;
        let d = data(new_agent.clone()).await;
        // Pinned to what the pods run, so a rollback and the next deploy's
        // fallback are exact.
        assert_eq!(d["pinnedImage"], format!("{REPO}@{D2}"));
        let (next, _) = deploy(json!({})).await;
        let c = command(next.clone()).await;
        assert_eq!(c["fallback"]["image"], format!("{REPO}@{D2}"));
        assert!(c["fallback"].get("pullAlways").is_none(), "{c}");
        // From the API, a lookup never pulls fresh: that's the agent's call.
        assert!(c.get("pullAlways").is_none(), "{c}");
        report(next, ran(D2)).await;

        // 3. A new reference that doesn't succeed puts the one before back:
        // failed, rolled back by the agent, or cancelled.
        for (tried, outcome) in [
            ("v3", end("failed", None)),
            ("v4", end("failed", Some(true))),
            ("v5", end("cancelled", None)),
        ] {
            let (dep, _) = deploy(json!({ "reference": tried })).await;
            assert_eq!(reference().await.as_deref(), Some(tried));
            report(dep.clone(), outcome).await;
            assert_eq!(reference().await.as_deref(), Some("v2"), "after {tried}");
            let logs: Vec<String> = sqlx::query_scalar("SELECT message FROM pyo.deployment_logs WHERE deployment_id = $1")
                .bind(&dep).fetch_all(&db).await.unwrap();
            assert!(
                logs.contains(&format!("web is set back to tag v2. The next deploy runs it, not tag {tried}.")),
                "{logs:?}"
            );
        }
        // Changed again while it ran (in the dashboard): that one stays.
        let (dep, _) = deploy(json!({ "reference": "v6" })).await;
        q("UPDATE pyo.services SET spec = jsonb_set(spec, '{source,reference}', '\"v7\"') WHERE id = $1")
            .bind(&web).execute(&db).await.unwrap();
        report(dep, end("failed", None)).await;
        assert_eq!(reference().await.as_deref(), Some("v7"));
        // A plain deploy that fails changes nothing.
        let (dep, _) = deploy(json!({})).await;
        assert!(data(dep.clone()).await.get("referenceBefore").is_none());
        report(dep, end("failed", None)).await;
        assert_eq!(reference().await.as_deref(), Some("v7"));
        // From none: back to none.
        q("UPDATE pyo.services SET spec = spec #- '{source,reference}' WHERE id = $1")
            .bind(&web).execute(&db).await.unwrap();
        let (dep, _) = deploy(json!({ "reference": "v8" })).await;
        report(dep, end("failed", None)).await;
        assert_eq!(reference().await, None);
        // A success keeps the new one.
        let (dep, _) = deploy(json!({ "reference": "v9" })).await;
        report(dep, ran(D1)).await;
        assert_eq!(reference().await.as_deref(), Some("v9"));

        q("DELETE FROM pyo.commands WHERE cluster_id = $1").bind(&cluster).execute(&db).await.unwrap();
        q("DELETE FROM pyo.teams WHERE id = $1").bind(&team).execute(&db).await.unwrap();
        q("DELETE FROM pyo.users WHERE id = $1").bind(&user).execute(&db).await.unwrap();
    }
}
