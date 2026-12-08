//! The sandbox loop, on one worker at a time: every [`TICK`] it sweeps the
//! servers' channels, keeps Pyo's templates, ends sandboxes past their
//! lifetime (the daemons end them too, so they end on time while Pyo is
//! down) and retries deletes. Each server posts its report over its
//! channel ([`apply_in`] keeps servers and sandboxes in step with it and
//! meters usage per minute, and [`delete_strays`] ends what the server
//! still runs that Pyo has ended). It does nothing, not even take its lock,
//! until the first sandbox server exists.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use pyo_proto::sandbox::{DaemonCommand, ErrorCode, Runtime, SandboxState, ServerReport};
use serde_json::json;
use sqlx::PgPool;

use super::{daemon::Daemon, end, save_status};
use crate::AppState;

pub const TICK: Duration = Duration::from_secs(15);
/// A server whose report is this old is unreachable.
pub const UNREACHABLE_SECS: i64 = 60;
/// A sandbox past its lifetime by this much is ended by Pyo.
const GRACE_SECS: i64 = 30;
/// A sandbox still creating after this long failed. Its create may first
/// wait for its server to make `base` ([`super::firstuse::LIMIT`]).
const CREATE_TIMEOUT_SECS: i64 = super::firstuse::LIMIT.as_secs() as i64 + 120;

pub async fn runner(s: AppState) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if s.stopping() {
            return;
        }
        match any_servers(&s.db).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                tracing::warn!(error = %e, "sandboxes: couldn't check for sandbox servers");
                continue;
            }
        }
        let db = s.db.clone();
        crate::bg::as_leader(&db, crate::bg::LOCK_SANDBOXES, || async {
            if let Err(e) = round(&s).await {
                tracing::warn!(error = %format!("{e:#}"), "sandboxes: a round failed");
            }
        })
        .await;
    }
}

async fn any_servers(db: &PgPool) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pyo.sandbox_servers)")
        .fetch_one(db)
        .await
}

#[derive(sqlx::FromRow)]
pub(crate) struct Server {
    pub id: String,
    pub state: String,
}

/// One round: housekeeping, then lifetimes.
pub async fn round(s: &AppState) -> anyhow::Result<()> {
    // Drafts the Add sandbox server form left behind, by their codes' age,
    // before the codes go.
    if let Err(e) = super::outbound::sweep_drafts(&s.db).await {
        tracing::warn!(error = %e, "sandboxes: couldn't sweep sandbox server drafts");
    }
    let _ = super::join::prune(&s.db).await;
    if let Err(e) = super::outbound::channel::sweep(&s.db).await {
        tracing::warn!(error = %e, "sandboxes: couldn't sweep outbound servers' commands");
    }
    if let Err(e) = super::relay::sweep(&s.db).await {
        tracing::warn!(error = %e, "sandboxes: couldn't sweep calls through Pyo");
    }
    // Pyo's own templates, at the images it has now.
    if let Err(e) = super::base::ensure_all(s).await {
        tracing::warn!(error = %format!("{e:#}"), "sandboxes: couldn't keep Pyo's templates");
    }
    // The servers' reports come in over their channel.
    if let Err(e) = super::templates::update_states(&s.db).await {
        tracing::warn!(error = %e, "sandboxes: couldn't update template states");
    }
    sweep(s).await?;
    super::edgecert::run(s).await
}

