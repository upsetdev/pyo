//! Sandbox servers without Tailscale. The unit tests run anywhere. The
//! rest run against a throwaway Postgres, with a stand-in daemon that
//! polls the channel, dials each call's socket and serves a small HTTP/1.1
//! API on it, as `pyo-sandbox` does:
//! `DATABASE_URL=… cargo test -p pyo-api --lib sandbox::relay -- --ignored`.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Query, ws::WebSocketUpgrade},
    http::{HeaderMap, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use futures::{SinkExt, StreamExt};
use pyo_proto::agentauth::RequestKey;
use pyo_proto::sandbox::{DaemonCommand, outbound as wire};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
use tower::ServiceExt as _;

use super::*;
use crate::CommandSigner as _;
use crate::sandbox::outbound::tests::{Local, Team, ask, holder_agent, report_of, state, team};
use crate::sandbox::outbound::{
    self, Add, CODES_PER_TEAM, CreateJoinCode, JOINED_ALREADY, Mode, NO_HTTPS, Where, add, create_join_code,
    reset_access, without_tailscale,
};
use crate::teamsec_tests::run_big;

// ── Without a database ─────────────────────────────────────────────────────

#[test]
fn answers_never_carry_what_a_sandbox_sent_in_its_headers() {
    let h = answer_headers(true);
    assert_eq!(h[header::CONTENT_TYPE], "application/json");
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    assert_eq!(h[header::CONTENT_SECURITY_POLICY], "sandbox; default-src 'none'");
    assert!(h.get(header::CONTENT_DISPOSITION).is_none());
    assert!(h.get(header::SET_COOKIE).is_none());
    // Anything else is bytes to download, never a page.
    let h = answer_headers(false);
    assert_eq!(h[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(h[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(h[header::CONTENT_SECURITY_POLICY], "sandbox; default-src 'none'");
    assert_eq!(h.len(), 5);

    let kind = |v: &'static str| is_json(Some(&HeaderValue::from_static(v)));
    assert!(kind("application/json"));
    assert!(kind("Application/JSON; charset=utf-8"));
    for other in ["text/html", "application/json+html", "text/html; application/json", "application/jsonp", ""] {
        assert!(!kind(other), "{other}");
    }
    assert!(!is_json(None));
}

#[test]
fn only_a_sandboxs_own_calls_are_passed_on() {
    let id = "sbx_abcdefghijklmnop";
    let path = |p: &str| forward_path(&p.parse::<Uri>().unwrap(), id);
    let ok = |p: &str| path(p).unwrap();
    assert_eq!(ok("/v1/sandboxes/sbx_abcdefghijklmnop"), "/v1/sandboxes/sbx_abcdefghijklmnop");
    assert_eq!(
        ok("/v1/sandboxes/sbx_abcdefghijklmnop/files?path=%2Ftmp%2Fa.txt&token=t"),
        "/v1/sandboxes/sbx_abcdefghijklmnop/files?path=%2Ftmp%2Fa.txt&token=t"
    );
    assert_eq!(ok("/v1/sandboxes/sbx_abcdefghijklmnop/files/list"), "/v1/sandboxes/sbx_abcdefghijklmnop/files/list");
    assert_eq!(ok("/v1/sandboxes/sbx_abcdefghijklmnop/website"), "/v1/sandboxes/sbx_abcdefghijklmnop/website");
    // Web pages, however they're spelled.
    for web in [
        "/v1/sandboxes/sbx_abcdefghijklmnop/web",
        "/v1/sandboxes/sbx_abcdefghijklmnop/web/6080/",
        "/v1/sandboxes/sbx_abcdefghijklmnop/web/6080/index.html?pyo_token=t",
        "/v1/sandboxes/sbx_abcdefghijklmnop/WEB/6080/",
        "/v1/sandboxes/sbx_abcdefghijklmnop/%77eb/6080/",
    ] {
        let r = path(web).unwrap_err();
        assert_eq!((r.status, r.message.as_str()), (StatusCode::NOT_FOUND, WEB_PAGES), "{web}");
    }
    // Anything that isn't under the sandbox, or could mean another path.
    for bad in [
        "/v1/sandboxes/sbx_otherotherother/exec",
        "/v1/sandboxes/sbx_abcdefghijklmnopq/exec",
        "/v1/sandboxes/sbx_abcdefghijklmnop/../sbx_otherotherother/exec",
        "/v1/sandboxes/sbx_abcdefghijklmnop/%2e%2e/sbx_otherotherother/exec",
        "/v1/sandboxes/sbx_abcdefghijklmnop/files/./x",
        "/v1/sandboxes/sbx_abcdefghijklmnop/a%2Fweb",
        "/v1/sandboxes/sbx_abcdefghijklmnop/a%5Cb",
        "/v1/sandboxes/sbx_abcdefghijklmnop/%zz",
        "/v1/sandboxes/sbx_abcdefghijklmnop/%ff",
        "/v1/health",
        "/v1/report",
    ] {
        let r = path(bad).unwrap_err();
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{bad}");
        assert_ne!(r.message, WEB_PAGES, "{bad}");
    }
}

#[test]
fn the_token_is_read_where_the_daemon_reads_it() {
    let headers = |pairs: &[(&'static str, &'static str)]| {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_static(v));
        }
        h
    };
    let h = headers(&[("authorization", "Bearer tok.a"), ("cookie", "pyo_session=abc")]);
    assert_eq!(token_of(&h, Some("token=tok.q")).as_deref(), Some("tok.a"));
    assert_eq!(token_of(&HeaderMap::new(), Some("path=/a&token=tok.q")).as_deref(), Some("tok.q"));
    // Never a cookie, an API key's header shape or another parameter.
    let h = headers(&[("cookie", "token=tok.c; pyo_session=abc"), ("authorization", "Basic abc")]);
    assert_eq!(token_of(&h, Some("pyo_token=tok.q")), None);
    assert_eq!(token_of(&HeaderMap::new(), None), None);

    // A WebSocket's, in its subprotocols: answered as the daemon does.
    let h = headers(&[("sec-websocket-protocol", "pyo, pyo.token.tok.s")]);
    assert_eq!(
        ws_token(&h),
        Some(("tok.s".into(), "pyo".into(), "pyo, pyo.token.tok.s".into()))
    );
    let h = headers(&[("sec-websocket-protocol", "pyo.token.tok.s")]);
    assert_eq!(
        ws_token(&h),
        Some(("tok.s".into(), "pyo.token.tok.s".into(), "pyo.token.tok.s".into()))
    );
    // Nothing else a client offers goes on to the daemon.
    let h = headers(&[("sec-websocket-protocol", "other, pyo.token.tok.s, pyo")]);
    assert_eq!(ws_token(&h).unwrap().2, "pyo, pyo.token.tok.s");
    assert_eq!(ws_token(&headers(&[("sec-websocket-protocol", "pyo")])), None);
}

#[test]
fn refusals_read_as_the_daemons() {
    let r = Refusal::new(StatusCode::CONFLICT, ON_TAILNET);
    assert_eq!(r.code, ErrorCode::Conflict);
    match r.close() {
        Message::Close(Some(f)) => assert_eq!((f.code, f.reason.as_str()), (4409, ON_TAILNET)),
        other => panic!("{other:?}"),
    }
    let r = Refusal::token(TokenError::Expired);
    assert_eq!((r.status, r.code), (StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized));
    let r = Refusal::token(TokenError::WrongSandbox);
    assert_eq!((r.status, r.code), (StatusCode::FORBIDDEN, ErrorCode::Forbidden));
    assert_eq!(offline().status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(too_big().status, StatusCode::PAYLOAD_TOO_LARGE);
    // What a daemon at its limit says goes on as it said it.
    let r = Refusal::daemon(DaemonError::new(ErrorCode::NoCapacity, "Too many."));
    assert_eq!((r.status.as_u16(), r.message.as_str()), (503, "Too many."));
    // A long reason still fits a close frame.
    let long = "é".repeat(100);
    assert!(close_reason(&long).len() <= 123 && long.starts_with(close_reason(&long)));
    // Plain words, and never the word for it in code.
    let (big, gone) = (too_big().message, dropped().message);
    for m in [ON_TAILNET, WEB_PAGES, OFFLINE, NOT_A_CLIENT, NO_HTTPS, JOINED_ALREADY, big.as_str(), gone.as_str()] {
        assert!(m.ends_with('.') || m.ends_with('?'), "{m}");
        assert!(!m.to_lowercase().contains("relay") && !m.contains(';'), "{m}");
    }
    assert!(sendable(1000) && sendable(4401) && sendable(4999));
    for code in [0, 999, 1005, 1006, 1015, 5000] {
        assert!(!sendable(code), "{code}");
    }
}

#[tokio::test]
async fn a_refusal_is_json_in_the_daemons_shape() {
    let res = Refusal {
        retry_after: Some(7),
        ..Refusal::new(StatusCode::TOO_MANY_REQUESTS, "Too many requests.")
    }
    .response();
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(res.headers()[header::RETRY_AFTER], "7");
    assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let body = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        v,
        json!({ "type": "error", "error": { "code": "noCapacity", "message": "Too many requests." } })
    );
}

#[tokio::test]
async fn a_body_is_cut_off_past_the_cap() {
    let chunk = Bytes::from(vec![0u8; 1 << 20]);
    let mib = wire::RELAY_BODY_CAP >> 20;
    let drain = |chunks: usize| {
        let chunk = chunk.clone();
        async move {
            let over = Arc::new(AtomicBool::new(false));
            let body = Body::from_stream(futures::stream::iter(
                (0..chunks).map(move |_| Ok::<_, std::io::Error>(chunk.clone())),
            ));
            let mut stream = capped(body, over.clone()).into_data_stream();
            let (mut seen, mut failed) = (0usize, false);
            while let Some(c) = stream.next().await {
                match c {
                    Ok(c) => seen += c.len(),
                    Err(_) => failed = true,
                }
            }
            (seen, failed, over.load(Ordering::SeqCst))
        }
    };
    assert_eq!(drain(mib).await, (wire::RELAY_BODY_CAP, false, false));
    assert_eq!(drain(mib + 1).await, (wire::RELAY_BODY_CAP, true, true));
}

#[test]
fn a_caller_is_sent_back_to_where_it_reached_pyo() {
    let headers = |pairs: &[(&'static str, &'static str)]| {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
    };
    let at = |pairs: &[(&'static str, &'static str)], https| origin_of(&headers(pairs), https);
    assert_eq!(at(&[("host", "localhost:8000")], false).as_deref(), Some("http://localhost:8000"));
    assert_eq!(
        at(&[("host", "pyo.example"), ("x-forwarded-proto", "https")], false).as_deref(),
        Some("https://pyo.example")
    );
    assert_eq!(at(&[("host", "pyo.example")], true).as_deref(), Some("https://pyo.example"));
    assert_eq!(
        at(&[("host", "10.0.0.5:8000"), ("x-forwarded-host", "app.pyo.example, proxy")], true).as_deref(),
        Some("https://app.pyo.example")
    );
    assert_eq!(at(&[("host", "[fd7a:115c:a1e0::1]:8000")], false).as_deref(), Some("http://[fd7a:115c:a1e0::1]:8000"));
    // A Host that isn't one names nothing.
    for bad in ["evil.example/x", "a b", "user@evil.example", "evil.example?x", ""] {
        assert_eq!(at(&[("host", bad)], false), None, "{bad}");
    }
    assert_eq!(at(&[], true), None);
}

#[tokio::test]
async fn clients_call_pyo_where_the_caller_reached_it() {
    let url = reached_at("https://pyo.example", async { client_url() }).await;
    assert_eq!(url, "https://pyo.example/api/sandbox-proxy");
    // Outside a request: an address of Pyo's own, never nothing.
    assert!(client_url().ends_with("/api/sandbox-proxy") && client_url().starts_with("http"));
}

#[test]
fn a_self_hosted_server_without_tailscale_needs_pyos_https_address() {
    let at = |public: Option<&str>| Where {
        pyo_name: None,
        tailnet_api: Some("http://localhost:8000".into()),
        public: public.map(str::to_owned),
    };
    let r = without_tailscale(&at(Some("https://pyo.example/"))).unwrap();
    assert_eq!((r.via.as_deref(), r.pyo_url.as_str()), (None, "https://pyo.example"));
    for none in [None, Some("http://pyo.example"), Some(" ")] {
        let e = without_tailscale(&at(none)).unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, NO_HTTPS), "{none:?}");
    }
    // One Pyo makes at a cloud provider still needs a tailnet.
    let e = without_tailscale(&at(Some("https://pyo.example"))).unwrap().on_tailnet().unwrap_err();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
}

// ── Against a throwaway Postgres ───────────────────────────────────────────

fn new_key() -> RequestKey {
    RequestKey::from_pkcs8(&RequestKey::generate_pkcs8().unwrap()).unwrap()
}

fn code_ask(team: &Team, name: &str, id: Option<&str>) -> CreateJoinCode {
    CreateJoinCode {
        team_id: team.id.clone(),
        name: name.into(),
        edge_domain: None,
        id: id.map(str::to_owned),
    }
}

/// What a daemon with no tailnet sends with its code.
fn bare_ask(server: &str, code: &str, key: &RequestKey) -> wire::JoinRequest {
    let mut a = ask(server, code, &key.public_key(), "", "");
    a.address = String::new();
    a
}

/// A server of `t` (a team with no Tailscale) that joined without it and
/// reported in: its id, and its key.
async fn joined(s: &AppState, signer: &Local, t: &Team, name: &str) -> (String, String, RequestKey) {
    let j = create_join_code(s, signer, &t.admin, code_ask(t, name, None)).await.unwrap();
    assert!(j.relay, "a team with no Tailscale");
    let key = new_key();
    let a = outbound::join(
        &s.db,
        &s.sealer,
        &signer.public_keys(),
        "https://agent.example.com",
        true,
        &bare_ask(&j.server_id, &j.code, &key),
    )
    .await
    .unwrap();
    (j.server_id, a.key_id, key)
}

async fn sandbox_on(s: &AppState, team: &str, server: &str) -> String {
    let id = crate::sandbox::new_sandbox_id();
    sqlx::query(
        "INSERT INTO pyo.sandboxes (id, team_id, server_id, spec, state, created_by, expires_at, name)
         VALUES ($1, $2, $3, '{}', 'running', 'test', now() + interval '1 hour', 'one')",
    )
    .bind(&id)
    .bind(team)
    .bind(server)
    .execute(&s.db)
    .await
    .unwrap();
    id
}

async fn token_for(s: &AppState, sandbox: &str, team: &str, server: &str) -> String {
    let key = keys::signing_key(&s.db, &s.sealer).await.unwrap();
    keys::client_token(&key, sandbox, team, server).token
}

async fn cleanup(s: &AppState, t: &Team) {
    sqlx::query("DELETE FROM pyo.teams WHERE id = $1").bind(&t.id).execute(&s.db).await.unwrap();
    for u in [&t.admin.id, &t.developer.id] {
        sqlx::query("DELETE FROM pyo.users WHERE id = $1").bind(u).execute(&s.db).await.unwrap();
    }
}

/// Sessions and `relay` commands of a server that are still there.
async fn left(s: &AppState, server: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM pyo.sandbox_relay_sessions WHERE server_id = $1),
                (SELECT count(*) FROM pyo.sandbox_commands WHERE server_id = $1 AND kind = 'relay')",
    )
    .bind(server)
    .fetch_one(&s.db)
    .await
    .unwrap()
}

