//! The outbound client against a stand-in Pyo on this machine: what it
//! runs and refuses, its key's renewal, and how it stops when the key is
//! revoked. No VMs: the work is a stand-in too.
//!
//! Calls through Pyo, for a server with no tailnet, go to the daemon's
//! own handlers over a pool with one paused sandbox, which needs no VM
//! either: the stand-in hands out `relay` commands, takes the sockets the
//! daemon dials and speaks HTTP/1.1 on them, as Pyo does.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{OriginalUri, Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::StreamExt;
use pyo_proto::agentauth::{self, RequestKey};
use pyo_proto::sandbox::outbound::{self as wire, CommandEnvelope};
use pyo_proto::sandbox::token::{ANY_SANDBOX, Claims, SigningKey};
use pyo_proto::sandbox::wire::{Cmd, Scope};
use pyo_proto::sandbox::{
    CapabilityReport, CapacityReport, DaemonCommand, DaemonResult, ErrorCode, ExecRequest,
    ExecResult, NetworkMode, Runtime, SandboxSpec, SandboxState, SandboxStatus, ServerReport,
};
use pyo_proto::signing::{SandboxClaims, Signer, sha256_hex};
use serde_json::json;

use super::store::{KeyFile, State as Kept, Store};
use super::*;

const SERVER: &str = "sbs_one";
const TEAM: &str = "team_one";

// ── A stand-in Pyo ─────────────────────────────────────────────────────────

#[derive(Default)]
struct Fake {
    /// Key ids it takes, with their public keys.
    keys: Mutex<HashMap<String, String>>,
    queue: Mutex<Vec<CommandEnvelope>>,
    results: Mutex<Vec<(String, DaemonResult)>>,
    reports: AtomicUsize,
    polls: AtomicUsize,
    /// The key ids requests came with, in order.
    seen: Mutex<Vec<String>>,
    renewals: AtomicUsize,
    /// The key ids renewals were asked with.
    renewed_with: Mutex<Vec<String>>,
    revoked: AtomicBool,
    /// Joins answered 409 before one is taken.
    not_listed: AtomicUsize,
    join_answer: Mutex<Option<serde_json::Value>>,
    /// Whether servers join with no tailnet: no address and no names.
    no_tailnet: AtomicBool,
    /// Where the daemon's ends of calls through Pyo go, by their call.
    /// With nowhere to go, Pyo doesn't know the call.
    sockets: Mutex<Option<tokio::sync::mpsc::UnboundedSender<(String, WebSocket)>>>,
}

type F = State<Arc<Fake>>;

fn gone() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({ "error": wire::KEY_GONE })),
    )
        .into_response()
}

impl Fake {
    /// Checks a signed request as Pyo does. Its key id, or the answer.
    #[allow(clippy::result_large_err)]
    fn check(
        &self,
        h: &HeaderMap,
        method: &Method,
        uri: &Uri,
        body: &[u8],
    ) -> Result<String, Response> {
        let get = |k: &str| {
            h.get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned()
        };
        let (kid, sig) = (get(agentauth::KEY_HEADER), get(agentauth::SIGNATURE_HEADER));
        let pk = self.keys.lock().unwrap().get(&kid).cloned();
        let Some(pk) = pk.filter(|_| !self.revoked.load(Ordering::SeqCst)) else {
            return Err(gone());
        };
        let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or("");
        let now = crate::now_ms() as i64 / 1000;
        agentauth::verify(&pk, &kid, method.as_str(), path, body, &sig, now).map_err(|e| {
            (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({ "error": e.to_string() })),
            )
                .into_response()
        })?;
        self.seen.lock().unwrap().push(kid.clone());
        Ok(kid)
    }
}

async fn poll(State(f): F, h: HeaderMap, m: Method, OriginalUri(u): OriginalUri) -> Response {
    if let Err(r) = f.check(&h, &m, &u, b"") {
        return r;
    }
    assert!(h.contains_key(wire::INSTANCE_HEADER));
    f.polls.fetch_add(1, Ordering::SeqCst);
    let out: Vec<CommandEnvelope> = std::mem::take(&mut *f.queue.lock().unwrap());
    if out.is_empty() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    axum::Json(out).into_response()
}

async fn result(
    State(f): F,
    Path(id): Path<String>,
    h: HeaderMap,
    m: Method,
    OriginalUri(u): OriginalUri,
    b: Bytes,
) -> Response {
    if let Err(r) = f.check(&h, &m, &u, &b) {
        return r;
    }
    let r: DaemonResult = serde_json::from_slice(&b).unwrap();
    f.results.lock().unwrap().push((id, r));
    axum::Json(json!({ "ok": true })).into_response()
}

async fn report(
    State(f): F,
    h: HeaderMap,
    m: Method,
    OriginalUri(u): OriginalUri,
    b: Bytes,
) -> Response {
    if let Err(r) = f.check(&h, &m, &u, &b) {
        return r;
    }
    let r: ServerReport = serde_json::from_slice(&b).unwrap();
    assert_eq!(r.server_id, SERVER);
    f.reports.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({ "ok": true })).into_response()
}

async fn renew(
    State(f): F,
    h: HeaderMap,
    m: Method,
    OriginalUri(u): OriginalUri,
    b: Bytes,
) -> Response {
    let kid = match f.check(&h, &m, &u, &b) {
        Ok(k) => k,
        Err(r) => return r,
    };
    f.renewed_with.lock().unwrap().push(kid);
    let k: wire::RenewKey = serde_json::from_slice(&b).unwrap();
    let n = f.renewals.fetch_add(1, Ordering::SeqCst) + 1;
    let id = format!("sbsk_new{n}");
    f.keys.lock().unwrap().insert(id.clone(), k.public_key);
    axum::Json(wire::KeyAnswer {
        key_id: id,
        not_after: crate::now_ms() as i64 + 3_600_000,
    })
    .into_response()
}

async fn join(State(f): F, b: Bytes) -> Response {
    let ask: wire::JoinRequest = serde_json::from_slice(&b).unwrap();
    let on_tailnet = if f.no_tailnet.load(Ordering::SeqCst) {
        ("", "", "")
    } else {
        ("100.64.0.20", "sbx-1", "sbx-1.tail1234.ts.net")
    };
    assert_eq!(
        (
            ask.address.as_str(),
            ask.hostname.as_str(),
            ask.tailnet_name.as_str()
        ),
        on_tailnet
    );
    assert!(ask.capability.is_some());
    if f.not_listed.load(Ordering::SeqCst) > 0 {
        f.not_listed.fetch_sub(1, Ordering::SeqCst);
        return (
            StatusCode::CONFLICT,
            axum::Json(json!({ "error": "not listed yet" })),
        )
            .into_response();
    }
    if ask.code != "the-code" {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({ "error": "That join code isn't valid." })),
        )
            .into_response();
    }
    f.keys
        .lock()
        .unwrap()
        .insert("sbsk_joined".into(), ask.public_key);
    let mut a = f.join_answer.lock().unwrap().clone().unwrap();
    a["serverId"] = json!(ask.server_id);
    axum::Json(a).into_response()
}

