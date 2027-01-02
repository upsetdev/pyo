//! The firewall where the gateway can't apply it: UDP ports through
//! the proxy (a network policy on the proxy's own pods, which see the
//! visitor's address), and, in rollout.rs, ports that bypass it (a network
//! policy on the service's pods). Websites and TCP ports through the proxy
//! get theirs from gateway.rs, in each route's SecurityPolicy.

use std::collections::BTreeSet;

use k8s_openapi::api::{core::v1::Service, networking::v1::NetworkPolicy};
use kube::{
    Api, Client, ResourceExt,
    api::{DeleteParams, ListParams, Patch, PatchParams},
};
use pyo_proto::{FirewallSync, system::GATEWAY_NS};
use serde_json::{Value, json};

use crate::{
    MANAGER,
    gateway::{self, FIREWALL_ANNOTATION, LISTEN_ANNOTATION},
};

/// Address ranges a port lets in: (range, except).
pub type Blocks = Vec<(String, Vec<String>)>;

/// The network policy on the proxy's pods.
pub const PROXY_POLICY: &str = pyo_proto::system::FIREWALL_POLICY;
use pyo_proto::system::proxy_pods;

/// `(range, except)` pairs as a network policy's `from`.
pub fn from_blocks(blocks: &[(String, Vec<String>)]) -> Vec<Value> {
    blocks
        .iter()
        .map(|(cidr, except)| {
            if except.is_empty() {
                json!({ "ipBlock": { "cidr": cidr } })
            } else {
                json!({ "ipBlock": { "cidr": cidr, "except": except } })
            }
        })
        .collect()
}

pub fn anywhere() -> Vec<Value> {
    vec![
        json!({ "ipBlock": { "cidr": "0.0.0.0/0" } }),
        json!({ "ipBlock": { "cidr": "::/0" } }),
    ]
}

/// Every pod in the cluster but ServiceLB's. Those pass on what anyone
/// sends to a server, with their own address in place of the visitor's.
pub fn cluster_pods() -> Value {
    json!({ "namespaceSelector": {}, "podSelector": not_servicelb() })
}

pub fn not_servicelb() -> Value {
    json!({ "matchExpressions": [{ "key": crate::observe::SVCLB_NS_LABEL, "operator": "DoesNotExist" }] })
}

/// Lets nobody in: a port whose rules block everyone. Not an empty list, as
/// Kubernetes takes that for anyone.
fn nobody() -> Vec<Value> {
    vec![json!({ "ipBlock": { "cidr": "0.0.0.0/32" } })]
}

/// Whose a rule of the proxy pods' policy is: a UDP port's with a firewall,
/// the open ports' (-1, always several), the cluster's own pods' (0, no
/// port), or nobody's (None, a place left free).
fn whose(rule: &Value) -> Option<i64> {
    match rule["ports"].as_array().map(Vec::as_slice) {
        None | Some([]) => Some(0),
        Some([p]) if p["protocol"] == "UDP" => p["port"].as_i64(),
        Some([_]) => None,
        Some(_) => Some(-1),
    }
}

/// The rules to write, each in the place it has in `now`, the policy as it
/// is. k3s names a rule's address list by the rule's place, and changes the
/// lists before the rules: a port whose rule moved would have another
/// port's list for a moment, and let in whom it blocks. A rule that goes
/// leaves its place free for the next new one.
fn in_place(now: &[Value], wanted: Vec<Value>) -> Vec<Value> {
    // Lets nobody in, so a port that leaves its place isn't open meanwhile.
    let free = json!({ "from": nobody(), "ports": [{ "protocol": "TCP", "port": 10080 }] });
    let mut places: Vec<Option<i64>> = now.iter().map(whose).collect();
    let mut rules = vec![free.clone(); now.len()];
    let mut new = vec![];
    for rule in wanted {
        match places.iter().position(|p| p.is_some() && *p == whose(&rule)) {
            Some(i) => {
                places[i] = None;
                rules[i] = rule;
            }
            None => new.push(rule),
        }
    }
    for rule in new {
        match rules.iter().position(|r| *r == free) {
            Some(i) => rules[i] = rule,
            None => rules.push(rule),
        }
    }
    while rules.last() == Some(&free) {
        rules.pop();
    }
    rules
}