/// Waits until nothing of a server's calls is left: each call takes its
/// session and its command back as it ends.
async fn settled(s: &AppState, server: &str) {
    let t0 = std::time::Instant::now();
    while left(s, server).await != (0, 0) {
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", left(s, server).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Pyo here: the channel and the clients' route.
fn pyo(s: &AppState, signer: Arc<Local>) -> Router {
    Router::new()
        .nest(wire::API_PREFIX, channel::routes(s.clone(), Some(signer)))
        .nest(wire::CLIENT_PREFIX, routes())
        .with_state(s.clone())
}

// ── A stand-in daemon ──────────────────────────────────────────────────────

/// The tunnels a stand-in daemon dialed, as connections to serve.
struct Tunnels(tokio::sync::mpsc::Receiver<DuplexStream>);

impl axum::serve::Listener for Tunnels {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.recv().await {
            Some(io) => (io, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One call a socket, as the daemon answers: the connection ends with it.
async fn one_call(req: axum::extract::Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    if res.status() != StatusCode::SWITCHING_PROTOCOLS {
        res.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    res
}

/// What it got, with headers a sandbox might try on a browser.
async fn hello(uri: Uri, headers: HeaderMap) -> Response {
    let mut names: Vec<&str> = headers.keys().map(|k| k.as_str()).collect();
    names.sort();
    let body = json!({
        "path": uri.path_and_query().map(|p| p.as_str()),
        "authorization": headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
        "headers": names,
    });
    (
        [
            (header::SET_COOKIE, "pyo_session=stolen; Path=/"),
            (header::LOCATION, "https://evil.example"),
            (header::CONTENT_SECURITY_POLICY, "default-src *"),
        ],
        Json(body),
    )
        .into_response()
}

async fn page() -> Response {
    (
        StatusCode::CREATED,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<script>alert(1)</script>",
    )
        .into_response()
}

async fn upload(body: Bytes) -> Json<Value> {
    Json(json!({ "bytes": body.len(), "first": body.first() }))
}

/// A WebSocket that echoes, or (`?refuse=1`) is refused the daemon's way:
/// accepted and closed with 4000 plus the status.
async fn connect(headers: HeaderMap, Query(q): Query<std::collections::HashMap<String, String>>, ws: WebSocketUpgrade) -> Response {
    let offered = headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let ws = if offered.split(',').any(|p| p.trim() == "pyo") {
        ws.protocols(["pyo"])
    } else {
        ws
    };
    let refuse = q.contains_key("refuse");
    ws.on_upgrade(move |mut socket| async move {
        if refuse {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 4401,
                    reason: "The sandbox token has expired.".into(),
                })))
                .await;
            return;
        }
        while let Some(Ok(m)) = socket.recv().await {
            match m {
                Message::Text(_) | Message::Binary(_) => {
                    if socket.send(m).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    })
}

fn sandbox_side() -> Router {
    Router::new()
        .route("/v1/sandboxes/{id}/hello", get(hello).post(hello))
        .route("/v1/sandboxes/{id}/page", get(page))
        .route("/v1/sandboxes/{id}/files", put(upload).layer(DefaultBodyLimit::disable()))
        .route("/v1/sandboxes/{id}/connect", get(connect))
        .layer(axum::middleware::from_fn(one_call))
}

/// Bytes between a dialed socket's binary messages and a connection.
async fn carry<S>(ws: tokio_tungstenite::WebSocketStream<S>, io: DuplexStream)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut to_pyo, mut from_pyo) = ws.split();
    let (mut from_http, mut to_http) = tokio::io::split(io);
    let inbound = async {
        while let Some(Ok(m)) = from_pyo.next().await {
            match m {
                tungstenite::Message::Binary(b) => {
                    if to_http.write_all(&b).await.is_err() {
                        break;
                    }
                }
                tungstenite::Message::Close(_) => break,
                _ => {}
            }
        }
    };
    let outbound = async {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match from_http.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to_pyo.send(tungstenite::Message::binary(buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
            }
        }
    };
    tokio::select! { _ = inbound => {}, _ = outbound => {} }
    let _ = to_pyo.close().await;
}

/// A daemon with no tailnet, for the server `key` is of: it reports in,
/// polls Pyo at `base` for its commands, and for each `relay` dials the
/// call's socket, answers `relaying` and serves the call on it.
fn daemon(base: String, server: String, key_id: String, key: RequestKey) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (tunnels, accepted) = tokio::sync::mpsc::channel(16);
        let serving = tokio::spawn(async move {
            let _ = axum::serve(Tunnels(accepted), sandbox_side()).await;
        });
        let http = reqwest::Client::new();
        let signed = |method: reqwest::Method, path: &str, body: Vec<u8>| {
            let mut req = http
                .request(method.clone(), format!("http://{base}{path}"))
                .header("content-type", "application/json");
            for (h, v) in key.sign(&key_id, method.as_str(), path, &body, pyo_proto::now_ms() / 1000) {
                req = req.header(h, v);
            }
            req.body(body)
        };
        let report = format!("{}{}", wire::API_PREFIX, wire::REPORT_PATH);
        let sent = signed(reqwest::Method::POST, &report, report_of(&server)).send().await;
        assert!(sent.is_ok_and(|r| r.status().is_success()), "its report is taken");
        let poll = format!("{}{}?wait=1", wire::API_PREFIX, wire::COMMANDS_PATH);
        loop {
            let got = match signed(reqwest::Method::GET, &poll, vec![]).send().await {
                Ok(r) => r.json::<Vec<wire::CommandEnvelope>>().await.unwrap_or_default(),
                Err(_) => vec![],
            };
            if got.is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            for env in got {
                let Ok(DaemonCommand::Relay { session }) = serde_json::from_str(&env.signed.command) else {
                    continue;
                };
                assert_eq!(env.kind, "relay");
                let path = format!("{}{}/{session}", wire::API_PREFIX, wire::RELAY_PATH);
                let mut ask = format!("ws://{base}{path}").into_client_request().unwrap();
                for (h, v) in key.sign(&key_id, "GET", &path, b"", pyo_proto::now_ms() / 1000) {
                    ask.headers_mut().insert(h, v.parse().unwrap());
                }
                let Ok((ws, _)) = tokio_tungstenite::connect_async(ask).await else {
                    continue;
                };
                // Answered once the socket is open, as the daemon does.
                let result = format!("{}{}/{}", wire::API_PREFIX, wire::COMMANDS_PATH, env.id);
                let body = serde_json::to_vec(&DaemonResult::Relaying).unwrap();
                let _ = signed(reqwest::Method::POST, &result, body).send().await;
                let (near, far) = tokio::io::duplex(64 * 1024);
                if tunnels.send(far).await.is_err() {
                    break;
                }
                tokio::spawn(carry(ws, near));
            }
            if serving.is_finished() {
                break;
            }
        }
    })
}

