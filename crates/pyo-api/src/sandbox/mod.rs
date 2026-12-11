//! Pyo Sandbox, the control plane: records, keys, limits, metering and the
//! scheduler. Sandboxes run on dedicated sandbox servers (the `pyo-sandbox`
//! daemon), which clients then talk to directly with a short-lived token
//! Pyo signs, so Pyo isn't in the hot path. A server without Tailscale
//! has no address clients can call: their calls go through Pyo ([`relay`]).
//!
//! - [`keys`]: the installation's signing key and the tokens.
//! - [`join`]: a sandbox server's one-time join code and sandbox.sh.
//!   [`outbound`]: a hosted Pyo's servers, which join and get their work
//!   over HTTPS.
//!   [`add_cloud_server`] makes one at a cloud provider instead, which runs
//!   sandbox.sh from its first boot (cloud/bootstrap.rs).
//! - [`scheduler`]: which server a new sandbox runs on.
//! - [`templates`]: which servers make which templates, and their state.
//!   [`base`]: Pyo's built-in template, kept in step with the release.
//! - [`limits`]: per-team caps, checked on create.
//! - [`names`]: sandboxes' names, made up when left out.
//! - [`daemon`]: Pyo's calls to a daemon, over its channel.
//! - [`edgecert`]: the edge proxies' wildcard certificates and DNS records.
//! - [`runner`]: keeps the records in step with each server's report,
//!   meters usage and ends sandboxes past their lifetime.
//! - [`api`]: the REST endpoints. [`mcp`]: the assistants' tools.
//!
//! Sandboxes belong to a team, with an optional project as a label. Sandbox
//! servers and templates belong to a team, or to the installation (no team),
//! which every team may use on a self-hosted Pyo ([`shared`]). Nothing here
//! runs or shows until the first sandbox server exists ([`available`]).

pub mod api;
pub mod base;
pub mod daemon;
#[cfg(test)]
pub(crate) mod e2e;
pub mod edgecert;
pub mod firstuse;
pub mod images;
pub mod join;
pub mod keys;
pub mod limits;
mod live;
pub mod mcp;
pub mod names;
pub mod outbound;
pub mod pages;
pub mod relay;
pub mod runner;
pub mod scheduler;
pub mod templates;

use axum::http::StatusCode;
use pyo_proto::sandbox::{
    self as proto, DaemonCommand, DaemonError, ErrorCode, Isolation, NetworkMode, SandboxSpec,
    SandboxState, SandboxStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::{
    AppState,
    auth::{KeyAccess, User},
    error::{ApiError, ApiResult},
    ops::{Role, require_role},
};

/// What a server that joined at Pyo's tailnet door before 0.52.0 says: Pyo
/// doesn't call sandbox servers any more, so it takes no commands until
/// **Update** moves it to the outbound channel.
pub const NEEDS_UPDATE: &str = "This server needs an update. Press Update to reconnect it.";
/// What a sandbox's clients are told while its server waits to join (again).
pub const NOT_JOINED: &str = "The sandbox's server hasn't joined yet.";

/// "7d", "1h", "1h30m", "90s".
pub fn format_ttl(secs: u64) -> String {
    let (d, h, m, s) = (
        secs / 86400,
        secs % 86400 / 3600,
        secs % 3600 / 60,
        secs % 60,
    );
    let mut out = String::new();
    if d > 0 {
        out.push_str(&format!("{d}d"));
    }
    if h > 0 {
        out.push_str(&format!("{h}h"));
    }
    if m > 0 {
        out.push_str(&format!("{m}m"));
    }
    if s > 0 || out.is_empty() {
        out.push_str(&format!("{s}s"));
    }
    out
}

/// Whether the installation's own sandbox servers and templates (no team)
/// are there for every team: on a self-hosted Pyo only. A hosted Pyo serves
/// teams that don't trust each other, so there each team has only its own,
/// and none of the installation's can be added. Pyo's built-in templates
/// ([`base`]) are the same image everywhere and stay for every team.
pub fn shared() -> bool {
    !crate::hosted()
}

/// Whether any of these teams can use a sandbox server: its own, or the
/// installation's. Until then the sandbox tools stay hidden.
pub async fn available(db: &PgPool, team_ids: &[String]) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pyo.sandbox_servers WHERE (team_id IS NULL AND $2) OR team_id = ANY($1))",
    )
    .bind(team_ids)
    .bind(shared())
    .fetch_one(db)
    .await
}

/// The teams a user (or an API key) can see.
pub async fn teams_of(db: &PgPool, user: &User) -> sqlx::Result<Vec<String>> {
    let mut ids: Vec<String> = sqlx::query_scalar(
        "SELECT team_id FROM pyo.members WHERE user_id = $1 AND status = 'active'",
    )
    .bind(&user.id)
    .fetch_all(db)
    .await?;
    if let Some(allowed) = user.key.as_ref().and_then(|k| k.teams.as_ref()) {
        ids.retain(|t| allowed.contains(t));
    }
    Ok(ids)
}

// ── Who may do what ────────────────────────────────────────────────────────

/// What a call needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// See sandboxes, servers and templates: any member, any key.
    Read,
    /// Create and use sandboxes: developers, with a "sandboxes" or full key.
    Use,
    /// Add and remove sandbox servers: owners and admins, never a key that
    /// isn't full.
    Manage,
}

/// Whether an API key's access covers `need`. None: allowed.
pub fn key_refusal(access: KeyAccess, need: Need) -> Option<&'static str> {
    match (need, access) {
        (Need::Read, _) | (_, KeyAccess::Full) | (Need::Use, KeyAccess::Sandboxes) => None,
        (_, KeyAccess::Read) => Some("This API key can only read."),
        (_, KeyAccess::Sandboxes) => Some("This API key can only use sandboxes."),
        (_, KeyAccess::Deploy) => Some(
            "This API key can only deploy, roll back, restart, stop and scale services. Sandboxes need a sandboxes or full key.",
        ),
    }
}

/// The team role and API key access `need` takes.
pub async fn require(
    tx: &mut PgConnection,
    user: &User,
    team_id: &str,
    need: Need,
) -> ApiResult<()> {
    if let Some(k) = &user.key
        && let Some(why) = key_refusal(k.access, need)
    {
        return Err(ApiError::forbidden(why));
    }
    let role = role_in(tx, user, team_id).await?;
    let min = match need {
        Need::Read => Role::Viewer,
        Need::Use => Role::Developer,
        Need::Manage => Role::Admin,
    };
    if role < min {
        return Err(ApiError::forbidden(match need {
            Need::Manage => "Only team owners and admins can do this.",
            _ => "Viewers can't use sandboxes.",
        }));
    }
    Ok(())
}

/// The user's role in a team, and the key's team limit. Read-only keys
/// pass here: [`require`] checks the access.
async fn role_in(tx: &mut PgConnection, user: &User, team_id: &str) -> ApiResult<Role> {
    let mut viewer = user.clone();
    // require_role refuses a read-only key for more than viewing, so ask
    // it for viewing and compare the role here.
    if let Some(k) = viewer.key.as_mut() {
        k.access = KeyAccess::Full;
    }
    let mut t: Transaction<'_, Postgres> = sqlx::Acquire::begin(tx).await?;
    let role = require_role(&mut t, &viewer, team_id, Role::Viewer).await?;
    t.commit().await?;
    Ok(role)
}

/// The installation's own servers and templates: its admin, in the
/// dashboard (installation settings aren't for API keys).
fn require_install_admin(user: &User) -> ApiResult<()> {
    if user.is_admin && user.key.is_none() {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "Only the installation's admin can add the installation's own sandbox servers and templates, from the dashboard.",
        ))
    }
}

/// Adding to the installation's own servers and templates, or changing
/// them: never on a hosted Pyo ([`shared`]). Removing them stays allowed.
fn require_install_add(user: &User) -> ApiResult<()> {
    install_add(user, shared())
}

fn install_add(user: &User, shared: bool) -> ApiResult<()> {
    if !shared {
        return Err(ApiError::forbidden(
            "Sandbox servers and templates belong to a team here. Pick the team.",
        ));
    }
    require_install_admin(user)
}

/// A daemon's error as the API's. A token the server refuses is Pyo's
/// problem, not the caller's. So is a command it refused over the channel,
/// which says why itself. Never a 502: Cloudflare replaces a 502's body
/// with its own page, and the reason is lost. The daemon's own mapping
/// (`ErrorCode::http_status`) stays as it is.
pub fn daemon_error(e: DaemonError) -> ApiError {
    let status = match e.code {
        ErrorCode::Forbidden if e.message.starts_with(proto::outbound::COMMAND_REFUSED) => {
            return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.message);
        }
        ErrorCode::Unauthorized | ErrorCode::Forbidden => {
            return ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The sandbox server refused Pyo's token. {}", e.message),
            );
        }
        ErrorCode::Runtime => StatusCode::INTERNAL_SERVER_ERROR,
        c => StatusCode::from_u16(c.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
    };
    ApiError::new(status, e.message)
}

fn state_name(s: SandboxState) -> &'static str {
    match s {
        SandboxState::Creating => "creating",
        SandboxState::Running => "running",
        SandboxState::Pausing => "pausing",
        SandboxState::Paused => "paused",
        SandboxState::Resuming => "resuming",
        SandboxState::Stopping => "stopping",
        SandboxState::Stopped => "stopped",
        SandboxState::Failed => "failed",
    }
}

fn runtime_name(r: proto::Runtime) -> Option<&'static str> {
    match r {
        proto::Runtime::Firecracker => Some("firecracker"),
        proto::Runtime::Gvisor => Some("gvisor"),
        proto::Runtime::None => None,
    }
}

/// Saves what a daemon says of a sandbox.
pub async fn save_status(db: &mut PgConnection, st: &SandboxStatus) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE pyo.sandboxes SET state = $2, runtime = coalesce($3, runtime), error = $4,
                started_at = coalesce(started_at, to_timestamp($5::double precision / 1000)),
                expires_at = to_timestamp($6::double precision / 1000),
                paused_at = CASE WHEN $2 = 'paused' THEN coalesce(paused_at, now()) ELSE NULL END,
                ended_at = CASE WHEN $2 IN ('stopped', 'failed') THEN coalesce(ended_at, now()) ELSE NULL END,
                ports = $7
          WHERE id = $1",
    )
    .bind(&st.id)
    .bind(state_name(st.state))
    .bind(runtime_name(st.runtime))
    .bind(&st.error)
    .bind(st.started_at.map(|t| t as f64))
    .bind(st.expires_at.map(|t| t as f64))
    .bind(json!(st.ports))
    .execute(db)
    .await?;
    Ok(())
}

/// Marks a sandbox gone.
pub async fn end(
    db: &mut PgConnection,
    id: &str,
    state: &str,
    error: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE pyo.sandboxes SET state = $2, error = coalesce($3, error), paused_at = NULL, ended_at = coalesce(ended_at, now())
          WHERE id = $1 AND state NOT IN ('stopped', 'failed')",
    )
    .bind(id)
    .bind(state)
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

// ── Views ──────────────────────────────────────────────────────────────────