/// The daemon's end of a call through Pyo: taken when its request is
/// signed and Pyo knows the call, and handed to the test.
async fn relay(
    State(f): F,
    Path(session): Path<String>,
    h: HeaderMap,
    m: Method,
    OriginalUri(u): OriginalUri,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(r) = f.check(&h, &m, &u, b"") {
        return r;
    }
    let Some(tx) = f.sockets.lock().unwrap().clone() else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(json!({ "error": "That call is over." })),
        )
            .into_response();
    };
    ws.on_upgrade(move |socket| async move {
        let _ = tx.send((session, socket));
    })
}

/// Serves the stand-in on this machine: its URL.
async fn serve(f: Arc<Fake>) -> String {
    let api = Router::new()
        .route(wire::JOIN_PATH, post(join))
        .route(wire::COMMANDS_PATH, get(poll))
        .route("/commands/{id}", post(result))
        .route(wire::REPORT_PATH, post(report))
        .route(wire::RENEW_KEY_PATH, post(renew))
        .route("/relay/{session}", get(relay))
        .with_state(f);
    let app = Router::new().nest(wire::API_PREFIX, api);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    format!("http://{addr}")
}

// ── A stand-in for the daemon's handlers ───────────────────────────────────

#[derive(Default)]
struct Ran(Mutex<Vec<DaemonCommand>>);

impl Work for Ran {
    fn run(&self, cmd: DaemonCommand) -> BoxFuture<'_, DaemonResult> {
        self.0.lock().unwrap().push(cmd.clone());
        Box::pin(async move {
            match cmd {
                DaemonCommand::Delete { id } => DaemonResult::Deleted { id },
                _ => DaemonResult::Error {
                    error: DaemonError::new(ErrorCode::Unsupported, "not here"),
                },
            }
        })
    }

    fn report(&self) -> ServerReport {
        ServerReport {
            protocol: 1,
            daemon_version: "test".into(),
            server_id: SERVER.into(),
            capability: CapabilityReport::default(),
            capacity: CapacityReport::default(),
            sandboxes: vec![],
            templates: vec![],
        }
    }
}

fn timing() -> Timing {
    Timing {
        poll_wait_secs: 1,
        report_every: Duration::from_millis(100),
        backoff_max: Duration::from_millis(200),
        backoff_min: Duration::from_millis(20),
        relay_ping: relay::KEEPALIVE,
        relay_life: Duration::from_secs(wire::RELAY_SOCKET_SECS),
    }
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pyo-sbx-out-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn signer() -> Signer {
    Signer::from_pkcs8(&Signer::generate_pkcs8().unwrap()).unwrap()
}

/// A command for `server` of `team`, signed by `s`, issued `age` ms ago.
fn envelope(
    s: &Signer,
    id: &str,
    server: &str,
    team: &str,
    seq: u64,
    cmd: &DaemonCommand,
    age: u64,
) -> CommandEnvelope {
    let json = serde_json::to_string(cmd).unwrap();
    let now = crate::now_ms() - age;
    let kind = serde_json::to_value(cmd).unwrap()["type"]
        .as_str()
        .unwrap()
        .to_owned();
    let (claims, sig) = s.sign_sandbox(&SandboxClaims {
        v: 1,
        id: id.into(),
        server: server.into(),
        team: team.into(),
        seq,
        iat: now,
        exp: now + 600_000,
        kind: kind.clone(),
        sha256: sha256_hex(json.as_bytes()),
    });
    CommandEnvelope {
        id: id.into(),
        kind,
        signed: pyo_proto::SignedCommandWire {
            claims,
            sig,
            kid: s.kid().into(),
            command: json,
            delegation: None,
        },
    }
}

/// What a server that joined the stand-in at `url` keeps on disk, with a
/// key good for `life_ms`, trusting `trusted`. And its config.
fn joined(
    name: &str,
    fake: &Arc<Fake>,
    url: String,
    trusted: &Signer,
    life_ms: i64,
) -> (Store, OutboundConfig) {
    let store = Store::new(&dir(name));
    let pkcs8 = RequestKey::generate_pkcs8().unwrap();
    let pk = RequestKey::from_pkcs8(&pkcs8).unwrap().public_key();
    fake.keys.lock().unwrap().insert("sbsk_first".into(), pk);
    let now = crate::now_ms() as i64;
    store
        .save_key(&KeyFile::new("sbsk_first", now + life_ms, now, &pkcs8))
        .unwrap();
    store
        .save_state(&Kept {
            server_id: SERVER.into(),
            team_id: TEAM.into(),
            command_keys: trusted.public_key(),
            last_seq: 0,
        })
        .unwrap();
    let cfg = OutboundConfig {
        pyo_url: url,
        team_id: TEAM.into(),
        tailnet_name: "sbx-1.tail1234.ts.net".into(),
        relay: false,
    };
    (store, cfg)
}

/// A client of a server that joined the stand-in, with a key good for
/// `life_ms`, trusting `trusted`.
async fn client(
    name: &str,
    fake: &Arc<Fake>,
    trusted: &Signer,
    life_ms: i64,
) -> (Arc<Client<Ran>>, Arc<Ran>, Store) {
    let url = serve(fake.clone()).await;
    let (store, cfg) = joined(name, fake, url, trusted, life_ms);
    let work = Arc::new(Ran::default());
    let c = Client::load(work.clone(), store.clone(), &cfg, SERVER, timing()).unwrap();
    (c, work, store)
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

fn delete(id: &str) -> DaemonCommand {
    DaemonCommand::Delete { id: id.into() }
}

// ── Tests ──────────────────────────────────────────────────────────────────

/// Only commands signed by a trusted key for this server and team, new and
/// unexpired, run. The rest are answered `forbidden` with the reason.
#[tokio::test]
async fn commands_run_only_when_signed_for_this_server_and_team() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let (c, ran, store) = client("verify", &fake, &s, 3_600_000).await;
    let good = envelope(&s, "sbc_a", SERVER, TEAM, 1, &delete("sbx_a"), 0);
    let mut tampered = envelope(&s, "sbc_g", SERVER, TEAM, 7, &delete("sbx_g"), 0);
    tampered.signed.command = serde_json::to_string(&delete("sbx_other")).unwrap();
    let mut renamed = envelope(&s, "sbc_i", SERVER, TEAM, 8, &delete("sbx_i"), 0);
    renamed.id = "sbc_other".into();
    let queue = vec![
        good.clone(),
        envelope(&s, "sbc_b", "sbs_two", TEAM, 2, &delete("sbx_b"), 0),
        envelope(&s, "sbc_c", SERVER, "team_two", 3, &delete("sbx_c"), 0),
        // Played again: the same command, signature and number.
        good,
        // Signed 20 minutes ago, for 10.
        envelope(&s, "sbc_e", SERVER, TEAM, 4, &delete("sbx_e"), 20 * 60_000),
        // Signed by a key this server doesn't trust.
        envelope(&signer(), "sbc_f", SERVER, TEAM, 5, &delete("sbx_f"), 0),
        tampered,
        renamed,
        envelope(&s, "sbc_h", SERVER, TEAM, 9, &delete("sbx_h"), 0),
        // Signed for this server, but a sandbox of another team.
        envelope(
            &s,
            "sbc_k",
            SERVER,
            TEAM,
            10,
            &DaemonCommand::Create {
                spec: pyo_proto::sandbox::SandboxSpec::new("sbx_k", "team_two", "stp_x"),
            },
            0,
        ),
    ];
    *fake.queue.lock().unwrap() = queue;
    let run = tokio::spawn(c.clone().run());
    until("every answer", || fake.results.lock().unwrap().len() == 10).await;
    let ran_ids: Vec<String> = ran
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| c.sandbox_id().map(str::to_owned))
        .collect();
    assert_eq!(ran_ids, ["sbx_a", "sbx_h"]);
    let results: HashMap<String, DaemonResult> =
        fake.results.lock().unwrap().iter().cloned().collect();
    let why = |id: &str| match &results[id] {
        DaemonResult::Error { error } => {
            assert_eq!(error.code, ErrorCode::Forbidden, "{id}: {error}");
            error.message.clone()
        }
        other => panic!("{id} ran: {other:?}"),
    };
    assert!(
        why("sbc_b").contains("another sandbox server"),
        "{}",
        why("sbc_b")
    );
    assert!(why("sbc_c").contains("another team"), "{}", why("sbc_c"));
    assert!(why("sbc_e").contains("expired"), "{}", why("sbc_e"));
    assert!(why("sbc_f").contains("doesn't trust"), "{}", why("sbc_f"));
    assert!(
        why("sbc_g").contains("changed after it was signed"),
        "{}",
        why("sbc_g")
    );
    assert!(
        why("sbc_other").contains("id doesn't match"),
        "{}",
        why("sbc_other")
    );
    assert!(why("sbc_k").contains("another team"), "{}", why("sbc_k"));
    // The replay is answered under the first one's id: refused this time.
    assert_eq!(
        fake.results
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == "sbc_a")
            .count(),
        2
    );
    assert!(matches!(results["sbc_h"], DaemonResult::Deleted { .. }));
    // The last number taken is on disk.
    assert_eq!(store.state().unwrap().last_seq, 10);
    // A command numbered before the last one is refused.
    fake.queue
        .lock()
        .unwrap()
        .push(envelope(&s, "sbc_j", SERVER, TEAM, 6, &delete("sbx_j"), 0));
    until("the old number's answer", || {
        fake.results
            .lock()
            .unwrap()
            .iter()
            .any(|(id, _)| id == "sbc_j")
    })
    .await;
    assert!(
        !ran.0
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.sandbox_id() == Some("sbx_j"))
    );
    fake.revoked.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&store.dir);
}