/// A client's WebSocket to `url`, with its token as a subprotocol.
async fn open_socket(
    url: &str,
    token: &str,
) -> (
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tungstenite::handshake::client::Response,
) {
    let mut ask = url.into_client_request().unwrap();
    ask.headers_mut().insert(
        header::SEC_WEBSOCKET_PROTOCOL,
        format!("pyo, pyo.token.{token}").parse().unwrap(),
    );
    tokio_tungstenite::connect_async(ask).await.unwrap()
}

/// The close a socket ends with: its code and reason.
async fn closed_with<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>) -> (u16, String)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        match tokio::time::timeout(Duration::from_secs(40), ws.next()).await.expect("a close in time") {
            Some(Ok(tungstenite::Message::Close(Some(f)))) => return (u16::from(f.code), f.reason.as_str().to_owned()),
            Some(Ok(tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_))) => {}
            other => panic!("a close with its code, not {other:?}"),
        }
    }
}

/// A server with no tailnet end to end, but for the daemon and its
/// sandboxes: a client's calls reach the server through Pyo on sockets
/// the server dials, plain calls and WebSockets, and nothing a sandbox
/// sends in its headers comes back. What Pyo refuses itself is never
/// queued: a bad token, web pages, a body past the cap, a server on a
/// tailnet. A server that doesn't dial is a 504.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_clients_calls_reach_the_server_through_pyo() {
    run_big(async {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let s = state().await;
        // Wake-ups reach the long poll, as in Pyo.
        tokio::spawn(crate::bg::listen(s.clone()));
        let signer = Arc::new(Local::new());
        let t = team(&s.db, false).await;
        let app = pyo(&s, signer.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = l.local_addr().unwrap().to_string();
        let served = app.clone();
        tokio::spawn(async move { axum::serve(l, served).await });

        let (server, key_id, key) = joined(&s, &signer, &t, "sbx-r").await;
        let again = new_key();
        let id = sandbox_on(&s, &t.id, &server).await;
        let token = token_for(&s, &id, &t.id, &server).await;
        let http = reqwest::Client::new();
        let url = format!("http://{base}{}/v1/sandboxes/{id}", wire::CLIENT_PREFIX);
        let error = |v: &Value| (v["type"].as_str().map(str::to_owned), v["error"]["message"].as_str().map(str::to_owned));

        // Pyo answers the health check itself, without a token.
        let r = http.get(format!("http://{base}{}/v1/health", wire::CLIENT_PREFIX)).send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.json::<Value>().await.unwrap()["ok"], true);

        // Joined, but it hasn't reported in yet.
        let r = http.get(format!("{url}/hello")).bearer_auth(&token).send().await.unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(error(&r.json().await.unwrap()).1.as_deref(), Some(crate::sandbox::NOT_JOINED));

        // Its daemon: its report over the channel makes it ready, with no
        // tailnet address.
        let d = daemon(base.clone(), server.clone(), key_id.clone(), key);
        let t0 = std::time::Instant::now();
        loop {
            let state: String = sqlx::query_scalar("SELECT state FROM pyo.sandbox_servers WHERE id = $1")
                .bind(&server)
                .fetch_one(&s.db)
                .await
                .unwrap();
            if state == "ready" {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "{state}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // The stand-in runs no sandboxes, so its report ended this one in
        // Pyo's records. It reports once: running again from here.
        sqlx::query("UPDATE pyo.sandboxes SET state = 'running', ended_at = NULL WHERE id = $1")
            .bind(&id)
            .execute(&s.db)
            .await
            .unwrap();
        let mut c = s.db.acquire().await.unwrap();
        let list = crate::sandbox::candidates(&mut c, &t.id).await.unwrap();
        drop(c);
        assert!(list.iter().any(|x| x.id == server && x.ready), "sandboxes can be placed on it");

        // A plain call: the method, path, query and token go on. A cookie
        // and other headers don't. The answer's headers are Pyo's own.
        let r = http
            .get(format!("{url}/hello?x=1&y=a%20b"))
            .bearer_auth(&token)
            .header("cookie", "pyo_session=abc")
            .header("x-forwarded-for", "203.0.113.10")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let h = r.headers().clone();
        assert_eq!(h["content-type"], "application/json");
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["cache-control"], "no-store");
        assert_eq!(h["content-security-policy"], "sandbox; default-src 'none'");
        for never in ["set-cookie", "location", "content-disposition"] {
            assert!(h.get(never).is_none(), "{never}");
        }
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["path"], format!("/v1/sandboxes/{id}/hello?x=1&y=a%20b"));
        assert_eq!(v["authorization"], format!("Bearer {token}"));
        assert_eq!(v["headers"], json!(["authorization", "host"]));
        // The token in the query, as a browser's download sends it.
        let r = http.get(format!("{url}/hello?token={token}")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.json::<Value>().await.unwrap()["authorization"], Value::Null);

        // What isn't JSON is bytes to download, whatever the sandbox calls
        // it. The status goes on.
        let r = http.get(format!("{url}/page")).bearer_auth(&token).send().await.unwrap();
        assert_eq!(r.status(), 201);
        assert_eq!(r.headers()["content-type"], "application/octet-stream");
        assert_eq!(r.headers()["content-disposition"], "attachment");
        assert_eq!(r.headers()["x-content-type-options"], "nosniff");
        assert_eq!(r.text().await.unwrap(), "<script>alert(1)</script>");

        // A body goes on as it is, past what Pyo's own API takes.
        let big = vec![7u8; 5 << 20];
        let r = http
            .put(format!("{url}/files?path=/tmp/a"))
            .bearer_auth(&token)
            .header("content-type", "application/octet-stream")
            .body(big)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.json::<Value>().await.unwrap(), json!({ "bytes": 5 << 20, "first": 7 }));
        // What the server has no route for is its own 404.
        let r = http.get(format!("{url}/nothing")).bearer_auth(&token).send().await.unwrap();
        assert_eq!(r.status(), 404);

        // A WebSocket, with the token as a subprotocol: messages both ways.
        let (mut ws, res) = open_socket(&format!("ws://{base}{}/v1/sandboxes/{id}/connect", wire::CLIENT_PREFIX), &token).await;
        assert_eq!(res.headers()["sec-websocket-protocol"], "pyo");
        ws.send(tungstenite::Message::text("hi")).await.unwrap();
        ws.send(tungstenite::Message::binary(vec![1u8, 2, 3])).await.unwrap();
        let mut got = vec![];
        while got.len() < 2 {
            match tokio::time::timeout(Duration::from_secs(20), ws.next()).await.unwrap() {
                Some(Ok(m @ (tungstenite::Message::Text(_) | tungstenite::Message::Binary(_)))) => got.push(m),
                Some(Ok(_)) => {}
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(got[0], tungstenite::Message::text("hi"));
        assert_eq!(got[1], tungstenite::Message::binary(vec![1u8, 2, 3]));
        ws.close(None).await.unwrap();
        // The server's own refusal of a WebSocket comes through with its
        // close code and reason.
        let (mut ws, _) = open_socket(&format!("ws://{base}{}/v1/sandboxes/{id}/connect?refuse=1", wire::CLIENT_PREFIX), &token).await;
        assert_eq!(closed_with(&mut ws).await, (4401, "The sandbox token has expired.".to_owned()));

        // Each call took its session and its command back.
        settled(&s, &server).await;

        // A bad token: 401 in the daemon's shape, and nothing is queued.
        let other = sandbox_on(&s, &t.id, &server).await;
        let theirs = token_for(&s, &other, &t.id, &server).await;
        for (auth, status) in [(None, 401), (Some("nope".to_owned()), 401), (Some(theirs), 403)] {
            let mut req = http.get(format!("{url}/hello")).header("cookie", "pyo_session=abc");
            if let Some(a) = &auth {
                req = req.bearer_auth(a);
            }
            let r = req.send().await.unwrap();
            assert_eq!(r.status(), status, "{auth:?}");
            assert_eq!(r.headers()["content-type"], "application/json");
            let v: Value = r.json().await.unwrap();
            assert_eq!(v["type"], "error", "{v}");
            assert!(v["error"]["code"] == "unauthorized" || v["error"]["code"] == "forbidden", "{v}");
        }
        // A WebSocket with one is refused the daemon's way.
        let (mut ws, _) = open_socket(&format!("ws://{base}{}/v1/sandboxes/{id}/connect", wire::CLIENT_PREFIX), "nope").await;
        assert_eq!(closed_with(&mut ws).await.0, 4401);
        // Web pages, a sandbox that isn't there, and no such endpoint.
        let r = http.get(format!("{url}/web/6080/")).bearer_auth(&token).send().await.unwrap();
        assert_eq!(r.status(), 404);
        assert_eq!(error(&r.json().await.unwrap()), (Some("error".into()), Some(WEB_PAGES.into())));
        let r = http
            .get(format!("http://{base}{}/v1/sandboxes/sbx_abcdefghijklmnop/hello", wire::CLIENT_PREFIX))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "the token is for another sandbox");
        let r = http.get(format!("http://{base}{}/v1/report", wire::CLIENT_PREFIX)).bearer_auth(&token).send().await.unwrap();
        assert_eq!(r.status(), 404);
        // A body past the cap, said before it's sent.
        let req = Request::builder()
            .method("PUT")
            .uri(format!("{}/v1/sandboxes/{id}/files?path=/tmp/a", wire::CLIENT_PREFIX))
            .header("authorization", format!("Bearer {token}"))
            .header("content-length", (wire::RELAY_BODY_CAP + 1).to_string())
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
        // As many open as a server may have.
        for n in 0..wire::RELAY_MAX_OPEN {
            sqlx::query("INSERT INTO pyo.sandbox_relay_sessions (id, server_id, team_id) VALUES ($1, $2, $3)")
                .bind(format!("sbr_full{n}{id}"))
                .bind(&server)
                .bind(&t.id)
                .execute(&s.db)
                .await
                .unwrap();
        }
        let r = http.get(format!("{url}/hello")).bearer_auth(&token).send().await.unwrap();
        assert_eq!(r.status(), 429);
        assert!(r.headers().get("retry-after").is_some());
        sqlx::query("DELETE FROM pyo.sandbox_relay_sessions WHERE server_id = $1 AND id LIKE 'sbr_full%'")
            .bind(&server)
            .execute(&s.db)
            .await
            .unwrap();
        assert_eq!(left(&s, &server).await, (0, 0), "none of those was queued");

        // The server's end takes only its own, signed, fresh sessions.
        let path = format!("{}{}/sbr_nothing", wire::API_PREFIX, wire::RELAY_PATH);
        let unsigned = format!("ws://{base}{path}").into_client_request().unwrap();
        assert!(tokio_tungstenite::connect_async(unsigned).await.is_err());
        let mut forged = format!("ws://{base}{path}").into_client_request().unwrap();
        for (h, v) in again.sign(&key_id, "GET", &path, b"", pyo_proto::now_ms() / 1000) {
            forged.headers_mut().insert(h, v.parse().unwrap());
        }
        assert!(tokio_tungstenite::connect_async(forged).await.is_err(), "another key's signature");

        // A sandbox whose server is on a tailnet isn't called here.
        let on_tailnet = format!("sbs_tn{}", crate::ids::random_string(10).to_lowercase());
        sqlx::query(
            "INSERT INTO pyo.sandbox_servers (id, team_id, name, state, created_by, outbound, address, tailnet_name, joined_at)
             VALUES ($1, $2, 'sbx-tn', 'ready', 'test', true, '100.64.0.20', 'sbx-tn.tail1234.ts.net', now())",
        )
        .bind(&on_tailnet)
        .bind(&t.id)
        .execute(&s.db)
        .await
        .unwrap();
        let there = sandbox_on(&s, &t.id, &on_tailnet).await;
        let r = http
            .get(format!("http://{base}{}/v1/sandboxes/{there}/hello", wire::CLIENT_PREFIX))
            .bearer_auth(token_for(&s, &there, &t.id, &on_tailnet).await)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(error(&r.json().await.unwrap()).1.as_deref(), Some(ON_TAILNET));
        // One that ended isn't either.
        sqlx::query("UPDATE pyo.sandboxes SET state = 'stopped', ended_at = now() WHERE id = $1")
            .bind(&other)
            .execute(&s.db)
            .await
            .unwrap();
        let r = http
            .get(format!("http://{base}{}/v1/sandboxes/{other}/hello", wire::CLIENT_PREFIX))
            .bearer_auth(token_for(&s, &other, &t.id, &server).await)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);

        // Its daemon is gone: the call waits for its socket, then says so,
        // a WebSocket with a close. Nothing stays queued.
        d.abort();
        let _ = d.await;
        let socket_url = format!("ws://{base}{}/v1/sandboxes/{id}/connect", wire::CLIENT_PREFIX);
        let (plain, (mut ws, _)) = tokio::join!(
            http.get(format!("{url}/hello")).bearer_auth(&token).send(),
            open_socket(&socket_url, &token),
        );
        let plain = plain.unwrap();
        assert_eq!(plain.status(), 504);
        assert_eq!(error(&plain.json().await.unwrap()).1.as_deref(), Some(OFFLINE));
        assert_eq!(closed_with(&mut ws).await, (4504, OFFLINE.to_owned()));
        settled(&s, &server).await;

        // Old sessions nothing took back are swept.
        sqlx::query("INSERT INTO pyo.sandbox_relay_sessions (id, server_id, team_id, created_at) VALUES ($1, $2, $3, now() - interval '10 minutes')")
            .bind(format!("sbr_old{id}"))
            .bind(&server)
            .bind(&t.id)
            .execute(&s.db)
            .await
            .unwrap();
        sweep(&s.db).await.unwrap();
        assert_eq!(left(&s, &server).await.0, 0);

        cleanup(&s, &t).await;
    })
}

