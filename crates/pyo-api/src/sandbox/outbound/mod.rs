//! Sandbox servers that work over HTTPS: a hosted Pyo's (Pyo Cloud), which
//! is on no team's tailnet, so it can neither take their join at its
//! tailnet door nor call their daemons. See docs/cloud-sandbox-servers.md.
//!
//! 1. A team owner or admin makes a join code (`createSandboxJoinCode`):
//!    Pyo makes the server's row (joining, `outbound`), a one-time code
//!    (kept as its hash, 15 minutes, burnt on first use) and a single-use
//!    Tailscale key from the team's holder cluster, and shows one command.
//!    It carries Pyo's command key too.
//! 2. sandbox.sh joins the team's tailnet with the key and installs the
//!    daemon. The daemon makes an Ed25519 key and posts its public half
//!    with the code to `POST /api/sandbox-agent/v1/join` over HTTPS
//!    ([`join`]). Pyo checks the code and that the server is a `tag:pyo`
//!    machine of the team's tailnet, keeps the key and answers with the
//!    daemon's config.
//! 3. The daemon long-polls for its commands and posts their results and
//!    its report, every request signed with its key ([`channel`]). The key
//!    is good for a day and renewed at half that. **Reset access**
//!    ([`reset_access`]) revokes it and makes a new code for the same
//!    server. Removing the server deletes its keys.
//!
//! A self-hosted Pyo's servers work the same way from 0.51.1 ([`add`],
//! docs/cloud-sandbox-servers.md "Self-hosted"): its own signer
//! ([`signer::Local`]), its tailnet address or public address for the
//! daemon ([`self_hosted_reach`]), and the installation's servers (no
//! team) too. Servers that joined at its door before take no commands
//! from 0.52.0 (`super::NEEDS_UPDATE`) until **Update** ([`reset_access`])
//! moves them over.
//!
//! Tailscale is optional (docs/cloud-sandbox-servers.md "Without
//! Tailscale"). Nobody picks: each new join command is for a server on
//! the tailnet when there's a Tailscale for it, and for one without
//! (`relay` on its row) when there's none. Such a server joins with its
//! code alone, and browsers and SDKs reach its sandboxes through Pyo
//! (`super::relay`).
//!
//! The Add sandbox server form shows its command as it's filled in: it
//! adds the server with an id of its own, and asks again with that id as
//! its fields change ([`place`]). Such a server is a draft until it joins
//! or someone keeps it ([`keep`]). Leaving the form takes it back
//! ([`discard_draft`]), and a lost one is swept ([`sweep_drafts`]).

pub mod channel;
pub mod signer;
#[cfg(test)]
pub(crate) mod e2e;
#[cfg(test)]
mod self_hosted_tests;
#[cfg(test)]
pub(crate) mod tests;

use std::time::Duration;

use axum::http::StatusCode;
use pyo_proto::sandbox::{CapabilityReport, Runtime, outbound as wire};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use super::{Need, join};
use crate::{
    AppState, CommandSigner,
    auth::User,
    error::{ApiError, ApiResult},
    ids::sha256_hex,
    ratelimit::{self, Limit},
    secrets::Sealer,
};

/// A server key's lifetime. The daemon renews it at half that.
pub const KEY_HOURS: i32 = 24;
/// How long a key stays good once a new one replaced it.
pub const RENEWED_KEY_GRACE: Duration = Duration::from_secs(15 * 60);

/// Join codes a team makes: new servers, Reset access, and each change of
/// the Add sandbox server form, which asks again as its fields change.
pub const CODES_PER_TEAM: Limit = Limit {
    scope: "sandbox-join-codes:team",
    max: 120,
    window_secs: 60 * 60,
    backoff_cap_secs: 0,
};

/// Why a self-hosted Pyo can't take a server without Tailscale: such a
/// server reaches Pyo over the internet, and so do its sandboxes' clients.
pub const NO_HTTPS: &str =
    "Pyo has no HTTPS address this server can reach. Open the public dashboard or set up Tailscale, then add the server again.";
/// Why the form's id can't be used: its server joined already.
pub const JOINED_ALREADY: &str = "This sandbox server has joined already. Add another one.";
/// Why there's no join for a server here.
pub const SELF_HOSTED: &str = "This Pyo adds sandbox servers with addSandboxServer.";
/// Where a server that joined over HTTPS answers browsers and SDKs on the
/// team's tailnet: HTTPS on its tailnet name, with the certificate its
/// `tailscaled` gets (sandbox.sh).
pub const TAILNET_PORT: u16 = wire::TAILNET_PORT;

/// That address for a server's tailnet name (`sbx-1.tail1234.ts.net`).
pub fn tailnet_url(tailnet_name: &str) -> String {
    format!(
        "https://{}:{TAILNET_PORT}",
        tailnet_name.trim_end_matches('.')
    )
}

/// Why commands can't be signed.
pub const NO_SIGNER: &str = "Pyo has no key to sign sandbox server commands. PYO_SECRET_KEY isn't set, or the key didn't load when the API started (its log says why).";

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateJoinCode {
    /// The team whose server it is. With Tailscale on Integrations it
    /// joins the team's tailnet. Without, it joins with its code alone.
    pub team_id: String,
    /// Its name in Pyo: lowercase letters, digits and dashes. A server of
    /// that name that hasn't joined yet gets a new code.
    pub name: String,
    /// A domain whose wildcard points at the server, as for
    /// `addSandboxServer`.
    #[serde(default)]
    pub edge_domain: Option<String>,
    /// A new id you choose, as for `addSandboxServer`: `sbs_` then 4 to 40
    /// lowercase letters, digits, dashes or underscores. Ask again with
    /// the same id to rename the server or change its edge domain until
    /// it joins.
    #[serde(default)]
    pub id: Option<String>,
}