/// Saves a report, in a transaction, for a report that is the server's
/// own: the server's capability and capacity, its sandboxes' states, and
/// the seconds they ran since the last report. Answers with the sandboxes
/// the server still has that Pyo has ended or never knew ([`strays`]).
pub(crate) async fn apply_in(
    tx: &mut sqlx::PgConnection,
    srv: &Server,
    r: &ServerReport,
) -> sqlx::Result<Vec<String>> {
    let since: Option<f64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM now() - last_report_at)::double precision FROM pyo.sandbox_servers WHERE id = $1",
    )
    .bind(&srv.id)
    .fetch_one(&mut *tx)
    .await?;
    let (state, error) = if r.capability.runtime == Runtime::None {
        ("refused", Some(r.capability.summary()))
    } else {
        ("ready", None)
    };
    sqlx::query(
        "UPDATE pyo.sandbox_servers SET state = $2, error = $3, capability = $4, capacity = $5, templates = $6,
                daemon_version = $7, edge_domain = coalesce($8, edge_domain), last_report_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(&srv.id)
    .bind(state)
    .bind(&error)
    .bind(json!(r.capability))
    .bind(json!(r.capacity))
    .bind(json!(r.templates))
    .bind(&r.daemon_version)
    .bind(r.capability.edge_domain())
    .execute(&mut *tx)
    .await?;
    if srv.state != state {
        tracing::info!(server = %srv.id, %state, "sandbox server is {state}");
    }

    // Sandboxes Pyo has on this server, and what the server says of them.
    let ours: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT id, team_id, state, extract(epoch FROM now() - created_at)::bigint FROM pyo.sandboxes
          WHERE server_id = $1 AND state NOT IN ('stopped', 'failed')",
    )
    .bind(&srv.id)
    .fetch_all(&mut *tx)
    .await?;
    let theirs: HashMap<&str, _> = r.sandboxes.iter().map(|x| (x.id.as_str(), x)).collect();
    let strays = strays(r.sandboxes.iter().map(|x| x.id.as_str()), ours.iter().map(|o| o.0.as_str()));
    let seconds = since
        .map(|s| s.clamp(0.0, 60.0).round() as i32)
        .unwrap_or(0);
    for (id, team, state, age) in ours {
        match theirs.get(id.as_str()) {
            Some(st) => {
                save_status(&mut *tx, st).await?;
                if st.state == SandboxState::Running && seconds > 0 {
                    meter(
                        &mut *tx,
                        &id,
                        &team,
                        &srv.id,
                        st.cpus,
                        st.memory_mib,
                        seconds,
                    )
                    .await?;
                }
            }
            // Still being made, or not reported yet.
            None if state == "creating" && age < CREATE_TIMEOUT_SECS => {}
            // The server ended it (its lifetime ran out) or lost it.
            None => end(&mut *tx, &id, "stopped", None).await?,
        }
    }
    Ok(strays)
}

/// The sandboxes a server reports (`theirs`) that aren't among `ours`, the
/// ones Pyo has running on it. Pyo ended them (a create it gave up on, or
/// a delete while the server was away) or never knew them, but the server
/// still holds their memory.
pub(crate) fn strays<'a>(
    theirs: impl Iterator<Item = &'a str>,
    ours: impl Iterator<Item = &'a str>,
) -> Vec<String> {
    let ours: HashSet<&str> = ours.collect();
    theirs.filter(|id| !ours.contains(id)).map(str::to_owned).collect()
}

/// Servers whose strays are being deleted now.
static DELETING: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// Asks `server` to delete `ids`, after its report is saved. One batch at
/// a time per server: a report that comes in meanwhile is skipped.
pub(crate) fn delete_strays(server: String, ids: Vec<String>) {
    if ids.is_empty() || !DELETING.lock().unwrap_or_else(|p| p.into_inner()).insert(server.clone()) {
        return;
    }
    tokio::spawn(async move {
        for id in ids {
            tracing::info!(%server, %id, "sandboxes: deleting a sandbox Pyo had ended that its server still ran");
            match Daemon::new(&server).command(&DaemonCommand::Delete { id: id.clone() }).await {
                Ok(_) => {}
                Err(e) if e.code == ErrorCode::NotFound => {}
                Err(e) => tracing::warn!(%server, %id, error = %e, "sandboxes: couldn't delete a sandbox Pyo had ended, trying at the next report"),
            }
        }
        DELETING.lock().unwrap_or_else(|p| p.into_inner()).remove(&server);
    });
}