/// The key renews at half its life, with the key before it, and every
/// request after that uses the new one, also after a restart.
#[tokio::test]
async fn the_key_renews_at_half_its_life() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let (c, _, store) = client("renew", &fake, &s, 1_000).await;
    let run = tokio::spawn(c.clone().run());
    until("a renewal", || fake.renewals.load(Ordering::SeqCst) == 1).await;
    // Renewed with the first key.
    assert_eq!(*fake.renewed_with.lock().unwrap(), ["sbsk_first"]);
    let reports = fake.reports.load(Ordering::SeqCst);
    until("a report with the new key", || {
        fake.reports.load(Ordering::SeqCst) > reports + 1
    })
    .await;
    assert_eq!(fake.seen.lock().unwrap().last().unwrap(), "sbsk_new1");
    assert_eq!(c.key_id(), "sbsk_new1");
    let kept = store.key().unwrap();
    assert_eq!(kept.key_id, "sbsk_new1");
    assert!(kept.not_after > crate::now_ms() as i64 + 3_000_000);
    // Past the first key's life, it keeps working: no second renewal yet.
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert!(!c.stopped());
    assert_eq!(fake.renewals.load(Ordering::SeqCst), 1);
    fake.revoked.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&store.dir);
}

/// A revoked key stops the client: no more polls, reports or renewals.
/// A key past its end does the same without asking Pyo.
#[tokio::test]
async fn a_revoked_key_stops_it() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let (c, _, store) = client("revoke", &fake, &s, 3_600_000).await;
    let run = tokio::spawn(c.clone().run());
    until("a report", || fake.reports.load(Ordering::SeqCst) > 0).await;
    // The first one Pyo took is noted with this process, for sandbox.sh.
    let noted = store.dir.join(store::REPORTED_FILE);
    until("the note of it", || noted.exists()).await;
    assert_eq!(
        std::fs::read_to_string(&noted).unwrap(),
        std::process::id().to_string()
    );
    fake.revoked.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();
    assert!(c.stopped());
    let (polls, reports) = (
        fake.polls.load(Ordering::SeqCst),
        fake.reports.load(Ordering::SeqCst),
    );
    // Taken back: it still doesn't call.
    fake.revoked.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        (
            fake.polls.load(Ordering::SeqCst),
            fake.reports.load(Ordering::SeqCst)
        ),
        (polls, reports)
    );
    let _ = std::fs::remove_dir_all(&store.dir);

    // A key whose time is over.
    let (c, _, store) = client("expired", &fake, &s, -1).await;
    tokio::time::timeout(Duration::from_secs(5), c.clone().run())
        .await
        .unwrap();
    assert!(c.stopped());
    let _ = std::fs::remove_dir_all(&store.dir);
}

#[test]
fn execs_over_the_channel_are_capped() {
    let req = |t: Option<u64>| DaemonCommand::Exec {
        id: "sbx_1".into(),
        request: ExecRequest {
            cmd: Cmd::Shell("true".into()),
            cwd: None,
            env: Default::default(),
            stdin: None,
            timeout_ms: t,
        },
    };
    for (asked, got) in [
        (None, 60_000),
        (Some(1_000), 1_000),
        (Some(0), wire::EXEC_MAX_MS),
        (Some(3_600_000), wire::EXEC_MAX_MS),
    ] {
        let mut c = req(asked);
        limit(&mut c);
        let DaemonCommand::Exec { request, .. } = c else {
            unreachable!()
        };
        assert_eq!(request.timeout_ms, Some(got), "{asked:?}");
    }
    let mut r = DaemonResult::Exec {
        result: ExecResult {
            exit_code: Some(0),
            signal: None,
            // A two-byte character across the cap.
            stdout: format!("{}é{}", "a".repeat(wire::OUTPUT_CAP - 1), "b".repeat(10)),
            stderr: "fine".into(),
            truncated: false,
            timed_out: false,
            duration_ms: 1,
        },
    };
    trim(&mut r);
    let DaemonResult::Exec { result } = r else {
        unreachable!()
    };
    assert!(result.truncated);
    assert_eq!(result.stdout.len(), wire::OUTPUT_CAP - 1);
    assert_eq!(result.stderr, "fine");
}