/// Sandboxes as the API shows them. Env values are never kept, only names.
pub async fn sandbox_views<'e, E: sqlx::PgExecutor<'e>>(
    db: E,
    team_ids: &[String],
    id: Option<&str>,
    live_only: bool,
) -> sqlx::Result<Vec<Value>> {
    sandbox_views_matching(db, team_ids, id, live_only, None).await
}

/// [`sandbox_views`], only those whose name or id has `q` in it.
pub async fn sandbox_views_matching<'e, E: sqlx::PgExecutor<'e>>(
    db: E,
    team_ids: &[String],
    id: Option<&str>,
    live_only: bool,
    q: Option<&str>,
) -> sqlx::Result<Vec<Value>> {
    let q = q
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
            'id', x.id, 'name', x.name, 'teamId', x.team_id, 'projectId', x.project_id,
            'serverId', x.server_id, 'server', sv.name,
            'template', coalesce(t.name, x.spec->>'template'), 'templateId', x.template_id,
            'state', x.state, 'runtime', x.runtime,
            'preparing', x.state = 'creating' AND sv.id IS NOT NULL AND NOT EXISTS (
                SELECT 1 FROM jsonb_array_elements(coalesce(sv.templates, '[]')) e
                 WHERE e->>'name' = x.spec->>'template' AND coalesce(e->>'state', 'ready') = 'ready'),
            'cpus', x.spec->'cpus', 'memoryMib', x.spec->'memoryMib', 'diskMib', x.spec->'diskMib',
            'network', x.spec->'network', 'isolation', x.spec->'isolation',
            'machine', coalesce((x.spec->>'machine')::boolean, false),
            'labels', coalesce(x.spec->'labels', '{}'),
            'pauseWhenIdleSecs', x.spec->'pauseWhenIdleSecs',
            'env', (SELECT coalesce(jsonb_agg(k ORDER BY k), '[]') FROM jsonb_object_keys(coalesce(x.spec->'env', '{}')) k),
            'tailnetUrl', CASE WHEN sv.outbound AND NOT sv.relay THEN sv.tailnet_name END,
            'proxied', coalesce(sv.outbound AND sv.relay, false),
            'serverNeedsUpdate', coalesce(NOT sv.outbound, false),
            'edgeUrl', sv.capability->>'edgeUrl', 'ports', x.ports,
            'error', x.error, 'createdBy', x.created_by,
            'createdAt', pyo.ms(x.created_at), 'startedAt', pyo.ms(x.started_at),
            'expiresAt', pyo.ms(x.expires_at), 'pausedAt', pyo.ms(x.paused_at), 'endedAt', pyo.ms(x.ended_at))
           FROM pyo.sandboxes x
           LEFT JOIN pyo.sandbox_servers sv ON sv.id = x.server_id
           LEFT JOIN pyo.sandbox_templates t ON t.id = x.template_id
          WHERE x.team_id = ANY($1) AND ($2::text IS NULL OR x.id = $2)
            AND (NOT $3 OR x.state NOT IN ('stopped', 'failed'))
            AND ($4::text IS NULL OR x.name IS NULL
                 OR strpos(lower(x.name), $4) > 0 OR strpos(lower(x.id), $4) > 0)
          ORDER BY x.created_at DESC LIMIT 500",
    )
    .bind(team_ids)
    .bind(id)
    .bind(live_only)
    .bind(&q)
    .fetch_all(db)
    .await
    .map(|mut rows: Vec<Value>| {
        // A sandbox from before names has the one made from its id.
        for r in &mut rows {
            if r["name"].is_null() {
                r["name"] = json!(names::generated(r["id"].as_str().unwrap_or_default()));
            }
        }
        if let Some(q) = &q {
            rows.retain(|r| {
                names::matches(
                    r["name"].as_str().unwrap_or_default(),
                    r["id"].as_str().unwrap_or_default(),
                    q,
                )
            });
        }
        // The daemon's URL, HTTPS on its server's tailnet name (none for
        // a server that needs an update), or Pyo's own for a server
        // without Tailscale, and each open port's URL on its edge proxy.
        for r in &mut rows {
            let proxied = r["proxied"] == true;
            r["url"] = match r["tailnetUrl"].as_str() {
                _ if proxied => json!(relay::client_url()),
                Some(name) => json!(outbound::tailnet_url(name)),
                None => Value::Null,
            };
            if let Some(o) = r.as_object_mut() {
                o.remove("tailnetUrl");
                // Only said when it's so.
                if !proxied {
                    o.remove("proxied");
                }
            }
            let edge = proto::CapabilityReport {
                edge_url: r["edgeUrl"].as_str().map(str::to_owned),
                ..Default::default()
            };
            let id = r["id"].as_str().unwrap_or_default().to_owned();
            if let Some(ports) = r["ports"].as_array_mut() {
                for p in ports {
                    let url = p["port"]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .and_then(|n| edge.port_url(&id, n));
                    p["url"] = json!(url);
                }
            }
        }
        rows
    })
}

/// Sandbox servers as the API shows them, with the one line the dashboard
/// shows next to the runtime badge.
pub async fn server_views(
    db: &mut sqlx::PgConnection,
    team_ids: &[String],
    id: Option<&str>,
) -> sqlx::Result<Vec<Value>> {
    let mut rows: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object(
            'id', s.id, 'teamId', s.team_id, 'name', s.name, 'address', s.address,
            'state', s.state, 'enabled', s.enabled,
            'capability', s.capability, 'capacity', s.capacity, 'templates', s.templates,
            'daemonVersion', s.daemon_version, 'lastReportAt', pyo.ms(s.last_report_at),
            'error', s.error, 'createdBy', s.created_by, 'createdAt', pyo.ms(s.created_at),
            'joinedAt', pyo.ms(s.joined_at), 'edgeDomain', s.edge_domain,
            'outbound', s.outbound, 'proxied', s.relay,
            'tailnetName', CASE WHEN NOT s.relay THEN s.tailnet_name END,
            'needsUpdate', NOT s.outbound AND NOT $4,
            'sandboxes', (SELECT count(*) FROM pyo.sandboxes x WHERE x.server_id = s.id AND x.state NOT IN ('stopped', 'failed')),
            'cloud', (SELECT jsonb_build_object('id', c.id, 'provider', c.provider, 'location', c.location,
                        'serverType', c.server_type, 'monthly', c.monthly, 'currency', c.currency, 'ipv4', c.ipv4,
                        'state', c.state, 'error', c.error, 'signCommand', c.sign_command,
                        'createdAt', pyo.ms(c.created_at), 'deadlineAt', pyo.ms(c.created_at + interval '15 minutes'))
                        FROM pyo.cloud_servers c WHERE c.sandbox_server_id = s.id AND c.state <> 'deleted'
                        ORDER BY c.created_at DESC LIMIT 1))
           FROM pyo.sandbox_servers s
          WHERE ((s.team_id IS NULL AND $3) OR s.team_id = ANY($1)) AND ($2::text IS NULL OR s.id = $2)
          ORDER BY s.team_id NULLS FIRST, s.name",
    )
    .bind(team_ids)
    .bind(id)
    .bind(shared())
    .bind(crate::hosted())
    .fetch_all(&mut *db)
    .await?;
    for r in &mut rows {
        let cap = serde_json::from_value::<proto::CapabilityReport>(r["capability"].clone()).ok();
        r["summary"] = json!(cap.as_ref().map(|c| c.summary()));
        // What runs its sandboxes: "firecracker" or "gvisor", null until it
        // reports (or when it can run neither).
        r["runtime"] = json!(cap.and_then(|c| runtime_name(c.runtime)));
    }
    edgecert::attach(&mut *db, team_ids, &mut rows).await?;
    Ok(rows)
}

/// The templates as the last reports have them, for tests.
#[cfg(test)]
pub async fn template_views(
    db: &PgPool,
    team_ids: &[String],
    id: Option<&str>,
) -> sqlx::Result<Vec<Value>> {
    let mut rows = template_rows(db, team_ids, id).await?;
    finish_template_views(&mut rows);
    Ok(rows)
}

/// The templates a team can use, with how far each server got asked of
/// the servers still making one, for pages that follow it live.
pub async fn template_views_live(
    s: &AppState,
    team_ids: &[String],
    id: Option<&str>,
) -> sqlx::Result<Vec<Value>> {
    let rows = template_rows(&s.db, team_ids, id).await?;
    Ok(live_views(rows).await)
}

/// Template rows ([`template_rows`]) with how far each server got, asked
/// of the servers still making one.
pub(crate) async fn live_views(mut rows: Vec<Value>) -> Vec<Value> {
    live::overlay(&mut rows).await;
    finish_template_views(&mut rows);
    rows
}

/// The template views as Pyo has them, each server's with the `key` the
/// server keeps the template under.
async fn template_rows(
    db: &PgPool,
    team_ids: &[String],
    id: Option<&str>,
) -> sqlx::Result<Vec<Value>> {
    let rows = stored_template_rows(db, team_ids, id).await?;
    Ok(with_builtins(db, id, rows).await)
}

/// The templates' rows as stored, without Pyo's own ones not added yet.
pub(crate) async fn stored_template_rows<'e, E: sqlx::PgExecutor<'e>>(
    db: E,
    team_ids: &[String],
    id: Option<&str>,
) -> sqlx::Result<Vec<Value>> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
            'id', t.id, 'teamId', t.team_id, 'name', t.name, 'source', t.source, 'state', t.state,
            'builtin', t.builtin, 'revision', t.revision,
            'snapshots', t.snapshots, 'error', t.error, 'createdBy', t.created_by,
            'createdAt', pyo.ms(t.created_at), 'updatedAt', pyo.ms(t.updated_at),
            'servers', (SELECT coalesce(jsonb_agg(jsonb_build_object(
                    'id', s.id, 'name', s.name, 'key', m.e->>'name',
                    'state', CASE WHEN m.e IS NULL THEN 'pending' ELSE coalesce(m.e->>'state', 'ready') END,
                    'phase', m.e->'build'->'phase', 'error', m.e->'build'->'error',
                    'pulled', m.e->'build'->'pulled', 'unpacked', m.e->'build'->'unpacked',
                    'imageBytes', m.e->'build'->'imageBytes',
                    'pullMs', m.e->'build'->'pullMs', 'unpackMs', m.e->'build'->'unpackMs',
                    'snapshotMs', m.e->'build'->'snapshotMs',
                    'bytes', m.e->'bytes', 'snapshots', coalesce(m.e->'snapshots', '[]')) ORDER BY s.name), '[]')
                  FROM pyo.sandbox_servers s
                  -- Its current revision there, else an older one.
                  LEFT JOIN LATERAL (SELECT x AS e FROM jsonb_array_elements(s.templates) x
                                      WHERE x->>'name' = t.id || coalesce('.' || t.revision, '')
                                         OR (t.revision IS NOT NULL AND starts_with(x->>'name', t.id || '.'))
                                      ORDER BY x->>'name' = t.id || coalesce('.' || t.revision, '') DESC LIMIT 1) m ON true
                 WHERE (s.team_id IS NULL OR s.team_id = t.team_id OR t.team_id IS NULL)
                   AND ((s.team_id IS NULL AND $4) OR s.team_id = ANY($1))
                   AND (m.e IS NOT NULL OR s.state NOT IN ('joining', 'refused'))
                   -- One made on first use: the servers that have it.
                   AND (m.e IS NOT NULL OR t.id <> ALL($3))))
           FROM pyo.sandbox_templates t
          WHERE ((t.team_id IS NULL AND (t.builtin OR $4)) OR t.team_id = ANY($1)) AND ($2::text IS NULL OR t.id = $2)
          ORDER BY t.team_id NULLS FIRST, t.name",
    )
    .bind(team_ids)
    .bind(id)
    .bind(base::ALL.map(|b| b.id).as_slice())
    .bind(shared())
    .fetch_all(db)
    .await
}

