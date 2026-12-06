//! Sandbox servers without Tailscale (docs/cloud-sandbox-servers.md
//! "Without Tailscale"). Such a server has no address browsers and SDKs
//! can call, so their terminal, exec, files and ports calls go through
//! Pyo:
//!
//! 1. A client calls `/api/sandbox-proxy/v1/sandboxes/{id}/…` ([`routes`])
//!    with its sandbox token, as it would call the server's own daemon.
//! 2. Pyo checks the token itself, makes a session and queues a signed
//!    `relay` command on the server's channel (outbound/channel.rs).
//! 3. The daemon dials `/api/sandbox-agent/v1/relay/{session}`
//!    ([`daemon_routes`]), a WebSocket signed like its other requests. It
//!    lands on the replica holding the client, or is forwarded there
//!    (`terminal::hand_over`), as a cluster agent's terminal socket is.
//! 4. That socket is the tunnel: each binary message is the next bytes of
//!    one HTTP/1.1 connection, with Pyo as its client. Pyo sends the call
//!    over it and passes the answer back. A client's WebSocket becomes a
//!    WebSocket to the daemon over the tunnel.
//!
//! One tunnel carries one client call.
//!
//! What a sandbox sends comes back from Pyo's own origin, so nothing of it
//! may render or run in a browser there:
//!
//! - The only credential read here is the sandbox token. Never a cookie,
//!   never an API key. Nothing is queued before it checks out.
//! - Only `authorization`, `content-type` and `content-length` go on to
//!   the daemon, and for a WebSocket the token's subprotocol.
//! - Response headers are rebuilt ([`answer_headers`]), never passed on.
//! - Web pages (`…/web/{port}/`) are never served here: they need the
//!   server's own name on a tailnet.
//!
//! The daemon checks every call again, exactly as on its own port.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes, HttpBody},
    extract::{
        FromRequestParts, Path, Request, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{any, get},
};
use futures::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use pyo_proto::sandbox::{
    self as proto, DaemonCommand, DaemonError, DaemonResult, ErrorCode, outbound as wire,
    token::TokenError,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

use super::{keys, outbound::channel};
use crate::{
    AppState,
    error::{ApiError, ApiResult},
    ratelimit,
};

#[cfg(test)]
mod tests;

/// Why a call to a server on a tailnet isn't taken here.
pub const ON_TAILNET: &str = "This sandbox's server answers on your tailnet.";
/// Why a sandbox's web pages, like the desktop, aren't served here.
pub const WEB_PAGES: &str = "Web pages open on your tailnet.";
/// What a call gets when its server's socket doesn't come.
pub const OFFLINE: &str = "The sandbox server didn't answer. Is it online?";
/// Why a token that opens more than one sandbox's client calls is refused.
pub const NOT_A_CLIENT: &str = "This isn't a sandbox's client token.";

/// The name Pyo calls the daemon by on a tunnel. The daemon doesn't read it.
const TUNNEL_HOST: &str = "pyo-sandbox";
/// The subprotocol a client names to carry its token, and the one the
/// daemon answers with (crates/pyo-sandbox api.rs).
const WS_TOKEN_PROTOCOL: &str = "pyo.token.";
const WS_PROTOCOL: &str = "pyo";
/// How often Pyo looks whether the daemon refused the call's command.
const COMMAND_POLL: Duration = Duration::from_millis(250);
/// How long a session's row stays when nothing took it back: its replica
/// went away. Long past the minute the daemon has to dial it.
const SESSION_KEPT_SECS: f64 = 5.0 * 60.0;

/// The client's routes, for [`wire::CLIENT_PREFIX`]: what a daemon answers
/// at `/v1`, but for the web pages.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/sandboxes/{id}", any(call))
        .route("/v1/sandboxes/{id}/{*rest}", any(call))
        .fallback(no_route)
}

/// The daemon's end, for the channel's signed routes.
pub fn daemon_routes() -> Router<AppState> {
    Router::new().route(&format!("{}/{{session}}", wire::RELAY_PATH), get(dial))
}

// ── Where the caller reached Pyo ───────────────────────────────────────────