// ── The join ───────────────────────────────────────────────────────────────

fn answer_config(root: &std::path::Path) -> serde_json::Value {
    json!({
        "serverId": SERVER, "teamId": TEAM, "keyId": "sbsk_joined", "notAfter": crate::now_ms() + 86_400_000,
        "commandKeys": "",
        "config": {
            "serverId": SERVER, "listen": "100.64.0.20:7070", "root": root,
            "firecracker": "/x/firecracker", "kernel": "/x/vmlinux", "envd": "/x/pyo-envd", "keys": [],
            "outbound": { "pyoUrl": "https://agent.example.com", "teamId": TEAM, "tailnetName": "sbx-1.tail1234.ts.net" }
        }
    })
}

#[test]
fn tailscale_status_names_the_server() {
    let t = join::parse_status(
        br#"{"Self": {"HostName": "sbx-1", "DNSName": "sbx-1.tail1234.ts.net.", "TailscaleIPs": ["fd7a:115c:a1e0::1", "100.64.0.20"]}}"#,
    )
    .unwrap();
    assert_eq!(
        t,
        join::Tailnet {
            address: "100.64.0.20".into(),
            hostname: "sbx-1".into(),
            name: "sbx-1.tail1234.ts.net".into()
        }
    );
    assert!(join::parse_status(br#"{"Self": {"HostName": "sbx-1", "TailscaleIPs": []}}"#).is_err());
    assert!(join::parse_status(br#"{"BackendState": "NeedsLogin"}"#).is_err());
}

/// The join asks again while the tailnet doesn't list the server, keeps its
/// key, state and config root's only, and removes the join file. It
/// refuses command keys other than the join command's.
#[tokio::test]
async fn a_join_keeps_the_key_and_the_config() {
    use std::os::unix::fs::PermissionsExt;
    let fake = Arc::new(Fake::default());
    let url = serve(fake.clone()).await;
    let s = signer();
    let d = dir("join");
    let pool = d.join("pool");
    let mut a = answer_config(&pool);
    a["commandKeys"] = json!(s.public_key());
    *fake.join_answer.lock().unwrap() = Some(a);
    fake.not_listed.store(2, Ordering::SeqCst);
    let join_file = d.join("join.json");
    let write_join = |code: &str, key: &str| {
        // As sandbox.sh writes it: the join request without its key.
        let j = json!({
            "pyoUrl": url, "serverId": SERVER, "code": code, "commandKeys": key,
            "address": "100.64.0.20", "hostname": "sbx-1", "tailnetName": "sbx-1.tail1234.ts.net",
            "jailUid": 998, "jailGid": 997, "capability": CapabilityReport::default(),
        });
        crate::edge::write_private(&join_file, j.to_string().as_bytes()).unwrap();
    };
    let opts = || join::Options {
        retry: Duration::from_millis(20),
        deadline: Duration::from_secs(5),
        tailscale: "tailscale".into(),
    };
    let config = d.join("config.json");
    write_join("the-code", &s.public_key());
    let a = join::join(&config, &join_file, None, opts()).await.unwrap();
    assert_eq!(a.key_id, "sbsk_joined");
    assert!(!join_file.exists());
    let store = Store::new(&pool);
    let kept = store.state().unwrap();
    assert_eq!(
        (
            kept.server_id.as_str(),
            kept.team_id.as_str(),
            kept.last_seq
        ),
        (SERVER, TEAM, 0)
    );
    assert_eq!(kept.command_keys, s.public_key());
    assert_eq!(store.key().unwrap().key_id, "sbsk_joined");
    for f in [
        config.clone(),
        pool.join(store::KEY_FILE),
        pool.join(store::STATE_FILE),
    ] {
        let mode = std::fs::metadata(&f).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{}", f.display());
    }
    let cfg = crate::config::Config::load(&config).unwrap();
    assert_eq!(cfg.outbound.unwrap().team_id, TEAM);

    // Pyo's refusal, in its words.
    write_join("wrong", &s.public_key());
    let e = join::join(&config, &join_file, None, opts())
        .await
        .unwrap_err();
    assert_eq!(
        e.to_string(),
        "Pyo refused this server. That join code isn't valid."
    );
    // Command keys that aren't the join command's.
    write_join("the-code", &signer().public_key());
    let e = join::join(&config, &join_file, None, opts())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("command keys"), "{e}");
    // A bad command key never reaches Pyo.
    write_join("the-code", "not a key");
    let e = join::join(&config, &join_file, None, opts())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("command key"), "{e}");
    // Never listed: it gives up once the code would run out.
    fake.not_listed.store(1000, Ordering::SeqCst);
    write_join("the-code", &s.public_key());
    let e = join::join(
        &config,
        &join_file,
        None,
        join::Options {
            retry: Duration::from_millis(20),
            deadline: Duration::from_millis(200),
            tailscale: "tailscale".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("ran out"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A server with no tailnet joins with its code alone: no address and no
/// names go to Pyo, `tailscale` never runs, and its config keeps the way
/// it joined. A command for the other way is refused.
#[tokio::test]
async fn a_join_with_no_tailnet_never_asks_tailscale() {
    use std::os::unix::fs::PermissionsExt;
    let fake = Arc::new(Fake::default());
    fake.no_tailnet.store(true, Ordering::SeqCst);
    let url = serve(fake.clone()).await;
    let s = signer();
    let d = dir("join-relay");
    let pool = d.join("pool");
    // A `tailscale` that leaves a mark when it runs.
    let ran = d.join("tailscale-ran");
    let tailscale = d.join("tailscale");
    std::fs::write(
        &tailscale,
        format!(
            "#!/bin/sh\ntouch '{}'\necho '{{\"Self\": {{\"HostName\": \"sbx-1\", \"DNSName\": \"sbx-1.tail1234.ts.net.\", \"TailscaleIPs\": [\"100.64.0.20\"]}}}}'\n",
            ran.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&tailscale, std::fs::Permissions::from_mode(0o755)).unwrap();
    let opts = || join::Options {
        retry: Duration::from_millis(20),
        deadline: Duration::from_secs(5),
        tailscale: tailscale.display().to_string(),
    };
    let answer = |relay: bool| {
        let mut a = answer_config(&pool);
        a["commandKeys"] = json!(s.public_key());
        a["config"]["listen"] = json!(":7070");
        a["config"]["outbound"] =
            json!({ "pyoUrl": "https://pyo.example", "teamId": TEAM, "tailnetName": "" });
        if relay {
            a["config"]["outbound"]["relay"] = json!(true);
        }
        a
    };
    let join_file = d.join("join.json");
    // As sandbox.sh writes it with --no-tailscale: no address and no names.
    let write_join = || {
        let j = json!({
            "pyoUrl": url, "serverId": SERVER, "code": "the-code", "commandKeys": s.public_key(),
            "relay": true, "jailUid": 998, "jailGid": 997, "capability": CapabilityReport::default(),
        });
        crate::edge::write_private(&join_file, j.to_string().as_bytes()).unwrap();
    };
    let config = d.join("config.json");

    *fake.join_answer.lock().unwrap() = Some(answer(true));
    write_join();
    // Pyo's stand-in checks that the address and the names came empty.
    let a = join::join(&config, &join_file, None, opts()).await.unwrap();
    assert_eq!(a.key_id, "sbsk_joined");
    assert!(!join_file.exists());
    assert!(!ran.exists(), "tailscale ran");
    let cfg = crate::config::Config::load(&config).unwrap();
    let out = cfg.outbound.unwrap();
    assert!(out.relay);
    assert_eq!(out.tailnet_name, "");
    assert!(cfg.listen.ip().is_unspecified());
    assert!(Store::new(&pool).joined());

    // A 409 isn't a tailnet to wait for: it ends the join with Pyo's reason.
    fake.not_listed.store(1, Ordering::SeqCst);
    write_join();
    let e = join::join(&config, &join_file, None, opts())
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "Pyo refused this server. not listed yet");
    assert_eq!(fake.not_listed.load(Ordering::SeqCst), 0);

    // Pyo answers for a server on the tailnet: the command joined it the
    // other way, and nothing of the answer is kept.
    let before = std::fs::read(&config).unwrap();
    *fake.join_answer.lock().unwrap() = Some(answer(false));
    write_join();
    let e = join::join(&config, &join_file, None, opts())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("on your tailnet"), "{e}");
    assert!(e.to_string().contains("fresh command"), "{e}");
    assert_eq!(std::fs::read(&config).unwrap(), before);
    assert!(!ran.exists(), "tailscale ran");

    // And the other way round: a command for the tailnet, a server Pyo
    // keeps with no tailnet. Here `tailscale` is asked, as before.
    fake.no_tailnet.store(false, Ordering::SeqCst);
    *fake.join_answer.lock().unwrap() = Some(answer(true));
    let j = json!({
        "pyoUrl": url, "serverId": SERVER, "code": "the-code", "commandKeys": s.public_key(),
        "jailUid": 998, "jailGid": 997, "capability": CapabilityReport::default(),
    });
    crate::edge::write_private(&join_file, j.to_string().as_bytes()).unwrap();
    let e = join::join(&config, &join_file, None, opts())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("without Tailscale"), "{e}");
    assert!(ran.exists(), "tailscale didn't run");
    assert_eq!(std::fs::read(&config).unwrap(), before);
    let _ = std::fs::remove_dir_all(&d);
}

// ── Calls through Pyo ──────────────────────────────────────────────────────

/// The sandbox the daemon has: paused, so it's there without a VM.
const SANDBOX: &str = "sbx_abcdefghijklmnop";

/// A client token for `sbx`, as Pyo signs one.
fn token(key: &SigningKey, sbx: &str, team: &str, scopes: &[Scope]) -> String {
    let now = crate::now_ms() / 1000;
    key.sign(&Claims {
        kid: String::new(),
        sbx: sbx.into(),
        team: team.into(),
        srv: SERVER.into(),
        iat: now,
        exp: now + 600,
        scopes: scopes.to_vec(),
    })
}

/// The daemon's own handlers over the pool `root`, with [`SANDBOX`] left
/// there paused by a daemon before. They take tokens signed by `tokens`.
async fn handlers(root: &std::path::Path, tokens: &SigningKey) -> Arc<crate::api::AppState> {
    let cfg: crate::config::Config = serde_json::from_value(json!({
        "serverId": SERVER,
        "listen": "127.0.0.1:0",
        "root": root,
        "firecracker": "/nonexistent/firecracker",
        "kernel": "/nonexistent/vmlinux",
        "envd": "/nonexistent/pyo-envd",
        "keys": [tokens.verifying_key()],
    }))
    .unwrap();
    let layout = crate::storage::Layout::new(root, false);
    let fc = crate::firecracker::Firecracker {
        firecracker: "/nonexistent/firecracker".into(),
        kernel: "/nonexistent/vmlinux".into(),
        jailer: None,
        cpu_template: None,
        serial: false,
    };
    let status = SandboxStatus {
        id: SANDBOX.into(),
        team: TEAM.into(),
        template: "node-22".into(),
        state: SandboxState::Paused,
        runtime: Runtime::Firecracker,
        cpus: 1,
        memory_mib: 512,
        disk_mib: 2048,
        network: NetworkMode::None,
        labels: Default::default(),
        created_at: 1,
        started_at: Some(1),
        expires_at: None,
        start_ms: None,
        from_snapshot: false,
        memory_used: None,
        error: None,
        ports: Vec::new(),
    };
    let record = json!({
        "spec": SandboxSpec::new(SANDBOX, TEAM, "node-22"),
        "status": status,
        "pid": null,
    });
    let vm = layout.vm_dir(SANDBOX);
    std::fs::create_dir_all(&vm).unwrap();
    std::fs::write(vm.join("sandbox.json"), record.to_string()).unwrap();
    let capability = CapabilityReport {
        runtime: Runtime::Firecracker,
        ..Default::default()
    };
    let keys = cfg.keys.clone();
    let mgr = crate::manager::Manager::new(cfg, layout, fc, capability);
    assert_eq!(mgr.adopt().await, 1);
    Arc::new(crate::api::AppState {
        mgr: Arc::new(mgr),
        keys,
        server_id: SERVER.into(),
    })
}

/// A daemon that joined the stand-in, with its own handlers. `relay`: it
/// has no tailnet, so its clients come through Pyo.
async fn daemon(
    name: &str,
    fake: &Arc<Fake>,
    trusted: &Signer,
    tokens: &SigningKey,
    relay: bool,
    timing: Timing,
) -> (Arc<Client<crate::api::AppState>>, Store) {
    let url = serve(fake.clone()).await;
    let (store, mut cfg) = joined(name, fake, url, trusted, 3_600_000);
    if relay {
        cfg.relay = true;
        cfg.tailnet_name = String::new();
    }
    let work = handlers(&store.dir, tokens).await;
    let c = Client::load(work, store.clone(), &cfg, SERVER, timing).unwrap();
    (c, store)
}

/// Pyo's side of calls through it: it queues `relay` commands and takes
/// the sockets the daemon dials for them.
struct Calls {
    fake: Arc<Fake>,
    signer: Signer,
    seq: u64,
    sockets: tokio::sync::mpsc::UnboundedReceiver<(String, WebSocket)>,
}

impl Calls {
    fn new(fake: &Arc<Fake>, signer: Signer) -> Calls {
        let (tx, sockets) = tokio::sync::mpsc::unbounded_channel();
        *fake.sockets.lock().unwrap() = Some(tx);
        Calls {
            fake: fake.clone(),
            signer,
            seq: 0,
            sockets,
        }
    }

    /// Queues the command for one more call: the command's id.
    fn ask(&mut self) -> String {
        self.seq += 1;
        let id = format!("sbc_{}", self.seq);
        let cmd = DaemonCommand::Relay {
            session: format!("sbr_{}", self.seq),
        };
        let env = envelope(&self.signer, &id, SERVER, TEAM, self.seq, &cmd, 0);
        self.fake.queue.lock().unwrap().push(env);
        id
    }

    /// The next socket the daemon dialed, and the call it's for.
    async fn dialed(&mut self) -> (String, WebSocket) {
        tokio::time::timeout(Duration::from_secs(10), self.sockets.recv())
            .await
            .expect("the daemon dials")
            .expect("the stand-in is there")
    }

    /// Asks for one call and takes the daemon's socket for it.
    async fn open(&mut self) -> WebSocket {
        self.ask();
        let (session, ws) = self.dialed().await;
        assert_eq!(session, format!("sbr_{}", self.seq));
        ws
    }

    /// The daemon's answer to the command `id`.
    async fn answer(&self, id: &str) -> DaemonResult {
        let found = || {
            let all = self.fake.results.lock().unwrap();
            all.iter().find(|(i, _)| i == id).map(|(_, r)| r.clone())
        };
        until("a command's answer", || found().is_some()).await;
        found().unwrap()
    }
}

/// Pyo's end of a call as the bytes of its connection: binary messages
/// either way, and a close once the stream is dropped.
fn bytes(mut ws: WebSocket) -> tokio::io::DuplexStream {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (near, far) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let (mut rd, mut wr) = tokio::io::split(far);
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            tokio::select! {
                m = ws.recv() => match m {
                    Some(Ok(WsMessage::Binary(b))) => {
                        if wr.write_all(&b).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                },
                n = rd.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let m = WsMessage::Binary(buf[..n].to_vec().into());
                        if ws.send(m).await.is_err() {
                            break;
                        }
                    }
                },
            }
        }
        let _ = ws.send(WsMessage::Close(None)).await;
    });
    near
}