/// A server waiting to join, and what its command carries.
#[derive(Debug, Clone)]
pub struct Joining {
    pub server_id: String,
    /// None: the installation's server (self-hosted only).
    pub team_id: Option<String>,
    pub name: String,
    pub code: String,
    /// Empty for a server that joins without Tailscale.
    pub tailscale_key: String,
    /// It joins without Tailscale: its sandboxes' clients go through Pyo.
    pub relay: bool,
    /// The keys its commands are signed with (base64url, comma separated).
    pub command_keys: String,
    /// Where the daemon reaches Pyo.
    pub pyo_url: String,
    pub edge_domain: Option<String>,
    /// When the code runs out (ms since the epoch).
    pub expires_at: u64,
}

/// Single-quoted for the shell.
fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl Joining {
    /// The command that makes a machine this sandbox server: pyo-server's
    /// ([`Self::server_command`]), or sandbox.sh's
    /// ([`Self::script_command`]) when `PYO_SETUP_SCRIPTS` says so
    /// ([`crate::join::setup_scripts`]).
    pub fn command(&self, base: &str, files: crate::join::SandboxFiles) -> String {
        if crate::join::setup_scripts() {
            self.script_command(base, files)
        } else {
            self.server_command(base, files)
        }
    }

    /// What the server's token carries (docs/pyo-server.md, "What it
    /// carries"): sandbox.sh's flags, one field each.
    pub fn setup(&self) -> pyo_proto::setup::Sandbox {
        pyo_proto::setup::Sandbox {
            pyo_url: self.pyo_url.clone(),
            server_id: self.server_id.clone(),
            name: self.name.clone(),
            code: self.code.clone(),
            command_keys: self.command_keys.clone(),
            // None on a server that's on the tailnet already (Hetzner's).
            tailscale_key: (!self.relay && !self.tailscale_key.is_empty()).then(|| self.tailscale_key.clone()),
            relay: self.relay,
            edge_domain: self.edge_domain.clone(),
            expires_at: self.expires_at,
        }
    }

    /// pyo-server's bootstrap (server.sh) with `sandbox` and the server's
    /// token. `base` is where the scripts come from, as for
    /// [`Self::script_command`]. A development build adds `--dev-commit`,
    /// and a release fetched from a mirror `--version`
    /// ([`crate::join::SandboxFiles::server_arg`]).
    pub fn server_command(&self, base: &str, files: crate::join::SandboxFiles) -> String {
        let token = pyo_proto::setup::encode(pyo_proto::setup::Kind::Sandbox, &self.setup());
        crate::join::server_command(base, files, "sandbox", Some(&token), vec![])
    }

    /// sandbox.sh's command (its outbound mode: `--pyo-url` instead of
    /// `--pyo`), with `files`' flag: a release's `--version`, or a
    /// development build's `--dev-commit`. `base` is where the other
    /// scripts come from: a development build's sandbox.sh may come from
    /// elsewhere ([`crate::join::SandboxFiles::script_base`]). A server
    /// that joins without Tailscale gets `--no-tailscale` in place of its
    /// Tailscale key.
    pub fn script_command(&self, base: &str, files: crate::join::SandboxFiles) -> String {
        let (flag, value) = files.arg();
        let tailscale = if self.relay {
            "--no-tailscale".to_owned()
        } else {
            format!("--tailscale-key {}", q(&self.tailscale_key))
        };
        let mut c = format!(
            "curl -fsSL {}/sandbox.sh | bash -s -- --pyo-url {} --server {} --name {} --code {} {tailscale} --command-key {} {flag} {}",
            files.script_base(base.to_owned()),
            q(&self.pyo_url),
            q(&self.server_id),
            q(&self.name),
            q(&self.code),
            q(&self.command_keys),
            q(&value),
        );
        if let Some(d) = &self.edge_domain {
            c.push_str(&format!(" --edge-domain {}", q(d)));
        }
        c
    }
}

/// On a hosted Pyo: the cluster that makes the Tailscale key of a team's
/// new server, its holder, connected and with its tailnet read. None for
/// a team with no Tailscale, whose server joins without. A Tailscale
/// that's set up but can't hand out a key is an error, never a fallback.
async fn hosted_via(db: &PgPool, team_id: &str) -> ApiResult<Option<String>> {
    let Some(t) = crate::tailscale::team_tailnet(db, team_id).await? else {
        return Ok(None);
    };
    let Some(holder) = t.holder else {
        return Err(ApiError::bad_request(crate::tailscale::HOLDER_GONE));
    };
    if !t.holder_connected {
        return Err(ApiError::conflict(format!(
            "{} keeps your Tailscale and isn't connected.",
            t.holder_name
        )));
    }
    if t.suffix.is_none() {
        return Err(ApiError::conflict(
            "Pyo hasn't read your tailnet yet. Try again in a minute.",
        ));
    }
    Ok(Some(holder))
}

/// A new code for a server already in `tx`, and a Tailscale key from
/// `via` (empty with none: the server joins without Tailscale).
async fn code_and_key(
    s: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    via: Option<&str>,
    server_id: &str,
    name: &str,
) -> ApiResult<(String, String)> {
    let code = join::new_code();
    join::keep(tx, server_id, &code).await?;
    let key = match via {
        Some(holder) => {
            crate::tailscale::join_key(
                s,
                holder,
                &format!("Pyo: sandbox server {name}"),
                "a sandbox server",
            )
            .await?
        }
        None => String::new(),
    };
    Ok((code, key))
}

/// A server a new join command is for.
struct Place<'a> {
    /// None: the installation's (self-hosted only).
    team: Option<&'a str>,
    name: &'a str,
    edge: Option<&'a str>,
    /// The id the Add sandbox server form chose.
    id: Option<&'a str>,
    /// The cluster whose Tailscale makes its key. None: it joins without.
    via: Option<&'a str>,
    pyo_url: &'a str,
    by: &'a str,
}

