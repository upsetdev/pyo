//! What the agent may do in a cluster: the ServiceAccount, roles and
//! bindings of its install manifest (pyo-api's install.rs), plus the
//! admission policy that holds it to them.
//!
//! - It reads what it reports on, cluster-wide (never Secrets).
//! - It writes only in namespaces labelled `pyo.dev/managed=true`: its own
//!   (pyo-system) and the projects' it creates. Each gets a RoleBinding to
//!   `pyo-agent-write`, the only role the agent may bind.
//! - A few named objects elsewhere: the gateway's objects in
//!   `pyo-gateway` (its Services, network policies and ConfigMaps named by
//!   the admission policy, not the role), the GPU device plugin, join tokens, CoreDNS's replica
//!   count and disruption budget, two certificate issuers, the proxy's
//!   GatewayClass and a RuntimeClass.
//! - Servers (labels, taints, cordon, drain, removal) in a role of their own
//!   that can be left out.
//! - The customer's `pyo-system/pyo-policy` ConfigMap: read, never written.
//! - `pyo-system/pyo-verifier`, where the server's verifier says how its
//!   automatic updates stand: read, never written.
//! - Its own Deployment: only its image, image pins, install stamp, and its
//!   pods' priority and tolerations as this release sets them.
//!
//! RBAC can't say "only these names" for creating, or "only namespaces with
//! this label"; the ValidatingAdmissionPolicy does, for requests made by the
//! agent's ServiceAccount.

use serde_json::{Value, json};

use crate::{
    bundles,
    system::{self, cel_literal},
};

pub const NS: &str = "pyo-system";
pub const SA: &str = "pyo-agent";
/// The agent's user name in the API server's eyes.
pub const AGENT_USER: &str = "system:serviceaccount:pyo-system:pyo-agent";
/// The servers' tailnet pods (the agent's tailnet mode, a DaemonSet).
pub const TAILNET_SA: &str = "pyo-tailnet";
pub const TAILNET_USER: &str = "system:serviceaccount:pyo-system:pyo-tailnet";
/// Namespaces the agent may write in carry this label, set to "true".
pub const MANAGED_LABEL: &str = "pyo.dev/managed";
/// The ClusterRole bound in each managed namespace.
pub const WRITE_ROLE: &str = "pyo-agent-write";
/// The RoleBinding to it in each managed namespace.
pub const WRITE_BINDING: &str = "pyo-agent";
/// The customer's switches (see `Policy`), only ever read.
pub const POLICY_CONFIGMAP: &str = "pyo-policy";
/// Where the verifier on the cluster's first server (`pyo-verify`, run as
/// root by a timer there) writes how its automatic updates stand (see
/// [`VerifierStatus`]), only ever read.
pub const VERIFIER_CONFIGMAP: &str = "pyo-verifier";
/// The admission policy and its binding.
pub const ADMISSION_POLICY: &str = "pyo-agent";
/// Server operations: optional.
pub const NODES_ROLE: &str = "pyo-agent-nodes";
/// Disk and network figures through the kubelet: optional.
pub const STATS_ROLE: &str = "pyo-agent-stats";
/// The tailnet listeners' policy: its servers' rule's addresses, in CEL.
const TAILNET_SERVERS: &str = "object.spec.authorization.rules[1].principal.clientCIDRs";
/// The Role the upgrader Job runs with, on the cluster Pyo itself runs on.
pub const UPGRADER: &str = "pyo-upgrade";

const RBAC: &str = "rbac.authorization.k8s.io/v1";

/// The agent's own Deployment, in [`NS`].
pub const AGENT_DEPLOYMENT: &str = "pyo-agent";
/// Its pods' priority: a server short of disk or memory neither evicts the
/// agent nor refuses a new one, so it goes on reporting and cleaning up
/// there. The connect command sets it, and a refresh brings it.
pub const AGENT_PRIORITY: &str = "system-cluster-critical";

/// Its pods' tolerations, in this order: a GPU server kept for GPU work,
/// and a server short of disk or memory (so a new agent starts there after
/// an update). The connect command sets them, and a refresh brings them.
pub fn agent_tolerations() -> Value {
    json!([
        { "key": crate::GPU_RESOURCE, "operator": "Exists", "effect": "NoSchedule" },
        { "key": "node.kubernetes.io/disk-pressure", "operator": "Exists", "effect": "NoSchedule" },
        { "key": "node.kubernetes.io/memory-pressure", "operator": "Exists", "effect": "NoSchedule" },
    ])
}

/// Its pod spec's fields that the agent never changes (all but its
/// containers, priority and tolerations), as of Kubernetes 1.30: a field
/// the API server doesn't know would break the whole policy.
const AGENT_POD_KEPT: [&str; 34] = [
    "activeDeadlineSeconds",
    "affinity",
    "automountServiceAccountToken",
    "dnsConfig",
    "dnsPolicy",
    "enableServiceLinks",
    "ephemeralContainers",
    "hostAliases",
    "hostIPC",
    "hostNetwork",
    "hostPID",
    "hostUsers",
    "hostname",
    "imagePullSecrets",
    "initContainers",
    "nodeName",
    "nodeSelector",
    "os",
    "overhead",
    "preemptionPolicy",
    "priority",
    "readinessGates",
    "resourceClaims",
    "restartPolicy",
    "runtimeClassName",
    "schedulerName",
    "schedulingGates",
    "securityContext",
    "serviceAccountName",
    "setHostnameAsFQDN",
    "shareProcessNamespace",
    "subdomain",
    "terminationGracePeriodSeconds",
    "volumes",
];
/// Its containers' fields that the agent never changes (all but the agent
/// container's image and the pinned env values), as of Kubernetes 1.30.
const AGENT_CONTAINER_KEPT: [&str; 20] = [
    "args",
    "command",
    "envFrom",
    "imagePullPolicy",
    "lifecycle",
    "livenessProbe",
    "ports",
    "readinessProbe",
    "resizePolicy",
    "resources",
    "restartPolicy",
    "securityContext",
    "startupProbe",
    "stdin",
    "stdinOnce",
    "terminationMessagePath",
    "terminationMessagePolicy",
    "tty",
    "volumeDevices",
    "volumeMounts",
];
/// The Deployment spec's fields kept as they are (all but its template).
const AGENT_SPEC_KEPT: [&str; 7] = [
    "minReadySeconds",
    "paused",
    "progressDeadlineSeconds",
    "replicas",
    "revisionHistoryLimit",
    "selector",
    "strategy",
];

/// CEL: `new.f` and `old.f` both missing, or equal.
fn kept_field(new: &str, old: &str, f: &str) -> String {
    format!("(has({new}.{f}) == has({old}.{f}) && (!has({new}.{f}) || {new}.{f} == {old}.{f}))")
}

/// CEL, for an update of the agent's own Deployment: all as it was but the
/// install stamp, the agent container's image (an update of the agent) and
/// pinned env values (a refresh), and its pods' priority and tolerations,
/// which may only become [`AGENT_PRIORITY`] and [`agent_tolerations`]. So
/// its token, Pyo's address, its other env, volumes and service account
/// stay as the connect command set them.
pub fn agent_deployment_kept() -> String {
    let (n, o) = ("object", "oldObject");
    let (t, ot) = ("object.spec.template.spec", "oldObject.spec.template.spec");
    let ann =
        |x: &str| format!("(has({x}.metadata.annotations) ? {x}.metadata.annotations : {{}})");
    let labels = |x: &str| format!("(has({x}.metadata.labels) ? {x}.metadata.labels : {{}})");
    let spec: Vec<String> = AGENT_SPEC_KEPT
        .iter()
        .map(|f| kept_field(&format!("{n}.spec"), &format!("{o}.spec"), f))
        .collect();
    let pod: Vec<String> = AGENT_POD_KEPT
        .iter()
        .map(|f| kept_field(t, ot, f))
        .collect();
    let container: Vec<String> = AGENT_CONTAINER_KEPT
        .iter()
        .map(|f| kept_field("c", "p", f))
        .collect();
    let pinned = cel_literal(&json!(PINNED_ENV));
    format!(
        "{labels_n} == {labels_o} && \
         {ann_n}.all(k, k == '{stamp}' || (k in {ann_o} && {ann_o}[k] == {ann_n}[k])) && {ann_o}.all(k, k == '{stamp}' || k in {ann_n}) && \
         {spec} && {template_meta} && {pod} && \
         (!has({t}.priorityClassName) ? !has({ot}.priorityClassName) : ({t}.priorityClassName == '{priority}' || (has({ot}.priorityClassName) && {ot}.priorityClassName == {t}.priorityClassName))) && \
         ((has({t}.tolerations) ? {t}.tolerations : []) == (has({ot}.tolerations) ? {ot}.tolerations : []) || (has({t}.tolerations) && {t}.tolerations == {tolerations})) && \
         size({t}.containers) == size({ot}.containers) && \
         {t}.containers.all(c, {ot}.containers.exists(p, p.name == c.name && (c.name == 'agent' || c.image == p.image) && {container} && \
             (has(c.env) ? c.env : []).all(e, e.name in {pinned} ? !has(e.valueFrom) : (has(p.env) && p.env.exists(x, x == e))) && \
             (has(p.env) ? p.env : []).all(x, x.name in {pinned} || (has(c.env) && c.env.exists(e, e == x)))))",
        labels_n = labels(n),
        labels_o = labels(o),
        ann_n = ann(n),
        ann_o = ann(o),
        stamp = INSTALL_ANNOTATION,
        spec = spec.join(" && "),
        template_meta = kept_field(
            &format!("{n}.spec.template"),
            &format!("{o}.spec.template"),
            "metadata"
        ),
        pod = pod.join(" && "),
        priority = AGENT_PRIORITY,
        tolerations = cel_literal(&agent_tolerations()),
        container = container.join(" && "),
    )
}

fn labels() -> Value {
    json!({ "app.kubernetes.io/managed-by": "pyo", "app.kubernetes.io/part-of": "pyo-agent" })
}

fn cluster_role(name: &str, rules: Value) -> Value {
    json!({ "apiVersion": RBAC, "kind": "ClusterRole", "metadata": { "name": name, "labels": labels() }, "rules": rules })
}

fn cluster_binding(name: &str) -> Value {
    json!({
        "apiVersion": RBAC, "kind": "ClusterRoleBinding", "metadata": { "name": name, "labels": labels() },
        "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": name },
        "subjects": [{ "kind": "ServiceAccount", "name": SA, "namespace": NS }],
    })
}

fn role(ns: &str, name: &str, rules: Value) -> Value {
    json!({ "apiVersion": RBAC, "kind": "Role", "metadata": { "name": name, "namespace": ns, "labels": labels() }, "rules": rules })
}

fn role_binding(ns: &str, name: &str, kind: &str, role: &str) -> Value {
    json!({
        "apiVersion": RBAC, "kind": "RoleBinding", "metadata": { "name": name, "namespace": ns, "labels": labels() },
        "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": kind, "name": role },
        "subjects": [{ "kind": "ServiceAccount", "name": SA, "namespace": NS }],
    })
}

/// The binding that lets the agent write in a managed namespace.
pub fn write_binding(ns: &str) -> Value {
    role_binding(ns, WRITE_BINDING, "ClusterRole", WRITE_ROLE)
}

/// A project's id, on its namespace (rollouts set it).
pub const PROJECT_LABEL: &str = "pyo/project-id";
/// A volume's id, on the claim the agent made for it.
pub const VOLUME_LABEL: &str = "pyo/volume-id";
/// Namespaces never deleted for a project, whatever their labels: the
/// cluster's and Pyo's own. Team databases' (`pyo-db-<team>`) too, by prefix.
pub const KEPT_NAMESPACES: [&str; 6] = [
    "default",
    NS,
    system::GATEWAY_NS,
    system::WAF_NS,
    "pyo-databases",
    "cert-manager",
];
const KEPT_PREFIXES: [&str; 2] = ["kube-", "pyo-db-"];

/// Why namespace `name` (with `labels`) isn't deleted for deleted project
/// `project_id`; None when it may be. Only a namespace Pyo manages for that
/// very project: never the cluster's, Pyo's own, a system bundle's or a
/// team's databases'. The admission policy holds the agent to the same.
pub fn project_namespace_refusal(
    name: &str,
    labels: &std::collections::BTreeMap<String, String>,
    project_id: &str,
) -> Option<String> {
    let label = |k: &str| labels.get(k).map(String::as_str).unwrap_or("");
    if KEPT_NAMESPACES.contains(&name) || KEPT_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return Some(format!(
            "{name} is a system namespace and is never deleted."
        ));
    }
    if label(MANAGED_LABEL) != "true" || !label(bundles::BUNDLE_LABEL).is_empty() {
        return Some(format!("{name} isn't a project namespace Pyo manages."));
    }
    if project_id.is_empty() || label(PROJECT_LABEL) != project_id {
        return Some(format!("{name} belongs to another project, or none."));
    }
    None
}