/// Pyo's own templates are listed before they're added, as they will be,
/// and first, in their order.
pub(crate) async fn with_builtins(
    db: &PgPool,
    id: Option<&str>,
    mut rows: Vec<Value>,
) -> Vec<Value> {
    for b in base::ALL {
        if id.is_none_or(|i| i == b.id) && !rows.iter().any(|r| r["id"] == b.id) {
            rows.push(base::listed(db, b).await);
        }
    }
    // Pyo's own first, in their order.
    let place = |r: &Value| {
        base::ALL
            .iter()
            .position(|b| r["id"] == b.id && r["builtin"] == true)
            .unwrap_or(base::ALL.len())
    };
    rows.sort_by_key(place);
    rows
}

/// Build errors in plain words, and without the servers' `key`.
fn finish_template_views(rows: &mut [Value]) {
    let plain = |e: &mut Value| {
        if let Some(raw) = e.as_str() {
            *e = json!(templates::plain_build_error(raw));
        }
    };
    for r in rows {
        plain(&mut r["error"]);
        for s in r["servers"].as_array_mut().into_iter().flatten() {
            plain(&mut s["error"]);
            if let Some(o) = s.as_object_mut() {
                o.remove("key");
            }
        }
    }
}

// ── Create ─────────────────────────────────────────────────────────────────

/// What a client asks for. Everything but the team and template has a
/// default.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSandbox {
    /// The team the sandbox belongs to. May be left out when the API key
    /// (or user) has exactly one team.
    #[serde(default)]
    pub team_id: Option<String>,
    /// A name to tell it apart, like "checkout tests": up to 63 letters,
    /// digits, spaces, dashes, underscores and dots. It needn't be unique
    /// and never addresses the sandbox: its id does. A short one like
    /// "quiet-river" when omitted.
    #[serde(default)]
    pub name: Option<String>,
    /// A sandbox template's name (or id): the team's own, else the
    /// installation's. "base" (Pyo's built-in Ubuntu 24.04 template) when
    /// omitted. "desktop" is Pyo's built-in desktop with a browser: CDP on
    /// port 9222 and the screen (voxl) on port 6080. A server that doesn't
    /// have Pyo's template yet makes it first, so the first sandbox from it
    /// there takes longer.
    #[serde(default)]
    pub template: Option<String>,
    /// The sandbox server to run it on, by id or name: the team's own or
    /// the installation's. Pyo picks one when omitted.
    #[serde(default)]
    pub server: Option<String>,
    /// 1 when omitted (2 for "desktop").
    #[serde(default)]
    pub cpus: Option<u32>,
    /// 512 when omitted (2048 for "desktop").
    #[serde(default)]
    pub memory_mib: Option<u32>,
    /// The writable disk, sparse. 2048 when omitted.
    #[serde(default)]
    pub disk_mib: Option<u32>,
    /// How long it lives, like "30m", "1h" or "7d", or seconds, up to 365
    /// days and the team's longest lifetime. "none": it runs until it's
    /// deleted, when the team has no limit. 5 minutes when omitted.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub ttl: Option<Value>,
    /// Pause after this many seconds without use. Kept for now, acted on in
    /// a later release.
    #[serde(default)]
    pub pause_when_idle_secs: Option<u64>,
    /// Environment variables. Pyo passes them on and keeps only the names.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// "internet" (the default) or "none".
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub network: Option<NetworkMode>,
    /// "auto" (the default: Firecracker where the server has KVM, gVisor
    /// elsewhere) or "vm" (Firecracker only).
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub isolation: Option<Isolation>,
    /// Machine mode: the sandbox boots systemd as its first process, so it
    /// can run services, Docker and Tailscale. It needs a sandbox server
    /// with KVM and a template whose image has systemd. It starts slower
    /// and can't be paused. `memoryMib` is 1024 at least when omitted. A
    /// Pyo install needs a `memoryMib` of 4096 and a `diskMib` of 20480.
    #[serde(default)]
    pub machine: bool,
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
    /// A project of the team, as a label.
    #[serde(default)]
    pub project_id: Option<String>,
}

/// A lifetime given as "30m", "1h", "7d" or seconds, or "none": `None`,
/// the sandbox runs until it's deleted. 5 minutes when left out.
pub fn parse_ttl_value(v: Option<&Value>) -> ApiResult<Option<u64>> {
    let bad = || {
        ApiError::bad_request(
            "The lifetime is like \"30m\", \"1h\", \"7d\", a number of seconds or \"none\".",
        )
    };
    let secs = match v {
        None | Some(Value::Null) => Some(proto::DEFAULT_TTL_SECS),
        Some(Value::Number(n)) => Some(n.as_u64().ok_or_else(bad)?),
        Some(Value::String(s)) => proto::parse_lifetime(s).ok_or_else(bad)?,
        Some(_) => return Err(bad()),
    };
    proto::check_ttl(secs).map_err(ApiError::bad_request)?;
    Ok(secs)
}

/// The template a create asks for: the one named, else [`base::NAME`].
pub fn template_asked(template: Option<&str>) -> &str {
    template
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(base::NAME)
}

/// A template as a create finds it.
struct AskedTemplate {
    id: String,
    name: String,
    /// The name its servers keep it under (see [`templates::server_name`]).
    server_name: String,
}

/// The template a name stands for: the team's, else the installation's.
async fn template_for(
    tx: &mut PgConnection,
    team_id: &str,
    name: &str,
) -> ApiResult<AskedTemplate> {
    template_on(tx, team_id, name, shared()).await
}

async fn template_on(
    tx: &mut PgConnection,
    team_id: &str,
    name: &str,
    shared: bool,
) -> ApiResult<AskedTemplate> {
    let row: Option<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, name, state, revision FROM pyo.sandbox_templates
          WHERE (team_id = $1 OR (team_id IS NULL AND (builtin OR $3))) AND (name = $2 OR id = $2)
          ORDER BY team_id NULLS LAST LIMIT 1",
    )
    .bind(team_id)
    .bind(name)
    .bind(shared)
    .fetch_optional(tx)
    .await?;
    let Some((id, name, state, revision)) = row else {
        return Err(if let Some(b) = base::by_name(name) {
            ApiError::conflict(base::unavailable(b))
        } else {
            ApiError::not_found("Sandbox template")
        });
    };
    if state == "failed" {
        return Err(ApiError::conflict(format!(
            "The sandbox template {name} failed to build. Make it again."
        )));
    }
    Ok(AskedTemplate {
        server_name: templates::server_name(&id, revision.as_deref()),
        id,
        name,
    })
}

/// The servers a team's sandbox can go to.
pub async fn candidates(
    tx: &mut PgConnection,
    team_id: &str,
) -> ApiResult<Vec<scheduler::Candidate>> {
    candidates_on(tx, team_id, shared()).await
}

async fn candidates_on(
    tx: &mut PgConnection,
    team_id: &str,
    shared: bool,
) -> ApiResult<Vec<scheduler::Candidate>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        name: String,
        team_id: Option<String>,
        joined: bool,
        outbound: bool,
        state: String,
        enabled: bool,
        capability: Option<Value>,
        capacity: Option<Value>,
        templates: Value,
        age: Option<i64>,
        pending_mib: i64,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT s.id, s.name, s.team_id,
                (s.address IS NOT NULL OR (s.relay AND s.joined_at IS NOT NULL)) AS joined, s.outbound, s.state, s.enabled, s.capability, s.capacity, s.templates,
                extract(epoch FROM now() - s.last_report_at)::bigint AS age,
                coalesce((SELECT sum((x.spec->>'memoryMib')::bigint) FROM pyo.sandboxes x
                           WHERE x.server_id = s.id AND x.state NOT IN ('stopped', 'failed', 'paused')
                             AND (x.state IN ('creating', 'resuming') OR s.last_report_at IS NULL OR x.created_at > s.last_report_at)), 0)::bigint AS pending_mib
           FROM pyo.sandbox_servers s
          WHERE (s.team_id IS NULL AND $2) OR s.team_id = $1",
    )
    .bind(team_id)
    .bind(shared)
    .fetch_all(tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            scheduler::Candidate {
                id: r.id,
                name: r.name,
                team_id: r.team_id,
                enabled: r.enabled,
                // It gets its work as commands it polls for
                // (outbound/channel.rs), through daemon.rs. One that
                // joined the old way gets none until it's updated.
                ready: r.state == "ready" && r.joined && r.outbound,
                needs_update: !r.outbound,
                report_age_secs: r.age.unwrap_or(i64::MAX),
                capability: r
                    .capability
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
                capacity: r
                    .capacity
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
                templates: serde_json::from_value(r.templates).unwrap_or_default(),
                pending_bytes: (r.pending_mib.max(0) as u64) << 20,
            }
        })
        .collect())
}

/// A new sandbox ID.
pub fn new_sandbox_id() -> String {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    proto::sandbox_id_from(b)
}

/// Where a client reaches its sandbox, and with what.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    /// Where to call the sandbox's server. On your tailnet: HTTPS on the
    /// server's tailnet name. For a server without Tailscale: this Pyo,
    /// at `/api/sandbox-proxy`, which passes the calls on. Add
    /// `/v1/sandboxes/{id}/…` either way.
    pub url: String,
    pub sandbox_id: String,
    /// `Authorization: Bearer <token>` for exec, terminals, files and ports.
    pub token: String,
    /// When the token runs out (epoch milliseconds). Ask for a new one with
    /// `createSandboxToken` before.
    pub expires_at: u64,
    /// Where its ports' web pages open over HTTPS on your tailnet, like the
    /// desktop's screen: `<webUrl>/v1/sandboxes/{id}/web/{port}/`, with the
    /// token once as `?pyo_token=`. The same as `url`. Left out for a
    /// server without Tailscale: web pages need the tailnet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    /// The calls go through Pyo, since the server has no Tailscale. Left
    /// out otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub proxied: bool,
}

