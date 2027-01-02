//! The visitor's address on every address of a server: the Service that
//! takes what arrives on the servers' own addresses straight to their
//! gateway pods, past ServiceLB's (system.rs says why), and that takes the
//! cluster's own requests to the public IPs behind a cloud's NAT there.
//!
//! The own addresses only where k3s's ServiceLB publishes the gateway: a
//! cloud's load balancer has its own, and with public traffic off nothing is
//! published (in tunnel mode only the TCP and UDP ports that stay public,
//! never websites). They name nothing ServiceLB doesn't
//! already publish, so an address or a port that's missing here still
//! answers, as it did before.

use k8s_openapi::api::{
    apps::v1::DaemonSet,
    core::v1::{Node, Pod, Service},
};
use kube::{
    Api, Client, ResourceExt,
    api::{DeleteParams, ListParams, Patch, PatchParams},
};
use pyo_proto::{
    BUILDER_NODE_LABEL, OWN_IPV4_ANNOTATION,
    system::{self, GATEWAY_NS, PUBLIC_NAT_SERVICE},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::atomic::Ordering};

use crate::{MANAGER, flag::Flag, gateway, observe};

/// The gateway's pods.
const PROXIES: &str = "app.kubernetes.io/component=proxy,app.kubernetes.io/managed-by=envoy-gateway";
/// On servers ServiceLB may use: when any has it, only those do.
const SERVICELB_NODE_LABEL: &str = "svccontroller.k3s.cattle.io/enablelb";

/// One change at a time, from its first read to its write: of two deploys
/// at once, the one that read first could write last and drop the other's
/// port.
static CHANGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// The cluster takes public traffic, or its TCP and UDP ports do, as the
/// API last said.
static PUBLIC: Flag = Flag::new();
/// Only those ports: websites come through the tunnel.
static PORTS_ONLY: Flag = Flag::new();
/// The Service had the servers' own addresses at the last look.
static IN_USE: Flag = Flag::new();
/// A public port with rules past the gateway names them too.
static DIRECT: Flag = Flag::new();
/// The cluster's install refused the servers' own addresses.
static REFUSED: Flag = Flag::new();

/// Whether the servers' addresses are worth looking at often (locate.rs).
pub fn in_use() -> bool {
    IN_USE.load(Ordering::Relaxed) || DIRECT.load(Ordering::Relaxed)
}

pub fn direct(on: bool) {
    DIRECT.store(on, Ordering::Relaxed);
}

/// What ports with rules past the gateway go by (rollout.rs).
#[derive(Default)]
pub struct Servers {
    /// The addresses ServiceLB publishes on. None where it doesn't run.
    pub ips: Vec<String>,
    /// The pod network: each server's range, and ServiceLB's own pods,
    /// which some network plugins put outside it.
    pub pods: Vec<String>,
}

pub async fn servers(client: &Client) -> kube::Result<Servers> {
    let nodes = Api::<Node>::all(client.clone()).list(&ListParams::default()).await?.items;
    let servicelb = Api::<Pod>::namespaced(client.clone(), "kube-system")
        .list(&ListParams::default().labels(observe::SVCLB_NS_LABEL))
        .await?
        .items;
    let ips = if servicelb.is_empty() { vec![] } else { ips_of(&nodes, |_| true) };
    let pods: BTreeSet<String> = nodes
        .iter()
        .flat_map(crate::outbound::pod_networks)
        .chain(servicelb.iter().filter_map(|p| {
            let ip = p.status.as_ref()?.pod_ip.as_ref()?;
            Some(format!("{ip}/{}", if ip.contains(':') { 128 } else { 32 }))
        }))
        .collect();
    Ok(Servers { ips, pods: pods.into_iter().collect() })
}

/// Whether the cluster's install is too old for the Service: reported as
/// `AgentScope::gateway_kept`.
pub fn refused() -> bool {
    REFUSED.load(Ordering::Relaxed)
}

