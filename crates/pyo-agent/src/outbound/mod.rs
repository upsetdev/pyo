//! A service's outbound server (pyo-proto's outbound.rs), in three parts of
//! the same binary:
//!
//! - **The servers' pods** (`pyo-agent outbound`, a DaemonSet): [`run_pod`]
//!   keeps the rules and routes of the replicas on its server (keeper.rs
//!   decides them, netlink.rs sets them), answers whether a replica's route
//!   is in place, and says on a log line how each service leaves.
//! - **A replica's first container** (`pyo-agent outbound-wait`): [`wait`].
//! - **The agent**: writes the pods' settings after each heartbeat's reply
//!   ([`apply`]), the only thing that does, and reports what they say
//!   ([`report`]).
//!
//! How a protected replica's traffic goes:
//!
//! ```text
//! rule 5200: from <replica> iif cni0, not a reply -> table of the server in use
//! table:     throw <private networks, the servers>    (on as without us)
//!            default via <its pod network> dev flannel.1
//!            unreachable default metric 1000          (when that's gone)
//! ```
//!
//! The server in use needs nothing: the pod network's own rules send what
//! comes from another server out with its address.
//!
//! The pod never takes a rule away when it stops: it may be updating, and
//! the replicas still run. It does once the settings say no service has an
//! outbound server and no replica is left.

mod keeper;
mod netlink;

use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use k8s_openapi::api::{
    apps::v1::{Deployment, StatefulSet},
    batch::v1::CronJob,
    core::v1::{ConfigMap, Node, Pod},
};
use kube::{
    Api, Client, ResourceExt,
    api::{ListParams, LogParams, Patch, PatchParams},
};
use pyo_proto::{
    CronTask, ServiceRef,
    outbound::{
        CONFIG_KEY, Config, LABEL, NAME, NS, Outbound, PORT, READY, Report, STATUS_MARK, Server,
        ServerStatus, WAIT_CONTAINER, set_wait,
    },
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
};

use crate::MANAGER;
use keeper::{Keeper, Plan, Replica};
use netlink::{Nftables, Routing, Socket, To};

/// Between two looks at everything, and two knocks on the other servers.
const EVERY: Duration = Duration::from_secs(2);
/// How long a server has to answer a knock.
const KNOCK: Duration = Duration::from_secs(2);

// ── A server's pod ──────────────────────────────────────────────────────────