async fn connection(s: &AppState, sandbox: &str, team: &str, server: &str) -> ApiResult<Connection> {
    // Browsers and SDKs reach the daemon on its server's own tailnet name,
    // pages included. A server that joined the old way has none yet.
    // One without Tailscale has no name there: its clients call Pyo,
    // where the caller reached it, and its web pages open nowhere.
    let row: Option<(bool, bool, Option<String>)> =
        sqlx::query_as("SELECT outbound, relay, tailnet_name FROM pyo.sandbox_servers WHERE id = $1")
            .bind(server)
            .fetch_optional(&s.db)
            .await?;
    let (url, proxied) = match row {
        Some((false, ..)) => return Err(ApiError::conflict(NEEDS_UPDATE)),
        Some((true, true, _)) => (relay::client_url(), true),
        Some((true, false, Some(name))) => (outbound::tailnet_url(&name), false),
        Some((true, false, None)) => return Err(ApiError::conflict(NOT_JOINED)),
        None => return Err(ApiError::conflict("The sandbox's server was removed.")),
    };
    let key = keys::signing_key(&s.db, &s.sealer).await?;
    let t = keys::client_token(&key, sandbox, team, server);
    Ok(Connection {
        web_url: (!proxied).then(|| url.clone()),
        url,
        sandbox_id: sandbox.to_owned(),
        token: t.token,
        expires_at: t.expires_at,
        proxied,
    })
}

/// The team a create names, else the caller's only one.
pub async fn team_for_create(s: &AppState, user: &User, team: Option<&str>) -> ApiResult<String> {
    if let Some(t) = team.map(str::trim).filter(|t| !t.is_empty()) {
        return Ok(t.to_owned());
    }
    let teams = teams_of(&s.db, user).await?;
    only_team(&teams, "teamId").map_err(ApiError::bad_request)
}

/// The one team, or why `field` (the team's argument) is needed.
pub(crate) fn only_team(teams: &[String], field: &str) -> Result<String, String> {
    match teams {
        [one] => Ok(one.clone()),
        [] => Err(format!("Pass {field}. You aren't in any team.")),
        many => Err(format!(
            "Pass {field}: the team the sandbox belongs to. You can use {} teams.",
            many.len()
        )),
    }
}

const NO_DESKTOP_MACHINE: &str =
    "Machine mode doesn't work with the desktop template. Use base, or a template made from it.";

/// Why a template can't boot in machine mode, when it can't. The desktop
/// starts its screen from the template's start script, which machine mode
/// doesn't run.
fn machine_refusal(builtin: Option<&base::Builtin>) -> Option<&'static str> {
    (builtin.map(|b| b.id) == Some(base::DESKTOP.id)).then_some(NO_DESKTOP_MACHINE)
}

/// Creates a sandbox: checks the limits, picks a server, records it, then
/// asks the server. Returns the sandbox and how to reach it.
pub async fn create(s: &AppState, user: &User, req: CreateSandbox) -> ApiResult<Value> {
    let ttl_secs = parse_ttl_value(req.ttl.as_ref())?;
    let name = match req.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => Some(names::check(n).map_err(ApiError::bad_request)?),
        None => None,
    };
    let team_id = team_for_create(s, user, req.team_id.as_deref()).await?;
    let asked = template_asked(req.template.as_deref());
    // Pyo's own are listed before they're added: added on first use.
    if let Some(b) = base::by_name(asked)
        && !base::added(&s.db, b).await?
        && let Err(e) = base::ensure(s, b).await
    {
        tracing::warn!(error = %format!("{e:#}"), "sandbox template {}: couldn't add it", b.name);
    }
    let mut tx = s.db.begin().await?;
    require(&mut tx, user, &team_id, Need::Use).await?;
    // One create at a time per team, so two can't both fit the last slot.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pyo-sandbox:' || $1))")
        .bind(&team_id)
        .execute(&mut *tx)
        .await?;
    let template = template_for(&mut tx, &team_id, asked).await?;
    if let Some(p) = &req.project_id {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pyo.projects WHERE id = $1 AND team_id = $2)",
        )
        .bind(p)
        .bind(&team_id)
        .fetch_one(&mut *tx)
        .await?;
        if !ok {
            return Err(ApiError::not_found("Project"));
        }
    }
    let mut spec = SandboxSpec::new(new_sandbox_id(), &team_id, &template.server_name);
    // Pyo's own templates may want more room by default (desktop).
    let builtin = base::by_id(&template.id);
    if req.machine && let Some(why) = machine_refusal(builtin) {
        return Err(ApiError::bad_request(why));
    }
    spec.cpus = req
        .cpus
        .unwrap_or(builtin.map_or(proto::DEFAULT_CPUS, |b| b.cpus));
    spec.memory_mib = req
        .memory_mib
        .unwrap_or(builtin.map_or(proto::DEFAULT_MEMORY_MIB, |b| b.memory_mib));
    spec.disk_mib = req.disk_mib.unwrap_or(proto::DEFAULT_DISK_MIB);
    spec.ttl_secs = ttl_secs;
    spec.pause_when_idle_secs = req.pause_when_idle_secs;
    spec.env = req.env;
    spec.network = req.network.unwrap_or_default();
    spec.isolation = req.isolation.unwrap_or_default();
    spec.machine = req.machine;
    // systemd doesn't fit in the default size.
    if req.machine && req.memory_mib.is_none() {
        spec.memory_mib = spec.memory_mib.max(proto::MACHINE_MIN_MEMORY_MIB);
    }
    spec.labels = req.labels;
    spec.validate().map_err(ApiError::bad_request)?;
    let lim = limits::load(&mut tx, &team_id).await?;
    let used = limits::in_use(&mut tx, &team_id).await?;
    limits::check(&lim, &used, &spec).map_err(ApiError::forbidden)?;
    let list = candidates(&mut tx, &team_id).await?;
    let on_demand = base::on_demand(&template.id);
    let placed = match req
        .server
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(asked) => scheduler::place_on(&list, &team_id, asked, &spec, &template.id, on_demand)
            .map_err(|(status, message)| {
                ApiError::new(
                    status,
                    message.replace(&template.server_name, &template.name),
                )
            })?,
        None => scheduler::place(&list, &spec, &template.id, on_demand).map_err(|n| {
            let n = match n {
                scheduler::NoServer::NoTemplate(_) => {
                    scheduler::NoServer::NoTemplate(template.name.clone())
                }
                n => n,
            };
            ApiError::new(n.status(), n.message())
        })?,
    };
    // The server may still start it from an older revision of the template.
    spec.template = placed.template.clone();
    let build = placed.build;
    let (server_id, server_label) = (placed.server.id.clone(), placed.server.name.clone());
    // Kept without env values: they may be secrets.
    let mut kept = spec.clone();
    for v in kept.env.values_mut() {
        v.clear();
    }
    // While its server makes the template, its lifetime hasn't started.
    let wait = if build { firstuse::LIMIT.as_secs() } else { 0 };
    sqlx::query(
        "INSERT INTO pyo.sandboxes (id, team_id, project_id, server_id, template_id, spec, state, created_by, expires_at, name)
         VALUES ($1, $2, $3, $4, $5, $6, 'creating', $7, now() + make_interval(secs => $8), $9)",
    )
    .bind(&spec.id)
    .bind(&team_id)
    .bind(&req.project_id)
    .bind(&server_id)
    .bind(&template.id)
    .bind(json!(kept))
    .bind(&user.name)
    .bind(ttl_secs.map(|t| (t + wait) as f64))
    .bind(name.unwrap_or_else(|| names::generated(&spec.id)))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let key = keys::signing_key(&s.db, &s.sealer).await?;
    if build {
        let ready = firstuse::on_server(
            &s.db,
            &key,
            &server_id,
            &template.id,
            &spec.template,
        )
        .await;
        if let Err(e) = ready {
            let e = e.error(&template.name, &server_label);
            let mut c = s.db.acquire().await?;
            end(&mut c, &spec.id, "failed", Some(&e.message)).await?;
            return Err(e);
        }
        // Deleted while it waited.
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM pyo.sandboxes WHERE id = $1")
                .bind(&spec.id)
                .fetch_optional(&s.db)
                .await?;
        if state.as_deref() != Some("creating") {
            return Err(ApiError::conflict(format!(
                "The sandbox {} was deleted before it started.",
                spec.id
            )));
        }
    }
    let d = daemon::Daemon::new(&server_id);
    let st = match d.sandbox(&DaemonCommand::Create { spec: spec.clone() }).await {
        Ok(st) => st,
        Err(e) => {
            let mut c = s.db.acquire().await?;
            end(&mut c, &spec.id, "failed", Some(&e.message)).await?;
            return Err(daemon_error(e));
        }
    };
    let mut c = s.db.acquire().await?;
    save_status(&mut c, &st).await?;
    let conn = connection(s, &spec.id, &team_id, &server_id).await?;
    let teams = [team_id.clone()];
    let view = sandbox_views(&s.db, &teams, Some(&spec.id), false)
        .await?
        .into_iter()
        .next();
    Ok(json!({ "sandbox": view, "connection": conn }))
}

// ── One sandbox ────────────────────────────────────────────────────────────

/// A sandbox's team and server, after checking `need`.
pub struct Found {
    pub id: String,
    pub team_id: String,
    pub server_id: Option<String>,
    /// Whether its server joined over the outbound channel. False for one
    /// that joined the old way ([`NEEDS_UPDATE`]), or once it's removed.
    pub outbound: bool,
    pub state: String,
}