/// One plain call on a tunnel, as Pyo makes it: the status, whether the
/// daemon ends the connection with it, and the body.
async fn call(
    io: tokio::io::DuplexStream,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, bool, Vec<u8>) {
    use http_body_util::BodyExt;
    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(io))
            .await
            .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut req = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header("host", "sandbox");
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = req.body(http_body_util::Empty::<Bytes>::new()).unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), sender.send_request(req))
        .await
        .expect("the daemon answers")
        .unwrap();
    let status = res.status();
    let closes = res
        .headers()
        .get("connection")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"close"));
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, closes, body)
}

/// The daemon's error in an answer's body: its code and message.
fn refusal(body: &[u8]) -> (String, String) {
    let v: serde_json::Value = serde_json::from_slice(body)
        .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(body)));
    assert_eq!(v["type"], "error", "{v}");
    (
        v["error"]["code"].as_str().unwrap().to_owned(),
        v["error"]["message"].as_str().unwrap().to_owned(),
    )
}

/// A client's WebSocket to the sandbox on a tunnel, its token named as a
/// subprotocol: the code and reason the daemon closes it with.
async fn connect(io: tokio::io::DuplexStream, token: &str) -> (u16, String) {
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut req = format!("ws://sandbox/v1/sandboxes/{SANDBOX}/connect")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "sec-websocket-protocol",
        format!("pyo, pyo.token.{token}").parse().unwrap(),
    );
    let (mut ws, res) = tokio_tungstenite::client_async(req, io).await.unwrap();
    assert_eq!(res.headers()["sec-websocket-protocol"], "pyo");
    match tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .expect("the daemon closes it")
    {
        Some(Ok(Message::Close(Some(c)))) => (u16::from(c.code), c.reason.to_string()),
        other => panic!("expected a close, got {other:?}"),
    }
}