/// What the pod's tasks share.
#[derive(Default)]
struct Shared {
    keeper: Mutex<Keeper>,
    /// The other servers to knock on.
    knock: Mutex<BTreeMap<String, Ipv4Addr>>,
    /// The addresses whose route is in place, and the replica each is of.
    ready: Mutex<HashMap<IpAddr, String>>,
    /// Look again.
    wake: Notify,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Until it's stopped.
pub async fn run_pod() -> anyhow::Result<()> {
    use futures::StreamExt;
    use kube::runtime::{WatchStreamExt, reflector, watcher};
    let me = std::env::var("PYO_NODE_NAME")?;
    let kube = Client::try_default().await?;
    let shared = Arc::new(Shared {
        keeper: Mutex::new(Keeper::new(&me)),
        ..Default::default()
    });

    // The replicas on this server, cut down to what's read of them.
    let (pods, writer) = reflector::store::<Pod>();
    let config = watcher::Config::default()
        .labels(LABEL)
        .fields(&format!("spec.nodeName={me}"));
    let changes = watcher(Api::<Pod>::all(kube.clone()), config)
        .default_backoff()
        .modify(|p| {
            p.metadata.managed_fields = None;
            p.metadata.annotations = None;
            p.spec = None;
        })
        .reflect(writer);
    tokio::spawn(follow(changes.boxed(), shared.clone()));
    // Its settings.
    let (settings, writer) = reflector::store::<ConfigMap>();
    let config = watcher::Config::default().fields(&format!("metadata.name={NAME}"));
    let changes = watcher(Api::<ConfigMap>::namespaced(kube, NS), config)
        .default_backoff()
        .reflect(writer);
    tokio::spawn(follow(changes.boxed(), shared.clone()));
    // Changes someone else makes to the server's network, flannel included.
    for socket in Socket::events()? {
        let s = shared.clone();
        std::thread::spawn(move || {
            loop {
                socket.wait();
                s.wake.notify_one();
            }
        });
    }
    tokio::spawn(knock(shared.clone()));
    tokio::spawn(answer(shared.clone()));

    // Nothing is touched before the whole list is known: a rule would look
    // like nobody's.
    pods.wait_until_ready().await?;
    settings.wait_until_ready().await?;
    let mut said = String::new();
    let mut said_at = Instant::now();
    loop {
        let config = settings
            .state()
            .first()
            .and_then(|c| c.data.as_ref()?.get(CONFIG_KEY).cloned())
            .and_then(|text| serde_json::from_str::<Config>(&text).ok());
        // No settings yet: what's there stays as it is.
        if let Some(config) = config {
            let boot = Boot::read();
            let replicas: Vec<Replica> = pods
                .state()
                .iter()
                .filter_map(|p| replica(p, boot))
                .collect();
            let status = look(&shared, &config, &replicas);
            let line = serde_json::to_string(&status).unwrap_or_default();
            // When it changes, and every few minutes: the agent reads the
            // last one.
            if line != said || said_at.elapsed() > Duration::from_secs(300) {
                println!("{STATUS_MARK}{line}");
                said = line;
                said_at = Instant::now();
            }
        }
        let _ = tokio::time::timeout(EVERY, shared.wake.notified()).await;
        // What comes together is one look.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn follow<T: 'static>(
    mut changes: futures::stream::BoxStream<'static, kube::runtime::watcher::Result<T>>,
    shared: Arc<Shared>,
) {
    use futures::StreamExt;
    while let Some(change) = changes.next().await {
        match change {
            Ok(_) => shared.wake.notify_one(),
            // It starts again by itself. Until then what's known stays.
            Err(e) => tracing::debug!(error = %e, "a watch stopped"),
        }
    }
}

/// One look: decide, set what's missing, and check it's there.
fn look(shared: &Shared, config: &Config, replicas: &[Replica]) -> ServerStatus {
    let result = set(shared, config, replicas);
    if let Err(e) = &result {
        tracing::warn!(error = %format!("{e:#}"), "couldn't set the outbound routes");
        // Not known to be in place: no replica starts.
        lock(&shared.ready).clear();
    }
    let services = lock(&shared.keeper).states(config, replicas, &lock(&shared.ready));
    ServerStatus {
        services,
        clean: matches!(result, Ok(true)),
        error: result.err().map(|e| format!("{e:#}")),
    }
}

/// Whether nothing of ours is left (or was ever there).
fn set(shared: &Shared, config: &Config, replicas: &[Replica]) -> anyhow::Result<bool> {
    let now = Instant::now();
    let routing = Routing::open()?;
    let rules = routing.rules()?;
    let plan = {
        let mut k = lock(&shared.keeper);
        k.choose(config, replicas, &rules, now);
        *lock(&shared.knock) = k.to_check(config, replicas);
        keeper::plan(config, &mut k, replicas, &rules, now)
    };
    let nft = Nftables::open()?;
    if config.services.is_empty() && replicas.is_empty() && plan.rules.is_empty() {
        lock(&shared.ready).clear();
        return clean(&routing, &nft, config, &rules).map(|()| true);
    }
    // For visitors' answers and what comes back from the other servers.
    // A replica whose traffic can't come back is no leak: said, not fatal.
    let v6 = config
        .servers
        .values()
        .flat_map(|s| &s.pods)
        .any(|p| p.contains(':'));
    for v6 in [Some(false), v6.then_some(true)].into_iter().flatten() {
        if !nft.there(v6) {
            nft.set(v6)?;
        }
    }
    if netlink::rp_filter(netlink::TUNNEL).is_some_and(|v| v != 2) {
        routing.set_rp_filter(netlink::TUNNEL, 2)?;
    }
    put(&routing, &plan)?;
    // As the kernel has it now.
    let there = routing.rules()?;
    let missing = plan.rules.iter().find(|r| !there.contains(r));
    anyhow::ensure!(missing.is_none(), "a rule is missing: {missing:?}");
    *lock(&shared.ready) = plan.ready;
    Ok(false)
}

/// Routes first, then the rules that use them, and only then what's no
/// longer wanted: a replica is never without a rule in between.
fn put(routing: &Routing, plan: &Plan) -> anyhow::Result<()> {
    let ours: std::collections::BTreeSet<u32> = plan.routes.iter().map(|r| r.table).collect();
    let routes: Vec<netlink::Route> = routing
        .routes()?
        .into_iter()
        .filter(|r| ours.contains(&r.table))
        .collect();
    // In order: nowhere, what's direct, then the way to the server.
    let mut wanted: Vec<&netlink::Route> =
        plan.routes.iter().filter(|r| !routes.contains(r)).collect();
    wanted.sort_by_key(|r| r.to);
    for r in wanted {
        match routing.add_route(r) {
            // The tunnel is gone for a moment (k3s restarts): what goes to
            // the server is refused until it's back.
            Err(e) if matches!(r.to, To::Server(_)) => {
                tracing::info!(error = %e, "waiting for the network between the servers")
            }
            other => other?,
        }
    }
    let rules = routing.rules()?;
    for r in plan.rules.iter().filter(|r| !rules.contains(r)) {
        routing.add_rule(r)?;
    }
    for r in rules.iter().filter(|r| !plan.rules.contains(r)) {
        routing.delete_rule(r)?;
    }
    for r in routes.iter().filter(|r| !plan.routes.contains(r)) {
        routing.delete_route(r)?;
    }
    Ok(())
}

/// Takes back all this pod, or one before it, set.
fn clean(
    routing: &Routing,
    nft: &Nftables,
    config: &Config,
    rules: &[netlink::Rule],
) -> anyhow::Result<()> {
    for r in rules {
        routing.delete_rule(r)?;
    }
    let ours = keeper::tables(config);
    let mut had = !rules.is_empty();
    for r in routing.routes()?.iter().filter(|r| ours.contains(&r.table)) {
        routing.delete_route(r)?;
        had = true;
    }
    for v6 in [false, true] {
        if nft.there(v6) {
            nft.delete(v6)?;
            had = true;
        }
    }
    // As a new interface gets it.
    if had && let Some(v) = netlink::rp_filter("default") {
        let _ = routing.set_rp_filter(netlink::TUNNEL, v);
    }
    Ok(())
}

/// When the server started, in seconds since 1970, and how long ago.
#[derive(Debug, Clone, Copy)]
struct Boot {
    at: i64,
    up: f64,
}

impl Boot {
    fn read() -> Self {
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        Boot {
            at: read("/proc/stat")
                .lines()
                .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
                .unwrap_or(0),
            up: read("/proc/uptime")
                .split(' ')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(f64::MAX),
        }
    }
}

/// A pod as a replica to protect. None once it's done for good: its address
/// isn't its own anymore.
fn replica(p: &Pod, boot: Boot) -> Option<Replica> {
    let status = p.status.as_ref();
    if matches!(
        status.and_then(|s| s.phase.as_deref()),
        Some("Succeeded" | "Failed")
    ) {
        return None;
    }
    // Something of it started since the server did: then so did its
    // network, and the address is from then. By the clock, so only trusted
    // to say no right after a start.
    let started = status
        .into_iter()
        .flat_map(|s| {
            s.init_container_statuses
                .iter()
                .chain(s.container_statuses.iter())
                .flatten()
        })
        .filter_map(|c| c.state.as_ref())
        .filter_map(|s| {
            let running = s.running.as_ref().and_then(|r| r.started_at.as_ref());
            running.or(s.terminated.as_ref().and_then(|t| t.started_at.as_ref()))
        })
        .any(|t| t.0.as_second() >= boot.at);
    Some(Replica {
        uid: p.uid()?,
        service: p.labels().get(LABEL)?.clone(),
        ips: status
            .and_then(|s| s.pod_ips.as_ref())
            .into_iter()
            .flatten()
            .filter_map(|i| i.ip.parse().ok())
            .collect(),
        fresh: started || boot.up > 600.0,
    })
}

/// Knocks on the other servers in use, over the network between them. Any
/// answer counts, a refusal too: the server is there.
async fn knock(shared: Arc<Shared>) {
    let mut tick = tokio::time::interval(EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let servers = lock(&shared.knock).clone();
        let asked = servers.into_iter().map(|(name, ip)| async move {
            let r = tokio::time::timeout(KNOCK, TcpStream::connect((ip, PORT))).await;
            let ok = match r {
                Ok(Ok(_)) => true,
                Ok(Err(e)) => e.kind() == std::io::ErrorKind::ConnectionRefused,
                Err(_) => false,
            };
            (name, ok)
        });
        let answers = futures::future::join_all(asked).await;
        let now = Instant::now();
        let mut k = lock(&shared.keeper);
        for (name, ok) in &answers {
            k.heard(name, *ok, now);
        }
        drop(k);
        if !answers.is_empty() {
            shared.wake.notify_one();
        }
    }
}

/// Answers replicas on the server's address in its pod network. It's there
/// once the server has had a pod, and may change with the network.
async fn answer(shared: Arc<Shared>) {
    let address = || {
        Routing::open()
            .ok()
            .and_then(|r| r.address(netlink::POD_BRIDGE))
    };
    loop {
        let Some(ip) = address() else {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        let listener = match tokio::net::TcpListener::bind((ip, PORT)).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "couldn't listen for replicas");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let s = shared.clone();
        let app =
            axum::Router::new().route(
                "/{uid}",
                axum::routing::get(
                    move |axum::extract::Path(uid): axum::extract::Path<String>,
                          axum::extract::ConnectInfo(from): axum::extract::ConnectInfo<
                        SocketAddr,
                    >| async move {
                        if lock(&s.ready).get(&from.ip()) == Some(&uid) {
                            (http::StatusCode::OK, READY)
                        } else {
                            (http::StatusCode::SERVICE_UNAVAILABLE, "Not yet.")
                        }
                    },
                ),
            );
        let moved = async {
            while address().is_none_or(|now| now == ip) {
                tokio::time::sleep(EVERY).await;
            }
        };
        tokio::select! {
            r = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()) => {
                tracing::warn!(error = ?r.err(), "stopped listening for replicas");
            }
            _ = moved => {}
        }
    }
}

// ── A replica's first container ─────────────────────────────────────────────

/// Until the replica's route is in place, however long that takes: the
/// service doesn't start without it.
pub async fn wait() {
    let uid = std::env::var("PYO_POD_UID").unwrap_or_default();
    println!("Waiting for the outbound route.");
    let mut last = String::new();
    loop {
        let why = match ask(&uid).await {
            Ok(()) => {
                println!("{READY}");
                return;
            }
            Err(e) => format!("{e:#}"),
        };
        if why != last {
            println!("Still waiting: {why}");
            last = why;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn ask(uid: &str) -> anyhow::Result<()> {
    let routes = std::fs::read_to_string("/proc/net/route")?;
    let server =
        gateway(&routes).ok_or_else(|| anyhow::anyhow!("this replica has no network yet"))?;
    let call = async {
        let mut s = TcpStream::connect((server, PORT)).await?;
        s.write_all(format!("GET /{uid} HTTP/1.0\r\nHost: {NAME}\r\n\r\n").as_bytes())
            .await?;
        let mut out = vec![];
        s.take(4096).read_to_end(&mut out).await?;
        anyhow::Ok(String::from_utf8_lossy(&out).into_owned())
    };
    let said = tokio::time::timeout(Duration::from_secs(3), call)
        .await
        .map_err(|_| anyhow::anyhow!("its server doesn't answer"))?
        .map_err(|_| anyhow::anyhow!("its server doesn't answer"))?;
    // The words too: something else on that port isn't an answer.
    anyhow::ensure!(ready(&said), "its server is still setting it up");
    Ok(())
}

fn ready(answer: &str) -> bool {
    answer.split(' ').nth(1) == Some("200") && answer.ends_with(READY)
}

/// The default gateway in /proc/net/route: the server.
fn gateway(routes: &str) -> Option<Ipv4Addr> {
    routes.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.get(1) == Some(&"00000000") && f.get(7) == Some(&"00000000"))
            .then(|| u32::from_str_radix(f.get(2)?, 16).ok())
            .flatten()
            // In memory order.
            .map(|g| Ipv4Addr::from(g.to_ne_bytes()))
    })
}

// ── The agent's half ────────────────────────────────────────────────────────

/// Whether this cluster's network can do it: k3s's own (flannel over VXLAN
/// between the servers), with private pod networks.
pub fn supported(nodes: &[Node]) -> bool {
    !nodes.is_empty()
        && nodes.iter().all(|n| {
            let vxlan = n
                .annotations()
                .get("flannel.alpha.coreos.com/backend-type")
                .map(String::as_str)
                == Some("vxlan");
            let private = |c: &String| {
                c.split('/')
                    .next()
                    .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
                    .is_some_and(|ip| {
                        ip.is_private() || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
                    })
            };
            vxlan && pod_networks(n).iter().any(private)
        })
}

fn pod_networks(n: &Node) -> Vec<String> {
    let spec = n.spec.as_ref();
    let all = spec.and_then(|s| s.pod_cidrs.clone()).unwrap_or_default();
    if all.is_empty() {
        spec.and_then(|s| s.pod_cidr.clone()).into_iter().collect()
    } else {
        all
    }
}

/// What the settings should be: the services Pyo wants, the ones that still
/// have a replica as they were (turned off or deleted, and stopping), and
/// the cluster's servers.
fn wanted_config(
    wanted: &BTreeMap<String, Outbound>,
    had: &Config,
    running: &[String],
    nodes: &[Node],
) -> Config {
    let stopping = had
        .services
        .iter()
        .filter(|(id, _)| running.contains(id) && !wanted.contains_key(*id));
    Config {
        services: wanted
            .iter()
            .chain(stopping)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        servers: nodes
            .iter()
            .map(|n| {
                let status = n.status.as_ref();
                let addresses = status
                    .and_then(|s| s.addresses.as_ref())
                    .into_iter()
                    .flatten();
                let server = Server {
                    pods: pod_networks(n),
                    addresses: addresses
                        .map(|a| a.address.clone())
                        .filter(|a| a.parse::<IpAddr>().is_ok())
                        .collect(),
                };
                (n.name_any(), server)
            })
            .collect(),
    }
}

/// The replicas with a route, or waiting for one: their services.
async fn running(kube: &Client) -> anyhow::Result<Vec<String>> {
    let lp = ListParams::default().labels(LABEL);
    let all = Api::<Pod>::all(kube.clone()).list(&lp).await?;
    Ok(all
        .items
        .iter()
        .filter(|p| {
            !matches!(
                p.status.as_ref().and_then(|s| s.phase.as_deref()),
                Some("Succeeded" | "Failed")
            )
        })
        .filter_map(|p| p.labels().get(LABEL).cloned())
        .collect())
}

/// After each heartbeat's reply, on a cluster with the servers' pods.
pub async fn apply(kube: &Client, wanted: &BTreeMap<String, Outbound>) {
    if let Err(e) = write(kube, wanted).await {
        tracing::warn!(error = %format!("{e:#}"), "couldn't update the outbound servers' settings");
    }
}

async fn write(kube: &Client, wanted: &BTreeMap<String, Outbound>) -> anyhow::Result<()> {
    let api = Api::<ConfigMap>::namespaced(kube.clone(), NS);
    let text = api
        .get(NAME)
        .await?
        .data
        .and_then(|mut d| d.remove(CONFIG_KEY));
    let had: Config = text
        .as_deref()
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_default();
    let nodes = Api::<Node>::all(kube.clone())
        .list(&ListParams::default())
        .await?
        .items;
    let next = serde_json::to_string(&wanted_config(wanted, &had, &running(kube).await?, &nodes))?;
    if text.as_ref() != Some(&next) {
        let body = json!({ "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": NAME }, "data": { CONFIG_KEY: next } });
        api.patch(
            NAME,
            &PatchParams::apply(MANAGER).force(),
            &Patch::Apply(&body),
        )
        .await?;
    }
    Ok(())
}

