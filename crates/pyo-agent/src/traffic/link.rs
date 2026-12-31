//! The agent's side of the traffic store: it brings the store Pyo's context,
//! sends the store's finished totals on to Pyo as its own signed requests,
//! and answers Pyo's queries for kept rows (QueryTraffic) from the store.

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use pyo_proto::{
    DeploySpec,
    traffic::{PortKey, TotalsBatch, TrafficAnswer, TrafficContext, TrafficQuery, port_key_string},
};
use serde_json::{Value, json};

use crate::Agent;

/// Pyo's context as the store last took it. Locked while a newer one is
/// fetched and sent, so an older one never replaces it.
pub type Sent = Arc<tokio::sync::Mutex<Option<TrafficContext>>>;

/// The longest a service's routes wait for the store to know them.
const WAIT: Duration = Duration::from_secs(10);

/// The store's token, from this agent's own (`token_for`).
pub fn token() -> &'static str {
    static T: OnceLock<String> = OnceLock::new();
    T.get_or_init(|| super::token_for(&std::env::var("PYO_AGENT_TOKEN").unwrap_or_default()))
}

fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(reqwest::Client::new)
}

async fn call(method: reqwest::Method, path: &str, body: Option<Vec<u8>>, timeout: Duration) -> anyhow::Result<Value> {
    let mut req = http()
        .request(method, format!("{}{path}", super::url()))
        .bearer_auth(token())
        .timeout(timeout);
    if let Some(b) = body {
        req = req.header("content-type", "application/json").body(b);
    }
    let res = req.send().await?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    anyhow::ensure!(status.is_success(), "the traffic store answered {status}");
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Pyo's query for kept rows, answered by the store.
pub async fn query(q: &TrafficQuery) -> anyhow::Result<TrafficAnswer> {
    let v = call(reqwest::Method::POST, "/query", Some(serde_json::to_vec(q)?), Duration::from_secs(20))
        .await
        .map_err(|e| anyhow::anyhow!("couldn't read the kept requests: {e:#}"))?;
    Ok(serde_json::from_value(v)?)
}

/// Before a service's routes are applied: the store learns its hosts and
/// ports, or it would drop their first requests and connections as nobody's
/// until the next minute's context. Pyo is asked only when the store doesn't
/// have them yet. The routes go on without it when it fails: `run` retries.
pub async fn before_routes(agent: &Agent, spec: &DeploySpec) {
    let learn = async {
        let mut sent = agent.traffic.lock().await;
        if sent.as_ref().is_some_and(|c| has(c, spec)) {
            return Ok(());
        }
        // No store: nothing to tell.
        if call(reqwest::Method::GET, "/status", None, Duration::from_secs(5)).await.is_err() {
            return Ok(());
        }
        push_context(agent, &mut sent).await
    };
    let failed = match tokio::time::timeout(WAIT, learn).await {
        Ok(Ok(())) => return,
        Ok(Err(e)) => format!("{e:#}"),
        Err(_) => "it took too long".to_owned(),
    };
    tracing::debug!(error = %failed, "traffic store's context not updated before the routes");
}

/// Whether a context has all of a service's hosts and public ports, as its.
fn has(ctx: &TrafficContext, spec: &DeploySpec) -> bool {
    let id = &spec.service.service_id;
    spec.domains.iter().all(|d| {
        let path = if d.path.is_empty() { "/" } else { &d.path };
        ctx.service_of(&d.hostname.to_lowercase(), path) == Some(id)
    }) && spec.ports.iter().filter(|p| p.proxied()).all(|p| {
        let listen = pyo_proto::proxy_listen_port(p.public()) as u16;
        let key = port_key_string(p.transport(), &PortKey::Listen(listen));
        ctx.ports.get(&key).is_some_and(|(owner, _)| owner == id)
    })
}

/// Every 15 seconds: the store's finished minutes to Pyo; every minute (and
/// at the start), Pyo's context to the store. Quiet while there's no store
/// (observability off, or it's starting).
pub async fn run(agent: Agent) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut n: u64 = 0;
    let mut warned = false;
    loop {
        tick.tick().await;
        // No store (observability is off, or it's starting): nothing to do.
        if call(reqwest::Method::GET, "/status", None, Duration::from_secs(5)).await.is_err() {
            continue;
        }
        if n.is_multiple_of(4)
            && let Err(e) = push_context(&agent, &mut *agent.traffic.lock().await).await
        {
            tracing::debug!(error = %format!("{e:#}"), "traffic store's context not updated");
        }
        n += 1;
        match send_totals(&agent).await {
            Ok(_) => warned = false,
            Err(e) if !warned => {
                tracing::warn!(error = %format!("{e:#}"), "couldn't send traffic totals; retrying");
                warned = true;
            }
            Err(_) => {}
        }
    }
}

async fn push_context(agent: &Agent, sent: &mut Option<TrafficContext>) -> anyhow::Result<()> {
    let mut ctx = agent.api.traffic_context().await?;
    // Room for what the team keeps: the store's volume grows, or the store
    // keeps less on one that can't.
    if ctx.max_mb > 0 {
        match crate::observability::fit_traffic_volume(&agent.kube, ctx.max_mb).await {
            Ok(mb) => ctx.max_mb = mb,
            Err(e) => tracing::debug!(error = %format!("{e:#}"), "kept requests' volume not checked"),
        }
    }
    call(reqwest::Method::PUT, "/context", Some(serde_json::to_vec(&ctx)?), Duration::from_secs(10)).await?;
    *sent = Some(ctx);
    Ok(())
}