/// The row of the server a new join command is for, and its id.
///
/// Without an id: a new server, or the one of that name that hasn't
/// joined yet.
///
/// With the form's id: a new server with that id, as a draft. Or, when a
/// server of the same owner has the id and never joined, that server with
/// the name and edge domain asked for now. The id of a server that joined
/// is refused, and another owner's reads as not found. A name is taken
/// when another server has it.
///
/// Either way the row says again how it joins (`relay`), where it reaches
/// Pyo and through which cluster.
async fn place(
    tx: &mut Transaction<'_, Postgres>,
    db: &PgPool,
    p: &Place<'_>,
) -> ApiResult<String> {
    let relay = p.via.is_none();
    let named: Option<(String, String)> = sqlx::query_as(
        "SELECT id, state FROM pyo.sandbox_servers WHERE coalesce(team_id, '') = coalesce($1, '') AND name = $2",
    )
    .bind(p.team)
    .bind(p.name)
    .fetch_optional(&mut **tx)
    .await?;
    let taken = || ApiError::conflict("A sandbox server has that name already.");
    let waits = |state: &str| state == "joining" || state == "refused";
    let Some(id) = p.id else {
        return match named {
            Some((id, state)) if waits(&state) => {
                sqlx::query(
                    "UPDATE pyo.sandbox_servers SET state = 'joining', error = NULL, edge_domain = $2, outbound = true,
                            relay = $3, draft = false, via_cluster = $4, pyo_url = $5, updated_at = now() WHERE id = $1",
                )
                .bind(&id)
                .bind(p.edge)
                .bind(relay)
                .bind(p.via)
                .bind(p.pyo_url)
                .execute(&mut **tx)
                .await?;
                Ok(id)
            }
            Some(_) => Err(taken()),
            None => {
                let id = crate::ids::new_id("sbs");
                insert(tx, &id, p, false).await?;
                Ok(id)
            }
        };
    };
    if !crate::ids::valid_client_id(id, "sbs") {
        return Err(ApiError::bad_request("A sandbox server id is sbs_ and 4 to 40 lowercase letters, digits, dashes or underscores."));
    }
    // Whoever has the id, in any team: read outside the request's own.
    let has: Option<(Option<String>, bool, String)> = sqlx::query_as(
        "SELECT team_id, joined_at IS NOT NULL, state FROM pyo.sandbox_servers WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    if named.as_ref().is_some_and(|(other, _)| other != id) {
        // Another owner's id says nothing more than that.
        return Err(match &has {
            Some((team, ..)) if team.as_deref() != p.team => ApiError::not_found("Sandbox server"),
            _ => taken(),
        });
    }
    match has {
        None => insert(tx, id, p, true).await?,
        Some((team, ..)) if team.as_deref() != p.team => {
            return Err(ApiError::not_found("Sandbox server"));
        }
        Some((_, joined, state)) if joined || !waits(&state) => {
            return Err(ApiError::conflict(JOINED_ALREADY));
        }
        Some(_) => {
            // Still not joined, now that the row is ours.
            let n = sqlx::query(
                "UPDATE pyo.sandbox_servers SET name = $2, state = 'joining', error = NULL, edge_domain = $3, outbound = true,
                        relay = $4, via_cluster = $5, pyo_url = $6, updated_at = now()
                  WHERE id = $1 AND joined_at IS NULL AND state IN ('joining', 'refused')",
            )
            .bind(id)
            .bind(p.name)
            .bind(p.edge)
            .bind(relay)
            .bind(p.via)
            .bind(p.pyo_url)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if n == 0 {
                return Err(ApiError::conflict(JOINED_ALREADY));
            }
        }
    }
    Ok(id.to_owned())
}

/// A new server's row, waiting to join.
async fn insert(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    p: &Place<'_>,
    draft: bool,
) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO pyo.sandbox_servers (id, team_id, name, state, created_by, edge_domain, outbound, relay, draft, via_cluster, pyo_url)
         VALUES ($1, $2, $3, 'joining', $4, $5, true, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(p.team)
    .bind(p.name)
    .bind(p.by)
    .bind(p.edge)
    .bind(p.via.is_none())
    .bind(draft)
    .bind(p.via)
    .bind(p.pyo_url)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// "Added the sandbox server", in the team's activity. A draft's is
/// written once it's kept or joins, with the name it has then.
pub(crate) async fn log_added(
    tx: &mut Transaction<'_, Postgres>,
    team: &str,
    by: &str,
    id: &str,
    name: &str,
) -> ApiResult<()> {
    crate::ops::log_activity(
        tx,
        team,
        by,
        "sandbox.server",
        "info",
        &format!("Added the sandbox server {name}"),
        json!({ "kind": "sandboxServer", "id": id, "label": name }),
        json!({}),
    )
    .await?;
    Ok(())
}

fn expires_at() -> u64 {
    pyo_proto::now_ms() as u64 + join::CODE_TTL.as_millis() as u64
}

/// Adds a team's sandbox server that joins over HTTPS, or makes a new code
/// for one that hasn't joined yet. With the form's `id`, see [`place`].
pub async fn create_join_code(
    s: &AppState,
    signer: &dyn CommandSigner,
    user: &User,
    req: CreateJoinCode,
) -> ApiResult<Joining> {
    crate::util::require_dns_label(&req.name, "Server name")?;
    let edge = super::edge_domain(req.edge_domain.as_deref())?;
    let mut tx = crate::rls::begin(&s.db, user).await?;
    super::require(&mut tx, user, &req.team_id, Need::Manage).await?;
    if !s.sealer.enabled() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "This installation has no PYO_SECRET_KEY, so it can't sign sandbox tokens.",
        ));
    }
    let command_keys = signer.public_keys();
    if command_keys.trim().is_empty() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, NO_SIGNER));
    }
    // A new server is a server about to join: the team's plan says.
    crate::check_add_server(&mut tx, &req.team_id).await?;
    let via = hosted_via(&s.db, &req.team_id).await?;
    ratelimit::take(&s.db, &[(CODES_PER_TEAM, req.team_id.as_str())]).await?;
    let id = place(
        &mut tx,
        &s.db,
        &Place {
            team: Some(&req.team_id),
            name: &req.name,
            edge: edge.as_deref(),
            id: req.id.as_deref(),
            via: via.as_deref(),
            pyo_url: &s.config.agent_api_url,
            by: &user.name,
        },
    )
    .await?;
    let (code, tailscale_key) = code_and_key(s, &mut tx, via.as_deref(), &id, &req.name).await?;
    if req.id.is_none() {
        log_added(&mut tx, &req.team_id, &user.name, &id, &req.name).await?;
    }
    tx.commit().await?;
    Ok(Joining {
        server_id: id,
        team_id: Some(req.team_id),
        name: req.name,
        code,
        tailscale_key,
        relay: via.is_none(),
        command_keys,
        pyo_url: s.config.agent_api_url.clone(),
        edge_domain: edge,
        expires_at: expires_at(),
    })
}