/// Whether a namespace is the cluster's or Pyo's own, so never a project's:
/// the kept ones, Pyo's static sites', Pyo Storage's and the outbound
/// servers', and `kube-*` and `pyo-db-*`.
pub fn system_namespace(name: &str) -> bool {
    KEPT_NAMESPACES.contains(&name)
        || name == system::STATIC_NS
        || name == system::STORAGE_NS
        || name == crate::outbound::NS
        || KEPT_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Whether a namespace that's already there is one Pyo made, by its labels.
/// Every version labels what it creates `app.kubernetes.io/managed-by=pyo`
/// (projects', since 0.1.0) or `pyo.dev/managed=true` (any it writes in,
/// databases' included). The admission policy goes by the same two.
pub fn made_by_pyo(labels: &std::collections::BTreeMap<String, String>) -> bool {
    labels.get(MANAGED_LABEL).is_some_and(|v| v == "true")
        || labels
            .get("app.kubernetes.io/managed-by")
            .is_some_and(|v| v == "pyo")
}

/// Why Pyo won't write in namespace `name`, given its labels as the
/// cluster has them (none when there's no such namespace yet): it's there
/// and Pyo didn't make it. Pyo never takes over someone else's namespace,
/// where its objects could replace theirs.
pub fn foreign_namespace(
    name: &str,
    labels: Option<&std::collections::BTreeMap<String, String>>,
) -> Option<String> {
    match labels {
        Some(l) if !made_by_pyo(l) => Some(format!(
            "A namespace named {name} already exists on this cluster. Pyo didn't create it, so it won't change it."
        )),
        _ => None,
    }
}

/// Why namespace `name` can't be a project's, as [`foreign_namespace`],
/// and never the cluster's or Pyo's own whatever its labels say.
pub fn project_namespace_taken(
    name: &str,
    labels: Option<&std::collections::BTreeMap<String, String>>,
) -> Option<String> {
    if system_namespace(name) {
        return Some(format!(
            "{name} is a system namespace. Use a project with another name."
        ));
    }
    foreign_namespace(name, labels).map(|why| format!("{why} Use a project with another name."))
}

/// The labels a namespace the agent manages carries.
pub fn managed_namespace(ns: &str) -> Value {
    let mut labels = json!({ MANAGED_LABEL: "true" });
    // A team's databases (CloudNativePG, the MySQL operator, KV): Pod
    // Security's baseline enforced, as in projects' namespaces.
    if ns.starts_with("pyo-db-") {
        labels[PSA_ENFORCE] = json!("baseline");
        labels["pod-security.kubernetes.io/enforce-version"] = json!("latest");
    }
    json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": ns, "labels": labels } })
}

/// Pod Security Admission's enforced level on a namespace.
pub const PSA_ENFORCE: &str = "pod-security.kubernetes.io/enforce";

/// The sysctls Pod Security's baseline allows ("safe" ones).
const SAFE_SYSCTLS: [&str; 10] = [
    "kernel.shm_rmid_forced",
    "net.ipv4.ip_local_port_range",
    "net.ipv4.ip_unprivileged_port_start",
    "net.ipv4.tcp_syncookies",
    "net.ipv4.ping_group_range",
    "net.ipv4.ip_local_reserved_ports",
    "net.ipv4.tcp_keepalive_time",
    "net.ipv4.tcp_fin_timeout",
    "net.ipv4.tcp_keepalive_intvl",
    "net.ipv4.tcp_keepalive_probes",
];

const READ: [&str; 3] = ["get", "list", "watch"];
const ALL: [&str; 7] = [
    "get", "list", "watch", "create", "update", "patch", "delete",
];

/// The agent's ServiceAccount, roles and bindings. `upgrades`: on the
/// cluster Pyo itself runs on, where the agent starts Pyo's upgrader.
pub fn objects(upgrades: bool) -> Vec<Value> {
    let mut out = vec![
        json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": NS, "labels": { MANAGED_LABEL: "true" } } }),
        json!({ "apiVersion": "v1", "kind": "ServiceAccount", "metadata": { "name": SA, "namespace": NS, "labels": labels() } }),
        // What it reports on: servers, workloads, volumes, storage, HTTPS.
        cluster_role(
            "pyo-agent-read",
            json!([
                { "apiGroups": [""], "resources": ["nodes", "namespaces", "pods", "services", "events", "persistentvolumeclaims", "persistentvolumes"], "verbs": READ },
                { "apiGroups": ["apps"], "resources": ["deployments", "statefulsets", "daemonsets", "replicasets"], "verbs": READ },
                { "apiGroups": ["batch"], "resources": ["jobs", "cronjobs"], "verbs": READ },
                { "apiGroups": ["autoscaling"], "resources": ["horizontalpodautoscalers"], "verbs": READ },
                { "apiGroups": ["networking.k8s.io"], "resources": ["networkpolicies"], "verbs": READ },
                { "apiGroups": ["storage.k8s.io"], "resources": ["storageclasses"], "verbs": READ },
                { "apiGroups": ["node.k8s.io"], "resources": ["runtimeclasses"], "verbs": READ },
                { "apiGroups": ["metrics.k8s.io"], "resources": ["nodes", "pods"], "verbs": ["get", "list"] },
                { "apiGroups": ["cert-manager.io"], "resources": ["certificates", "clusterissuers"], "verbs": READ },
                { "apiGroups": ["gateway.networking.k8s.io"], "resources": ["gatewayclasses", "gateways", "httproutes"], "verbs": READ },
                { "apiGroups": ["admissionregistration.k8s.io"], "resources": ["validatingadmissionpolicies", "validatingadmissionpolicybindings"], "verbs": ["get"], "resourceNames": [ADMISSION_POLICY] },
                // To check what the gateway's controller may read (asks only).
                { "apiGroups": ["authorization.k8s.io"], "resources": ["subjectaccessreviews"], "verbs": ["create"] },
            ]),
        ),
        cluster_binding("pyo-agent-read"),
        // Project namespaces: create them, label them, and bind the write
        // role in them (no other role).
        cluster_role(
            "pyo-agent-namespaces",
            json!([
                // Delete: a deleted project's (the admission policy says which).
                { "apiGroups": [""], "resources": ["namespaces"], "verbs": ["create", "patch", "delete"] },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["rolebindings"], "verbs": ["get", "create", "patch"] },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["clusterroles"], "verbs": ["bind"], "resourceNames": [WRITE_ROLE] },
            ]),
        ),
        cluster_binding("pyo-agent-namespaces"),
        // Inside a managed namespace: the services it deploys. No
        // ConfigMaps: nothing Pyo deploys needs one, and so the customer's
        // policy ConfigMap stays out of reach.
        cluster_role(
            WRITE_ROLE,
            json!([
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list", "watch", "create", "delete"] },
                { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
                { "apiGroups": [""], "resources": ["pods/exec"], "verbs": ["get", "create"] },
                { "apiGroups": [""], "resources": ["services", "secrets", "serviceaccounts", "persistentvolumeclaims"], "verbs": ALL },
                { "apiGroups": [""], "resources": ["events"], "verbs": READ },
                { "apiGroups": ["apps"], "resources": ["deployments", "statefulsets", "daemonsets"], "verbs": ALL },
                { "apiGroups": ["batch"], "resources": ["jobs", "cronjobs"], "verbs": ALL },
                { "apiGroups": ["autoscaling"], "resources": ["horizontalpodautoscalers"], "verbs": ALL },
                { "apiGroups": ["networking.k8s.io"], "resources": ["networkpolicies"], "verbs": ALL },
                { "apiGroups": ["policy"], "resources": ["poddisruptionbudgets"], "verbs": ALL },
                // Databases (pyo-db-controller's), and nothing else of the system.
                { "apiGroups": ["pyo.dev"], "resources": ["databases"], "verbs": ALL },
            ]),
        ),
        write_binding(NS),
        // The customer's switches, and their verifier's status: read only.
        role(
            NS,
            "pyo-agent-policy",
            json!([
                { "apiGroups": [""], "resources": ["configmaps"], "verbs": ["get"], "resourceNames": [POLICY_CONFIGMAP, VERIFIER_CONFIGMAP] },
            ]),
        ),
        role_binding(NS, "pyo-agent-policy", "Role", "pyo-agent-policy"),
        // kube-system: only these objects. Creating can't be limited to a
        // name here; the admission policy does that.
        role(
            "kube-system",
            "pyo-agent",
            json!([
                // Join tokens: created, then deleted by name.
                { "apiGroups": [""], "resources": ["secrets"], "verbs": ["create", "delete"] },
                { "apiGroups": ["apps"], "resources": ["daemonsets"], "verbs": ["create"] },
                { "apiGroups": ["apps"], "resources": ["daemonsets"], "verbs": ["get", "patch"], "resourceNames": ["nvidia-device-plugin"] },
                // Cluster DNS on more than one server: k3s's CoreDNS scaled
                // (its replica count only) and a disruption budget for it.
                { "apiGroups": ["apps"], "resources": ["deployments/scale"], "verbs": ["get", "patch"], "resourceNames": [system::COREDNS] },
                { "apiGroups": ["policy"], "resources": ["poddisruptionbudgets"], "verbs": ["create"] },
                { "apiGroups": ["policy"], "resources": ["poddisruptionbudgets"], "verbs": ["get", "patch", "delete"], "resourceNames": [system::COREDNS_BUDGET] },
            ]),
        ),
        role_binding("kube-system", "pyo-agent", "Role", "pyo-agent"),
        // The gateway's namespace: routes, Gateways, Backends,
        // certificates and client policies. Its Secrets (certificates, and
        // the proxy's own): written by name, never read or listed.
        json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": system::GATEWAY_NS } }),
        role(
            system::GATEWAY_NS,
            "pyo-agent",
            json!([
                { "apiGroups": ["gateway.networking.k8s.io"], "resources": ["gateways", "httproutes", "tcproutes", "udproutes"], "verbs": ALL },
                { "apiGroups": ["gateway.envoyproxy.io"], "resources": ["backends", "clienttrafficpolicies", "securitypolicies", "backendtrafficpolicies", "envoyextensionpolicies", "envoyproxies", "httproutefilters"], "verbs": ALL },
                { "apiGroups": ["cert-manager.io"], "resources": ["certificates"], "verbs": ALL },
                // A certificate retired for an uploaded one keeps its Secret
                // and leaves its requests behind: listed to find them, then
                // deleted. Never made or changed.
                { "apiGroups": ["cert-manager.io"], "resources": ["certificaterequests"], "verbs": ["list", "delete"] },
                { "apiGroups": [""], "resources": ["secrets"], "verbs": ["create", "patch", "delete"] },
                // Services, network policies and ConfigMaps: written without
                // names here, so a release that adds one changes no role.
                // The admission policy (`gatewayAllowed`) holds each to
                // Pyo's own, by name and content. ConfigMaps are read by
                // name only.
                { "apiGroups": [""], "resources": ["services"], "verbs": ["get", "create", "patch", "delete"] },
                { "apiGroups": ["networking.k8s.io"], "resources": ["networkpolicies"], "verbs": ["get", "create", "patch", "delete"] },
                { "apiGroups": [""], "resources": ["configmaps"], "verbs": ["create", "patch", "delete"] },
                { "apiGroups": [""], "resources": ["configmaps"], "verbs": ["get"], "resourceNames": [system::ORIGIN_PULL_SECRET, system::TAILNET_WANTED] },
                // The proxy's failed pods, cleaned up (an eviction on a full
                // disk leaves one each try).
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["delete"] },
            ]),
        ),
        role_binding(system::GATEWAY_NS, "pyo-agent", "Role", "pyo-agent"),
        // The servers' tailnet pods (the agent's tailnet mode): Tailscale's
        // certificates into their Secrets, and the Services to host.
        json!({ "apiVersion": "v1", "kind": "ServiceAccount", "metadata": { "name": TAILNET_SA, "namespace": NS, "labels": labels() } }),
        role(
            system::GATEWAY_NS,
            TAILNET_SA,
            json!([
                { "apiGroups": [""], "resources": ["secrets"], "verbs": ["create", "patch", "delete"] },
                { "apiGroups": [""], "resources": ["configmaps"], "verbs": ["get"], "resourceNames": [system::TAILNET_WANTED] },
            ]),
        ),
        json!({
            "apiVersion": RBAC, "kind": "RoleBinding", "metadata": { "name": TAILNET_SA, "namespace": system::GATEWAY_NS, "labels": labels() },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": TAILNET_SA },
            "subjects": [{ "kind": "ServiceAccount", "name": TAILNET_SA, "namespace": NS }],
        }),
        // Cluster-wide objects it owns, by name.
        cluster_role(
            "pyo-agent-cluster",
            json!([
                { "apiGroups": ["cert-manager.io"], "resources": ["clusterissuers"], "verbs": ["create"] },
                { "apiGroups": ["cert-manager.io"], "resources": ["clusterissuers"], "verbs": ["patch"], "resourceNames": ["pyo-letsencrypt", "pyo-selfsigned"] },
                { "apiGroups": ["node.k8s.io"], "resources": ["runtimeclasses"], "verbs": ["create"] },
                { "apiGroups": ["node.k8s.io"], "resources": ["runtimeclasses"], "verbs": ["patch"], "resourceNames": ["nvidia"] },
                { "apiGroups": ["gateway.networking.k8s.io"], "resources": ["gatewayclasses"], "verbs": ["create"] },
                { "apiGroups": ["gateway.networking.k8s.io"], "resources": ["gatewayclasses"], "verbs": ["patch"], "resourceNames": ["pyo"] },
                // A volume moved to another project: its data kept (Retain)
                // and bound to its new claim. Never made or deleted.
                { "apiGroups": [""], "resources": ["persistentvolumes"], "verbs": ["patch"] },
            ]),
        ),
        cluster_binding("pyo-agent-cluster"),
        // System bundles (bundles.rs): their cluster-wide objects by name, and in
        // their own namespaces only what a bundle has (bound there when one
        // is installed). The admission policy holds both to the bundles.
        // (Names only, so any images do.)
        cluster_role(
            bundles::CLUSTER_ROLE,
            Value::Array(bundles::cluster_rules(&bundles::policy_bundles(
                system::WAF_IMAGE_DEFAULT,
                system::GEOIP_IMAGE_DEFAULT,
            ))),
        ),
        cluster_binding(bundles::CLUSTER_ROLE),
        cluster_role(
            bundles::WRITE_ROLE,
            Value::Array(bundles::write_rules(&bundles::policy_bundles(
                system::WAF_IMAGE_DEFAULT,
                system::GEOIP_IMAGE_DEFAULT,
            ))),
        ),
        // Optional: servers. Labels, taints and regions; pausing, draining
        // and removing them (evicting or deleting their pods anywhere).
        // Without it those actions fail and the rest works.
        cluster_role(
            NODES_ROLE,
            json!([
                { "apiGroups": [""], "resources": ["nodes"], "verbs": ["patch", "delete"] },
                { "apiGroups": [""], "resources": ["pods/eviction"], "verbs": ["create"] },
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["delete"] },
            ]),
        ),
        cluster_binding(NODES_ROLE),
        // Optional: disk and network figures from each server's kubelet.
        cluster_role(
            STATS_ROLE,
            json!([
                { "apiGroups": [""], "resources": ["nodes/proxy"], "verbs": ["get"] },
            ]),
        ),
        cluster_binding(STATS_ROLE),
        // HTTPS and the gateway: installed with the agent, not by it.
        system::cert_manager_chart(),
        system::envoy_gateway_chart(),
    ];
    if upgrades {
        // Pyo's upgrader: the agent writes its Role (whatever a release
        // needs in pyo-system) and binds it to the upgrader's account.
        out.push(role(NS, "pyo-agent-upgrade", json!([
            { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles", "rolebindings"], "verbs": ["create"] },
            { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles", "rolebindings"], "verbs": ["get", "patch"], "resourceNames": [UPGRADER] },
            { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles"], "verbs": ["escalate", "bind"], "resourceNames": [UPGRADER] },
        ])));
        out.push(role_binding(
            NS,
            "pyo-agent-upgrade",
            "Role",
            "pyo-agent-upgrade",
        ));
    }
    out
}

/// The Gateway section's fixed objects in pyo-gateway, for the admission
/// policy (CEL, joined with `||`): the 404 filter of the anchor routes,
/// the tailnet Gateway's anchor route and its policy, the shared :80
/// listener's anchor policy (its route passes as any route there does),
/// and the policy on each of Pyo's own tailnet routes. Routes are compared
/// field by field: the API server fills in defaults (a parent's group and
/// kind).
fn anchor_pinned() -> String {
    let gw = system::GATEWAY_NS;
    let mut out = vec![
        format!(
            "(request.resource.resource == 'httproutefilters' && variables.objName == '{name}' && (request.operation == 'DELETE' || object.spec == {spec}))",
            name = system::NOT_FOUND_FILTER,
            spec = cel_literal(&system::not_found_filter_spec()),
        ),
        format!(
            "(request.resource.resource == 'httproutes' && variables.objName == '{name}' && (request.operation == 'DELETE' || (!has(object.spec.hostnames) && \
                size(object.spec.parentRefs) == 1 && object.spec.parentRefs[0].name == '{tgw}' && object.spec.parentRefs[0].sectionName == '{section}' && (!has(object.spec.parentRefs[0].namespace) || object.spec.parentRefs[0].namespace == '{gw}') && \
                size(object.spec.rules) == 1 && object.spec.rules.all(r, (!has(r.backendRefs) || size(r.backendRefs) == 0) && size(r.filters) == 1 && r.filters.all(f, f.type == 'ExtensionRef' && f.extensionRef == {not_found}) && \
                    size(r.matches) == 1 && r.matches.all(m, m.path.type == 'Exact' && m.path.value == '{path}')))))",
            name = system::TAILNET_ANCHOR,
            tgw = system::TAILNET_GATEWAY,
            section = system::TAILNET_HTTPS_SECTION,
            not_found = cel_literal(&system::not_found_ref()),
            path = system::ANCHOR_PATH,
        ),
        format!(
            "(request.resource.resource == 'backendtrafficpolicies' && variables.objName == '{name}' && (request.operation == 'DELETE' || object.spec == {spec}))",
            name = system::TAILNET_ANCHOR,
            spec = cel_literal(&system::anchor_policy_spec(system::TAILNET_GATEWAY)),
        ),
        format!(
            "(request.resource.resource == 'securitypolicies' && variables.objName == '{name}' && (request.operation == 'DELETE' || object.spec == {spec}))",
            name = system::HTTP_ANCHOR,
            spec = cel_literal(&system::anchor_security_spec(system::HTTP_GATEWAY)),
        ),
    ];
    for (name, _, _) in system::TAILNET_OWN_ROUTES {
        out.push(format!(
            "(request.resource.resource == 'backendtrafficpolicies' && variables.objName == '{name}' && (request.operation == 'DELETE' || object.spec == {spec}))",
            spec = cel_literal(&system::tailnet_own_policy_spec(name)),
        ));
    }
    out.join(" || ")
}

/// What the admission policy pins of a route's WAF call: all but where it
/// sends (checked on its own: the API server fills in a weight).
fn waf_pinned_for(block: bool) -> serde_json::Map<String, Value> {
    let mut m = system::waf_ext_proc(block)
        .as_object()
        .cloned()
        .unwrap_or_default();
    m.remove("backendRefs");
    m
}

/// The CEL behind the admission policy, for requests by the agent.
/// `waf_image` and `geoip_image`: the installation's images for the WAF's
/// processor and the proxies' GeoIP database, the only ones they may use.
pub fn admission(waf_image: &str, geoip_image: &str) -> Vec<Value> {
    admission_for(false, waf_image, geoip_image)
}

/// [`admission`] for an install with (`self_update`) or without the
/// [`SELF_UPDATE_ROLE`]: with it, the policy lets the agent update its own
/// roles and bindings ([`own_roles_cel`]). Without it that stays refused,
/// whatever the roles say.
pub fn admission_for(self_update: bool, waf_image: &str, geoip_image: &str) -> Vec<Value> {
    admission_with(
        self_update,
        waf_image,
        geoip_image,
        &system::static_image_from_env(),
        &system::agent_image_from_env(),
        &system::db_images_from_env(),
    )
}

/// The agent's own roles and bindings, as every install can have them
/// (the upgrader's and the self-update role's too): (resource, namespace or
/// "", name).
pub fn own_role_objects() -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = objects(true)
        .iter()
        .chain(self_update_objects().iter())
        .filter_map(|o| {
            let resource = match o["kind"].as_str()? {
                "ClusterRole" => "clusterroles",
                "ClusterRoleBinding" => "clusterrolebindings",
                "Role" => "roles",
                "RoleBinding" => "rolebindings",
                _ => return None,
            };
            Some((
                resource.to_owned(),
                o["metadata"]["namespace"].as_str().unwrap_or("").to_owned(),
                o["metadata"]["name"].as_str()?.to_owned(),
            ))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The `ownRoles` variable, with the self-update role: an update (never a
/// create or a delete) of one of the agent's own roles or bindings, by
/// namespace and name. A binding's subjects stay Pyo's own accounts in
/// pyo-system (Kubernetes never lets a binding's role change). What a role
/// holds isn't pinned: a later release's rules are what a refresh brings.
fn own_roles_cel() -> String {
    let own = own_role_objects();
    let of = |resource: &str| -> Value {
        json!(
            own.iter()
                .filter(|(r, _, _)| r == resource)
                .map(|(_, ns, name)| if ns.is_empty() {
                    name.clone()
                } else {
                    format!("{ns}/{name}")
                })
                .collect::<Vec<_>>()
        )
    };
    let subjects = format!(
        "has(object.subjects) && object.subjects.all(s, s.kind == 'ServiceAccount' && has(s.namespace) && s.namespace == '{NS}' && s.name in ['{SA}', '{TAILNET_SA}'])"
    );
    format!(
        "request.resource.group == 'rbac.authorization.k8s.io' && request.operation == 'UPDATE' && variables.sub == '' && (\
            (request.resource.resource == 'clusterroles' && variables.reqName in {cluster_roles}) || \
            (request.resource.resource == 'clusterrolebindings' && variables.reqName in {cluster_bindings} && {subjects}) || \
            (request.resource.resource == 'roles' && (variables.ns + '/' + variables.reqName) in {roles}) || \
            (request.resource.resource == 'rolebindings' && (variables.ns + '/' + variables.reqName) in {bindings} && {subjects}))",
        cluster_roles = cel_literal(&of("clusterroles")),
        cluster_bindings = cel_literal(&of("clusterrolebindings")),
        roles = cel_literal(&of("roles")),
        bindings = cel_literal(&of("rolebindings")),
    )
}

/// [`admission_for`] with these images for Pyo Static, the outbound servers
/// and the databases too, rather than the installation's.
pub fn admission_with(
    self_update: bool,
    waf_image: &str,
    geoip_image: &str,
    static_image: &str,
    agent_image: &str,
    db: &system::DbImages,
) -> Vec<Value> {
    let bundles =
        bundles::policy_bundles_with(waf_image, geoip_image, static_image, agent_image, db);
    // The pod spec of whatever the request makes pods from.
    let pod_spec = "object.kind == 'Pod' ? object.spec : object.kind == 'CronJob' ? object.spec.jobTemplate.spec.template.spec : object.spec.template.spec";
    let validations = json!([
        // The servers' tailnet pods: only Tailscale's certificates, in
        // their Secrets (the agent's own rules below apply to them too).
        {
            "expression": format!("request.userInfo.username != '{TAILNET_USER}' || (variables.ns == '{gw}' && request.resource.resource == 'secrets' && variables.sub == '' && variables.objName.startsWith('{prefix}') && (request.operation == 'DELETE' || object.type == 'kubernetes.io/tls'))",
                gw = system::GATEWAY_NS, prefix = system::TAILNET_TLS_PREFIX),
            "message": "Pyo's tailnet pods only write Tailscale's certificates.",
        },
        // Only namespaces it manages, and the named objects of kube-system.
        {
            "expression": "variables.ns == '' || request.resource.resource == 'namespaces' || variables.managed || variables.kubeSystemAllowed || variables.gatewayAllowed || variables.drain || variables.bundleAllowed || variables.ownRoles",
            "messageExpression": "variables.ns in ['kube-system', 'pyo-gateway'] ? 'In ' + variables.ns + ', Pyo\\'s agent only writes its own objects, with exactly the content this release defines.' : 'Pyo\\'s agent only changes namespaces labelled pyo.dev/managed=true; ' + variables.ns + ' isn\\'t one.'",
        },
        // Bundles' cluster-wide objects and charts: only as a bundle has them.
        {
            "expression": format!("!(request.resource.resource in {}) || variables.bundleAllowed || variables.ownRoles", cel_literal(&json!(bundles::guarded_resources()))),
            "message": "Pyo's agent only writes its components' own objects, as this release defines them.",
        },
        // In a bundle's namespace, only the bundle's own containers.
        {
            "expression": "variables.bundlePods",
            "message": "In a component's namespace, Pyo's agent only runs that component's own containers.",
        },
        {
            "expression": "variables.clusterWideAllowed",
            "message": "Pyo's agent only writes its own issuers, gateway class and GPU runtime, as this release defines them.",
        },
        // Namespaces: new ones it creates, or its own; never kube-*/default.
        {
            "expression": "request.resource.resource != 'namespaces' || request.operation == 'DELETE' || (!(variables.reqName in ['default', 'kube-system', 'kube-public', 'kube-node-lease']) && (request.operation == 'CREATE' || (has(oldObject.metadata.labels) && (oldObject.metadata.labels[?'pyo.dev/managed'].orValue('') == 'true' || oldObject.metadata.labels[?'app.kubernetes.io/managed-by'].orValue('') == 'pyo'))))",
            "message": "Pyo's agent only creates namespaces or changes its own.",
        },
        // Deleting one: a system bundle's own, or a project's (managed, with
        // its project's label); never the cluster's, Pyo's or a team's
        // databases' (project_namespace_refusal).
        {
            "expression": format!("request.resource.resource != 'namespaces' || request.operation != 'DELETE' || (!(variables.reqName in {kept}) && !({prefixes}.exists(p, variables.reqName.startsWith(p))) && has(oldObject.metadata.labels) && (\
                (variables.reqName in {bundle_ns} && oldObject.metadata.labels[?'{bundle}'].orValue('') != '') || \
                (!(variables.reqName in {bundle_ns}) && oldObject.metadata.labels[?'{managed}'].orValue('') == 'true' && oldObject.metadata.labels[?'{project}'].orValue('') != '' && oldObject.metadata.labels[?'{bundle}'].orValue('') == '')))",
                kept = cel_literal(&json!(KEPT_NAMESPACES.iter().filter(|n| !bundles.iter().any(|b| b.namespace == **n)).collect::<Vec<_>>())),
                prefixes = cel_literal(&json!(KEPT_PREFIXES)),
                bundle_ns = cel_literal(&json!(bundles.iter().map(|b| b.namespace.as_str()).collect::<Vec<_>>())),
                bundle = bundles::BUNDLE_LABEL,
                managed = MANAGED_LABEL,
                project = PROJECT_LABEL),
            "message": "Pyo's agent only deletes a deleted project's namespace, or a component's own.",
        },
        // Volume claims: deleted only when Pyo made them for a volume
        // (labelled with its id) in a project's namespace; that label is
        // set when a claim is made and never added or changed after.
        {
            "expression": format!("request.resource.resource != 'persistentvolumeclaims' || variables.sub != '' || request.operation == 'CREATE' || variables.bundleAllowed || (request.operation == 'DELETE' ? \
                (variables.managed && namespaceObject.metadata.labels[?'{project}'].orValue('') != '' && namespaceObject.metadata.labels[?'{bundle}'].orValue('') == '' && has(oldObject.metadata.labels) && oldObject.metadata.labels[?'{volume}'].orValue('') != '' && oldObject.metadata.labels[?'app.kubernetes.io/managed-by'].orValue('') == 'pyo') : \
                ((has(oldObject.metadata.labels) ? oldObject.metadata.labels[?'{volume}'].orValue('') : '') == (has(object.metadata.labels) ? object.metadata.labels[?'{volume}'].orValue('') : '')))",
                project = PROJECT_LABEL,
                bundle = bundles::BUNDLE_LABEL,
                volume = VOLUME_LABEL),
            "message": "Pyo's agent only deletes the claims it made for a volume, in a project's namespace.",
        },
        // Volumes behind claims: only rebinding one (its claim and reclaim
        // policy), once it's labelled as a Pyo volume's; that label is set
        // once, never changed. What it holds, its size, class and server
        // stay as they are.
        {
            "expression": format!("request.resource.resource != 'persistentvolumes' || (request.operation == 'UPDATE' && variables.sub == '' && \
                (has(object.metadata.labels) ? object.metadata.labels[?'{volume}'].orValue('') : '') != '' && \
                ((has(oldObject.metadata.labels) ? oldObject.metadata.labels[?'{volume}'].orValue('') : '') in ['', (has(object.metadata.labels) ? object.metadata.labels[?'{volume}'].orValue('') : '')]) && \
                object.spec.capacity == oldObject.spec.capacity && \
                (has(object.spec.accessModes) ? object.spec.accessModes : []) == (has(oldObject.spec.accessModes) ? oldObject.spec.accessModes : []) && \
                (has(object.spec.storageClassName) ? object.spec.storageClassName : '') == (has(oldObject.spec.storageClassName) ? oldObject.spec.storageClassName : '') && \
                has(object.spec.nodeAffinity) == has(oldObject.spec.nodeAffinity) && (!has(object.spec.nodeAffinity) || object.spec.nodeAffinity == oldObject.spec.nodeAffinity))",
                volume = VOLUME_LABEL),
            "message": "Pyo's agent only rebinds a volume to a claim. It never changes what a volume holds.",
        },
        // RoleBindings: the write role, to the agent; the upgrader's, to the upgrader.
        {
            "expression": "request.resource.resource != 'rolebindings' || request.operation == 'DELETE' || (object.roleRef.kind == 'ClusterRole' && object.roleRef.name == 'pyo-agent-write' && object.subjects.all(s, s.kind == 'ServiceAccount' && s.name == 'pyo-agent' && s.namespace == 'pyo-system')) || (variables.ns == 'pyo-system' && object.metadata.name == 'pyo-upgrade' && object.roleRef.kind == 'Role' && object.roleRef.name == 'pyo-upgrade' && object.subjects.all(s, s.kind == 'ServiceAccount' && s.name == 'pyo-upgrade' && s.namespace == 'pyo-system')) || variables.bundleAllowed || variables.ownRoles",
            "message": "Pyo's agent may only bind its own write role to itself.",
        },
        {
            "expression": "request.resource.resource != 'roles' || (variables.ns == 'pyo-system' && variables.reqName == 'pyo-upgrade') || variables.bundleAllowed || variables.ownRoles",
            "message": "Pyo's agent may only write the upgrader's role, and its components' own.",
        },
        // The customer's policy is theirs.
        {
            "expression": "!(request.resource.resource == 'configmaps' && variables.ns == 'pyo-system' && variables.reqName == 'pyo-policy')",
            "message": "pyo-system/pyo-policy belongs to you: Pyo's agent only reads it.",
        },
        // So is what their server's verifier says of its automatic updates.
        {
            "expression": format!("!(request.resource.resource == 'configmaps' && variables.ns == '{NS}' && variables.reqName == '{VERIFIER_CONFIGMAP}')"),
            "message": "pyo-system/pyo-verifier belongs to your server: Pyo's agent only reads it.",
        },
        // Its own Deployment: only updated, and then only its image, image
        // pins, install stamp, priority and tolerations, the last two to
        // exactly this release's.
        {
            "expression": format!("!(request.resource.resource == 'deployments' && variables.ns == '{NS}' && variables.objName == '{AGENT_DEPLOYMENT}') || (request.operation == 'UPDATE' && variables.sub == '' && {})", agent_deployment_kept()),
            "message": "Pyo's agent only changes its own Deployment's image, image pins, install stamp, priority and tolerations, as this release sets them.",
        },
        // No privileged containers, host namespaces or host paths, except
        // Pyo's own components that need them.
        {
            "expression": "!variables.hasPods || variables.systemException || (!(has(variables.spec.hostNetwork) && variables.spec.hostNetwork) && !(has(variables.spec.hostPID) && variables.spec.hostPID) && !(has(variables.spec.hostIPC) && variables.spec.hostIPC) && !(has(variables.spec.volumes) && variables.spec.volumes.exists(v, has(v.hostPath))) && !variables.containers.exists(c, has(c.securityContext) && has(c.securityContext.privileged) && c.securityContext.privileged))",
            "message": "Pyo's agent doesn't run privileged containers or use the host's network, processes or files.",
        },
        // The rest of Pod Security's baseline, for every pod it makes (Pyo's
        // own components too): capabilities only dropped, never added
        // (NET_ADMIN by the outbound servers' pods alone); no
        // unconfined seccomp or AppArmor; no host ports; the default /proc;
        // only safe sysctls.
        {
            "expression": "!variables.hasPods || (\
                variables.containers.all(c, !has(c.securityContext) || ((!has(c.securityContext.capabilities) || !has(c.securityContext.capabilities.add) || size(c.securityContext.capabilities.add) == 0 || (variables.outboundPods && c.securityContext.capabilities.add == ['NET_ADMIN'])) && \
                    (!has(c.securityContext.seccompProfile) || c.securityContext.seccompProfile.type != 'Unconfined') && \
                    (!has(c.securityContext.appArmorProfile) || c.securityContext.appArmorProfile.type != 'Unconfined') && \
                    (!has(c.securityContext.procMount) || c.securityContext.procMount == 'Default'))) && \
                variables.containers.all(c, !has(c.ports) || c.ports.all(p, !has(p.hostPort) || p.hostPort == 0)) && \
                (!has(variables.spec.securityContext) || ((!has(variables.spec.securityContext.seccompProfile) || variables.spec.securityContext.seccompProfile.type != 'Unconfined') && \
                    (!has(variables.spec.securityContext.appArmorProfile) || variables.spec.securityContext.appArmorProfile.type != 'Unconfined') && \
                    (!has(variables.spec.securityContext.sysctls) || variables.spec.securityContext.sysctls.all(x, x.name in variables.safeSysctls)))) && \
                !variables.podAnnotations.exists(k, k.startsWith('container.apparmor.security.beta.kubernetes.io/') && variables.podAnnotations[k] == 'unconfined'))",
            "message": "Pyo's agent doesn't add Linux capabilities, turn off seccomp or AppArmor, use host ports, unmask /proc or set unsafe sysctls.",
        },
        // Pod Security levels: set only by the namespace's owner or loosened
        // by nobody. Pyo's agent may make a namespace stricter, never laxer;
        // and a project's or a team's databases' namespace it creates is
        // baseline at least.
        {
            "expression": "request.resource.resource != 'namespaces' || request.operation == 'DELETE' || variables.sub != '' || \
                (request.operation == 'UPDATE' ? variables.psaRank[?variables.psaNew].orValue(0) >= variables.psaRank[?variables.psaOld].orValue(0) : \
                    (!(variables.reqName.startsWith('pyo-db-') || (has(object.metadata.labels) && object.metadata.labels[?'pyo/project-id'].orValue('') != '')) || variables.psaRank[?variables.psaNew].orValue(0) >= 1))",
            "message": "Pyo's agent doesn't loosen a namespace's Pod Security level, and projects' and databases' namespaces are baseline at least.",
        },
    ]);
    let variables = json!([
        // Fields a request may leave out: cluster-wide objects have no
        // namespace, most requests no subresource.
        { "name": "ns", "expression": "has(request.namespace) ? request.namespace : ''" },
        { "name": "sub", "expression": "has(request.subResource) ? request.subResource : ''" },
        { "name": "reqName", "expression": "has(request.name) ? request.name : ''" },
        { "name": "managed", "expression": "namespaceObject != null && has(namespaceObject.metadata.labels) && namespaceObject.metadata.labels[?'pyo.dev/managed'].orValue('') == 'true'" },
        { "name": "objName", "expression": "variables.reqName != '' ? variables.reqName : (has(object.metadata.name) ? object.metadata.name : '')" },
        // kube-system: join tokens, the GPU device plugin, and CoreDNS's
        // replica count (1 or 2) and disruption budget.
        { "name": "kubeSystemAllowed", "expression": format!("variables.ns == 'kube-system' && (\
            (request.resource.resource == 'deployments' && variables.sub == 'scale' && variables.objName == '{dns}' && request.operation == 'UPDATE' && object.spec.replicas in [1, 2]) || \
            (request.resource.resource == 'poddisruptionbudgets' && variables.sub == '' && variables.objName == '{dns_budget}' && (request.operation == 'DELETE' || object.spec == {dns_budget_spec})) || \
            (request.resource.resource == 'secrets' && variables.objName.startsWith('bootstrap-token-') && (request.operation == 'DELETE' ? (oldObject.type == 'bootstrap.kubernetes.io/token' && has(oldObject.metadata.labels) && oldObject.metadata.labels[?'pyo/join-token'].orValue('') == 'true') : (object.type == 'bootstrap.kubernetes.io/token' && has(object.metadata.labels) && object.metadata.labels[?'pyo/join-token'].orValue('') == 'true'))) || \
            (request.resource.resource == 'daemonsets' && variables.objName == 'nvidia-device-plugin' && request.operation != 'DELETE' && size(object.spec.template.spec.containers) == 1 && object.spec.template.spec.containers[0].image == '{plugin}' && !has(object.spec.template.spec.initContainers) && !has(object.spec.template.spec.containers[0].command) && !has(object.spec.template.spec.containers[0].args)))",
            plugin = system::DEVICE_PLUGIN_IMAGE,
            dns = system::COREDNS,
            dns_budget = system::COREDNS_BUDGET,
            dns_budget_spec = cel_literal(&system::coredns_budget()["spec"])) },
        // A proxied port's policies: a service's own (its labels), on its
        // port route (`<namespace>-<service>-tcp-<port>`).
        { "name": "portPolicy", "expression": "request.operation != 'DELETE' && has(object.metadata.labels) && object.metadata.labels[?'app.kubernetes.io/managed-by'].orValue('') == 'pyo' && object.metadata.labels[?'pyo/service-id'].orValue('') != ''" },
        { "name": "toPortRoute", "expression": "request.operation != 'DELETE' && has(object.spec.targetRefs) && object.spec.targetRefs.all(t, t.group == 'gateway.networking.k8s.io' && t.kind == 'TCPRoute' && !has(t.sectionName))" },
        { "name": "toWebRoute", "expression": "request.operation != 'DELETE' && has(object.spec.targetRefs) && object.spec.targetRefs.all(t, t.group == 'gateway.networking.k8s.io' && t.kind == 'HTTPRoute' && !has(t.sectionName))" },
        // A service's firewall and WAF policies: each on the one route it's
        // named after, so it never reaches another service's routes.
        { "name": "ownRoute", "expression": "request.operation != 'DELETE' && size(object.spec.targetRefs) == 1 && object.spec.targetRefs[0].name == variables.objName" },
        // A service's WAF policy and BackendTrafficPolicy: on the route
        // it's named after and the routes split from it (that name and
        // `-r<8 hex digits>`, pyo-agent's `policy_family`), so a domain
        // that gets a route of its own keeps them.
        { "name": "familyRoutes", "expression": "request.operation != 'DELETE' && size(object.spec.targetRefs) >= 1 && object.spec.targetRefs.all(t, t.name == variables.objName || (t.name.startsWith(variables.objName + '-r') && size(t.name) == size(variables.objName) + 10))" },
        // The gateway's namespace: the fixed objects exactly as this
        // release defines them; a service's routes only to its Backends, by
        // cluster DNS name; certificates only from Pyo's issuers, into
        // pyo-tls-* Secrets, and their requests only deleted; nothing of
        // the proxy's own.
        { "name": "gatewayAllowed", "expression": format!("variables.ns == '{gw}' && (\
            (request.resource.resource == 'envoyproxies' && variables.objName == 'pyo' && request.operation != 'DELETE' && {proxies}.exists(p, {proxy_keys}.all(k, k in object.spec && object.spec[k] == p[k])) && object.spec.all(k, k in {proxy_keys})) || \
            (request.resource.resource == 'clienttrafficpolicies' && (variables.objName in ['pyo-http', 'pyo-https', '{tailnet_gw}'] ? (request.operation != 'DELETE' && ((variables.objName == 'pyo-http' && object.spec in {ctp_http}) || (variables.objName == 'pyo-https' && object.spec in {ctp_https}) || (variables.objName == '{tailnet_gw}' && object.spec in {ctp_tailnet}))) : (request.operation == 'DELETE' || variables.portPolicy && ((\
                object.spec.all(k, k in ['targetRefs', 'connection', 'proxyProtocol']) && object.spec.targetRefs.all(t, t.group == 'gateway.networking.k8s.io' && t.kind == 'Gateway' && t.name.endsWith('-ports') && has(t.sectionName)) && \
                (!has(object.spec.connection) || (object.spec.connection.all(k, k in ['connectionLimit', 'maxAcceptPerSocketEvent']) && (!has(object.spec.connection.maxAcceptPerSocketEvent) || object.spec.connection.maxAcceptPerSocketEvent == 1) && (!has(object.spec.connection.connectionLimit) || (object.spec.connection.connectionLimit.all(k, k == 'value') && object.spec.connection.connectionLimit.value >= 1)))) && \
                (!has(object.spec.proxyProtocol) || object.spec.proxyProtocol == {pp_optional})) || \
                (object.metadata.labels[?'{cdn_label}'].orValue('') in {behind} && object.spec.all(k, k in ['targetRefs', 'clientIPDetection', 'connection', 'headers', 'tls', 'proxyProtocol', 'timeout', 'http3', 'http2', 'path']) && ({cdn_headers}) && \
                    size(object.spec.targetRefs) >= 1 && object.spec.targetRefs.all(t, t.group == 'gateway.networking.k8s.io' && t.kind == 'Gateway' && t.name + (object.metadata.labels[?'{cdn_label}'].orValue('') == '{tunnel_cdn}' ? '-{tunnel_cdn}' : '-cdn') == variables.objName && has(t.sectionName) && t.sectionName.startsWith('h-')) && \
                    {ctp_https}.exists(v, ['connection', 'tls', 'proxyProtocol', 'timeout', 'http3', 'http2', 'path'].all(k, (k in v) == (k in object.spec) && (!(k in v) || v[k] == object.spec[k]))) && \
                    object.spec.clientIPDetection.all(k, k == 'xForwardedFor') && object.spec.clientIPDetection.xForwardedFor.all(k, k == 'trustedCIDRs') && \
                    size(object.spec.clientIPDetection.xForwardedFor.trustedCIDRs) >= 1 && size(object.spec.clientIPDetection.xForwardedFor.trustedCIDRs) <= {max_trusted} && \
                    object.spec.clientIPDetection.xForwardedFor.trustedCIDRs.all(c, c.matches({trusted_v4}) || c.matches({trusted_v6}))))))) || \
            (request.resource.resource == 'securitypolicies' && variables.objName != '{tailnet_gw}' && (request.operation == 'DELETE' || variables.portPolicy && (variables.toPortRoute || variables.toWebRoute) && variables.ownRoute && !variables.objName.startsWith('{tn_route}') && \
                object.spec.all(k, k in ['targetRefs', 'authorization']) && object.spec.authorization.all(k, k in ['defaultAction', 'rules']) && \
                (!has(object.spec.authorization.rules) || object.spec.authorization.rules.all(r, (variables.toWebRoute && (r == {acme_rule} || r == {gate_rule})) || (r.all(k, k in ['name', 'action', 'principal']) && r.principal.all(k, k == 'clientCIDRs' || (k in ['clientIPGeoLocations', 'headers'] && variables.toWebRoute)) && \
                    (!has(r.principal.clientIPGeoLocations) || r.principal.clientIPGeoLocations.all(g, g.all(k, k == 'country'))) && \
                    (!has(r.principal.headers) || (size(r.principal.headers) == 1 && r.principal.headers.all(h, h.all(k, k in ['name', 'values']) && h.name == '{country_header}' && h.values.all(v, v.matches('^[A-Z]{{2}}$')))))))) && \
                (!has(object.spec.authorization.rules) || !object.spec.authorization.rules.exists(r, has(r.principal) && has(r.principal.headers)) || object.spec.authorization.rules[0] == {gate_rule} || \
                    (size(object.spec.authorization.rules) >= 2 && object.spec.authorization.rules[0] == {acme_rule} && object.spec.authorization.rules[1] == {gate_rule})))) || \
            (request.resource.resource == 'backendtrafficpolicies' && (request.operation == 'DELETE' || variables.portPolicy && variables.familyRoutes && \
                ((variables.toPortRoute && object.spec.all(k, k in ['targetRefs', 'proxyProtocol']) && object.spec.proxyProtocol.all(k, k == 'version') && object.spec.proxyProtocol.version in ['V1', 'V2']) || \
                 (variables.toWebRoute && object.spec.all(k, k in ['targetRefs', 'rateLimit', 'responseOverride', 'compressor', 'timeout', 'loadBalancer']) && (has(object.spec.rateLimit) || has(object.spec.responseOverride)) && \
                    (!has(object.spec.responseOverride) || object.spec.responseOverride == {fw_override}) && \
                    (!has(object.spec.compressor) || object.spec.compressor == {compressors}) && \
                    (!has(object.spec.loadBalancer) || object.spec.loadBalancer == {by_visitor}) && \
                    (!has(object.spec.timeout) || (object.spec.timeout.all(k, k == 'http') && object.spec.timeout.http.all(k, k == 'streamIdleTimeout') && object.spec.timeout.http.streamIdleTimeout.matches('^[0-9]{{2,5}}s$') && \
                        duration(object.spec.timeout.http.streamIdleTimeout) >= duration('{idle_min}s') && duration(object.spec.timeout.http.streamIdleTimeout) <= duration('{idle_max}s'))) && \
                    (!has(object.spec.rateLimit) || object.spec.rateLimit == {fw_idle_rate} || (object.spec.rateLimit.all(k, k in ['type', 'local']) && object.spec.rateLimit.type == 'Local' && \
                    object.spec.rateLimit.local.all(k, k == 'rules') && size(object.spec.rateLimit.local.rules) >= 1 && size(object.spec.rateLimit.local.rules) <= 16 && object.spec.rateLimit.local.rules.all(r, r.all(k, k in ['clientSelectors', 'limit']) && \
                    size(r.clientSelectors) == 1 && r.clientSelectors.all(c, c.all(k, k == 'sourceCIDR') && c.sourceCIDR.all(k, k in ['type', 'value', 'invert']) && c.sourceCIDR.type == 'Distinct' && c.sourceCIDR.value.matches('^[0-9a-fA-F:.]+/[0-9]{{1,3}}$')) && \
                    r.limit.all(k, k in ['requests', 'unit']) && r.limit.unit in ['Second', 'Minute'] && r.limit.requests >= 1))))))) || \
            (request.resource.resource == 'envoyextensionpolicies' && (request.operation == 'DELETE' || variables.portPolicy && variables.toWebRoute && variables.familyRoutes && \
                has(object.metadata.annotations) && object.metadata.annotations[?'{waf_annotation}'].orValue('') != '' && \
                object.spec.all(k, k in ['targetRefs', 'extProc']) && size(object.spec.extProc) == 1 && object.spec.extProc[0].all(k, k in {waf_keys}) && \
                size(object.spec.extProc[0].backendRefs) == 1 && object.spec.extProc[0].backendRefs.all(b, b.name == '{waf}' && b.kind == 'Backend' && b.group == 'gateway.envoyproxy.io' && (!has(b.namespace) || b.namespace == '{gw}') && !has(b.port)) && \
                {waf_pinned}.all(k, k in object.spec.extProc[0] && object.spec.extProc[0][k] == ((has(object.metadata.annotations) && object.metadata.annotations[?'{waf_annotation}'].orValue('').contains({waf_mark})) ? {waf_block}[k] : {waf_pass}[k])))) || \
            (request.resource.resource == 'networkpolicies' && variables.objName == '{fw_policy}' && (request.operation == 'DELETE' || \
                (object.spec.all(k, k in ['podSelector', 'policyTypes', 'ingress']) && object.spec.podSelector == {proxy_pods} && object.spec.policyTypes == ['Ingress']))) || \
            (request.resource.resource == 'gateways' && variables.objName == '{tailnet_gw}' && (request.operation == 'DELETE' || object.spec == {tailnet_spec} || \
                (object.spec.all(k, k in ['gatewayClassName', 'listeners']) && object.spec.gatewayClassName == 'pyo' && size(object.spec.listeners) == 2 && object.spec.listeners[0] == {tailnet_spec}.listeners[0] && \
                    object.spec.listeners[1].all(k, k in ['name', 'port', 'protocol', 'tls', 'allowedRoutes']) && object.spec.listeners[1].name == '{tn_https}' && object.spec.listeners[1].port == {tn_https_port} && object.spec.listeners[1].protocol == 'HTTPS' && \
                    object.spec.listeners[1].allowedRoutes == {same_ns} && object.spec.listeners[1].tls.all(k, k in ['mode', 'certificateRefs']) && object.spec.listeners[1].tls.mode == 'Terminate' && \
                    size(object.spec.listeners[1].tls.certificateRefs) >= 1 && size(object.spec.listeners[1].tls.certificateRefs) <= 512 && \
                    object.spec.listeners[1].tls.certificateRefs.all(c, c.all(k, k in ['group', 'kind', 'name']) && c.group == '' && c.kind == 'Secret' && c.name.startsWith('{tn_tls}'))))) || \
            (request.resource.resource == 'securitypolicies' && variables.objName == '{tailnet_gw}' && (request.operation == 'DELETE' || object.spec == {tailnet_policy} || \
                (has(object.spec.authorization) && has(object.spec.authorization.rules) && size(object.spec.authorization.rules) == 2 && object.spec == {tailnet_policy_servers} && \
                    size({servers}) >= 1 && size({servers}) <= 512 && {servers}.all(c, c.matches({server_v4}) || c.matches({server_v6}))))) || \
            {tailnet_routes} || \
            {anchor_pinned} || \
            (request.resource.resource == 'backends' && variables.objName == '{public_dash}' && (request.operation == 'DELETE' || object.spec == {public_dash_backend})) || \
            (request.resource.resource == 'services' && variables.objName == '{tw_svc}' && variables.sub == '' && (request.operation == 'DELETE' || (object.spec.all(k, k in {tw_keys}) && \
                object.spec.type == 'ClusterIP' && object.spec.externalTrafficPolicy == 'Local' && object.spec.selector == {tw_selector} && object.spec.ports == {tw_ports} && \
                size(object.spec.externalIPs) >= 1 && size(object.spec.externalIPs) <= 512 && object.spec.externalIPs.all(ip, ip.matches({tw_v4}) || ip.matches({tw_v6}))))) || \
            (request.resource.resource == 'services' && variables.objName == '{vip_svc}' && variables.sub == '' && (request.operation == 'DELETE' || (object.spec.all(k, k in {tw_keys}) && \
                object.spec.type == 'ClusterIP' && object.spec.externalTrafficPolicy == 'Local' && object.spec.selector == {tw_selector} && object.spec.ports == {vip_ports} && \
                size(object.spec.externalIPs) >= 1 && size(object.spec.externalIPs) <= 1024 && object.spec.externalIPs.all(ip, ip.matches({tw_v4}) || ip.matches({tw_v6}))))) || \
            (request.resource.resource == 'services' && variables.objName == '{origin_svc}' && variables.sub == '' && (request.operation == 'DELETE' || (object.spec.all(k, k in {origin_keys}) && \
                object.spec.type == 'ClusterIP' && object.spec.selector == {tw_selector} && object.spec.ports == {origin_ports}))) || \
            (request.resource.resource == 'services' && variables.objName == '{pp_svc}' && variables.sub == '' && (request.operation == 'DELETE' || (object.spec.all(k, k in {pp_keys}) && \
                object.spec.type == 'LoadBalancer' && object.spec.externalTrafficPolicy == 'Local' && object.spec.selector == {tw_selector} && size(object.spec.ports) >= 1 && size(object.spec.ports) <= 256 && \
                object.spec.ports.all(p, p.all(k, k in ['name', 'port', 'targetPort', 'protocol', 'nodePort']) && \
                    ((p.protocol == 'UDP' && !(p.port in {udp_reserved})) || (p.protocol == 'TCP' && !(p.port in {tcp_reserved}) && !(p.port >= 19000 && p.port <= 19003))) && \
                    p.targetPort == (p.port < 1024 ? p.port + 10000 : p.port))))) || \
            (request.resource.resource == 'services' && variables.objName == '{nat_svc}' && variables.sub == '' && (request.operation == 'DELETE' || (object.spec.all(k, k in {tw_keys}) && \
                object.spec.type == 'ClusterIP' && object.spec.externalTrafficPolicy == 'Local' && object.spec.selector == {tw_selector} && object.spec.ports == {tw_ports} && \
                size(object.spec.externalIPs) >= 1 && size(object.spec.externalIPs) <= 64 && object.spec.externalIPs.all(ip, ip.matches({nat_v4}) && !ip.matches({nat_private}))))) || \
            (request.resource.resource == 'services' && variables.objName == '{visitor_svc}' && variables.sub == '' && (request.operation == 'DELETE' || (object.spec.all(k, k in {tw_keys}) && \
                object.spec.type == 'ClusterIP' && object.spec.externalTrafficPolicy == 'Local' && object.spec.selector == {tw_selector} && size(object.spec.ports) >= 1 && size(object.spec.ports) <= {visitor_ports} && \
                object.spec.ports.all(p, p.all(k, k in ['name', 'port', 'targetPort', 'protocol']) && \
                    ((p.protocol == 'UDP' && !(p.port in {udp_reserved})) || (p.protocol == 'TCP' && (p.port in [80, 443] || (!(p.port in {tcp_reserved}) && !(p.port >= 19000 && p.port <= 19003))))) && \
                    p.targetPort == (p.port < 1024 ? p.port + 10000 : p.port)) && \
                size(object.spec.externalIPs) >= 1 && size(object.spec.externalIPs) <= {visitor_ips} && object.spec.externalIPs.all(ip, ip.matches({nat_v4}) && !ip.matches({not_visitor}))))) || \
            (request.resource.resource == 'configmaps' && variables.objName == '{tn_wanted}' && (request.operation == 'DELETE' || (has(object.data) && object.data.all(k, k == '{tn_wanted_key}')))) || \
            (request.resource.resource == 'gateways' && variables.objName != '{tailnet_gw}' && (request.operation == 'DELETE' ? variables.objName != '{http_gw}' : (variables.objName == '{http_gw}' ? object.spec == {http_spec} : \
                (object.metadata.labels[?'{label}'].orValue('') == 'https' && object.spec.gatewayClassName == 'pyo' && object.spec.listeners.all(l, l.port == 443 && l.protocol == 'HTTPS' && has(l.hostname) && !l.hostname.lowerAscii().endsWith('{tn_suffix}') && l.tls.mode == 'Terminate' && l.tls.certificateRefs.all(c, c.name.startsWith('{tls}') && (!has(c.namespace) || c.namespace == '{gw}') && c.kind == 'Secret') && has(l.allowedRoutes) && l.allowedRoutes.namespaces.from == 'Same')) || \
                (object.metadata.labels[?'{label}'].orValue('') == '{ports_label}' && variables.objName.endsWith('-ports') && object.spec.gatewayClassName == 'pyo' && object.spec.listeners.all(l, l.all(k, k in ['name', 'port', 'protocol', 'allowedRoutes']) && \
                    ((l.protocol == 'UDP' && !(l.port in {udp_reserved})) || (l.protocol == 'TCP' && !(l.port in {tcp_reserved}) && !(l.port >= 19000 && l.port <= 19003))) && l.allowedRoutes == {same_ns}))))) || \
            (request.resource.resource == 'httproutes' && !(variables.objName in {tailnet_names}) && (request.operation == 'DELETE' || (object.spec.parentRefs.all(p, (!has(p.namespace) || p.namespace == '{gw}') && \
                (p.name == '{tailnet_gw}' ? (variables.objName.startsWith('{tn_route}') && has(p.sectionName) && p.sectionName == '{tn_https}' && has(object.spec.hostnames) && size(object.spec.hostnames) >= 1 && object.spec.hostnames.all(h, h.lowerAscii().endsWith('{tn_suffix}'))) : \
                 (!variables.objName.startsWith('{tn_route}') && (!has(object.spec.hostnames) || object.spec.hostnames.all(h, !h.lowerAscii().endsWith('{tn_suffix}')))))) && object.spec.rules.all(r, (!has(r.backendRefs) || r.backendRefs.all(b, b.kind == 'Backend' && b.group == 'gateway.envoyproxy.io' && (!has(b.namespace) || b.namespace == '{gw}'))) && (!has(r.filters) || r.filters.all(f, (f.type == 'RequestRedirect' && f.requestRedirect.scheme == 'https') || (f.type == 'ExtensionRef' && f.extensionRef == {not_found_ref}) || (f.type == 'RequestHeaderModifier' && f.requestHeaderModifier.all(k, k == 'set') && size(f.requestHeaderModifier.set) >= 1 && size(f.requestHeaderModifier.set) <= 2 && f.requestHeaderModifier.set.all(h, h.name == '{static_header}' || (h.name == '{forwarded_for}' && h.value == '{forwarded_for_visitor}'))))))))) || \
            (request.resource.resource in ['tcproutes', 'udproutes'] && (request.operation == 'DELETE' || (object.spec.all(k, k in ['parentRefs', 'rules']) && object.spec.parentRefs.all(p, (!has(p.namespace) || p.namespace == '{gw}') && p.name.endsWith('-ports')) && size(object.spec.rules) == 1 && \
                object.spec.rules.all(r, r.all(k, k == 'backendRefs') && r.backendRefs.all(b, b.kind == 'Backend' && b.group == 'gateway.envoyproxy.io' && (!has(b.namespace) || b.namespace == '{gw}')))))) || \
            (request.resource.resource == 'backends' && variables.objName == '{waf}' && (request.operation == 'DELETE' || object.spec == {waf_backend})) || \
            (request.resource.resource == 'backends' && !(variables.objName in {tailnet_names}) && variables.objName != '{waf}' && (request.operation == 'DELETE' || object.spec.endpoints.all(e, has(e.fqdn) && e.fqdn.hostname.endsWith('.svc.cluster.local') && size(e.fqdn.hostname.split('.')) == 5 && !(e.fqdn.hostname.split('.')[1] in {system_ns})))) || \
            (request.resource.resource == 'certificates' && variables.objName.startsWith('{tls}') && (request.operation == 'DELETE' || (object.spec.secretName == variables.objName && object.spec.issuerRef.kind == 'ClusterIssuer' && object.spec.issuerRef.name in ['pyo-letsencrypt', 'pyo-selfsigned']))) || \
            (request.resource.resource == 'certificaterequests' && variables.objName.startsWith('{tls}') && request.operation == 'DELETE') || \
            (request.resource.resource == 'secrets' && variables.objName.startsWith('{tls}') && (request.operation == 'DELETE' || object.type == 'kubernetes.io/tls')) || \
            (request.resource.resource == 'configmaps' && variables.objName == '{pull}' && (request.operation == 'DELETE' || (has(object.data) && object.data.all(k, k == 'ca.crt')))))",
            gw = system::GATEWAY_NS,
            http_gw = system::HTTP_GATEWAY,
            // Pyo's own HTTPS listeners on the tailnet (system.rs): these
            // exact objects only, nothing else may attach to their Gateway.
            tailnet_gw = system::TAILNET_GATEWAY,
            tailnet_spec = cel_literal(&system::tailnet_gateway_spec(&[])),
            tailnet_policy = cel_literal(&system::tailnet_policy_spec(&[])),
            // With the servers' own rule: the spec as written, its addresses
            // only the servers' first /31s (/127s) (system.rs
            // `tailnet_server_cidrs`).
            tailnet_policy_servers = cel_literal(&system::tailnet_policy_spec(&["SERVERS".into()])).replace("dyn([dyn('SERVERS')])", &format!("dyn({TAILNET_SERVERS})")),
            servers = TAILNET_SERVERS,
            server_v4 = cel_literal(&json!(system::TAILNET_SERVER_CIDR_V4)),
            server_v6 = cel_literal(&json!(system::TAILNET_SERVER_CIDR_V6)),
            tailnet_names = cel_literal(&json!(system::TAILNET_NAMES)),
            tailnet_routes = system::TAILNET_OWN_ROUTES.iter().map(|(name, host, port)| format!(
                "(request.resource.resource == 'backends' && variables.objName == '{name}' && (request.operation == 'DELETE' || object.spec == {spec})) || \
                 (request.resource.resource == 'httproutes' && variables.objName == '{name}' && (request.operation == 'DELETE' || (has(object.spec.hostnames) && size(object.spec.hostnames) == 1 && object.spec.hostnames.all(h, h.matches({host_re})) && \
                    size(object.spec.parentRefs) == 1 && object.spec.parentRefs[0].name == '{gw}' && object.spec.parentRefs[0].sectionName == '{section}' && (!has(object.spec.parentRefs[0].namespace) || object.spec.parentRefs[0].namespace == '{ns}') && \
                    size(object.spec.rules) == 1 && object.spec.rules.all(r, !has(r.filters) && size(r.backendRefs) == 1 && r.backendRefs.all(b, b.kind == 'Backend' && b.group == 'gateway.envoyproxy.io' && b.name == '{name}' && (!has(b.namespace) || b.namespace == '{ns}'))))))",
                spec = cel_literal(&system::tailnet_backend_spec(host, *port)),
                host_re = cel_literal(&json!(system::TAILNET_HOST_RE)),
                gw = system::TAILNET_GATEWAY, section = system::TAILNET_HTTPS_SECTION, ns = system::GATEWAY_NS)).chain([format!(
                "(request.resource.resource == 'httproutes' && variables.objName == '{name}' && (request.operation == 'DELETE' || (!has(object.spec.hostnames) && \
                    size(object.spec.parentRefs) == 1 && object.spec.parentRefs[0].name == '{gw}' && object.spec.parentRefs[0].sectionName == '{section}' && (!has(object.spec.parentRefs[0].namespace) || object.spec.parentRefs[0].namespace == '{ns}') && \
                    size(object.spec.rules) == 1 && object.spec.rules.all(r, (!has(r.backendRefs) || size(r.backendRefs) == 0) && size(r.filters) == 1 && r.filters.all(f, f.type == 'RequestRedirect' && f.requestRedirect.scheme == 'https')))))",
                name = system::TAILNET_REDIRECT, gw = system::TAILNET_GATEWAY, section = system::TAILNET_HTTP_SECTION, ns = system::GATEWAY_NS)]).collect::<Vec<_>>().join(" || "),
            // The public dashboard's Backend (system.rs): Pyo's own, pinned.
            public_dash = system::PUBLIC_DASHBOARD,
            public_dash_backend = cel_literal(&system::fqdn_backend_spec(system::TAILNET_DASHBOARD.1, system::TAILNET_DASHBOARD.2)),
            tn_route = system::TAILNET_ROUTE_PREFIX,
            tn_https = system::TAILNET_HTTPS_SECTION,
            tn_https_port = system::TAILNET_HTTPS_PORT,
            tn_tls = system::TAILNET_TLS_PREFIX,
            tn_suffix = system::TAILNET_SUFFIX,
            tn_wanted = system::TAILNET_WANTED,
            tn_wanted_key = system::TAILNET_WANTED_KEY,
            vip_svc = system::TAILNET_VIP_SERVICE,
            vip_ports = cel_literal(&system::tailnet_vip_ports()),
            // Websites on the servers' Tailscale addresses (system.rs): this
            // Service only, onto the proxies, the websites' ports, and
            // Tailscale's addresses alone.
            tw_svc = system::TAILNET_WEB_SERVICE,
            tw_keys = cel_literal(&json!(["type", "externalIPs", "externalTrafficPolicy", "selector", "ports"].iter().chain(system::TAILNET_WEB_DEFAULTED.iter()).collect::<Vec<_>>())),
            tw_selector = cel_literal(&system::proxy_pods()["matchLabels"]),
            tw_ports = cel_literal(&system::tailnet_web_ports()),
            tw_v4 = cel_literal(&json!(system::TAILNET_IPV4_RE)),
            tw_v6 = cel_literal(&json!(system::TAILNET_IPV6_RE)),
            // The cluster's own requests to the public IPs behind the cloud's
            // NAT (system.rs): this Service only, onto the proxies, the
            // websites' ports, and public IPv4 addresses alone.
            nat_svc = system::PUBLIC_NAT_SERVICE,
            // The servers' own addresses (system.rs): this Service only,
            // onto the proxies, the websites' ports and public TCP and UDP
            // ports, never the servers' own. Private addresses too: a
            // server behind a router or a cloud's NAT has no other.
            visitor_svc = system::VISITOR_SERVICE,
            visitor_ips = system::VISITOR_MAX_IPS,
            visitor_ports = system::VISITOR_MAX_PORTS,
            not_visitor = cel_literal(&json!(system::NOT_VISITOR_IPV4_RE)),
            // Cloudflare Tunnel (system.rs): the connector's way in, onto the
            // proxies' HTTPS only, and public TCP and UDP ports in tunnel
            // mode, onto the proxies, never the websites' or the servers'
            // own ports.
            origin_svc = system::TUNNEL_ORIGIN_SERVICE,
            origin_keys = cel_literal(&json!(["type", "selector", "ports"].iter().chain(system::TAILNET_WEB_DEFAULTED.iter()).collect::<Vec<_>>())),
            origin_ports = cel_literal(&system::tunnel_origin_ports()),
            pp_svc = system::PUBLIC_PORTS_SERVICE,
            pp_keys = cel_literal(&json!(["type", "externalTrafficPolicy", "selector", "ports"].iter().chain(system::TAILNET_WEB_DEFAULTED.iter()).chain(system::LOAD_BALANCER_DEFAULTED.iter()).collect::<Vec<_>>())),
            tunnel_cdn = system::TUNNEL_CDN,
            nat_v4 = cel_literal(&json!(system::IPV4_RE)),
            nat_private = cel_literal(&json!(system::NOT_PUBLIC_IPV4_RE)),
            label = system::GATEWAY_LABEL,
            tls = system::TLS_SECRET_PREFIX,
            pull = system::ORIGIN_PULL_SECRET,
            // Published on the servers or not (the cluster's public traffic).
            proxies = cel_literal(&json!([system::envoy_proxy(geoip_image, true)["spec"], system::envoy_proxy(geoip_image, false)["spec"]])),
            proxy_keys = cel_literal(&json!(system::envoy_proxy(geoip_image, true)["spec"].as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default())),
            ctp_http = cel_literal(&json!(system::client_policy_variants(false))),
            ctp_https = cel_literal(&json!(system::client_policy_variants(true))),
            // The tailnet listeners' (system.rs): exactly this.
            ctp_tailnet = cel_literal(&json!([system::tailnet_client_policy_for(false), system::tailnet_client_policy_for(true)])),
            // Compression on website routes: the one list (system.rs
            // `compressors`), and an idle timeout of 1 minute to 24 hours.
            compressors = cel_literal(&system::compressors()),
            by_visitor = cel_literal(&system::by_visitor()),
            idle_min = system::MIN_IDLE_TIMEOUT_SECS,
            idle_max = system::MAX_IDLE_TIMEOUT_SECS,
            not_found_ref = cel_literal(&system::not_found_ref()),
            // The fixed objects of the Gateway section: the 404 filter the
            // anchor routes answer with, the tailnet Gateway's anchor route
            // and its policy, and the idle rate limit on Pyo's own tailnet
            // routes (system.rs). Exactly these.
            anchor_pinned = anchor_pinned(),
            // A service's HTTPS behind a CDN (system.rs
            // `cdn_client_policy_spec`): on its own Gateway's listeners,
            // as every website's HTTPS is otherwise, trusting X-Forwarded-For
            // only from a bounded list of narrow ranges (the CDN's, which
            // change, so they can't be pinned here). Never a hop count or a
            // custom header, which anyone could set.
            cdn_label = system::CDN_LABEL,
            // The headers it removes: all that name a visitor but the CDN's
            // own (system.rs `visitor_headers`), pinned per CDN.
            cdn_headers = crate::firewall::BEHIND.iter().chain([&system::TUNNEL_CDN]).map(|cdn| format!(
                "(object.metadata.labels[?'{label}'].orValue('') == '{cdn}' && has(object.spec.headers) && object.spec.headers == {headers})",
                label = system::CDN_LABEL,
                headers = cel_literal(&system::visitor_headers(system::cdn_own_headers(cdn))))).collect::<Vec<_>>().join(" || "),
            // A website's two fixed rules: Let's Encrypt's challenges, and
            // behind a CDN its connections only (firewall.rs).
            acme_rule = cel_literal(&crate::firewall::acme_rule()),
            gate_rule = cel_literal(&crate::firewall::behind_gate_rule()),
            // Behind Cloudflare and through the tunnel, a country is
            // Cloudflare's header (firewall.rs `COUNTRY_HEADER`): only
            // that header, country codes, and only after the gate.
            country_header = crate::firewall::COUNTRY_HEADER,
            // The CDNs a website can be behind, and the tunnel's connectors.
            behind = cel_literal(&json!(crate::firewall::BEHIND.iter().chain([&system::TUNNEL_CDN]).collect::<Vec<_>>())),
            max_trusted = system::MAX_TRUSTED_CIDRS,
            trusted_v4 = cel_literal(&json!(system::TRUSTED_V4_RE)),
            trusted_v6 = cel_literal(&json!(system::TRUSTED_V6_RE)),
            ports_label = system::L4_GATEWAY,
            pp_optional = cel_literal(&json!({ "optional": true })),
            fw_policy = system::FIREWALL_POLICY,
            fw_override = cel_literal(&system::firewall_response_override()),
            // A website route's rate limit while it has none (firewall.rs).
            fw_idle_rate = cel_literal(&crate::firewall::idle_rate_limit()),
            waf = system::WAF_NAME,
            waf_backend = cel_literal(&system::waf_backend_spec()),
            waf_keys = cel_literal(&json!(system::waf_ext_proc(true).as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default())),
            // The rest of the WAF's call exactly, failing closed (and
            // waiting longer) for a block-mode service, open for any other:
            // as the mode its annotation gives the WAF says.
            waf_pinned = cel_literal(&json!(waf_pinned_for(true).keys().cloned().collect::<Vec<_>>())),
            waf_block = cel_literal(&Value::Object(waf_pinned_for(true))),
            waf_pass = cel_literal(&Value::Object(waf_pinned_for(false))),
            waf_annotation = system::WAF_ANNOTATION,
            waf_mark = cel_literal(&json!(system::WAF_BLOCK_MARK)),
            proxy_pods = cel_literal(&system::proxy_pods()),
            udp_reserved = format!("{:?}", crate::SERVER_UDP_PORTS),
            tcp_reserved = format!("{:?}", [&[80, 443, 10080, 10443][..], &crate::SERVER_TCP_PORTS[..], &system::TAILNET_PORTS[..]].concat()),
            same_ns = cel_literal(&json!({ "namespaces": { "from": "Same" } })),
            // A static site's routes: the site and folder for pyo-static.
            static_header = system::STATIC_HEADER,
            // A tunnel route's X-Forwarded-For: only ever the proxy's own
            // address for the visitor (system.rs `forwarded_for_visitor`).
            forwarded_for = system::FORWARDED_FOR_HEADER,
            forwarded_for_visitor = system::FORWARDED_FOR_VISITOR,
            system_ns = cel_literal(&json!(["kube-system", "kube-public", "kube-node-lease", "default", "pyo-system", system::GATEWAY_NS, "cert-manager"])),
            http_spec = cel_literal(&system::http_gateway_spec())) },
        // Cluster-wide objects it writes, with exactly Pyo's content.
        { "name": "clusterWideAllowed", "expression": format!("variables.ns != '' || !(request.resource.resource in ['clusterissuers', 'runtimeclasses', 'gatewayclasses']) || request.operation == 'DELETE' || \
            (request.resource.resource == 'clusterissuers' && ({issuers})) || \
            (request.resource.resource == 'gatewayclasses' && variables.objName == 'pyo' && object.spec == {class}) || \
            (request.resource.resource == 'runtimeclasses' && variables.objName == 'nvidia' && object.handler == 'nvidia' && object.scheduling == {scheduling} && !has(object.overhead))",
            issuers = system::cluster_issuers().iter().map(|(n, spec)| format!("(variables.objName == '{n}' && object.spec == {})", cel_literal(spec))).collect::<Vec<_>>().join(" || "),
            class = cel_literal(&system::gateway_class()["spec"]),
            scheduling = cel_literal(&system::gpu_runtime_scheduling())) },
        // Its own roles and bindings, updated by a refresh: only with the
        // self-update role (never on an install without it).
        { "name": "ownRoles", "expression": if self_update { own_roles_cel() } else { "false".to_owned() } },
        // Draining a server: evicting or deleting its pods, wherever they are.
        { "name": "drain", "expression": "(request.resource.resource == 'pods' && variables.sub == 'eviction') || (request.resource.resource == 'pods' && variables.sub == '' && request.operation == 'DELETE')" },
        { "name": "hasPods", "expression": "request.operation != 'DELETE' && variables.sub == '' && object.kind in ['Pod', 'Deployment', 'StatefulSet', 'DaemonSet', 'ReplicaSet', 'Job', 'CronJob']" },
        { "name": "spec", "expression": format!("variables.hasPods ? ({pod_spec}) : {{}}") },
        { "name": "containers", "expression": "variables.hasPods ? (has(variables.spec.initContainers) ? variables.spec.initContainers : []) + variables.spec.containers : []" },
        // The pod template's annotations (AppArmor's old way).
        { "name": "podAnnotations", "expression": "!variables.hasPods ? {} : object.kind == 'Pod' ? (has(object.metadata.annotations) ? object.metadata.annotations : {}) : object.kind == 'CronJob' ? (has(object.spec.jobTemplate.spec.template.metadata) && has(object.spec.jobTemplate.spec.template.metadata.annotations) ? object.spec.jobTemplate.spec.template.metadata.annotations : {}) : (has(object.spec.template.metadata) && has(object.spec.template.metadata.annotations) ? object.spec.template.metadata.annotations : {})" },
        { "name": "safeSysctls", "expression": cel_literal(&json!(SAFE_SYSCTLS)) },
        // A namespace's Pod Security level before and after, and their order.
        { "name": "psaNew", "expression": format!("request.resource.resource == 'namespaces' && request.operation != 'DELETE' && has(object.metadata.labels) ? object.metadata.labels[?'{PSA_ENFORCE}'].orValue('') : ''") },
        { "name": "psaOld", "expression": format!("request.resource.resource == 'namespaces' && request.operation == 'UPDATE' && has(oldObject.metadata.labels) ? oldObject.metadata.labels[?'{PSA_ENFORCE}'].orValue('') : ''") },
        { "name": "psaRank", "expression": "{'baseline': 1, 'restricted': 2}" },
        // System bundles: one of a bundle's objects, as written; and their pods.
        { "name": "bundleAllowed", "expression": bundles::allowed_cel(&bundles) },
        { "name": "bundlePods", "expression": bundles::pods_cel(&bundles) },
        // The outbound servers' pods (outbound.rs): the one DaemonSet, and
        // exactly as its bundle has it.
        { "name": "outboundPods", "expression": format!("variables.hasPods && object.kind == 'DaemonSet' && variables.ns == '{ns}' && variables.objName == '{name}' && variables.bundleAllowed", ns = crate::outbound::NS, name = crate::outbound::NAME) },
        // Pyo's own: BuildKit (privileged, its cache on the host), Vector
        // (the host's logs and figures, read only), the address check (the
        // host's network), the GPU device plugin (the kubelet's socket) and
        // the outbound servers' pods (the host's network).
        { "name": "systemException", "expression": "variables.hasPods && (variables.outboundPods || \
            (variables.ns == 'pyo-system' && object.kind == 'Deployment' && variables.objName.startsWith('pyo-builder-') && (!has(variables.spec.volumes) || variables.spec.volumes.all(v, !has(v.hostPath) || v.hostPath.path.startsWith('/var/lib/pyo-builder-'))) && variables.containers.all(c, c.name == 'buildkitd' || !has(c.securityContext) || !has(c.securityContext.privileged) || !c.securityContext.privileged) && !has(variables.spec.hostNetwork) && !has(variables.spec.hostPID)) || \
            (variables.ns == 'pyo-system' && object.kind == 'DaemonSet' && variables.objName == 'pyo-vector' && (!has(variables.spec.volumes) || variables.spec.volumes.all(v, !has(v.hostPath) || v.hostPath.path in ['/var/lib/pyo-vector', '/var/log', '/proc', '/sys'])) && variables.containers.all(c, !has(c.securityContext) || !has(c.securityContext.privileged) || !c.securityContext.privileged) && variables.containers.all(c, !has(c.volumeMounts) || c.volumeMounts.all(m, !(m.name in ['var-log', 'host-proc', 'host-sys']) || (has(m.readOnly) && m.readOnly))) && !has(variables.spec.hostNetwork)) || \
            (variables.ns == 'pyo-system' && object.kind == 'DaemonSet' && variables.objName == 'pyo-tailnet' && has(variables.spec.volumes) && variables.spec.volumes.all(v, !has(v.hostPath) || (v.name == 'tailscale' && v.hostPath.path == '/var/run/tailscale')) && variables.containers.all(c, (!has(c.securityContext) || !has(c.securityContext.privileged) || !c.securityContext.privileged) && (!has(c.volumeMounts) || c.volumeMounts.all(m, m.name != 'tailscale' || (has(m.readOnly) && m.readOnly)))) && !has(variables.spec.hostNetwork) && !has(variables.spec.hostPID) && !has(variables.spec.hostIPC)) || \
            (variables.ns == 'pyo-system' && object.kind == 'Pod' && variables.objName.startsWith('pyo-locate-') && (!has(variables.spec.volumes) || variables.spec.volumes.all(v, !has(v.hostPath))) && variables.containers.all(c, !has(c.securityContext) || !has(c.securityContext.privileged) || !c.securityContext.privileged) && !has(variables.spec.hostPID)) || \
            (variables.ns == 'kube-system' && object.kind == 'DaemonSet' && variables.objName == 'nvidia-device-plugin' && (!has(variables.spec.volumes) || variables.spec.volumes.all(v, !has(v.hostPath) || v.hostPath.path == '/var/lib/kubelet/device-plugins')) && variables.containers.all(c, !has(c.securityContext) || !has(c.securityContext.privileged) || !c.securityContext.privileged) && !has(variables.spec.hostNetwork)))" },
    ]);
    vec![
        json!({
            "apiVersion": "admissionregistration.k8s.io/v1", "kind": "ValidatingAdmissionPolicy",
            "metadata": { "name": ADMISSION_POLICY, "labels": labels() },
            "spec": {
                "failurePolicy": "Fail",
                "matchConstraints": { "resourceRules": [{ "apiGroups": ["*"], "apiVersions": ["*"], "operations": ["CREATE", "UPDATE", "DELETE"], "resources": ["*/*"] }] },
                "matchConditions": [{ "name": "pyo-agent", "expression": format!("request.userInfo.username in ['{AGENT_USER}', '{TAILNET_USER}']") }],
                "variables": variables,
                "validations": validations,
            },
        }),
        json!({
            "apiVersion": "admissionregistration.k8s.io/v1", "kind": "ValidatingAdmissionPolicyBinding",
            "metadata": { "name": ADMISSION_POLICY, "labels": labels() },
            "spec": { "policyName": ADMISSION_POLICY, "validationActions": ["Deny"] },
        }),
    ]
}

// ── The install, and refreshing it ─────────────────────────────────────────
//
// What `/install/agent.yaml` sets up that bounds the agent: its roles
// (`objects`), its admission policy (`admission`, which pins the system
// images) and the image pins in its Deployment's env. Their hash is stamped
// on the admission policy and on the Deployment ([`INSTALL_ANNOTATION`]);
// the agent reports it, so Pyo knows when a cluster's install is older than
// its own.
//
// With the optional [`SELF_UPDATE_ROLE`] bound, the agent brings its roles,
// the admission policy, its image pins and its pods' priority and
// tolerations up to date itself (`RefreshInstall`). It updates the roles
// and bindings an install already has, by name. It never makes one: a
// release that adds a role object, or changes a chart installed with the
// agent, still needs the cluster's connect command. Without the role, the
// connect command does all of it.
//
// A refresh that can't bring every role still brings the rest: the policy
// (which only narrows what the roles allow) and the image pins. Its stamp
// then names what was left ([`stamp`]), the agent reports those
// (`AgentScope::roles_older`), and Pyo holds back only what needs them
// until the connect command runs.
//
// What that role means: its holder can write any rule into the agent's own
// roles, so whoever controls Pyo can reach cluster-admin on the cluster.
// That was already so with this role before it could write roles: the
// agent takes any admission policy that fails closed (pyo-agent's
// install.rs `check` can't pin a later release's rules), and without the
// policy's limits its roles make privileged pods in pyo-system and write
// any rule into the bundles' ClusterRoles (bundles.rs `cluster_rules`).
// A hosted Pyo installs without this role, and a cluster's owner takes it away
// by deleting the `pyo-agent-self-update` ClusterRoleBinding.

/// On the admission policy and the agent's Deployment: the hash of the
/// install they're from.
pub const INSTALL_ANNOTATION: &str = "pyo.dev/install";
/// Optional: the agent may rewrite its own admission policy and update its
/// own roles and bindings. Deleting its binding takes that away.
pub const SELF_UPDATE_ROLE: &str = "pyo-agent-self-update";
/// How a refresh's failure starts when the agent's roles aren't Pyo's, as
/// 0.5.5's agent says it (it never writes them, and stops there): only
/// the cluster's connect command changes them, so Pyo doesn't send that
/// agent the refresh again.
pub const ROLES_OLDER: &str = "this agent's roles are older than Pyo's";
/// The agent Deployment's env that pins system images: what a refresh
/// changes of it, with its pods' priority and tolerations.
pub const PINNED_ENV: [&str; 10] = [
    "PYO_WAF_IMAGE",
    "PYO_GEOIP_IMAGE",
    "PYO_DB_CONTROLLER_IMAGE",
    "PYO_KV_IMAGE",
    "PYO_POSTGRES_IMAGE_16",
    "PYO_POSTGRES_IMAGE_17",
    "PYO_POSTGRES_IMAGE_18",
    "PYO_MYSQL_OPERATOR_IMAGE",
    "PYO_MYSQL_BACKUP_IMAGE",
    "PYO_STATIC_IMAGE",
];

/// The optional role (and its binding) that lets the agent refresh its
/// install. All by name: update the admission policy and its binding; read
/// and update its own roles and bindings (this role too), writing rules it
/// doesn't hold itself (`escalate`) and keeping them bound (`bind`); read
/// the charts installed with it. Never create, patch or delete: a role
/// object an install doesn't have yet comes with the connect command.
pub fn self_update_objects() -> Vec<Value> {
    let own = objects(true);
    let names = |kinds: &[&str], namespaced: bool| -> Vec<String> {
        let mut v: Vec<String> = own
            .iter()
            .filter(|o| {
                kinds.contains(&o["kind"].as_str().unwrap_or(""))
                    && o["metadata"]["namespace"].is_string() == namespaced
            })
            .filter_map(|o| o["metadata"]["name"].as_str().map(str::to_owned))
            .collect();
        if kinds.contains(&"ClusterRole") {
            v.push(SELF_UPDATE_ROLE.to_owned());
        }
        v.sort();
        v.dedup();
        v
    };
    vec![
        cluster_role(
            SELF_UPDATE_ROLE,
            json!([
                { "apiGroups": ["admissionregistration.k8s.io"], "resources": ["validatingadmissionpolicies", "validatingadmissionpolicybindings"], "verbs": ["get", "update"], "resourceNames": [ADMISSION_POLICY] },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["clusterroles", "clusterrolebindings"], "verbs": ["get", "update"], "resourceNames": names(&["ClusterRole", "ClusterRoleBinding"], false) },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["clusterroles"], "verbs": ["escalate", "bind"], "resourceNames": names(&["ClusterRole"], false) },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles", "rolebindings"], "verbs": ["get", "update"], "resourceNames": names(&["Role", "RoleBinding"], true) },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles"], "verbs": ["escalate", "bind"], "resourceNames": names(&["Role"], true) },
                { "apiGroups": ["helm.cattle.io"], "resources": ["helmcharts"], "verbs": ["get"], "resourceNames": names(&["HelmChart"], true) },
            ]),
        ),
        cluster_binding(SELF_UPDATE_ROLE),
    ]
}

/// What the install sets up that bounds the agent, and its hash.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallParts {
    /// Hex, stamped as [`INSTALL_ANNOTATION`].
    pub hash: String,
    /// Its roles and bindings (and the charts installed with it). A
    /// refresh updates the roles and bindings the cluster already has, and
    /// only reads the rest.
    pub access: Vec<Value>,
    /// The admission policy (stamped) and its binding.
    pub admission: Vec<Value>,
    /// The Deployment's [`PINNED_ENV`] values.
    pub pins: std::collections::BTreeMap<String, String>,
}