async fn meter(
    tx: &mut sqlx::PgConnection,
    id: &str,
    team: &str,
    server: &str,
    cpus: u32,
    memory_mib: u32,
    seconds: i32,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO pyo.sandbox_usage (sandbox_id, minute, team_id, server_id, cpus, memory_mib, seconds)
         VALUES ($1, date_trunc('minute', now()), $2, $3, $4, $5, $6)
         ON CONFLICT (sandbox_id, minute) DO UPDATE SET seconds = least(pyo.sandbox_usage.seconds + $6, 60),
           cpus = $4, memory_mib = $5",
    )
    .bind(id)
    .bind(team)
    .bind(server)
    .bind(cpus as i32)
    .bind(memory_mib as i32)
    .bind(seconds)
    .execute(tx)
    .await?;
    Ok(())
}

/// A sandbox to end: its id and server, whether it's past its lifetime,
/// and whether its server can't be asked now (not ready, or it joined the
/// old way and needs an update).
type Due = (String, Option<String>, bool, bool);

/// Ends what's past its lifetime, retries deletes that didn't reach their
/// server, and fails creates that never finished.
async fn sweep(s: &AppState) -> anyhow::Result<()> {
    let mut c = s.db.acquire().await?;
    let stuck: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM pyo.sandboxes WHERE state = 'creating' AND created_at < now() - make_interval(secs => $1)",
    )
    .bind(CREATE_TIMEOUT_SECS as f64)
    .fetch_all(&mut *c)
    .await?;
    for id in stuck {
        end(&mut c, &id, "failed", Some(format!("It didn't start within {} minutes.", CREATE_TIMEOUT_SECS / 60).as_str())).await?;
    }
    // A server that isn't ready is asked nothing: its answer would only
    // come at its next poll. One that joined the old way isn't on the
    // channel until it's updated.
    let due: Vec<Due> = sqlx::query_as(
        "SELECT x.id, x.server_id,
                coalesce(x.expires_at < now() - make_interval(secs => $1), false),
                coalesce(NOT sv.outbound OR sv.state <> 'ready', false)
           FROM pyo.sandboxes x LEFT JOIN pyo.sandbox_servers sv ON sv.id = x.server_id
          WHERE x.state NOT IN ('stopped', 'failed')
            AND (x.state = 'stopping' OR x.expires_at < now() - make_interval(secs => $1))
          LIMIT 200",
    )
    .bind(GRACE_SECS as f64)
    .fetch_all(&mut *c)
    .await?;
    if due.is_empty() {
        return Ok(());
    }
    for (id, server, expired, asleep) in due {
        let gone = match server {
            _ if asleep => false,
            Some(server) => {
                match Daemon::new(&server)
                    .command(&DaemonCommand::Delete { id: id.clone() })
                    .await
                {
                    Ok(_) => true,
                    Err(e) if e.code == ErrorCode::NotFound => true,
                    Err(e) => {
                        tracing::debug!(%id, error = %e, "sandboxes: couldn't delete, trying again");
                        false
                    }
                }
            }
            None => true,
        };
        // Past its lifetime, its server ends it on its own.
        if gone || expired {
            end(&mut c, &id, "stopped", None).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::strays;

    #[test]
    fn what_the_server_runs_that_pyo_ended() {
        // sbx_b: Pyo gave up on its create. sbx_c: Pyo doesn't know it.
        // sbx_d: Pyo has it creating, not reported yet.
        let theirs = ["sbx_a", "sbx_b", "sbx_c"];
        let ours = ["sbx_a", "sbx_d"];
        assert_eq!(strays(theirs.into_iter(), ours.into_iter()), ["sbx_b", "sbx_c"]);
        assert!(strays(["sbx_a"].into_iter(), ["sbx_a"].into_iter()).is_empty());
    }
}