pub async fn find(s: &AppState, user: &User, id: &str, need: Need) -> ApiResult<Found> {
    // Within the user's teams only (rls.rs): another team's sandbox isn't there.
    let mut tx = crate::rls::begin(&s.db, user).await?;
    let row: Option<(String, Option<String>, bool, String)> = sqlx::query_as(
        "SELECT x.team_id, sv.id, coalesce(sv.outbound, false), x.state FROM pyo.sandboxes x
           LEFT JOIN pyo.sandbox_servers sv ON sv.id = x.server_id WHERE x.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let (team_id, server_id, outbound, state) = row.ok_or_else(|| ApiError::not_found("Sandbox"))?;
    require(&mut tx, user, &team_id, need).await?;
    tx.commit().await?;
    Ok(Found {
        id: id.to_owned(),
        team_id,
        server_id,
        outbound,
        state,
    })
}

impl Found {
    fn is_final(&self) -> bool {
        matches!(self.state.as_str(), "stopped" | "failed")
    }

    /// Why Pyo can't reach the sandbox's server now, if it can't: it
    /// ended, its server was removed, or its server needs an update.
    fn unreachable(&self) -> Option<ApiError> {
        if self.is_final() {
            return Some(ApiError::conflict(format!(
                "The sandbox {} has ended.",
                self.id
            )));
        }
        if self.server_id.is_none() {
            return Some(ApiError::conflict("The sandbox's server was removed."));
        }
        if !self.outbound {
            return Some(ApiError::conflict(NEEDS_UPDATE));
        }
        None
    }

    /// The server's daemon, and the server's id, while the sandbox lives.
    pub fn daemon(&self) -> ApiResult<(daemon::Daemon, String)> {
        if let Some(e) = self.unreachable() {
            return Err(e);
        }
        let server = self.server_id.clone().unwrap_or_default();
        Ok((daemon::Daemon::new(&server), server))
    }
}

/// One sandbox for `getSandbox`, with a fresh `connection` when the caller
/// may use it and it lives. Null otherwise, and `connectionNote` says why.
pub async fn get(s: &AppState, user: &User, id: &str) -> ApiResult<Value> {
    let f = find(s, user, id, Need::Read).await?;
    let mut v = view(s, user, &f).await?;
    let mut c = s.db.acquire().await?;
    let may_use = require(&mut c, user, &f.team_id, Need::Use).await;
    drop(c);
    let (conn, note) = match (may_use, &f.server_id) {
        (Err(e), _) => (None, e.message),
        (Ok(()), _) if f.is_final() => (None, "The sandbox has ended.".into()),
        (Ok(()), Some(server)) if f.outbound => (
            Some(connection(s, id, &f.team_id, server).await?),
            String::new(),
        ),
        (Ok(()), Some(_)) => (None, NEEDS_UPDATE.into()),
        (Ok(()), None) => (None, "The sandbox's server was removed.".into()),
    };
    v["connection"] = json!(conn);
    if conn.is_none() {
        v["connectionNote"] = json!(note);
    }
    Ok(v)
}

async fn view(s: &AppState, user: &User, f: &Found) -> ApiResult<Value> {
    let teams = [f.team_id.clone()];
    let mut tx = crate::rls::begin(&s.db, user).await?;
    let v = sandbox_views(&mut *tx, &teams, Some(&f.id), false).await?;
    tx.commit().await?;
    v.into_iter()
        .next()
        .ok_or_else(|| ApiError::not_found("Sandbox"))
}

/// Deletes a sandbox. When its server can't be reached, it's marked
/// stopping and the runner tries again. The server also ends it when its
/// lifetime runs out.
pub async fn delete(s: &AppState, user: &User, id: &str) -> ApiResult<Value> {
    let f = find(s, user, id, Need::Use).await?;
    if f.is_final() {
        return view(s, user, &f).await;
    }
    let mut c = s.db.acquire().await?;
    // Its server was removed: nothing is left to end.
    if f.server_id.is_none() {
        end(&mut c, id, "stopped", None).await?;
        return view(s, user, &f).await;
    }
    let (d, _) = f.daemon()?;
    sqlx::query("UPDATE pyo.sandboxes SET state = 'stopping' WHERE id = $1 AND state NOT IN ('stopped', 'failed')")
        .bind(id)
        .execute(&mut *c)
        .await?;
    match d.command(&DaemonCommand::Delete { id: id.to_owned() }).await {
        Ok(_) => end(&mut c, id, "stopped", None).await?,
        Err(e) if e.code == ErrorCode::NotFound => end(&mut c, id, "stopped", None).await?,
        Err(e) => {
            tracing::warn!(%id, error = %e, "sandbox delete: the server didn't answer, trying again later")
        }
    }
    view(s, user, &f).await
}

/// Gives a sandbox another name. Its id stays, so nothing that uses it
/// breaks. Also once it has ended.
pub async fn rename(s: &AppState, user: &User, id: &str, name: &str) -> ApiResult<Value> {
    let name = names::check(name).map_err(ApiError::bad_request)?;
    let f = find(s, user, id, Need::Use).await?;
    sqlx::query("UPDATE pyo.sandboxes SET name = $2 WHERE id = $1")
        .bind(id)
        .bind(&name)
        .execute(&s.db)
        .await?;
    view(s, user, &f).await
}

pub async fn pause(s: &AppState, user: &User, id: &str) -> ApiResult<Value> {
    lifecycle(s, user, id, |id| DaemonCommand::Pause { id }).await
}

pub async fn resume(s: &AppState, user: &User, id: &str) -> ApiResult<Value> {
    lifecycle(s, user, id, |id| DaemonCommand::Resume { id }).await
}

/// The sandbox ends `ttl` from now instead, or never ("none"), within the
/// team's longest.
pub async fn extend(s: &AppState, user: &User, id: &str, ttl: Option<&Value>) -> ApiResult<Value> {
    let ttl_secs = parse_ttl_value(ttl)?;
    let f = find(s, user, id, Need::Use).await?;
    let mut c = s.db.acquire().await?;
    let lim = limits::load(&mut c, &f.team_id).await?;
    limits::check_ttl(&lim, ttl_secs).map_err(ApiError::forbidden)?;
    drop(c);
    lifecycle(s, user, id, move |id| DaemonCommand::SetTtl {
        id,
        ttl_secs,
    })
    .await
}

/// Changes a running sandbox's size. Left-out fields stay. The disk only
/// grows, while the sandbox runs. New CPUs or memory restart it on the same
/// disk: its files stay, its processes end. Within the team's limits.
pub async fn resize(
    s: &AppState,
    user: &User,
    id: &str,
    cpus: Option<u32>,
    memory_mib: Option<u32>,
    disk_mib: Option<u32>,
) -> ApiResult<Value> {
    let f = find(s, user, id, Need::Use).await?;
    let (d, server) = f.daemon()?;
    let mut c = s.db.acquire().await?;
    let capability: Option<Value> =
        sqlx::query_scalar("SELECT capability FROM pyo.sandbox_servers WHERE id = $1")
            .bind(&server)
            .fetch_optional(&mut *c)
            .await?
            .flatten();
    let cap: proto::CapabilityReport = capability
        .and_then(|c| serde_json::from_value(c).ok())
        .unwrap_or_default();
    if !cap.resize {
        return Err(ApiError::conflict(
            "Resizing needs a newer sandbox server. Update the sandbox's server first.",
        ));
    }
    let spec: Value = sqlx::query_scalar("SELECT spec FROM pyo.sandboxes WHERE id = $1")
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
    let old: SandboxSpec = serde_json::from_value(spec).map_err(|e| {
        tracing::warn!(%id, error = %e, "a sandbox's stored spec doesn't parse");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Pyo couldn't read the sandbox's size.",
        )
    })?;
    let mut new = old.clone();
    new.cpus = cpus.unwrap_or(old.cpus);
    new.memory_mib = memory_mib.unwrap_or(old.memory_mib);
    new.disk_mib = disk_mib.unwrap_or(old.disk_mib);
    new.validate().map_err(ApiError::bad_request)?;
    if new.disk_mib < old.disk_mib {
        return Err(ApiError::bad_request(format!(
            "The disk can only grow. It has {} MiB.",
            old.disk_mib
        )));
    }
    let lim = limits::load(&mut c, &f.team_id).await?;
    let used = limits::in_use(&mut c, &f.team_id).await?;
    limits::check_resize(&lim, &used, &old, &new).map_err(ApiError::forbidden)?;
    drop(c);
    let st = d
        .sandbox(&DaemonCommand::Resize {
            id: id.to_owned(),
            cpus,
            memory_mib,
            disk_mib,
        })
        .await
        .map_err(daemon_error)?;
    let mut c = s.db.acquire().await?;
    save_status(&mut c, &st).await?;
    save_size(&mut c, &st).await?;
    view(s, user, &f).await
}

/// Keeps the size the daemon reports in the sandbox's spec, which lists
/// and team limits read.
async fn save_size(db: &mut PgConnection, st: &SandboxStatus) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE pyo.sandboxes SET spec = spec || jsonb_build_object('cpus', $2::int, 'memoryMib', $3::int, 'diskMib', $4::int)
          WHERE id = $1",
    )
    .bind(&st.id)
    .bind(st.cpus as i32)
    .bind(st.memory_mib as i32)
    .bind(st.disk_mib as i32)
    .execute(db)
    .await?;
    Ok(())
}

async fn lifecycle(
    s: &AppState,
    user: &User,
    id: &str,
    cmd: impl FnOnce(String) -> DaemonCommand,
) -> ApiResult<Value> {
    let f = find(s, user, id, Need::Use).await?;
    let (d, _) = f.daemon()?;
    let st = d.sandbox(&cmd(id.to_owned())).await.map_err(daemon_error)?;
    let mut c = s.db.acquire().await?;
    save_status(&mut c, &st).await?;
    view(s, user, &f).await
}

/// Opens a sandbox port on its server's edge proxy and returns its URL. A
/// public port answers anyone. A private one needs a sandbox token, which
/// a browser can bring once as `?pyo_token=`.
pub async fn open_port(
    s: &AppState,
    user: &User,
    id: &str,
    port: u16,
    public: bool,
) -> ApiResult<Value> {
    if port == 0 {
        return Err(ApiError::bad_request("The port must be 1 to 65535."));
    }
    let f = find(s, user, id, Need::Use).await?;
    let (d, server) = f.daemon()?;
    let capability: Option<Value> =
        sqlx::query_scalar("SELECT capability FROM pyo.sandbox_servers WHERE id = $1")
            .bind(&server)
            .fetch_optional(&s.db)
            .await?
            .flatten();
    let cap: proto::CapabilityReport = capability
        .and_then(|c| serde_json::from_value(c).ok())
        .unwrap_or_default();
    let Some(url) = cap.port_url(id, port) else {
        return Err(ApiError::conflict(
            "The sandbox's server has no edge proxy, so its ports can't be reached from outside yet. Reach the port from inside the sandbox with exec.",
        ));
    };
    let st = d
        .sandbox(
            &DaemonCommand::OpenPort {
                id: id.to_owned(),
                port,
                public,
            },
        )
        .await
        .map_err(daemon_error)?;
    let mut c = s.db.acquire().await?;
    save_status(&mut c, &st).await?;
    Ok(json!({ "url": url, "port": port, "public": public }))
}

/// Stops serving a sandbox port on its server's edge proxy. Closing a port
/// that isn't open is fine.
pub async fn close_port(s: &AppState, user: &User, id: &str, port: u16) -> ApiResult<Value> {
    if port == 0 {
        return Err(ApiError::bad_request("The port must be 1 to 65535."));
    }
    let f = find(s, user, id, Need::Use).await?;
    let (d, _) = f.daemon()?;
    let st = d
        .sandbox(
            &DaemonCommand::ClosePort {
                id: id.to_owned(),
                port,
            },
        )
        .await
        .map_err(daemon_error)?;
    let mut c = s.db.acquire().await?;
    save_status(&mut c, &st).await?;
    Ok(json!({ "port": port, "closed": true }))
}

/// A new client token for a sandbox: the SDK asks before the old one runs
/// out.
pub async fn token(s: &AppState, user: &User, id: &str) -> ApiResult<Connection> {
    let f = find(s, user, id, Need::Use).await?;
    let (_, server) = f.daemon()?;
    connection(s, id, &f.team_id, &server).await
}

// ── Servers and templates ──────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddServer {
    /// The team whose server it is. Left out: the installation's, which
    /// every team may use (the installation's admin, in the dashboard).
    #[serde(default)]
    pub team_id: Option<String>,
    /// Its name in Pyo and on your tailnet: lowercase letters, digits and
    /// dashes.
    pub name: String,
    /// A domain whose wildcard points at the server, like sbx.example.com.
    /// Sandbox ports are then served at `<port>-<sandbox>.<domain>` on
    /// ports 80 and 443. Pyo gets the certificate for `*.<domain>` when the
    /// team's Cloudflare connection covers the domain
    /// (`issueSandboxServerCertificate`). Otherwise it goes in
    /// /etc/pyo-sandbox/edge on the server.
    #[serde(default)]
    pub edge_domain: Option<String>,
    /// A new id you choose, for a form that shows the command as it's
    /// filled in: `sbs_` then 4 to 40 lowercase letters, digits, dashes or
    /// underscores. Ask again with the same id to rename the server or
    /// change its edge domain until it joins: its older codes stop
    /// working and the answer has a new command. A server added this way
    /// that never joins is removed a day after its last code runs out,
    /// unless `keepSandboxServer` or `resetSandboxServerAccess` kept it.
    #[serde(default)]
    pub id: Option<String>,
}