/// Who gets a server without Tailscale, and what Pyo says about it: a
/// team with no Tailscale on a hosted Pyo, with a command that carries no
/// Tailscale key, a join that checks no tailnet, and URLs through Pyo.
/// Reset access picks again, so a team that sets up Tailscale moves its
/// server onto the tailnet, and back.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_team_with_no_tailscale_gets_a_server_without_it() {
    run_big(async {
        let s = state().await;
        let signer = Local::new();
        let t = team(&s.db, false).await;
        let keys_ = signer.public_keys();

        // The command: the flag, and no key.
        let j = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-r", None)).await.unwrap();
        assert!(j.relay && j.tailscale_key.is_empty());
        let cmd = j.command("https://scripts.example.com", crate::join::SandboxFiles::Release("0.52.1"));
        assert!(cmd.contains(" --no-tailscale ") && !cmd.contains("--tailscale-key"), "{cmd}");
        let (relay, via, draft): (bool, Option<String>, bool) =
            sqlx::query_as("SELECT relay, via_cluster, draft FROM pyo.sandbox_servers WHERE id = $1")
                .bind(&j.server_id)
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!((relay, via, draft), (true, None, false));

        // The join: its code, its key and what it can run. No tailnet.
        let key = new_key();
        let mut no_runtime = bare_ask(&j.server_id, &j.code, &key);
        no_runtime.capability.as_mut().unwrap().runtime = pyo_proto::sandbox::Runtime::None;
        let e = outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &no_runtime).await.unwrap_err();
        assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
        let j = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-r", None)).await.unwrap();
        let bad_key = ask(&j.server_id, &j.code, "not-a-key", "", "");
        let e = outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &bad_key).await.unwrap_err();
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        let j = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-r", None)).await.unwrap();
        // As an older daemon's JSON would have it, and as the new one's.
        let sent: wire::JoinRequest = serde_json::from_value(json!({
            "serverId": j.server_id, "code": j.code, "publicKey": key.public_key(),
            "address": "", "hostname": "", "tailnetName": "", "jailUid": 998, "jailGid": 998,
        }))
        .unwrap();
        let a = outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &sent).await.unwrap();
        assert_eq!(a.config["outbound"]["relay"], true);
        assert_eq!(a.config["outbound"]["tailnetName"], "");
        assert_eq!(a.config["outbound"]["pyoUrl"], "https://agent.example.com");
        assert_eq!(a.config["listen"], ":7070", "nowhere: the daemon reads it as no address");
        let (address, name, joined): (Option<String>, Option<String>, bool) =
            sqlx::query_as("SELECT address, tailnet_name, joined_at IS NOT NULL FROM pyo.sandbox_servers WHERE id = $1")
                .bind(&j.server_id)
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!((address, name, joined), (None, None, true));
        let e = outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &sent).await.unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN, "a code works once");

        // What the API shows: the server, and a sandbox on it.
        sqlx::query("UPDATE pyo.sandbox_servers SET state = 'ready', last_report_at = now() WHERE id = $1")
            .bind(&j.server_id)
            .execute(&s.db)
            .await
            .unwrap();
        let mut c = s.db.acquire().await.unwrap();
        let v = crate::sandbox::server_views(&mut c, std::slice::from_ref(&t.id), Some(&j.server_id)).await.unwrap().remove(0);
        drop(c);
        assert_eq!((v["throughPyo"].clone(), v["tailnetName"].clone(), v["outbound"].clone()), (json!(true), Value::Null, json!(true)), "{v}");
        let id = sandbox_on(&s, &t.id, &j.server_id).await;
        let (conn, view) = reached_at("https://pyo.example", async {
            let conn = crate::sandbox::connection(&s, &id, &t.id, &j.server_id).await.unwrap();
            let view = crate::sandbox::sandbox_views(&s.db, std::slice::from_ref(&t.id), Some(id.as_str()), false).await.unwrap().remove(0);
            (conn, view)
        })
        .await;
        assert_eq!(conn.url, "https://pyo.example/api/sandbox-proxy");
        assert!(conn.through_pyo && conn.web_url.is_none());
        let conn = serde_json::to_value(&conn).unwrap();
        assert_eq!(conn["throughPyo"], true);
        assert!(conn.get("webUrl").is_none(), "web pages need the tailnet: {conn}");
        assert_eq!(view["url"], "https://pyo.example/api/sandbox-proxy");
        assert_eq!(view["throughPyo"], true);
        // The token Pyo hands out is one it takes.
        let verifying = keys::verifying_keys(&s.db, &s.sealer).await.unwrap();
        let claims = keys::check_client_token(&verifying, conn["token"].as_str().unwrap(), &id).unwrap();
        assert!(keys::is_client(&claims) && claims.srv == j.server_id);

        // The team sets up Tailscale: Reset access moves the server onto
        // the tailnet, with a key, and its join checks the tailnet again.
        sqlx::query("INSERT INTO pyo.team_tailscale (team_id, holder_cluster_id, client_id, suffix, machines) VALUES ($1, $2, 'kT', $3, $4)")
            .bind(&t.id)
            .bind(&t.holder)
            .bind(&t.suffix)
            .bind(json!([{ "nodeId": "n1", "hostname": "sbx-1" }]))
            .execute(&s.db)
            .await
            .unwrap();
        let agent = holder_agent(s.db.clone(), t.holder.clone());
        let moved = reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::Hosted).await;
        agent.abort();
        let moved = moved.unwrap();
        assert!(!moved.relay && moved.tailscale_key.starts_with("tskey-auth-"));
        let cmd = moved.command("https://scripts.example.com", crate::join::SandboxFiles::Release("0.52.1"));
        assert!(cmd.contains(" --tailscale-key 'tskey-auth-") && !cmd.contains("--no-tailscale"), "{cmd}");
        let e = outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &bare_ask(&moved.server_id, &moved.code, &key))
            .await
            .unwrap_err();
        assert_eq!(e.message, crate::sandbox::join::Refusal::BadAddress.message(), "no tailnet address");
        let agent = holder_agent(s.db.clone(), t.holder.clone());
        let moved = reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::Hosted).await;
        agent.abort();
        let moved = moved.unwrap();
        let on = ask(&moved.server_id, &moved.code, &key.public_key(), "sbx-1", &format!("sbx-1.{}", t.suffix));
        let a = outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &on).await.unwrap();
        assert!(a.config["outbound"].get("relay").is_none());
        let (relay, via, name): (bool, Option<String>, Option<String>) =
            sqlx::query_as("SELECT relay, via_cluster, tailnet_name FROM pyo.sandbox_servers WHERE id = $1")
                .bind(&j.server_id)
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!((relay, via, name), (false, Some(t.holder.clone()), Some(format!("sbx-1.{}", t.suffix))));
        // A Tailscale that's set up but can't hand out a key is an error,
        // never a quiet move off the tailnet.
        sqlx::query("UPDATE pyo.clusters SET status = 'unreachable' WHERE id = $1").bind(&t.holder).execute(&s.db).await.unwrap();
        let e = reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::Hosted).await.unwrap_err();
        assert_eq!(e.status, StatusCode::CONFLICT, "{}", e.message);
        let e = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-new", None)).await.unwrap_err();
        assert_eq!(e.status, StatusCode::CONFLICT, "{}", e.message);
        // And back, once the team has none again.
        sqlx::query("DELETE FROM pyo.team_tailscale WHERE team_id = $1").bind(&t.id).execute(&s.db).await.unwrap();
        let back = reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::Hosted).await.unwrap();
        assert!(back.relay && back.tailscale_key.is_empty());
        let mut c = s.db.acquire().await.unwrap();
        let v = crate::sandbox::server_views(&mut c, std::slice::from_ref(&t.id), Some(&j.server_id)).await.unwrap().remove(0);
        drop(c);
        assert_eq!((v["throughPyo"].clone(), v["tailnetName"].clone()), (json!(true), Value::Null), "{v}");

        // A self-hosted Pyo: with no Tailscale for the team's server at
        // all, it joins without, at Pyo's public HTTPS address, or not at
        // all. (Another test's cluster may stand in for the one Pyo runs
        // on, with Tailscale: then there's one for it.)
        sqlx::query("UPDATE pyo.clusters SET tailscale = NULL WHERE id = $1").bind(&t.holder).execute(&s.db).await.unwrap();
        if crate::tailscale::host(&s.db).await.unwrap().is_none() {
            let nowhere = Where { pyo_name: None, tailnet_api: Some("http://localhost:8000".into()), public: None };
            let new = |name: &'static str| Add { team: Some(t.id.as_str()), name, edge: None, id: None };
            let e = add(&s, &signer, &t.admin, new("sbx-sh"), &nowhere).await.unwrap_err();
            assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, NO_HTTPS));
            let public = Where { public: Some("https://pyo.example".into()), ..nowhere.clone() };
            let j = add(&s, &signer, &t.admin, new("sbx-sh"), &public).await.unwrap();
            assert!(j.relay && j.tailscale_key.is_empty());
            assert_eq!(j.pyo_url, "https://pyo.example");
            let a = outbound::join(&s.db, &s.sealer, &keys_, "https://unused.example.com", false, &bare_ask(&j.server_id, &j.code, &key))
                .await
                .unwrap();
            assert_eq!(a.config["outbound"]["relay"], true);
            assert_eq!(a.config["outbound"]["pyoUrl"], "https://pyo.example");
            // Update and Reset access pick the same way.
            let again = reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::SelfHosted(public)).await.unwrap();
            assert!(again.relay);
            let e = reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::SelfHosted(nowhere)).await.unwrap_err();
            assert_eq!(e.message, NO_HTTPS);
        }
        cleanup(&s, &t).await;
    })
}