tokio::task_local! {
    /// Where the request being answered reached Pyo: its scheme and host.
    static REACHED: Option<String>;
}

/// Keeps where a request reached Pyo, for the URLs its answer gives for
/// sandboxes on a server without Tailscale ([`client_url`]). `https`: this
/// Pyo is on HTTPS whatever the request says (`PYO_COOKIE_SECURE`).
pub async fn remember_origin(State(https): State<bool>, req: Request, next: Next) -> Response {
    let origin = origin_of(req.headers(), https);
    REACHED.scope(origin, next.run(req)).await
}

/// The scheme and host a request reached Pyo at: the host as
/// `terminal::same_origin` reads it, and HTTPS when it's one of Pyo's
/// HTTPS names or the proxy in front says so. The caller only chooses
/// where its own client is sent.
fn origin_of(headers: &HeaderMap, https: bool) -> Option<String> {
    let first = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let host = first("x-forwarded-host").or_else(|| first("host"))?;
    // A name, an address and a port. Nothing a URL would read otherwise.
    let plain = host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    if !plain {
        return None;
    }
    let https = https
        || crate::web::is_https_host(host)
        || first("x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https"));
    Some(format!("{}://{host}", if https { "https" } else { "http" }))
}

/// Where clients reach the sandboxes of a server without Tailscale: this
/// Pyo, at the address the caller reached it at. Outside a request, or
/// for one whose Host can't be used: Pyo's public URL, else this machine.
pub fn client_url() -> String {
    let origin = REACHED
        .try_with(Clone::clone)
        .ok()
        .flatten()
        .or_else(|| Some(crate::git::public_url(None)).filter(|u| !u.is_empty()))
        .unwrap_or_else(|| "http://localhost:8000".to_owned());
    format!("{origin}{}", wire::CLIENT_PREFIX)
}

/// `f`, as a request that reached Pyo at `origin` would run it.
#[cfg(test)]
pub(crate) async fn reached_at<F: Future>(origin: &str, f: F) -> F::Output {
    REACHED.scope(Some(origin.to_owned()), f).await
}

// ── Refusals ───────────────────────────────────────────────────────────────

/// A call Pyo answers itself, in the daemon's error shape
/// (`{"type":"error","error":{"code","message"}}`), so a client reads it
/// as it reads the daemon's own.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Refusal {
    status: StatusCode,
    code: ErrorCode,
    message: String,
    /// Seconds, sent as Retry-After.
    retry_after: Option<u64>,
}

impl Refusal {
    fn new(status: StatusCode, message: impl Into<String>) -> Refusal {
        Refusal {
            status,
            code: code_for(status),
            message: message.into(),
            retry_after: None,
        }
    }

    /// As the daemon refuses a token: 401 for one it can't take at all,
    /// 403 for one that's for something else.
    fn token(e: TokenError) -> Refusal {
        let status = if e.is_unauthenticated() {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::FORBIDDEN
        };
        Refusal::new(status, e.to_string())
    }

    /// What the daemon said when it didn't take the call's command.
    fn daemon(e: DaemonError) -> Refusal {
        Refusal {
            status: StatusCode::from_u16(e.code.http_status()).unwrap_or(StatusCode::BAD_GATEWAY),
            code: e.code,
            message: e.message,
            retry_after: None,
        }
    }

    fn response(self) -> Response {
        let body = DaemonResult::Error {
            error: DaemonError::new(self.code, self.message),
        };
        let mut res = (self.status, axum::Json(body)).into_response();
        let h = res.headers_mut();
        h.extend(answer_headers(true));
        if let Some(secs) = self.retry_after {
            h.insert(header::RETRY_AFTER, secs.into());
        }
        res
    }

    /// The WebSocket close for it: 4000 plus the HTTP status and the
    /// reason, as the daemon closes an upgrade it refuses. Browsers don't
    /// show an HTTP refusal.
    fn close(&self) -> Message {
        Message::Close(Some(CloseFrame {
            code: 4000 + self.status.as_u16(),
            reason: close_reason(&self.message).into(),
        }))
    }
}

impl From<ApiError> for Refusal {
    fn from(e: ApiError) -> Refusal {
        Refusal {
            retry_after: e.retry_after,
            ..Refusal::new(e.status, e.message)
        }
    }
}

