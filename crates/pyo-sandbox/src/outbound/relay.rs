//! One client call through Pyo, for a server with no tailnet
//! (docs/cloud-sandbox-servers.md, "Without Tailscale").
//!
//! Pyo's `relay` command names a call. The daemon dials Pyo's end of it,
//! a WebSocket signed like its other requests, and serves one HTTP/1.1
//! connection on it: Pyo is the client, and the daemon answers with its
//! client API ([`crate::api::tunnel_router`]), the same routes and the
//! same token checks as on the tailnet, without the web pages. Nothing
//! is trusted for having come this way.
//!
//! Each binary message is the next bytes of that connection, in either
//! direction. Text messages are ignored, and a close ends it. The daemon
//! pings every [`KEEPALIVE`] and answers Pyo's pings itself. A call ends
//! when Pyo closes it, once it has the whole answer (or after
//! [`CLOSE_TIMEOUT`]), when the socket fails, or after its time limit
//! ([`pyo_proto::sandbox::outbound::RELAY_SOCKET_SECS`]).

use std::time::Duration;

use futures::{SinkExt, StreamExt};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

/// A ping this often keeps a quiet call open through proxies that close
/// idle connections (Cloudflare: after 100 seconds).
pub const KEEPALIVE: Duration = Duration::from_secs(30);
/// How long Pyo has to send the call's request once the socket is open.
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
/// How long Pyo has to close a call after its answer, and how long the
/// closing handshake may take.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// The most held of each direction between the socket and the connection.
const BUFFER: usize = 64 * 1024;

/// The answer of a daemon that browsers and SDKs call on the tailnet.
pub const REFUSED: &str = "This server doesn't take calls through Pyo.";
/// The answer with [`pyo_proto::sandbox::outbound::RELAY_MAX_OPEN`] calls
/// open already.
pub const TOO_MANY: &str = "This sandbox server has too many calls open. Try again in a moment.";

/// Whether `session` is an id Pyo makes (`sbr_…`): it goes into a path.
pub fn valid_session(session: &str) -> bool {
    (1..=128).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Serves one call on `ws` with `app`, until it ends or `life` is over.
pub async fn serve<S>(ws: WebSocketStream<S>, app: axum::Router, ping: Duration, life: Duration)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (near, far) = tokio::io::duplex(BUFFER);
    let svc = hyper_util::service::TowerToHyperService::new(app);
    // Ends with the call's answer, or hands the connection to the
    // WebSocket it upgraded to, which then ends with it.
    let http = tokio::spawn(async move {
        let _ = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEAD_TIMEOUT)
            .serve_connection(TokioIo::new(far), svc)
            .with_upgrades()
            .await;
    });
    carry(ws, near, ping, life).await;
    // The connection saw its end close. A request still running stops.
    http.abort();
}

/// Carries bytes between the socket's binary messages and `io` until
/// either ends or `life` is over, then closes the socket.
async fn carry<S>(ws: WebSocketStream<S>, io: tokio::io::DuplexStream, ping: Duration, life: Duration)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut to_pyo, mut from_pyo) = ws.split();
    let (mut from_http, mut to_http) = tokio::io::split(io);
    // Each direction on its own: one that waits never holds the other.
    let inbound = async {
        // The connection may answer before Pyo sent the whole request (a
        // body over its limit) and read no more. What Pyo still sends is
        // dropped then, and the call goes on until the answer is out:
        // `outbound` ends it.
        let mut reading = true;
        while let Some(Ok(msg)) = from_pyo.next().await {
            match msg {
                Message::Binary(b) => {
                    if reading && to_http.write_all(&b).await.is_err() {
                        reading = false;
                    }
                }
                Message::Close(_) => break,
                // Text isn't part of the connection. Pings are answered
                // as they're read.
                _ => {}
            }
        }
    };
    tokio::pin!(inbound);
    // Whether the connection ended, its answer all sent.
    let outbound = async {
        let mut buf = vec![0u8; 32 * 1024];
        let mut keepalive = tokio::time::interval(ping);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        keepalive.tick().await;
        loop {
            let sent = tokio::select! {
                _ = keepalive.tick() => to_pyo.send(Message::Ping(Default::default())).await,
                n = from_http.read(&mut buf) => match n {
                    Ok(0) | Err(_) => return true,
                    Ok(n) => to_pyo.send(Message::binary(buf[..n].to_vec())).await,
                },
            };
            if sent.is_err() {
                return false;
            }
        }
    };
    let call = async {
        tokio::select! {
            _ = &mut inbound => {}
            answered = outbound => {
                // Pyo closes once it has the whole answer. Closing first
                // can lose the answer's last bytes: a proxy on the way
                // (Cloudflare) may drop what comes right before a close.
                if answered {
                    let _ = tokio::time::timeout(CLOSE_TIMEOUT, &mut inbound).await;
                }
            }
        }
    };
    let _ = tokio::time::timeout(life, call).await;
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, to_pyo.close()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_id_goes_into_a_path() {
        assert!(valid_session("sbr_0aB-9"));
        assert!(!valid_session(""));
        assert!(!valid_session("sbr_1/../join"));
        assert!(!valid_session("sbr_1?x=1"));
        assert!(!valid_session(&"a".repeat(129)));
    }

    /// The daemon keeps the socket open after its answer until Pyo
    /// closes it: a close right behind the answer can lose the answer.
    #[tokio::test]
    async fn pyo_closes_a_call_after_the_answer() {
        use tokio_tungstenite::tungstenite::protocol::Role;
        let (near, far) = tokio::io::duplex(64 * 1024);
        let daemon = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
        let mut pyo = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
        let app = axum::Router::new().route(
            "/v1/health",
            axum::routing::get(|| async { ([(hyper::header::CONNECTION, "close")], "ok") }),
        );
        let call = tokio::spawn(serve(daemon, app, KEEPALIVE, Duration::from_secs(60)));

        pyo.send(Message::binary(b"GET /v1/health HTTP/1.1\r\nhost: sandbox\r\n\r\n".to_vec()))
            .await
            .unwrap();
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n\r\nok") {
            match pyo.next().await {
                Some(Ok(Message::Binary(b))) => answer.extend_from_slice(&b),
                other => panic!("expected the answer, got {other:?}"),
            }
        }
        assert!(answer.starts_with(b"HTTP/1.1 200"));

        // Nothing more comes, not even a close, until Pyo closes.
        let more = tokio::time::timeout(Duration::from_millis(300), pyo.next()).await;
        assert!(more.is_err(), "the daemon sent {more:?} before Pyo closed");
        assert!(!call.is_finished());

        pyo.close(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), call)
            .await
            .expect("the call ends once Pyo closes")
            .unwrap();
    }
}