/// Reset access: the server's keys stop working at once, its waiting
/// commands fail, and it joins again with a new code. Its sandboxes keep
/// their records.
///
/// On a self-hosted Pyo it's **Update** too, for a server that joined at
/// the door before: a command that moves it to this channel. It takes no
/// commands until it runs there (`super::NEEDS_UPDATE`). Its sandboxes
/// keep running.
///
/// The new command says again how the server joins: on the tailnet when
/// there's a Tailscale for it now, else without. So it moves a server
/// onto the tailnet once its team has Tailscale, and back. A draft the
/// form made is kept from here on: someone came back for its command.
pub async fn reset_access(
    s: &AppState,
    signer: &dyn CommandSigner,
    user: &User,
    id: &str,
    mode: &Mode,
) -> ApiResult<Joining> {
    let hosted = matches!(mode, Mode::Hosted);
    // The installation's servers show to everyone (row security), and
    // others' don't: not found.
    let mut tx = crate::rls::begin(&s.db, user).await?;
    // Its team, name, whether it's outbound, its edge domain, whether
    // it's still the form's draft, and whether it ever joined.
    type Row = (Option<String>, String, bool, Option<String>, bool, bool);
    let row: Option<Row> = sqlx::query_as(
        "SELECT team_id, name, outbound, edge_domain, draft, joined_at IS NOT NULL FROM pyo.sandbox_servers WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let (team, name, outbound, edge, draft, joined) =
        row.ok_or_else(|| ApiError::not_found("Sandbox server"))?;
    if hosted && (!outbound || team.is_none()) {
        return Err(ApiError::conflict(
            "Only a sandbox server that joined over HTTPS has access to reset.",
        ));
    }
    match &team {
        Some(t) => {
            super::require(&mut tx, user, t, Need::Manage).await?;
            // One that never joined is still a server about to join.
            if !joined {
                crate::check_add_server(&mut tx, t).await?;
            }
        }
        None => {
            super::require_install_admin(user)?;
            // Its row is no team's to change: outside the scope.
            tx.rollback().await?;
            tx = s.db.begin().await?;
        }
    }
    if !s.sealer.enabled() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "This installation has no PYO_SECRET_KEY, so it can't sign sandbox tokens.",
        ));
    }
    let command_keys = signer.public_keys();
    if command_keys.trim().is_empty() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, NO_SIGNER));
    }
    let Reach { via, pyo_url } = match (mode, &team) {
        (Mode::SelfHosted(at), _) => self_hosted_reach(&s.db, team.as_deref(), at).await?,
        (Mode::Hosted, Some(t)) => Reach {
            via: hosted_via(&s.db, t).await?,
            pyo_url: s.config.agent_api_url.clone(),
        },
        (Mode::Hosted, None) => return Err(ApiError::not_found("Sandbox server")),
    };
    let relay = via.is_none();
    let limit_key = signer::claims_team(team.as_deref()).to_owned();
    ratelimit::take(&s.db, &[(CODES_PER_TEAM, limit_key.as_str())]).await?;
    if outbound {
        revoke(&mut tx, id, "Its access was reset.").await?;
        sqlx::query("UPDATE pyo.sandbox_servers SET state = 'joining', error = NULL, updated_at = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    // A server that joined at the door keeps its cluster until it joins
    // here. One without takes the key's.
    sqlx::query(
        "UPDATE pyo.sandbox_servers SET via_cluster = CASE WHEN outbound THEN $2 ELSE coalesce(via_cluster, $2) END,
                pyo_url = $3, relay = $4, draft = false WHERE id = $1",
    )
    .bind(id)
    .bind(&via)
    .bind(&pyo_url)
    .bind(relay)
    .execute(&mut *tx)
    .await?;
    let (code, tailscale_key) = code_and_key(s, &mut tx, via.as_deref(), id, &name).await?;
    if let Some(t) = &team {
        if draft {
            log_added(&mut tx, t, &user.name, id, &name).await?;
        }
        let title = if outbound {
            format!("Reset the access of the sandbox server {name}")
        } else {
            format!("Made the command that updates the sandbox server {name}")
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
    s.wake(id).await;
    Ok(Joining {
        server_id: id.to_owned(),
        team_id: team,
        name,
        code,
        tailscale_key,
        relay,
        command_keys,
        pyo_url,
        edge_domain: edge,
        expires_at: expires_at(),
    })
}

// ── Self-hosted ────────────────────────────────────────────────────────────

/// Why a team's server on a tailnet of its own can't reach Pyo.
pub const NOT_REACHABLE: &str =
    "Pyo isn't reachable from your team's tailnet. Turn on Public dashboard on the Tailscale card, then add the server again.";
/// Why there's no address on Pyo's tailnet yet.
pub const NOT_ON_TAILNET: &str = "Pyo's server isn't on your tailnet yet. Try again in a minute.";

/// Which Pyo this is, for the calls that differ.
#[derive(Debug, Clone)]
pub enum Mode {
    /// Pyo Cloud: its build's signer, `PYO_AGENT_API_URL`, team servers.
    Hosted,
    /// A self-hosted Pyo, and where it answers.
    SelfHosted(Where),
}

impl Mode {
    pub fn now() -> Mode {
        if crate::hosted() {
            Mode::Hosted
        } else {
            Mode::SelfHosted(Where::now())
        }
    }
}

/// Where a self-hosted Pyo answers, for [`pick_pyo_url`].
#[derive(Debug, Clone, Default)]
pub struct Where {
    /// Its full name on its tailnet.
    pub pyo_name: Option<String>,
    /// Pyo on its tailnet: `https://<name>`, or `http://<IP>:8000`.
    pub tailnet_api: Option<String>,
    /// Its public HTTPS address, when it has one.
    pub public: Option<String>,
}

impl Where {
    pub fn now() -> Where {
        let a = crate::web::addresses();
        Where {
            pyo_name: a.tailnet.clone().or(a.host_name.clone()),
            tailnet_api: crate::web::tailnet_api_url(),
            public: std::env::var("PYO_PUBLIC_API_URL")
                .ok()
                .filter(|u| !u.trim().is_empty())
                .or_else(|| a.public.as_ref().map(|h| format!("https://{h}"))),
        }
    }
}

/// The tailnet suffix of a full tailnet name: `tail1234.ts.net` of
/// `pyo.tail1234.ts.net`.
fn suffix_of(name: &str) -> Option<String> {
    let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
    name.split_once('.').map(|(_, s)| s.to_owned()).filter(|s| s.contains('.'))
}

/// Where a self-hosted Pyo's new sandbox server reaches it, first of:
/// Pyo's tailnet address when the server joins Pyo's own tailnet (its
/// tailnet's suffix is Pyo's, or unknown), else Pyo's public HTTPS
/// address. `pyo_name`: Pyo's full name on its tailnet. `tailnet_api`:
/// Pyo on its tailnet (`https://<name>`, or `http://<IP>:8000`).
pub fn pick_pyo_url(
    server_suffix: Option<&str>,
    pyo_name: Option<&str>,
    tailnet_api: Option<&str>,
    public: Option<&str>,
) -> Result<String, &'static str> {
    let pyo_suffix = pyo_name.and_then(suffix_of);
    let ours = match (server_suffix, pyo_suffix.as_deref()) {
        (Some(a), Some(b)) => a.trim().trim_end_matches('.').eq_ignore_ascii_case(b),
        _ => true,
    };
    let public = public
        .map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| u.starts_with("https://") && u.len() > "https://".len());
    match (ours, tailnet_api, public) {
        (true, Some(api), _) => Ok(api.trim().trim_end_matches('/').to_owned()),
        (_, _, Some(p)) => Ok(p.to_owned()),
        (true, None, None) => Err(NOT_ON_TAILNET),
        (false, _, None) => Err(NOT_REACHABLE),
    }
}

/// Pyo's public HTTPS address, when it has one.
fn public_https(at: &Where) -> Option<String> {
    at.public
        .as_deref()
        .map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| u.starts_with("https://") && u.len() > "https://".len())
        .map(str::to_owned)
}