/// How the services leave, from the last status line of each server's pod.
pub async fn report(kube: &Client) -> Option<Report> {
    let api = Api::<Pod>::namespaced(kube.clone(), NS);
    let pods = api
        .list(&ListParams::default().labels(&format!("app.kubernetes.io/name={NAME}")))
        .await
        .ok()?;
    let running = running(kube).await.ok()?.len();
    let mut statuses = vec![];
    for p in &pods.items {
        let lp = LogParams {
            tail_lines: Some(200),
            ..Default::default()
        };
        let log = api.logs(&p.name_any(), &lp).await.unwrap_or_default();
        statuses.push(last_status(&log));
    }
    Some(Report {
        // None there yet: not known to be clean.
        idle: !statuses.is_empty() && Report::of(&statuses, running).idle,
        ..Report::of(&statuses, running)
    })
}

fn last_status(log: &str) -> Option<ServerStatus> {
    log.lines()
        .rev()
        .find_map(|l| serde_json::from_str(l.split_once(STATUS_MARK)?.1).ok())
}

/// A workload with its replicas waiting for their route first, or not
/// (`image`: the agent's own, to turn it on), and whether that's a change.
fn with_wait(live: &Value, template: &str, service_id: &str, image: Option<&str>) -> Option<Value> {
    let mut o = live.clone();
    let t = o.pointer_mut(template)?;
    let on = t["spec"]["initContainers"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["name"] == WAIT_CONTAINER);
    // On already: a newer agent image alone doesn't replace the replicas.
    if on == image.is_some() {
        return None;
    }
    set_wait(t, service_id, image);
    o.as_object_mut()?.remove("status");
    o["metadata"].as_object_mut()?.remove("managedFields");
    Some(o)
}