impl From<sqlx::Error> for Refusal {
    fn from(e: sqlx::Error) -> Refusal {
        ApiError::from(e).into()
    }
}

/// The daemon's error code nearest an HTTP status.
fn code_for(status: StatusCode) -> ErrorCode {
    match status.as_u16() {
        401 => ErrorCode::Unauthorized,
        402 | 403 => ErrorCode::Forbidden,
        404 => ErrorCode::NotFound,
        409 => ErrorCode::Conflict,
        400 | 413 | 422 => ErrorCode::InvalidSpec,
        429 | 503 => ErrorCode::NoCapacity,
        502 | 504 => ErrorCode::Runtime,
        _ => ErrorCode::Internal,
    }
}

/// A close reason fits in 123 bytes.
fn close_reason(msg: &str) -> &str {
    let mut end = msg.len().min(123);
    while !msg.is_char_boundary(end) {
        end -= 1;
    }
    &msg[..end]
}

fn too_big() -> Refusal {
    Refusal::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "That's bigger than {} MiB, the most a call through Pyo carries.",
            wire::RELAY_BODY_CAP >> 20
        ),
    )
}

fn offline() -> Refusal {
    Refusal::new(StatusCode::GATEWAY_TIMEOUT, OFFLINE)
}

fn dropped() -> Refusal {
    Refusal::new(
        StatusCode::BAD_GATEWAY,
        "The sandbox server closed the call before it answered.",
    )
}

/// What the answer's headers are, whatever the daemon sent: its content
/// type only as JSON or bytes to download, and nothing a browser would
/// render, run or keep. A sandbox controls the body, and it comes from
/// Pyo's own origin.
fn answer_headers(json: bool) -> HeaderMap {
    let mut h = HeaderMap::new();
    let kind = if json { "application/json" } else { "application/octet-stream" };
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    if !json {
        h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
    }
    h
}

/// Whether the daemon said its answer is JSON.
fn is_json(content_type: Option<&HeaderValue>) -> bool {
    content_type
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}

// ── The token and the path ─────────────────────────────────────────────────

/// `%XX` escapes opened. None for one that isn't an escape, or bytes that
/// aren't text.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The token of a call, as the daemon takes it: in `Authorization: Bearer`,
/// else in `?token=`.
fn token_of(headers: &HeaderMap, query: Option<&str>) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| t.trim().to_owned())
        .or_else(|| {
            query?
                .split('&')
                .find_map(|kv| kv.strip_prefix("token="))
                .and_then(percent_decode)
        })
}

/// A WebSocket's token in its subprotocols (`pyo.token.<token>`, so it
/// stays out of the URL): the token, the subprotocol Pyo answers with, as
/// the daemon would, and the ones it offers the daemon.
fn ws_token(headers: &HeaderMap) -> Option<(String, String, String)> {
    let offered: Vec<&str> = headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    let (proto, token) = offered
        .iter()
        .find_map(|p| p.strip_prefix(WS_TOKEN_PROTOCOL).map(|t| (*p, t)))?;
    let (answer, onward) = if offered.contains(&WS_PROTOCOL) {
        (WS_PROTOCOL, format!("{WS_PROTOCOL}, {proto}"))
    } else {
        (proto, proto.to_owned())
    };
    Some((token.to_owned(), answer.to_owned(), onward))
}

/// The path and query Pyo asks the daemon for, as the client sent them:
/// under the sandbox's own `/v1/sandboxes/{id}`, and never its web pages.
/// A path that could mean another one once opened (dot segments, an
/// escaped slash) is no endpoint.
fn forward_path(uri: &Uri, id: &str) -> Result<String, Refusal> {
    let none = || Refusal::new(StatusCode::NOT_FOUND, "No such endpoint.");
    let path = uri.path();
    let rest = path
        .strip_prefix("/v1/sandboxes/")
        .and_then(|p| p.strip_prefix(id))
        .filter(|r| r.is_empty() || r.starts_with('/'))
        .ok_or_else(none)?;
    for (i, segment) in rest.split('/').skip(1).enumerate() {
        let segment = percent_decode(segment).ok_or_else(none)?;
        if segment == "." || segment == ".." || segment.contains(['/', '\\', '\0']) {
            return Err(none());
        }
        if i == 0 && segment.eq_ignore_ascii_case("web") {
            return Err(Refusal::new(StatusCode::NOT_FOUND, WEB_PAGES));
        }
    }
    Ok(match uri.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    })
}