/// An edge domain as given, lowercase with no trailing dot. None when blank.
fn edge_domain(d: Option<&str>) -> ApiResult<Option<String>> {
    let d = d
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if d.is_empty() {
        return Ok(None);
    }
    let tld = d.rsplit('.').next().unwrap_or_default();
    if !crate::util::hostname(&d)
        || d.split('.').any(|l| l.starts_with('-') || l.ends_with('-'))
        || !tld.starts_with(|c: char| c.is_ascii_lowercase())
    {
        return Err(ApiError::bad_request(format!(
            "\"{d}\" isn't a domain, like sbx.example.com."
        )));
    }
    Ok(Some(d))
}

/// Why a hosted Pyo takes no sandbox servers at its door: they join over
/// HTTPS there (outbound.rs).
pub const NOT_ON_CLOUD: &str = "Pyo Cloud adds sandbox servers with createSandboxJoinCode.";

/// A sandbox server Pyo makes at a cloud provider fetches its details at
/// Pyo's tailnet door (cloud/bootstrap.rs). A hosted Pyo that isn't on a
/// tailnet (Pyo Cloud, which is on no team's) has no door, whatever the
/// team's Tailscale, so it says that before anything about Tailscale. A
/// self-hosted Pyo goes on to ask for Tailscale first.
fn hosted_door(hosted: bool, door: &str, api: Option<&str>) -> ApiResult<()> {
    if hosted && (door.is_empty() || api.is_none()) {
        return Err(ApiError::conflict(NOT_ON_CLOUD));
    }
    Ok(())
}

/// Adds a sandbox server, or makes a new code for one that hasn't joined
/// yet: its row, a one-time code and the command to run on it. It joins
/// and gets its work over the outbound channel (outbound.rs `add`), on a
/// self-hosted Pyo. A hosted one adds them with `createSandboxJoinCode`.
pub async fn add_server(s: &AppState, user: &User, req: AddServer) -> ApiResult<Value> {
    crate::util::require_dns_label(&req.name, "Server name")?;
    let edge = edge_domain(req.edge_domain.as_deref())?;
    if crate::hosted() {
        return Err(ApiError::conflict(NOT_ON_CLOUD));
    }
    let signer = outbound::signer::get()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, outbound::NO_SIGNER))?;
    let at = outbound::Where::now();
    let ask = outbound::Add {
        team: req.team_id.as_deref(),
        name: &req.name,
        edge,
        id: req.id.as_deref(),
    };
    let j = outbound::add(s, signer.as_ref(), user, ask, &at).await?;
    let base = crate::join::scripts_url_before_tailnet();
    let command = j.command(&base, crate::join::SandboxFiles::current());
    let teams: Vec<String> = req.team_id.iter().cloned().collect();
    let server = server_views(&mut *s.db.acquire().await?, &teams, Some(&j.server_id))
        .await?
        .into_iter()
        .next();
    Ok(json!({
        "server": server,
        "command": command,
        "expiresAt": j.expires_at,
    }))
}

/// Ends a sandbox server's sandboxes in Pyo's records and forgets the
/// server. Its daemon isn't told: see [`remove_server`]. The number of
/// sandboxes that ended.
pub async fn forget_server(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    why: &str,
) -> sqlx::Result<usize> {
    let live: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM pyo.sandboxes WHERE server_id = $1 AND state NOT IN ('stopped', 'failed')",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    for x in &live {
        end(tx, x, "stopped", Some(why)).await?;
    }
    sqlx::query("DELETE FROM pyo.sandbox_servers WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(live.len())
}

/// Removes a sandbox server: Pyo forgets it and its sandboxes. The daemon
/// stays installed on the server until `sandbox.sh --uninstall` runs
/// there. One Pyo made at a cloud
/// provider is deleted there too, which takes `confirm` (409 with the
/// monthly cost that stops until then).
///
/// `draft`: only takes back a server that never joined, as the Add sandbox
/// server form does when it's left. One that joined is left alone, and
/// the answer says so (`removed: false`, `joined: true`).
pub async fn remove_server(
    s: &AppState,
    user: &User,
    id: &str,
    confirm: bool,
    draft: bool,
) -> ApiResult<Value> {
    let row: Option<(Option<String>, String, bool)> =
        sqlx::query_as("SELECT team_id, name, draft FROM pyo.sandbox_servers WHERE id = $1")
            .bind(id)
            .fetch_optional(&s.db)
            .await?;
    let Some((team_id, name, was_draft)) = row else {
        // Taken back already: the form may ask twice as it's left.
        if draft {
            return Ok(json!({ "ok": true, "removed": false, "joined": false, "stopped": 0, "deleting": false }));
        }
        return Err(ApiError::not_found("Sandbox server"));
    };
    let mut tx = s.db.begin().await?;
    match &team_id {
        Some(t) => require(&mut tx, user, t, Need::Manage).await?,
        None => require_install_admin(user)?,
    }
    if draft {
        let removed = outbound::discard_draft(&mut tx, id).await?;
        // A server someone added by name and took back is in the
        // activity, as its adding was. The form's own drafts never were.
        if removed
            && !was_draft
            && let Some(t) = &team_id
        {
            crate::ops::log_activity(
                &mut tx,
                t,
                &user.name,
                "sandbox.server",
                "info",
                &format!("Removed the sandbox server {name}"),
                json!({ "kind": "sandboxServer", "id": id, "label": name }),
                json!({}),
            )
            .await?;
        }
        tx.commit().await?;
        return Ok(json!({ "ok": true, "removed": removed, "joined": !removed, "stopped": 0, "deleting": false }));
    }
    let cloud: Option<(String, f64, String)> = sqlx::query_as(
        "SELECT id, monthly, currency FROM pyo.cloud_servers
          WHERE sandbox_server_id = $1 AND state NOT IN ('deleted', 'removing') ORDER BY created_at DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((_, monthly, currency)) = &cloud
        && !confirm
    {
        return Err(ApiError::needs_confirm(format!(
            "Deletes {name} at Hetzner. {} a month stops.",
            crate::ops::money(currency, *monthly)
        )));
    }
    // Its daemon isn't told: its keys and commands go with its row, and it
    // stops at its next request. Its sandboxes end at their lifetime, or
    // with `sandbox.sh --uninstall` there.
    let stopped = forget_server(&mut tx, id, "Its sandbox server was removed.").await?;
    // Off the tailnet and deleted at the provider by cloud/mod.rs `tick`.
    if let Some((cloud_id, _, _)) = &cloud {
        sqlx::query("UPDATE pyo.cloud_servers SET state = 'removing', error = NULL, sign_command = NULL, updated_at = now() WHERE id = $1")
            .bind(cloud_id)
            .execute(&mut *tx)
            .await?;
        crate::cloud::bootstrap::forget(&mut tx, cloud_id).await?;
    }
    if let Some(t) = &team_id {
        let title = if cloud.is_some() {
            format!("Deleting the sandbox server {name} at Hetzner")
        } else {
            format!("Removed the sandbox server {name}")
        };
        crate::ops::log_activity(
            &mut tx,
            t,
            &user.name,
            "sandbox.server",
            "info",
            &title,
            json!({ "kind": "sandboxServer", "id": id, "label": name }),
            json!({}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(json!({ "ok": true, "removed": true, "stopped": stopped, "deleting": cloud.is_some() }))
}

/// Keeps a server the Add sandbox server form made, after the form is
/// left ("Finish later"): it stays until it's removed, with Reset access
/// for a new command. Fine for a server that's kept already.
pub async fn keep_server(s: &AppState, user: &User, id: &str) -> ApiResult<Value> {
    let row: Option<(Option<String>, String)> =
        sqlx::query_as("SELECT team_id, name FROM pyo.sandbox_servers WHERE id = $1")
            .bind(id)
            .fetch_optional(&s.db)
            .await?;
    let (team_id, name) = row.ok_or_else(|| ApiError::not_found("Sandbox server"))?;
    let mut tx = s.db.begin().await?;
    match &team_id {
        Some(t) => require(&mut tx, user, t, Need::Manage).await?,
        None => require_install_admin(user)?,
    }
    let kept = outbound::keep(&mut tx, id).await?;
    if kept && let Some(t) = &team_id {
        outbound::log_added(&mut tx, t, &user.name, id, &name).await?;
    }
    tx.commit().await?;
    Ok(json!({ "ok": true }))
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddCloudServer {
    /// The team whose server it is: its cloud provider connection pays.
    pub team_id: String,
    /// Its name in Pyo, on your tailnet and at the provider: lowercase
    /// letters, digits and dashes.
    pub name: String,
    /// "hetzner" (the default).
    #[serde(default)]
    pub provider: Option<String>,
    /// A location's `name` from getCloudOptions ("fsn1").
    pub location: String,
    /// A server type's `name` from getCloudOptions ("cx23").
    pub server_type: String,
    /// A domain whose wildcard points at the server, as for
    /// `addSandboxServer`.
    #[serde(default)]
    pub edge_domain: Option<String>,
    /// Your OpenSSH public key, to sign in to it over your tailnet.
    #[serde(default)]
    pub ssh_key: Option<String>,
    /// Without it the answer is 409 with the monthly price.
    #[serde(default)]
    pub confirm: bool,
}

/// Makes a sandbox server at a cloud provider: its row (joining), and the
/// server, which joins the tailnet on its first boot and runs sandbox.sh
/// with a one-time code. Cloud servers have no KVM, so it runs gVisor.
pub async fn add_cloud_server(s: &AppState, user: &User, req: AddCloudServer) -> ApiResult<Value> {
    crate::util::require_dns_label(&req.name, "Server name")?;
    let edge = edge_domain(req.edge_domain.as_deref())?;
    if !matches!(req.provider.as_deref(), None | Some("hetzner")) {
        return Err(ApiError::bad_request("The provider is \"hetzner\"."));
    }
    let ssh_key = match req
        .ssh_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        Some(k) if crate::cloud::valid_ssh_key(k) => Some(k.to_owned()),
        Some(_) => {
            return Err(ApiError::bad_request(
                "Paste an OpenSSH public key on one line, like the contents of ~/.ssh/id_ed25519.pub.",
            ));
        }
        None => None,
    };
    let mut tx = s.db.begin().await?;
    require(&mut tx, user, &req.team_id, Need::Manage).await?;
    let door = crate::deploy::registry_push();
    let api = crate::web::tailnet_api_url();
    hosted_door(crate::hosted(), &door, api.as_deref())?;
    // It fetches its details at the door, then joins over the outbound
    // channel like any new sandbox server.
    let (false, Some(api)) = (door.is_empty(), api) else {
        return Err(ApiError::conflict(
            "Pyo's server isn't on your tailnet yet. Try again in a minute.",
        ));
    };
    if !s.sealer.enabled() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "This installation has no PYO_SECRET_KEY, so it can't sign sandbox tokens.",
        ));
    }
    let command_keys = outbound::signer::get()
        .map(|x| x.public_keys())
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, outbound::NO_SIGNER))?;
    // One Pyo makes at a cloud provider still joins a tailnet.
    let (via, pyo_url) =
        outbound::self_hosted_reach(&s.db, Some(&req.team_id), &outbound::Where::now())
            .await?
            .on_tailnet()?;
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pyo.sandbox_servers WHERE team_id = $1 AND name = $2)",
    )
    .bind(&req.team_id)
    .bind(&req.name)
    .fetch_one(&mut *tx)
    .await?;
    if taken {
        return Err(ApiError::conflict(
            "A sandbox server has that name already.",
        ));
    }
    let p = crate::cloud::provider(&s.db, &req.team_id).await?;
    let catalog = crate::cloud::catalog(&s.db, &req.team_id).await?;
    let monthly = catalog.pick(&req.location, &req.server_type)?;
    let price = crate::ops::money(&catalog.currency, monthly);
    if !req.confirm {
        return Err(ApiError::needs_confirm(format!(
            "{} costs {price} a month at Hetzner ({} in {}, before VAT).",
            req.name, req.server_type, req.location
        )));
    }
    let id = crate::ids::new_id("sbs");
    sqlx::query(
        "INSERT INTO pyo.sandbox_servers (id, team_id, name, state, created_by, edge_domain, via_cluster, outbound, pyo_url)
         VALUES ($1, $2, $3, 'joining', $4, $5, $6, true, $7)",
    )
    .bind(&id)
    .bind(&req.team_id)
    .bind(&req.name)
    .bind(&user.name)
    .bind(&edge)
    .bind(&via)
    .bind(&pyo_url)
    .execute(&mut *tx)
    .await?;
    let ts_key = crate::tailscale::join_key(
        s,
        &via,
        &format!("Pyo: sandbox server {}", req.name),
        "a sandbox server",
    )
    .await?;
    // It's on the tailnet before it asks. Its join code comes with the
    // details, made when it asks (cloud/bootstrap.rs).
    // A development build's sandbox.sh and files are its commit's.
    let files = crate::join::SandboxFiles::current();
    let base = files.script_base(crate::join::scripts_url(Some(&crate::join::friendly(&api))));
    let (flag, value) = files.arg();
    let mut args: Vec<(&str, Option<String>)> = vec![
        ("--pyo-url", Some(pyo_url)),
        ("--command-key", Some(command_keys)),
        ("--server", Some(id.clone())),
        ("--name", Some(req.name.clone())),
        (flag, Some(value)),
    ];
    if let Some(d) = &edge {
        args.push(("--edge-domain", Some(d.clone())));
    }
    let material = crate::cloud::bootstrap::Material::new(format!("{base}/sandbox.sh"), &args);
    let cloud_id = crate::ids::new_id("cs");
    let made = crate::ops::make_cloud_server(
        s,
        &p,
        crate::ops::CloudNew {
            id: &cloud_id,
            team_id: &req.team_id,
            owner: crate::cloud::Owner::Sandbox(&id),
            name: &req.name,
            location: &req.location,
            server_type: &req.server_type,
            monthly,
            currency: &catalog.currency,
            first: false,
            builder: false,
            tailscale_key: &ts_key,
            material,
            ssh_key: ssh_key.as_deref(),
            by: &user.name,
        },
        &mut tx,
    )
    .await?;
    crate::ops::log_activity(
        &mut tx,
        &req.team_id,
        &user.name,
        "sandbox.server",
        "info",
        &format!(
            "Creating the sandbox server {} at Hetzner ({}, {price} a month)",
            req.name, req.server_type
        ),
        json!({ "kind": "sandboxServer", "id": id, "label": req.name }),
        json!({ "cloudServerId": cloud_id }),
    )
    .await?;
    tx.commit().await?;
    let server = server_views(
        &mut *s.db.acquire().await?,
        std::slice::from_ref(&req.team_id),
        Some(&id),
    )
    .await?
    .into_iter()
    .next();
    Ok(json!({ "server": server, "cloudServer": made }))
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateTemplate {
    /// The team whose template it is. Left out: the installation's (its
    /// admin, in the dashboard).
    #[serde(default)]
    pub team_id: Option<String>,
    /// Lowercase letters, digits, dashes, dots and underscores, like
    /// "node-22".
    pub name: String,
    /// The OCI image it's made from, like "node:22", or an image in Pyo's
    /// registry, like "registry.<tailnet>.ts.net/acme/app/api:1".
    pub image: String,
}