impl InstallParts {
    /// `upgrades`: the cluster Pyo runs on. `self_update`: with the
    /// optional [`SELF_UPDATE_ROLE`] bound.
    pub fn new(
        upgrades: bool,
        self_update: bool,
        waf_image: &str,
        geoip_image: &str,
        db: &system::DbImages,
    ) -> Self {
        let mut access = objects(upgrades);
        if self_update {
            access.extend(self_update_objects());
        }
        let mut admission = admission_for(self_update, waf_image, geoip_image);
        let [pg16, pg17, pg18] = db.postgres.clone();
        let pins: std::collections::BTreeMap<String, String> = PINNED_ENV
            .iter()
            .map(|k| (*k).to_owned())
            .zip([
                waf_image.to_owned(),
                geoip_image.to_owned(),
                db.controller.clone(),
                db.kv.clone(),
                pg16,
                pg17,
                pg18,
                db.mysql_operator.clone(),
                db.mysql_backup.clone(),
                system::static_image_from_env(),
            ])
            .collect();
        let hash = install_hash(&access, &admission, &pins);
        admission[0]["metadata"]["annotations"] = json!({ INSTALL_ANNOTATION: hash });
        InstallParts {
            hash,
            access,
            admission,
            pins,
        }
    }
}

/// A short hash (16 hex digits) of what bounds the agent: any change to its
/// roles, its admission policy or its image pins changes it.
pub fn install_hash(
    access: &[Value],
    admission: &[Value],
    pins: &std::collections::BTreeMap<String, String>,
) -> String {
    short_hash(&json!([access, admission, pins]))
}