// ── A call ─────────────────────────────────────────────────────────────────

/// GET /api/sandbox-proxy/v1/health: Pyo's own answer, as a daemon's. The
/// dashboard and SDKs ask it to see whether the address answers.
async fn health() -> Response {
    let mut res = axum::Json(json!({ "ok": true, "protocol": proto::SANDBOX_PROTOCOL })).into_response();
    res.headers_mut().extend(answer_headers(true));
    res
}

async fn no_route() -> Response {
    Refusal::new(StatusCode::NOT_FOUND, "No such endpoint.").response()
}

/// A call that was let in: its session, waiting for the daemon's socket.
/// Dropped when the call ends, however it ends: its session and its
/// command go then.
struct Open {
    s: AppState,
    session: String,
    command: String,
    recv: oneshot::Receiver<WebSocket>,
}

impl Drop for Open {
    fn drop(&mut self) {
        let (s, session, command) = (
            self.s.clone(),
            std::mem::take(&mut self.session),
            std::mem::take(&mut self.command),
        );
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        rt.spawn(async move {
            s.terminals.lock().await.remove(&session);
            let _ = sqlx::query("DELETE FROM pyo.sandbox_relay_sessions WHERE id = $1")
                .bind(&session)
                .execute(&s.db)
                .await;
            // Answered or not, nothing waits for it any more.
            let _ = sqlx::query("DELETE FROM pyo.sandbox_commands WHERE id = $1")
                .bind(&command)
                .execute(&s.db)
                .await;
        });
    }
}