/// The Add sandbox server form's server: made with the form's id, changed
/// under it until it joins, taken back when the form is left, kept when
/// asked, and swept only when it's a draft nobody came back for.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn the_forms_server_follows_the_form_until_it_joins() {
    run_big(async {
        let s = state().await;
        let signer = Local::new();
        let (t, other) = (team(&s.db, false).await, team(&s.db, false).await);
        let keys_ = signer.public_keys();
        let run = crate::ids::random_string(8).to_lowercase();
        let id = format!("sbs_form{run}");
        let row = |id: &str| {
            let (db, id) = (s.db.clone(), id.to_owned());
            async move {
                sqlx::query_as::<_, (String, Option<String>, bool, String)>(
                    "SELECT name, edge_domain, draft, state FROM pyo.sandbox_servers WHERE id = $1",
                )
                .bind(id)
                .fetch_optional(&db)
                .await
                .unwrap()
            }
        };
        assert_eq!(CODES_PER_TEAM.max, 120, "room for a form that asks as it's filled in");

        // Made with the form's id, as a draft.
        let first = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sb", Some(&id))).await.unwrap();
        assert_eq!(first.server_id, id);
        assert_eq!(row(&id).await, Some(("sb".into(), None, true, "joining".into())));
        // Asked again: renamed, its edge domain set, and a new code. The
        // one before stops working.
        let mut ask2 = code_ask(&t, "sbx-form", Some(&id));
        ask2.edge_domain = Some("sbx.example.com".into());
        let second = create_join_code(&s, &signer, &t.admin, ask2).await.unwrap();
        assert_eq!(second.server_id, id);
        assert_ne!(second.code, first.code);
        assert_eq!(row(&id).await, Some(("sbx-form".into(), Some("sbx.example.com".into()), true, "joining".into())));
        let key = new_key();
        let e = outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &bare_ask(&id, &first.code, &key))
            .await
            .unwrap_err();
        assert_eq!(e.message, crate::sandbox::join::Refusal::Used.message());
        // The same name again is its own.
        create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-form", Some(&id))).await.unwrap();
        assert_eq!(row(&id).await.unwrap().1, None, "the edge domain as asked now");
        let servers: i64 = sqlx::query_scalar("SELECT count(*) FROM pyo.sandbox_servers WHERE team_id = $1")
            .bind(&t.id)
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert_eq!(servers, 1, "one server, however often the form asked");
        // Nothing in the activity yet: a draft isn't an added server.
        let added = || {
            let (db, team) = (s.db.clone(), t.id.clone());
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM pyo.activity WHERE team_id = $1 AND data->>'title' LIKE 'Added the sandbox server%'",
                )
                .bind(team)
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        assert_eq!(added().await, 0);

        // Another server's name is taken, and what isn't an id is refused.
        let taken = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-taken", None)).await.unwrap();
        assert_eq!(added().await, 1, "one added by name is in the activity");
        let e = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-taken", Some(&id))).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, "A sandbox server has that name already."));
        assert_eq!(row(&id).await.unwrap().0, "sbx-form", "nothing changed");
        for bad in ["srv_abcdef", "sbs_", "sbs_UPPER", "sbs_a/../b"] {
            let e = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-x", Some(bad))).await.unwrap_err();
            assert_eq!(e.status, StatusCode::BAD_REQUEST, "{bad}");
        }
        // Another team's id reads as not found, and nothing changes.
        let e = create_join_code(&s, &signer, &other.admin, code_ask(&other, "sbx-theirs", Some(&id))).await.unwrap_err();
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        let e = create_join_code(&s, &signer, &other.admin, code_ask(&other, "sbx-form", Some(&id))).await.unwrap_err();
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        assert_eq!(row(&id).await.unwrap().0, "sbx-form");

        // Leaving the form takes it back. Twice is fine.
        let e = crate::sandbox::remove_server(&s, &t.developer, &id, false, true).await.unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        let v = crate::sandbox::remove_server(&s, &t.admin, &id, false, true).await.unwrap();
        assert_eq!((v["ok"].clone(), v["removed"].clone(), v["joined"].clone()), (json!(true), json!(true), json!(false)));
        assert_eq!(row(&id).await, None);
        let v = crate::sandbox::remove_server(&s, &t.admin, &id, false, true).await.unwrap();
        assert_eq!((v["removed"].clone(), v["joined"].clone()), (json!(false), json!(false)));
        assert_eq!(added().await, 1);

        // Once it joined it's a server: the form's id is refused, and
        // leaving the form leaves it alone.
        let j = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-form", Some(&id))).await.unwrap();
        outbound::join(&s.db, &s.sealer, &keys_, "https://agent.example.com", true, &bare_ask(&id, &j.code, &key))
            .await
            .unwrap();
        assert!(!row(&id).await.unwrap().2, "no draft any more");
        assert_eq!(added().await, 2, "added, now that it joined");
        let e = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-other", Some(&id))).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, JOINED_ALREADY));
        let v = crate::sandbox::remove_server(&s, &t.admin, &id, false, true).await.unwrap();
        assert_eq!((v["removed"].clone(), v["joined"].clone()), (json!(false), json!(true)));
        assert_eq!(row(&id).await.unwrap().0, "sbx-form");
        // Reset access makes it wait again, but it joined once: still no draft.
        reset_access(&s, &signer, &t.admin, &id, &Mode::Hosted).await.unwrap();
        let v = crate::sandbox::remove_server(&s, &t.admin, &id, false, true).await.unwrap();
        assert_eq!(v["removed"], false);
        let e = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-other", Some(&id))).await.unwrap_err();
        assert_eq!(e.message, JOINED_ALREADY);
        // Without `draft`, removing works as before.
        let v = crate::sandbox::remove_server(&s, &t.admin, &id, false, false).await.unwrap();
        assert_eq!(v["removed"], true);
        assert_eq!(row(&id).await, None);

        // Drafts whose form went away: swept a day after their last code
        // ran out. Never one that's kept, one someone came back to for a
        // new command, or a server added any other way.
        let ids: Vec<String> = ["lost", "fresh", "kept", "reset"].iter().map(|n| format!("sbs_{n}{run}")).collect();
        for (i, id) in ids.iter().enumerate() {
            create_join_code(&s, &signer, &t.admin, code_ask(&t, &format!("sbx-d{i}"), Some(id))).await.unwrap();
        }
        let (lost, fresh, kept, reset) = (&ids[0], &ids[1], &ids[2], &ids[3]);
        let e = crate::sandbox::keep_server(&s, &t.developer, kept).await.unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        crate::sandbox::keep_server(&s, &t.admin, kept).await.unwrap();
        crate::sandbox::keep_server(&s, &t.admin, kept).await.unwrap();
        assert!(!row(kept).await.unwrap().2);
        assert_eq!(added().await, 3, "kept: added, once");
        reset_access(&s, &signer, &t.admin, reset, &Mode::Hosted).await.unwrap();
        assert!(!row(reset).await.unwrap().2);
        let old = |ids: Vec<String>| {
            let db = s.db.clone();
            async move {
                sqlx::query("UPDATE pyo.sandbox_servers SET created_at = now() - interval '3 days' WHERE id = ANY($1)")
                    .bind(&ids)
                    .execute(&db)
                    .await
                    .unwrap();
                sqlx::query("UPDATE pyo.sandbox_join_codes SET expires_at = now() - interval '2 days' WHERE server_id = ANY($1)")
                    .bind(&ids)
                    .execute(&db)
                    .await
                    .unwrap();
            }
        };
        old(vec![lost.clone(), kept.clone(), reset.clone(), taken.server_id.clone()]).await;
        // Its last code ran out an hour ago: someone may still come back.
        sqlx::query("UPDATE pyo.sandbox_servers SET created_at = now() - interval '3 days' WHERE id = $1").bind(fresh).execute(&s.db).await.unwrap();
        sqlx::query("UPDATE pyo.sandbox_join_codes SET expires_at = now() - interval '1 hour' WHERE server_id = $1").bind(fresh).execute(&s.db).await.unwrap();
        outbound::sweep_drafts(&s.db).await.unwrap();
        assert_eq!(row(lost).await, None, "the lost draft");
        for (id, why) in [(fresh, "its code ran out an hour ago"), (kept, "kept"), (reset, "someone came back"), (&taken.server_id, "added by name")] {
            assert!(row(id).await.is_some(), "{why}");
        }
        // The codes' own sweep doesn't change that.
        crate::sandbox::join::prune(&s.db).await.unwrap();
        outbound::sweep_drafts(&s.db).await.unwrap();
        assert!(row(fresh).await.is_some());

        // A self-hosted Pyo's form, for a team on a tailnet.
        let ts = team(&s.db, true).await;
        let at = Where {
            pyo_name: Some(format!("pyo.{}", ts.suffix)),
            tailnet_api: Some(format!("https://pyo.{}", ts.suffix)),
            public: None,
        };
        let sh = format!("sbs_sh{run}");
        let agent = holder_agent(s.db.clone(), ts.holder.clone());
        let a = add(&s, &signer, &ts.admin, Add { team: Some(ts.id.as_str()), name: "sb", edge: None, id: Some(sh.as_str()) }, &at).await;
        let b = add(&s, &signer, &ts.admin, Add { team: Some(ts.id.as_str()), name: "sbx-b", edge: Some("sbx.example.com".into()), id: Some(sh.as_str()) }, &at).await;
        agent.abort();
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!((a.server_id.as_str(), b.server_id.as_str()), (sh.as_str(), sh.as_str()));
        assert!(!b.relay && b.tailscale_key.starts_with("tskey-auth-") && b.tailscale_key != a.tailscale_key, "a new key each time");
        assert_eq!(row(&sh).await, Some(("sbx-b".into(), Some("sbx.example.com".into()), true, "joining".into())));
        let e = add(&s, &signer, &t.admin, Add { team: Some(t.id.as_str()), name: "sbx-b", edge: None, id: Some(sh.as_str()) }, &at).await.unwrap_err();
        assert_eq!(e.status, StatusCode::NOT_FOUND, "another team's");

        cleanup(&s, &ts).await;
        cleanup(&s, &other).await;
        cleanup(&s, &t).await;
    })
}