/// Records a sandbox template made from an OCI image and has every sandbox
/// server that may use it make it (see [`templates`]).
pub async fn create_template(s: &AppState, user: &User, req: CreateTemplate) -> ApiResult<Value> {
    if !proto::is_template_name(&req.name) {
        return Err(ApiError::bad_request(
            "A template name is lowercase letters, digits, dashes, dots and underscores, like node-22.",
        ));
    }
    if let Some(b) = base::by_name(&req.name) {
        return Err(ApiError::conflict(format!(
            "{} is Pyo's built-in sandbox template. Pick another name.",
            b.name
        )));
    }
    let image = req.image.trim();
    if image.is_empty() || image.len() > 512 || image.contains(char::is_whitespace) {
        return Err(ApiError::bad_request("Give the image, like node:22."));
    }
    let mut tx = s.db.begin().await?;
    match &req.team_id {
        Some(t) => require(&mut tx, user, t, Need::Use).await?,
        None => require_install_add(user)?,
    }
    let id = crate::ids::new_id("stp");
    sqlx::query(
        "INSERT INTO pyo.sandbox_templates (id, team_id, name, source, state, created_by) VALUES ($1, $2, $3, $4, 'pending', $5)",
    )
    .bind(&id)
    .bind(&req.team_id)
    .bind(&req.name)
    .bind(json!({ "kind": "image", "image": image }))
    .bind(&user.name)
    .execute(&mut *tx)
    .await
    .map_err(|e| match e.as_database_error().and_then(|d| d.code()) {
        Some(c) if c == "23505" => ApiError::conflict("There's a sandbox template with that name already."),
        _ => e.into(),
    })?;
    tx.commit().await?;
    tokio::spawn(templates::push(s.clone(), id.clone()));
    let teams: Vec<String> = req.team_id.iter().cloned().collect();
    Ok(template_views_live(s, &teams, Some(&id))
        .await?
        .into_iter()
        .next()
        .unwrap_or_default())
}