/// ANY /api/sandbox-proxy/v1/sandboxes/{id}[/…]: one client call, passed
/// on to the sandbox's server.
async fn call(State(s): State<AppState>, Path(p): Path<HashMap<String, String>>, req: Request) -> Response {
    let (mut parts, body) = req.into_parts();
    let id = p.get("id").map(String::as_str).unwrap_or_default();
    // A WebSocket: an HTTP/1.1 upgrade, or HTTP/2's CONNECT.
    let upgrade = parts.method == Method::CONNECT
        || parts
            .headers
            .get(header::UPGRADE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let ws = if upgrade {
        WebSocketUpgrade::from_request_parts(&mut parts, &s).await.ok()
    } else {
        None
    };
    let Some(ws) = ws else {
        let token = token_of(&parts.headers, parts.uri.query());
        return match admit(&s, id, token.as_deref(), &parts).await {
            Ok((open, path)) => plain(open, &parts, body, &path).await,
            Err(r) => r.response(),
        };
    };
    let (token, ws, onward) = match ws_token(&parts.headers) {
        Some((token, answer, onward)) => (Some(token), ws.protocols([answer]), Some(onward)),
        None => (token_of(&parts.headers, parts.uri.query()), ws, None),
    };
    let admitted = admit(&s, id, token.as_deref(), &parts).await;
    let authorization = parts.headers.get(header::AUTHORIZATION).cloned();
    ws.on_upgrade(move |mut client| async move {
        match admitted {
            Ok((open, path)) => socket(open, client, &path, authorization, onward).await,
            Err(r) => {
                let _ = client.send(r.close()).await;
            }
        }
    })
}

/// Checks a call and makes its session: who asks, for which sandbox, on
/// what server, within which limits. Nothing is written or queued until
/// all of it checks out. The call's session, and the path to ask the
/// daemon for.
async fn admit(s: &AppState, id: &str, token: Option<&str>, parts: &Parts) -> Result<(Open, String), Refusal> {
    let unknown = || Refusal::from(ApiError::not_found("Sandbox"));
    if !proto::is_sandbox_id(id) {
        return Err(unknown());
    }
    // The token first, by Pyo's own keys. Its claims are Pyo's word from
    // here on: the sandbox, its team and its server.
    let token = token.ok_or_else(|| Refusal::new(StatusCode::UNAUTHORIZED, "A sandbox token is needed."))?;
    let verifying = keys::verifying_keys(&s.db, &s.sealer).await?;
    let claims = keys::check_client_token(&verifying, token, id).map_err(Refusal::token)?;
    if !keys::is_client(&claims) {
        return Err(Refusal::new(StatusCode::FORBIDDEN, NOT_A_CLIENT));
    }
    // Within the token's team only (rls.rs).
    let mut tx = s.db.begin().await?;
    crate::rls::scope_team(&mut tx, &claims.team).await?;
    type Row = (String, Option<String>, bool, bool, Option<String>, Option<String>);
    let row: Option<Row> = sqlx::query_as(
        "SELECT x.state, sv.id, coalesce(sv.outbound, false), coalesce(sv.relay, false), sv.state, sv.team_id
           FROM pyo.sandboxes x LEFT JOIN pyo.sandbox_servers sv ON sv.id = x.server_id
          WHERE x.id = $1 AND x.team_id = $2",
    )
    .bind(id)
    .bind(&claims.team)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let (state, server, outbound, relay, server_state, server_team) = row.ok_or_else(unknown)?;
    let conflict = |m: &str| Refusal::new(StatusCode::CONFLICT, m);
    if matches!(state.as_str(), "stopped" | "failed") {
        return Err(conflict(&format!("The sandbox {id} has ended.")));
    }
    let Some(server) = server else {
        return Err(conflict("The sandbox's server was removed."));
    };
    if server != claims.srv {
        return Err(Refusal::token(TokenError::WrongServer));
    }
    if !outbound {
        return Err(conflict(super::NEEDS_UPDATE));
    }
    if !relay {
        return Err(conflict(ON_TAILNET));
    }
    match server_state.as_deref() {
        Some("ready") => {}
        Some("unreachable") => return Err(offline()),
        _ => return Err(conflict(super::NOT_JOINED)),
    }
    let path = forward_path(&parts.uri, id)?;
    let length = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if length.is_some_and(|n| n > wire::RELAY_BODY_CAP as u64) {
        return Err(too_big());
    }
    // A team whose plan holds its commands back gets no call through Pyo
    // either, with what an exec is told. The installation's servers have
    // no plan.
    if let Some(team) = &server_team
        && let Some(why) = crate::gate::held_back(&s.db, team).await?
    {
        return Err(Refusal::new(StatusCode::PAYMENT_REQUIRED, why));
    }
    ratelimit::take(
        &s.db,
        &[
            (ratelimit::SANDBOX_CALLS, id),
            (ratelimit::SANDBOX_SERVER_CALLS, server.as_str()),
        ],
    )
    .await?;
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM pyo.sandbox_relay_sessions WHERE server_id = $1")
        .bind(&server)
        .fetch_one(&s.db)
        .await?;
    if open >= wire::RELAY_MAX_OPEN as i64 {
        return Err(Refusal {
            retry_after: Some(1),
            ..Refusal::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!("This sandbox server has {} calls open through Pyo, the most it takes. Try again in 1 second.", wire::RELAY_MAX_OPEN),
            )
        });
    }

    // The session: whoever dials it gets this call. Waited for before the
    // command is out, so the daemon can't be first.
    let session = crate::ids::new_id("sbr");
    let (send, recv) = oneshot::channel();
    s.terminals.lock().await.insert(session.clone(), send);
    let mut open = Open {
        s: s.clone(),
        session: session.clone(),
        command: String::new(),
        recv,
    };
    let mut c = s.db.acquire().await?;
    sqlx::query("INSERT INTO pyo.sandbox_relay_sessions (id, server_id, team_id, relay) VALUES ($1, $2, $3, $4)")
        .bind(&session)
        .bind(&server)
        .bind(&server_team)
        .bind(&s.config.relay_addr)
        .execute(&mut *c)
        .await?;
    open.command = channel::enqueue(
        &mut c,
        &s.sealer,
        &server,
        server_team.as_deref(),
        &DaemonCommand::Relay { session },
    )
    .await?;
    drop(c);
    s.wake(&server).await;
    Ok((open, path))
}