/// How a new server joins and reaches Pyo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    /// The cluster whose Tailscale makes its key (`via_cluster`). None: it
    /// joins without Tailscale, and its clients go through Pyo.
    pub via: Option<String>,
    /// Where the daemon reaches Pyo.
    pub pyo_url: String,
}

impl Reach {
    /// For a server that still needs Tailscale (one Pyo makes at a cloud
    /// provider): its cluster and Pyo's address, or why not.
    pub fn on_tailnet(self) -> ApiResult<(String, String)> {
        match self.via {
            Some(via) => Ok((via, self.pyo_url)),
            None => Err(ApiError::bad_request(crate::tailscale::NEEDED)),
        }
    }
}

/// A self-hosted Pyo's server with no Tailscale for it: it reaches Pyo
/// at its public HTTPS address, as its sandboxes' clients do.
pub(crate) fn without_tailscale(at: &Where) -> ApiResult<Reach> {
    let pyo_url = public_https(at).ok_or_else(|| ApiError::conflict(NO_HTTPS))?;
    Ok(Reach { via: None, pyo_url })
}

/// For a self-hosted Pyo's server of `team` (None: the installation's):
/// the cluster whose Tailscale makes its key, and where the daemon
/// reaches Pyo ([`pick_pyo_url`]). With no Tailscale for it at all (the
/// team has none and neither has the cluster Pyo runs on), it joins
/// without, at Pyo's public HTTPS address, or not at all ([`NO_HTTPS`]).
pub async fn self_hosted_reach(db: &PgPool, team: Option<&str>, at: &Where) -> ApiResult<Reach> {
    let Some(via) = crate::tailscale::team_key_cluster(db, team).await? else {
        return without_tailscale(at);
    };
    let via_team: Option<String> =
        sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
            .bind(&via)
            .fetch_optional(db)
            .await?;
    let suffix = match via_team {
        Some(t) => crate::tailscale::team_tailnet(db, &t).await?.and_then(|t| t.suffix),
        None => None,
    };
    let pyo_url = pick_pyo_url(
        suffix.as_deref(),
        at.pyo_name.as_deref(),
        at.tailnet_api.as_deref(),
        at.public.as_deref(),
    )
    .map_err(ApiError::conflict)?;
    Ok(Reach { via: Some(via), pyo_url })
}

/// A self-hosted Pyo's new server, as asked.
#[derive(Debug, Clone)]
pub struct Add<'a> {
    /// None: the installation's, its admin's.
    pub team: Option<&'a str>,
    pub name: &'a str,
    pub edge: Option<String>,
    /// The id the Add sandbox server form chose ([`place`]).
    pub id: Option<&'a str>,
}