/// Deletes a sandbox template, and has the servers delete their copies.
/// Refused while sandboxes run from it.
pub async fn delete_template(s: &AppState, user: &User, id: &str) -> ApiResult<Value> {
    let row: Option<(Option<String>, String, bool)> =
        sqlx::query_as("SELECT team_id, name, builtin FROM pyo.sandbox_templates WHERE id = $1")
            .bind(id)
            .fetch_optional(&s.db)
            .await?;
    let (team_id, name, builtin) = row.ok_or_else(|| ApiError::not_found("Sandbox template"))?;
    if builtin {
        return Err(ApiError::conflict(format!(
            "{name} is Pyo's built-in sandbox template, so it can't be deleted."
        )));
    }
    let mut tx = s.db.begin().await?;
    match &team_id {
        Some(t) => require(&mut tx, user, t, Need::Use).await?,
        None => require_install_admin(user)?,
    }
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pyo.sandboxes WHERE template_id = $1 AND state NOT IN ('stopped', 'failed')",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if live > 0 {
        return Err(ApiError::conflict(format!(
            "{live} sandboxes still run from {name}. Delete them first."
        )));
    }
    sqlx::query("DELETE FROM pyo.sandbox_templates WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tokio::spawn(templates::forget(s.clone(), id.to_owned()));
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command the server refused over the channel reads as the server
    /// said it, not as a refused token. A refused token still says so.
    #[test]
    fn a_refused_command_isnt_called_a_refused_token() {
        let why = format!("{}: it was changed after it was signed.", proto::outbound::COMMAND_REFUSED);
        let e = daemon_error(DaemonError::new(ErrorCode::Forbidden, why.clone()));
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(e.message, why);
        let e = daemon_error(DaemonError::new(ErrorCode::Forbidden, "Not this sandbox."));
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(e.message.starts_with("The sandbox server refused Pyo's token."));
    }

    /// Pyo Cloud is on no team's tailnet: adding a sandbox server says so,
    /// with or without the team's Tailscale, and never sends the team to
    /// set up Tailscale. A self-hosted Pyo goes on to its Tailscale checks.
    #[test]
    fn a_hosted_pyo_off_any_tailnet_takes_no_sandbox_servers() {
        let api = Some("https://pyo.tail0000.ts.net");
        let e = hosted_door(true, "", None).unwrap_err();
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(e.message, NOT_ON_CLOUD);
        assert!(e.message.contains("createSandboxJoinCode"));
        assert!(!e.message.contains("Tailscale"));
        assert!(hosted_door(true, "100.64.0.9:5006", None).is_err());
        assert!(hosted_door(true, "", api).is_err());
        assert!(hosted_door(true, "100.64.0.9:5006", api).is_ok());
        for (door, api) in [("", None), ("100.64.0.9:5006", api)] {
            assert!(hosted_door(false, door, api).is_ok(), "self-hosted");
        }
    }

    #[test]
    fn lifetimes() {
        assert_eq!(format_ttl(3600), "1h");
        assert_eq!(format_ttl(5400), "1h30m");
        assert_eq!(format_ttl(90), "1m30s");
        assert_eq!(format_ttl(0), "0s");
        assert_eq!(format_ttl(86400), "1d");
        assert_eq!(format_ttl(36 * 3600), "1d12h");
        assert_eq!(format_ttl(proto::MAX_TTL_SECS), "365d");
        assert_eq!(
            parse_ttl_value(None).unwrap(),
            Some(proto::DEFAULT_TTL_SECS)
        );
        assert_eq!(parse_ttl_value(Some(&json!("1h"))).unwrap(), Some(3600));
        assert_eq!(parse_ttl_value(Some(&json!(90))).unwrap(), Some(90));
        assert_eq!(
            parse_ttl_value(Some(&json!("2d"))).unwrap(),
            Some(2 * 86400)
        );
        assert_eq!(
            parse_ttl_value(Some(&json!("365d"))).unwrap(),
            Some(proto::MAX_TTL_SECS)
        );
        assert_eq!(
            parse_ttl_value(Some(&json!(proto::MAX_TTL_SECS))).unwrap(),
            Some(proto::MAX_TTL_SECS)
        );
        assert_eq!(parse_ttl_value(Some(&json!("none"))).unwrap(), None);
        assert!(parse_ttl_value(Some(&json!("366d"))).is_err());
        assert!(parse_ttl_value(Some(&json!(0))).is_err());
        assert!(parse_ttl_value(Some(&json!("soon"))).is_err());
        assert!(parse_ttl_value(Some(&json!(true))).is_err());
    }

    #[test]
    fn key_access_for_sandboxes() {
        use KeyAccess::*;
        for a in [Read, Deploy, Sandboxes, Full] {
            assert_eq!(key_refusal(a, Need::Read), None, "{a:?}");
        }
        assert_eq!(key_refusal(Sandboxes, Need::Use), None);
        assert_eq!(key_refusal(Full, Need::Use), None);
        assert!(key_refusal(Read, Need::Use).is_some());
        assert!(key_refusal(Deploy, Need::Use).is_some());
        assert_eq!(key_refusal(Full, Need::Manage), None);
        assert_eq!(
            key_refusal(Sandboxes, Need::Manage),
            Some("This API key can only use sandboxes.")
        );
    }

    #[test]
    fn daemon_errors_keep_their_meaning() {
        let e = daemon_error(DaemonError::new(ErrorCode::Runtime, "The sandbox couldn't restart."));
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(e.message, "The sandbox couldn't restart.");
        let e = daemon_error(DaemonError::new(ErrorCode::NoCapacity, "full"));
        assert_eq!(
            (e.status, e.message.as_str()),
            (StatusCode::SERVICE_UNAVAILABLE, "full")
        );
        let e = daemon_error(DaemonError::new(ErrorCode::Unauthorized, "bad"));
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR, "never the caller's 401");
        let e = daemon_error(DaemonError::new(ErrorCode::NotFound, "gone"));
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        let e = daemon_error(DaemonError::new(ErrorCode::PermissionDenied, "no"));
        assert_eq!(
            e.status,
            StatusCode::FORBIDDEN,
            "the sandbox's refusal is the caller's"
        );
    }

    #[test]
    fn edge_domains() {
        assert_eq!(edge_domain(None).unwrap(), None);
        assert_eq!(edge_domain(Some("  ")).unwrap(), None);
        assert_eq!(
            edge_domain(Some(" Sbx.Example.com. ")).unwrap().as_deref(),
            Some("sbx.example.com")
        );
        for bad in [
            "localhost",
            "sbx..example.com",
            "-a.example.com",
            "a.example.123",
            "https://a.b",
            "a.b/c",
        ] {
            assert!(edge_domain(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_create_without_a_team_takes_the_only_one() {
        assert_eq!(only_team(&["tm_a".into()], "teamId").unwrap(), "tm_a");
        assert!(
            only_team(&[], "teamId")
                .unwrap_err()
                .contains("aren't in any team")
        );
        let e = only_team(&["tm_a".into(), "tm_b".into()], "teamId").unwrap_err();
        assert!(e.starts_with("Pass teamId") && e.contains("2 teams"), "{e}");
        // The assistants' tool names its own argument.
        let e = only_team(&["tm_a".into(), "tm_b".into()], "team").unwrap_err();
        assert!(e.starts_with("Pass team:"), "{e}");
        let r: CreateSandbox = serde_json::from_value(json!({ "template": "node-22" })).unwrap();
        assert_eq!(r.team_id, None);
    }

    #[test]
    fn machine_mode_refuses_the_desktop() {
        assert!(machine_refusal(Some(&base::DESKTOP)).is_some());
        assert!(machine_refusal(Some(&base::BASE)).is_none());
        assert!(machine_refusal(None).is_none());
    }

    #[test]
    fn create_takes_the_sdk_shape() {
        let r: CreateSandbox = serde_json::from_value(json!({
            "teamId": "tm_one", "template": "node-22", "ttl": "1h", "memoryMib": 1024,
            "env": { "A": "b" }, "network": "none", "isolation": "vm", "labels": { "job": "x" },
        }))
        .unwrap();
        assert_eq!(r.network, Some(NetworkMode::None));
        assert_eq!(r.isolation, Some(Isolation::Vm));
        assert_eq!(r.name, None);
        assert!(!r.machine, "off when left out");
        let r: CreateSandbox =
            serde_json::from_value(json!({ "template": "base", "machine": true })).unwrap();
        assert!(r.machine);
        let r: CreateSandbox = serde_json::from_value(json!({ "name": "checkout tests" })).unwrap();
        assert_eq!(r.name.as_deref(), Some("checkout tests"));
        assert!(
            serde_json::from_value::<CreateSandbox>(
                json!({ "teamId": "t", "template": "x", "nope": 1 })
            )
            .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn a_rename_keeps_the_id_and_search_finds_names() {
        let db = PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        let s = e2e::test_state(db.clone());
        let run = crate::ids::random_string(8);
        let team = format!("tm_names{run}");
        let user = User {
            id: format!("usr_names{run}"),
            name: "Names".into(),
            email: format!("{run}@names.test"),
            timezone: "UTC".into(),
            is_admin: false,
            must_set_up: false,
            key: None,
        };
        sqlx::query(
            "INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, 'Names', '')",
        )
        .bind(&user.id)
        .bind(&user.email)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, 'Names', $1)")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $4, 'developer', 'active')")
            .bind(format!("mem_names{run}"))
            .bind(&team)
            .bind(&user.id)
            .bind(&user.email)
            .execute(&db)
            .await
            .unwrap();
        // One from before names (NULL), one named.
        let (old, named) = (format!("sbx_old{run}"), format!("sbx_named{run}"));
        for (id, name) in [(&old, None), (&named, Some("Checkout tests"))] {
            sqlx::query("INSERT INTO pyo.sandboxes (id, team_id, spec, state, created_by, expires_at, ended_at, name) VALUES ($1, $2, '{}', 'stopped', 'test', now(), now(), $3)")
                .bind(id)
                .bind(&team)
                .bind(name)
                .execute(&db)
                .await
                .unwrap();
        }
        let teams = [team.clone()];
        let all = sandbox_views(&db, &teams, None, false).await.unwrap();
        let name_of = |id: &str| {
            all.iter().find(|x| x["id"] == id).unwrap()["name"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(name_of(&old), names::generated(&old));
        assert_eq!(name_of(&named), "Checkout tests");

        let found = |q: &str| {
            let db = db.clone();
            let teams = teams.clone();
            let q = q.to_owned();
            async move {
                sandbox_views_matching(&db, &teams, None, false, Some(&q))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|x| x["id"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(found("CHECKOUT").await, std::slice::from_ref(&named));
        assert_eq!(
            found(&names::generated(&old)).await,
            std::slice::from_ref(&old),
            "a made-up name is found too"
        );
        assert_eq!(
            found(&format!("old{run}")).await,
            std::slice::from_ref(&old),
            "and the id"
        );
        assert!(found("nothing like it").await.is_empty());

        // A rename changes the name and keeps the id, also once it ended.
        let v = rename(&s, &user, &old, "  nightly build ").await.unwrap();
        assert_eq!(
            (v["id"].as_str(), v["name"].as_str()),
            (Some(old.as_str()), Some("nightly build"))
        );
        assert_eq!(found("nightly").await, std::slice::from_ref(&old));
        let e = rename(&s, &user, &old, "a/b").await.unwrap_err();
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        let e = rename(&s, &user, &old, " ").await.unwrap_err();
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        let e = rename(&s, &user, "sbx_nope", "x").await.unwrap_err();
        assert_eq!(e.status, StatusCode::NOT_FOUND);

        // Viewers can't.
        sqlx::query("UPDATE pyo.members SET role = 'viewer' WHERE team_id = $1")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        let e = rename(&s, &user, &old, "mine").await.unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        sqlx::query("DELETE FROM pyo.teams WHERE id = $1")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
    }

    /// Against a throwaway Postgres: the installation's servers and
    /// templates are every team's on a self-hosted Pyo, and nobody's on a
    /// hosted one, where Pyo's built-in templates stay and none of the
    /// installation's can be added.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn the_installations_servers_and_templates_are_shared_only_when_self_hosted() {
        let db = PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        let run = crate::ids::random_string(8);
        let team = format!("tm_shared{run}");
        sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, 'Shared', $1)")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        let (ours, installs) = (format!("sbs_ours{run}"), format!("sbs_inst{run}"));
        for (id, owner) in [(&ours, Some(&team)), (&installs, None)] {
            sqlx::query("INSERT INTO pyo.sandbox_servers (id, team_id, name, state, created_by) VALUES ($1, $2, $1, 'ready', 'test')")
                .bind(id)
                .bind(owner)
                .execute(&db)
                .await
                .unwrap();
        }
        let shared_template = format!("shared-{run}");
        sqlx::query("INSERT INTO pyo.sandbox_templates (id, team_id, name, source, state, created_by) VALUES ($1, NULL, $2, '{}', 'ready', 'test')")
            .bind(format!("stp_inst{run}"))
            .bind(&shared_template)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO pyo.sandbox_templates (id, team_id, name, source, state, created_by, builtin) VALUES ($1, NULL, $2, '{}', 'ready', 'test', true) ON CONFLICT DO NOTHING")
            .bind(base::BASE.id)
            .bind(base::BASE.name)
            .execute(&db)
            .await
            .unwrap();

        let mut tx = db.acquire().await.unwrap();
        let servers = |v: Vec<scheduler::Candidate>| {
            let mut ids: Vec<String> = v.into_iter().map(|c| c.id).collect();
            ids.retain(|i| i.ends_with(&run));
            ids.sort();
            ids
        };
        let mut both = vec![installs.clone(), ours.clone()];
        both.sort();
        assert_eq!(
            servers(candidates_on(&mut tx, &team, true).await.unwrap()),
            both
        );
        assert_eq!(
            servers(candidates_on(&mut tx, &team, false).await.unwrap()),
            vec![ours.clone()],
            "hosted: the team's own server only"
        );
        assert!(
            template_on(&mut tx, &team, &shared_template, true)
                .await
                .is_ok()
        );
        let e = template_on(&mut tx, &team, &shared_template, false)
            .await
            .err()
            .unwrap();
        assert_eq!(
            e.status,
            StatusCode::NOT_FOUND,
            "hosted: not the installation's"
        );
        assert!(
            template_on(&mut tx, &team, base::BASE.name, false)
                .await
                .is_ok(),
            "Pyo's built-in template stays"
        );

        let admin = User {
            id: "usr_admin".into(),
            name: "Admin".into(),
            email: "admin@shared.test".into(),
            timezone: "UTC".into(),
            is_admin: true,
            must_set_up: false,
            key: None,
        };
        assert!(install_add(&admin, true).is_ok());
        assert_eq!(
            install_add(&admin, false).unwrap_err().status,
            StatusCode::FORBIDDEN,
            "hosted: none of the installation's can be added"
        );

        drop(tx);
        sqlx::query("DELETE FROM pyo.sandbox_servers WHERE id = $1")
            .bind(&installs)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM pyo.sandbox_templates WHERE id = $1")
            .bind(format!("stp_inst{run}"))
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM pyo.teams WHERE id = $1")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
    }

    #[test]
    fn create_without_a_template_uses_base() {
        let r: CreateSandbox = serde_json::from_value(json!({})).unwrap();
        assert_eq!(r.template, None);
        assert_eq!(template_asked(r.template.as_deref()), "base");
        assert_eq!(template_asked(Some("  ")), "base");
        assert_eq!(template_asked(Some(" node-22 ")), "node-22");
    }
}