/// The cluster takes public traffic or not (`ports`: its TCP and UDP ports
/// do), from each heartbeat's reply: the Service follows.
pub async fn set_public(client: &Client, on: bool, ports: bool) {
    PUBLIC.store(on || ports, Ordering::Relaxed);
    PORTS_ONLY.store(!on, Ordering::Relaxed);
    said(update(client, true).await);
}

/// The Service as the cluster is now, after a change to the gateway's
/// ports, its pods or the servers' addresses. Nothing until the API says
/// the cluster takes public traffic: an agent that just started leaves the
/// Service as it is.
pub async fn follow(client: &Client) {
    said(update(client, false).await);
}

fn said(r: anyhow::Result<()>) {
    if let Err(e) = r {
        tracing::warn!(error = %format!("{e:#}"), "couldn't update the servers' addresses on the gateway");
    }
}

/// `heard`: the API's word is behind this, so public traffic off takes the
/// Service away.
async fn update(client: &Client, heard: bool) -> anyhow::Result<()> {
    let _one = CHANGE.lock().await;
    let public = PUBLIC.load(Ordering::Relaxed);
    if !public && !heard {
        return Ok(());
    }
    let services: Api<Service> = Api::namespaced(client.clone(), GATEWAY_NS);
    // Any read that fails ends this here, with the Service as it was.
    let (own, nat) = if public { wanted(client).await? } else { (None, None) };
    let current = services.get_opt(PUBLIC_NAT_SERVICE).await?;
    IN_USE.store(false, Ordering::Relaxed);
    if let Some(own) = &own {
        match write(&services, current.as_ref(), own).await {
            Ok(()) => {
                IN_USE.store(true, Ordering::Relaxed);
                REFUSED.store(false, Ordering::Relaxed);
                return Ok(());
            }
            // An install older than this agent: as it was before, with
            // ServiceLB alone on the servers' addresses. Said once, not
            // each heartbeat.
            Err(e) if crate::refused::is_refusal(&e) => {
                if !REFUSED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %e, "the cluster's install is too old to keep visitors' addresses on every address of its servers (run the cluster's connect command)");
                }
            }
            Err(e) => return Err(e.into()),
        }
    } else {
        REFUSED.store(false, Ordering::Relaxed);
    }
    match (nat, current) {
        (Some(nat), current) => write(&services, current.as_ref(), &nat).await?,
        (None, None) => {}
        (None, Some(_)) => match services.delete(PUBLIC_NAT_SERVICE, &DeleteParams::default()).await {
            Err(kube::Error::Api(e)) if e.code == 404 => {}
            r => {
                r?;
                tracing::info!("the servers' addresses are off the gateway's own Service");
            }
        },
    }
    Ok(())
}

async fn write(services: &Api<Service>, current: Option<&Service>, want: &Value) -> kube::Result<()> {
    if current.is_some_and(|s| same(s, want)) {
        return Ok(());
    }
    services
        .patch(PUBLIC_NAT_SERVICE, &PatchParams::apply(MANAGER).force(), &Patch::Apply(want))
        .await?;
    tracing::info!(ips = %want["spec"]["externalIPs"], ports = want["spec"]["ports"].as_array().map_or(0, Vec::len), "these addresses lead straight to the gateway");
    Ok(())
}

/// Whether the Service has these addresses and ports already.
fn same(current: &Service, want: &Value) -> bool {
    let spec = serde_json::to_value(&current.spec).unwrap_or_default();
    let ports = |v: &Value| -> Vec<Value> {
        v["ports"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| json!([p["port"], p["targetPort"], p["protocol"]]))
            .collect()
    };
    spec["externalIPs"] == want["spec"]["externalIPs"] && ports(&spec) == ports(&want["spec"])
}