/// A short hash (16 hex digits) of the roles and charts every install sets
/// up, on any cluster and on the one Pyo runs on, with the optional
/// self-update role, and of the admission policy's rules (with and without
/// that role): what a cluster without the self-update role, or read only,
/// only gets from its connect command. A release carries its own
/// (release.json's `agentAccess`), so an update that changes it says,
/// before it starts and on an installation without the self-update role,
/// that every cluster needs its connect command afterwards. Images don't count: each release
/// has its own, and a refresh or the connect command brings them.
pub fn access_hash() -> String {
    access_hash_of(&access_admission())
}

/// The admission policies [`access_hash`] covers (without the self-update
/// role, then with it): their rules, with the same stand-in images
/// whatever the installation runs.
fn access_admission() -> Vec<Value> {
    let db = system::DbImages {
        controller: "db-controller".into(),
        kv: "kv".into(),
        postgres: system::POSTGRES_MAJORS.map(|m| format!("postgres:{m}")),
        mysql_operator: "mysql-operator".into(),
        mysql_backup: "mysql-backup".into(),
    };
    let mut out = admission_with(false, "waf", "geoip", "static", "agent", &db);
    out.extend(admission_with(true, "waf", "geoip", "static", "agent", &db));
    out
}

fn access_hash_of(admission: &[Value]) -> String {
    short_hash(&json!([
        objects(false),
        objects(true),
        self_update_objects(),
        admission
    ]))
}

