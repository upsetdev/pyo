//! A service's outbound server: its internet traffic leaves from one chosen
//! server of its cluster, or from a backup server while that one can't be
//! reached. Off (each replica's own server) unless it's set.
//!
//! - **On the servers**: `pyo-agent outbound`, a pod per server in a bundle
//!   of its own ([`crate::bundles::outbound_bundle`]), there while a service
//!   of the cluster needs it. It has the server's network and NET_ADMIN,
//!   and nothing else of the server. For each protected replica on its
//!   server it keeps a routing rule that sends the replica's internet
//!   traffic to the server in use over the cluster's own network, or
//!   nowhere while neither answers.
//! - **On a replica**: the label [`LABEL`] and a first container
//!   ([`wait_container`]) that ends once the server calls it to say the
//!   replica's route is in place ([`PORT`]), so nothing of the service runs
//!   before.
//! - **The agent** writes the pods' settings ([`Config`]) from each
//!   heartbeat's reply and reports what they say ([`Report`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The bundle's namespace, and its DaemonSet, account, roles and ConfigMap.
pub const NS: &str = "pyo-outbound";
pub const NAME: &str = "pyo-outbound";
/// The ConfigMap's key with the [`Config`]. Without it (a new install), the
/// pods change nothing.
pub const CONFIG_KEY: &str = "config.json";
/// And the one that's there once Pyo is being removed from the cluster
/// (connect.sh and pyo-server's uninstall): as with no services.
pub const OFF_KEY: &str = "off";
/// On every replica that waits for its route, cron runs included: the id
/// of its service.
pub const LABEL: &str = "pyo/outbound";
/// The agent's modes: a server's pod, and a replica's first container.
pub const MODE: &str = "outbound";
pub const WAIT_MODE: &str = "outbound-wait";
/// The replica's first container.
pub const WAIT_CONTAINER: &str = "pyo-outbound";
/// Where a waiting replica hears from its server that its route is in place.
/// Also what the servers' pods knock on at the other servers to see that
/// they're there: nothing listens, and the answer is a refusal.
pub const PORT: u16 = 8977;
/// What the first container says once it is.
pub const READY: &str = "The outbound route is in place.";
/// A server's pod's status line in its log starts with this, then the
/// [`ServerStatus`] as JSON.
pub const STATUS_MARK: &str = "pyoOutbound ";

/// Where a service's internet traffic leaves from: servers of its cluster.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outbound {
    pub server: String,
    /// Used while `server` can't be reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}

/// What the servers' pods go by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    /// By service id. A replica whose service isn't here is blocked. With
    /// no services and no replicas, the pods take back all they set.
    pub services: BTreeMap<String, Outbound>,
    /// The cluster's servers, by name.
    pub servers: BTreeMap<String, Server>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    /// Its pod networks, as `10.42.1.0/24`.
    pub pods: Vec<String>,
    /// Its own addresses.
    pub addresses: Vec<String>,
}

/// How a service leaves: "active" (its chosen server), "backup",
/// "blocked" (neither can be reached, so nothing leaves) or "starting".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub state: String,
    /// The server in use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// What one server's pod says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    /// The services with a replica on it.
    #[serde(default)]
    pub services: BTreeMap<String, State>,
    /// Nothing of the pod's is left in the server's network settings.
    #[serde(default)]
    pub clean: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What the agent reports of all of them, in its heartbeat.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    #[serde(default)]
    pub services: BTreeMap<String, State>,
    /// No replica needs the pods, and every one of them is clean: the
    /// bundle can go.
    #[serde(default)]
    pub idle: bool,
}

impl Report {
    /// From the servers' pods (None: one that hasn't said anything). A
    /// service with replicas on several servers is as the worst of them.
    /// `replicas`: how many replicas wait for or have a route.
    pub fn of(statuses: &[Option<ServerStatus>], replicas: usize) -> Self {
        let rank = |s: &str| match s {
            "blocked" => 3,
            "backup" => 2,
            "starting" => 1,
            _ => 0,
        };
        let mut services: BTreeMap<String, State> = BTreeMap::new();
        for (id, s) in statuses.iter().flatten().flat_map(|x| x.services.iter()) {
            match services.get(id) {
                Some(had) if rank(&had.state) >= rank(&s.state) => {}
                _ => {
                    services.insert(id.clone(), s.clone());
                }
            }
        }
        Report {
            services,
            idle: replicas == 0 && statuses.iter().all(|s| s.as_ref().is_some_and(|s| s.clean)),
        }
    }
}