/// A self-hosted Pyo's new sandbox server (`addSandboxServer`), or a new
/// code for one that hasn't joined yet: a team's, or the installation's.
/// It joins over the channel. With the form's `id`, see [`place`].
pub async fn add(
    s: &AppState,
    signer: &dyn CommandSigner,
    user: &User,
    ask: Add<'_>,
    at: &Where,
) -> ApiResult<Joining> {
    let Add { team, name, edge, id } = ask;
    let mut tx = s.db.begin().await?;
    match team {
        Some(t) => super::require(&mut tx, user, t, Need::Manage).await?,
        None => super::require_install_add(user)?,
    }
    if !s.sealer.enabled() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "This installation has no PYO_SECRET_KEY, so it can't sign sandbox tokens.",
        ));
    }
    let command_keys = signer.public_keys();
    if command_keys.trim().is_empty() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, NO_SIGNER));
    }
    let Reach { via, pyo_url } = self_hosted_reach(&s.db, team, at).await?;
    ratelimit::take(&s.db, &[(CODES_PER_TEAM, signer::claims_team(team))]).await?;
    let server_id = place(
        &mut tx,
        &s.db,
        &Place {
            team,
            name,
            edge: edge.as_deref(),
            id,
            via: via.as_deref(),
            pyo_url: &pyo_url,
            by: &user.name,
        },
    )
    .await?;
    let (code, tailscale_key) = code_and_key(s, &mut tx, via.as_deref(), &server_id, name).await?;
    if let Some(t) = team
        && id.is_none()
    {
        log_added(&mut tx, t, &user.name, &server_id, name).await?;
    }
    tx.commit().await?;
    Ok(Joining {
        server_id,
        team_id: team.map(str::to_owned),
        name: name.to_owned(),
        code,
        tailscale_key,
        relay: via.is_none(),
        command_keys,
        pyo_url,
        edge_domain: edge,
        expires_at: expires_at(),
    })
}

// ── Drafts ─────────────────────────────────────────────────────────────────

/// How long a draft nobody kept stays once its last code ran out.
pub const DRAFT_DAYS: i32 = 1;

/// Takes back a server that never joined, as the Add sandbox server form
/// does when it's left: whether it's gone. One that joined is left alone,
/// even when it joined a moment ago. A server Pyo is making at a cloud
/// provider isn't a draft.
pub async fn discard_draft(tx: &mut Transaction<'_, Postgres>, id: &str) -> sqlx::Result<bool> {
    let gone = sqlx::query(
        "DELETE FROM pyo.sandbox_servers s
          WHERE s.id = $1 AND s.joined_at IS NULL AND s.state IN ('joining', 'refused')
            AND NOT EXISTS (SELECT 1 FROM pyo.cloud_servers c WHERE c.sandbox_server_id = s.id)",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(gone == 1)
}

/// Keeps a draft: the form's "Finish later". It stays until it's removed,
/// with Reset access for a new command. Whether it was a draft.
pub async fn keep(conn: &mut PgConnection, id: &str) -> sqlx::Result<bool> {
    let n = sqlx::query("UPDATE pyo.sandbox_servers SET draft = false, updated_at = now() WHERE id = $1 AND draft")
        .bind(id)
        .execute(conn)
        .await?
        .rows_affected();
    Ok(n == 1)
}

/// From the sandbox runner: drafts whose form went away without taking
/// them back (a crash, a lost request). Only a server the form made, that
/// never joined, that nobody kept, that has no cloud server, and whose
/// last code ran out more than [`DRAFT_DAYS`] ago. A server added any
/// other way is never swept.
pub async fn sweep_drafts(db: &PgPool) -> sqlx::Result<()> {
    let gone: Vec<String> = sqlx::query_scalar(
        "DELETE FROM pyo.sandbox_servers s
          WHERE s.draft AND s.joined_at IS NULL AND s.state IN ('joining', 'refused')
            AND s.created_at < now() - make_interval(days => $1)
            AND NOT EXISTS (SELECT 1 FROM pyo.cloud_servers c WHERE c.sandbox_server_id = s.id)
            AND NOT EXISTS (SELECT 1 FROM pyo.sandbox_join_codes j
                             WHERE j.server_id = s.id AND j.expires_at > now() - make_interval(days => $1))
          RETURNING s.id",
    )
    .bind(DRAFT_DAYS)
    .fetch_all(db)
    .await?;
    for id in gone {
        tracing::info!(server = %id, "sandbox server draft left behind: removed");
    }
    Ok(())
}

/// The server's keys stop working, and its commands that wait or are out
/// fail with `why`.
pub async fn revoke(conn: &mut PgConnection, server_id: &str, why: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE pyo.sandbox_server_keys SET revoked_at = now() WHERE server_id = $1 AND revoked_at IS NULL")
        .bind(server_id)
        .execute(&mut *conn)
        .await?;
    channel::fail_open(conn, server_id, why).await
}

// ── The join ───────────────────────────────────────────────────────────────

/// Why a join was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// As on a self-hosted Pyo's door.
    Door(join::Refusal),
    /// It asked with a key that isn't an Ed25519 public key.
    BadKey,
    /// It's on another tailnet than its team's.
    OtherTailnet,
    /// The team's tailnet doesn't list it as one of Pyo's machines yet.
    /// The code still works: the daemon asks again in a few seconds.
    NotSeen,
}

