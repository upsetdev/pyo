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
//! with its answer, when either side closes, or after its time limit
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
/// How long the closing handshake may take.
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
    let outbound = async {
        let mut buf = vec![0u8; 32 * 1024];
        let mut keepalive = tokio::time::interval(ping);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        keepalive.tick().await;
        loop {
            let sent = tokio::select! {
                _ = keepalive.tick() => to_pyo.send(Message::Ping(Default::default())).await,
                n = from_http.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => to_pyo.send(Message::binary(buf[..n].to_vec())).await,
                },
            };
            if sent.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        _ = inbound => {}
        _ = outbound => {}
        _ = tokio::time::sleep(life) => {}
    }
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
}