/// Sends what the store has finished, oldest first, acknowledging each
/// batch Pyo took. Returns how many went.
async fn send_totals(agent: &Agent) -> anyhow::Result<usize> {
    let v = call(reqwest::Method::GET, "/totals", None, Duration::from_secs(10)).await?;
    let mut sent = 0;
    for b in v["batches"].as_array().into_iter().flatten() {
        let seq = b["seq"].as_u64().unwrap_or(0);
        let batch: TotalsBatch = serde_json::from_value(b["batch"].clone())?;
        agent.api.traffic_totals(&batch).await?;
        call(
            reqwest::Method::POST,
            "/totals/ack",
            Some(json!({ "upto": seq }).to_string().into_bytes()),
            Duration::from_secs(10),
        )
        .await?;
        sent += 1;
    }
    Ok(sent)
}

#[cfg(test)]
pub mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::traffic::{Store, router};

    thread_local! {
        /// The store a test's agent talks to, in place of the cluster's.
        pub static STORE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    async fn serve(app: axum::Router) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        url
    }

    /// A new service's port and website: a visitor who comes the moment the
    /// routes are written is counted, once. Hosts and ports that are
    /// nobody's still aren't kept, and a service the store has already
    /// doesn't ask Pyo again.
    #[tokio::test]
    async fn first_visitors_of_new_routes_are_counted() {
        let dir = std::env::temp_dir().join(format!("pyo-traffic-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(Store::open(dir.clone(), token().to_owned(), None).unwrap());
        STORE.set(Some(serve(router(store.clone())).await));
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let api = serve(axum::Router::new().route(
            "/api/agent/v1/traffic-context",
            axum::routing::get(move || {
                count.fetch_add(1, Ordering::SeqCst);
                std::future::ready(axum::Json(json!({
                    "hosts": { "shop.example.com": "svc_shop" },
                    "ports": { "ns-shop-tcp-5432": ["svc_shop", 5432], "TCP/5432": ["svc_shop", 5432] },
                })))
            }),
        ))
        .await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let agent = Agent {
            kube: client,
            api: crate::api::PyoApi::new(&api, "t").unwrap(),
            cancels: Default::default(),
            deploying: Default::default(),
            routes: Default::default(),
            traffic: Default::default(),
            policy: Default::default(),
        };
        // The store has a context from before the service.
        let before = serde_json::to_vec(&TrafficContext::default()).unwrap();
        call(reqwest::Method::PUT, "/context", Some(before), Duration::from_secs(5)).await.unwrap();

        let now = pyo_proto::now_ms();
        let connection = |route: &str| {
            json!({ "remote": "203.0.113.9", "local_port": 5432, "upstream": format!("tcproute/pyo-gateway/{route}/rule/-1"), "flags": "-" })
        };
        let request = |host: &str| json!({ "remote": "203.0.113.9", "host": host, "method": "GET", "path": "/", "status": 200 });
        let (port, site) = (connection("ns-shop-tcp-5432").to_string(), request("shop.example.com").to_string());
        let kept = Arc::new(std::sync::Mutex::new(vec![]));
        let (s, k) = (store.clone(), kept.clone());
        kube.admit(move |w| {
            let line = match w.plural.as_str() {
                "tcproutes" => &port,
                "httproutes" => &site,
                _ => return None,
            };
            k.lock().unwrap().push((w.plural.clone(), s.ingest(line.as_bytes(), now)));
            None
        });
        let spec = |name: &str| -> DeploySpec {
            serde_json::from_value(json!({
                "deploymentId": "dpl_1", "service": { "serviceId": format!("svc_{name}"), "name": name, "namespace": "ns", "workloadKind": "Deployment" },
                "projectId": "prj_1", "image": "registry.example.com/shop", "replicas": 1, "env": [],
                "ports": [{ "name": "http", "containerPort": 8080, "protocol": "HTTP", "exposure": "http", "publicPort": null },
                          { "name": "pg", "containerPort": 5432, "protocol": "TCP", "exposure": "loadbalancer", "publicPort": 5432, "proxy": {} }],
                "domains": [{ "hostname": "Shop.example.com", "portName": "http" }],
                "resources": { "cpuRequest": 10, "cpuLimit": 200, "memoryRequest": 16, "memoryLimit": 64 },
                "healthCheck": { "type": "none", "path": "", "port": 80, "command": "", "initialDelaySeconds": 1, "periodSeconds": 2 },
                "volumes": [], "timeoutSeconds": 120,
            }))
            .unwrap()
        };
        crate::gateway::apply_routes(&agent, &spec("shop"), false, None).await.unwrap();
        let mut first = std::mem::take(&mut *kept.lock().unwrap());
        first.sort();
        assert_eq!(first, [("httproutes".to_owned(), 1), ("tcproutes".to_owned(), 1)]);
        store.tick(now + 120_000);
        let totals = &store.pending(1)[0]["batch"];
        assert_eq!((&totals["hosts"][0]["requests"], &totals["ports"][0]["connections"]), (&json!(1), &json!(1)));

        assert_eq!(store.ingest(connection("other-tcp-5432").to_string().as_bytes(), now), 0);
        assert_eq!(store.ingest(request("scanner.example").to_string().as_bytes(), now), 0);

        crate::gateway::apply_routes(&agent, &spec("shop"), false, None).await.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the store has them");
        // Its host and port go to another service: the store hears of it.
        crate::gateway::apply_routes(&agent, &spec("shop2"), false, None).await.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        STORE.set(None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