impl Refusal {
    pub fn status(&self) -> StatusCode {
        match self {
            Refusal::Door(join::Refusal::NoRuntime(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            Refusal::BadKey => StatusCode::BAD_REQUEST,
            Refusal::NotSeen => StatusCode::CONFLICT,
            _ => StatusCode::FORBIDDEN,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Refusal::Door(r) => r.message(),
            Refusal::BadKey => "That isn't an Ed25519 public key.".into(),
            Refusal::OtherTailnet => {
                "This server isn't on your team's tailnet. Join it with the key in the command.".into()
            }
            Refusal::NotSeen => {
                "Your tailnet doesn't list this server yet. The server asks again every 5 seconds.".into()
            }
        }
    }

    fn error(&self) -> ApiError {
        ApiError::new(self.status(), self.message())
    }
}

/// A code as found, before it's burnt.
#[derive(Debug, sqlx::FromRow)]
struct Found {
    server_id: String,
    expired: bool,
    used: bool,
    state: Option<String>,
    team_id: Option<String>,
    outbound: Option<bool>,
    /// Where it reaches Pyo, as its command said. On a server that joined
    /// at the door: set by **Update**, which lets it move here.
    pyo_url: Option<String>,
    /// The team whose tailnet its key came from.
    tailnet_team: Option<String>,
    suffix: Option<String>,
    machines: Option<Value>,
    /// It joins without Tailscale, as its command said.
    relay: Option<bool>,
    /// The Add sandbox server form made it, and nobody kept it yet.
    draft: Option<bool>,
    name: Option<String>,
    created_by: Option<String>,
}

impl Found {
    /// Whether the server may join now: an outbound server that waits for
    /// it, or (self-hosted) one that joined at the door before and has
    /// its **Update** command. A hosted Pyo's server always has a team.
    fn joinable(&self, hosted: bool) -> bool {
        let state = self.state.as_deref();
        let ok = match self.outbound {
            Some(true) => state == Some("joining"),
            Some(false) => !hosted && self.pyo_url.is_some() && state.is_some_and(|s| s != "refused"),
            None => false,
        };
        ok && (self.team_id.is_some() || !hosted)
    }
}

/// A full tailnet name, `<host>.<suffix>`, on the team's tailnet.
fn on_tailnet(tailnet_name: &str, suffix: &str) -> bool {
    let name = tailnet_name.trim().trim_end_matches('.').to_ascii_lowercase();
    let suffix = suffix.trim().trim_end_matches('.').to_ascii_lowercase();
    match name.strip_suffix(&suffix).and_then(|h| h.strip_suffix('.')) {
        Some(host) => {
            !suffix.is_empty()
                && !host.is_empty()
                && !host.contains('.')
                && host.len() <= 63
                && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }
        None => false,
    }
}

/// Whether the team's tailnet lists `hostname` among Pyo's machines
/// (`tag:pyo`), as its holder last synced them.
fn listed(machines: Option<&Value>, hostname: &str) -> bool {
    let want = hostname.trim();
    !want.is_empty()
        && machines
            .and_then(Value::as_array)
            .is_some_and(|m| {
                m.iter()
                    .any(|x| x["hostname"].as_str().is_some_and(|h| h.eq_ignore_ascii_case(want)))
            })
}

/// Checks a found code against the ask: Ok when it may join now. Every
/// refusal but [`Refusal::NotSeen`] burns the code. A server that joins
/// without Tailscale has no tailnet to be checked against: its code, its
/// key and what it can run are all there is.
fn check(f: &Found, ask: &wire::JoinRequest, hosted: bool) -> Result<(), Refusal> {
    if f.used {
        return Err(Refusal::Door(join::Refusal::Used));
    }
    if f.expired {
        return Err(Refusal::Door(join::Refusal::Expired));
    }
    if f.server_id != ask.server_id {
        return Err(Refusal::Door(join::Refusal::WrongServer));
    }
    if !f.joinable(hosted) {
        return Err(Refusal::Door(join::Refusal::Gone));
    }
    if !pyo_proto::agentauth::valid_public_key(&ask.public_key) {
        return Err(Refusal::BadKey);
    }
    let relay = f.relay == Some(true);
    if !relay && !join::tailnet_address(ask.address.trim()) {
        return Err(Refusal::Door(join::Refusal::BadAddress));
    }
    if let Some(c) = &ask.capability
        && c.runtime == Runtime::None
    {
        return Err(Refusal::Door(join::Refusal::NoRuntime(c.summary())));
    }
    if relay {
        return Ok(());
    }
    let Some(suffix) = f.suffix.as_deref() else {
        return Err(Refusal::NotSeen);
    };
    if !on_tailnet(&ask.tailnet_name, suffix) {
        return Err(Refusal::OtherTailnet);
    }
    if !listed(f.machines.as_ref(), &ask.hostname) {
        return Err(Refusal::NotSeen);
    }
    Ok(())
}

/// Burns a code. False when it was burnt already.
async fn burn(conn: &mut PgConnection, hash: &str) -> sqlx::Result<bool> {
    Ok(sqlx::query("UPDATE pyo.sandbox_join_codes SET used_at = now() WHERE code_hash = $1 AND used_at IS NULL")
        .bind(hash)
        .execute(conn)
        .await?
        .rows_affected()
        == 1)
}

/// A new key for a server, good for [`KEY_HOURS`]: its id, and when it ends
/// (ms since the epoch).
pub(crate) async fn add_key(
    conn: &mut PgConnection,
    server_id: &str,
    team_id: Option<&str>,
    public_key: &str,
) -> sqlx::Result<(String, i64)> {
    let id = crate::ids::new_id("sbsk");
    let not_after: i64 = sqlx::query_scalar(
        "INSERT INTO pyo.sandbox_server_keys (id, server_id, team_id, public_key, expires_at)
         VALUES ($1, $2, $3, $4, now() + make_interval(hours => $5))
         RETURNING (extract(epoch FROM expires_at) * 1000)::bigint",
    )
    .bind(&id)
    .bind(server_id)
    .bind(team_id)
    .bind(public_key.trim())
    .bind(KEY_HOURS)
    .fetch_one(conn)
    .await?;
    Ok((id, not_after))
}

/// Checks a join and registers the server's key: the daemon's config, or
/// why not. `command_keys`: the keys its commands are signed with.
/// `pyo_url`: where the daemon reaches Pyo, unless its row says.
pub async fn join(
    db: &PgPool,
    sealer: &Sealer,
    command_keys: &str,
    pyo_url: &str,
    hosted: bool,
    ask: &wire::JoinRequest,
) -> ApiResult<wire::JoinAnswer> {
    let fits = |s: &str| {
        !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    let code = ask.code.trim();
    if !fits(&ask.server_id)
        || code.is_empty()
        || code.len() > 256
        || ask.hostname.len() > 253
        || ask.tailnet_name.len() > 253
    {
        return Err(ApiError::bad_request(
            "Ask with a server, a code, a key and the server's tailnet address and names.",
        ));
    }
    if command_keys.trim().is_empty() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, NO_SIGNER));
    }
    let limits = [
        (join::WRONG_CODE_ALL, "all"),
        (join::WRONG_CODE_SERVER, ask.server_id.as_str()),
    ];
    ratelimit::take(db, &limits).await?;
    let hash = sha256_hex(code);
    let found: Option<Found> = sqlx::query_as(
        "SELECT c.server_id, c.expires_at <= now() AS expired, c.used_at IS NOT NULL AS used,
                s.state, s.team_id, s.outbound, s.pyo_url, t.team_id AS tailnet_team, t.suffix, t.machines,
                s.relay, s.draft, s.name, s.created_by
           FROM pyo.sandbox_join_codes c
           LEFT JOIN pyo.sandbox_servers s ON s.id = c.server_id
           LEFT JOIN pyo.clusters vc ON vc.id = s.via_cluster AND NOT $2
           LEFT JOIN pyo.team_tailscale t ON t.team_id = coalesce(vc.team_id, s.team_id)
          WHERE c.code_hash = $1",
    )
    .bind(&hash)
    .bind(hosted)
    .fetch_optional(db)
    .await?;
    let Some(found) = found else {
        tracing::warn!(server = %ask.server_id, "sandbox server join refused: unknown code");
        return Err(Refusal::Door(join::Refusal::Unknown).error());
    };
    // A code Pyo made: not a guess.
    for (l, k) in &limits {
        let _ = ratelimit::forgive(db, l, k).await;
    }
    if let Err(r) = check(&found, ask, hosted) {
        tracing::warn!(server = %ask.server_id, "sandbox server join refused: {r:?}");
        match &r {
            Refusal::NotSeen => {
                if let Some(team) = &found.tailnet_team {
                    let _ = crate::tailscale::refresh_machines(db, team).await;
                }
            }
            Refusal::Door(join::Refusal::Used) => {}
            _ => {
                let mut c = db.acquire().await?;
                burn(&mut c, &hash).await?;
                if let Refusal::Door(join::Refusal::NoRuntime(why)) = &r {
                    sqlx::query(
                        "UPDATE pyo.sandbox_servers SET state = 'refused', error = $2, capability = $3, updated_at = now()
                          WHERE id = $1 AND state = 'joining' AND outbound",
                    )
                    .bind(&found.server_id)
                    .bind(why)
                    .bind(json!(ask.capability))
                    .execute(&mut *c)
                    .await?;
                }
            }
        }
        return Err(r.error());
    }
    let team = found.team_id.clone();
    let claims_team = signer::claims_team(team.as_deref()).to_owned();
    let keys = super::keys::verifying_keys(db, sealer).await?;
    let mut tx = db.begin().await?;
    if !burn(&mut tx, &hash).await? {
        return Err(Refusal::Door(join::Refusal::Used).error());
    }
    // Still waiting for it, in the same team, now that the code is ours,
    // and whether it ever joined.
    let still: Option<bool> = sqlx::query_scalar(
        "SELECT joined_at IS NOT NULL FROM pyo.sandbox_servers WHERE id = $1 AND team_id IS NOT DISTINCT FROM $2
            AND ((outbound AND state = 'joining') OR (NOT outbound AND NOT $3 AND pyo_url IS NOT NULL AND state <> 'refused'))
            FOR UPDATE",
    )
    .bind(&found.server_id)
    .bind(&team)
    .bind(hosted)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(joined_before) = still else {
        tx.commit().await?;
        return Err(Refusal::Door(join::Refusal::Gone).error());
    };
    // A new server joins the team now: its plan may have changed since the
    // code was made. Refused, the code isn't burnt and works once it allows.
    if !joined_before && let Some(t) = &team {
        crate::check_add_server(&mut tx, t).await?;
    }
    // One server, one daemon: a new join ends the keys before it.
    revoke(&mut tx, &found.server_id, "The server joined again.").await?;
    let (key_id, not_after) =
        add_key(&mut tx, &found.server_id, team.as_deref(), &ask.public_key).await?;
    // Without Tailscale it has no tailnet address or name: whatever it
    // sent isn't kept, and its daemon listens nowhere.
    let relay = found.relay == Some(true);
    let (address, tailnet_name) = if relay {
        (None, None)
    } else {
        (
            Some(ask.address.trim().to_owned()),
            Some(ask.tailnet_name.trim().trim_end_matches('.').to_ascii_lowercase()),
        )
    };
    // A server that joined at the door before works over this channel
    // from now on, and takes commands again. A draft is a server now.
    sqlx::query(
        "UPDATE pyo.sandbox_servers SET address = $2, tailnet_name = $3, capability = coalesce($4, capability),
                outbound = true, draft = false, joined_at = now(), error = NULL, updated_at = now() WHERE id = $1",
    )
    .bind(&found.server_id)
    .bind(&address)
    .bind(&tailnet_name)
    .bind(ask.capability.as_ref().map(|c: &CapabilityReport| json!(c)))
    .execute(&mut *tx)
    .await?;
    if found.draft == Some(true)
        && let Some(t) = &team
    {
        let by = found.created_by.as_deref().unwrap_or("pyo");
        let name = found.name.as_deref().unwrap_or(&found.server_id);
        log_added(&mut tx, t, by, &found.server_id, name).await?;
    }
    tx.commit().await?;
    tracing::info!(server = %found.server_id, team = %claims_team, key = %key_id, relay, "sandbox server joined over HTTPS");
    let listen = address.as_deref().unwrap_or_default();
    let mut config = join::daemon_config(&found.server_id, listen, ask.jail_uid, ask.jail_gid, &keys);
    config["outbound"] = json!({
        "pyoUrl": found.pyo_url.as_deref().filter(|u| !u.is_empty()).unwrap_or(pyo_url),
        "teamId": claims_team,
        "tailnetName": tailnet_name.as_deref().unwrap_or_default(),
    });
    if relay {
        config["outbound"]["relay"] = json!(true);
    }
    Ok(wire::JoinAnswer {
        server_id: found.server_id,
        team_id: claims_team,
        key_id,
        not_after,
        command_keys: command_keys.to_owned(),
        config,
    })
}