/// A replica's first container, on the agent's own image: asks its server's
/// pod until the replica's route is in place. No privileges, and it fits
/// the strictest Pod Security level.
pub fn wait_container(image: &str) -> Value {
    json!({
        "name": WAIT_CONTAINER,
        "image": image,
        "args": [WAIT_MODE],
        // Its address alone could be one another replica just had.
        "env": [{ "name": "PYO_POD_UID", "valueFrom": { "fieldRef": { "fieldPath": "metadata.uid" } } }],
        "resources": { "requests": { "cpu": "5m", "memory": "16Mi" }, "limits": { "memory": "64Mi" } },
        "securityContext": { "runAsNonRoot": true, "runAsUser": 65532, "runAsGroup": 65532, "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"] }, "seccompProfile": { "type": "RuntimeDefault" } },
    })
}

/// A pod template (`metadata` and `spec`) with or without its first
/// container and label. The service's own containers aren't touched.
pub fn set_wait(template: &mut Value, service_id: &str, image: Option<&str>) {
    let mut first: Vec<Value> = template["spec"]["initContainers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["name"] != WAIT_CONTAINER)
        .cloned()
        .collect();
    if let Some(image) = image {
        first.insert(0, wait_container(image));
        template["metadata"]["labels"][LABEL] = json!(service_id);
    } else if let Some(l) = template["metadata"]["labels"].as_object_mut() {
        l.remove(LABEL);
    }
    if !first.is_empty() {
        template["spec"]["initContainers"] = Value::Array(first);
    } else if let Some(s) = template["spec"].as_object_mut() {
        s.remove("initContainers");
    }
}

fn labels() -> Value {
    json!({ "app.kubernetes.io/name": NAME, "app.kubernetes.io/managed-by": "pyo" })
}

/// The bundle's objects. The pods may list replicas (never write one) and
/// read their own ConfigMap. No Secrets.
pub fn objects(image: &str) -> Vec<Value> {
    let meta = json!({ "name": NAME, "namespace": NS, "labels": labels() });
    let wide = json!({ "name": NAME, "labels": labels() });
    let subjects = json!([{ "kind": "ServiceAccount", "name": NAME, "namespace": NS }]);
    vec![
        json!({ "apiVersion": "v1", "kind": "ServiceAccount", "metadata": meta }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRole", "metadata": wide,
            "rules": [{ "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list", "watch"] }],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding", "metadata": wide,
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": NAME },
            "subjects": subjects,
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "Role", "metadata": meta,
            "rules": [{ "apiGroups": [""], "resources": ["configmaps"], "resourceNames": [NAME], "verbs": ["get", "list", "watch"] }],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "RoleBinding", "metadata": meta,
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": NAME },
            "subjects": subjects,
        }),
        // Its settings are the agent's (pyo-agent's outbound), not the bundle's.
        json!({ "apiVersion": "v1", "kind": "ConfigMap", "metadata": meta }),
        daemonset(image),
    ]
}