/// On a hosted Pyo a new sandbox server is a server its team's plan must
/// allow, as a cluster's is: refused with the plan's message when the code
/// is made, when Reset access gives one to a server that never joined, and
/// at the join when the plan changed since. A server that joined before
/// gets its new command, and joins again.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_new_sandbox_server_needs_a_seat_in_the_plan() {
    use crate::gate::test_plans::{NO_SEAT, NO_SEATS, install};
    run_big(async {
        let s = state().await;
        install();
        let signer = Local::new();
        let t = team(&s.db, false).await;
        let keys_ = signer.public_keys();
        let full = |on: bool| {
            let mut seats = NO_SEATS.lock().unwrap();
            if on {
                seats.insert(t.id.clone());
            } else {
                seats.remove(&t.id);
            }
        };
        let refused = |e: ApiError| assert_eq!((e.status, e.message.as_str()), (StatusCode::PAYMENT_REQUIRED, NO_SEAT));

        // No seat: no code, and no server is made.
        full(true);
        refused(create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-a", None)).await.unwrap_err());
        let servers: i64 = sqlx::query_scalar("SELECT count(*) FROM pyo.sandbox_servers WHERE team_id = $1")
            .bind(&t.id)
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert_eq!(servers, 0);

        // A code made while there was a seat: the join is refused once
        // there's none, and the code still works when there is again.
        full(false);
        let j = create_join_code(&s, &signer, &t.admin, code_ask(&t, "sbx-a", None)).await.unwrap();
        full(true);
        let key = new_key();
        let join = |code: String| {
            let (db, sealer, keys_, server, key) = (s.db.clone(), s.sealer.clone(), keys_.clone(), j.server_id.clone(), key.public_key());
            async move {
                let mut a = ask(&server, &code, &key, "", "");
                a.address = String::new();
                outbound::join(&db, &sealer, &keys_, "https://agent.example.com", true, &a).await
            }
        };
        refused(join(j.code.clone()).await.unwrap_err());
        let joined: bool = sqlx::query_scalar("SELECT joined_at IS NOT NULL FROM pyo.sandbox_servers WHERE id = $1")
            .bind(&j.server_id)
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert!(!joined);
        // Reset access for a server that never joined is refused too.
        refused(reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::Hosted).await.unwrap_err());
        full(false);
        join(j.code.clone()).await.unwrap();

        // Joined once: Reset access and the join again need no seat.
        full(true);
        let again = reset_access(&s, &signer, &t.admin, &j.server_id, &Mode::Hosted).await.unwrap();
        join(again.code).await.unwrap();
        full(false);
        cleanup(&s, &t).await;
    })
}