/// One rebuild of the proxy pods' policy at a time, from its first read to
/// its write: of two at once, the one that read first could write last and
/// drop the other's port or its rule.
static REBUILD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Rebuild the proxy pods' policy from every UDP route's firewall: those
/// ports only from their ranges, everything else the proxy listens on from
/// anywhere, and the cluster's own pods to any port. No restricted UDP
/// port: no policy (everything gets in).
pub async fn proxy_policy(client: &Client) -> anyhow::Result<()> {
    let _one = REBUILD.lock().await;
    let api: Api<NetworkPolicy> = Api::namespaced(client.clone(), GATEWAY_NS);
    let routes = Api::<kube::api::DynamicObject>::namespaced_with(
        client.clone(),
        GATEWAY_NS,
        &gateway::udp_routes(),
    )
    .list(&ListParams::default())
    .await?;
    // The gateway's own ports are always open: the websites', and the
    // tailnet listeners', which its Service never has. Those have their own
    // SecurityPolicy (system.rs `tailnet_policy`).
    let mut open: BTreeSet<(String, i32)> = [10080, 10443]
        .into_iter()
        .chain(pyo_proto::system::TAILNET_PORTS)
        .map(|port| ("TCP".to_owned(), port))
        .collect();
    let mut restricted: Vec<(i32, Blocks)> = vec![];
    for r in routes.items {
        let a = r.annotations();
        let (Some(fw), Some(port)) = (
            a.get(FIREWALL_ANNOTATION),
            a.get(LISTEN_ANNOTATION).and_then(|p| p.parse::<i32>().ok()),
        ) else {
            continue;
        };
        if fw.is_empty() {
            open.insert(("UDP".to_owned(), port));
            continue;
        }
        let blocks: Blocks = serde_json::from_str(fw).unwrap_or_default();
        restricted.push((port, blocks));
    }
    if restricted.is_empty() {
        return match api.delete(PROXY_POLICY, &DeleteParams::default()).await {
            Err(kube::Error::Api(e)) if e.code != 404 => Err(kube::Error::Api(e).into()),
            Err(e) if !matches!(e, kube::Error::Api(_)) => Err(e.into()),
            _ => Ok(()),
        };
    }
    // TCP ports from the services' listeners: Envoy Gateway adds a new one
    // to its Service only a moment later.
    let gateways = gateway::api_of_kind(client, "Gateway")
        .list(&ListParams::default())
        .await?;
    for (proto, port) in gateway::l4_ports(&gateways.items) {
        if proto == "TCP" {
            open.insert((proto, pyo_proto::proxy_listen_port(port)));
        }
    }
    // And whatever else its Service has. Of UDP only 10443, HTTP/3's: any
    // other port opens by its route, which says whether it has a rule. A
    // service's own UDP 443 or 10443 listens there too, so that one can open
    // before its route is written.
    let services =
        Api::<Service>::namespaced(client.clone(), GATEWAY_NS)
            .list(&ListParams::default().labels(
                "app.kubernetes.io/component=proxy,app.kubernetes.io/managed-by=envoy-gateway",
            ))
            .await?;
    for p in services
        .items
        .iter()
        .filter_map(|s| s.spec.as_ref())
        .flat_map(|s| s.ports.iter().flatten())
    {
        let target = match &p.target_port {
            Some(k8s_openapi::apimachinery::pkg::util::intstr::IntOrString::Int(n)) => *n,
            _ => p.port,
        };
        let proto = p.protocol.clone().unwrap_or_else(|| "TCP".into());
        if proto != "UDP" || target == 10443 {
            open.insert((proto, target));
        }
    }
    for (port, _) in &restricted {
        open.remove(&("UDP".to_owned(), *port));
    }
    let mut wanted: Vec<Value> = restricted
        .iter()
        .map(|(port, blocks)| {
            let from = if blocks.is_empty() { nobody() } else { from_blocks(blocks) };
            json!({ "from": from, "ports": [{ "protocol": "UDP", "port": port }] })
        })
        .collect();
    wanted.push(json!({ "from": anywhere(), "ports": open.iter().map(|(proto, port)| json!({ "protocol": proto, "port": port })).collect::<Vec<_>>() }));
    wanted.push(json!({ "from": [{ "namespaceSelector": {} }] }));
    let now: Vec<Value> = api
        .get_opt(PROXY_POLICY)
        .await?
        .and_then(|p| p.spec)
        .and_then(|s| s.ingress)
        .into_iter()
        .flatten()
        .map(|rule| json!(rule))
        .collect();
    let ingress = in_place(&now, wanted);
    let obj = json!({
        "apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
        "metadata": { "name": PROXY_POLICY, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": MANAGER } },
        "spec": { "podSelector": proxy_pods(), "policyTypes": ["Ingress"], "ingress": ingress },
    });
    api.patch(
        PROXY_POLICY,
        &PatchParams::apply(MANAGER).force(),
        &Patch::Apply(&obj),
    )
    .await?;
    Ok(())
}

/// Apply the firewall to every running service, in place: each one's routes
/// (gateway.rs), its public Service's ranges and network policies, then the
/// proxy pods' policy.
pub async fn sync(agent: &crate::Agent, sync: FirewallSync) -> anyhow::Result<String> {
    let client = &agent.kube;
    let mut n = 0;
    let installed = gateway::installed(client).await;
    // The WAF's engine (the API installs it while a service here has its
    // WAF on): its processor before routes point at it.
    let waf_ready = installed && sync.waf && crate::waf::wait_ready(client).await;
    if installed && sync.waf && !waf_ready {
        tracing::warn!(
            "the WAF's processor isn't ready yet; until it is, block-mode services' routes are refused and the rest pass uninspected"
        );
    }
    let mut skipped = 0;
    // One service that fails doesn't keep the others from theirs.
    let mut failed: Vec<String> = vec![];
    for t in &sync.targets {
        match apply_target(agent, t, sync.waf).await {
            Ok(true) => n += 1,
            Ok(false) => skipped += 1,
            Err(e) => {
                tracing::warn!(service = %t.service.name, error = %format!("{e:#}"), "couldn't apply the firewall to a service");
                failed.push(format!("{}: {e:#}", t.service.name));
            }
        }
    }
    // No service wants it: the routes no longer point at it (above); the
    // API removes it.
    if installed && !sync.waf {
        crate::waf::remove_policies(client).await?;
    }
    proxy_policy(client).await?;
    // And whatever a service left behind.
    if let Err(e) = gateway::collect(agent).await {
        tracing::warn!(error = %format!("{e:#}"), "couldn't collect the gateway's leftover objects");
    }
    let done = match skipped {
        0 => format!("Firewall applied to {n} service(s)"),
        _ => format!("Firewall applied to {n} service(s). Skipped {skipped} deleted services"),
    };
    if !failed.is_empty() {
        anyhow::bail!("{done}. It couldn't be applied to {}", failed.join(". "));
    }
    Ok(done)
}

/// Apply the firewall to one running service: its routes, its public
/// Service's ranges and its network policies. False when its workload is
/// gone (a delete that ran first: commands on a service take turns, main.rs
/// `ordered_keys`), and its routes stay gone.
async fn apply_target(
    agent: &crate::Agent,
    t: &pyo_proto::FirewallTarget,
    waf: bool,
) -> anyhow::Result<bool> {
    let client = &agent.kube;
    let spec = gateway::target_spec(t, waf)?;
    let Some((notes, _)) = gateway::apply_routes(agent, &spec, true, None).await? else {
        return Ok(false);
    };
    for note in notes {
        tracing::warn!(service = %t.service.name, "{note}");
    }
    // Ports that bypass the gateway: their Service carries the ranges the
    // network policy lets in (rollout.rs's set_isolation writes it).
    let services: Api<Service> = Api::namespaced(client.clone(), &t.service.namespace);
    let public = crate::rollout::public_service_name(&t.service.name);
    if services.get_opt(&public).await?.is_some() {
        let patch = json!({ "metadata": { "annotations": { FIREWALL_ANNOTATION: gateway::ip_blocks_json(&gateway::fw_layers(&spec, None)) } } });
        services
            .patch(&public, &PatchParams::default(), &Patch::Merge(&patch))
            .await?;
    }
    crate::rollout::set_isolation(client, &t.service.namespace, t.network_isolation).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A firewall sync goes on past a service whose routes fail: the
    /// services after it still get theirs, and the sync says which failed.
    #[tokio::test]
    async fn one_failing_service_doesnt_stop_the_others() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let target = |name: &str| -> pyo_proto::FirewallTarget {
            serde_json::from_value(json!({
                "service": { "serviceId": format!("svc_{name}"), "name": name, "namespace": format!("ns-{name}"), "workloadKind": "Deployment" },
                "projectId": "prj_1", "routesRevision": 1, "firewall": {},
                "ports": [{ "name": "http", "containerPort": 8080, "protocol": "HTTP", "exposure": "http", "publicPort": null }],
                "domains": [{ "hostname": format!("{name}.example.com"), "portName": "http" }],
            }))
            .unwrap()
        };
        let mut targets = vec![];
        for name in ["a", "b", "c"] {
            kube.put(
                &format!("apis/apps/v1/namespaces/ns-{name}/deployments/{name}"),
                json!({ "apiVersion": "apps/v1", "kind": "Deployment", "metadata": { "labels": { crate::observe::SERVICE_LABEL: format!("svc_{name}") } } }),
            );
            targets.push(target(name));
        }
        // The first service's routes can't be written.
        kube.admit(|w| w.body.to_string().contains("svc_a").then(|| (500, "etcd timeout".into())));
        let agent = crate::Agent {
            kube: client,
            api: crate::api::PyoApi::new("http://127.0.0.1:9", "t").unwrap(),
            cancels: Default::default(),
            deploying: Default::default(),
            routes: Default::default(),
            traffic: Default::default(),
            policy: std::sync::Arc::new(std::sync::RwLock::new(Default::default())),
        };
        let e = sync(&agent, FirewallSync { targets, waf: false })
            .await
            .expect_err("the first service failed");
        let e = format!("{e:#}");
        assert!(e.starts_with("Firewall applied to 2 service(s)."), "{e}");
        assert!(e.contains("a: ") && e.contains("etcd timeout"), "{e}");
        assert!(!e.contains("b: ") && !e.contains("c: "), "{e}");
        let route = |name: &str| {
            kube.get(&format!(
                "apis/gateway.networking.k8s.io/v1/namespaces/{GATEWAY_NS}/httproutes/ns-{name}-{name}-http-http"
            ))
        };
        assert!(route("a").is_none());
        assert!(route("b").is_some(), "the service after it");
        assert!(route("c").is_some(), "and the last one");
    }

    /// A service's public ports as (protocol, port), with a rule on its
    /// UDP ports that keeps 203.0.113.0/24 out, or none.
    fn ports_spec(name: &str, ports: &[(&str, i32)], rule: bool) -> pyo_proto::DeploySpec {
        let ports: Vec<Value> = ports
            .iter()
            .map(|(proto, port)| json!({ "name": format!("p{port}"), "containerPort": port, "protocol": proto, "exposure": "loadbalancer", "publicPort": port, "proxy": {} }))
            .collect();
        let rules = if rule { json!([{ "id": "fw_1", "action": "block", "sources": ["203.0.113.0/24"] }]) } else { json!([]) };
        let target: pyo_proto::FirewallTarget = serde_json::from_value(json!({
            "service": { "serviceId": format!("svc_{name}"), "name": name, "namespace": "ns", "workloadKind": "Deployment" },
            "projectId": "prj_1", "routesRevision": 1, "firewall": { "rules": rules }, "ports": ports, "domains": [],
        }))
        .unwrap();
        gateway::target_spec(&target, false).unwrap()
    }

    /// The policy's ports open to anyone, and those only some ranges reach.
    fn policy_ports(kube: &crate::fakekube::FakeKube) -> (Vec<String>, Vec<String>) {
        let policy = kube
            .get(&format!("apis/networking.k8s.io/v1/namespaces/{GATEWAY_NS}/networkpolicies/{PROXY_POLICY}"))
            .expect("a policy");
        let (mut open, mut some) = (vec![], vec![]);
        for rule in policy["spec"]["ingress"].as_array().unwrap() {
            let to = if rule["from"] == json!(anywhere()) { &mut open } else { &mut some };
            for p in rule["ports"].as_array().into_iter().flatten() {
                to.push(format!("{}/{}", p["protocol"].as_str().unwrap(), p["port"]));
            }
        }
        (open, some)
    }

    /// Envoy Gateway's Service doesn't have the new ports yet, and still has
    /// a removed one: new ports are open right away, unless they have a rule.
    /// So are the tailnet listeners' ports, which it never has.
    #[tokio::test]
    async fn new_ports_open_before_the_gateways_service_has_them() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let service = |ports: Value| {
            kube.put(
                &format!("api/v1/namespaces/{GATEWAY_NS}/services/envoy-pyo"),
                json!({ "apiVersion": "v1", "kind": "Service",
                    "metadata": { "labels": { "app.kubernetes.io/component": "proxy", "app.kubernetes.io/managed-by": "envoy-gateway" } },
                    "spec": { "ports": ports } }),
            );
        };
        let before = json!([
            { "name": "http", "port": 80, "targetPort": 10080, "protocol": "TCP" },
            { "name": "http3", "port": 443, "targetPort": 10443, "protocol": "UDP" },
            { "name": "other", "port": 8883, "targetPort": 8883, "protocol": "TCP" },
            { "name": "removed", "port": 7000, "targetPort": 7000, "protocol": "UDP" },
        ]);
        service(before.clone());
        let pyo = crate::api::PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        gateway::apply(&client, &pyo, &ports_spec("game", &[("UDP", 27015)], true)).await.unwrap();
        gateway::apply(&client, &pyo, &ports_spec("dns", &[("TCP", 5353), ("UDP", 5353), ("UDP", 123)], false)).await.unwrap();
        let want = (
            ["TCP/5353", "TCP/7080", "TCP/7443", "TCP/8883", "TCP/10080", "TCP/10443", "UDP/5353", "UDP/10123", "UDP/10443"].map(str::to_owned).to_vec(),
            vec!["UDP/27015".to_owned()],
        );
        assert_eq!(policy_ports(&kube), want);

        // With the Service caught up, the port with a rule stays with it. A
        // route that doesn't say its rule opens nothing, nor does a listener
        // whose route isn't written yet.
        let mut after = before;
        for port in [27015, 6000] {
            after.as_array_mut().unwrap().push(json!({ "name": format!("udp-{port}"), "port": port, "targetPort": port, "protocol": "UDP" }));
        }
        service(after);
        let api = format!("apis/gateway.networking.k8s.io/v1/namespaces/{GATEWAY_NS}");
        kube.put(
            &format!("{api}/udproutes/ns-old-udp-6000"),
            json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "UDPRoute", "metadata": { "annotations": { LISTEN_ANNOTATION: "6000" } } }),
        );
        kube.put(
            &format!("{api}/gateways/ns-new-ports"),
            json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
                "metadata": { "labels": { pyo_proto::system::GATEWAY_LABEL: pyo_proto::system::L4_GATEWAY } },
                "spec": { "listeners": [{ "name": "udp-6001", "port": 6001, "protocol": "UDP" }] } }),
        );
        proxy_policy(&client).await.unwrap();
        assert_eq!(policy_ports(&kube), want);
    }

    /// k3s changes the address lists, named by each rule's place, before the
    /// rules: whatever changes for one service, every other port's rule
    /// keeps its place, and so its own list.
    #[tokio::test]
    async fn a_change_to_one_service_moves_no_other_rule() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let pyo = crate::api::PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let path = format!("apis/networking.k8s.io/v1/namespaces/{GATEWAY_NS}/networkpolicies/{PROXY_POLICY}");
        let rules = || kube.get(&path).expect("a policy")["spec"]["ingress"].as_array().unwrap().clone();
        let everyone = |name: &str, port: i32| {
            let mut spec = ports_spec(name, &[("UDP", port)], true);
            spec.firewall = serde_json::from_value(json!({ "rules": [{ "id": "fw_1", "action": "block", "sources": ["0.0.0.0/0", "::/0"] }] })).unwrap();
            spec
        };
        // As an agent before this one wrote it: by name, the open ports last.
        gateway::apply(&client, &pyo, &ports_spec("m", &[("UDP", 27015)], true)).await.unwrap();
        gateway::apply(&client, &pyo, &everyone("n", 27016)).await.unwrap();
        let steps = [
            ("a rule on a service before them", ports_spec("a", &[("UDP", 6000)], true)),
            ("one after them", ports_spec("z", &[("UDP", 6001)], true)),
            ("the first one's rule goes", ports_spec("a", &[("UDP", 6000)], false)),
            ("another takes its place", ports_spec("b", &[("UDP", 6002)], true)),
            ("and comes back", ports_spec("a", &[("UDP", 6000)], true)),
            ("a new open port", ports_spec("c", &[("UDP", 6003), ("TCP", 6003)], false)),
            ("the last one's rule goes", ports_spec("z", &[("UDP", 6001)], false)),
        ];
        for (what, spec) in steps {
            let before = rules();
            gateway::apply(&client, &pyo, &spec).await.unwrap();
            let after = rules();
            let changed = i64::from(spec.ports[0].public());
            for (i, rule) in before.iter().enumerate() {
                let Some(port) = whose(rule).filter(|p| *p != changed) else { continue };
                assert_eq!(whose(&after[i]), Some(port), "{what}: place {i}");
                if port > 0 {
                    assert_eq!(after[i], *rule, "{what}: place {i}");
                }
            }
        }
        let rule = |port: i64| rules().into_iter().find(|r| whose(r) == Some(port));
        assert_eq!(rule(27016).unwrap()["from"], json!(nobody()), "blocks everyone");
        assert_eq!((rule(6000).is_some(), rule(6001), rule(6002).is_some()), (true, None, true));
        let (open, some) = policy_ports(&kube);
        for port in ["UDP/6001", "UDP/6003", "TCP/6003"] {
            assert!(open.contains(&port.to_owned()), "{port}: {open:?}");
        }
        assert_eq!(some.iter().filter(|p| p.starts_with("UDP/")).count(), 4, "{some:?}");
        // A service deleted: its port opens for nobody else.
        gateway::remove(&client, "svc_a").await;
        assert_eq!(rule(6000), None);
        assert!(!policy_ports(&kube).0.contains(&"UDP/6000".to_owned()));
        assert_eq!(rule(27015).unwrap()["ports"][0]["port"], 27015);
    }

    /// Two services at once: the second rebuild reads only once the first
    /// has written, so the last one written has both rules.
    #[tokio::test]
    async fn policy_rebuilds_take_turns() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let pyo = crate::api::PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        gateway::apply(&client, &pyo, &ports_spec("a", &[("UDP", 27015)], true)).await.unwrap();
        let first = REBUILD.lock().await;
        let second = tokio::spawn({
            let client = client.clone();
            async move { proxy_policy(&client).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // The first one's service gets its route meanwhile.
        for o in gateway::route_objects(&ports_spec("b", &[("UDP", 27016)], true)).objects {
            if o["kind"] == "UDPRoute" {
                let name = o["metadata"]["name"].as_str().unwrap().to_owned();
                gateway::api_of_kind(&client, "UDPRoute")
                    .patch(&name, &PatchParams::apply(MANAGER).force(), &Patch::Apply(&o))
                    .await
                    .unwrap();
            }
        }
        drop(first);
        second.await.unwrap().unwrap();
        assert_eq!(policy_ports(&kube).1, ["UDP/27015", "UDP/27016"]);
    }
}