/// The Service with the servers' own addresses (None where ServiceLB
/// doesn't publish the gateway, or publishes it on no server), and the one
/// with only the public IPs behind a cloud's NAT (None without any).
async fn wanted(client: &Client) -> anyhow::Result<(Option<Value>, Option<Value>)> {
    let all = ListParams::default();
    let websites = !PORTS_ONLY.load(Ordering::Relaxed);
    let nodes = Api::<Node>::all(client.clone()).list(&all).await?.items;
    let nat = if websites { gateway::public_nat_ips(&nodes) } else { vec![] };
    let only_nat = (!nat.is_empty()).then(|| system::public_nat_service(&nat));
    // ServiceLB has a DaemonSet per Service it publishes. Tunnel mode's own
    // has only the public TCP and UDP ports.
    let published = Api::<DaemonSet>::namespaced(client.clone(), "kube-system")
        .list(&all.clone().labels(&format!("{}={GATEWAY_NS}", observe::SVCLB_NS_LABEL)))
        .await?
        .items
        .iter()
        .any(|d| {
            d.labels()
                .get(observe::SVCLB_NAME_LABEL)
                .is_some_and(|name| !websites || name != system::PUBLIC_PORTS_SERVICE)
        });
    if !published {
        return Ok((None, only_nat));
    }
    let proxies = Api::<Pod>::namespaced(client.clone(), GATEWAY_NS)
        .list(&all.clone().labels(PROXIES))
        .await?
        .items;
    let mut ips = own_ips(&nodes, &proxies, &observe::ports_taken_on());
    if ips.is_empty() {
        return Ok((None, only_nat));
    }
    ips.extend(nat);
    ips.sort();
    ips.dedup();
    let mut ports = gateway::l4_ports(&gateway::api_of_kind(client, "Gateway").list(&all).await?.items);
    if websites {
        ports.extend([("TCP".to_owned(), 80), ("TCP".to_owned(), 443)]);
        if gateway::web_settings(client).await?.http3 {
            ports.push(("UDP".to_owned(), 443));
        }
    }
    Ok((system::visitor_service(&ips, &ports), only_nat))
}

/// The addresses to name: the own ones of every server that takes public
/// traffic and has a gateway pod ready. What arrives where there's none is
/// ServiceLB's, which passes it to another server's. (kube-proxy leaves it
/// to ServiceLB there too, so nobody is refused before this catches up.)
/// With none ready anywhere nothing could answer, so those that have one
/// stay: the first to be back answers with visitors' addresses at once.
/// Sorted, once each.
fn own_ips(nodes: &[Node], proxies: &[Pod], ports_taken: &[String]) -> Vec<String> {
    let on = |ready: bool| -> BTreeSet<&str> {
        proxies
            .iter()
            .filter(|p| !ready || is_ready(p))
            .filter_map(|p| p.spec.as_ref()?.node_name.as_deref())
            .collect()
    };
    let mut servers = on(true);
    if servers.is_empty() {
        servers = on(false);
    }
    // And not where another program has the gateway's ports.
    ips_of(nodes, |name| servers.contains(name) && !ports_taken.iter().any(|t| t == name))
}

/// The own addresses of the servers ServiceLB publishes on, among those
/// `on` picks by name. Sorted, once each.
fn ips_of(nodes: &[Node], on: impl Fn(&str) -> bool) -> Vec<String> {
    let has = |n: &Node, label: &str| n.labels().get(label).map(String::as_str) == Some("true");
    let chosen = nodes.iter().any(|n| has(n, SERVICELB_NODE_LABEL));
    let ips: BTreeSet<String> = nodes
        .iter()
        .filter(|n| {
            on(&n.name_any()) && !has(n, BUILDER_NODE_LABEL) && (!chosen || has(n, SERVICELB_NODE_LABEL))
        })
        .flat_map(|n| {
            let found = n.annotations().get(OWN_IPV4_ANNOTATION).cloned().unwrap_or_default();
            // The one Kubernetes knows it by, before it's been looked at.
            let node = n
                .status
                .iter()
                .flat_map(|s| s.addresses.iter().flatten())
                .filter(|a| a.type_ == "InternalIP")
                .map(|a| a.address.clone());
            found.split(',').map(|ip| ip.trim().to_owned()).chain(node).collect::<Vec<_>>()
        })
        .filter(|ip| system::visitor_v4(ip))
        .collect();
    ips.into_iter().collect()
}