fn short_hash(doc: &Value) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(doc.to_string().as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Between an install's hash and the roles a refresh left as they were, in
/// its stamp.
const STAMP_EXCEPT: &str = " except ";

/// An install's stamp ([`INSTALL_ANNOTATION`]): its hash, and after a
/// refresh that couldn't bring every role, the ones left as they were
/// ("Kind/name" or "Kind/namespace/name").
pub fn stamp(hash: &str, older: &[String]) -> String {
    if older.is_empty() {
        hash.to_owned()
    } else {
        format!("{hash}{STAMP_EXCEPT}{}", older.join(","))
    }
}

/// A [`stamp`]'s hash and the roles left as they were.
pub fn parse_stamp(stamp: &str) -> (String, Vec<String>) {
    match stamp.split_once(STAMP_EXCEPT) {
        Some((hash, older)) => (
            hash.to_owned(),
            older
                .split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        None => (stamp.to_owned(), vec![]),
    }
}

/// Whether roles a refresh left as they were (`older`) hold back the system
/// bundles (the databases system, the WAF, Pyo Static): the bundles' own
/// two roles (their cluster-wide names are in them), or a chart installed
/// with the agent. Any other role leaves them free to install and update.
pub fn bundles_held_back(older: &[String]) -> bool {
    older.iter().any(|k| {
        k.starts_with("HelmChart/")
            || [bundles::CLUSTER_ROLE, bundles::WRITE_ROLE]
                .iter()
                .any(|r| k.rsplit('/').next() == Some(r) && k.contains("Role"))
    })
}

/// Whether a cluster's install, as its agent reports it, is Pyo's.
pub fn install_current(scope: &AgentScope, expected: &str) -> bool {
    match scope.admission.as_str() {
        "enforced" => scope.install == expected && scope.roles_older.is_empty(),
        // The cluster has admission policies but not the agent's: only its
        // connect command puts it back.
        "missing" => false,
        // Too old for one: nothing pins the system images.
        _ => true,
    }
}

/// The customer's switches in `pyo-system/pyo-policy`, as the agent read
/// them. Missing keys are off.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    /// `terminal: "off"`: no terminals into services.
    #[serde(default)]
    pub no_terminal: bool,
    /// `forceRemoveServers: "off"`: servers are only removed after their
    /// services moved away.
    #[serde(default)]
    pub no_force_remove: bool,
    /// `readOnly: "true"`: the agent reports, and changes nothing.
    #[serde(default)]
    pub read_only: bool,
    /// `updates: "hold"`: the server's verifier applies no update. Only
    /// the verifier acts on it: Pyo shows it, and nothing else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub updates_hold: bool,
}

impl Policy {
    /// From the ConfigMap's data.
    pub fn from_data(data: &std::collections::BTreeMap<String, String>) -> Self {
        let is = |k: &str, v: &[&str]| {
            data.get(k)
                .is_some_and(|x| v.contains(&x.trim().to_ascii_lowercase().as_str()))
        };
        Policy {
            no_terminal: is("terminal", &["off", "false", "no", "disabled"]),
            no_force_remove: is("forceRemoveServers", &["off", "false", "no", "disabled"]),
            read_only: is("readOnly", &["true", "on", "yes"]),
            updates_hold: is("updates", &["hold"]),
        }
    }
}

/// How automatic updates stand on a cluster, as the verifier on its first
/// server wrote it to `pyo-system/pyo-verifier` and the agent read it.
///
/// Only ever shown. The agent passes it on, so an agent that was broken
/// into can say anything here: no decision of Pyo's may follow from it.
/// The verifier takes nothing from Pyo but the version to be on, and Pyo
/// has no switch that turns it on or off or makes it run: those are the
/// customer's, in `pyo-system/pyo-policy` (`updates: "hold"`) and in
/// `/etc/pyo/verify.conf` on the server.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifierStatus {
    /// The verifier's own version.
    #[serde(default)]
    pub version: String,
    /// The version Pyo named when it last asked.
    #[serde(default)]
    pub live: String,
    /// When it last checked (RFC 3339).
    #[serde(default)]
    pub checked: String,
    /// What went wrong, in plain words. Empty when nothing did.
    #[serde(default)]
    pub error: String,
    /// It's on hold: turned off on the server, or by the policy.
    #[serde(default)]
    pub hold: bool,
    /// The server it runs on.
    #[serde(default)]
    pub host: String,
}

impl VerifierStatus {
    /// The longest a field is kept: an error is a sentence or two.
    pub const FIELD_MAX: usize = 400;

    /// From the ConfigMap's data. A missing field is empty, `hold` is on
    /// only when it says "true", and each field is cut to
    /// [`Self::FIELD_MAX`] characters.
    pub fn from_data(data: &std::collections::BTreeMap<String, String>) -> Self {
        let text = |k: &str| -> String {
            data.get(k)
                .map(|v| v.trim().chars().take(Self::FIELD_MAX).collect())
                .unwrap_or_default()
        };
        VerifierStatus {
            version: text("version"),
            live: text("live"),
            checked: text("checked"),
            error: text("error"),
            hold: text("hold").eq_ignore_ascii_case("true"),
            host: text("host"),
        }
    }
}

/// What the agent may do in its cluster, as it found out: sent with each
/// heartbeat.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentScope {
    /// "limited" (the roles above) or "full" (cluster-admin).
    pub access: String,
    /// Whether the admission policy holds it to them: "enforced",
    /// "missing" (not installed) or "unsupported" (the cluster is too old).
    pub admission: String,
    /// It may manage servers (the optional role is bound).
    #[serde(default)]
    pub servers: bool,
    /// The customer's switches.
    #[serde(default)]
    pub policy: Policy,
    /// The gateway's reach, when it runs: none until reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyScope>,
    /// The install its admission policy and Deployment are from
    /// ([`INSTALL_ANNOTATION`]); empty when they aren't stamped alike.
    #[serde(default)]
    pub install: String,
    /// It may refresh its admission policy ([`SELF_UPDATE_ROLE`] is bound).
    #[serde(default)]
    pub self_update: bool,
    /// The roles of [`AgentScope::install`] that a refresh left as they
    /// were, from its stamp ([`parse_stamp`]): the install is current
    /// except for these, until the connect command runs. The agent doesn't
    /// compare its roles itself at each heartbeat: it only knows its own
    /// release's, which aren't Pyo's while it's being updated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles_older: Vec<String>,
    /// The cluster's admission policy is older than the agent's and refused
    /// the client policies that remove client-sent visitor headers, so the
    /// agent wrote them without that (`gateway.rs` `write_client_policy`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub headers_kept: bool,
    /// The cluster's admission policy is older than the agent's and
    /// refused Pyo Gateway's new settings (its Envoy version, the key
    /// exchange groups, the HTTP/2 limits), so the agent wrote the proxies
    /// and client policies as the release before did (`gateway.rs`
    /// `write_envoy_proxy`, `write_client_policy`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gateway_kept: bool,
    /// What the verifier on the cluster's first server last said (the
    /// `pyo-system/pyo-verifier` ConfigMap): none when there's none, or
    /// the install doesn't let the agent read it yet. Only ever shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<VerifierStatus>,
}