/// Waits for the daemon's socket, up to [`wire::RELAY_DIAL_SECS`]. A
/// daemon that answers the command with an error isn't coming: that error.
async fn dialed(open: &mut Open) -> Result<WebSocket, Refusal> {
    let deadline = Instant::now() + Duration::from_secs(wire::RELAY_DIAL_SECS);
    let mut look = tokio::time::interval(COMMAND_POLL);
    loop {
        tokio::select! {
            got = &mut open.recv => return got.map_err(|_| offline()),
            _ = tokio::time::sleep_until(deadline) => return Err(offline()),
            _ = look.tick() => {
                let failed: Option<Option<Value>> = sqlx::query_scalar(
                    "SELECT result FROM pyo.sandbox_commands WHERE id = $1 AND status = 'failed'",
                )
                .bind(&open.command)
                .fetch_optional(&open.s.db)
                .await
                .unwrap_or_default();
                if let Some(result) = failed {
                    return Err(match result.map(serde_json::from_value::<DaemonResult>) {
                        Some(Ok(DaemonResult::Error { error })) => Refusal::daemon(error),
                        _ => offline(),
                    });
                }
            }
        }
    }
}

// ── The tunnel ─────────────────────────────────────────────────────────────

/// The tunnel as one stream of bytes: each binary message of the daemon's
/// socket is the next bytes of one HTTP/1.1 connection, in either
/// direction. Text is ignored, a close ends it, and pings are this hop's
/// own.
fn bridge(tunnel: WebSocket) -> DuplexStream {
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    tokio::spawn(pump(tunnel, theirs));
    ours
}

async fn pump(tunnel: WebSocket, io: DuplexStream) {
    let (mut tx, mut rx) = tunnel.split();
    let (mut from_pyo, mut to_pyo) = tokio::io::split(io);
    let down = async {
        while let Some(Ok(m)) = rx.next().await {
            match m {
                Message::Binary(b) => {
                    if to_pyo.write_all(&b).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = to_pyo.shutdown().await;
    };
    let up = async {
        let mut tick = crate::terminal::keepalive();
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let m = tokio::select! {
                n = from_pyo.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => Message::Binary(Bytes::copy_from_slice(&buf[..n])),
                },
                _ = tick.tick() => Message::Ping(Default::default()),
            };
            if tx.send(m).await.is_err() {
                break;
            }
        }
    };
    tokio::select! { _ = down => {}, _ = up => {} }
    let _ = tx.close().await;
}

/// The client's body, cut off past [`wire::RELAY_BODY_CAP`]. `over` says
/// that's why it ended.
fn capped(body: Body, over: Arc<AtomicBool>) -> Body {
    if body.is_end_stream() {
        return Body::empty();
    }
    let mut seen = 0usize;
    Body::from_stream(body.into_data_stream().map(move |chunk| {
        let chunk = chunk?;
        seen += chunk.len();
        if seen > wire::RELAY_BODY_CAP {
            over.store(true, Ordering::SeqCst);
            return Err(axum::Error::new(std::io::Error::other("the body is too big")));
        }
        Ok(chunk)
    }))
}

/// A plain call: the client's method, path and body over the tunnel, and
/// the daemon's status and body back, within [`wire::RELAY_HTTP_SECS`].
async fn plain(mut open: Open, parts: &Parts, body: Body, path: &str) -> Response {
    let deadline = Instant::now() + Duration::from_secs(wire::RELAY_HTTP_SECS);
    let tunnel = match dialed(&mut open).await {
        Ok(t) => t,
        Err(r) => return r.response(),
    };
    let io = TokioIo::new(bridge(tunnel));
    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake::<_, Body>(io).await else {
        return dropped().response();
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let over = Arc::new(AtomicBool::new(false));
    let mut ask = hyper::Request::builder()
        .method(parts.method.clone())
        .uri(path)
        .header(header::HOST, TUNNEL_HOST);
    for name in [header::AUTHORIZATION, header::CONTENT_TYPE, header::CONTENT_LENGTH] {
        if let Some(v) = parts.headers.get(&name) {
            ask = ask.header(name, v);
        }
    }
    let Ok(ask) = ask.body(capped(body, over.clone())) else {
        return Refusal::new(StatusCode::NOT_FOUND, "No such endpoint.").response();
    };
    let res = match tokio::time::timeout_at(deadline, sender.send_request(ask)).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) if over.load(Ordering::SeqCst) => return too_big().response(),
        Ok(Err(_)) => return dropped().response(),
        Err(_) => {
            return Refusal::new(
                StatusCode::GATEWAY_TIMEOUT,
                "The sandbox server took too long to answer.",
            )
            .response();
        }
    };
    let status = res.status();
    let json = is_json(res.headers().get(header::CONTENT_TYPE));
    let length = res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if status.is_informational() {
        return dropped().response();
    }
    if length.is_some_and(|n| n > wire::RELAY_BODY_CAP as u64) {
        return Refusal::new(
            StatusCode::BAD_GATEWAY,
            format!(
                "The sandbox server's answer is bigger than {} MiB, the most a call through Pyo carries.",
                wire::RELAY_BODY_CAP >> 20
            ),
        )
        .response();
    }
    // The call lives as long as its body is read: its session and the
    // connection go when the stream does.
    let state = (Body::new(res.into_body()).into_data_stream(), 0usize, false, (open, sender));
    let stream = futures::stream::unfold(state, move |(mut body, mut seen, done, held)| async move {
        if done {
            return None;
        }
        let cut = |why: &'static str| Err(std::io::Error::other(why));
        let next = match tokio::time::timeout_at(deadline, body.next()).await {
            Ok(Some(Ok(chunk))) => {
                seen += chunk.len();
                if seen > wire::RELAY_BODY_CAP {
                    cut("the answer is too big")
                } else {
                    Ok(chunk)
                }
            }
            Ok(Some(Err(_))) => cut("the sandbox server closed the call"),
            Ok(None) => return None,
            Err(_) => cut("the call took too long"),
        };
        let done = next.is_err();
        Some((next, (body, seen, done, held)))
    });
    let mut out = Response::new(Body::from_stream(stream));
    *out.status_mut() = status;
    let h = out.headers_mut();
    h.extend(answer_headers(json));
    if let Some(n) = length {
        h.insert(header::CONTENT_LENGTH, n.into());
    }
    out
}