/// A gateway pod that takes new connections: ready, and not stopping.
fn is_ready(p: &Pod) -> bool {
    p.metadata.deletion_timestamp.is_none()
        && p.status
            .iter()
            .flat_map(|s| s.conditions.iter().flatten())
            .any(|c| c.type_ == "Ready" && c.status == "True")
}

/// Follows the gateway's pods: a server whose pod stops or comes back
/// leaves or joins right away, not at the next heartbeat.
pub async fn run(agent: crate::Agent) {
    use futures::{FutureExt, StreamExt};
    use kube::runtime::{WatchStreamExt, watcher};
    let pods = Api::<Pod>::namespaced(agent.kube.clone(), GATEWAY_NS);
    let mut changes = watcher(pods, watcher::Config::default().labels(PROXIES))
        .default_backoff()
        .boxed();
    while let Some(change) = changes.next().await {
        if let Err(e) = change {
            tracing::debug!(error = %e, "the watch on the gateway's pods stopped: starting it again");
            continue;
        }
        // What came with it (a start lists every pod): one look.
        while let Some(Some(_)) = changes.next().now_or_never() {}
        let read_only = agent.policy.read().unwrap_or_else(|e| e.into_inner()).read_only;
        if !read_only {
            follow(&agent.kube).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakekube::FakeKube;

    const SERVICE: &str = "api/v1/namespaces/pyo-gateway/services/pyo-public-nat";
    const GATEWAYS: &str = "apis/gateway.networking.k8s.io/v1/namespaces/pyo-gateway/gateways";

    fn node(name: &str, labels: Value, own: &str, internal: &str) -> Value {
        json!({
            "apiVersion": "v1", "kind": "Node",
            "metadata": { "name": name, "labels": labels, "annotations": { OWN_IPV4_ANNOTATION: own } },
            "status": { "addresses": [{ "type": "InternalIP", "address": internal }, { "type": "Hostname", "address": name }] },
        })
    }

    fn proxy(server: &str, ready: bool) -> Value {
        json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": format!("envoy-{server}"), "labels": { "app.kubernetes.io/component": "proxy", "app.kubernetes.io/managed-by": "envoy-gateway" } },
            "spec": { "nodeName": server, "containers": [] },
            "status": { "conditions": [{ "type": "Ready", "status": if ready { "True" } else { "False" } }] },
        })
    }

    fn ips(nodes: &[Value], proxies: &[Value], taken: &[&str]) -> Vec<String> {
        let nodes: Vec<Node> = nodes.iter().map(|n| serde_json::from_value(n.clone()).unwrap()).collect();
        let proxies: Vec<Pod> = proxies.iter().map(|p| serde_json::from_value(p.clone()).unwrap()).collect();
        own_ips(&nodes, &proxies, &taken.iter().map(|t| t.to_string()).collect::<Vec<_>>())
    }

    /// Every address of a server: public, private and floating, and the
    /// node's own before it's been looked at. Tailscale's have Services of
    /// their own.
    #[test]
    fn a_servers_own_addresses() {
        let nodes = [
            node("a", json!({}), "192.168.1.5,203.0.113.7", "100.64.0.1"),
            node("b", json!({}), "", "10.0.0.2"),
            node("c", json!({}), "192.168.1.5,127.0.0.1,100.64.0.3", "10.0.0.3"),
        ];
        assert_eq!(
            ips(&nodes, &[proxy("a", true), proxy("b", true), proxy("c", true)], &[]),
            ["10.0.0.2", "10.0.0.3", "192.168.1.5", "203.0.113.7"]
        );
    }

    /// A server without a gateway pod is left to ServiceLB, which passes its
    /// visitors on to another server's.
    #[test]
    fn only_servers_whose_gateway_pod_answers() {
        let nodes = [
            node("a", json!({}), "203.0.113.7", "10.0.0.1"),
            node("b", json!({}), "203.0.113.8", "10.0.0.2"),
            node("build", json!({ "pyo/builder": "true" }), "203.0.113.9", "10.0.0.3"),
        ];
        let a = ["10.0.0.1", "203.0.113.7"];
        // Build-only, and one the pod hasn't come to yet.
        assert_eq!(ips(&nodes, &[proxy("a", true)], &[]), a);
        assert_eq!(ips(&nodes, &[proxy("a", true), proxy("build", true)], &[]), a);
        // Not ready, or stopping while it still says it's ready.
        assert_eq!(ips(&nodes, &[proxy("a", true), proxy("b", false)], &[]), a);
        let mut stopping = proxy("b", true);
        stopping["metadata"]["deletionTimestamp"] = json!("2027-01-01T00:00:00Z");
        assert_eq!(ips(&nodes, &[proxy("a", true), stopping], &[]), a);
        // None ready anywhere: nothing else could answer, so they stay.
        assert_eq!(ips(&nodes, &[proxy("a", false)], &[]), a);
        assert!(ips(&nodes, &[], &[]).is_empty());
    }

    /// Servers ServiceLB doesn't publish the gateway on: kept off it with
    /// k3s's label, or with the ports in another program's hands.
    #[test]
    fn only_servers_servicelb_publishes_on() {
        let on = json!({ "svccontroller.k3s.cattle.io/enablelb": "true" });
        let nodes = [node("a", on, "203.0.113.7", "10.0.0.1"), node("b", json!({}), "203.0.113.8", "10.0.0.2")];
        let proxies = [proxy("a", true), proxy("b", true)];
        assert_eq!(ips(&nodes, &proxies, &[]), ["10.0.0.1", "203.0.113.7"]);
        let nodes = [node("a", json!({}), "203.0.113.7", "10.0.0.1"), nodes[1].clone()];
        assert_eq!(ips(&nodes, &proxies, &["a"]), ["10.0.0.2", "203.0.113.8"]);
    }

    fn servicelb(kube: &FakeKube, service: &str) {
        kube.put(
            &format!("apis/apps/v1/namespaces/kube-system/daemonsets/svclb-{service}"),
            json!({ "apiVersion": "apps/v1", "kind": "DaemonSet", "metadata": { "labels": {
                observe::SVCLB_NS_LABEL: GATEWAY_NS, observe::SVCLB_NAME_LABEL: service } } }),
        );
    }

    /// A cluster whose gateway ServiceLB publishes on one server.
    async fn cluster() -> (FakeKube, Client) {
        let (kube, client) = FakeKube::start().await;
        kube.put("api/v1/nodes/a", node("a", json!({}), "192.168.1.5,203.0.113.7", "100.64.0.1"));
        kube.put("api/v1/namespaces/pyo-gateway/pods/envoy-a", proxy("a", true));
        servicelb(&kube, "envoy-pyo");
        (kube, client)
    }

    fn listeners(kube: &FakeKube, service: &str, ports: &[(&str, i32)]) {
        let listeners: Vec<Value> = ports
            .iter()
            .map(|(proto, port)| json!({ "name": format!("p{port}"), "port": port, "protocol": proto }))
            .collect();
        kube.put(
            &format!("{GATEWAYS}/{service}-ports"),
            json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
                "metadata": { "labels": { system::GATEWAY_LABEL: system::L4_GATEWAY } },
                "spec": { "gatewayClassName": "pyo", "listeners": listeners } }),
        );
    }

    fn ports(kube: &FakeKube) -> Vec<String> {
        kube.get(SERVICE).expect("the Service")["spec"]["ports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| format!("{}/{}>{}", p["protocol"].as_str().unwrap(), p["port"], p["targetPort"]))
            .collect()
    }

    fn proxied(name: &str, ports: &[(&str, i32)]) -> pyo_proto::DeploySpec {
        let ports: Vec<Value> = ports
            .iter()
            .map(|(proto, port)| json!({ "name": format!("p{port}"), "containerPort": port, "protocol": proto, "exposure": "loadbalancer", "publicPort": port, "proxy": {} }))
            .collect();
        let target: pyo_proto::FirewallTarget = serde_json::from_value(json!({
            "service": { "serviceId": format!("svc_{name}"), "name": name, "namespace": "ns", "workloadKind": "Deployment" },
            "projectId": "prj_1", "routesRevision": 1, "firewall": {}, "ports": ports, "domains": [],
        }))
        .unwrap();
        gateway::target_spec(&target, false).unwrap()
    }

    /// Websites and the gateway's TCP and UDP ports, on the server's own
    /// addresses, to the gateway pod there. HTTP/3's port only while it's
    /// on: another program on the server may have it.
    #[tokio::test]
    async fn the_service_has_the_gateways_ports() {
        let (kube, client) = cluster().await;
        listeners(&kube, "game", &[("UDP", 27015), ("TCP", 25)]);
        set_public(&client, true, true).await;
        let s = kube.get(SERVICE).unwrap();
        assert_eq!(s["spec"]["externalIPs"], json!(["192.168.1.5", "203.0.113.7"]));
        assert_eq!(s["spec"]["externalTrafficPolicy"], "Local");
        assert_eq!(s["spec"]["type"], "ClusterIP");
        assert_eq!(s["spec"]["selector"], system::proxy_pods()["matchLabels"]);
        assert_eq!(ports(&kube), ["TCP/25>10025", "TCP/80>10080", "TCP/443>10443", "UDP/27015>27015"]);
        assert!(in_use());
        // The dashboard's addresses come from the gateway's own Service,
        // found by this label (observe.rs).
        assert!(s["metadata"]["labels"].get("app.kubernetes.io/component").is_none());

        kube.put(
            "apis/gateway.envoyproxy.io/v1alpha1/namespaces/pyo-gateway/clienttrafficpolicies/pyo-https",
            json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "spec": { "http3": {} } }),
        );
        set_public(&client, true, true).await;
        assert!(ports(&kube).contains(&"UDP/443>10443".to_owned()));
    }

    /// A deploy's ports come and go with its listeners, not at the next
    /// heartbeat.
    #[tokio::test]
    async fn a_deploy_changes_the_ports_at_once() {
        let (kube, client) = cluster().await;
        set_public(&client, true, true).await;
        let pyo = crate::api::PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        gateway::apply(&client, &pyo, &proxied("a", &[("TCP", 5353), ("UDP", 5353)])).await.unwrap();
        assert_eq!(ports(&kube), ["TCP/80>10080", "TCP/443>10443", "TCP/5353>5353", "UDP/5353>5353"]);
        // One leaves the gateway, before its own Service is made.
        gateway::release_ports(&client, &proxied("a", &[("UDP", 5353)])).await.unwrap();
        assert_eq!(ports(&kube), ["TCP/80>10080", "TCP/443>10443", "UDP/5353>5353"]);
        gateway::remove(&client, "svc_a").await;
        assert_eq!(ports(&kube), ["TCP/80>10080", "TCP/443>10443"]);
    }

    /// Two deploys at once: the second reads only once the first has
    /// written, so the last one written has both ports.
    #[tokio::test]
    async fn changes_take_turns() {
        let (kube, client) = cluster().await;
        set_public(&client, true, true).await;
        let first = CHANGE.lock().await;
        let mut second = Box::pin(follow(&client));
        assert!(tokio::time::timeout(std::time::Duration::from_millis(300), &mut second).await.is_err());
        listeners(&kube, "b", &[("TCP", 7001)]);
        drop(first);
        second.await;
        assert!(ports(&kube).contains(&"TCP/7001>7001".to_owned()));
    }

    /// Public traffic off, or ServiceLB no longer publishing the gateway
    /// (tunnel mode's own Service isn't it, a cloud's load balancer has
    /// none): nothing stays exposed.
    #[tokio::test]
    async fn nothing_stays_where_the_gateway_isnt_published() {
        let (kube, client) = cluster().await;
        set_public(&client, true, true).await;
        assert!(kube.get(SERVICE).is_some());
        set_public(&client, false, false).await;
        assert!(kube.get(SERVICE).is_none() && !in_use());
        // A deploy after that doesn't bring it back.
        follow(&client).await;
        assert!(kube.get(SERVICE).is_none());

        let (kube, client) = FakeKube::start().await;
        kube.put("api/v1/nodes/a", node("a", json!({}), "203.0.113.7", "10.0.0.1"));
        kube.put("api/v1/namespaces/pyo-gateway/pods/envoy-a", proxy("a", true));
        set_public(&client, true, true).await;
        assert!(kube.get(SERVICE).is_none());
        servicelb(&kube, system::PUBLIC_PORTS_SERVICE);
        set_public(&client, true, true).await;
        assert!(kube.get(SERVICE).is_none() && !in_use());
    }

    /// Tunnel mode with its public TCP and UDP ports kept: those stay on the
    /// servers' own addresses, so their rules hold, and websites don't.
    #[tokio::test]
    async fn tunnel_mode_keeps_only_the_ports() {
        let (kube, client) = cluster().await;
        let mut cloud = node("b", json!({}), "", "10.0.0.2");
        cloud["metadata"]["annotations"] = json!({ "pyo/cloud-public-ipv4": "3.120.1.2" });
        kube.put("api/v1/nodes/b", cloud);
        listeners(&kube, "game", &[("UDP", 27015), ("TCP", 25)]);
        set_public(&client, true, true).await;
        assert!(ports(&kube).contains(&"TCP/443>10443".to_owned()));
        // Switching: the gateway's own ServiceLB is still there.
        set_public(&client, false, true).await;
        assert_eq!(ports(&kube), ["TCP/25>10025", "UDP/27015>27015"]);
        kube.remove("apis/apps/v1/namespaces/kube-system/daemonsets/svclb-envoy-pyo");
        servicelb(&kube, system::PUBLIC_PORTS_SERVICE);
        set_public(&client, false, true).await;
        assert_eq!(ports(&kube), ["TCP/25>10025", "UDP/27015>27015"]);
        assert_eq!(kube.get(SERVICE).unwrap()["spec"]["externalIPs"], json!(["192.168.1.5", "203.0.113.7"]));
        assert!(in_use());
        // The last port goes, or public ports do.
        kube.remove(&format!("{GATEWAYS}/game-ports"));
        follow(&client).await;
        assert!(kube.get(SERVICE).is_none());
        listeners(&kube, "game", &[("TCP", 25)]);
        follow(&client).await;
        assert!(kube.get(SERVICE).is_some());
        set_public(&client, false, false).await;
        assert!(kube.get(SERVICE).is_none());
    }

    /// An agent that just started, or can't read something, leaves the
    /// Service as it is.
    #[tokio::test]
    async fn a_failed_look_changes_nothing() {
        let (kube, client) = cluster().await;
        set_public(&client, true, true).await;
        let before = kube.get(SERVICE).unwrap()["spec"].clone();
        PUBLIC.store(false, Ordering::Relaxed);
        follow(&client).await;
        assert_eq!(kube.get(SERVICE).unwrap()["spec"], before);
        for plural in ["nodes", "pods", "daemonsets", "gateways"] {
            kube.forbid(plural);
            set_public(&client, true, true).await;
            assert_eq!(kube.get(SERVICE).unwrap()["spec"], before, "{plural}");
        }
    }

    /// An install older than this agent refuses the Service: the cluster
    /// shows that it needs a refresh, a deploy still goes through, and the
    /// refresh is enough.
    #[tokio::test]
    async fn an_older_install_goes_on_as_before() {
        let (kube, client) = cluster().await;
        kube.admit(|w| {
            (w.name == PUBLIC_NAT_SERVICE && w.body["spec"]["ports"].as_array().is_some_and(|p| p.len() > 2)).then(|| (422, "ValidatingAdmissionPolicy 'pyo-agent' with binding 'pyo-agent' denied request".to_owned()))
        });
        set_public(&client, true, true).await;
        let pyo = crate::api::PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let notes = gateway::apply(&client, &pyo, &proxied("a", &[("TCP", 5353)])).await.unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert!(kube.get(SERVICE).is_none());
        assert!(gateway::gateway_kept() && !in_use());
        // A public IP behind a cloud's NAT stays as that install has it.
        let mut cloud = node("b", json!({}), "", "10.0.0.2");
        cloud["metadata"]["annotations"] = json!({ "pyo/cloud-public-ipv4": "3.120.1.2" });
        kube.put("api/v1/nodes/b", cloud);
        set_public(&client, true, true).await;
        assert_eq!(kube.get(SERVICE).unwrap()["spec"], system::public_nat_service(&["3.120.1.2".to_owned()])["spec"]);
        kube.admit(|_| None);
        set_public(&client, true, true).await;
        assert!(ports(&kube).contains(&"TCP/5353>5353".to_owned()));
        assert!(!gateway::gateway_kept());
    }

    /// The public IPs behind a cloud's NAT: with the servers' own addresses
    /// where ServiceLB publishes the gateway, alone elsewhere. An address
    /// that's both is there once.
    #[tokio::test]
    async fn public_ips_behind_nat_keep_theirs() {
        let (kube, client) = cluster().await;
        let mut a = node("a", json!({}), "10.0.0.1", "10.0.0.1");
        a["metadata"]["annotations"]["pyo/cloud-public-ipv4"] = json!("3.120.1.2");
        let mut b = node("b", json!({}), "3.120.1.2", "10.0.0.2");
        b["metadata"]["annotations"]["pyo/cloud-public-ipv4"] = json!("43.156.1.2");
        kube.put("api/v1/nodes/a", a);
        kube.put("api/v1/nodes/b", b.clone());
        kube.put("api/v1/namespaces/pyo-gateway/pods/envoy-b", proxy("b", true));
        set_public(&client, true, true).await;
        assert_eq!(
            kube.get(SERVICE).unwrap()["spec"]["externalIPs"],
            json!(["10.0.0.1", "10.0.0.2", "3.120.1.2", "43.156.1.2"])
        );

        // No ServiceLB (a cloud's load balancer): only those, for websites.
        let (kube, client) = FakeKube::start().await;
        kube.put("api/v1/nodes/b", b);
        kube.put("api/v1/namespaces/pyo-gateway/pods/envoy-b", proxy("b", true));
        set_public(&client, true, true).await;
        assert_eq!(kube.get(SERVICE).unwrap()["spec"], system::public_nat_service(&["43.156.1.2".to_owned()])["spec"]);
        assert!(!in_use());
        set_public(&client, false, false).await;
        assert!(kube.get(SERVICE).is_none());
    }

    /// The servers' own ports are never named, and the limits are the
    /// admission policy's.
    #[test]
    fn within_what_the_admission_policy_allows() {
        let ports: Vec<(String, i32)> = (20000..20400).map(|p| ("TCP".to_owned(), p)).collect();
        let ips: Vec<String> = (0..2000).map(|i| format!("10.1.{}.{}", i / 250, i % 250)).collect();
        let s = system::visitor_service(&ips, &ports).unwrap();
        assert_eq!(s["spec"]["ports"].as_array().unwrap().len(), system::VISITOR_MAX_PORTS);
        assert_eq!(s["spec"]["externalIPs"].as_array().unwrap().len(), system::VISITOR_MAX_IPS);
        assert!(system::visitor_service(&[], &ports).is_none());
        assert!(system::visitor_service(&ips, &[]).is_none());
    }
}