/// The servers' pods. Root with NET_ADMIN alone, for the routing rules; the
/// server's network, since that's what they're in. Nothing of the server's
/// files or processes. On every server, whatever it's kept for: a replica
/// that has none waits.
fn daemonset(image: &str) -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "DaemonSet",
        "metadata": { "name": NAME, "namespace": NS, "labels": labels() },
        "spec": {
            "selector": { "matchLabels": { "app.kubernetes.io/name": NAME } },
            "updateStrategy": { "type": "RollingUpdate", "rollingUpdate": { "maxUnavailable": "100%" } },
            "template": {
                "metadata": { "labels": labels() },
                "spec": {
                    "serviceAccountName": NAME,
                    "automountServiceAccountToken": true,
                    "hostNetwork": true,
                    "priorityClassName": crate::system::SERVER_CRITICAL,
                    "tolerations": [{ "operator": "Exists" }],
                    "containers": [{
                        "name": "outbound",
                        "image": image,
                        "args": [MODE],
                        "env": [
                            { "name": "RUST_LOG", "value": "pyo_agent=info" },
                            { "name": "PYO_NODE_NAME", "valueFrom": { "fieldRef": { "fieldPath": "spec.nodeName" } } },
                        ],
                        "resources": { "requests": { "cpu": "5m", "memory": "16Mi" }, "limits": { "memory": "64Mi" } },
                        "securityContext": { "runAsUser": 0, "privileged": false, "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"], "add": ["NET_ADMIN"] }, "seccompProfile": { "type": "RuntimeDefault" } },
                    }],
                },
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(state: &str, server: Option<&str>) -> State {
        State {
            state: state.into(),
            server: server.map(str::to_owned),
        }
    }

    fn status(services: &[(&str, State)], clean: bool) -> Option<ServerStatus> {
        Some(ServerStatus {
            services: services
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            clean,
            error: None,
        })
    }

    #[test]
    fn a_service_is_as_its_worst_server() {
        let a = status(
            &[
                ("svc_a", state("active", Some("server-2"))),
                ("svc_b", state("active", Some("server-2"))),
            ],
            false,
        );
        let b = status(
            &[
                ("svc_a", state("blocked", None)),
                ("svc_b", state("backup", Some("server-3"))),
            ],
            false,
        );
        for order in [[a.clone(), b.clone()], [b, a]] {
            let r = Report::of(&order, 4);
            assert_eq!(r.services["svc_a"], state("blocked", None));
            assert_eq!(r.services["svc_b"], state("backup", Some("server-3")));
            assert!(!r.idle);
        }
    }

    /// The bundle goes only once every server's pod says it's clean and no
    /// replica is left.
    #[test]
    fn idle_only_when_every_server_is_clean() {
        assert!(Report::of(&[status(&[], true), status(&[], true)], 0).idle);
        assert!(!Report::of(&[status(&[], true), status(&[], true)], 1).idle);
        assert!(!Report::of(&[status(&[], true), status(&[], false)], 0).idle);
        assert!(
            !Report::of(&[status(&[], true), None], 0).idle,
            "one hasn't said"
        );
    }

    #[test]
    fn the_first_container_comes_and_goes() {
        let plain = json!({
            "metadata": { "labels": { "pyo/service-id": "svc_a" } },
            "spec": { "containers": [{ "name": "app", "image": "web:1" }] },
        });
        let mut t = plain.clone();
        set_wait(&mut t, "svc_a", Some("agent:1"));
        assert_eq!(t["metadata"]["labels"][LABEL], "svc_a");
        assert_eq!(t["spec"]["initContainers"][0]["name"], WAIT_CONTAINER);
        assert_eq!(t["spec"]["containers"], plain["spec"]["containers"]);
        // Again: still one.
        set_wait(&mut t, "svc_a", Some("agent:1"));
        assert_eq!(t["spec"]["initContainers"].as_array().unwrap().len(), 1);
        set_wait(&mut t, "svc_a", None);
        assert_eq!(t, plain);
        // Others stay, after it.
        let mut t = plain;
        t["spec"]["initContainers"] = json!([{ "name": "other" }]);
        set_wait(&mut t, "svc_a", Some("agent:1"));
        assert_eq!(t["spec"]["initContainers"][1]["name"], "other");
        set_wait(&mut t, "svc_a", None);
        assert_eq!(t["spec"]["initContainers"], json!([{ "name": "other" }]));
    }

    #[test]
    fn the_first_container_has_no_privileges() {
        let c = wait_container("agent:1");
        let s = &c["securityContext"];
        assert_eq!(s["runAsNonRoot"], true);
        assert_eq!(s["allowPrivilegeEscalation"], false);
        assert_eq!(s["capabilities"], json!({ "drop": ["ALL"] }));
        assert!(c.get("volumeMounts").is_none());
    }

    #[test]
    fn the_pods_get_the_network_and_nothing_else() {
        let all = objects("agent:1");
        let ds = all.iter().find(|o| o["kind"] == "DaemonSet").unwrap();
        let pod = &ds["spec"]["template"]["spec"];
        assert_eq!(pod["hostNetwork"], true);
        for k in ["volumes", "hostPID", "hostIPC"] {
            assert!(pod.get(k).is_none(), "{k}");
        }
        let c = &pod["containers"][0];
        assert_eq!(
            c["securityContext"]["capabilities"],
            json!({ "drop": ["ALL"], "add": ["NET_ADMIN"] })
        );
        assert_eq!(c["securityContext"]["privileged"], false);
        // No `ports`: with the server's network they'd be ports on it.
        assert!(c.get("ports").is_none() && c.get("volumeMounts").is_none());
        // Reads pods and its own ConfigMap, writes nothing.
        for o in all.iter().filter(|o| o["rules"].is_array()) {
            assert_eq!(o["rules"].as_array().unwrap().len(), 1);
            assert_eq!(o["rules"][0]["verbs"], json!(["get", "list", "watch"]));
        }
        let role = all.iter().find(|o| o["kind"] == "Role").unwrap();
        assert_eq!(role["rules"][0]["resourceNames"], json!([NAME]));
        assert!(!serde_json::to_string(&all).unwrap().contains("secrets"));
        // Without data, the pods change nothing yet.
        let cm = all.iter().find(|o| o["kind"] == "ConfigMap").unwrap();
        assert!(cm.get("data").is_none());
    }

    #[test]
    fn on_the_wire() {
        let o: Outbound = serde_json::from_value(json!({ "server": "server-1" })).unwrap();
        assert_eq!(
            serde_json::to_value(&o).unwrap(),
            json!({ "server": "server-1" })
        );
        // An agent or a signer that doesn't know it sees no new field.
        assert!(
            serde_json::to_value(crate::HeartbeatReply::default())
                .unwrap()
                .get("outbound")
                .is_none()
        );
        assert!(
            serde_json::to_value(crate::Heartbeat::default())
                .unwrap()
                .get("outbound")
                .is_none()
        );
    }
}