/// A client's WebSocket: a WebSocket to the daemon over the tunnel, with
/// the client's token, and every message passed on both ways, close codes
/// and reasons included, for at most [`wire::RELAY_SOCKET_SECS`].
async fn socket(
    mut open: Open,
    mut client: WebSocket,
    path: &str,
    authorization: Option<HeaderValue>,
    protocols: Option<String>,
) {
    let deadline = Instant::now() + Duration::from_secs(wire::RELAY_SOCKET_SECS);
    let tunnel = match dialed(&mut open).await {
        Ok(t) => t,
        Err(r) => {
            let _ = client.send(r.close()).await;
            return;
        }
    };
    let ask = format!("ws://{TUNNEL_HOST}{path}").into_client_request().map(|mut ask| {
        if let Some(v) = authorization {
            ask.headers_mut().insert(header::AUTHORIZATION, v);
        }
        if let Some(v) = protocols.and_then(|p| HeaderValue::from_str(&p).ok()) {
            ask.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, v);
        }
        ask
    });
    let Ok(ask) = ask else {
        let _ = client.send(Refusal::new(StatusCode::NOT_FOUND, "No such endpoint.").close()).await;
        return;
    };
    let wait = Duration::from_secs(wire::RELAY_DIAL_SECS);
    let daemon = match tokio::time::timeout(wait, tokio_tungstenite::client_async(ask, bridge(tunnel))).await {
        Ok(Ok((daemon, _))) => daemon,
        // The daemon answered the upgrade with a plain refusal.
        Ok(Err(tungstenite::Error::Http(res))) => {
            let said = res
                .body()
                .as_deref()
                .and_then(|b| serde_json::from_slice::<DaemonResult>(b).ok());
            let r = match said {
                Some(DaemonResult::Error { error }) => Refusal::daemon(error),
                _ => Refusal::new(
                    StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    "The sandbox server refused the connection.",
                ),
            };
            let _ = client.send(r.close()).await;
            return;
        }
        _ => {
            let _ = client.send(dropped().close()).await;
            return;
        }
    };
    pass(client, daemon, deadline).await;
}