async fn change<K>(
    api: Api<K>,
    name: &str,
    template: &str,
    service_id: &str,
    image: Option<&str>,
) -> anyhow::Result<bool>
where
    K: kube::Resource + Clone + serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let Some(live) = api.get_opt(name).await? else {
        return Ok(false);
    };
    // Applied whole, as a rollout does: then the next rollout takes back
    // what this one set. A patch would leave it to nobody.
    if let Some(o) = with_wait(&serde_json::to_value(&live)?, template, service_id, image) {
        api.patch(
            name,
            &PatchParams::apply(MANAGER).force(),
            &Patch::Apply(&o),
        )
        .await?;
    }
    Ok(true)
}

/// `Command::SetOutbound`: turned on or off in place. Kubernetes replaces
/// the replicas with the same image, and the cron jobs follow.
pub async fn set_service(
    kube: &Client,
    service: &ServiceRef,
    on: bool,
    cron_jobs: &[CronTask],
) -> anyhow::Result<String> {
    let image = match on {
        true => Some(
            crate::tailnet::own_image(kube)
                .await
                .ok_or_else(|| anyhow::anyhow!("couldn't read the agent's own image"))?,
        ),
        false => None,
    };
    let (ns, name, id, image) = (
        &service.namespace,
        &service.name,
        &service.service_id,
        image.as_deref(),
    );
    const TEMPLATE: &str = "/spec/template";
    let found = match service.workload_kind.as_str() {
        "CronJob" => {
            change(
                Api::<CronJob>::namespaced(kube.clone(), ns),
                name,
                "/spec/jobTemplate/spec/template",
                id,
                image,
            )
            .await?
        }
        "StatefulSet" => {
            change(
                Api::<StatefulSet>::namespaced(kube.clone(), ns),
                name,
                TEMPLATE,
                id,
                image,
            )
            .await?
        }
        _ => {
            change(
                Api::<Deployment>::namespaced(kube.clone(), ns),
                name,
                TEMPLATE,
                id,
                image,
            )
            .await?
        }
    };
    // Not out yet: the next rollout does it.
    if !found {
        return Ok(format!("{name} has nothing running to change"));
    }
    if !cron_jobs.is_empty() {
        crate::cron::sync(kube, service, cron_jobs).await?;
    }
    Ok(match on {
        true => format!("{name}'s outbound traffic goes through its outbound server"),
        false => format!("{name}'s outbound traffic leaves from its own servers"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: Boot = Boot {
        at: 1_798_761_600,
        up: 60.0,
    };

    fn pod(status: Value) -> Pod {
        serde_json::from_value(json!({
            "metadata": { "name": "web-1", "uid": "u-1", "labels": { LABEL: "svc_a" } },
            "status": status,
        }))
        .unwrap()
    }

    #[test]
    fn replicas_from_pods() {
        // 2027-01-01T00:00:00Z is BOOT.
        let waiting = |at: &str| json!({ "phase": "Pending", "podIPs": [{ "ip": "10.42.0.7" }, { "ip": "fd00:42::7" }], "initContainerStatuses": [{ "name": WAIT_CONTAINER, "image": "", "imageID": "", "ready": false, "restartCount": 0, "state": { "running": { "startedAt": at } } }] });
        let r = replica(&pod(waiting("2027-01-01T00:00:09Z")), BOOT).unwrap();
        assert_eq!(
            (r.uid.as_str(), r.service.as_str(), r.ips.len(), r.fresh),
            ("u-1", "svc_a", 2, true)
        );
        // Still as before the server restarted.
        let old = pod(waiting("2026-12-31T23:00:00Z"));
        assert!(!replica(&old, BOOT).unwrap().fresh);
        // Long after a start the clock isn't asked.
        assert!(replica(&old, Boot { up: 601.0, ..BOOT }).unwrap().fresh);
        // No address yet, and one that's done.
        assert!(
            replica(&pod(json!({ "phase": "Pending" })), BOOT)
                .unwrap()
                .ips
                .is_empty()
        );
        for phase in ["Succeeded", "Failed"] {
            assert!(
                replica(
                    &pod(json!({ "phase": phase, "podIPs": [{ "ip": "10.42.0.7" }] })),
                    BOOT
                )
                .is_none()
            );
        }
    }

    #[test]
    fn the_replica_finds_its_server() {
        let routes = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                      eth0\t00002A0A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
                      eth0\t00000000\t01002A0A\t0003\t0\t0\t0\t00000000\t0\t0\t0\n";
        assert_eq!(gateway(routes), Some("10.42.0.1".parse().unwrap()));
        assert_eq!(gateway("Iface\n"), None);
        assert!(ready(&format!(
            "HTTP/1.0 200 OK\r\ncontent-length: 1\r\n\r\n{READY}"
        )));
        assert!(
            !ready("HTTP/1.0 200 OK\r\n\r\nHello from an app"),
            "something else on the port"
        );
        assert!(!ready(&format!(
            "HTTP/1.0 503 Service Unavailable\r\n\r\n{READY}"
        )));
    }

    fn node(name: &str, backend: &str, pods: &[&str]) -> Node {
        serde_json::from_value(json!({
            "metadata": { "name": name, "annotations": { "flannel.alpha.coreos.com/backend-type": backend } },
            "spec": { "podCIDR": pods[0], "podCIDRs": pods },
            "status": { "addresses": [{ "type": "InternalIP", "address": "192.0.2.1" }, { "type": "Hostname", "address": name }] },
        }))
        .unwrap()
    }

    #[test]
    fn only_on_k3ss_own_network() {
        let good = node("server-1", "vxlan", &["10.42.0.0/24", "fd00:42::/64"]);
        assert!(supported(&[
            good.clone(),
            node("server-2", "vxlan", &["100.64.1.0/24"])
        ]));
        assert!(!supported(&[
            good.clone(),
            node("server-2", "wireguard", &["10.42.1.0/24"])
        ]));
        assert!(!supported(&[
            good,
            node("server-2", "vxlan", &["203.0.113.0/24"])
        ]));
        assert!(!supported(&[]));
    }

    /// Turned off while its replicas are being replaced: the ones still
    /// running keep their server, then it's forgotten.
    #[test]
    fn settings_outlive_the_last_replica() {
        let to = |s: &str| Outbound {
            server: s.into(),
            backup: None,
        };
        let had = Config {
            services: [
                ("svc_a".to_owned(), to("server-2")),
                ("svc_b".to_owned(), to("server-2")),
            ]
            .into(),
            ..Default::default()
        };
        let nodes = [node("server-1", "vxlan", &["10.42.0.0/24"])];
        let wanted = BTreeMap::from([("svc_b".to_owned(), to("server-1"))]);
        let c = wanted_config(&wanted, &had, &["svc_a".into(), "svc_b".into()], &nodes);
        assert_eq!(c.services["svc_a"], to("server-2"));
        assert_eq!(c.services["svc_b"], to("server-1"), "what Pyo wants wins");
        assert_eq!(
            c.servers["server-1"],
            Server {
                pods: vec!["10.42.0.0/24".into()],
                addresses: vec!["192.0.2.1".into()]
            }
        );
        let c = wanted_config(&BTreeMap::new(), &c, &[], &nodes);
        assert!(c.services.is_empty());
    }

    #[test]
    fn the_last_status_line_counts() {
        let log = format!(
            "a line\n{STATUS_MARK}{{\"clean\":true}}\nmore\n{STATUS_MARK}{{\"clean\":false,\"services\":{{\"svc_a\":{{\"state\":\"blocked\"}}}}}}\nnot {STATUS_MARK}json\n"
        );
        let s = last_status(&log).unwrap();
        assert_eq!(s.services["svc_a"].state, "blocked");
        assert!(!s.clean);
        assert_eq!(last_status("nothing"), None);
    }

    #[test]
    fn turning_it_on_and_off_changes_only_that() {
        let live = json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": { "name": "web", "resourceVersion": "7", "managedFields": [{}] },
            "spec": { "replicas": 2, "template": { "metadata": { "labels": { "pyo/service-id": "svc_a" } }, "spec": { "containers": [{ "name": "app", "image": "web:1" }] } } },
            "status": { "replicas": 2 },
        });
        let on = with_wait(&live, "/spec/template", "svc_a", Some("agent:1")).unwrap();
        assert!(on.get("status").is_none() && on["metadata"].get("managedFields").is_none());
        assert_eq!(
            on["metadata"]["resourceVersion"], "7",
            "nobody changed it meanwhile"
        );
        assert_eq!(on["spec"]["template"]["metadata"]["labels"][LABEL], "svc_a");
        assert_eq!(on["spec"]["replicas"], 2);
        // Another server, or a newer agent: nothing to replace.
        assert_eq!(
            with_wait(&on, "/spec/template", "svc_a", Some("agent:2")),
            None
        );
        let off = with_wait(&on, "/spec/template", "svc_a", None).unwrap();
        assert_eq!(off["spec"], live["spec"]);
        assert_eq!(with_wait(&live, "/spec/template", "svc_a", None), None);
    }
}