/// Stops a client and removes what it kept.
async fn stop<W: Work>(fake: &Arc<Fake>, run: tokio::task::JoinHandle<()>, c: &Client<W>, store: &Store) {
    fake.revoked.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();
    assert!(c.stopped());
    let _ = std::fs::remove_dir_all(&store.dir);
}

/// A call through Pyo reaches the daemon's client API with the checks it
/// makes on the tailnet: a token Pyo signed for the sandbox opens it, and
/// anything else is refused in the daemon's own words. Coming through Pyo
/// opens nothing by itself.
#[tokio::test]
async fn calls_through_pyo_are_checked_like_on_the_tailnet() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let tokens = SigningKey::generate("k1");
    let (c, store) = daemon("relay-calls", &fake, &s, &tokens, true, timing()).await;
    let mut calls = Calls::new(&fake, s);
    let run = tokio::spawn(c.clone().run());
    let sandbox = format!("/v1/sandboxes/{SANDBOX}");
    let good = token(&tokens, SANDBOX, TEAM, &[Scope::Exec]);

    // A valid token: the sandbox, as on the tailnet. The connection ends
    // with the answer, and the call with it.
    let (status, closes, body) = call(bytes(calls.open().await), "GET", &sandbox, Some(&good)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["type"], "sandbox", "{v}");
    assert_eq!(v["sandbox"]["id"], SANDBOX, "{v}");
    assert_eq!(v["sandbox"]["state"], json!(SandboxState::Paused), "{v}");
    assert!(closes, "one call a socket");
    // The command was answered once the socket was open.
    assert_eq!(calls.answer("sbc_1").await, DaemonResult::Relaying);
    until("the call to end", || c.calls_open() == 0).await;

    // No token, or one Pyo didn't sign: the daemon's usual 401.
    let (status, _, body) = call(bytes(calls.open().await), "GET", &sandbox, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        refusal(&body),
        ("unauthorized".into(), "A sandbox token is needed.".into())
    );
    let forged = token(&SigningKey::generate("k1"), SANDBOX, TEAM, &[Scope::Exec]);
    let (status, _, body) = call(bytes(calls.open().await), "GET", &sandbox, Some(&forged)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (code, why) = refusal(&body);
    assert_eq!(code, "unauthorized");
    assert!(why.contains("signature is wrong"), "{why}");
    // A token for another team, and one of Pyo's own from before 0.52.0.
    let other = token(&tokens, SANDBOX, "team_two", &[Scope::Exec]);
    let (status, _, body) = call(bytes(calls.open().await), "GET", &sandbox, Some(&other)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(refusal(&body).1.contains("another team"));
    let admin = token(&tokens, ANY_SANDBOX, "", &[Scope::Admin]);
    let (status, _, body) = call(bytes(calls.open().await), "GET", &sandbox, Some(&admin)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(refusal(&body).1, crate::api::ADMIN_REFUSED);
    // A token without the scope a call needs.
    let files = format!("{sandbox}/files/list?path=/");
    let (status, _, body) = call(bytes(calls.open().await), "GET", &files, Some(&good)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(refusal(&body).0, "forbidden");

    // The web pages never come through Pyo: no such route, with any token.
    let ports = token(&tokens, SANDBOX, TEAM, &[Scope::Ports]);
    for page in ["web/6080", "web/6080/", "web/6080/vnc.html?pyo_token=x"] {
        let path = format!("{sandbox}/{page}");
        let (status, closes, body) = call(bytes(calls.open().await), "GET", &path, Some(&ports)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{page}");
        assert!(body.is_empty(), "{page}: {}", String::from_utf8_lossy(&body));
        assert!(closes, "{page}");
    }
    // The health check needs no token, as on the tailnet.
    let (status, _, _) = call(bytes(calls.open().await), "GET", "/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);

    // The WebSocket upgrades on the tunnel, and the daemon closes it with
    // the reason, as it does on the tailnet: a bad token, then a good one
    // for a sandbox that's paused.
    let (code, why) = connect(bytes(calls.open().await), &forged).await;
    assert_eq!(code, 4401, "{why}");
    assert!(why.contains("signature is wrong"), "{why}");
    let (code, why) = connect(bytes(calls.open().await), &good).await;
    assert_eq!(code, 4409, "{why}");
    assert!(why.contains("paused"), "{why}");

    until("every call to end", || c.calls_open() == 0).await;
    // Every one of them was answered `relaying`.
    let answers = fake.results.lock().unwrap().clone();
    assert_eq!(answers.len() as u64, calls.seq);
    assert!(
        answers.iter().all(|(_, r)| *r == DaemonResult::Relaying),
        "{answers:?}"
    );
    stop(&fake, run, &c, &store).await;
}

/// The socket carries one connection: binary messages are its bytes, text
/// is ignored, pings are answered, and the daemon pings too. It ends when
/// Pyo's side closes, and after its time limit.
#[tokio::test]
async fn a_call_ends_when_pyo_closes_it_or_its_time_is_over() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let tokens = SigningKey::generate("k1");
    let quick = Timing {
        relay_ping: Duration::from_millis(50),
        ..timing()
    };
    let (c, store) = daemon("relay-ends", &fake, &s, &tokens, true, quick).await;
    let mut calls = Calls::new(&fake, s);
    let run = tokio::spawn(c.clone().run());
    async fn next(ws: &mut WebSocket) -> Option<Result<WsMessage, axum::Error>> {
        tokio::time::timeout(Duration::from_secs(10), ws.recv())
            .await
            .expect("a message from the daemon")
    }

    let mut ws = calls.open().await;
    until("the call to open", || c.calls_open() == 1).await;
    // The daemon pings a quiet socket.
    assert!(matches!(next(&mut ws).await, Some(Ok(WsMessage::Ping(_)))));
    // It answers a ping itself, and takes text for nothing.
    ws.send(WsMessage::Ping("are you there".into())).await.unwrap();
    ws.send(WsMessage::Text("not part of the connection".into()))
        .await
        .unwrap();
    loop {
        match next(&mut ws).await {
            Some(Ok(WsMessage::Pong(p))) => {
                assert_eq!(&p[..], b"are you there");
                break;
            }
            Some(Ok(WsMessage::Ping(_))) => {}
            other => panic!("expected a pong, got {other:?}"),
        }
    }
    // The request in two messages, split anywhere: its bytes are one stream.
    let good = token(&tokens, SANDBOX, TEAM, &[Scope::Exec]);
    let request =
        format!("GET /v1/sandboxes/{SANDBOX} HTTP/1.1\r\nhost: sandbox\r\nauthorization: Bearer {good}\r\n\r\n");
    let (head, tail) = request.as_bytes().split_at(request.len() / 2);
    ws.send(WsMessage::Binary(head.to_vec().into())).await.unwrap();
    ws.send(WsMessage::Binary(tail.to_vec().into())).await.unwrap();
    let mut answer = Vec::new();
    loop {
        match next(&mut ws).await {
            Some(Ok(WsMessage::Binary(b))) => answer.extend_from_slice(&b),
            Some(Ok(WsMessage::Ping(_))) => {}
            // The daemon closes the socket after the answer.
            Some(Ok(WsMessage::Close(_))) | None => break,
            other => panic!("expected the answer, got {other:?}"),
        }
    }
    let answer = String::from_utf8_lossy(&answer).into_owned();
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
    assert!(answer.contains("\"type\":\"sandbox\""), "{answer}");
    until("the answered call to end", || c.calls_open() == 0).await;

    // Pyo's side closes a call before it asked anything: the call is over.
    let mut ws = calls.open().await;
    until("the call to open", || c.calls_open() == 1).await;
    ws.send(WsMessage::Close(None)).await.unwrap();
    until("the closed call to end", || c.calls_open() == 0).await;
    // And when its connection just goes away.
    let ws = calls.open().await;
    until("the call to open", || c.calls_open() == 1).await;
    drop(ws);
    until("the dropped call to end", || c.calls_open() == 0).await;
    stop(&fake, run, &c, &store).await;

    // A call that stays open ends at its time limit: the daemon closes it.
    let fake = Arc::new(Fake::default());
    let s = signer();
    let short = Timing {
        relay_life: Duration::from_millis(300),
        ..timing()
    };
    let (c, store) = daemon("relay-life", &fake, &s, &tokens, true, short).await;
    let mut calls = Calls::new(&fake, s);
    let run = tokio::spawn(c.clone().run());
    let mut ws = calls.open().await;
    let opened = tokio::time::Instant::now();
    loop {
        match next(&mut ws).await {
            Some(Ok(WsMessage::Close(_))) | None => break,
            Some(Ok(WsMessage::Ping(_))) => {}
            other => panic!("expected a close, got {other:?}"),
        }
    }
    assert!(opened.elapsed() >= Duration::from_millis(250));
    until("the call past its time to end", || c.calls_open() == 0).await;
    stop(&fake, run, &c, &store).await;
}

/// The daemon may answer before Pyo sent the whole request: a body over
/// the limit is refused partway. The answer still arrives whole, though
/// Pyo keeps sending the rest of the body, which nothing reads any more.
#[tokio::test]
async fn an_answer_sent_before_the_request_ended_arrives_whole() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let tokens = SigningKey::generate("k1");
    let (c, store) = daemon("relay-early", &fake, &s, &tokens, true, timing()).await;
    let mut calls = Calls::new(&fake, s);
    let run = tokio::spawn(c.clone().run());
    let good = token(&tokens, SANDBOX, TEAM, &[Scope::Exec]);

    // A few times: the answer and the rest of the body cross each other.
    for _ in 0..8 {
        let mut ws = calls.open().await;
        // An exec with a body twice what the daemon takes.
        let chunk = vec![b' '; 64 * 1024];
        let chunks = 64;
        let head = format!(
            "POST /v1/sandboxes/{SANDBOX}/exec HTTP/1.1\r\nhost: sandbox\r\nauthorization: Bearer {good}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            chunk.len() * chunks
        );
        ws.send(WsMessage::Binary(head.into_bytes().into()))
            .await
            .unwrap();
        for _ in 0..chunks {
            // The daemon may have closed the call already.
            if ws.send(WsMessage::Binary(chunk.clone().into())).await.is_err() {
                break;
            }
        }
        let mut answer = Vec::new();
        loop {
            let next = tokio::time::timeout(Duration::from_secs(10), ws.recv())
                .await
                .expect("a message from the daemon");
            match next {
                Some(Ok(WsMessage::Binary(b))) => answer.extend_from_slice(&b),
                Some(Ok(WsMessage::Ping(_))) => {}
                // The daemon closes the socket after the answer.
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                other => panic!("expected the answer, got {other:?}"),
            }
        }
        let answer = String::from_utf8_lossy(&answer).into_owned();
        assert!(
            answer.starts_with("HTTP/1.1 413 "),
            "the answer was lost or cut: {answer:?}"
        );
        let (head, body) = answer.split_once("\r\n\r\n").expect("the answer's head");
        let length: usize = head
            .lines()
            .find_map(|l| {
                let (name, value) = l.split_once(':')?;
                if name.eq_ignore_ascii_case("content-length") {
                    value.trim().parse().ok()
                } else {
                    None
                }
            })
            .expect("the answer's content-length");
        assert_eq!(body.len(), length, "{answer:?}");
        until("the call to end", || c.calls_open() == 0).await;
    }
    stop(&fake, run, &c, &store).await;
}

/// At most `RELAY_MAX_OPEN` calls are open at once: one more is answered
/// with an error, and a slot is free again once a call ends. A call Pyo
/// doesn't know (the dial is refused) is an error too, and holds no slot.
#[tokio::test]
async fn open_calls_are_capped() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let tokens = SigningKey::generate("k1");
    let (c, store) = daemon("relay-cap", &fake, &s, &tokens, true, timing()).await;
    let mut calls = Calls::new(&fake, s);
    let run = tokio::spawn(c.clone().run());

    let ids: Vec<String> = (0..=wire::RELAY_MAX_OPEN).map(|_| calls.ask()).collect();
    let mut open = Vec::new();
    for _ in 0..wire::RELAY_MAX_OPEN {
        open.push(calls.dialed().await.1);
    }
    let mut relaying = 0;
    let mut refused = Vec::new();
    for id in &ids {
        match calls.answer(id).await {
            DaemonResult::Relaying => relaying += 1,
            DaemonResult::Error { error } => refused.push(error),
            other => panic!("{id}: {other:?}"),
        }
    }
    assert_eq!(relaying, wire::RELAY_MAX_OPEN);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].code, ErrorCode::NoCapacity);
    assert_eq!(refused[0].message, relay::TOO_MANY);
    assert_eq!(c.calls_open(), wire::RELAY_MAX_OPEN);
    // No socket was dialed for the one over.
    assert!(calls.sockets.try_recv().is_err());

    // One ends: there's room for one more, and only one.
    drop(open.pop());
    until("a slot to free", || c.calls_open() == wire::RELAY_MAX_OPEN - 1).await;
    open.push(calls.open().await);
    let id = calls.ask();
    assert!(matches!(
        calls.answer(&id).await,
        DaemonResult::Error { error } if error.code == ErrorCode::NoCapacity
    ));
    drop(open);
    until("every call to end", || c.calls_open() == 0).await;

    // Pyo doesn't know the call: the dial is refused, the answer says so
    // in Pyo's words, and no slot is held.
    *fake.sockets.lock().unwrap() = None;
    let id = calls.ask();
    match calls.answer(&id).await {
        DaemonResult::Error { error } => {
            assert_eq!(error.code, ErrorCode::Runtime, "{error}");
            assert!(error.message.contains("That call is over."), "{error}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(c.calls_open(), 0);
    stop(&fake, run, &c, &store).await;
}

/// A daemon that browsers and SDKs call on the tailnet refuses the
/// command, and dials nothing.
#[tokio::test]
async fn a_server_on_the_tailnet_takes_no_calls_through_pyo() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let tokens = SigningKey::generate("k1");
    let (c, store) = daemon("relay-off", &fake, &s, &tokens, false, timing()).await;
    let mut calls = Calls::new(&fake, s);
    let run = tokio::spawn(c.clone().run());
    let id = calls.ask();
    match calls.answer(&id).await {
        DaemonResult::Error { error } => {
            assert_eq!(error.code, ErrorCode::Forbidden, "{error}");
            assert_eq!(error.message, relay::REFUSED);
        }
        other => panic!("{other:?}"),
    }
    assert!(calls.sockets.try_recv().is_err());
    assert_eq!(c.calls_open(), 0);
    // Its other commands run as before.
    let seq = calls.seq + 1;
    let env = envelope(&calls.signer, "sbc_get", SERVER, TEAM, seq, &DaemonCommand::Get { id: SANDBOX.into() }, 0);
    fake.queue.lock().unwrap().push(env);
    assert!(matches!(
        calls.answer("sbc_get").await,
        DaemonResult::Sandbox { .. }
    ));
    stop(&fake, run, &c, &store).await;
}

/// A call is dialed with the key in use, also one that was just renewed.
#[tokio::test]
async fn a_call_is_dialed_with_the_renewed_key() {
    let fake = Arc::new(Fake::default());
    let s = signer();
    let tokens = SigningKey::generate("k1");
    let url = serve(fake.clone()).await;
    // A short-lived key: it renews at half its life, a second in. Not
    // shorter: on a busy machine the answer could come after the old key
    // ran out, and the client stops with no key that works.
    let (store, mut cfg) = joined("relay-renew", &fake, url, &s, 2000);
    cfg.relay = true;
    let work = handlers(&store.dir, &tokens).await;
    let c = Client::load(work, store.clone(), &cfg, SERVER, timing()).unwrap();
    let mut calls = Calls::new(&fake, s);
    let run = tokio::spawn(c.clone().run());
    until("a renewal", || fake.renewals.load(Ordering::SeqCst) == 1).await;
    until("the new key in use", || c.key_id() == "sbsk_new1").await;
    // Past the first key's life.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let before = fake.seen.lock().unwrap().len();
    let ws = calls.open().await;
    assert_eq!(calls.answer("sbc_1").await, DaemonResult::Relaying);
    // The stand-in took the dial's signature under the new key.
    assert!(
        fake.seen.lock().unwrap()[before..]
            .iter()
            .all(|k| k == "sbsk_new1")
    );
    drop(ws);
    until("the call to end", || c.calls_open() == 0).await;
    stop(&fake, run, &c, &store).await;
}