/// A close code that may go on the wire as it is.
fn sendable(code: u16) -> bool {
    matches!(code, 1000..=4999) && !matches!(code, 1004..=1006 | 1015)
}

/// Passes messages between the client and the daemon until either closes
/// or `deadline` passes. A close goes on with its code and reason: the
/// daemon refuses with 4000 plus an HTTP status, and clients read that.
/// Pings and pongs are each hop's own.
async fn pass(
    client: WebSocket,
    daemon: tokio_tungstenite::WebSocketStream<DuplexStream>,
    deadline: Instant,
) {
    use tungstenite::Message as Theirs;
    let (mut c_tx, mut c_rx) = client.split();
    let (mut d_tx, mut d_rx) = daemon.split();
    let up = async {
        let mut tick = crate::terminal::keepalive();
        loop {
            let m = tokio::select! {
                m = c_rx.next() => match m {
                    Some(Ok(Message::Text(t))) => Theirs::text(t.as_str()),
                    Some(Ok(Message::Binary(b))) => Theirs::Binary(b),
                    Some(Ok(Message::Close(f))) => {
                        let f = f.filter(|f| sendable(f.code)).map(|f| tungstenite::protocol::CloseFrame {
                            code: f.code.into(),
                            reason: f.reason.as_str().into(),
                        });
                        let _ = d_tx.send(Theirs::Close(f)).await;
                        break;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(_)) | None => break,
                },
                _ = tick.tick() => Theirs::Ping(Default::default()),
            };
            if d_tx.send(m).await.is_err() {
                break;
            }
        }
    };
    let down = async {
        let mut tick = crate::terminal::keepalive();
        loop {
            let m = tokio::select! {
                m = d_rx.next() => match m {
                    Some(Ok(Theirs::Text(t))) => Message::text(t.as_str()),
                    Some(Ok(Theirs::Binary(b))) => Message::Binary(b),
                    Some(Ok(Theirs::Close(f))) => {
                        let f = f.map(|f| (u16::from(f.code), f.reason)).filter(|(code, _)| sendable(*code));
                        let f = f.map(|(code, reason)| CloseFrame { code, reason: reason.as_str().into() });
                        let _ = c_tx.send(Message::Close(f)).await;
                        break;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(_)) | None => break,
                },
                _ = tick.tick() => Message::Ping(Default::default()),
            };
            if c_tx.send(m).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
        _ = tokio::time::sleep_until(deadline) => {}
    }
    let _ = d_tx.close().await;
    let _ = c_tx.close().await;
}

// ── The daemon's end ───────────────────────────────────────────────────────

/// GET /api/sandbox-agent/v1/relay/{session} (WebSocket): the daemon's end
/// of one client call, behind the channel's signed-request check. Only
/// for a session of this server's, made in the last minute. It goes to
/// whoever waits for it: on this replica, or forwarded to the one holding
/// the client (`terminal::hand_over`).
async fn dial(
    State(s): State<AppState>,
    server: channel::SandboxServer,
    Path(session): Path<String>,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    let mut tx = channel::team_tx(&s, &server).await?;
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT relay FROM pyo.sandbox_relay_sessions
          WHERE id = $1 AND server_id = $2 AND team_id IS NOT DISTINCT FROM $3
            AND created_at > now() - interval '1 minute'",
    )
    .bind(&session)
    .bind(&server.id)
    .bind(&server.team_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let Some((relay_addr,)) = row else {
        return Err(ApiError::not_found("Session"));
    };
    crate::terminal::hand_over(&s, &session, relay_addr, ws, "Session").await
}

/// From the sandbox runner: sessions nothing took back, because their
/// replica went away. A call's row goes when the call ends.
pub async fn sweep(db: &sqlx::PgPool) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM pyo.sandbox_relay_sessions WHERE created_at < now() - make_interval(secs => $1)")
        .bind(SESSION_KEPT_SECS)
        .execute(db)
        .await?;
    Ok(())
}