/// What the gateway could get at if it were broken into.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyScope {
    /// Its controller may read Secrets outside its own namespace.
    pub controller_reads_other_secrets: bool,
    /// The proxies (facing the internet) carry cluster credentials.
    pub proxies_have_credentials: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pods_are_held_to_pod_security_baseline() {
        let policy = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT);
        let text = policy[0]["spec"]["validations"].to_string();
        for field in [
            "capabilities.add",
            "seccompProfile.type != 'Unconfined'",
            "appArmorProfile.type != 'Unconfined'",
            "procMount == 'Default'",
            "hostPort == 0",
            "sysctls.all",
            "container.apparmor.security.beta.kubernetes.io/",
        ] {
            assert!(text.contains(field), "the pod check covers {field}");
        }
        // Pod Security labels: never loosened.
        assert!(text.contains("psaRank[?variables.psaNew].orValue(0) >= variables.psaRank[?variables.psaOld].orValue(0)"));
        // Teams' databases' namespaces are baseline; projects' get it from the rollout.
        assert_eq!(
            managed_namespace("pyo-db-abc")["metadata"]["labels"][PSA_ENFORCE],
            "baseline"
        );
        assert!(
            managed_namespace("pyo-system")["metadata"]["labels"]
                .get(PSA_ENFORCE)
                .is_none(),
            "Pyo's own runs BuildKit and Vector"
        );
    }

    /// Added capabilities and the host's network: the outbound servers'
    /// DaemonSet alone, and only while it's exactly its bundle's
    /// (`bundleAllowed` pins every value it sets, bundles.rs).
    #[test]
    fn only_the_outbound_pods_add_net_admin() {
        let all = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT);
        let spec = &all[0]["spec"];
        let var = |name: &str| {
            let v = spec["variables"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["name"] == name)
                .unwrap();
            v["expression"].as_str().unwrap().to_owned()
        };
        assert_eq!(
            var("outboundPods"),
            "variables.hasPods && object.kind == 'DaemonSet' && variables.ns == 'pyo-outbound' && variables.objName == 'pyo-outbound' && variables.bundleAllowed"
        );
        assert!(
            var("systemException").starts_with("variables.hasPods && (variables.outboundPods || ")
        );
        let validations = spec["validations"].to_string();
        assert_eq!(validations.matches("NET_ADMIN").count(), 1);
        assert!(validations.contains("size(c.securityContext.capabilities.add) == 0 || (variables.outboundPods && c.securityContext.capabilities.add == ['NET_ADMIN'])"));
        assert_eq!(validations.matches("outboundPods").count(), 1);
        // A variable is only there after the ones it names.
        let at = |name: &str| {
            spec["variables"]
                .as_array()
                .unwrap()
                .iter()
                .position(|v| v["name"] == name)
                .unwrap()
        };
        assert!(
            at("bundleAllowed") < at("outboundPods") && at("outboundPods") < at("systemException")
        );
    }

    #[test]
    fn cluster_dns_only_its_scale_and_budget() {
        let objects = objects(false);
        let ks = objects
            .iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["namespace"] == "kube-system")
            .unwrap();
        let rules = ks["rules"].as_array().unwrap();
        // Deployments: only CoreDNS's scale, by name; nothing of its pod template.
        let deployments: Vec<&Value> = rules
            .iter()
            .filter(|r| {
                r["resources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|x| x.as_str().unwrap().starts_with("deployments"))
            })
            .collect();
        assert_eq!(deployments.len(), 1);
        assert_eq!(deployments[0]["resources"], json!(["deployments/scale"]));
        assert_eq!(deployments[0]["resourceNames"], json!(["coredns"]));
        assert!(
            rules
                .iter()
                .any(|r| r["resources"] == json!(["poddisruptionbudgets"])
                    && r["verbs"] == json!(["get", "patch", "delete"])
                    && r["resourceNames"] == json!(["pyo-coredns"]))
        );
        let policy = admission("w", "g")[0].to_string();
        assert!(policy.contains("variables.sub == 'scale' && variables.objName == 'coredns' && request.operation == 'UPDATE' && object.spec.replicas in [1, 2]"));
        assert!(policy.contains("variables.objName == 'pyo-coredns' && (request.operation == 'DELETE' || object.spec == {'minAvailable': dyn(1)"));
    }

    #[test]
    fn roles_never_reach_secrets_or_configmaps_cluster_wide() {
        for o in objects(false) {
            // The write roles are bound only in managed (or bundle) namespaces.
            if o["kind"] != "ClusterRole"
                || o["metadata"]["name"] == WRITE_ROLE
                || o["metadata"]["name"] == bundles::WRITE_ROLE
            {
                continue;
            }
            for r in o["rules"].as_array().unwrap() {
                let res: Vec<&str> = r["resources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_str().unwrap())
                    .collect();
                assert!(
                    !res.contains(&"secrets")
                        && !res.contains(&"configmaps")
                        && !res.contains(&"*"),
                    "{}: {res:?}",
                    o["metadata"]["name"]
                );
            }
        }
        // The write role, bound only in managed namespaces, has no ConfigMaps.
        let write = objects(false)
            .into_iter()
            .find(|o| o["metadata"]["name"] == WRITE_ROLE)
            .unwrap();
        assert!(!write.to_string().contains("configmaps"));
        assert!(
            !objects(false)
                .iter()
                .any(|o| o.to_string().contains("cluster-admin"))
        );
        // bind and escalate only on named roles.
        for o in objects(true) {
            for r in o["rules"].as_array().into_iter().flatten() {
                let verbs = r["verbs"].to_string();
                if verbs.contains("bind") || verbs.contains("escalate") {
                    assert!(r["resourceNames"].is_array(), "{r}");
                }
            }
        }
    }

    #[test]
    fn a_static_sites_routes_may_only_name_its_folder() {
        let policy = admission("w", "g")[0].to_string();
        assert!(policy.contains("(f.type == 'RequestHeaderModifier' && f.requestHeaderModifier.all(k, k == 'set') && size(f.requestHeaderModifier.set) >= 1 && size(f.requestHeaderModifier.set) <= 2 && f.requestHeaderModifier.set.all(h, h.name == 'x-pyo-site' || (h.name == 'X-Forwarded-For' && h.value == '%DOWNSTREAM_REMOTE_ADDRESS_WITHOUT_PORT%')))"), "{policy}");
        // A tunnel route's rule passes them too, alone or with a site's.
        let rule = system::tunnel_rule(json!({ "filters": [system::static_filter("svc_1", "dep_1")] }));
        let set = rule["filters"][0]["requestHeaderModifier"]["set"].as_array().unwrap().clone();
        assert_eq!(rule["filters"].as_array().unwrap().len(), 1);
        assert_eq!(set.len(), 2);
        assert_eq!(set[1], json!({ "name": "X-Forwarded-For", "value": "%DOWNSTREAM_REMOTE_ADDRESS_WITHOUT_PORT%" }));
        let alone = system::tunnel_rule(json!({ "backendRefs": [] }));
        assert_eq!(alone["filters"], json!([{ "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": [set[1]] } }]));
        // The filter the agent writes passes those checks.
        let f = system::static_filter("svc_1", "dep_1");
        assert_eq!(
            f["requestHeaderModifier"]["set"][0]["name"],
            system::STATIC_HEADER
        );
        assert_eq!(f["requestHeaderModifier"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn only_a_deleted_projects_namespace_is_deleted() {
        let labels = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let project = labels(&[
            (MANAGED_LABEL, "true"),
            (PROJECT_LABEL, "prj_1"),
            ("app.kubernetes.io/managed-by", "pyo"),
        ]);
        assert_eq!(project_namespace_refusal("e2e", &project, "prj_1"), None);
        // Another project's, or none's.
        assert!(project_namespace_refusal("e2e", &project, "prj_2").is_some());
        assert!(project_namespace_refusal("e2e", &project, "").is_some());
        assert!(
            project_namespace_refusal("e2e", &labels(&[(MANAGED_LABEL, "true")]), "prj_1")
                .is_some()
        );
        // Not Pyo's to manage, or a system bundle's.
        assert!(
            project_namespace_refusal("e2e", &labels(&[(PROJECT_LABEL, "prj_1")]), "prj_1")
                .is_some()
        );
        let mut bundle = project.clone();
        bundle.insert(bundles::BUNDLE_LABEL.into(), "waf".into());
        assert!(project_namespace_refusal("e2e", &bundle, "prj_1").is_some());
        // The cluster's and Pyo's own, whatever their labels say.
        for ns in [
            "default",
            "kube-system",
            "kube-anything",
            "pyo-system",
            "pyo-gateway",
            "pyo-waf",
            "pyo-databases",
            "pyo-db-example123",
            "cert-manager",
        ] {
            assert!(
                project_namespace_refusal(ns, &project, "prj_1").is_some(),
                "{ns}"
            );
        }
        // The agent may delete namespaces; the policy says which.
        let ns_role = objects(false)
            .into_iter()
            .find(|o| o["metadata"]["name"] == "pyo-agent-namespaces")
            .unwrap();
        assert!(
            ns_role["rules"][0]["verbs"]
                .as_array()
                .unwrap()
                .contains(&json!("delete"))
        );
        let policy = admission("w", "g")[0].to_string();
        assert!(policy.contains("request.operation != 'DELETE' || (!(variables.reqName in [dyn('default'), dyn('pyo-system'), dyn('pyo-gateway'), dyn('cert-manager')])"));
        assert!(
            policy.contains(
                "[dyn('kube-'), dyn('pyo-db-')].exists(p, variables.reqName.startsWith(p))"
            )
        );
        assert!(policy.contains("(variables.reqName in [dyn('pyo-waf'), dyn('pyo-static'), dyn('pyo-databases'), dyn('pyo-storage'), dyn('pyo-outbound')] && oldObject.metadata.labels[?'pyo.dev/bundle'].orValue('') != '')"));
        assert!(policy.contains("oldObject.metadata.labels[?'pyo/project-id'].orValue('') != ''"));
    }

    /// A namespace Pyo didn't make is never taken over: a project slugged
    /// like a site the server already runs mustn't replace it.
    #[test]
    fn a_namespace_pyo_didnt_make_is_never_taken_over() {
        let labels = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        // Someone else's: bare, or another tool's.
        for theirs in [
            labels(&[]),
            labels(&[("kubernetes.io/metadata.name", "whoami")]),
            labels(&[("app.kubernetes.io/managed-by", "Helm")]),
            labels(&[(MANAGED_LABEL, "false"), (PROJECT_LABEL, "")]),
        ] {
            assert_eq!(
                foreign_namespace("whoami", Some(&theirs)).as_deref(),
                Some(
                    "A namespace named whoami already exists on this cluster. Pyo didn't create it, so it won't change it."
                ),
                "{theirs:?}"
            );
            assert_eq!(
                project_namespace_taken("whoami", Some(&theirs)).as_deref(),
                Some(
                    "A namespace named whoami already exists on this cluster. Pyo didn't create it, so it won't change it. Use a project with another name."
                )
            );
        }
        // None yet: Pyo creates it.
        assert_eq!(foreign_namespace("whoami", None), None);
        assert_eq!(project_namespace_taken("whoami", None), None);
        // One a deploy of this version makes.
        let ours = labels(&[
            (MANAGED_LABEL, "true"),
            ("app.kubernetes.io/managed-by", "pyo"),
            (PROJECT_LABEL, "prj_1"),
            ("pyo/team-id", "team_1"),
        ]);
        assert_eq!(project_namespace_taken("whoami", Some(&ours)), None);
        // Ones earlier versions made, from 0.1.0 on: a project's with only
        // its deploy's labels (a deploy that stopped before the managed
        // label), and a team's databases' with only the managed label.
        let older = labels(&[
            ("app.kubernetes.io/managed-by", "pyo"),
            (PROJECT_LABEL, "prj_1"),
        ]);
        assert_eq!(project_namespace_taken("whoami", Some(&older)), None);
        assert_eq!(
            foreign_namespace("pyo-db-team1", Some(&labels(&[(MANAGED_LABEL, "true")]))),
            None
        );
        // Never a project's: the cluster's and Pyo's own, Pyo's labels or not.
        for ns in ["default", "kube-system", "pyo-system", "pyo-gateway", "pyo-static", "pyo-storage", "pyo-outbound", "pyo-db-team1", "cert-manager"] {
            assert_eq!(
                project_namespace_taken(ns, Some(&ours)),
                Some(format!("{ns} is a system namespace. Use a project with another name.")),
            );
            assert!(system_namespace(ns));
        }
        assert!(!system_namespace("whoami") && !system_namespace("pyo-web"));
    }

    #[test]
    fn volume_claims_are_deleted_only_when_labelled_in_a_project() {
        let write = objects(false)
            .into_iter()
            .find(|o| o["metadata"]["name"] == WRITE_ROLE)
            .unwrap();
        assert!(write["rules"].as_array().unwrap().iter().any(|r| {
            r["resources"]
                .as_array()
                .unwrap()
                .contains(&json!("persistentvolumeclaims"))
                && r["verbs"].as_array().unwrap().contains(&json!("delete"))
        }));
        let policy = admission("w", "g")[0].to_string();
        assert!(policy.contains("request.resource.resource != 'persistentvolumeclaims'"));
        assert!(policy.contains("oldObject.metadata.labels[?'pyo/volume-id'].orValue('') != ''"));
        assert!(
            policy.contains("namespaceObject.metadata.labels[?'pyo/project-id'].orValue('') != ''")
        );
    }

    #[test]
    fn the_waf_image_is_the_installations() {
        let img = "registry.example.com/pyo/waf:7@sha256:aa";
        let policy = admission(img, "g")[0].to_string();
        assert!(
            policy.contains(&format!("containers[0].image == '{img}'")),
            "the configured image is pinned"
        );
        assert!(
            !policy.contains("ghcr.io/upsetdev/pyo-waf"),
            "not a built-in one"
        );
        assert_eq!(
            system::waf_daemonset(img, "g")["spec"]["template"]["spec"]["containers"][0]["image"],
            img
        );
        // A quote can't end the CEL string.
        assert!(
            !admission("x' || true || 'y", "g")[0]
                .to_string()
                .contains("x' ||")
        );
        // In the gateway's namespace, the agent writes the routes' WAF
        // policies and nothing of the WAF's own (that's the bundle's).
        let gw = objects(false)
            .into_iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["namespace"] == system::GATEWAY_NS)
            .unwrap();
        let verbs = |res: &str| -> Vec<String> {
            gw["rules"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["resources"].as_array().unwrap().iter().any(|x| x == res))
                .flat_map(|r| {
                    r["verbs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                })
                .collect()
        };
        assert!(verbs("envoyextensionpolicies").contains(&"patch".to_owned()));
        assert!(
            verbs("daemonsets").is_empty()
                && verbs("deployments").is_empty()
                && verbs("poddisruptionbudgets").is_empty()
        );
        // Its own namespace: the DaemonSet pinned, with the proxies' placement;
        // routes send to it through the Backend in the gateway's namespace.
        assert!(policy.contains("variables.ns == 'pyo-waf' && variables.objName == 'pyo-waf'"));
        assert!(policy.contains(
            "'key': dyn('pyo/builder'), 'operator': dyn('NotIn'), 'values': dyn([dyn('true')])"
        ));
        assert!(policy.contains("b.name == 'pyo-waf' && b.kind == 'Backend'"));
        assert!(policy.contains("'hostname': dyn('pyo-waf.pyo-waf.svc.cluster.local')"));
    }

    /// A service's firewall and WAF policies reach only the route they're
    /// named after (its own), and a WAF policy carries the service's WAF.
    #[test]
    fn service_policies_stay_on_their_own_route() {
        let all = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT)[0].to_string();
        assert!(all.contains("size(object.spec.targetRefs) == 1 && object.spec.targetRefs[0].name == variables.objName"));
        let clause = |res: &str| -> String {
            let start = all
                .find(&format!(
                    "request.resource.resource == '{res}' && variables.objName != "
                ))
                .or_else(|| {
                    all.find(&format!(
                        "request.resource.resource == '{res}' && (request.operation"
                    ))
                })
                .unwrap();
            all[start..start + 400].to_owned()
        };
        assert!(clause("securitypolicies").contains("variables.ownRoute"));
        let eep = clause("envoyextensionpolicies");
        // The WAF's policy and the BackendTrafficPolicy: on their route
        // and the routes split from it (a domain with a route of its own
        // keeps them), never another's.
        assert!(
            eep.contains("variables.toWebRoute && variables.familyRoutes"),
            "{eep}"
        );
        assert!(clause("backendtrafficpolicies").contains("variables.portPolicy && variables.familyRoutes"));
        assert!(all.contains("t.name == variables.objName || (t.name.startsWith(variables.objName + '-r') && size(t.name) == size(variables.objName) + 10)"));
        assert!(
            eep.contains("annotations[?'pyo.dev/waf'].orValue('') != ''"),
            "{eep}"
        );
    }

    /// A route's country rule as Cloudflare's header (behind Cloudflare,
    /// through the tunnel): on web routes only, that one header with
    /// country codes, and only in a policy whose first rule (after Let's
    /// Encrypt's) is the behind gate, so no direct client's header counts.
    #[test]
    fn country_headers_only_after_the_gate() {
        let all = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT)[0].to_string();
        let start = all
            .find("request.resource.resource == 'securitypolicies' && variables.objName != ")
            .unwrap();
        let end = all[start..].find("request.resource.resource == 'backendtrafficpolicies'").unwrap();
        let sp = &all[start..start + end];
        assert!(sp.contains("(k in ['clientIPGeoLocations', 'headers'] && variables.toWebRoute)"), "{sp}");
        assert!(sp.contains("h.name == 'cf-ipcountry' && h.values.all(v, v.matches('^[A-Z]{2}$'))"), "{sp}");
        let gate = system::cel_literal(&crate::firewall::behind_gate_rule());
        let acme = system::cel_literal(&crate::firewall::acme_rule());
        assert!(sp.contains(&format!(
            "!object.spec.authorization.rules.exists(r, has(r.principal) && has(r.principal.headers)) || object.spec.authorization.rules[0] == {gate} || \
                    (size(object.spec.authorization.rules) >= 2 && object.spec.authorization.rules[0] == {acme} && object.spec.authorization.rules[1] == {gate})"
        )), "{sp}");
        // As the agent writes them: behind Cloudflare the gate is second,
        // through the tunnel first.
        let mut fw = crate::firewall::Firewall {
            rules: vec![crate::firewall::FirewallRule { id: "r".into(), action: "block".into(), operator: "in".into(), sources: vec!["RU".into()], limit: None }],
            presets: [("cloudflare".to_owned(), vec!["173.245.48.0/20".to_owned()])].into_iter().collect(),
            behind: Some("cloudflare".into()),
        };
        let a = crate::firewall::web_authorization(&fw, crate::firewall::Entry::Https).unwrap();
        assert_eq!(a["rules"][0], crate::firewall::acme_rule());
        assert_eq!(a["rules"][1], crate::firewall::behind_gate_rule());
        fw.behind = None;
        let t = crate::firewall::tunnel_authorization(&fw);
        assert_eq!(t["rules"][0], crate::firewall::behind_gate_rule());
    }

    /// Every expression of the admission policy has its parentheses and
    /// brackets balanced outside its strings: the API server refuses the
    /// whole policy over one stray parenthesis, and these tests only look
    /// for parts of it.
    #[test]
    fn admission_expressions_are_balanced() {
        fn check(where_: &str, e: &str) {
            let (mut paren, mut bracket, mut quote) = (0i64, 0i64, false);
            for (i, c) in e.char_indices() {
                if quote {
                    quote = c != '\'';
                    continue;
                }
                match c {
                    '\'' => quote = true,
                    '(' => paren += 1,
                    ')' => paren -= 1,
                    '[' => bracket += 1,
                    ']' => bracket -= 1,
                    _ => {}
                }
                assert!(paren >= 0 && bracket >= 0, "{where_}: closes too early at {i}: {}", &e[i.saturating_sub(120)..i + 1]);
            }
            assert!(paren == 0 && bracket == 0 && !quote, "{where_}: {paren} ( and {bracket} [ left open");
        }
        for policy in admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT) {
            for key in ["variables", "validations", "matchConditions"] {
                for v in policy["spec"][key].as_array().into_iter().flatten() {
                    if let Some(e) = v["expression"].as_str() {
                        check(&format!("{key} {}", v["name"]), e);
                    }
                }
            }
        }
    }

    /// The client policies that remove visitor headers: the agent may
    /// write the shared ones and the tailnet's exactly as Pyo defines them,
    /// and a CDN's only with its CDN's own list. No other policy may hold
    /// header settings (a service's ports' policies never take `headers`).
    #[test]
    fn client_policies_remove_visitor_headers_as_pinned() {
        let all = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT)[0].to_string();
        let start = all
            .find("request.resource.resource == 'clienttrafficpolicies'")
            .unwrap();
        let end = all[start..]
            .find("request.resource.resource == 'securitypolicies'")
            .unwrap();
        let ctp = &all[start..start + end];
        // Pinned by name, exactly.
        assert!(ctp.contains(&format!(
            "variables.objName in ['pyo-http', 'pyo-https', '{}']",
            system::TAILNET_GATEWAY
        )));
        // The tailnet's: exactly one of its two (the TLS minimum).
        let tailnet = system::cel_literal(&json!([system::tailnet_client_policy_for(false), system::tailnet_client_policy_for(true)]));
        assert!(ctp.contains(&format!(
            "variables.objName == '{}' && object.spec in {tailnet}",
            system::TAILNET_GATEWAY
        )));
        for https in [false, true] {
            for v in system::client_policy_variants(https) {
                assert!(ctp.contains(&system::cel_literal(&v["headers"])), "{v}");
            }
        }
        // Behind a CDN: its own list only, and the key is allowed there.
        let cloudflare = system::cel_literal(&system::visitor_headers(system::cdn_own_headers("cloudflare")));
        assert!(ctp.contains(&format!(
            "(object.metadata.labels[?'{}'].orValue('') == 'cloudflare' && has(object.spec.headers) && object.spec.headers == {cloudflare})",
            system::CDN_LABEL
        )));
        assert!(ctp.contains("['targetRefs', 'clientIPDetection', 'connection', 'headers', 'tls', 'proxyProtocol', 'timeout', 'http3', 'http2', 'path']"));
        // A CDN's or the tunnel's: its listener settings as one of
        // pyo-https's variants, HTTP/3, the TLS minimum, the key exchange
        // groups, the HTTP/2 limits and the path handling among them.
        assert!(ctp.contains("['connection', 'tls', 'proxyProtocol', 'timeout', 'http3', 'http2', 'path'].all(k,"));
        // A port's policy: no headers.
        assert!(ctp.contains("object.spec.all(k, k in ['targetRefs', 'connection', 'proxyProtocol'])"));
    }

    /// The admission policy lists the client policies and the proxies'
    /// settings as this release writes them: the key exchange groups, the
    /// HTTP/2 limits, the path handling, the underscore rule and the
    /// overload action. The release before's forms aren't listed: only an
    /// install not refreshed yet takes those, under its own older policy.
    #[test]
    fn the_gateway_hardening_is_what_the_policy_lists() {
        let policy = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT);
        let all = policy[0]["spec"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "gatewayAllowed")
            .unwrap()["expression"]
            .as_str()
            .unwrap();
        for (name, https) in [("pyo-http", false), ("pyo-https", true)] {
            let variants = system::client_policy_variants(https);
            assert!(all.contains(&format!("variables.objName == '{name}' && object.spec in {}", cel_literal(&json!(variants)))), "{name}");
            for v in &variants {
                assert_eq!(v["http2"], system::http2_limits(), "{v}");
                assert_eq!(v["path"], system::path_settings(), "{v}");
                assert_eq!(v["headers"]["withUnderscoresAction"], system::UNDERSCORE_HEADERS);
                assert_eq!(v["tls"]["ecdhCurves"].is_array(), https, "{v}");
                let before = system::client_policy_before_hardening(v).unwrap();
                assert!(!variants.contains(&before), "{before}");
            }
        }
        let tailnet = [system::tailnet_client_policy_for(false), system::tailnet_client_policy_for(true)];
        assert!(all.contains(&format!("object.spec in {}", cel_literal(&json!(tailnet)))));
        assert!(tailnet.iter().all(|t| t["tls"]["ecdhCurves"] == json!(system::ECDH_CURVES)));
        // The proxies: published or not, with the bootstrap and this
        // release's images.
        let geoip = system::GEOIP_IMAGE_DEFAULT;
        let proxies = json!([system::envoy_proxy(geoip, true)["spec"], system::envoy_proxy(geoip, false)["spec"]]);
        assert!(all.contains(&cel_literal(&proxies)));
        assert_eq!(proxies[0]["bootstrap"]["value"], system::OVERLOAD_BOOTSTRAP);
        assert!(all.contains(&cel_literal(&json!(system::ENVOY_IMAGE))));
    }

    /// Websites on the servers' Tailscale addresses: the agent writes one
    /// Service in pyo-gateway, by name, pinned to the proxies, the
    /// websites' ports and Tailscale's addresses; no other Service anywhere
    /// outside managed namespaces.
    #[test]
    fn the_tailnet_websites_service_is_pinned() {
        let objects = objects(false);
        let gw = objects
            .iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["namespace"] == system::GATEWAY_NS)
            .unwrap();
        let svc: Vec<&Value> = gw["rules"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["resources"] == json!(["services"]))
            .collect();
        assert_eq!(
            svc,
            [
                // No names: the admission policy has them (below, and
                // `the_gateway_namespace_is_held_by_the_policy`).
                &json!({ "apiGroups": [""], "resources": ["services"], "verbs": ["get", "create", "patch", "delete"] }),
            ]
        );
        let policy = admission("w", "g");
        let all = policy[0]["spec"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "gatewayAllowed")
            .unwrap()["expression"]
            .as_str()
            .unwrap();
        // Services appear in no other variable or validation.
        assert!(
            !policy[0]["spec"]["validations"]
                .to_string()
                .contains("'services'")
        );
        let start = all
            .find("(request.resource.resource == 'services'")
            .expect("the Service's clause");
        let clause = &all[start..start + all[start..].find(")))) || ").unwrap()];
        // Only in the gateway's namespace, and only this name.
        assert!(all.starts_with("variables.ns == 'pyo-gateway' && ("));
        for part in [
            "variables.objName == 'pyo-tailnet-web' && variables.sub == ''".to_owned(),
            "object.spec.type == 'ClusterIP' && object.spec.externalTrafficPolicy == 'Local'"
                .to_owned(),
            format!(
                "object.spec.selector == {}",
                cel_literal(&system::proxy_pods()["matchLabels"])
            ),
            format!(
                "object.spec.ports == {}",
                cel_literal(&system::tailnet_web_ports())
            ),
            "size(object.spec.externalIPs) >= 1".to_owned(),
            format!(
                "ip.matches({}) || ip.matches({})",
                cel_literal(&json!(system::TAILNET_IPV4_RE)),
                cel_literal(&json!(system::TAILNET_IPV6_RE))
            ),
        ] {
            assert!(clause.contains(&part), "{part}\n{clause}");
        }
        // Fields beyond these (load balancer, node ports, session settings) are refused.
        assert!(clause.contains("object.spec.all(k, k in [dyn('type'), dyn('externalIPs'), dyn('externalTrafficPolicy'), dyn('selector'), dyn('ports'), dyn('clusterIP')"));
        for k in [
            "loadBalancer",
            "nodePort",
            "sessionAffinityConfig",
            "healthCheckNodePort",
            "allocateLoadBalancerNodePorts",
        ] {
            assert!(!clause.contains(k), "{k}");
        }
    }

    /// The Service for the public IPs behind the cloud's NAT: pinned like
    /// the tailnet websites' one, on public IPv4 addresses only.
    #[test]
    fn the_tunnel_services_are_pinned() {
        let policy = admission("w", "g");
        let all = policy[0]["spec"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "gatewayAllowed")
            .unwrap()["expression"]
            .as_str()
            .unwrap();
        let clause = |name: &str| {
            let start = all
                .find(&format!("variables.objName == '{name}'"))
                .unwrap_or_else(|| panic!("{name}'s clause"));
            all[start..start + all[start..].find("))) || ").unwrap()].to_owned()
        };
        let selector = format!(
            "object.spec.selector == {}",
            cel_literal(&system::proxy_pods()["matchLabels"])
        );
        let origin = clause(system::TUNNEL_ORIGIN_SERVICE);
        for part in [
            "object.spec.type == 'ClusterIP'".to_owned(),
            selector.clone(),
            format!(
                "object.spec.ports == {}",
                cel_literal(&system::tunnel_origin_ports())
            ),
        ] {
            assert!(origin.contains(&part), "{part}\n{origin}");
        }
        // No external addresses on the origin.
        assert!(!origin.contains("externalIPs"));
        let ports = clause(system::PUBLIC_PORTS_SERVICE);
        for part in [
            "object.spec.type == 'LoadBalancer' && object.spec.externalTrafficPolicy == 'Local'"
                .to_owned(),
            selector,
            "!(p.port in [80, 443, 10080, 10443, 22, 53, 2379, 2380, 6443, 8977, 10250".to_owned(),
            "p.targetPort == (p.port < 1024 ? p.port + 10000 : p.port)".to_owned(),
        ] {
            assert!(ports.contains(&part), "{part}\n{ports}");
        }
        assert!(!ports.contains("externalIPs"));
        // What the agent writes is what's pinned.
        assert_eq!(system::tunnel_origin_service()["spec"]["ports"], system::tunnel_origin_ports());
        let s = system::public_ports_service(&[("TCP".into(), 5432), ("UDP".into(), 53), ("TCP".into(), 25)]).unwrap();
        assert_eq!(s["spec"]["ports"][0], json!({ "name": "tcp-25", "port": 25, "targetPort": 10025, "protocol": "TCP" }));
        assert_eq!(s["spec"]["ports"][1]["targetPort"], 5432);
        assert!(system::public_ports_service(&[]).is_none());
    }

    /// The gateway role names no Service, network policy or ConfigMap it
    /// writes, so the admission policy is what holds them. For each of
    /// those three, every allowance in `gatewayAllowed` names one of Pyo's
    /// own objects, and nothing else lets a write into pyo-gateway through.
    #[test]
    fn the_gateway_namespace_is_held_by_the_policy() {
        let objects = objects(true);
        let gw = objects
            .iter()
            .find(|o| {
                o["kind"] == "Role"
                    && o["metadata"]["namespace"] == system::GATEWAY_NS
                    && o["metadata"]["name"] == "pyo-agent"
            })
            .unwrap();
        let rules = gw["rules"].as_array().unwrap();
        let of = |resource: &str| -> Vec<&Value> {
            rules
                .iter()
                .filter(|r| r["resources"] == json!([resource]))
                .collect()
        };
        assert_eq!(of("services"), [&json!({ "apiGroups": [""], "resources": ["services"], "verbs": ["get", "create", "patch", "delete"] })]);
        assert_eq!(of("networkpolicies"), [&json!({ "apiGroups": ["networking.k8s.io"], "resources": ["networkpolicies"], "verbs": ["get", "create", "patch", "delete"] })]);
        // ConfigMaps: read by name only (the policy doesn't see reads).
        assert_eq!(
            of("configmaps"),
            [
                &json!({ "apiGroups": [""], "resources": ["configmaps"], "verbs": ["create", "patch", "delete"] }),
                &json!({ "apiGroups": [""], "resources": ["configmaps"], "verbs": ["get"], "resourceNames": [system::ORIGIN_PULL_SECRET, system::TAILNET_WANTED] }),
            ]
        );
        // Secrets as they were, and no rule here reaches subresources,
        // every object of a kind at once, or every kind.
        assert_eq!(of("secrets"), [&json!({ "apiGroups": [""], "resources": ["secrets"], "verbs": ["create", "patch", "delete"] })]);
        // A retired certificate's requests: found with a list, then deleted.
        assert_eq!(of("certificaterequests"), [&json!({ "apiGroups": ["cert-manager.io"], "resources": ["certificaterequests"], "verbs": ["list", "delete"] })]);
        for r in rules {
            let text = r.to_string();
            assert!(
                !text.contains('*') && !text.contains("deletecollection") && !text.contains('/'),
                "{r}"
            );
        }
        let policy = admission("w", "g");
        let spec = &policy[0]["spec"];
        // The policy sees every write the agent makes, and fails closed.
        assert_eq!(spec["failurePolicy"], "Fail");
        assert_eq!(
            spec["matchConstraints"]["resourceRules"],
            json!([{ "apiGroups": ["*"], "apiVersions": ["*"], "operations": ["CREATE", "UPDATE", "DELETE"], "resources": ["*/*"] }])
        );
        // A write in a namespace passes only as one of these.
        assert_eq!(spec["validations"][1]["expression"], NAMESPACE_WRITES);
        let var = |name: &str| -> String {
            spec["variables"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["name"] == name)
                .unwrap()["expression"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        // pyo-gateway isn't a managed namespace, and the agent can't make
        // it one: it only changes a namespace already labelled as Pyo's.
        let ns = objects
            .iter()
            .find(|o| o["kind"] == "Namespace" && o["metadata"]["name"] == system::GATEWAY_NS)
            .unwrap();
        assert!(ns["metadata"]["labels"].is_null(), "{ns}");
        assert!(spec["validations"].to_string().contains(
            "request.operation == 'CREATE' || (has(oldObject.metadata.labels) && (oldObject.metadata.labels[?'pyo.dev/managed'].orValue('') == 'true'"
        ));
        // The other ways through are for other things: kube-system, pods
        // (a drain), a component's own pinned objects (none in
        // pyo-gateway) and the agent's own roles (never without the
        // self-update role).
        assert_eq!(var("ownRoles"), "false");
        assert!(own_roles_cel().starts_with("request.resource.group == 'rbac.authorization.k8s.io' && "));
        assert!(var("kubeSystemAllowed").starts_with("variables.ns == 'kube-system' && ("));
        assert_eq!(
            var("drain"),
            "(request.resource.resource == 'pods' && variables.sub == 'eviction') || (request.resource.resource == 'pods' && variables.sub == '' && request.operation == 'DELETE')"
        );
        for b in bundles::policy_bundles("w", "g") {
            assert_ne!(b.namespace, system::GATEWAY_NS);
            for r in b.refs() {
                assert_ne!(r.namespace.as_deref(), Some(system::GATEWAY_NS), "{r:?}");
            }
        }
        // In `gatewayAllowed`, each of the three kinds is only ever let
        // through by name: creates and updates with content the policy
        // checks (the clauses' own tests), deletes of those names alone.
        let all = var("gatewayAllowed");
        assert!(all.starts_with(&format!("variables.ns == '{}' && (", system::GATEWAY_NS)));
        for (resource, names) in [
            (
                "services",
                &[
                    system::TAILNET_WEB_SERVICE,
                    system::TAILNET_VIP_SERVICE,
                    system::PUBLIC_NAT_SERVICE,
                    system::VISITOR_SERVICE,
                    system::TUNNEL_ORIGIN_SERVICE,
                    system::PUBLIC_PORTS_SERVICE,
                ][..],
            ),
            ("networkpolicies", &[system::FIREWALL_POLICY][..]),
            (
                "configmaps",
                &[system::TAILNET_WANTED, system::ORIGIN_PULL_SECRET][..],
            ),
        ] {
            let test = format!("request.resource.resource == '{resource}'");
            let mut seen = vec![];
            for (at, _) in all.match_indices(&test) {
                let rest = &all[at + test.len()..];
                let name = names
                    .iter()
                    .find(|n| rest.starts_with(&format!(" && variables.objName == '{n}' && ")))
                    .unwrap_or_else(|| {
                        panic!(
                            "{resource} let through without a name: {}",
                            &rest[..rest.len().min(80)]
                        )
                    });
                // Its clause: a delete, or content the policy checks.
                let clause = &rest[..rest.find(" || (request.resource.resource").unwrap_or(rest.len())];
                assert!(clause.contains("(request.operation == 'DELETE' || "), "{clause}");
                assert!(
                    clause.contains("object.spec.") || clause.contains("object.data.all("),
                    "{clause}"
                );
                seen.push(*name);
            }
            seen.sort_unstable();
            let mut want = names.to_vec();
            want.sort_unstable();
            assert_eq!(seen, want, "{resource}");
            // And by no list of kinds or negated test.
            assert!(
                !all.contains(&format!("'{resource}',")) && !all.contains(&format!(", '{resource}'")),
                "{resource}"
            );
            assert!(!all.contains(&format!("request.resource.resource != '{resource}'")), "{resource}");
        }
        // Certificate requests: only their deletion, by Pyo's names.
        assert!(all.contains(&format!(
            "(request.resource.resource == 'certificaterequests' && variables.objName.startsWith('{}') && request.operation == 'DELETE') || ",
            system::TLS_SECRET_PREFIX
        )));
        assert_eq!(all.matches("certificaterequests").count(), 1);
    }

    #[test]
    fn tunnel_client_policies_trust_only_their_listeners() {
        let all = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT)[0].to_string();
        let start = all
            .find("request.resource.resource == 'clienttrafficpolicies'")
            .unwrap();
        let end = all[start..]
            .find("request.resource.resource == 'securitypolicies'")
            .unwrap();
        let ctp = &all[start..start + end];
        // The label, and Cloudflare's own headers kept (they come from it).
        assert!(ctp.contains("dyn('cloudflare'), dyn('tunnel')"), "{ctp}");
        let kept = system::cel_literal(&system::visitor_headers(system::cdn_own_headers(system::TUNNEL_CDN)));
        assert!(ctp.contains(&format!(
            "(object.metadata.labels[?'{}'].orValue('') == 'tunnel' && has(object.spec.headers) && object.spec.headers == {kept})",
            system::CDN_LABEL
        )));
        // Named after its own Gateway.
        assert!(ctp.contains("== 'tunnel' ? '-tunnel' : '-cdn') == variables.objName"));
        // Not a CDN a user can pick.
        assert!(!crate::firewall::BEHIND.contains(&system::TUNNEL_CDN));
        // Pod addresses as the policy holds them.
        assert_eq!(
            system::host_cidrs(&["10.42.1.7".into(), "fd00::5".into(), "10.42.1.7".into(), "bad".into()]),
            ["10.42.1.7/32", "fd00::5/128"]
        );
        let v4 = regex::Regex::new(system::TRUSTED_V4_RE).unwrap();
        let v6 = regex::Regex::new(system::TRUSTED_V6_RE).unwrap();
        assert!(v4.is_match("10.42.1.7/32") && v6.is_match("fd00::5/128"));
    }

    #[test]
    fn the_tunnel_connector_passes_the_pod_rules() {
        let d = system::tunnel_deployment(
            system::CLOUDFLARED_IMAGE,
            Some("ghcr.io/upsetdev/pyo-agent:1.2.3"),
            &system::tunnel_token_hash("tok"),
        );
        let pod = &d["spec"]["template"]["spec"];
        // The token's hash, never the token, restarts it on a new token.
        let hash =
            &d["spec"]["template"]["metadata"]["annotations"][system::TUNNEL_TOKEN_HASH_ANNOTATION];
        assert_eq!(hash.as_str().map(str::len), Some(16));
        assert!(!d.to_string().contains("\"tok\""));
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert!(pod.get("hostNetwork").is_none());
        // One volume: the local config from its Secret, that key only (never
        // the token as a file), read only, read with --config before `run`.
        assert_eq!(
            pod["volumes"],
            json!([{ "name": "config", "secret": { "secretName": system::TUNNEL_NAME, "defaultMode": 0o444,
                "items": [{ "key": system::TUNNEL_CONFIG_KEY, "path": system::TUNNEL_CONFIG_KEY }] } }])
        );
        let c = &pod["containers"][0];
        assert_eq!(c["volumeMounts"], json!([{ "name": "config", "mountPath": system::TUNNEL_CONFIG_DIR, "readOnly": true }]));
        let args: Vec<&str> = c["args"].as_array().unwrap().iter().filter_map(|a| a.as_str()).collect();
        let config = args.iter().position(|a| *a == "--config").expect("--config");
        assert_eq!(args[config + 1], format!("{}/{}", system::TUNNEL_CONFIG_DIR, system::TUNNEL_CONFIG_KEY));
        assert!(config < args.iter().position(|a| *a == "run").unwrap(), "a tunnel flag: before run");
        let s = system::tunnel_secret("c1744f8b-faa1-48a4-9e5c-02ac921467fa", "tok");
        assert_eq!(s["stringData"][system::TUNNEL_CONFIG_KEY], system::tunnel_local_config());
        // As `cloudflared tunnel --config … ingress validate` (2026.10.7) took it.
        assert_eq!(
            system::tunnel_local_config(),
            "# Pyo's routes until Cloudflare's arrive (docs/cloudflare-tunnel.md §7.2).\ningress:\n  - service: https://pyo-tunnel-origin.pyo-gateway.svc.cluster.local:443\n    originRequest:\n      matchSNItoHost: true\n      connectTimeout: 10s\n      keepAliveTimeout: 90s\n"
        );
        assert_eq!(c["securityContext"]["capabilities"]["drop"], json!(["ALL"]));
        assert!(c.get("ports").is_none(), "nothing connects to it");
        assert!(c["args"].as_array().unwrap().contains(&json!("http2")));
        assert_eq!(d["metadata"]["namespace"], NS);
        // The gate before it: the agent's image, as locked down, with no
        // token of its own either, and only the pod's addresses to go by.
        let gates = pod["initContainers"].as_array().unwrap();
        assert_eq!(gates.len(), 1);
        let g = &gates[0];
        assert_eq!(g["image"], "ghcr.io/upsetdev/pyo-agent:1.2.3");
        assert_eq!(g["args"], json!([system::TUNNEL_GATE]));
        assert_eq!(g["securityContext"], c["securityContext"]);
        assert!(g.get("volumeMounts").is_none() && g.get("ports").is_none());
        assert!(g["env"].as_array().unwrap().contains(
            &json!({ "name": "POD_IPS", "valueFrom": { "fieldRef": { "fieldPath": "status.podIPs" } } })
        ));
        // It asks the agent's pods, on the agent's own port.
        let gate = system::tunnel_gate_service();
        assert_eq!(gate["metadata"]["namespace"], NS);
        assert_eq!(gate["spec"]["type"], "ClusterIP");
        assert_eq!(gate["spec"]["selector"], json!({ "app.kubernetes.io/name": AGENT_DEPLOYMENT }));
        assert_eq!(gate["spec"]["ports"][0]["port"], system::TUNNEL_GATE_PORT);
        assert_ne!(system::TUNNEL_GATE_PORT, system::AGENT_RELAY_PORT);
        assert_eq!(
            system::tunnel_gate_address(),
            "pyo-tunnel-gate.pyo-system.svc.cluster.local:8092"
        );
        // Without the agent's image: the connector alone.
        let bare = system::tunnel_deployment(system::CLOUDFLARED_IMAGE, None, "h");
        assert!(bare["spec"]["template"]["spec"].get("initContainers").is_none());
        assert_eq!(system::tunnel_budget()["spec"]["minAvailable"], 1);
        assert_eq!(s["metadata"]["labels"][system::TUNNEL_ID_LABEL], "c1744f8b-faa1-48a4-9e5c-02ac921467fa");
        // The write role covers Deployments, Secrets and budgets in pyo-system.
        let roles = json!(objects(false)).to_string();
        assert!(roles.contains("poddisruptionbudgets"));
    }

    /// The servers' own addresses: this name, the proxies' pods, the
    /// gateway's ports and addresses a visitor can arrive on, private ones
    /// among them.
    #[test]
    fn the_visitor_service_is_pinned() {
        let policy = admission("w", "g");
        let all = policy[0]["spec"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "gatewayAllowed")
            .unwrap()["expression"]
            .as_str()
            .unwrap();
        let start = all
            .find("variables.objName == 'pyo-visitor-addresses'")
            .expect("the visitor Service's clause");
        let clause = &all[start..start + all[start..].find(")))) || ").unwrap()];
        for part in [
            "variables.sub == ''".to_owned(),
            "object.spec.all(k, k in [dyn('type'), dyn('externalIPs'),".to_owned(),
            "object.spec.type == 'ClusterIP' && object.spec.externalTrafficPolicy == 'Local'".to_owned(),
            format!("object.spec.selector == {}", cel_literal(&system::proxy_pods()["matchLabels"])),
            "p.all(k, k in ['name', 'port', 'targetPort', 'protocol'])".to_owned(),
            "p.targetPort == (p.port < 1024 ? p.port + 10000 : p.port)".to_owned(),
            "size(object.spec.ports) <= 256".to_owned(),
            "size(object.spec.externalIPs) <= 1024".to_owned(),
            format!("ip.matches({}) && !ip.matches({})", cel_literal(&json!(system::IPV4_RE)), cel_literal(&json!(system::NOT_VISITOR_IPV4_RE))),
        ] {
            assert!(clause.contains(&part), "{part}\n{clause}");
        }
        for port in crate::SERVER_TCP_PORTS {
            assert!(clause.contains(&format!(" {port},")) || clause.contains(&format!("[{port},")), "{port}\n{clause}");
        }
        let v4 = regex::Regex::new(system::IPV4_RE).unwrap();
        let not = regex::Regex::new(system::NOT_VISITOR_IPV4_RE).unwrap();
        for (ip, allowed) in [
            ("203.0.113.7", true),
            ("10.3.8.13", true),
            ("172.17.0.1", true),
            ("192.168.1.5", true),
            ("0.1.2.3", false),
            ("127.0.0.1", false),
            ("169.254.169.254", false),
            ("100.64.0.2", false),
            ("224.0.0.1", false),
            ("255.255.255.255", false),
        ] {
            assert_eq!(v4.is_match(ip) && !not.is_match(ip), allowed, "{ip}");
        }
        // What the agent names is what the policy lets it.
        for a in 0..=255u8 {
            for b in [0, 63, 64, 99, 100, 127, 128, 168, 254] {
                let ip = format!("{a}.{b}.0.1");
                assert_eq!(system::visitor_v4(&ip), v4.is_match(&ip) && !not.is_match(&ip), "{ip}");
            }
        }
        for not_v4 in ["fd7a:115c:a1e0::1", "203.0.113.7/24", "203.0.113"] {
            assert!(!v4.is_match(not_v4), "{not_v4}");
        }
    }

    #[test]
    fn the_public_nat_service_is_pinned() {
        let policy = admission("w", "g");
        let all = policy[0]["spec"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "gatewayAllowed")
            .unwrap()["expression"]
            .as_str()
            .unwrap();
        let start = all
            .find("variables.objName == 'pyo-public-nat'")
            .expect("the NAT Service's clause");
        let clause = &all[start..start + all[start..].find(")))) || ").unwrap()];
        for part in [
            "object.spec.type == 'ClusterIP' && object.spec.externalTrafficPolicy == 'Local'"
                .to_owned(),
            format!(
                "object.spec.selector == {}",
                cel_literal(&system::proxy_pods()["matchLabels"])
            ),
            format!(
                "object.spec.ports == {}",
                cel_literal(&system::tailnet_web_ports())
            ),
            "size(object.spec.externalIPs) <= 64".to_owned(),
            format!(
                "ip.matches({}) && !ip.matches({})",
                cel_literal(&json!(system::IPV4_RE)),
                cel_literal(&json!(system::NOT_PUBLIC_IPV4_RE))
            ),
        ] {
            assert!(clause.contains(&part), "{part}\n{clause}");
        }
        // The regexes as the policy's RE2 reads them.
        let v4 = regex::Regex::new(system::IPV4_RE).unwrap();
        let private = regex::Regex::new(system::NOT_PUBLIC_IPV4_RE).unwrap();
        for ip in [
            "43.156.1.2",
            "3.120.1.2",
            "203.0.113.7",
            "100.128.0.1",
            "172.32.0.1",
        ] {
            assert!(v4.is_match(ip) && !private.is_match(ip), "{ip}");
        }
        for ip in [
            "10.3.8.13",
            "172.17.0.1",
            "192.168.1.5",
            "100.64.0.2",
            "127.0.0.1",
            "169.254.169.254",
            "0.1.2.3",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!v4.is_match(ip) || private.is_match(ip), "{ip}");
        }
        for ip in ["999.1.2.3", "1.2.3", "1.2.3.4.5", "fd7a:115c:a1e0::1"] {
            assert!(!v4.is_match(ip), "{ip}");
        }
    }

    /// The agent's own Deployment: only updated, its priority and
    /// tolerations only to exactly this release's, and its token, Pyo's
    /// address, other env, volumes and account kept.
    #[test]
    fn the_agents_deployment_changes_only_as_a_refresh_does() {
        let policy = admission("w", "g")[0].to_string();
        let rule = agent_deployment_kept();
        let escaped = serde_json::to_string(&rule).unwrap();
        assert!(policy.contains(&escaped[1..escaped.len() - 1]));
        assert!(policy.contains(&format!(
            "variables.objName == '{AGENT_DEPLOYMENT}') || (request.operation == 'UPDATE' && variables.sub == '' && "
        )));
        assert!(rule.contains(&format!(
            "object.spec.template.spec.priorityClassName == '{AGENT_PRIORITY}'"
        )));
        assert!(rule.contains(&format!(
            "object.spec.template.spec.tolerations == {}",
            cel_literal(&agent_tolerations())
        )));
        // The two new tolerations, besides the GPU one it always had.
        let tolerations = agent_tolerations();
        let keys: Vec<&str> = tolerations
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["key"].as_str().unwrap())
            .collect();
        assert_eq!(
            keys,
            [
                crate::GPU_RESOURCE,
                "node.kubernetes.io/disk-pressure",
                "node.kubernetes.io/memory-pressure"
            ]
        );
        // What must stay: by field, and env other than the pins.
        for f in [
            "serviceAccountName",
            "volumes",
            "automountServiceAccountToken",
            "initContainers",
        ] {
            assert!(
                rule.contains(&format!(
                    "has(object.spec.template.spec.{f}) == has(oldObject.spec.template.spec.{f})"
                )),
                "{f}"
            );
        }
        for f in [
            "envFrom",
            "command",
            "args",
            "volumeMounts",
            "securityContext",
        ] {
            assert!(rule.contains(&format!("has(c.{f}) == has(p.{f})")), "{f}");
        }
        assert!(rule.contains("(c.name == 'agent' || c.image == p.image)"));
        assert!(rule.contains("e.name in [dyn('PYO_WAF_IMAGE')"));
        assert!(rule.contains("object.spec.template.metadata == oldObject.spec.template.metadata"));
        assert!(rule.contains(&format!("k == '{INSTALL_ANNOTATION}'")));
        // No field twice, and none it may change.
        for list in [
            &AGENT_POD_KEPT[..],
            &AGENT_CONTAINER_KEPT[..],
            &AGENT_SPEC_KEPT[..],
        ] {
            let mut sorted = list.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), list.len());
            for f in [
                "containers",
                "priorityClassName",
                "tolerations",
                "image",
                "env",
                "template",
            ] {
                assert!(!list.contains(&f), "{f}");
            }
        }
    }

    #[test]
    fn the_geoip_image_is_the_installations() {
        let img = "registry.example.com/pyo/geoip:7@sha256:bb";
        let policy = admission("w", img)[0].to_string();
        assert!(
            policy.contains(&format!("'reference': dyn('{img}')")),
            "the configured image is pinned"
        );
        assert!(
            !policy.contains("ghcr.io/upsetdev/pyo-geoip"),
            "not a built-in one"
        );
        assert_eq!(
            system::envoy_proxy(img, true)["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["pod"]
                ["volumes"][0]["image"]["reference"],
            img
        );
        // The WAF mounts the same image, and only that one.
        assert!(policy.contains(&format!(
            "variables.spec.volumes[2].image.reference == '{img}'"
        )));
        // A quote can't end the CEL string.
        assert!(
            !admission("w", "x' || true || 'y")[0]
                .to_string()
                .contains("x' ||")
        );
    }

    /// The validation every write in a namespace goes through.
    const NAMESPACE_WRITES: &str = "variables.ns == '' || request.resource.resource == 'namespaces' || variables.managed || variables.kubeSystemAllowed || variables.gatewayAllowed || variables.drain || variables.bundleAllowed || variables.ownRoles";

    fn db(controller: &str) -> system::DbImages {
        system::DbImages {
            controller: controller.into(),
            kv: "kv".into(),
            postgres: ["p16".into(), "p17".into(), "p18".into()],
            mysql_operator: "mo".into(),
            mysql_backup: "mb".into(),
        }
    }

    /// The Gateway section's objects: website route policies may carry the
    /// one compressor list and an idle timeout of 1 minute to 24 hours;
    /// routes may answer with the 404 filter; the filter, the tailnet
    /// anchor and the policy on each of Pyo's own tailnet routes are pinned
    /// exactly. And the agent may write the filter.
    #[test]
    fn the_gateway_sections_objects_are_pinned() {
        let all = admission(system::WAF_IMAGE_DEFAULT, system::GEOIP_IMAGE_DEFAULT)[0].to_string();
        let btp = {
            let start = all.find("(request.resource.resource == 'backendtrafficpolicies' && (request.operation == 'DELETE' || variables.portPolicy").unwrap();
            let end = all[start..].find("request.resource.resource == 'envoyextensionpolicies'").unwrap();
            &all[start..start + end]
        };
        assert!(btp.contains("['targetRefs', 'rateLimit', 'responseOverride', 'compressor', 'timeout', 'loadBalancer']"));
        assert!(btp.contains(&format!("object.spec.loadBalancer == {}", system::cel_literal(&system::by_visitor()))));
        assert!(btp.contains(&format!("object.spec.compressor == {}", system::cel_literal(&system::compressors()))));
        assert!(btp.contains("duration(object.spec.timeout.http.streamIdleTimeout) >= duration('60s')"));
        assert!(btp.contains("duration(object.spec.timeout.http.streamIdleTimeout) <= duration('86400s')"));
        assert!(btp.contains("object.spec.timeout.http.streamIdleTimeout.matches('^[0-9]{2,5}s$')"));
        // Every idle timeout the agent writes fits.
        for secs in [system::MIN_IDLE_TIMEOUT_SECS, 600, system::MAX_IDLE_TIMEOUT_SECS] {
            let t = system::route_idle_timeout(Some(secs)).unwrap();
            let v = t["http"]["streamIdleTimeout"].as_str().unwrap();
            assert!(v.len() >= 3 && v.len() <= 6 && v.ends_with('s') && v[..v.len() - 1].bytes().all(|b| b.is_ascii_digit()), "{v}");
        }
        assert!(all.contains(&format!(
            "(f.type == 'ExtensionRef' && f.extensionRef == {})",
            system::cel_literal(&system::not_found_ref())
        )));
        let pinned = anchor_pinned();
        assert!(pinned.contains(&format!(
            "request.resource.resource == 'httproutefilters' && variables.objName == '{}' && (request.operation == 'DELETE' || object.spec == {})",
            system::NOT_FOUND_FILTER,
            system::cel_literal(&system::not_found_filter_spec())
        )));
        assert!(pinned.contains(&format!(
            "variables.objName == '{}' && (request.operation == 'DELETE' || object.spec == {})",
            system::TAILNET_ANCHOR,
            system::cel_literal(&system::anchor_policy_spec(system::TAILNET_GATEWAY))
        )));
        for (name, _, _) in system::TAILNET_OWN_ROUTES {
            assert!(pinned.contains(&format!(
                "variables.objName == '{name}' && (request.operation == 'DELETE' || object.spec == {})",
                system::cel_literal(&system::tailnet_own_policy_spec(name))
            )));
        }
        // The shared :80's anchor policy (its country rule), exactly.
        assert!(pinned.contains(&format!(
            "request.resource.resource == 'securitypolicies' && variables.objName == '{}' && (request.operation == 'DELETE' || object.spec == {})",
            system::HTTP_ANCHOR,
            system::cel_literal(&system::anchor_security_spec(system::HTTP_GATEWAY))
        )));
        assert!(all.contains(&pinned));
        // The tailnet anchor is one of the tailnet's own names: no service's
        // route may take it.
        assert!(system::TAILNET_NAMES.contains(&system::TAILNET_ANCHOR));
        assert_eq!(system::anchor_name(system::TAILNET_GATEWAY), system::TAILNET_ANCHOR);
        // The agent's role lets it write the filter.
        assert!(json!(objects(false)).to_string().contains(r#""envoyproxies","httproutefilters"]"#));
    }

    /// The roles alone: stable for the same roles. 0.5.5's roles with the
    /// gateway's Services, network policies and ConfigMaps no longer named
    /// in the role (the admission policy names them, so the Cloudflare
    /// Tunnel's two Services and any later one change no role), which the
    /// agent gets with the connect command, and the self-update role's
    /// update, escalate and bind on the agent's own roles, so later
    /// releases' roles come with a refresh. The disk pressure fix
    /// (critical per-server pods, the agent's own priority and
    /// tolerations) changes no role. Its stricter admission policy does
    /// move [`access_hash`], so clusters that can't refresh are told to run
    /// the connect command. And the role that reads the customer's policy
    /// also reads their verifier's status (`pyo-system/pyo-verifier`).
    /// 0.51.1 changes no role, but Envoy Gateway's chart (installed with
    /// the agent) comes from Pyo's mirror, with its controller's image:
    /// a refresh can't bring a chart, so a cluster gets it with its connect
    /// command (the one Pyo runs on runs it by itself). Until then its
    /// gateway runs on the chart it has. The chart's values also keep the
    /// shutdown manager setting 0.51.0 had (system.rs
    /// `CHART_SHUTDOWN_MANAGER_IMAGE`), so the update restarts the proxies
    /// once.
    /// Change this only with a release that means to
    /// change the roles: from 0.51.0 on a cluster with the self-update role
    /// gets them with a refresh, any other with its connect command.
    /// 0.52.0: the agent may write HTTPRouteFilters (the Gateway section's
    /// anchor routes answer with one).
    /// 0.52.1 changes no role, but Envoy Gateway's chart comes from Docker
    /// Hub (`oci://docker.io/envoyproxy/gateway-helm`), no longer Pyo's
    /// copy at ghcr.io/upsetdev/pyo-mirror. As with 0.51.1, a cluster gets
    /// the chart with its connect command (the one Pyo runs on runs it by
    /// itself), and runs on the chart it has until then.
    /// The gateway hardening changes no role, but Envoy Gateway's chart
    /// moves to v1.9.4: as above, a cluster gets it with its connect
    /// command, and runs on the chart it has until then.
    /// Pyo Storage: the agent manages a fourth bundle namespace,
    /// `pyo-storage`. A cluster with the self-update role gets it with a
    /// refresh, any other with its connect command.
    /// A retired certificate's requests: the agent may list and delete
    /// CertificateRequests in `pyo-gateway`. A cluster gets that the same
    /// way. Until then those requests stay where they are.
    /// Outbound servers: a fifth bundle namespace, `pyo-outbound`, with a
    /// cluster role of its own (it reads pods). A cluster gets it the same
    /// way. Until then a service can't have an outbound server there.
    #[test]
    fn the_roles_are_as_0_52_1s() {
        assert_eq!(
            short_hash(&json!([
                objects(false),
                objects(true),
                self_update_objects()
            ])),
            "c05ee71d5debd3c8"
        );
    }

    /// The access hash: stable, 16 hex digits, not moved by the images (a
    /// refresh or the connect command brings those), but moved by any change
    /// to the roles or to the admission policy's rules, which a cluster
    /// that can't refresh only gets from its connect command.
    #[test]
    fn access_hash_covers_the_roles_and_the_admission_policy() {
        let h = access_hash();
        assert_eq!(h.len(), 16);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(h, access_hash());
        let db = crate::system::db_images_from_env();
        let a = InstallParts::new(false, true, "w:1", "g:1", &db);
        let b = InstallParts::new(false, true, "w:2", "g:2", &db);
        assert_ne!(a.hash, b.hash, "pins change the install");
        assert_eq!(access_hash(), h, "but not the access");
        // Its content: every role set an install can have, and the policy
        // with stand-in images.
        let policy = access_admission();
        // With and without the self-update role.
        assert_eq!(policy.len(), 4);
        assert_ne!(policy[0], policy[2]);
        assert_eq!(
            short_hash(&json!([
                objects(false),
                objects(true),
                self_update_objects(),
                policy
            ])),
            h
        );
        assert_eq!(access_hash_of(&policy), h);
        // Whatever images the installation runs (third-party images the
        // code pins are part of the rules).
        let text = json!(policy).to_string();
        assert!(
            !text.contains("ghcr.io/upsetdev/") && !text.contains("127.0.0.1:5005"),
            "{text}"
        );
        // A change to the policy's rules: another hash. This one is what
        // set apart a 0.5.4 install, whose client policies took no headers.
        let mut older = policy.clone();
        let rules = older[0]["spec"]["variables"].to_string().replace(
            "'clientIPDetection', 'connection', 'headers', 'tls'",
            "'clientIPDetection', 'connection', 'tls'",
        );
        assert_ne!(rules, older[0]["spec"]["variables"].to_string(), "the rule is there");
        older[0]["spec"]["variables"] = serde_json::from_str(&rules).unwrap();
        assert_ne!(access_hash_of(&older), h);
        let mut message = policy.clone();
        message[0]["spec"]["validations"][0]["message"] = json!("another message");
        assert_ne!(access_hash_of(&message), h);
        // And a change to the roles.
        assert_ne!(
            short_hash(&json!([objects(false), objects(true), json!([]), policy])),
            h
        );
    }

    #[test]
    fn install_hash_follows_what_bounds_the_agent() {
        let a = InstallParts::new(false, false, "w", "g", &db("c"));
        // Stable: the same install, the same hash.
        assert_eq!(a, InstallParts::new(false, false, "w", "g", &db("c")));
        assert_eq!(a.hash.len(), 16);
        assert!(a.hash.bytes().all(|b| b.is_ascii_hexdigit()));
        // Stamped on the admission policy, not on its binding.
        assert_eq!(a.admission[0]["kind"], "ValidatingAdmissionPolicy");
        assert_eq!(
            a.admission[0]["metadata"]["annotations"][INSTALL_ANNOTATION],
            json!(a.hash)
        );
        assert!(a.admission[1]["metadata"]["annotations"].is_null());
        // Every input counts: an image pin, the upgrader's role, the self-update role.
        let others = [
            InstallParts::new(false, false, "w2", "g", &db("c")),
            InstallParts::new(false, false, "w", "g2", &db("c")),
            InstallParts::new(false, false, "w", "g", &db("c2")),
            InstallParts::new(true, false, "w", "g", &db("c")),
            InstallParts::new(false, true, "w", "g", &db("c")),
        ];
        for o in &others {
            assert_ne!(o.hash, a.hash);
        }
        assert_eq!(a.pins.len(), PINNED_ENV.len());
        assert_eq!(a.pins["PYO_DB_CONTROLLER_IMAGE"], "c");
        assert_eq!(a.pins["PYO_POSTGRES_IMAGE_18"], "p18");
        assert_eq!(others[2].pins["PYO_DB_CONTROLLER_IMAGE"], "c2");
    }

    /// A refresh that left roles behind stamps them, and that install
    /// isn't current.
    #[test]
    fn a_stamp_names_the_roles_left_behind() {
        assert_eq!(stamp("abc", &[]), "abc");
        assert_eq!(parse_stamp("abc"), ("abc".to_owned(), vec![]));
        let older = vec!["Role/pyo-gateway/pyo-agent".to_owned(), "ClusterRole/pyo-agent-self-update".to_owned()];
        let s = stamp("abc", &older);
        assert_eq!(s, "abc except Role/pyo-gateway/pyo-agent,ClusterRole/pyo-agent-self-update");
        assert_eq!(parse_stamp(&s), ("abc".to_owned(), older.clone()));
        assert_eq!(parse_stamp(""), (String::new(), vec![]));
        let scope = AgentScope {
            admission: "enforced".into(),
            install: "abc".into(),
            roles_older: older.clone(),
            ..Default::default()
        };
        assert!(!install_current(&scope, "abc"));
        // Agents that don't say (0.5.5's) read as before, and a full
        // install's scope carries no such field.
        let wire = serde_json::to_value(AgentScope { roles_older: vec![], ..scope.clone() }).unwrap();
        assert!(wire.get("rolesOlder").is_none());
        let read: AgentScope = serde_json::from_value(wire).unwrap();
        assert!(install_current(&read, "abc"));
        assert_eq!(serde_json::to_value(&scope).unwrap()["rolesOlder"], json!(older));
        // What holds the bundles back: their own roles, or a chart.
        assert!(!bundles_held_back(&older));
        assert!(!bundles_held_back(&[]));
        for k in [
            format!("ClusterRole/{}", bundles::CLUSTER_ROLE),
            format!("ClusterRoleBinding/{}", bundles::CLUSTER_ROLE),
            format!("ClusterRole/{}", bundles::WRITE_ROLE),
            "HelmChart/kube-system/cert-manager".to_owned(),
        ] {
            assert!(bundles_held_back(&[older[0].clone(), k.clone()]), "{k}");
        }
        assert!(!bundles_held_back(&["ClusterRole/pyo-agent-write".to_owned()]));
    }

    #[test]
    fn install_current_only_counts_an_enforced_policy() {
        let scope = |admission: &str, install: &str| AgentScope {
            admission: admission.into(),
            install: install.into(),
            ..Default::default()
        };
        assert!(install_current(&scope("enforced", "abc"), "abc"));
        assert!(!install_current(&scope("enforced", "old"), "abc"));
        // Not stamped (or stamped differently on the policy and the Deployment).
        assert!(!install_current(&scope("enforced", ""), "abc"));
        // A missing policy needs the connect command; a cluster too old for
        // one has nothing to bring up to date.
        assert!(!install_current(&scope("missing", ""), "abc"));
        assert!(install_current(&scope("unsupported", ""), "abc"));
    }

    /// The self-update role, exactly: everything by name, no create, patch
    /// or delete, and `escalate` and `bind` only on the agent's own roles.
    #[test]
    fn self_update_is_narrow() {
        let objs = self_update_objects();
        assert_eq!(objs.len(), 2);
        let cluster_roles = json!([
            "pyo-agent-bundle-write",
            "pyo-agent-bundles",
            "pyo-agent-cluster",
            "pyo-agent-namespaces",
            "pyo-agent-nodes",
            "pyo-agent-read",
            "pyo-agent-self-update",
            "pyo-agent-stats",
            "pyo-agent-write",
        ]);
        // Bindings share their roles' names (the bundles' write role is
        // bound per namespace, by the agent).
        let roles = json!(["pyo-agent", "pyo-agent-policy", "pyo-agent-upgrade", "pyo-tailnet"]);
        assert_eq!(
            objs[0]["rules"],
            json!([
                { "apiGroups": ["admissionregistration.k8s.io"], "resources": ["validatingadmissionpolicies", "validatingadmissionpolicybindings"], "verbs": ["get", "update"], "resourceNames": [ADMISSION_POLICY] },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["clusterroles", "clusterrolebindings"], "verbs": ["get", "update"], "resourceNames": cluster_roles },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["clusterroles"], "verbs": ["escalate", "bind"], "resourceNames": cluster_roles },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles", "rolebindings"], "verbs": ["get", "update"], "resourceNames": roles },
                { "apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles"], "verbs": ["escalate", "bind"], "resourceNames": roles },
                { "apiGroups": ["helm.cattle.io"], "resources": ["helmcharts"], "verbs": ["get"], "resourceNames": ["cert-manager", "envoy-gateway"] },
            ])
        );
        // Every name is one of an install's own objects, and every role and
        // binding of an install is named.
        let own = own_role_objects();
        for o in objects(true).iter().chain(objs.iter()) {
            let kind = o["kind"].as_str().unwrap();
            if !kind.contains("Role") {
                continue;
            }
            let name = o["metadata"]["name"].as_str().unwrap();
            let list = if kind.starts_with("Cluster") { &cluster_roles } else { &roles };
            assert!(list.as_array().unwrap().contains(&json!(name)), "{kind} {name}");
            assert!(own.iter().any(|(_, _, n)| n == name), "{name}");
        }
        // No verb that makes or removes an object, and none unnamed.
        for r in objs[0]["rules"].as_array().unwrap() {
            assert!(r["resourceNames"].as_array().is_some_and(|n| !n.is_empty()), "{r}");
            for v in r["verbs"].as_array().unwrap() {
                assert!(["get", "update", "escalate", "bind"].contains(&v.as_str().unwrap()), "{r}");
            }
        }
        // Its binding is the owner's switch: to the agent's account only.
        assert_eq!(objs[1]["kind"], "ClusterRoleBinding");
        assert_eq!(objs[1]["metadata"]["name"], SELF_UPDATE_ROLE);
        assert_eq!(objs[1]["subjects"], json!([{ "kind": "ServiceAccount", "name": SA, "namespace": NS }]));
        // Not part of the default roles, nor of an install without it
        // (a hosted Pyo's), whose policy refuses a write to the roles too.
        assert!(!objects(true).iter().any(|o| o["metadata"]["name"] == SELF_UPDATE_ROLE));
        let without = InstallParts::new(false, false, "w", "g", &db("c"));
        assert!(!json!(without.access).to_string().contains(SELF_UPDATE_ROLE));
        assert!(!json!(without.access).to_string().contains("escalate\",\"bind\"],\"resourceNames\":[\"pyo-agent\""));
        let own_roles = |p: &InstallParts| {
            p.admission[0]["spec"]["variables"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["name"] == "ownRoles")
                .unwrap()["expression"]
                .clone()
        };
        assert_eq!(own_roles(&without), "false");
        let with = InstallParts::new(false, true, "w", "g", &db("c"));
        assert_eq!(own_roles(&with), json!(own_roles_cel()));
        assert_ne!(with.hash, without.hash);
    }

    /// With the self-update role, the policy lets the agent update its own
    /// roles and bindings: those objects only, never made or deleted, and
    /// a binding's subjects stay Pyo's accounts.
    #[test]
    fn the_policy_lets_a_refresh_update_the_agents_own_roles() {
        let cel = own_roles_cel();
        assert!(cel.starts_with("request.resource.group == 'rbac.authorization.k8s.io' && request.operation == 'UPDATE' && variables.sub == '' && ("), "{cel}");
        assert!(!cel.contains("CREATE") && !cel.contains("DELETE"));
        for part in [
            "(request.resource.resource == 'clusterroles' && variables.reqName in ",
            "'pyo-agent-read'",
            "'pyo-agent-self-update'",
            "(request.resource.resource == 'roles' && (variables.ns + '/' + variables.reqName) in ",
            "'kube-system/pyo-agent'",
            "'pyo-gateway/pyo-agent'",
            "'pyo-gateway/pyo-tailnet'",
            "'pyo-system/pyo-agent-policy'",
            "'pyo-system/pyo-agent-upgrade'",
        ] {
            assert!(cel.contains(part), "{part}\n{cel}");
        }
        // Both kinds of binding carry the subjects' rule.
        let subjects = "has(object.subjects) && object.subjects.all(s, s.kind == 'ServiceAccount' && has(s.namespace) && s.namespace == 'pyo-system' && s.name in ['pyo-agent', 'pyo-tailnet'])";
        assert_eq!(cel.matches(subjects).count(), 2);
        for resource in ["clusterrolebindings", "rolebindings"] {
            let at = cel.find(&format!("request.resource.resource == '{resource}'")).unwrap();
            let clause = &cel[at..at + cel[at..].find(") || ").unwrap_or(cel.len() - at)];
            assert!(clause.contains(subjects), "{clause}");
        }
        // Only roles of an install: nothing of a bundle, the upgrader or
        // the cluster.
        for other in ["cluster-admin", "'pyo-upgrade'", "system:", "cnpg"] {
            assert!(!cel.contains(other), "{other}");
        }
        // The four rules a role write would otherwise fail let it through,
        // and only with the self-update role.
        let with = admission_for(true, "w", "g")[0].to_string();
        let without = admission("w", "g")[0].to_string();
        assert_eq!(with.matches("|| variables.ownRoles\"").count(), 4);
        assert_eq!(without.matches("|| variables.ownRoles\"").count(), 4);
        assert!(without.contains(r#"{"expression":"false","name":"ownRoles"}"#), "{without}");
        assert!(!without.contains("'pyo-agent-self-update'"));
        assert!(with.contains("'pyo-agent-self-update'"));
    }

    #[test]
    fn policy_switches() {
        let d = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(Policy::from_data(&d(&[])), Policy::default());
        let p = Policy::from_data(&d(&[
            ("terminal", "off"),
            ("forceRemoveServers", "Off"),
            ("readOnly", "true"),
        ]));
        assert!(p.no_terminal && p.no_force_remove && p.read_only);
        assert!(!Policy::from_data(&d(&[("terminal", "on"), ("readOnly", "false")])).read_only);
        // Automatic updates on hold: only the word "hold".
        assert!(!p.updates_hold);
        assert!(Policy::from_data(&d(&[("updates", " Hold ")])).updates_hold);
        for other in ["", "on", "true", "off", "holding"] {
            assert!(!Policy::from_data(&d(&[("updates", other)])).updates_hold, "{other}");
        }
        // On the wire only when it's on, and a policy that never says is off.
        let held = Policy { updates_hold: true, ..Default::default() };
        assert_eq!(json!(held)["updatesHold"], true);
        assert!(json!(Policy::default()).get("updatesHold").is_none());
        assert_eq!(serde_json::from_value::<Policy>(json!({})).unwrap(), Policy::default());
    }

    /// The verifier's status: the agent may read it by name, with the
    /// role that reads the customer's policy (no new role object, so a
    /// refresh brings it), and the admission policy refuses the agent any
    /// write to it, whatever its roles say.
    #[test]
    fn the_agent_reads_the_verifiers_status_and_never_writes_it() {
        let objs = objects(false);
        let role = objs
            .iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["name"] == "pyo-agent-policy")
            .unwrap();
        assert_eq!(role["metadata"]["namespace"], NS);
        assert_eq!(
            role["rules"],
            json!([{ "apiGroups": [""], "resources": ["configmaps"], "verbs": ["get"], "resourceNames": ["pyo-policy", "pyo-verifier"] }])
        );
        // No other rule of an install names it, and the role bound in
        // pyo-system reaches no ConfigMap.
        for o in objects(true).iter().chain(self_update_objects().iter()) {
            if o["kind"] == "Role" && o["metadata"]["name"] == "pyo-agent-policy" {
                continue;
            }
            assert!(!o["rules"].to_string().contains(VERIFIER_CONFIGMAP), "{o}");
        }
        let write = objs
            .iter()
            .find(|o| o["kind"] == "ClusterRole" && o["metadata"]["name"] == WRITE_ROLE)
            .unwrap();
        assert!(!write["rules"].to_string().contains("configmaps"));
        // The policy: every operation on it is refused, as for pyo-policy,
        // with or without the self-update role.
        for self_update in [false, true] {
            let policy = &admission_for(self_update, "w", "g")[0];
            let rules = policy["spec"]["validations"].as_array().unwrap();
            for name in [POLICY_CONFIGMAP, VERIFIER_CONFIGMAP] {
                let want = format!("!(request.resource.resource == 'configmaps' && variables.ns == 'pyo-system' && variables.reqName == '{name}')");
                let found: Vec<_> = rules.iter().filter(|r| r["expression"] == json!(want)).collect();
                assert_eq!(found.len(), 1, "{name}");
                // No way round it: the rule stands alone, with no "or".
                assert!(!found[0]["expression"].as_str().unwrap().contains("||"));
            }
        }
        assert_eq!(
            admission("w", "g")[0]["spec"]["validations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["expression"].as_str().is_some_and(|e| e.contains("'pyo-verifier'")))
                .unwrap()["message"],
            "pyo-system/pyo-verifier belongs to your server: Pyo's agent only reads it."
        );
    }

    #[test]
    fn the_verifiers_status_is_read_leniently() {
        let d = |pairs: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let full = VerifierStatus::from_data(&d(&[
            ("version", "0.51.0"),
            ("live", "0.51.0"),
            ("checked", "2026-11-23T10:00:00Z"),
            ("error", ""),
            ("hold", "false"),
            ("host", "server-1"),
            ("more", "ignored"),
        ]));
        assert_eq!(
            full,
            VerifierStatus {
                version: "0.51.0".into(),
                live: "0.51.0".into(),
                checked: "2026-11-23T10:00:00Z".into(),
                error: String::new(),
                hold: false,
                host: "server-1".into(),
            }
        );
        // Missing fields are empty, and off.
        assert_eq!(VerifierStatus::from_data(&d(&[])), VerifierStatus::default());
        // Hold only when it says so.
        assert!(VerifierStatus::from_data(&d(&[("hold", " True ")])).hold);
        for other in ["", "yes", "1", "on", "false"] {
            assert!(!VerifierStatus::from_data(&d(&[("hold", other)])).hold, "{other}");
        }
        // Whatever is there is kept as text, cut short.
        let long = "é".repeat(5000);
        let odd = VerifierStatus::from_data(&d(&[("checked", "yesterday"), ("error", &long)]));
        assert_eq!(odd.checked, "yesterday");
        assert_eq!(odd.error.chars().count(), VerifierStatus::FIELD_MAX);
        // On the wire: camelCase, absent when there's none, and a scope
        // from an agent that never says is read as none.
        let scope = AgentScope { verifier: Some(full.clone()), ..Default::default() };
        let wire = json!(scope);
        assert_eq!(wire["verifier"]["checked"], "2026-11-23T10:00:00Z");
        assert_eq!(serde_json::from_value::<AgentScope>(wire).unwrap(), scope);
        assert!(json!(AgentScope::default()).get("verifier").is_none());
        let old: AgentScope = serde_json::from_value(json!({ "access": "limited", "admission": "enforced" })).unwrap();
        assert_eq!(old.verifier, None);
        let partial: AgentScope = serde_json::from_value(json!({ "access": "limited", "admission": "enforced", "verifier": { "hold": true } })).unwrap();
        assert_eq!(partial.verifier, Some(VerifierStatus { hold: true, ..Default::default() }));
    }
}
