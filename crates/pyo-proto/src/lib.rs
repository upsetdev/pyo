//! Wire types between the Pyo API and the in-cluster agent.
//!
//! The agent always dials out: it long-polls the API for commands, posts
//! heartbeats with what it observes, and streams deployment progress back.
//! No kubeconfig or cluster credential ever leaves the cluster. JSON, camelCase,
//! timestamps in epoch milliseconds (same as the dashboard).

use serde::{Deserialize, Serialize};

#[cfg(feature = "agent-ca")]
pub mod agent_ca;
pub mod ansi;
pub mod bundles;
pub mod database_names;
pub mod dbimport;
pub mod firewall;
pub mod flows;
pub mod memory;
pub mod outbound;
pub mod rbac;
pub mod rules;
pub mod registry_door;
pub mod sandbox;
#[cfg(feature = "setup")]
pub mod setup;
#[cfg(feature = "command-signing")]
pub mod agentauth;
#[cfg(feature = "command-signing")]
pub mod signing;
pub mod s3;
pub mod site;
pub mod system;
pub mod tailscale;
pub mod traffic;

/// Bumped on breaking changes; the API rejects agents it doesn't speak.
pub const PROTOCOL_VERSION: u32 = 1;

/// Header carrying the agent's bearer token is `Authorization: Bearer <token>`.
pub const AGENT_VERSION_HEADER: &str = "x-pyo-agent-version";

/// Random per-process id. A new one on a poll means the agent restarted, so
/// rollouts the previous process was watching are handed out again.
pub const AGENT_INSTANCE_HEADER: &str = "x-pyo-agent-instance";

/// A random value the agent sends with each request whose answer it acts
/// on (the heartbeat, a certificate, a registry login). A Pyo with a
/// signer signs the answer bound to it ([`SignedReplyWire`]), so an answer
/// can't be replayed for another request.
pub const REPLY_NONCE_HEADER: &str = "x-pyo-reply-nonce";

/// Whether a reply nonce looks like one an agent makes: 8 to 64 base64url
/// characters.
pub fn valid_reply_nonce(n: &str) -> bool {
    (8..=64).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// An answer to the agent with the signer's signature (pyo-proto
/// `signing`, `pyoreply1`), beside the plain fields: `reply` is the exact
/// JSON that was signed. An agent given `PYO_COMMAND_KEY` acts only on
/// `reply`, and only once its signature checks out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedReplyWire {
    pub claims: String,
    pub sig: String,
    pub kid: String,
    pub reply: String,
    /// When a session key signed it: the trusted key's statement that the
    /// session key may (`signing`, `pyodel1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation: Option<DelegationWire>,
}

/// A trusted key's statement that a session key may sign for a while
/// (pyo-proto `signing`, `pyodel1`). The hosted signer keeps its key in a
/// KMS and signs replies with a session key it holds only in memory, so
/// the KMS signs a few times an hour instead of on every heartbeat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationWire {
    pub claims: String,
    pub sig: String,
    /// The trusted key that signed it.
    pub kid: String,
}

// ── Heartbeat: what the agent sees ─────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Heartbeat {
    pub protocol: u32,
    pub agent_version: String,
    pub kubernetes_version: String,
    pub servers: Vec<ServerReport>,
    pub workloads: Vec<WorkloadReport>,
    pub services: Vec<ServiceRuntime>,
    pub volumes: Vec<VolumeReport>,
    pub capabilities: Capabilities,
    /// TLS certificates of service domains (cert-manager).
    #[serde(default)]
    pub certificates: Vec<CertificateReport>,
    /// The certificate of Pyo's dashboard on the public IP
    /// ([`system::public_dashboard_objects`]), while there is one: on the
    /// cluster Pyo runs on. Its `hostname` is "pyo.<public IP>.nip.io";
    /// Let's Encrypt issuing it shows the internet reaches that IP on
    /// port 80.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_dashboard: Option<CertificateReport>,
    /// Proof that this is the cluster Pyo runs on ("This machine"): what
    /// [`host_proof`] makes of the host's bootstrap key (its
    /// pyo-system/pyo-bootstrap Secret, only there) and this agent's token.
    /// Pyo checks it; an agent's word alone counts for nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_proof: Option<String>,
    /// [`UPDATES_VERSION`] when the agent can update Pyo and itself
    /// (`UpgradePyo`, `UpdateAgent`); 0 from agents older than that.
    #[serde(default)]
    pub updates: u32,
    /// The agent gives Pyo's builders and pyo-static keys of their own
    /// (`/component-keys`), and relays Vector's data: their bearer tokens
    /// can go. False from older agents.
    #[serde(default)]
    pub component_keys: bool,
    /// What the agent may do in this cluster, and the customer's switches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<rbac::AgentScope>,
    /// The system bundles it finds installed.
    #[serde(default)]
    pub bundles: Vec<bundles::BundleReport>,
    /// Databases (Pyo's Database objects) and how
    /// they're doing.
    #[serde(default)]
    pub databases: Vec<DatabaseReport>,
    /// `databases` is the cluster's whole list (it was read), so a database
    /// missing from it is gone; false from older agents and when listing
    /// failed.
    #[serde(default)]
    pub databases_listed: bool,
    /// Each database member's usage and engine figures (database
    /// analytics); none from older agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database_metrics: Vec<DatabaseMemberMetrics>,
    /// Each server's Tailscale, as its tailnet pod last said (servers that
    /// run a proxy).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tailnet: Vec<ServerTailnet>,
    /// How this agent writes a service's routes (a fingerprint). Pyo sends
    /// every running service's routes again when it changes, so existing
    /// services get what a newer agent writes. Empty from older agents.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub routes_version: String,
    /// The Cloudflare Tunnel connector, when the cluster has one (or the
    /// agent knows tunnels: then it says it has none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelReport>,
    /// Where services with an outbound server leave from now (outbound.rs).
    /// None while the cluster has no outbound pods, and from older agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound: Option<outbound::Report>,
}

/// The cluster's Cloudflare Tunnel connector, as the agent sees it.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelReport {
    /// The tunnel its token is for (the Secret's label). None: no token here.
    #[serde(default)]
    pub tunnel_id: Option<String>,
    #[serde(default)]
    pub replicas: i32,
    #[serde(default)]
    pub ready_replicas: i32,
    #[serde(default)]
    pub pods: Vec<TunnelPod>,
    /// The origin Service is in place.
    #[serde(default)]
    pub origin_ready: bool,
    /// The cluster's install refused a tunnel object: its admission policy
    /// is older than the agent's. What runs is kept as it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
}

/// One connector pod.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelPod {
    pub server: String,
    pub ready: bool,
    #[serde(default)]
    pub restarts: i32,
    /// Why it isn't ready, in plain words ([`pod_problem`]). Older agents
    /// sent Kubernetes' word ("ImagePullBackOff").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The Cloudflare Tunnel connector Pyo wants ([`HeartbeatReply::tunnel`]).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelWanted {
    /// The tunnel to run (with the token the agent has for it). None:
    /// remove the connector and its token.
    #[serde(default)]
    pub tunnel_id: Option<String>,
    /// In tunnel mode, TCP and UDP ports stay published on the servers.
    #[serde(default)]
    pub ports_public: bool,
}

/// A server's Tailscale, as tailscaled says (the agent's tailnet pod on it).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerTailnet {
    pub server: String,
    /// tailscaled's state: "Running", "NeedsLogin", "Stopped"…; "" when
    /// its socket didn't answer.
    #[serde(default)]
    pub state: String,
    /// Its stable node ID (the API's device ID).
    #[serde(default)]
    pub node_id: String,
    /// "server-1.tail1234.ts.net".
    #[serde(default)]
    pub dns_name: String,
    /// The tailnet's MagicDNS suffix ("tail1234.ts.net").
    #[serde(default)]
    pub suffix: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Its Tailscale addresses.
    #[serde(default)]
    pub ips: Vec<String>,
    /// Tailscale's client version.
    #[serde(default)]
    pub version: String,
    /// Tailnet Lock is on and this server's key isn't signed yet: the
    /// command to run on a signing device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_sign: Option<String>,
    /// The Services it advertises ("blog").
    #[serde(default)]
    pub advertised: Vec<String>,
    /// The tailnet's other machines, by their MagicDNS name's first label
    /// ("laptop"), as its tailscaled sees them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<String>,
    /// The Services whose certificate it keeps (in their Secret).
    #[serde(default)]
    pub certificates: Vec<String>,
    /// What went wrong last, if anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What the agent hosts on the tailnet ([`HeartbeatReply::tailnet`]).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TailnetWanted {
    /// The tailnet's MagicDNS suffix ("tail1234.ts.net").
    pub suffix: String,
    /// The Tailscale Services this cluster's servers host.
    #[serde(default)]
    pub services: Vec<TailnetService>,
    /// Pyo's Services that these servers don't host (anymore): taken off
    /// them if they still advertise one.
    #[serde(default)]
    pub retired: Vec<String>,
    /// Pyo's own names, on the cluster it runs on.
    #[serde(default)]
    pub own: system::TailnetOwn,
}

/// A Tailscale Service ("svc:blog"), by its name ("blog").
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TailnetService {
    pub name: String,
    /// Its VIPs, IPv4 then IPv6.
    #[serde(default)]
    pub addrs: Vec<String>,
}

impl TailnetWanted {
    /// "blog.tail1234.ts.net".
    pub fn host(&self, name: &str) -> String {
        format!("{name}.{}", self.suffix)
    }
}

/// What the agent hands its servers' tailnet pods
/// (system.rs `TAILNET_WANTED`, as JSON).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TailnetHosting {
    #[serde(default)]
    pub services: Vec<TailnetHosted>,
    #[serde(default)]
    pub retired: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TailnetHosted {
    /// "blog".
    pub name: String,
    /// "blog.tail1234.ts.net".
    pub host: String,
    /// The server that keeps its certificate.
    pub cert_server: String,
}

/// The figures a database member can report in
/// [`DatabaseMemberMetrics::values`] (and the API stores): rates per second
/// for transactions, queries, pooler_queries, commands, cache_hits,
/// cache_misses, key_hits, key_misses, evictions, reads_replica,
/// reads_primary and replica_fallbacks; the rest as read.
pub const DATABASE_METRIC_KEYS: &[&str] = &[
    "transactions",
    "queries",
    "pooler_queries",
    "commands",
    "connections",
    "connections_active",
    "max_connections",
    "pooler_active",
    "pooler_waiting",
    "pooler_servers_active",
    "pooler_servers_idle",
    "pooler_maxwait_seconds",
    "cache_hits",
    "cache_misses",
    "key_hits",
    "key_misses",
    "evictions",
    "lag_seconds",
    "size_bytes",
    "memory_used_bytes",
    "maxmemory_bytes",
    "keys",
    "reads_replica",
    "reads_primary",
    "replica_fallbacks",
];

/// One part of a database (an instance, read replica, pooler, KV's
/// endpoint) as the agent last measured it: its pod's CPU, memory and
/// volumes, and what its metrics endpoint said, as named figures (rates per
/// second for counters). The names are the agent's own (dbmetrics.rs), not
/// the exporters'.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseMemberMetrics {
    pub namespace: String,
    /// The Database's name.
    pub database: String,
    /// The pod.
    pub member: String,
    /// "instance", "read", "pooler", "read-pooler", "proxy" (KV's
    /// endpoint) or "sentinel".
    pub component: String,
    /// "primary" or "replica" for instances; "" otherwise.
    #[serde(default)]
    pub role: String,
    /// The server it runs on.
    #[serde(default)]
    pub server: String,
    /// Cores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mi: Option<f64>,
    /// Its persistent volumes, summed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_used_gi: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_capacity_gi: Option<f64>,
    /// From its metrics endpoint (absent: none, or it didn't answer).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub values: std::collections::BTreeMap<String, f64>,
}

/// A database as the cluster has it: where, and its status as
/// pyo-db-controller writes it (phase, instances, primary,
/// endpoints, failovers).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseReport {
    pub namespace: String,
    pub name: String,
    /// The Pyo database id it was made for (its `pyo.dev/database-id`
    /// label); empty when unlabelled or from older agents.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default)]
    pub status: serde_json::Value,
}

/// A database for the agent to create or change: its namespace (a
/// managed one, so the databases controller may work in it), its Database
/// object, and its login Secret, written by Pyo so it keeps the passwords
/// (sealed with the team's key) itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseSpec {
    pub namespace: String,
    pub name: String,
    /// The Database object (pyo.dev/v1alpha1), as applied.
    pub database: serde_json::Value,
    /// The Secret's name and type ("kubernetes.io/basic-auth" or "Opaque").
    pub secret_name: String,
    pub secret_type: String,
    /// The Secret's keys and values. Called env so they're sealed at rest
    /// in the command queue like services' variables.
    pub env: Vec<EnvVar>,
    /// More Secrets beside it, e.g. the backup storage's keys
    /// (accessKeyId, secretAccessKey); sealed at rest the same way.
    #[serde(default)]
    pub secrets: Vec<NamedSecret>,
    /// Secrets of it to delete (an import's, once it's done): only ones
    /// labelled as this database's and Pyo's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_secrets: Vec<String>,
    /// The team that owns it: only its projects' namespaces (labelled
    /// [`TEAM_LABEL`]) may reach the databases namespace.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub team_id: String,
}

/// A namespace label naming the team that owns a project's namespace (and
/// a databases namespace): its databases let only that team's projects in.
pub const TEAM_LABEL: &str = "pyo/team-id";

/// A team's databases namespace: `pyo-db-<team>` (for team `team_<id>`).
pub fn databases_namespace(team_id: &str) -> String {
    let id: String = team_id
        .trim_start_matches("team_")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("pyo-db-{}", id.trim_matches('-'))
        .chars()
        .take(63)
        .collect()
}

/// A Secret by name, its keys as `env`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedSecret {
    pub name: String,
    pub env: Vec<EnvVar>,
}

/// What an agent that can run in-dashboard updates reports in `updates`.
pub const UPDATES_VERSION: u32 = 1;

/// A server that only runs builds: join.sh --builder labels and taints it,
/// and builder pods tolerate the taint.
pub const BUILDER_NODE_LABEL: &str = "pyo/builder";

/// The Secret (in pyo-system) with the host's bootstrap key, on the cluster
/// Pyo runs on only (pyo-up.sh, install.sh).
pub const BOOTSTRAP_SECRET: &str = "pyo-bootstrap";

/// An agent's proof that it runs on the cluster Pyo runs on: HMAC-SHA256
/// of its token's hash (`sha256_hex(token)`, which Pyo keeps) under the
/// host's bootstrap key, in hex. Bound to the token, so it's no use to
/// another cluster.
pub fn host_proof(bootstrap_key: &str, token_hash: &str) -> String {
    use sha2::{Digest, Sha256};
    const BLOCK: usize = 64;
    let mut key = [0u8; BLOCK];
    if bootstrap_key.len() > BLOCK {
        key[..32].copy_from_slice(&Sha256::digest(bootstrap_key.as_bytes()));
    } else {
        key[..bootstrap_key.len()].copy_from_slice(bootstrap_key.as_bytes());
    }
    let pad = |b: u8| key.iter().map(|k| k ^ b).collect::<Vec<u8>>();
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(b"pyo-host-proof\n")
        .chain_update(token_hash.as_bytes())
        .finalize();
    let outer = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    outer.iter().map(|b| format!("{b:02x}")).collect()
}

/// A token as Pyo keeps it: SHA-256, in hex.
pub fn token_hash(token: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether an API URL is an in-cluster address (the cluster Pyo runs on).
pub fn in_cluster_url(url: &str) -> bool {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':'])
        .next()
        .unwrap_or("");
    host.ends_with(".svc") || host.ends_with(".svc.cluster.local")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificateReport {
    pub service_id: String,
    pub hostname: String,
    pub ready: bool,
    /// Why it isn't ready, from cert-manager.
    pub message: String,
    /// The last try failed (cert-manager's Issuing condition says Failed,
    /// or it has a last failure time), and why, as cert-manager has it
    /// (the ACME error, if any). Pyo turns it into one plain sentence.
    #[serde(default)]
    pub failed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub failure: String,
    /// When the current try started (unix seconds): the Issuing
    /// condition's last change, else when the certificate was made. A
    /// try that takes too long is shown as stuck.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuing_since: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// The gateway: "envoy", or "none" until it answers.
    pub ingress_controller: String,
    /// Why the gateway failed to install (Helm's error, shortened), while
    /// it isn't answering; none while it's on its way or running. Or why
    /// its pods don't run, one of [`WORKLOAD_PROBLEMS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_error: Option<String>,
    /// Servers where the gateway can't get its ports: another program in
    /// the cluster has them (k3s's Traefik, ingress-nginx…), so the
    /// gateway's ServiceLB pod there waits. None from older agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gateway_ports_taken: Vec<GatewayPortsTaken>,
    /// "servicelb", "metallb" or "none".
    pub load_balancer: String,
    pub load_balancer_ips: Vec<String>,
    pub cert_manager: bool,
    pub metrics_server: bool,
    pub storage_classes: Vec<StorageClassReport>,
    pub pod_cidr: String,
    pub service_cidr: String,
    /// For the dashboard's security overview.
    #[serde(default)]
    pub security: SecurityReport,
    /// NVIDIA GPU support (servers, RuntimeClass, device plugin).
    #[serde(default)]
    pub gpu: GpuReport,
    /// The agent routes requests within a region (and spreads replicas
    /// across regions).
    #[serde(default)]
    pub regions: bool,
    /// The agent can switch a cluster's traffic mode (`SetTrafficMode`).
    #[serde(default)]
    pub traffic_modes: bool,
    /// The agent knows the "local" mode ([`TRAFFIC_LOCAL`]).
    #[serde(default)]
    pub traffic_local: bool,
    /// Tailscale addresses where websites (ports 80 and 443) are answered
    /// whether or not the cluster takes public traffic: the servers' the
    /// agent publishes them on (system.rs `TAILNET_WEB_SERVICE`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tailnet_web_ips: Vec<String>,
    /// Services (by id) whose WAF policy the gateway refused: their sites
    /// go unfiltered (the policy isn't in effect at all, whatever the
    /// service's mode), so the WAF isn't active there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waf_rejected: Vec<String>,
    /// Services (by id) whose WAF policy the gateway accepted: their WAF
    /// is in effect. One with its WAF on that isn't here yet, while a
    /// firewall sync is on its way, is still starting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waf_active: Vec<String>,
    /// The agent runs a Cloudflare Tunnel connector (`TunnelSet`) and
    /// writes tunnel domains' routes.
    #[serde(default)]
    pub tunnel: bool,
    /// The agent looks a deploy's tag up before the rollout
    /// ([`DeploySpec::resolve_tag`]), and pulls it fresh when the registry
    /// can't be reached. From 0.52.1; false from older agents, which run
    /// the tag as a server has it.
    #[serde(default)]
    pub resolve_tag: bool,
    /// Which of Pyo Gateway's rules the agent writes (rules.rs): 1 for
    /// redirects and header rules, 2 for paths too, 3 for traffic splits
    /// too. 0 from older agents.
    #[serde(default)]
    pub gateway_rules: u8,
    /// The agent writes the Gateway section's settings: `SetWebSettings`
    /// (HTTP/3, TLS minimum), compression and idle timeouts on routes.
    /// False from older agents.
    #[serde(default)]
    pub gateway_settings: bool,
    /// The gateway's parts on each server, for the Gateway section. None
    /// from older agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<GatewayReport>,
    /// Pyo Storage on this cluster (system.rs `STORAGE_*`), as the agent
    /// sees it. None from agents older than it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageReport>,
    /// A service's outbound traffic can leave from another server
    /// (outbound.rs): the pod network is one the agent can route through.
    /// None from older agents, which can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound: Option<bool>,
}

/// What this agent does with Pyo Storage: 1 sets it up, moves static sites'
/// files into it from the old store (`MoveSiteFiles`), and takes file
/// imports' dumps into it (`ImportFile`, `DeleteImportFile`).
pub const STORAGE_VERSION: u32 = 1;

/// Pyo Storage, as the agent reports it each heartbeat.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    /// [`STORAGE_VERSION`] of this agent, whether or not it's installed.
    pub version: u32,
    /// Its buckets and keys are set up: it takes files.
    #[serde(default)]
    pub ready: bool,
    /// Free and total bytes of the disk its files are on (its server's
    /// disk with local-path volumes), from its last check. 0 before one.
    #[serde(default)]
    pub free_bytes: u64,
    #[serde(default)]
    pub total_bytes: u64,
    /// Why it isn't set up, while it isn't, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The gateway's parts as the agent sees them (the Gateway section's
/// status): Envoy Gateway's controller, the proxy on each server and the
/// WAF's processor on each server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayReport {
    /// Envoy Gateway's controller (its Deployment in pyo-gateway).
    pub controller: GatewayPart,
    /// The proxies, one per server that runs one (not build-only ones).
    pub proxies: Vec<GatewayServerPart>,
    /// The WAF's processor, one per server, while a service has its WAF on.
    pub firewalls: Vec<GatewayServerPart>,
    /// The websites answer HTTP/3, as the proxies' settings are now.
    #[serde(default)]
    pub http3: bool,
    /// The TLS minimum as the proxies' settings are now: "1.2" or "1.3".
    #[serde(default)]
    pub tls_min: String,
    /// Another Service that publishes UDP port 443 on the servers
    /// ("namespace/name"): HTTP/3 can't go on while it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp443_taken: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPart {
    pub ready: bool,
    /// From its image's tag: "1.9.3".
    pub version: String,
    /// Why it isn't ready, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayServerPart {
    pub server: String,
    pub ready: bool,
    /// From its image's tag: "1.39.5".
    pub version: String,
    pub restarts: i32,
    /// When its container last started (ms since the epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// Why it isn't ready, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A server where the gateway can't get some of its ports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPortsTaken {
    pub server: String,
    /// The ports in use there, lowest first.
    pub ports: Vec<u16>,
    /// What has them, when the agent can tell ("Traefik", a pod's name).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
}

impl GatewayPortsTaken {
    /// "Ports 80 and 443 are in use on server-1", as Pyo shows it.
    pub fn text(&self) -> String {
        let ports: Vec<String> = self.ports.iter().map(u16::to_string).collect();
        let list = match ports.as_slice() {
            [] => String::new(),
            [one] => format!("Port {one} is"),
            [rest @ .., last] => format!("Ports {} and {last} are", rest.join(", ")),
        };
        if list.is_empty() {
            format!("The gateway's ports are in use on {}", self.server)
        } else {
            format!("{list} in use on {}", self.server)
        }
    }
}

/// What the agent can see of the cluster's protections.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SecurityReport {
    /// k3s Secrets encryption at rest: its provider ("secretbox", "aescbc"),
    /// "" when off, or none when the control plane doesn't say (not k3s).
    pub secrets_encryption: Option<String>,
    /// Namespaces of Pyo projects.
    pub namespaces: u32,
    /// Of those: enforcing a Pod Security Standard (baseline or restricted)...
    pub pod_security_enforced: u32,
    /// ...and with every running pod meeting the restricted one.
    pub pod_security_restricted: u32,
    /// Of those: isolated by Pyo's default-deny network policy.
    pub network_isolated: u32,
}

/// Pyo's default-deny NetworkPolicy in an isolated project's namespace.
pub const ISOLATION_POLICY: &str = "pyo-isolation";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageClassReport {
    pub name: String,
    pub provisioner: String,
    pub is_default: bool,
    pub reclaim_policy: String,
    pub volume_binding_mode: String,
    /// Its volumes can grow (`allowVolumeExpansion`).
    #[serde(default)]
    pub allow_volume_expansion: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerReport {
    pub name: String,
    /// "control-plane", "etcd", "worker".
    pub roles: Vec<String>,
    /// "ready", "not_ready", "unknown", or "unreachable": ready by its own
    /// word, but the control plane can't reach it (pyo-agent's kubelet.rs).
    pub status: String,
    pub schedulable: bool,
    /// Set by Pyo's maintenance action (cordon plus an annotation).
    pub maintenance: bool,
    pub kubelet_version: String,
    pub os_image: String,
    pub arch: String,
    pub container_runtime: String,
    // The dashboard spells these internalIP / externalIP.
    #[serde(rename = "internalIP")]
    pub internal_ip: String,
    #[serde(rename = "externalIP")]
    pub external_ip: Option<String>,
    pub capacity: ServerCapacity,
    pub usage: ServerUsage,
    /// What Kubernetes can hand out to pods here (capacity less what the
    /// system keeps).
    #[serde(default)]
    pub allocatable: ServerRoom,
    /// What running and starting pods here ask for: the scheduler places a
    /// new one only where its requests fit in allocatable less this.
    #[serde(default)]
    pub requested: ServerRoom,
    pub pod_count: u32,
    pub conditions: Vec<ServerCondition>,
    pub created_at: i64,
    /// The server's public address and country, as the internet sees it
    /// (found by the agent; a tailnet IP says nothing about where it is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ip: Option<String>,
    /// Its public IPv4 and IPv6 address, each as the internet sees it, when
    /// it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ipv4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ipv6: Option<String>,
    /// Every address the cluster lists for it (internal and external, both
    /// families); `internalIP` and `externalIP` are the first of each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_country: Option<String>,
    /// Its Tailscale IPv4 address (100.x), when it's on a tailnet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_ip: Option<String>,
    /// Public IPv4 addresses on its own network cards: the internet reaches
    /// it there directly (not behind NAT).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nic_public_ips: Vec<String>,
    /// The public IPv4 address its cloud maps to it (1:1 NAT, as on AWS,
    /// Google Cloud, Azure, Alibaba Cloud, Tencent Cloud), from the cloud's
    /// metadata: its own, unlike what the internet sees of its requests
    /// (that can be a router's or a shared gateway's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_public_ip: Option<String>,
    /// NVIDIA GPUs Kubernetes can hand out here (allocatable nvidia.com/gpu).
    #[serde(default)]
    pub gpus: u32,
    /// The server has an NVIDIA GPU set up for containers ([`GPU_LABEL`]),
    /// whether or not the device plugin counts it yet.
    #[serde(default)]
    pub gpu_detected: bool,
    /// e.g. "NVIDIA GeForce RTX 4090", from [`GPU_MODEL_LABEL`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_model: Option<String>,
    /// GPUs running pods ask for here.
    #[serde(default)]
    pub gpus_used: u32,
    /// A build-only server ([`BUILDER_NODE_LABEL`]): it never runs the
    /// gateway.
    #[serde(default)]
    pub builder: bool,
    /// Kept for GPU work: it has the [`GPU_TAINT`] taint.
    #[serde(default)]
    pub gpu_dedicated: bool,
    /// Each GPU's memory, from [`GPU_MEMORY_LABEL`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory_mib: Option<u32>,
    /// "" (no NVIDIA GPU), "ready", "starting" (the device plugin hasn't
    /// counted it), "no-driver", "no-toolkit", or "no-runtime" (k3s hasn't
    /// picked up the toolkit: restart it).
    #[serde(default)]
    pub gpu_status: String,
}

/// On a GPU server kept for GPU work (`nvidia.com/gpu=present:NoSchedule`):
/// only pods that tolerate it run there. GPU services, the agent, its log
/// collector, builders, backups and the device plugin do.
pub const GPU_TAINT: &str = "nvidia.com/gpu";

/// The toleration for [`GPU_TAINT`], as a Kubernetes object.
pub fn gpu_toleration() -> serde_json::Value {
    serde_json::json!({ "key": GPU_TAINT, "operator": "Exists", "effect": "NoSchedule" })
}

/// Whether a GPU server is kept for GPU work (tainted) or also runs other
/// services, as Pyo has it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GpuPolicy {
    pub server: String,
    pub dedicated: bool,
}

/// On a server whose NVIDIA GPU containers can use (driver and NVIDIA
/// Container Toolkit, so k3s has the `nvidia` runtime): `nvidia`. Set by
/// connect.sh/join.sh, or by the agent from the node's runtime handlers.
pub const GPU_LABEL: &str = "pyo/gpu";
/// The GPU's model with dashes for spaces, e.g. "NVIDIA-GeForce-RTX-4090".
pub const GPU_MODEL_LABEL: &str = "pyo/gpu-model";
/// Each GPU's memory in MiB, e.g. "24564".
pub const GPU_MEMORY_LABEL: &str = "pyo/gpu-memory-mib";
/// The extended resource NVIDIA's device plugin hands out.
pub const GPU_RESOURCE: &str = "nvidia.com/gpu";
/// The RuntimeClass (and k3s containerd runtime) GPU pods run with.
pub const GPU_RUNTIME_CLASS: &str = "nvidia";

/// A cluster's GPU support, for the dashboard.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GpuReport {
    /// Servers with an NVIDIA GPU set up.
    pub servers: u32,
    /// GPUs Kubernetes can hand out, across servers.
    pub total: u32,
    /// The most on one server: what one service can ask for.
    pub max_per_server: u32,
    /// GPUs running pods ask for, across servers.
    #[serde(default)]
    pub used: u32,
    /// The GPU models, e.g. ["NVIDIA GeForce RTX 4090"].
    #[serde(default)]
    pub models: Vec<String>,
    /// The `nvidia` RuntimeClass exists.
    pub runtime_class: bool,
    /// NVIDIA's device plugin: "ready", "starting", "none" (no GPU servers),
    /// or why it isn't running.
    pub device_plugin: String,
}

/// Node annotations where the agent keeps what it found.
pub const PUBLIC_IP_ANNOTATION: &str = "pyo/public-ip";
pub const PUBLIC_IPV4_ANNOTATION: &str = "pyo/public-ipv4";
pub const PUBLIC_IPV6_ANNOTATION: &str = "pyo/public-ipv6";
pub const PUBLIC_COUNTRY_ANNOTATION: &str = "pyo/public-country";
pub const LOCATED_AT_ANNOTATION: &str = "pyo/located-at";
/// Its Tailscale IPv4 address ("" when it has none).
pub const TAILNET_IPV4_ANNOTATION: &str = "pyo/tailnet-ipv4";
/// Public IPv4 addresses on its own network cards, comma-separated ("" for none).
pub const NIC_PUBLIC_IPV4_ANNOTATION: &str = "pyo/nic-public-ipv4";
/// Its own IPv4 addresses a visitor can arrive on, comma-separated: public,
/// private and floating ones, never Tailscale's or its containers' networks'.
pub const OWN_IPV4_ANNOTATION: &str = "pyo/own-ipv4";
/// The public IPv4 address its cloud maps to it (1:1 NAT), from the cloud's
/// metadata ("" for none: not on a cloud, or no public IP there).
pub const CLOUD_PUBLIC_IPV4_ANNOTATION: &str = "pyo/cloud-public-ipv4";
/// The boot it was last looked at in (its node's boot ID): a server that
/// started again is looked at again, as a cloud may give it another public
/// IP then.
pub const LOCATED_BOOT_ANNOTATION: &str = "pyo/located-boot";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapacity {
    pub cpu: f64,
    pub memory_gi: f64,
    pub pods: u32,
}

/// CPU (cores) and memory (GiB) pods can ask for on a server.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerRoom {
    pub cpu: f64,
    pub memory_gi: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ServerUsage {
    /// Cores in use; 0 when metrics-server isn't available.
    pub cpu: f64,
    pub memory_gi: f64,
    // From the kubelet's stats summary; None from older agents, or when the
    // summary couldn't be read this time.
    /// The root filesystem (where the kubelet keeps pods' data and logs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_fs: Option<FsUsage>,
    /// The container runtime's image filesystem (often the same disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_fs: Option<FsUsage>,
    /// Network bytes per second, received and sent, since the last heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_rx_bps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_tx_bps: Option<f64>,
}

/// A filesystem's space, in GiB.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FsUsage {
    pub used_gi: f64,
    pub capacity_gi: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCondition {
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadReport {
    pub name: String,
    pub namespace: String,
    /// "Deployment", "StatefulSet", "DaemonSet".
    pub kind: String,
    /// "healthy", "progressing", "degraded", "failed", "stopped".
    pub status: String,
    pub desired: i32,
    pub ready: i32,
    pub cpu_millis: f64,
    pub memory_mi: f64,
    pub service_id: Option<String>,
    pub system: bool,
    /// Servers its running pods are on.
    pub servers: Vec<String>,
    pub created_at: i64,
    /// Why it isn't running, in plain words, when Pyo knows: one of
    /// [`WORKLOAD_PROBLEMS`]. None from older agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A workload whose pods can't download their image.
pub const CANT_DOWNLOAD_IMAGE: &str = "Can't download its image.";
/// One whose containers can't be made: a setting they need is missing.
pub const SETTING_MISSING: &str = "Can't start. A setting it needs is missing.";
/// One whose containers keep exiting.
pub const KEEPS_STOPPING: &str = "Keeps stopping right after it starts.";
/// Why a workload isn't running, as the agent says it
/// ([`WorkloadReport::message`], and the gateway's
/// [`Capabilities::gateway_error`]): never Kubernetes' own words.
pub const WORKLOAD_PROBLEMS: [&str; 3] = [CANT_DOWNLOAD_IMAGE, SETTING_MISSING, KEEPS_STOPPING];
/// A pod that isn't running for a reason none of [`WORKLOAD_PROBLEMS`]
/// covers.
pub const NOT_RUNNING_YET: &str = "Isn't running yet.";

/// One of [`WORKLOAD_PROBLEMS`] for a container's waiting or terminated
/// reason from Kubernetes ("ImagePullBackOff"). None for any other.
pub fn workload_problem(reason: &str) -> Option<&'static str> {
    match reason {
        "ErrImagePull" | "ImagePullBackOff" | "InvalidImageName" | "ErrImageNeverPull"
        | "RegistryUnavailable" | "ImageInspectError" => Some(CANT_DOWNLOAD_IMAGE),
        "CreateContainerConfigError" | "CreateContainerError" => Some(SETTING_MISSING),
        "CrashLoopBackOff" => Some(KEEPS_STOPPING),
        _ => None,
    }
}

/// Why a pod isn't ready, in plain words, from its container's reason:
/// one of [`WORKLOAD_PROBLEMS`], else [`NOT_RUNNING_YET`]. None while it's
/// still being made. Plain words already are kept, so an older agent's
/// Kubernetes word and a newer one's text come out the same.
pub fn pod_problem(reason: &str) -> Option<&'static str> {
    match reason.trim() {
        "" | "ContainerCreating" | "PodInitializing" => None,
        r => Some(
            WORKLOAD_PROBLEMS
                .into_iter()
                .chain([NOT_RUNNING_YET])
                .find(|p| *p == r)
                .or_else(|| workload_problem(r))
                .unwrap_or(NOT_RUNNING_YET),
        ),
    }
}

/// Runtime state of a service Pyo manages, keyed by the service id label.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRuntime {
    pub service_id: String,
    /// Its internal address inside the cluster (may change if it's made
    /// again); absent from older agents and services without ports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_ip: Option<String>,
    pub desired: i32,
    pub ready_replicas: i32,
    pub restarts: i32,
    pub cpu_millis: f64,
    pub memory_mi: f64,
    /// When the oldest ready pod started.
    pub since: Option<i64>,
    /// Each replica, for picking one to open a terminal in.
    #[serde(default)]
    pub replicas: Vec<ReplicaReport>,
    /// Replicas no server has room for yet: they start when there is.
    #[serde(default, skip_serializing_if = "none_waiting")]
    pub waiting: i32,
    /// A CronJob's latest run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<CronRun>,
    /// The service's own cron jobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cron_jobs: Vec<CronTaskReport>,
    /// Recent runs: its own if it's a cron job, or its cron jobs'.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<CronRunReport>,
    /// Its replicas' totals, from the kubelet (None: older agent, or not read):
    /// ephemeral storage plus its volumes' used space, in MiB...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_mi: Option<f64>,
    /// ...and network bytes per second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_rx_bps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_tx_bps: Option<f64>,
}

/// One run of a cron job, as the cluster saw it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronRunReport {
    /// The Job's name: unique per run.
    pub job: String,
    /// Which of a service's cron jobs; None for a service that is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_id: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// None while it's running.
    pub succeeded: Option<bool>,
    pub exit_code: Option<i32>,
    /// Why it ended, when Kubernetes says: OOMKilled, DeadlineExceeded…
    pub reason: Option<String>,
    /// The end of what it printed, sent around the time it finishes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronRun {
    pub started_at: i64,
    /// None while it's still running.
    pub succeeded: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicaReport {
    /// Pod name.
    pub name: String,
    pub server: String,
    pub ready: bool,
    pub started_at: Option<i64>,
    /// No server has room for it yet (CPU, memory or GPU).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    // From the kubelet's stats summary (None: older agent, or not read).
    /// Its writable layer, logs and emptyDirs, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_mi: Option<f64>,
    /// Network bytes per second since the last heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_rx_bps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_tx_bps: Option<f64>,
}

/// Shells the terminal can start. `Auto` is bash when the image has it, else sh.
pub const TERMINAL_SHELLS: [&str; 5] = ["auto", "bash", "sh", "zsh", "ash"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeReport {
    pub volume_id: String,
    /// "pending", "bound" or "error".
    pub status: String,
    pub message: Option<String>,
    /// Space used and its size, from the kubelet while a pod mounts it
    /// (None: older agent, unmounted, or not read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<FsUsage>,
    /// Where its claim is, and its name: so a claim Pyo has no volume for
    /// can be shown (and deleted). Empty from older agents.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Its requested size, in GiB (rounded up).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_gi: Option<i64>,
    /// Its size as provisioned, in GiB (rounded up): below `size_gi`
    /// while it grows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_gi: Option<i64>,
    /// The server it was provisioned on (its claim's `selected-node`),
    /// where a one-server class keeps its data; empty when not known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server: String,
}

// ── Commands: what the API asks for ────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandEnvelope {
    pub id: String,
    pub command: Command,
    /// The signer's signature over this command, when the API has a signer
    /// (hosted). An agent given `PYO_COMMAND_KEY` runs only signed
    /// commands, and runs the signed JSON, not `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed: Option<SignedCommandWire>,
}

/// [`signing::SignedCommand`] on the wire (pyo-proto's signing code is
/// behind the `command-signing` feature; the shape isn't).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedCommandWire {
    pub claims: String,
    pub sig: String,
    pub kid: String,
    pub command: String,
    /// When a session key signed it ([`DelegationWire`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation: Option<DelegationWire>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Command {
    /// Apply a service's manifests and report the rollout.
    Deploy(Box<DeploySpec>),
    /// Rolling restart (pod template annotation).
    Restart(ServiceRef),
    /// Scale to zero, keeping every object.
    Stop(ServiceRef),
    /// Change the number of replicas in place; pods aren't restarted.
    Scale {
        service: ServiceRef,
        replicas: i32,
    },
    /// Change where a service's pods may run, in place: its pods move over
    /// one at a time with the same image (a rollout, not a deploy). Its
    /// cron jobs follow.
    Place {
        service: ServiceRef,
        #[serde(default)]
        server_names: Vec<String>,
        #[serde(default)]
        server_tags: Vec<String>,
        #[serde(default)]
        cron_jobs: Vec<CronTask>,
    },
    /// Turn a service's outbound server on or off, in place: its replicas
    /// are replaced one at a time with the same image, ones that wait for
    /// their route before they start, or plain ones. Its cron jobs follow.
    /// Which server it is comes with each heartbeat's reply
    /// ([`HeartbeatReply::outbound`]), so a change of servers replaces
    /// nothing.
    SetOutbound {
        service: ServiceRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outbound: Option<outbound::Outbound>,
        #[serde(default)]
        cron_jobs: Vec<CronTask>,
    },
    /// Make a service's cron jobs match this list, built from its live pods.
    SyncCronJobs {
        service: ServiceRef,
        jobs: Vec<CronTask>,
    },
    /// Start one of a service's cron jobs now.
    RunCronJob {
        service: ServiceRef,
        id: String,
    },
    /// Turn autoscaling on, change it, or turn it off and hold at `replicas`.
    Autoscale {
        service: ServiceRef,
        autoscale: Option<Autoscale>,
        replicas: i32,
    },
    /// Remove the service's workload, Kubernetes Service, routes and secret. Volumes stay.
    DeleteService(ServiceRef),
    SetSchedulable {
        server: String,
        schedulable: bool,
    },
    /// Cordon plus a maintenance annotation. Pods are not evicted.
    SetMaintenance {
        server: String,
        on: bool,
    },
    /// Recent container output of the service's pods.
    FetchLogs {
        service: ServiceRef,
        tail_lines: i64,
        /// Only lines from the last this many seconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seconds: Option<i64>,
        /// Only this replica (pod), by name.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        replica: String,
    },
    /// Follow the service's pods' output: the agent dials back to
    /// `/api/agent/v1/log-follows/<session_id>` over a WebSocket, sends the
    /// recent lines as [`FetchLogs`](Command::FetchLogs) reads them, then
    /// each new line as it's printed (see [`LogFrame`]). It stops when Pyo
    /// closes the socket, or after [`LOG_FOLLOW_SECS`].
    FollowLogs {
        session_id: String,
        service: ServiceRef,
        tail_lines: i64,
        /// Only lines from the last this many seconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seconds: Option<i64>,
        /// Only this replica (pod), by name.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        replica: String,
    },
    /// Stop watching a rollout and report it cancelled.
    Cancel {
        deployment_id: String,
    },
    /// Run a builder (BuildKit + pyo-builder) pinned to one server.
    EnsureBuilder(Box<BuilderSpec>),
    /// Remove a builder's pod and secret.
    RemoveBuilder {
        builder_id: String,
    },
    /// Take a server out of the cluster. Without `force`: cordon it and evict
    /// its pods (the agent's own last) so they restart on other servers;
    /// refused when a volume keeps data on that server's disk. With `force`
    /// (the machine is gone): delete it, and its pods, from the cluster.
    RemoveServer {
        server: String,
        force: bool,
    },
    /// Check a database with its admin login and make (or reset) its
    /// read-only backup user; the admin login is used only for this.
    DbSetup {
        namespace: String,
        admin: DbConnection,
        password: String,
    },
    /// Back up a volume or a database (a Job in the service's namespace).
    Backup(Box<BackupSpec>),
    /// Turn a project namespace's default-deny network policy on or off.
    SetIsolation {
        namespace: String,
        isolate: bool,
    },
    /// A deleted project's namespace: delete it, only when it's that
    /// project's (see [`rbac::project_namespace_refusal`]). Kept while it
    /// still holds volumes.
    DeleteNamespace {
        namespace: String,
        project_id: String,
    },
    /// Require a client certificate from these CAs on every HTTPS domain of
    /// the cluster, or stop requiring one when `ca_pem` is empty.
    SetOriginPull {
        ca_pem: String,
        revision: String,
    },
    /// A short-lived bootstrap token a new server joins the cluster with
    /// (k3s agent `K3S_TOKEN=<id>.<secret>`).
    CreateJoinToken {
        token_id: String,
        token_secret: String,
        ttl_seconds: u64,
    },
    /// Open a shell in one of the service's running replicas: the agent dials
    /// back to `/api/agent/v1/terminals/<session_id>` over a WebSocket and
    /// relays the shell through it (see [`TerminalFrame`]).
    OpenTerminal {
        session_id: String,
        service: ServiceRef,
        /// A replica (pod) by name; any ready one when empty.
        #[serde(default)]
        pod: String,
        /// One of [`TERMINAL_SHELLS`].
        #[serde(default)]
        shell: String,
        /// A command to run instead of a shell (`pyo exec -- cmd args`),
        /// started as it is, without a shell.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        command: Vec<String>,
        /// With a terminal (keys, colors, one output stream). Without one,
        /// output frames carry their stream ([`TerminalFrame`]).
        #[serde(default = "yes")]
        tty: bool,
    },
    /// Only to the agent on the cluster Pyo runs on: update Pyo to a
    /// release. The agent runs the new release's upgrader as a Job in
    /// pyo-system and reports how it went.
    UpgradePyo(Box<UpgradeSpec>),
    /// Move this agent to another image (its own Deployment's). The agent
    /// restarts on it; the next heartbeat reports the new version.
    UpdateAgent {
        image: String,
    },
    /// Bring this cluster's install up to Pyo's (rbac.rs): its admission
    /// policy and the agent's image pins, once its roles are already as
    /// these. Only with the optional self-update role; the agent restarts
    /// when its pins change.
    RefreshInstall(Box<rbac::InstallParts>),
    /// Route requests the cluster's way ([`TRAFFIC_LOCAL`],
    /// [`TRAFFIC_REGION`] or [`TRAFFIC_SPREAD`]) on every service it runs,
    /// in place.
    SetTrafficMode {
        mode: String,
    },
    /// Read the visitor's address from a PROXY protocol header on the
    /// cluster's websites (ports 80 and 443), when one is sent: for a
    /// cluster behind another load balancer. Plain connections still work.
    SetWebProxyProtocol {
        on: bool,
    },
    /// The websites' listener settings (the Gateway section): HTTP/3 on
    /// UDP 443 next to HTTPS, and TLS 1.3 only. Unset ones stay as they
    /// are. HTTP/3 waits while another Service publishes UDP 443 on the
    /// servers. Agents that say [`Capabilities::gateway_settings`].
    SetWebSettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        http3: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tls13: Option<bool>,
    },
    /// Apply the firewall to every service on the cluster, in place.
    SyncFirewall(Box<FirewallSync>),
    /// Apply one service's routes (its domains, their certificates and
    /// redirects, and its proxied ports) in place, without touching its
    /// workload. The newest `routes_revision` the agent has seen wins.
    SyncRoutes(Box<FirewallTarget>),
    /// Install a system bundle (bundles.rs), or update it to this one:
    /// apply its objects, then delete `prune`, the ones the version before
    /// had and this one doesn't (only those labelled as the bundle's).
    ApplyBundle {
        bundle: Box<bundles::SystemBundle>,
        #[serde(default)]
        prune: Vec<bundles::ObjectRef>,
    },
    /// Remove a system bundle: delete these objects (only those labelled
    /// as its), its namespace last.
    RemoveBundle {
        id: String,
        objects: Vec<bundles::ObjectRef>,
    },
    /// Create or change a database (and its login Secret).
    ApplyDatabase(Box<DatabaseSpec>),
    /// Delete a database and its login Secret.
    DeleteDatabase {
        namespace: String,
        name: String,
    },
    /// Delete a volume's claim, and with it its data: only when it carries
    /// this volume id (`pyo/volume-id`) and no running pod mounts it. Done
    /// once the claim is gone (already gone is done).
    DeleteVolume {
        namespace: String,
        name: String,
        volume_id: String,
    },
    /// List a volume's snapshots in the team's restic repository (a Job in
    /// its namespace); `data` has `snapshots`, newest first.
    ListSnapshots(Box<SnapshotsSpec>),
    /// Delete one of a volume's snapshots from the team's restic repository
    /// (only one of this volume's; one already gone is done). The
    /// repository is pruned afterwards, in the background.
    ForgetSnapshot(Box<ForgetSpec>),
    /// Put a snapshot back into a volume: its service (if any) is stopped,
    /// the snapshot restored beside the data and swapped in, and the
    /// service started again, whatever happened.
    RestoreVolume(Box<RestoreSpec>),
    /// Grow a volume's claim to `size_gi` (its class must allow it). Done
    /// once asked; heartbeats report its new capacity.
    ResizeVolume {
        namespace: String,
        name: String,
        volume_id: String,
        size_gi: i64,
    },
    /// Move a volume's claim to another namespace, keeping its data: the
    /// volume behind it is kept, released and bound to a claim of the same
    /// name there.
    MoveVolume(Box<MoveVolumeSpec>),
    /// Read a database's output: the last `tail_lines` of each of
    /// its pods (since `since_seconds` ago, if given), and its events.
    /// Lines come back in `logs`; `data` has `events` and `pods` (each pod's
    /// labels that tell its part).
    FetchDatabaseLogs {
        namespace: String,
        name: String,
        tail_lines: i64,
        #[serde(default)]
        since_seconds: Option<i64>,
    },
    /// Follow a database's output, as [`FollowLogs`](Command::FollowLogs)
    /// follows a service's: the agent dials back to
    /// `/api/agent/v1/log-follows/<session_id>` and sends its pods' parts
    /// ([`LogFrame::Pods`]), the recent lines and events as
    /// [`FetchDatabaseLogs`](Command::FetchDatabaseLogs) reads them, then new
    /// lines as they're printed and the pods and events when they change.
    FollowDatabaseLogs {
        session_id: String,
        namespace: String,
        name: String,
        tail_lines: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seconds: Option<i64>,
    },
    /// Before an import into a database: connect to the source (its
    /// version, extensions and whether every table can be read) and check
    /// the database to import into is empty, from a short Job in the
    /// team's databases namespace. `data` has what it found.
    CheckDatabaseImport(Box<dbimport::ImportCheck>),
    /// Copy every file of the old static sites' store (system.rs
    /// `STATIC_STORE_*`) into Pyo Storage's `pyo-sites` that isn't there
    /// yet, again until nothing is left, then check every one arrived:
    /// the same name, size and ETag (pyo-agent's storage.rs). Run once
    /// to move a cluster's files, and again right before the old store
    /// goes. `data` is a [`SitesMoved`]. Nothing is deleted.
    MoveSiteFiles {},
    /// A step of a file import's upload into Pyo Storage's `pyo-imports`
    /// (pyo-agent's storage.rs): start its multipart upload (`data`:
    /// `{"multipart"}`), take a part over a socket the agent dials back to
    /// Pyo and store it (`data`: `{"etag"}`), or join the parts.
    ImportFile(Box<ImportFileStep>),
    /// An import's dump goes from Pyo Storage: its unfinished multipart
    /// upload, if any, and the file. One already gone is fine.
    DeleteImportFile {
        upload_id: String,
        #[serde(default)]
        multipart: String,
    },
    /// Kept requests, connections or WAF findings from the cluster's
    /// traffic store, newest first (traffic.rs). `data` is a
    /// [`traffic::TrafficAnswer`].
    QueryTraffic(Box<traffic::TrafficQuery>),
    /// Set the cluster's tailnet up from a pasted Tailscale API access
    /// token (tailscale.rs). Without `version`: only read the tailnet and
    /// say what would change (`data` is the plan). With the plan's
    /// `version`: make those changes, create the cluster's OAuth client
    /// and keep it in pyo-system, and delete the token (`data` is what
    /// happened). Nothing secret comes back. With the setup done, the
    /// OAuth clients in `delete_clients` are deleted with the same token
    /// (the team's old ones, never the one the cluster keeps now), each in
    /// `data.oldClients` ([`tailscale::OldClientDeleted`]). Older agents
    /// ignore the field and delete none.
    TailscaleSetup {
        token: String,
        #[serde(default)]
        version: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        delete_clients: Vec<String>,
    },
    /// Use this OAuth client from now on, once it signs in: pasted by hand,
    /// or the one Pyo kept before clusters kept their own. `data` is a
    /// [`tailscale::ClientState`].
    TailscaleClient {
        client_id: String,
        secret: String,
    },
    /// Check the cluster's OAuth client again, scope by scope. `data` is a
    /// [`tailscale::ClientState`].
    TailscaleTest {},
    /// Keep the cluster's names on its tailnet as Pyo wants them. `data` is
    /// a [`tailscale::TailnetSynced`].
    TailscaleSync(Box<tailscale::TailnetSync>),
    /// A single-use, preauthorized auth key with tag:pyo, for an hour, for
    /// a machine joining the tailnet. `data` has it as
    /// [`tailscale::KEY_FIELD`].
    TailscaleKey {
        description: String,
    },
    /// Whether a name is free on the cluster's tailnet, Pyo's (one of
    /// `marks`) or someone else's. `data` is a [`tailscale::NameCheck`].
    TailscaleCheckName {
        name: String,
        marks: Vec<String>,
    },
    /// Delete these names on the tailnet (only those marked with one of
    /// `marks`), then forget the cluster's OAuth client.
    TailscaleRemove {
        names: Vec<String>,
        marks: Vec<String>,
    },
    /// Call a sandbox server's daemon on the cluster's tailnet. `data` is a
    /// [`tailscale::SandboxAnswer`]. Pyo sends it no more from 0.52.0, and
    /// agents refuse it: it stays one release so an agent still parses a
    /// command an older Pyo queued.
    SandboxCall(Box<tailscale::SandboxCall>),
    /// The team's registry tokens (their hashes) for the door of the
    /// cluster's own registry: these, and no others, from now on.
    SyncRegistryTokens(Box<registry_door::RegistryTokens>),
    /// Run the cluster's Cloudflare Tunnel connector with this token: kept
    /// as the Secret pyo-system/pyo-tunnel, labelled with the tunnel's id,
    /// and the connector (re)applied. `data` is a [`TunnelReport`].
    TunnelSet { tunnel_id: String, token: String },
    /// Stop the connector and delete its token.
    TunnelRemove {},
}

// ── Releases and updates ───────────────────────────────────────────────────

/// A published release, as its `release.json` asset describes it
/// (scripts/release-manifest.ts writes it; release.yml publishes it).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    /// "0.1.0", without a "v".
    pub version: String,
    /// Pyo's own images, pinned by digest.
    pub images: ReleaseImages,
    /// The Kubernetes objects of pyo-system, as JSON, images pinned.
    pub manifests: ReleaseManifests,
    /// Migration files of this release, e.g. "0002_rate_limits.sql".
    #[serde(default)]
    pub migrations: Vec<String>,
    /// The oldest version that can update straight to this one; any when None.
    #[serde(default)]
    pub min_from: Option<String>,
    /// Never applied automatically: an admin starts it.
    #[serde(default)]
    pub manual_only: bool,
    /// What to know or do before updating (breaking changes, manual steps).
    #[serde(default)]
    pub before_you_update: Vec<String>,
    /// The release's [`rbac::access_hash`]: its agent's roles and admission
    /// policy. When it isn't the running Pyo's, every cluster without the
    /// self-update role needs its connect command after the update
    /// (updates.rs says so first, on an installation without it). The
    /// release's own agent checks it (`pyo-agent check-release`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_access: Option<String>,
    /// The database images the release's code pins itself
    /// ([`bundles::database_pins`]: MySQL's, Valkey's with its modules).
    /// With `images`, what its databases run ([`Release::database_images`]).
    /// The release's own agent checks it (`pyo-agent check-release`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_pins: Option<std::collections::BTreeMap<String, String>>,
    /// The SHA-256 of the release's pyo-server for each platform
    /// (`linux-x86_64`, `linux-aarch64`): deploy/server.sh and
    /// `pyo-server update` check the binary against it. None in releases
    /// from before pyo-server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseImages {
    pub pyo: String,
    pub agent: String,
    pub builder: String,
    /// The connection collector (connection analytics).
    #[serde(default)]
    pub flows: String,
    /// The web application firewall's processor (from pyo-waf).
    #[serde(default)]
    pub waf: String,
    /// The proxies' GeoIP database (deploy/images/geoip.Dockerfile).
    #[serde(default)]
    pub geoip: String,
    /// pyo-db-controller, which runs databases (deploy/images/pyo.Dockerfile, target db-controller).
    #[serde(default)]
    pub db_controller: String,
    /// pyo-kv, beside each KV database (deploy/images/pyo.Dockerfile, target kv).
    #[serde(default)]
    pub kv: String,
    /// pyo-static, which serves a cluster's static sites (deploy/images/pyo.Dockerfile, target static).
    #[serde(default, rename = "static")]
    pub pyo_static: String,
    /// MySQL's operator, with Pyo's patches (deploy/images/moco).
    #[serde(default)]
    pub mysql_operator: String,
    /// MySQL's backup image, with Pyo's patches (deploy/images/moco).
    #[serde(default)]
    pub mysql_backup: String,
    /// Pyo's Postgres per version (deploy/images/postgres.Dockerfile).
    #[serde(default)]
    pub postgres16: String,
    #[serde(default)]
    pub postgres17: String,
    #[serde(default)]
    pub postgres18: String,
    /// Pyo Sandbox's built-in template `base` this release ships with,
    /// from upsetdev/pyo-sandbox-images. Pyo itself takes the latest from
    /// that repo's images.json. Pyo 0.4 reads it here, so releases keep it.
    #[serde(default)]
    pub sandbox_base: String,
    /// The same for the built-in template `desktop`.
    #[serde(default)]
    pub sandbox_desktop: String,
}

impl ReleaseImages {
    /// Every image, by its key in release.json. A release pins each image
    /// scripts/release-manifest.ts writes; adding one there means adding
    /// it here (a test compares the two).
    pub fn all(&self) -> [(&'static str, &str); 16] {
        [
            ("pyo", &self.pyo),
            ("agent", &self.agent),
            ("builder", &self.builder),
            ("flows", &self.flows),
            ("waf", &self.waf),
            ("geoip", &self.geoip),
            ("dbController", &self.db_controller),
            ("kv", &self.kv),
            ("static", &self.pyo_static),
            ("mysqlOperator", &self.mysql_operator),
            ("mysqlBackup", &self.mysql_backup),
            ("postgres16", &self.postgres16),
            ("postgres17", &self.postgres17),
            ("postgres18", &self.postgres18),
            ("sandboxBase", &self.sandbox_base),
            ("sandboxDesktop", &self.sandbox_desktop),
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseManifests {
    /// Registry, BuildKit, Postgres, ClickHouse, backup store (platform.yaml).
    pub platform: Vec<serde_json::Value>,
    /// Pyo's web and worker Deployments and their Service (pyo.yaml).
    pub pyo: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeSpec {
    /// Pyo's record of this update.
    pub update_id: String,
    /// The new release's agent image: the upgrader runs from it.
    pub image: String,
    pub release: Release,
}

/// A server uses a replica on itself, else any.
pub const TRAFFIC_LOCAL: &str = "local";
/// A server uses a replica in its region, else any.
pub const TRAFFIC_REGION: &str = "region";
/// Any healthy replica in the cluster, evenly.
pub const TRAFFIC_SPREAD: &str = "spread";

/// An image pinned by digest: `repo[:tag]@sha256:<64 hex>`.
pub fn pinned_image(image: &str) -> bool {
    match image.split_once("@sha256:") {
        Some((repo, digest)) => {
            !repo.is_empty()
                && !repo.contains(char::is_whitespace)
                && digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }
        None => false,
    }
}

/// A release's version as numbers: "1.2.3" or "v1.2.3". Pre-releases and
/// anything else don't parse.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.strip_prefix('v').unwrap_or(v).split('.');
    let n = |p: Option<&str>| {
        p.filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse().ok())
    };
    let out = (n(parts.next())?, n(parts.next())?, n(parts.next())?);
    parts.next().is_none().then_some(out)
}

/// A version's place in release order, for comparing versions: a release
/// ("1.2.3" or "v1.2.3") or a release candidate ("1.2.3-rc.4"). A
/// candidate sorts by its numbers, like its release, and only below that
/// release itself (and below its later candidates). So a candidate Pyo
/// compares with other releases exactly as its release does. Anything
/// else doesn't parse. Where only a release will do (release.json's
/// version, minFrom), use [`parse_version`].
pub fn version_order(v: &str) -> Option<(u64, u64, u64, u64)> {
    let (release, rc) = match v.split_once('-') {
        None => (v, u64::MAX),
        Some((release, pre)) => {
            let n = pre.strip_prefix("rc.")?;
            if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (release, n.parse().ok().filter(|r| *r < u64::MAX)?)
        }
    };
    let (x, y, z) = parse_version(release)?;
    Some((x, y, z, rc))
}

/// Whether version `a` comes after version `b` in [`version_order`]. False
/// when either doesn't parse.
pub fn version_newer(a: &str, b: &str) -> bool {
    matches!((version_order(a), version_order(b)), (Some(a), Some(b)) if a > b)
}

impl Release {
    /// The images its databases run, by [`bundles::database_images`]' keys:
    /// Pyo's Postgres and pyo-kv from `images`, the rest from
    /// `databasePins`. One it doesn't name is left out.
    pub fn database_images(&self) -> std::collections::BTreeMap<String, String> {
        let mut out = self.database_pins.clone().unwrap_or_default();
        out.retain(|k, _| bundles::DATABASE_PINS.contains(&k.as_str()));
        for (key, image) in [
            ("postgres16", &self.images.postgres16),
            ("postgres17", &self.images.postgres17),
            ("postgres18", &self.images.postgres18),
            ("kv", &self.images.kv),
        ] {
            if !image.is_empty() {
                out.insert(key.to_owned(), image.clone());
            }
        }
        out
    }

    /// What's wrong with it, if anything: a release Pyo would apply must
    /// name its version and pin every one of Pyo's images by digest, and
    /// its manifests may only use those (or images that aren't Pyo's).
    /// None of them may be a development image ([`DEV_IMAGES`]).
    pub fn problems(&self) -> Vec<String> {
        let mut out = vec![];
        if parse_version(&self.version).is_none() {
            out.push(format!("\"{}\" isn't a release version.", self.version));
        }
        for (name, image) in self.images.all() {
            if is_dev_image(image) {
                out.push(format!("The {name} image is a development image, not a release's: {image}"));
            }
        }
        // pyo, agent and builder are required; any other image the release
        // names must be pinned too. Manifests may use only these.
        let mut ours = vec![];
        for (name, image) in self.images.all() {
            let required = matches!(name, "pyo" | "agent" | "builder");
            if image.is_empty() && !required {
                continue;
            }
            if pinned_image(image) {
                ours.push(image);
            } else {
                out.push(format!("The {name} image isn't pinned by digest: {image}"));
            }
        }
        if self.manifests.pyo.is_empty() {
            out.push("It has no manifests for Pyo.".into());
        }
        // Pyo's own images are named under one prefix, e.g. ghcr.io/upsetdev/.
        let prefix = image_repo(&self.images.pyo)
            .rsplit_once('/')
            .map(|(p, _)| format!("{p}/"))
            .unwrap_or_default();
        for o in self.manifests.platform.iter().chain(&self.manifests.pyo) {
            let mut images = vec![];
            collect_images(o, &mut images);
            for i in images {
                if is_dev_image(&i) {
                    out.push(format!("A manifest uses {i}, a development image, not a release's."));
                    continue;
                }
                let is_ours = !prefix.is_empty() && i.starts_with(&prefix);
                if is_ours && !ours.contains(&i.as_str()) {
                    out.push(format!(
                        "A manifest uses {i}, which isn't one of the release's pinned images."
                    ));
                }
            }
            for (env, key, pinned) in [
                (SANDBOX_BASE_ENV, "sandboxBase", &self.images.sandbox_base),
                (
                    SANDBOX_DESKTOP_ENV,
                    "sandboxDesktop",
                    &self.images.sandbox_desktop,
                ),
            ] {
                let mut refs = vec![];
                collect_env(o, env, &mut refs);
                for r in refs {
                    if !r.is_empty() && &r != pinned {
                        out.push(format!("{env} is {r}, not the release's {key} image."));
                    }
                }
            }
        }
        if let Some(m) = &self.min_from
            && parse_version(m).is_none()
        {
            out.push(format!("minFrom \"{m}\" isn't a version."));
        }
        out
    }

    /// Whether `current` may update straight to this release. A release
    /// candidate counts by its numbers: X.Y.Z-rc.N is as far along as X.Y.Z.
    pub fn allows_from(&self, current: &str) -> bool {
        match (
            self.min_from.as_deref().and_then(parse_version),
            version_order(current).map(|(x, y, z, _)| (x, y, z)),
        ) {
            (None, _) => true,
            (Some(min), Some(cur)) => cur >= min,
            (Some(_), None) => false,
        }
    }
}

/// Where CI publishes development images, one set per commit on dev
/// (.github/workflows/dev-images.yml): `ghcr.io/upsetdev/pyo-dev/<image>`.
/// They're signed by that workflow, not the release workflow, and a
/// release never names one ([`Release::problems`]).
pub const DEV_IMAGES: &str = "ghcr.io/upsetdev/pyo-dev/";

/// An image of [`DEV_IMAGES`], in any case, so no spelling of it passes.
pub fn is_dev_image(image: &str) -> bool {
    image
        .trim()
        .as_bytes()
        .get(..DEV_IMAGES.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(DEV_IMAGES.as_bytes()))
}

/// An image reference without its tag and digest: "ghcr.io/a/b:1@sha256:…"
/// is "ghcr.io/a/b" (a registry's port isn't a tag).
pub fn image_repo(image: &str) -> &str {
    let name = image.split('@').next().unwrap_or("");
    match name.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => repo,
        _ => name,
    }
}

/// The env var that overrides the sandbox template `base`'s image, when
/// it's pinned by digest. Releases leave it empty. When a release sets it,
/// it must be the release's `sandboxBase`.
pub const SANDBOX_BASE_ENV: &str = "PYO_SANDBOX_BASE_REF";
/// The same for the sandbox template `desktop` (the release's
/// `sandboxDesktop`).
pub const SANDBOX_DESKTOP_ENV: &str = "PYO_SANDBOX_DESKTOP_REF";

/// The values of env vars named `name` in a Kubernetes object.
pub fn collect_env(v: &serde_json::Value, name: &str, out: &mut Vec<String>) {
    match v {
        serde_json::Value::Object(m) => {
            if m.get("name").and_then(|n| n.as_str()) == Some(name)
                && let Some(serde_json::Value::String(value)) = m.get("value")
            {
                out.push(value.clone());
            }
            m.values().for_each(|x| collect_env(x, name, out));
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_env(x, name, out)),
        _ => {}
    }
}

/// Every `image` value in a Kubernetes object, and image references in its
/// containers' env (Pyo passes its agent and builder images that way).
///
/// Older Pyos run this same rule on a new release before they update to
/// it, with only the images they knew. So an env var whose name ends in
/// `_IMAGE` may only hold one of the images every supported Pyo knows
/// (the test `manifests_pass_older_pyos_checks` keeps this). A new image
/// goes in a var named otherwise, like [`SANDBOX_BASE_ENV`], and
/// [`Release::problems`] checks it by name.
pub fn collect_images(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                match (k.as_str(), x) {
                    ("image", serde_json::Value::String(s)) => out.push(s.clone()),
                    _ => collect_images(x, out),
                }
            }
            if let (Some(serde_json::Value::String(name)), Some(serde_json::Value::String(value))) =
                (m.get("name"), m.get("value"))
                && name.ends_with("_IMAGE")
            {
                out.push(value.clone());
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_images(x, out)),
        _ => {}
    }
}

/// Control messages on a terminal WebSocket, sent as text frames. Keystrokes
/// and shell output are binary frames. Without a TTY, output frames start
/// with their stream ([`STREAM_STDOUT`] or [`STREAM_STDERR`]); input frames
/// are stdin as it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TerminalFrame {
    /// Browser to shell: the terminal's size changed.
    Resize { cols: u16, rows: u16 },
    /// Client to shell: no more input (stdin is closed).
    StdinEnd,
    /// Shell to browser: connected to this replica.
    Ready { pod: String },
    /// Shell to browser: it couldn't start or broke, and why.
    Error { message: String },
    /// Shell to browser: the shell or command exited, with its exit code
    /// when known.
    Exit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
    },
}

/// What a log follow's WebSocket carries, as text frames, from the agent to
/// whoever follows ([`Command::FollowLogs`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum LogFrame {
    /// Lines, each replica's oldest first. Empty now and then while
    /// nothing is printed, so idle connections stay open.
    Lines { lines: Vec<LogLine> },
    /// It couldn't follow, and why.
    Error { message: String },
    /// A database's pods, each with the labels that tell its part, by name
    /// ([`Command::FollowDatabaseLogs`]): first, then when they change.
    Pods { pods: serde_json::Value },
    /// The cluster's events about a database, all of them: first, then
    /// when they change.
    Events { events: Vec<serde_json::Value> },
}

/// The longest a log follow lasts. Whoever follows longer opens another.
pub const LOG_FOLLOW_SECS: u64 = 3600;

/// The first byte of an output frame without a TTY: standard output.
pub const STREAM_STDOUT: u8 = 1;
/// The first byte of an output frame without a TTY: standard error.
pub const STREAM_STDERR: u8 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuilderSpec {
    pub builder_id: String,
    /// The server (its Kubernetes node name) to pin the builder to.
    pub server: String,
    /// URL the builder dials out to.
    pub api_url: String,
    /// Its login at Pyo's registry door (username `pyo-builder`), when it
    /// pushes there; empty for a cluster's own registry. Agents that give
    /// builders keys sign with those on Pyo's API; older ones send this.
    pub token: String,
    pub image: String,
    /// Registry the builder pushes to over plain HTTP (host:port).
    pub registry_host: String,
    /// BuildKit's memory request and limit, like "2Gi". Empty: the agent
    /// sizes them by the server's memory.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub buildkit_memory_request: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub buildkit_memory_limit: String,
}

// ── Builders ───────────────────────────────────────────────────────────────
// A builder (crates/pyo-builder) long-polls for build jobs with its own
// token, builds with BuildKit straight from the Git URL, pushes to Pyo's
// registry and reports the image digest.

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BuilderHeartbeat {
    pub version: String,
    /// BuildKit answered `buildctl debug workers`.
    pub buildkit: bool,
    pub cpus: u32,
    pub memory_gi: f64,
    /// Job being built right now, if any.
    pub busy_with: Option<String>,
    /// The machine's name (a builder on your own server runs with its hostname).
    #[serde(default)]
    pub hostname: Option<String>,
}

/// The files a Git build looks for by default, in order: a Dockerfile wins
/// over a Containerfile when the build context has both.
pub const BUILD_FILES: [&str; 2] = ["Dockerfile", "Containerfile"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildJob {
    pub id: String,
    pub deployment_id: String,
    pub repo_url: String,
    pub branch: String,
    /// Pinned commit, or empty to build the branch head.
    pub commit: String,
    /// Path of the Dockerfile, relative to the build context. The default
    /// ("Dockerfile") also finds a Containerfile, and a Dockerfile wins when
    /// both are there; without either, the build is zero-config.
    pub dockerfile_path: String,
    /// Directory of the repository to build ("." for the root).
    pub build_context: String,
    pub build_args: Vec<EnvVar>,
    /// Where to push, without tag: "100.x.y.z:5005/pyo/services/svc_x".
    pub push_repository: String,
    /// The registry host above, pushed to over plain HTTP.
    pub registry_host: String,
    pub timeout_seconds: u64,
    /// Repositories connected through Pyo's GitHub App.
    #[serde(default)]
    pub github_installation_id: Option<i64>,
    /// Repositories of a team's Git connection (GitLab).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_connection_id: Option<String>,
    /// Short-lived token to clone with (a GitHub App installation token, a
    /// GitLab deploy token); added when a builder claims the job, never
    /// stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_token: Option<String>,
    /// The username that goes with `clone_token` ("x-access-token" when
    /// there's none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_username: Option<String>,
    /// A static build's output may be served as static files: the builder
    /// uploads it (site.rs). Off for a service set to run as a service.
    #[serde(default)]
    pub upload_site: bool,
    /// The site's files go to the cluster's own store, not through Pyo: a
    /// Pyo with no store of its own, and a builder in the deploy's cluster
    /// (system.rs `STATIC_STORE_*`). It reports a static build as soon as
    /// it knows (`BuildProgress::static_site`), so the store is started.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub site_on_cluster: bool,
    /// With `site_on_cluster`: into Pyo Storage (system.rs `STORAGE_*`),
    /// not the old store beside `pyo-static`. Set only once Pyo Storage
    /// takes files and the cluster's `pyo-static` reads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub site_storage: bool,
    /// A folder sent with `pyo deploy` to build instead of a Git checkout:
    /// the builder fetches it from Pyo, which deletes it once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_upload: Option<SourceUpload>,
}

/// A folder uploaded to build (a gzipped tar), as a build job names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceUpload {
    pub id: String,
    /// In bytes.
    pub size: u64,
    /// Hex SHA-256 of the archive.
    pub sha256: String,
}

/// A step of a build. `stage` is "building" or "pushing" (or empty for logs only).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BuildProgress {
    pub stage: String,
    pub logs: Vec<LogLine>,
    /// Commit the branch resolved to, once known.
    pub commit: Option<String>,
    /// It's a static build whose files go to the cluster's store: known
    /// before the image is built, so the store can start meanwhile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub static_site: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BuildResult {
    pub ok: bool,
    pub commit: String,
    /// "sha256:…" of the pushed image.
    pub digest: Option<String>,
    pub tag: Option<String>,
    pub message: Option<String>,
    /// Ports the image declares with EXPOSE ("80/tcp" -> 80).
    #[serde(default)]
    pub exposed_ports: Vec<u16>,
    /// How it was built: "Dockerfile" or "Containerfile", or what Railpack detected ("Next.js", "Go", …).
    #[serde(default)]
    pub detected: Option<String>,
    /// Railpack built it as a static site or single-page app: a web server
    /// that answers `/` (its own image, so no /healthz).
    #[serde(default)]
    pub static_site: bool,
    /// Its output folder, uploaded to be served as static files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<site::SiteUpload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRef {
    pub service_id: String,
    pub name: String,
    pub namespace: String,
    /// "Deployment" or "StatefulSet".
    pub workload_kind: String,
}

/// A command run on a schedule with a service's own image and variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronTask {
    pub id: String,
    pub name: String,
    /// Cron syntax, in UTC.
    pub schedule: String,
    pub command: String,
    #[serde(default)]
    pub paused: bool,
}

/// How one of a service's cron jobs is doing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronTaskReport {
    pub id: String,
    pub suspended: bool,
    pub last_run: Option<CronRun>,
}

/// Replicas follow CPU use, and memory if `target_memory` is set, between
/// `min` and `max`. Targets are average use as a percentage of what each
/// replica reserves. The target that asks for more replicas wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Autoscale {
    pub min: i32,
    pub max: i32,
    pub target_cpu: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_memory: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploySpec {
    pub deployment_id: String,
    pub service: ServiceRef,
    pub project_id: String,
    /// The project's team, as its namespace's [`TEAM_LABEL`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub team_id: String,
    pub image: String,
    pub replicas: i32,
    /// A CronJob's schedule, in cron syntax, in UTC.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub schedule: String,
    /// What a CronJob runs, through `sh -c`. Empty runs the image's default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// The image's entrypoint, command, working directory or user replaced
    /// (a Docker Compose service's `entrypoint`, `command`, `working_dir`,
    /// `user`); none from an API that doesn't send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerOverrides>,
    /// Cron jobs that run with this service's image and variables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cron_jobs: Vec<CronTask>,
    /// The cluster's traffic mode; "" (from an older API) is [`TRAFFIC_REGION`].
    #[serde(default)]
    pub traffic_mode: String,
    /// With this set, `replicas` is only the starting size of a new service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autoscale: Option<Autoscale>,
    /// Every variable goes into a Secret of this deployment's own, which the
    /// pods read with envFrom.
    pub env: Vec<EnvVar>,
    pub ports: Vec<PortSpec>,
    /// The service's domains, which belong to it, not to a deployment: the
    /// API puts its current ones in when it hands the command out.
    pub domains: Vec<DomainSpec>,
    /// Which version of the service's domains `domains` is: it grows with
    /// each change. The agent applies the newest it has seen.
    #[serde(default)]
    pub routes_revision: i64,
    /// How long the gateway waits for a whole response on the service's
    /// domains, in seconds (0: no limit). Like `domains`, the service's
    /// own: the API puts its current one in. None: [`system::REQUEST_TIMEOUT_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout: Option<u32>,
    /// The gateway compresses responses on the service's HTTPS domains
    /// (Zstd, Brotli, Gzip): the cluster's setting, put in by the API like
    /// `domains`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compression: bool,
    /// How long a WebSocket or stream on the service's domains may stay
    /// quiet, in seconds: the cluster's default, put in by the API. None:
    /// the client policies' 1 hour ([`system::IDLE_TIMEOUT_SECS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout: Option<u32>,
    /// A new version next to this one that some visitors get. Like
    /// `domains`, the service's own: the API puts its current one in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitSpec>,
    pub resources: Resources,
    pub health_check: HealthCheck,
    pub volumes: Vec<VolumeSpec>,
    /// Give up and report failure after this long.
    pub timeout_seconds: u64,
    /// The version that was live before. If this rollout fails or is
    /// cancelled, the agent puts it back. Only set on the agent's command,
    /// never stored with a deployment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Box<DeploySpec>>,
    /// Where its pods may run: node labels, e.g. the standard
    /// `topology.kubernetes.io/region` for a service pinned to a location.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub node_selector: std::collections::BTreeMap<String, String>,
    /// Servers picked by name. With `server_tags`, its pods run only on
    /// these servers and on servers with any of those tags. Both empty:
    /// any server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_names: Vec<String>,
    /// Tags picked: every server that has one of them, now or later.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_tags: Vec<String>,
    /// The server its internet traffic leaves from (outbound.rs). None: each
    /// replica's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound: Option<outbound::Outbound>,
    /// The team's login for the image's registry, when it has one: the
    /// agent fetches it (never stored here) and pulls with it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pull_login_id: String,
    /// The project is network-isolated: only its own services, the ingress
    /// and the service's public ports reach its pods.
    #[serde(default)]
    pub network_isolation: bool,
    /// Who may reach it: its firewall. None: everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firewall: Option<firewall::Firewall>,
    /// The WAF's settings for the service; none while its WAF is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waf: Option<Waf>,
    /// A static site: its folder, served by the cluster's `pyo-static`
    /// instead of a workload of its own (site.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<site::SiteSpec>,
    /// `image` names a tag: the agent asks the registry for the digest the
    /// tag points to now and runs `image@digest`, so a node that has an
    /// older image by that tag can't run it. None: `image` runs as it is
    /// (a digest, or one Pyo resolved itself). An agent before 0.52.1
    /// ignores it ([`Capabilities::resolve_tag`] says which do).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_tag: Option<TagLookup>,
    /// The pods pull `image` on every start (`imagePullPolicy: Always`).
    /// Set by the agent only, when the tag couldn't be looked up because
    /// its registry couldn't be reached: a server then pulls the tag
    /// fresh, through its registry mirror when it has one, instead of
    /// running an older image it has by that tag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pull_always: bool,
}

/// Where the agent looks a tag up ([`DeploySpec::resolve_tag`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagLookup {
    /// The registry's API, without `/v2`: `https://ghcr.io`,
    /// `https://registry-1.docker.io`, or a registry in the cluster over
    /// plain HTTP.
    pub registry: String,
    /// The repository on that registry: `acme/web`, `library/nginx`.
    pub repository: String,
    pub tag: String,
}

/// Why a tag couldn't be looked up, as the deploy's failure says it.
#[derive(Debug, PartialEq, Eq)]
pub enum TagProblem {
    /// The registry has no such tag.
    NotFound,
    /// The registry refused: no login, or the login's refused.
    Refused,
    /// The registry, or its token service, couldn't be reached: a
    /// connection or DNS failure, or no answer in time. A server may still
    /// pull the tag through a registry mirror, so the deploy goes on with
    /// [`DeploySpec::pull_always`].
    Unreachable(String),
    /// The registry answered, but not with a digest: an error status, a
    /// token service without a token, a manifest too big.
    Answered(String),
}

impl TagProblem {
    pub fn reason(&self) -> &'static str {
        match self {
            TagProblem::NotFound => "TagNotFound",
            TagProblem::Refused => "TagRefused",
            TagProblem::Unreachable(_) | TagProblem::Answered(_) => "TagLookupFailed",
        }
    }

    /// A rollout that failed for this reason applied nothing: the live
    /// version runs as it did.
    pub fn applied_nothing(reason: &str) -> bool {
        matches!(reason, "TagNotFound" | "TagRefused" | "TagLookupFailed")
    }

    /// What a deploy says when the registry couldn't be reached
    /// ([`TagProblem::Unreachable`]) and the servers pull the tag fresh.
    pub fn pulled_fresh(image: &str, tag: &str, why: &str) -> String {
        format!(
            "Couldn't ask the registry what tag {tag} of {image} is now ({why}). The servers pull the tag fresh instead, and Pyo records its digest once it runs."
        )
    }

    /// In plain words, for `image` (its name and tag).
    pub fn message(&self, image: &str, tag: &str, with_login: bool) -> String {
        match self {
            TagProblem::NotFound => format!(
                "The registry has no tag {tag} for {image}. Push it, or deploy another tag."
            ),
            TagProblem::Refused if with_login => format!(
                "The registry refused the team's login for {image}. Check the username and token in Integrations, then deploy again."
            ),
            TagProblem::Refused => format!(
                "The registry refused to say what {image} is without a login. If it's private, add a login for its registry in Integrations, then deploy again."
            ),
            TagProblem::Unreachable(why) | TagProblem::Answered(why) => format!(
                "Couldn't ask the registry what tag {tag} of {image} is now ({why}). Deploy again, or deploy a digest."
            ),
        }
    }
}

/// The web application firewall for one service: the OWASP rules'
/// settings, and its custom rules that run first. It covers all its
/// domains. The WAF's engine runs on a cluster while any service there has
/// its WAF on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Waf {
    /// The OWASP rules' settings.
    #[serde(default)]
    pub settings: WafSettings,
    /// The service's custom rules, in order. Only those turned on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<WafRule>,
}

impl Waf {
    /// Its WAF is on (log only or block): its requests go through the
    /// WAF, custom rules first.
    pub fn on(&self) -> bool {
        self.settings.on()
    }
}

/// The OWASP rules' settings for a service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafSettings {
    /// "off", "log" (log only) or "block".
    pub mode: String,
    /// How strict: the Core Rule Set's paranoia level, 1 (fewest false
    /// alarms) to 4.
    pub level: u8,
    /// Rule ids not applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exceptions: Vec<u32>,
    /// The inbound anomaly score at which a request is blocked; 0 is the
    /// rule set's own (5).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub threshold: u32,
}

fn yes() -> bool {
    true
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn none_waiting(n: &i32) -> bool {
    *n == 0
}

/// Inbound anomaly thresholds a service can pick (5 is the rule set's own).
pub const WAF_THRESHOLDS: [u32; 4] = [5, 10, 20, 50];

impl WafSettings {
    pub fn on(&self) -> bool {
        self.mode == "log" || self.mode == "block"
    }
}

/// A custom WAF rule, as the processor runs it (pyo-waf evaluates these
/// itself, before the OWASP rules: values are data, never rule text).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafRule {
    /// Pyo's number for it, in the reserved range (`WAF_RULE_IDS`): what
    /// findings list.
    pub id: u32,
    pub name: String,
    /// "all" (every condition) or "any" (one is enough).
    #[serde(rename = "match")]
    pub matching: String,
    pub conditions: Vec<WafCondition>,
    /// "block" (403), "log", "allow" (no later rule, no OWASP rules) or
    /// "skipOwasp" (later custom rules, no OWASP rules).
    pub action: String,
}

/// One test on a request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafCondition {
    /// One of `WAF_FIELDS`.
    pub field: String,
    /// The header's or cookie's name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// One of `WAF_OPERATORS`.
    pub op: String,
    /// One value, or the list for "in".
    pub values: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub negate: bool,
}

/// Fields a condition reads.
pub const WAF_FIELDS: [&str; 10] = [
    "path",
    "query",
    "method",
    "host",
    "header",
    "userAgent",
    "cookie",
    "body",
    "ip",
    "country",
];
/// How it compares.
pub const WAF_OPERATORS: [&str; 6] = [
    "equals",
    "contains",
    "startsWith",
    "endsWith",
    "in",
    "regex",
];
pub const WAF_ACTIONS: [&str; 4] = ["block", "log", "allow", "skipOwasp"];
/// Custom rules' numbers: kept apart from the Core Rule Set's (900000 to
/// 999999) and Coraza's own.
pub const WAF_RULE_IDS: std::ops::RangeInclusive<u32> = 1_000_000..=1_999_999;
/// The most custom rules a service holds.
pub const WAF_MAX_RULES: usize = 50;
/// The most conditions one rule holds.
pub const WAF_MAX_CONDITIONS: usize = 10;
/// The most values an "in" list holds.
pub const WAF_MAX_VALUES: usize = 50;
/// A value's (or a regex's) longest length, in bytes.
pub const WAF_MAX_VALUE: usize = 256;

/// The firewall and WAF as they now stand, for every service on a cluster:
/// applied in place, without a redeploy.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FirewallSync {
    pub targets: Vec<FirewallTarget>,
    /// Some service on this cluster has its WAF on: its engine runs there.
    #[serde(default)]
    pub waf: bool,
}

/// A running service's routes: its public ports (its live deployment's) and
/// its current domains, with its firewall and WAF.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallTarget {
    pub service: ServiceRef,
    pub project_id: String,
    pub ports: Vec<PortSpec>,
    pub domains: Vec<DomainSpec>,
    /// As [`DeploySpec::routes_revision`].
    #[serde(default)]
    pub routes_revision: i64,
    /// As [`DeploySpec::request_timeout`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout: Option<u32>,
    /// As [`DeploySpec::compression`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compression: bool,
    /// As [`DeploySpec::idle_timeout`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout: Option<u32>,
    /// As [`DeploySpec::split`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitSpec>,
    #[serde(default)]
    pub network_isolation: bool,
    pub firewall: firewall::Firewall,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waf: Option<Waf>,
    /// As [`DeploySpec::site`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<site::SiteSpec>,
}

/// What a service changes about how its image starts. Empty fields keep the
/// image's own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerOverrides {
    /// Replaces the image's ENTRYPOINT.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entrypoint: Vec<String>,
    /// Replaces the image's CMD (the entrypoint's arguments).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub working_dir: String,
    /// Numeric user and group ids to run as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as_user: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as_group: Option<i64>,
}

impl ContainerOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A registry login, as the agent gets it to write a pull secret.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryLogin {
    pub host: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for RegistryLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryLogin")
            .field("host", &self.host)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvVar {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortSpec {
    pub name: String,
    pub container_port: i32,
    /// "HTTP", "TCP" or "UDP".
    pub protocol: String,
    /// "internal", "http", "nodeport" or "loadbalancer".
    pub exposure: String,
    pub public_port: Option<i32>,
    /// A public TCP or UDP port ("loadbalancer") through the gateway:
    /// a listener of its own on the proxy's servers. None: published
    /// straight from the servers (ServiceLB), as before the proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<PortProxy>,
}

impl PortSpec {
    /// The port a public TCP or UDP port answers on, outside.
    pub fn public(&self) -> i32 {
        self.public_port.unwrap_or(self.container_port)
    }

    /// A public TCP or UDP port through the gateway.
    pub fn proxied(&self) -> bool {
        self.exposure == "loadbalancer" && self.proxy.is_some()
    }

    /// A public TCP or UDP port published straight from the servers.
    pub fn direct(&self) -> bool {
        self.exposure == "loadbalancer" && self.proxy.is_none()
    }

    /// "TCP" or "UDP": HTTP is TCP underneath.
    pub fn transport(&self) -> &'static str {
        if self.protocol == "UDP" { "UDP" } else { "TCP" }
    }
}

/// A proxied TCP or UDP port's options; all off by default. The gateway
/// can't do any of them for UDP (the API refuses them there).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortProxy {
    /// Only these addresses ("allow"), or everyone but them ("deny").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_filter: Option<IpFilter>,
    /// At most this many open connections on the port, from everyone together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_limit: Option<u32>,
    /// PROXY protocol to the service: "V1" or "V2"; "" for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub send_proxy_protocol: String,
    /// Read the visitor's address from a PROXY protocol header, when one is
    /// sent (a load balancer or tunnel in front); plain connections still work.
    #[serde(default)]
    pub accept_proxy_protocol: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpFilter {
    /// "allow" (only these) or "deny" (everyone but these).
    pub mode: String,
    /// Addresses or ranges: "203.0.113.7", "198.51.100.0/24", "2001:db8::/32".
    pub cidrs: Vec<String>,
}

/// Service names can't start with this: a service's public ports that bypass
/// the gateway are published by a Service of this name and its own.
pub const PUBLIC_SERVICE_PREFIX: &str = "pyo-public-";

/// That Service's name: shortened with a hash past 63 characters.
pub fn public_service_name(name: &str) -> String {
    let full = format!("{PUBLIC_SERVICE_PREFIX}{name}");
    if full.len() <= 63 {
        return full;
    }
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    format!("{}-{h:08x}", full[..54].trim_end_matches('-'))
}

/// Ports the servers themselves need: a public port is caught on every
/// server, connections from the server itself included, so one of these
/// would cut off SSH, the server's own DNS lookups, Kubernetes or the
/// network between servers.
pub const SERVER_TCP_PORTS: [i32; 6] = [22, 53, 2379, 2380, 6443, 10250];
pub const SERVER_UDP_PORTS: [i32; 4] = [53, 8472, 51820, 51821];

/// Public ports a service can't take: the servers' own (above), and the
/// gateway's (websites on 80 and 443, their in-proxy aliases 10080
/// and 10443, and Envoy's 19000-19003).
pub fn reserved_public_port(protocol: &str, port: i32) -> Option<&'static str> {
    if protocol == "UDP" {
        return SERVER_UDP_PORTS.contains(&port).then_some(
            "The servers need this port themselves (DNS lookups, and the network between servers).",
        );
    }
    match port {
        80 | 443 => Some("Ports 80 and 443 are for websites: add a domain to the service instead."),
        10080 | 10443 => Some("The gateway uses this port for websites (80 and 443 inside it)."),
        p if system::TAILNET_PORTS.contains(&p) => {
            Some("The gateway uses this port for names on your tailnet.")
        }
        19000..=19003 => Some("The gateway uses ports 19000 to 19003 itself."),
        p if SERVER_TCP_PORTS.contains(&p) => {
            Some("The servers need this port themselves (SSH, DNS lookups, Kubernetes).")
        }
        _ => None,
    }
}

/// More TCP ports the servers need: Pyo's registry (5005), its door on the
/// tailnet (5006), the outbound servers' ([`outbound::PORT`]), and k3s's
/// own. Apart from [`SERVER_TCP_PORTS`] because
/// services may already have one. The API refuses them (`refused_server_port`),
/// and the agent's admission policy doesn't: a deploy that moves a service
/// off one and then fails has to bring its old port back.
pub const MORE_SERVER_TCP_PORTS: [i32; 9] = [5005, 5006, 6444, outbound::PORT as i32, 10248, 10249, 10256, 10257, 10259];

/// Why no service can be deployed with this public port, for those one may
/// have been saved with before.
pub fn refused_server_port(protocol: &str, port: i32) -> Option<&'static str> {
    (protocol != "UDP" && MORE_SERVER_TCP_PORTS.contains(&port))
        .then_some("Pyo and Kubernetes need this port on the servers. Pick another public port.")
}

/// Why a service can't get this public port, while one that has it keeps
/// it. `gateway`: it goes through the gateway. `pyo_here`: on the cluster
/// Pyo runs on, where the servers reach Pyo on port 8000.
pub fn refused_new_port(protocol: &str, port: i32, gateway: bool, pyo_here: bool) -> Option<&'static str> {
    match (protocol, port) {
        ("UDP", 443 | 10443) if gateway => Some(
            "HTTP/3 uses this port in the gateway. Pick another public port, or turn off \"Through the gateway\".",
        ),
        ("UDP", _) => None,
        (_, 8000) if pyo_here => Some("Pyo itself uses this port on this cluster. Pick another public port."),
        _ => refused_server_port(protocol, port),
    }
}

/// Where the gateway listens for a public port inside its pods: as
/// Envoy Gateway does, ports below 1024 move up by 10000 (no privileges
/// needed). Two proxied ports with the same one would clash.
pub fn proxy_listen_port(public: i32) -> i32 {
    if public < 1024 {
        public + 10000
    } else {
        public
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainSpec {
    pub hostname: String,
    pub port_name: String,
    /// Certificate issuer: "letsencrypt", "selfsigned", "custom" (an
    /// uploaded certificate, `certificate_id`), or "" for plain HTTP.
    #[serde(default)]
    pub tls: String,
    /// The uploaded certificate, when `tls` is "custom". The agent fetches it
    /// from the API when it applies the domain, so keys never sit in specs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub certificate_id: String,
    /// Send plain HTTP requests to HTTPS (when `tls` is set).
    #[serde(default)]
    pub redirect_https: bool,
    /// Through the cluster's Cloudflare Tunnel: "switching" (the tunnel and
    /// direct visitors both get through, while its record moves) or "on"
    /// (only the tunnel: direct connections get 403, no plain HTTP route).
    /// "": direct only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tunnel: String,
    /// Its redirects (rules.rs): requests under a path go elsewhere. A
    /// domain without a port (`port_name` "") only redirects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirects: Vec<rules::Redirect>,
    /// Its header rules (rules.rs), on its responses and on requests to
    /// the service.
    #[serde(default, skip_serializing_if = "rules::HeaderRules::is_empty")]
    pub headers: rules::HeaderRules,
    /// The path prefix it routes ("" or "/" for the whole hostname). Paths
    /// of one hostname can go to several services of a team: the longest
    /// prefix wins.
    #[serde(default, skip_serializing_if = "rules::is_root")]
    pub path: String,
    /// Send `/api/x` to the service as `/x`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strip_prefix: bool,
    /// A path of a hostname another entry holds (its listener, certificate,
    /// tunnel and CDN): the base name (`<namespace>-<service>`) of that
    /// entry's service, whose Gateway its routes join. Its `tls`,
    /// `redirect_https` and `tunnel` are that entry's, filled in by the API.
    /// "" for the entry that holds it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub primary_of: String,
}

/// A traffic split: a share of the visitors on a service's domains get a
/// new version, which runs next to the current one as a service of its own
/// in the same namespace. A visitor stays on one version by IP address
/// (the gateway picks by a hash of it), so raising the share moves nobody
/// back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitSpec {
    /// The new version's service.
    pub service: ServiceRef,
    /// How many of 100 visitors get it: 1 to 99.
    pub percent: u8,
    /// Its ports. A domain's port it doesn't have isn't split.
    pub ports: Vec<PortSpec>,
    /// Its files, when it's a static site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<site::SiteSpec>,
}

impl DomainSpec {
    /// Only redirects: no port to route to.
    pub fn redirect_only(&self) -> bool {
        self.port_name.is_empty() && !self.redirects.is_empty()
    }
    /// The path it routes: "/" for the whole hostname.
    pub fn path(&self) -> &str {
        if rules::is_root(&self.path) {
            "/"
        } else {
            &self.path
        }
    }
    /// A path of a hostname another entry holds.
    pub fn shares(&self) -> bool {
        !self.primary_of.is_empty()
    }
    /// Served through the tunnel ("switching" or "on").
    pub fn via_tunnel(&self) -> bool {
        matches!(self.tunnel.as_str(), TUNNEL_SWITCHING | TUNNEL_ON)
    }
    /// Only through the tunnel.
    pub fn tunnel_only(&self) -> bool {
        self.tunnel == TUNNEL_ON
    }
}

/// A domain's `tunnel` while its record moves: both paths answer.
pub const TUNNEL_SWITCHING: &str = "switching";
/// A domain's `tunnel` once its record points at the tunnel.
pub const TUNNEL_ON: &str = "on";

/// An uploaded certificate, as the agent gets it: the chain and its key, PEM.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TlsCertificate {
    pub certificate: String,
    pub private_key: String,
}

impl std::fmt::Debug for TlsCertificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsCertificate")
            .field("private_key", &"…")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Resources {
    pub cpu_request: i64,
    pub cpu_limit: i64,
    pub memory_request: i64,
    pub memory_limit: i64,
    /// Whole NVIDIA GPUs, all on one server; 0 for none.
    #[serde(default)]
    pub gpu: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
    /// "http", "tcp", "exec" or "none".
    #[serde(rename = "type")]
    pub kind: String,
    pub path: String,
    pub port: i32,
    pub command: String,
    pub initial_delay_seconds: i32,
    pub period_seconds: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeSpec {
    pub volume_id: String,
    /// PVC name.
    pub name: String,
    pub mount_path: String,
    pub size_gi: i64,
    pub storage_class: String,
    pub access_mode: String,
}

// ── Replies ────────────────────────────────────────────────────────────────

/// A step of an import's upload into Pyo Storage ([`Command::ImportFile`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFileStep {
    /// The upload's id: its file is `system::storage_import_object` of it.
    pub upload_id: String,
    pub step: ImportFilePart,
}

/// Which step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportFilePart {
    /// Start the multipart upload.
    Start,
    /// Part `number` (from 1): dial `/api/agent/v1/database-imports/transfers/<session_id>`,
    /// take binary frames until a text frame "end", and store them if they
    /// are `size` bytes with this SHA-256 (hex).
    Part {
        session_id: String,
        multipart: String,
        number: u32,
        size: u64,
        sha256: String,
    },
    /// Join the parts (their ETags, in order).
    Complete {
        multipart: String,
        etags: Vec<String>,
    },
}

/// What `MoveSiteFiles` did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SitesMoved {
    /// The agent's [`STORAGE_VERSION`].
    pub version: u32,
    /// Files in the old store, and their bytes.
    pub files: u64,
    pub bytes: u64,
    /// Files copied this time.
    pub copied: u64,
    /// Every file of the old store is in Pyo Storage with the same name,
    /// size and ETag, and `pyo-static`'s key reads it there.
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CommandResult {
    pub ok: bool,
    pub message: Option<String>,
    /// FetchLogs puts its lines here.
    pub logs: Vec<LogLine>,
    /// Structured results, e.g. a backup's snapshot and size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// Back up one volume or one database to the team's restic repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSpec {
    pub backup_id: String,
    pub service: ServiceRef,
    /// "volume": the claim's files. "database": a dump made by `engine`.
    /// Sent as "target": Command is tagged with "kind".
    #[serde(rename = "target")]
    pub kind: String,
    /// The volume's claim (kind "volume").
    #[serde(default)]
    pub claim: String,
    /// "postgres", "mysql", "mariadb", "mongo" or "redis" (Redis or Valkey;
    /// kind "database").
    #[serde(default)]
    pub engine: String,
    /// Tags the snapshot carries, e.g. "svc=svc_x", "volume=pg-data".
    pub tags: Vec<String>,
    /// Snapshots kept per target; older ones are forgotten and pruned.
    pub keep: u32,
    /// restic's repository, e.g. "s3:https://s3.amazonaws.com/bucket/pyo/team_x".
    pub repository: String,
    pub password: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    /// A database set up for backups: dumped as its read-only user, with
    /// the engine's client image (instead of the service's own env).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<DbConnection>,
}

/// A team's restic repository and the keys to it.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResticRepo {
    pub repository: String,
    pub password: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
}

/// List the snapshots of volume `volume_id` (tag `volume=<id>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotsSpec {
    /// Names the Job; any short id.
    pub request_id: String,
    /// Where the Job runs: the volume's namespace.
    pub namespace: String,
    pub volume_id: String,
    #[serde(flatten)]
    pub repo: ResticRepo,
}

/// Delete snapshot `snapshot_id` of volume `volume_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgetSpec {
    /// Names the Job; any short id.
    pub request_id: String,
    /// Where the Job runs: the volume's namespace.
    pub namespace: String,
    pub volume_id: String,
    pub snapshot_id: String,
    #[serde(flatten)]
    pub repo: ResticRepo,
}

/// Restore snapshot `snapshot_id` into volume `volume_id` (claim `claim`
/// in `namespace`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreSpec {
    pub restore_id: String,
    pub namespace: String,
    pub claim: String,
    pub volume_id: String,
    pub snapshot_id: String,
    /// The service that mounts it: stopped while it's restored, then
    /// started again at the size it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceRef>,
    #[serde(flatten)]
    pub repo: ResticRepo,
}

/// Move volume `volume_id`'s claim `name` from `from_namespace` to
/// `to_namespace` (made for project `project_id` of team `team_id` if it
/// isn't there yet), for service `service_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveVolumeSpec {
    pub volume_id: String,
    pub name: String,
    pub from_namespace: String,
    pub to_namespace: String,
    pub project_id: String,
    #[serde(default)]
    pub team_id: String,
    pub service_id: String,
}

/// How to reach a database, for a dump or for setting up its backup user.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DbConnection {
    /// "postgres", "mysql", "mariadb", "mongo" or "redis".
    pub engine: String,
    pub host: String,
    pub port: u16,
    /// The database to back up; empty: all of them (MySQL, MongoDB).
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
}

/// The read-only user Pyo makes in each database it backs up.
pub const BACKUP_DB_USER: &str = "pyo_backup";

/// The image with an engine's client tools (pg_dump, mysqldump, ...).
/// Each is the newest release line its dump tool supports: pg_dump dumps
/// servers as old as 9.2 but refuses newer ones, so it tracks the newest
/// PostgreSQL. Restoring a PostgreSQL dump takes pg_restore 18 or newer.
/// PostgreSQL's is the alpine image Pyo's own database runs, so a server
/// already has it. All come from Docker Hub by digest (deploy/mirrors.txt).
pub fn db_tools_image(engine: &str) -> &'static str {
    match engine {
        "postgres" => "docker.io/library/postgres:18.7-alpine@sha256:0115267ab5a509022df9319c77be365cef335adb71556c75f60f5360ee247e71",
        "mysql" => "docker.io/library/mysql:8.4@sha256:dda33f32f0a2dce4cdbf3ffc3ea4db2a99d8f3fa4f22ad41986995f5b9fa46e5",
        "mariadb" => "docker.io/library/mariadb:11.8@sha256:e1d5495f445654134f226f55a41ce0da227116f6f27f283101f405c794d841fc",
        "mongo" => "docker.io/library/mongo:8.0@sha256:479e85ced54ffb8a40dade1dcde2da2a9ae858515b9415e9cc54bfb8f0575d01",
        _ => "docker.io/valkey/valkey:8.0@sha256:3a1994e6054d97ec975adfaf05eea3c9be77aef47e61696030491a515b44f9fc",
    }
}

/// restic, pinned, from Docker Hub by digest (deploy/mirrors.txt).
pub const RESTIC_IMAGE: &str = "docker.io/restic/restic:0.20.0@sha256:93999df80d4ac6cb148e82d2ef1fe6a81996f17ff535e772723538211b31555a";

/// One step of a rollout, posted as it happens.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentProgress {
    /// A stage ("applying", "scheduling", "pulling", "starting",
    /// "waiting_ready") or a final status ("succeeded", "failed", "cancelled").
    pub status: String,
    pub events: Vec<KubeEvent>,
    pub logs: Vec<LogLine>,
    pub failure: Option<Failure>,
    /// Image that actually ran, as the node reports it
    /// ("docker.io/library/nginx@sha256:…"), once known.
    pub revision: Option<String>,
    /// On a failed or cancelled rollout with a fallback: whether the
    /// previous version was put back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back: Option<bool>,
    /// The tag couldn't be looked up before the rollout (its registry
    /// couldn't be reached), so the servers pull it fresh and `revision`
    /// says its digest once the pods run. Why, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_unresolved: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KubeEvent {
    pub at: i64,
    /// "Normal" or "Warning".
    #[serde(rename = "type")]
    pub kind: String,
    pub reason: String,
    pub object: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LogLine {
    /// When it was printed, in milliseconds since 1970.
    pub at: i64,
    /// "debug", "info", "warn" or "error".
    pub level: String,
    /// The replica that printed it.
    pub source: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub stage: String,
    pub reason: String,
    pub message: String,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Whether a Kubernetes error passes by itself: an operator's webhook or
/// API that isn't up yet, as right after it's installed (no endpoints,
/// connection refused, unavailable).
pub fn transient_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "no endpoints available",
        "connection refused",
        "failed calling webhook",
        "service unavailable",
        "the server is currently unable to handle the request",
    ]
    .iter()
    .any(|t| m.contains(t))
}

/// The standard Kubernetes labels for where a node is.
pub const REGION_LABEL: &str = "topology.kubernetes.io/region";
pub const ZONE_LABEL: &str = "topology.kubernetes.io/zone";

/// A node's location as labels, from "City, CC": the region is the country
/// code ("id"), the zone the city ("yogyakarta"), when there is one.
/// A region's name as a label value: "US East" is "us-east".
pub fn region_slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-')
        .chars()
        .take(63)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned()
}

/// A region as labels. "City, CC" (from GeoIP, or typed so): the country
/// code is the region label and the city the zone. "CC": the country only.
/// Any other name ("US East"): its slug as both.
pub fn location_labels(location: &str) -> Option<(String, Option<String>)> {
    let (city, cc) = match location.rsplit_once(',') {
        Some((c, cc)) => (c.trim(), cc.trim()),
        None => ("", location.trim()),
    };
    if cc.len() != 2 || !cc.bytes().all(|b| b.is_ascii_alphabetic()) {
        let slug = region_slug(location);
        return (!slug.is_empty()).then(|| (slug.clone(), Some(slug)));
    }
    let mut zone = String::new();
    for ch in city.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            zone.push(ch);
        } else if !zone.is_empty() && !zone.ends_with('-') {
            zone.push('-');
        }
    }
    let zone: String = zone
        .trim_end_matches('-')
        .chars()
        .take(63)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned();
    Some((cc.to_ascii_lowercase(), (!zone.is_empty()).then_some(zone)))
}

/// What the API tells the agent after a heartbeat: the location labels each
/// server should carry.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatReply {
    #[serde(default)]
    pub server_locations: Vec<ServerLocation>,
    /// Every server's tags (empty for none), as `pyo/tag-<tag>` labels.
    #[serde(default)]
    pub server_tags: Vec<ServerTags>,
    /// GPU servers: kept for GPU work (tainted) or not.
    #[serde(default)]
    pub gpu_policies: Vec<GpuPolicy>,
    /// The cluster takes public traffic: the gateway's proxies are
    /// published on its servers (every one but build-only servers). Off:
    /// they answer only inside the cluster (and, on the cluster Pyo runs
    /// on, on the tailnet). None (a reply without it): left as it is.
    #[serde(default)]
    pub public_traffic: Option<bool>,
    /// Where the cluster's free domains point: "public" or "tailscale".
    /// With "tailscale" the websites are published on every server's
    /// Tailscale address too (system.rs `TAILNET_WEB_SERVICE`), whatever
    /// the public traffic. None (a reply without it): left as it is.
    #[serde(default)]
    pub free_domain_address: Option<String>,
    /// Observability (an installation-wide setting): on, Vector ships the
    /// gateway's access logs and the servers' figures, and on the cluster
    /// Pyo runs on ClickHouse runs. Off: Vector is removed and ClickHouse
    /// stopped (its data kept). None (a reply without it): left as it is.
    #[serde(default)]
    pub observability: Option<bool>,
    /// The team of each project namespace on the cluster, as its
    /// [`TEAM_LABEL`] (one missing or changed by hand is put back).
    #[serde(default)]
    pub project_teams: Vec<ProjectTeam>,
    /// The Tailscale Services its servers host. None (a reply without
    /// it): left as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<TailnetWanted>,
    /// The public dashboard, on the cluster Pyo runs on. None (a reply
    /// without it): left as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_dashboard: Option<PublicDashboard>,
    /// The Cloudflare Tunnel connector. None (a reply without it): left as
    /// it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelWanted>,
    /// Public TCP and UDP ports are published on the servers: with public
    /// traffic, or in tunnel mode when the cluster keeps them. None (a
    /// reply without it): as `public_traffic` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ports: Option<bool>,
    /// Services' websites answer on the tailnet (the cluster's Tailnet
    /// switch). Off: the websites aren't published on the servers'
    /// Tailscale addresses, whatever `free_domain_address` says. Pyo's own
    /// tailnet names stay. None (a reply without it): on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_web: Option<bool>,
    /// The outbound server of each service on the cluster that has one, by
    /// service id. None (a reply without it): left as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound: Option<std::collections::BTreeMap<String, outbound::Outbound>>,
}

/// Whether the websites go on the servers' Tailscale addresses
/// (system.rs `TAILNET_WEB_SERVICE`): free domains point there and the
/// cluster's Tailnet switch is on.
pub fn tailnet_web_wanted(free_domain_address: &str, tailnet_web: Option<bool>) -> bool {
    free_domain_address == "tailscale" && tailnet_web != Some(false)
}

/// Pyo's dashboard on the public IP ([`system::public_dashboard_objects`]).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PublicDashboard {
    /// "pyo.203.0.113.7.nip.io". None: closed (its objects removed).
    #[serde(default)]
    pub host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTeam {
    pub namespace: String,
    pub team_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerTags {
    pub server: String,
    pub tags: Vec<String>,
}

/// Servers carry each of their tags as a label `pyo/tag-<tag>: "true"`,
/// which services placed by tag select.
pub const TAG_LABEL_PREFIX: &str = "pyo/tag-";

/// The node affinity that keeps a service's pods on the servers picked by
/// name (`kubernetes.io/hostname`) and on servers with any of the tags
/// picked: one term each, and Kubernetes takes any term. Nothing picked:
/// any server, said as a term every server matches, so that a rollout
/// always sets it and takes back what a placement change set in place.
pub fn placement_affinity(server_names: &[String], server_tags: &[String]) -> serde_json::Value {
    let mut terms: Vec<serde_json::Value> = vec![];
    if !server_names.is_empty() {
        terms.push(serde_json::json!({ "matchExpressions": [
            { "key": "kubernetes.io/hostname", "operator": "In", "values": server_names }
        ] }));
    }
    for t in server_tags.iter().filter_map(|t| valid_tag(t)) {
        terms.push(serde_json::json!({ "matchExpressions": [
            { "key": format!("{TAG_LABEL_PREFIX}{t}"), "operator": "In", "values": ["true"] }
        ] }));
    }
    if terms.is_empty() {
        terms.push(serde_json::json!({ "matchExpressions": [
            { "key": "kubernetes.io/hostname", "operator": "Exists" }
        ] }));
    }
    serde_json::json!({ "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": { "nodeSelectorTerms": terms } } })
}

/// A tag as people type it, if it's one: lowercase letters, digits and
/// dashes, up to 32 (it ends up in a label name).
pub fn valid_tag(tag: &str) -> Option<String> {
    let t = tag.trim().to_ascii_lowercase();
    let ok = !t.is_empty()
        && t.len() <= 32
        && t.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !t.starts_with('-')
        && !t.ends_with('-');
    ok.then_some(t)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerLocation {
    pub server: String,
    pub region: String,
    /// The zone label: the region's own name ("singapore", "us-east").
    /// Same-region routing and spreading go by it.
    pub zone: Option<String>,
}

#[cfg(test)]
mod location_tests {
    use super::*;

    #[test]
    fn gateway_ports_taken_reads_plainly() {
        let t = |ports: &[u16]| {
            GatewayPortsTaken { server: "server-1".into(), ports: ports.to_vec(), by: String::new() }.text()
        };
        assert_eq!(t(&[80, 443]), "Ports 80 and 443 are in use on server-1");
        assert_eq!(t(&[443]), "Port 443 is in use on server-1");
        assert_eq!(t(&[80, 443, 8443]), "Ports 80, 443 and 8443 are in use on server-1");
        assert_eq!(t(&[]), "The gateway's ports are in use on server-1");
        // Older agents send none.
        let caps: Capabilities = serde_json::from_value(serde_json::json!({
            "ingressController": "envoy", "loadBalancer": "servicelb", "loadBalancerIps": [],
            "certManager": true, "metricsServer": true, "storageClasses": [], "podCidr": "", "serviceCidr": ""
        }))
        .unwrap();
        assert!(caps.gateway_ports_taken.is_empty());
    }

    /// Ports a service may have from before: refused by the API, and not in
    /// what the admission policy lists.
    #[test]
    fn ports_the_servers_and_pyo_need() {
        assert!(MORE_SERVER_TCP_PORTS.contains(&i32::from(outbound::PORT)));
        for p in MORE_SERVER_TCP_PORTS {
            assert!(refused_server_port("TCP", p).is_some(), "{p}");
            assert!(refused_new_port("TCP", p, true, false).is_some(), "{p}");
            assert_eq!(refused_server_port("UDP", p), None, "{p}");
            assert_eq!(reserved_public_port("TCP", p), None, "{p}: a rollback may bring it back");
        }
        assert!(refused_new_port("TCP", 8000, false, true).is_some());
        assert_eq!(refused_new_port("TCP", 8000, true, false), None);
        assert_eq!(refused_new_port("UDP", 8000, true, true), None);
        for p in [443, 10443] {
            assert!(refused_new_port("UDP", p, true, false).is_some());
            assert_eq!(refused_new_port("UDP", p, false, true), None);
        }
        assert_eq!(refused_new_port("TCP", 5432, true, true), None);
    }

    #[test]
    fn host_proofs_are_hmac_sha256() {
        // As Python's hmac.new(key, b"pyo-host-proof\n" + msg, sha256) makes them.
        let p = host_proof("Jefe", "what do ya want for nothing?");
        assert_eq!(
            p,
            "cf3f5b1f4d394c848aeeb8f18944485249eaeaea4daacecf557cda76ea913086"
        );
        assert_eq!(p, host_proof("Jefe", "what do ya want for nothing?"));
        assert_ne!(
            p,
            host_proof("Jeff", "what do ya want for nothing?"),
            "another key"
        );
        assert_ne!(
            p,
            host_proof("Jefe", "what do ya want for nothing!"),
            "another token"
        );
        assert_eq!(
            host_proof(&"k".repeat(100), "t"),
            "dfb7064c9ec6922f16af181217ab758aebfe0699fcf64cb4031d064bb99e741b",
            "long keys are hashed first"
        );
    }

    #[test]
    fn same_cluster_urls() {
        assert!(in_cluster_url("http://pyo.pyo-system.svc:8000"));
        assert!(in_cluster_url(
            "http://pyo.pyo-system.svc.cluster.local:8000/api/agent/v1"
        ));
        assert!(!in_cluster_url("http://100.64.0.10:8000"));
        assert!(!in_cluster_url("https://pyo.example.com"));
    }

    #[test]
    fn delete_namespace_travels() {
        let c = Command::DeleteNamespace {
            namespace: "e2e".into(),
            project_id: "prj_1".into(),
        };
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "kind": "delete_namespace", "namespace": "e2e", "project_id": "prj_1" })
        );
        assert!(
            matches!(serde_json::from_value(v).unwrap(), Command::DeleteNamespace { namespace, project_id } if namespace == "e2e" && project_id == "prj_1")
        );
    }

    #[test]
    fn delete_volume_travels() {
        let c = Command::DeleteVolume {
            namespace: "e2e".into(),
            name: "web-data".into(),
            volume_id: "vol_1234".into(),
        };
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "kind": "delete_volume", "namespace": "e2e", "name": "web-data", "volume_id": "vol_1234" })
        );
        assert!(
            matches!(serde_json::from_value(v).unwrap(), Command::DeleteVolume { volume_id, .. } if volume_id == "vol_1234")
        );
        // Older agents' reports still read.
        let r: VolumeReport = serde_json::from_value(
            serde_json::json!({ "volumeId": "vol_1", "status": "bound", "message": null }),
        )
        .unwrap();
        assert!(r.namespace.is_empty() && r.size_gi.is_none());
    }

    /// Command is tagged with "kind": no variant may have a field of that
    /// name, or the tag is overwritten and the command can't be read back.
    #[test]
    fn backup_commands_round_trip() {
        let service = ServiceRef {
            service_id: "svc_x".into(),
            name: "x".into(),
            namespace: "ns".into(),
            workload_kind: "Deployment".into(),
        };
        let spec = BackupSpec {
            backup_id: "bkp_1".into(),
            service,
            kind: "volume".into(),
            claim: "data".into(),
            engine: String::new(),
            tags: vec!["svc=svc_x".into()],
            keep: 3,
            repository: "s3:http://store/b/t".into(),
            password: "p".into(),
            access_key: "a".into(),
            secret_key: "s".into(),
            region: "us-east-1".into(),
            connection: Some(DbConnection {
                engine: "postgres".into(),
                host: "h".into(),
                port: 5432,
                ..Default::default()
            }),
        };
        let v = serde_json::to_value(Command::Backup(Box::new(spec))).unwrap();
        assert_eq!(v["kind"], "backup");
        assert_eq!(v["target"], "volume");
        let back: Command = serde_json::from_value(v).unwrap();
        assert!(matches!(back, Command::Backup(s) if s.kind == "volume"));
        let setup = Command::DbSetup {
            namespace: "ns".into(),
            admin: DbConnection::default(),
            password: "p".into(),
        };
        let back: Command = serde_json::from_value(serde_json::to_value(setup).unwrap()).unwrap();
        assert!(matches!(back, Command::DbSetup { .. }));
    }

    #[test]
    fn pg_dump_is_new_enough() {
        // pg_dump refuses servers newer than itself.
        let tools: u32 = db_tools_image("postgres")
            .split_once('@')
            .unwrap()
            .0
            .rsplit_once(':')
            .unwrap()
            .1
            .split('.')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            system::POSTGRES_MAJORS
                .iter()
                .all(|m| m.parse::<u32>().unwrap() <= tools)
        );
    }

    #[test]
    fn tags() {
        assert_eq!(valid_tag(" GPU ").as_deref(), Some("gpu"));
        assert_eq!(valid_tag("eu-west-1").as_deref(), Some("eu-west-1"));
        assert_eq!(valid_tag("-x"), None);
        assert_eq!(valid_tag("a b"), None);
        assert_eq!(valid_tag(&"x".repeat(33)), None);
        // Prefix plus the longest tag is still a valid label name (63 max after the slash).
        assert!(format!("tag-{}", "x".repeat(32)).len() <= 63);
    }

    #[test]
    fn placement_is_one_affinity_term_per_pick() {
        let terms = |names: &[&str], tags: &[&str]| {
            let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            let tags: Vec<String> = tags.iter().map(|s| s.to_string()).collect();
            placement_affinity(&names, &tags)["nodeAffinity"]
                ["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"]
                .clone()
        };
        // Nothing picked: every server, still said, so a rollout sets it.
        assert_eq!(
            terms(&[], &[]),
            serde_json::json!([{ "matchExpressions": [{ "key": "kubernetes.io/hostname", "operator": "Exists" }] }])
        );
        // Servers by name, and each tag on its own: any of them will do.
        assert_eq!(
            terms(&["server-1", "gpu-box"], &["gpu", "eu"]),
            serde_json::json!([
                { "matchExpressions": [{ "key": "kubernetes.io/hostname", "operator": "In", "values": ["server-1", "gpu-box"] }] },
                { "matchExpressions": [{ "key": "pyo/tag-gpu", "operator": "In", "values": ["true"] }] },
                { "matchExpressions": [{ "key": "pyo/tag-eu", "operator": "In", "values": ["true"] }] },
            ])
        );
        // A tag that can't be a label is left out, not sent.
        assert_eq!(terms(&[], &["a b"]).as_array().unwrap().len(), 1);
        assert_eq!(
            terms(&[], &["a b"])[0]["matchExpressions"][0]["operator"],
            "Exists"
        );
    }

    #[test]
    fn labels() {
        assert_eq!(
            location_labels("Yogyakarta, ID"),
            Some(("id".into(), Some("yogyakarta".into())))
        );
        assert_eq!(
            location_labels("São Paulo, BR"),
            Some(("br".into(), Some("s-o-paulo".into())))
        );
        assert_eq!(location_labels("DE"), Some(("de".into(), None)));
        assert_eq!(
            location_labels("Frankfurt"),
            Some(("frankfurt".into(), Some("frankfurt".into())))
        );
        assert_eq!(
            location_labels("US East"),
            Some(("us-east".into(), Some("us-east".into())))
        );
        assert_eq!(location_labels("!!"), None);
        assert_eq!(region_slug("US East"), "us-east");
        assert_eq!(region_slug("  Singapore (A) "), "singapore-a");
        assert_eq!(region_slug("!!"), "");
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;
    use serde_json::json;

    const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A flat name, as deploy/pyo-images.json has it: pyo, or pyo-<name>.
    fn flat(n: &str) -> String {
        if n == "pyo" {
            n.into()
        } else {
            format!("pyo-{n}")
        }
    }

    fn release() -> Release {
        let img = |n: &str| format!("ghcr.io/upsetdev/{}:0.2.0@sha256:{D}", flat(n));
        Release {
            version: "0.2.0".into(),
            images: ReleaseImages {
                pyo: img("pyo"),
                agent: img("agent"),
                builder: img("builder"),
                flows: img("flows"),
                waf: img("waf"),
                geoip: img("geoip"),
                db_controller: img("db-controller"),
                kv: img("kv"),
                pyo_static: img("static"),
                mysql_operator: img("mysql-operator"),
                mysql_backup: img("mysql-backup"),
                postgres16: format!("ghcr.io/upsetdev/pyo-postgres:16-0.2.0@sha256:{D}"),
                postgres17: format!("ghcr.io/upsetdev/pyo-postgres:17-0.2.0@sha256:{D}"),
                postgres18: format!("ghcr.io/upsetdev/pyo-postgres:18-0.2.0@sha256:{D}"),
                sandbox_base: format!("ghcr.io/upsetdev/pyo-sandbox-images/base@sha256:{D}"),
                sandbox_desktop: format!("ghcr.io/upsetdev/pyo-sandbox-images/desktop@sha256:{D}"),
            },
            manifests: ReleaseManifests {
                platform: vec![
                    json!({ "kind": "StatefulSet", "spec": { "template": { "spec": { "containers": [{ "name": "pg", "image": "postgres:18.6-alpine" }] } } } }),
                ],
                pyo: vec![
                    json!({ "kind": "Deployment", "spec": { "template": { "spec": { "containers": [{
                    "name": "pyo", "image": img("pyo"),
                    "env": [{ "name": "PYO_AGENT_IMAGE", "value": img("agent") }, { "name": "PYO_BUILDER_IMAGE", "value": img("builder") }, { "name": SANDBOX_BASE_ENV, "value": "" }, { "name": SANDBOX_DESKTOP_ENV, "value": "" }],
                }] } } } }),
                ],
            },
            ..Default::default()
        }
    }

    /// What a release's databases run: Pyo's own images and the pins its
    /// code carries, under the keys a bundle's are compared by.
    #[test]
    fn a_release_names_its_database_images() {
        let mut r = release();
        let images = r.database_images();
        assert_eq!(
            images.keys().map(String::as_str).collect::<Vec<_>>(),
            ["kv", "postgres16", "postgres17", "postgres18"]
        );
        assert_eq!(images["postgres18"], r.images.postgres18);
        r.database_pins = Some(
            [("mysql", "m@sha256:1"), ("other", "x")]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
        );
        let images = r.database_images();
        assert_eq!(images["mysql"], "m@sha256:1");
        assert!(!images.contains_key("other"));
        // As release.json spells it, and left out when a release has none.
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["databasePins"]["mysql"], "m@sha256:1");
        assert!(serde_json::to_value(release()).unwrap().get("databasePins").is_none());
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_version("v10.0.3"), Some((10, 0, 3)));
        assert!(parse_version("0.2.0-rc.1").is_none());
        assert!(parse_version("0.2").is_none());
        assert!(parse_version("0.2.0.1").is_none());
        assert!(parse_version("0.2.x").is_none());
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
    }

    /// A release candidate sorts by its numbers, like its release, and
    /// only below that release. Nothing else that isn't a release parses.
    #[test]
    fn release_candidates_sort_like_their_release() {
        assert_eq!(version_order("0.52.0"), Some((0, 52, 0, u64::MAX)));
        assert_eq!(version_order("v0.52.0-rc.1"), Some((0, 52, 0, 1)));
        for v in ["0.52.0-rc", "0.52.0-rc.", "0.52.0-rc.1x", "0.52.0-beta.1", "0.52.0-", "0.52-rc.1", "", "dev"] {
            assert_eq!(version_order(v), None, "{v}");
        }
        // Against other releases, a candidate is its release.
        for (a, b) in [("0.52.0-rc.1", "0.51.0"), ("0.52.0-rc.1", "0.51.9"), ("0.10.0-rc.1", "0.9.9")] {
            assert!(version_newer(a, b), "{a} after {b}");
            assert!(!version_newer(b, a), "{b} not after {a}");
            let release = a.split('-').next().unwrap();
            assert!(version_newer(release, b) && !version_newer(b, release));
        }
        assert!(!version_newer("0.52.0-rc.1", "0.52.1"));
        assert!(version_newer("0.52.1", "0.52.0-rc.1"));
        // Its own release comes after it, and later candidates do too.
        assert!(version_newer("0.52.0", "0.52.0-rc.1"));
        assert!(!version_newer("0.52.0-rc.1", "0.52.0"));
        assert!(version_newer("0.52.0-rc.10", "0.52.0-rc.2"));
        assert!(!version_newer("0.52.0-rc.1", "0.52.0-rc.1"));
        assert!(!version_newer("0.52.0-rc.1", ""));
        assert!(!version_newer("dev", "0.52.0-rc.1"));
    }

    #[test]
    fn digests() {
        assert!(pinned_image(&format!("ghcr.io/upsetdev/pyo@sha256:{D}")));
        assert!(pinned_image(&format!(
            "127.0.0.1:5005/pyo/pyo:1@sha256:{D}"
        )));
        assert!(!pinned_image("ghcr.io/upsetdev/pyo:0.2.0"));
        assert!(!pinned_image(&format!(
            "ghcr.io/upsetdev/pyo@sha256:{}",
            &D[1..]
        )));
        assert!(!pinned_image(&format!(
            "ghcr.io/upsetdev/pyo@sha256:{}",
            D.to_uppercase()
        )));
        assert_eq!(
            image_repo(&format!("127.0.0.1:5005/pyo/pyo:1@sha256:{D}")),
            "127.0.0.1:5005/pyo/pyo"
        );
        assert_eq!(
            image_repo("127.0.0.1:5005/pyo/pyo"),
            "127.0.0.1:5005/pyo/pyo"
        );
    }

    #[test]
    fn a_good_release_has_no_problems() {
        assert!(
            release().problems().is_empty(),
            "{:?}",
            release().problems()
        );
    }

    #[test]
    fn releases_must_pin_their_images() {
        let mut r = release();
        r.images.agent = "ghcr.io/upsetdev/pyo-agent:0.2.0".into();
        assert!(
            r.problems()
                .iter()
                .any(|p| p.contains("agent image isn't pinned"))
        );
        // A manifest naming one of Pyo's images that isn't the pinned one.
        let mut r = release();
        r.manifests.pyo[0]["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"] =
            json!("ghcr.io/upsetdev/pyo-agent:latest");
        assert!(
            r.problems().iter().any(|p| p.contains("agent:latest")),
            "{:?}",
            r.problems()
        );
        let mut r = release();
        r.manifests.pyo.clear();
        assert!(!r.problems().is_empty());
    }

    /// CI's development images are never a release's, pinned or not, as
    /// an image of the release or in its manifests (issue #46's dev
    /// images: ghcr.io/upsetdev/pyo-dev/).
    #[test]
    fn releases_never_take_development_images() {
        let dev = |n: &str| format!("ghcr.io/upsetdev/pyo-dev/{n}:0123456789ab@sha256:{D}");
        assert!(release().problems().is_empty(), "{:?}", release().problems());
        let mut r = release();
        r.images.agent = dev("agent");
        assert!(
            r.problems().iter().any(|p| p.contains("agent image is a development image")),
            "{:?}",
            r.problems()
        );
        // Even when the manifests use it as the release's pinned image.
        let mut r = release();
        r.images.pyo = dev("pyo");
        r.manifests.pyo[0]["spec"]["template"]["spec"]["containers"][0]["image"] = json!(dev("pyo"));
        assert!(r.problems().iter().any(|p| p.contains("pyo image is a development image")), "{:?}", r.problems());
        assert!(r.problems().iter().any(|p| p.contains("a development image, not a release's.")), "{:?}", r.problems());
        let mut r = release();
        r.manifests.pyo[0]["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"] =
            json!(dev("agent").to_uppercase().replacen("SHA256", "sha256", 1));
        assert!(r.problems().iter().any(|p| p.contains("development image")), "{:?}", r.problems());
        assert!(is_dev_image(&dev("waf")));
        for other in [
            "ghcr.io/upsetdev/pyo-agent:0.2.0",
            "ghcr.io/upsetdev/pyo-dev:1",
            "ghcr.io/upsetdev/pyo-devx/agent:1",
            "docker.io/upsetdev/pyo-agent:0.2.0",
            "ghcr.io/upsetdev/pyo-d€v/agent:1",
            "",
        ] {
            assert!(!is_dev_image(other), "{other}");
        }
    }

    /// v0.1.0's release.json as published: its upgrader refused it, as
    /// only pyo, agent and builder counted as the release's images.
    fn v0_1_0() -> (Release, serde_json::Value) {
        let text = include_str!("../testdata/release-0.1.0.json");
        (
            serde_json::from_str(text).unwrap(),
            serde_json::from_str(text).unwrap(),
        )
    }

    #[test]
    fn the_published_release_has_no_problems() {
        let (r, _) = v0_1_0();
        assert!(r.problems().is_empty(), "{:?}", r.problems());
    }

    /// `server` is read, and a key this type doesn't know is ignored, as
    /// `verifier`, `scripts` and `sandboxGvisor` are: older Pyos read
    /// newer releases' release.json.
    #[test]
    fn release_json_reads_server_and_ignores_unknown_keys() {
        let (_, mut raw) = v0_1_0();
        assert_eq!(serde_json::from_value::<Release>(raw.clone()).unwrap().server, None);
        let sum = "a".repeat(64);
        raw["server"] = json!({ "linux-x86_64": sum, "linux-aarch64": sum });
        raw["somethingNewer"] = json!({ "x": 1 });
        let r: Release = serde_json::from_value(raw).unwrap();
        let server = r.server.unwrap();
        assert_eq!(server["linux-x86_64"], sum);
        assert_eq!(server.len(), 2);
    }

    #[test]
    fn every_image_release_json_pins_is_read() {
        let (r, raw) = v0_1_0();
        // Each of its images is a field here, with the same value (an
        // image added since, pyo-static's, is empty).
        let mut images = serde_json::to_value(&r.images).unwrap();
        images.as_object_mut().unwrap().retain(|k, v| {
            !(matches!(k.as_str(), "static" | "sandboxBase" | "sandboxDesktop") && v == "")
        });
        assert_eq!(images, raw["images"]);
        for (name, image) in r.images.all() {
            if matches!(name, "static" | "sandboxBase" | "sandboxDesktop") && image.is_empty() {
                continue;
            }
            assert!(pinned_image(image), "{name}: {image}");
        }
        // And all() names every field.
        let fields = serde_json::to_value(ReleaseImages::default()).unwrap();
        let mut fields: Vec<&str> = fields
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut named: Vec<&str> = ReleaseImages::default()
            .all()
            .iter()
            .map(|(n, _)| *n)
            .collect();
        fields.sort();
        named.sort();
        assert_eq!(fields, named);
    }

    /// The third-party images Pyo's code runs are the ones
    /// deploy/mirrors.txt lists, from their source on Docker Hub, pinned by
    /// the same digest (scripts/check-images.sh checks the rest).
    #[test]
    fn third_party_images_are_the_listed_ones() {
        let listed: Vec<&str> = include_str!("../../../deploy/mirrors.txt")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        for l in &listed {
            assert!(l.starts_with("docker.io/") && pinned_image(l), "{l}");
        }
        let mut images: Vec<&str> = ["postgres", "mysql", "mariadb", "mongo", "valkey"]
            .map(db_tools_image)
            .to_vec();
        images.extend([
            RESTIC_IMAGE,
            system::CLOUDFLARED_IMAGE,
            system::ENVOY_GATEWAY_IMAGE,
            system::ENVOY_IMAGE,
        ]);
        for image in images {
            assert!(listed.contains(&image), "{image} isn't in deploy/mirrors.txt");
        }
        // pg_dump's image is the one Pyo's own database runs.
        let platform = include_str!("../../../deploy/k8s/platform.yaml");
        assert!(platform.contains(&format!("image: {}\n", db_tools_image("postgres"))));
    }

    /// Pyo's own images, as deploy/pyo-images.json lists them: their flat
    /// names and the keys release.json names them by.
    fn own_images() -> Vec<serde_json::Value> {
        let list: serde_json::Value =
            serde_json::from_str(include_str!("../../../deploy/pyo-images.json")).unwrap();
        list["images"].as_array().unwrap().clone()
    }

    /// The images scripts/release-manifest.ts writes into release.json are
    /// the ones a release is checked against, so a new image can't be
    /// published without the upgrader accepting it. It takes them from
    /// deploy/pyo-images.json.
    #[test]
    fn release_manifest_script_writes_these_images() {
        let script = include_str!("../../../scripts/release-manifest.ts");
        assert!(script.contains("readFileSync(\"deploy/pyo-images.json\""));
        for key in ["sandboxBase", "sandboxDesktop"] {
            assert!(
                script.contains(&format!("pinned.{key} = sandboxRef(")),
                "release-manifest.ts sets {key}"
            );
        }
        let majors = script
            .split_once("for (const major of [")
            .and_then(|(_, rest)| rest.split_once(']'))
            .expect("release-manifest.ts lists Postgres versions")
            .0;
        let majors: Vec<String> = majors
            .split(',')
            .map(|m| format!("postgres{}", m.trim().trim_matches('"')))
            .collect();
        let postgres = own_images()
            .into_iter()
            .find(|i| i["placeholder"] == "postgres")
            .unwrap();
        assert_eq!(postgres["keys"], json!(majors));
        let mut keys: Vec<String> = own_images()
            .iter()
            .flat_map(|i| i["keys"].as_array().unwrap().clone())
            .map(|k| k.as_str().unwrap().to_owned())
            .collect();
        keys.sort();
        let mut ours: Vec<String> = ReleaseImages::default()
            .all()
            .iter()
            .map(|(n, _)| n.to_string())
            .collect();
        ours.sort();
        assert_eq!(keys, ours);
    }

    /// The flat names: one folder, ghcr.io/upsetdev/ (or docker.io/upsetdev/),
    /// with every name pyo or pyo-<something>, each once. The old nested
    /// name is the placeholder under ghcr.io/upsetdev/pyo/.
    #[test]
    fn own_images_have_flat_names() {
        let list: serde_json::Value =
            serde_json::from_str(include_str!("../../../deploy/pyo-images.json")).unwrap();
        assert_eq!(
            list["registries"],
            json!(["ghcr.io/upsetdev", "docker.io/upsetdev"])
        );
        assert_eq!(list["old"]["prefix"], "ghcr.io/upsetdev/pyo");
        let until = list["old"]["until"].as_str().unwrap();
        assert!(until.len() == 10 && until.as_bytes()[4] == b'-', "{until}");
        let mut names = vec![];
        for i in own_images() {
            let name = i["name"].as_str().unwrap();
            assert!(
                name == "pyo"
                    || name.strip_prefix("pyo-").is_some_and(|r| !r.is_empty()
                        && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')),
                "{name}"
            );
            assert!(!name.contains('/'), "{name} is flat");
            if let Some(p) = i["placeholder"].as_str() {
                // The flat name is the placeholder with pyo- in front.
                assert!((name, p) == ("pyo", "pyo") || name.strip_prefix("pyo-") == Some(p), "{name}");
            }
            names.push(name.to_owned());
        }
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count, "each name once");
    }

    #[test]
    fn unpinned_images_of_ours_are_refused() {
        let (r, _) = v0_1_0();
        let prefix = "ghcr.io/upsetdev/pyo";
        let with = |image: String| {
            let mut r = r.clone();
            let deployment = r
                .manifests
                .pyo
                .iter_mut()
                .find(|o| o["kind"] == "Deployment")
                .unwrap();
            deployment["spec"]["template"]["spec"]["containers"][0]["image"] = json!(image);
            r.problems()
        };
        // One of Pyo's images that the release doesn't pin, by tag or digest.
        for image in [
            format!("{prefix}/x:0.1.0"),
            format!("{prefix}/x:0.1.0@sha256:{D}"),
            format!("{prefix}/flows:0.1.0"),
            format!("{prefix}/flows:0.1.0@sha256:{D}"),
            format!("{prefix}/postgres:18-0.1.0"),
        ] {
            let p = with(image.clone());
            assert!(
                p.iter()
                    .any(|p| p.contains(&image) && p.contains("isn't one of")),
                "{image}: {p:?}"
            );
        }
        // Another of its pinned images is fine anywhere; so is anyone else's.
        assert!(with(r.images.mysql_backup.clone()).is_empty());
        assert!(with("docker.io/library/busybox:1".into()).is_empty());
        // An image the release names must be pinned itself.
        let mut bad = r.clone();
        bad.images.flows = format!("{prefix}/flows:0.1.0");
        assert!(
            bad.problems()
                .iter()
                .any(|p| p.contains("flows image isn't pinned")),
            "{:?}",
            bad.problems()
        );
        // and the manifests that use the old pin no longer match it.
        assert!(bad.problems().iter().any(|p| p.contains("isn't one of")));
    }

    #[test]
    fn the_sandbox_refs_are_empty_or_the_pinned_ones() {
        // Releases leave them empty: Pyo takes images.json's.
        assert!(
            release().problems().is_empty(),
            "{:?}",
            release().problems()
        );
        let env = |r: &mut Release, i: usize, v: String| {
            r.manifests.pyo[0]["spec"]["template"]["spec"]["containers"][0]["env"][i]["value"] =
                json!(v);
        };
        // When one is set, it's the release's.
        let mut r = release();
        let base = r.images.sandbox_base.clone();
        env(&mut r, 2, base);
        assert!(r.problems().is_empty(), "{:?}", r.problems());
        env(
            &mut r,
            2,
            format!("ghcr.io/upsetdev/pyo-sandbox-base:0.2.1@sha256:{D}"),
        );
        assert!(
            r.problems()
                .iter()
                .any(|p| p.starts_with("PYO_SANDBOX_BASE_REF is")),
            "{:?}",
            r.problems()
        );
        let mut r = release();
        env(
            &mut r,
            3,
            format!("ghcr.io/upsetdev/pyo-sandbox-desktop:0.2.1@sha256:{D}"),
        );
        assert!(
            r.problems()
                .iter()
                .any(|p| p.starts_with("PYO_SANDBOX_DESKTOP_REF is")),
            "{:?}",
            r.problems()
        );
        // The images live in another repository than Pyo's own, and must
        // be pinned all the same: Pyo 0.4 checks that too.
        let mut r = release();
        r.images.sandbox_base = "ghcr.io/upsetdev/pyo-sandbox-images/base:24.04".into();
        assert!(
            r.problems()
                .iter()
                .any(|p| p.contains("sandboxBase image isn't pinned")),
            "{:?}",
            r.problems()
        );
    }

    /// Before updating, an older Pyo checks the new release with its own
    /// rule: every `image` and every env var named `*_IMAGE` that's one of
    /// Pyo's must be one of the release's images it knows. 0.4.0 knew these.
    /// A new image has to go in an env var named otherwise.
    #[test]
    fn manifests_pass_older_pyos_checks() {
        const KNOWN_TO_0_4_0: &[&str] = &[
            "pyo",
            "agent",
            "builder",
            "flows",
            "waf",
            "geoip",
            "db-controller",
            "kv",
            "static",
            "mysql-operator",
            "mysql-backup",
            "postgres",
        ];
        let docs: Vec<serde_json::Value> = [
            include_str!("../../../deploy/k8s/platform.yaml"),
            include_str!("../../../deploy/k8s/pyo.yaml"),
        ]
        .join("\n---\n")
        .split("\n---")
        .filter_map(|d| serde_norway::from_str::<serde_json::Value>(d).ok())
        .filter(|d| d.is_object())
        .collect();
        assert!(docs.len() > 5, "the manifests parse");
        let mut images = vec![];
        for d in &docs {
            collect_images(d, &mut images);
        }
        let ours: Vec<&String> = images
            .iter()
            .filter(|i| i.starts_with("__IMAGES__/"))
            .collect();
        assert!(ours.len() > 5, "{images:?}");
        for i in ours {
            let name = i["__IMAGES__/".len()..].split(':').next().unwrap();
            assert!(
                KNOWN_TO_0_4_0.contains(&name),
                "{i}: Pyo 0.4.0 would refuse a release that has it. Name its env var otherwise."
            );
        }
        // The sandbox templates' overrides keep their names, which releases
        // leave empty (scripts/release-manifest.ts).
        let mut refs = vec![];
        for d in &docs {
            collect_env(d, SANDBOX_BASE_ENV, &mut refs);
        }
        assert_eq!(refs, vec!["__SANDBOX_BASE_REF__".to_string()]);
        let mut refs = vec![];
        for d in &docs {
            collect_env(d, SANDBOX_DESKTOP_ENV, &mut refs);
        }
        assert_eq!(refs, vec!["__SANDBOX_DESKTOP_REF__".to_string()]);
    }

    /// The release this tree would publish, as scripts/release-manifest.ts
    /// writes it: deploy/k8s's manifests with Pyo's images pinned under
    /// their flat names in ghcr.io/upsetdev/, and the sandbox overrides
    /// left empty.
    fn release_of_this_tree() -> Release {
        let tag = format!("0.0.0@sha256:{D}");
        let ours = |n: &str| format!("ghcr.io/upsetdev/{}:{tag}", flat(n));
        let manifests = |text: &str| -> Vec<serde_json::Value> {
            let mut text = text.to_owned();
            for i in own_images() {
                if let Some(p) = i["placeholder"].as_str() {
                    let name = i["name"].as_str().unwrap();
                    text = text.replace(
                        &format!("__IMAGES__/{p}:"),
                        &format!("ghcr.io/upsetdev/{name}:"),
                    );
                }
            }
            let text = text
                .replace("__TAG__", &tag)
                .replace("__SANDBOX_BASE_REF__", "")
                .replace("__SANDBOX_DESKTOP_REF__", "");
            for left in ["__IMAGES__", "__TAG__", "__SANDBOX_"] {
                assert!(!text.contains(left), "a manifest still has {left}");
            }
            text.split("\n---")
                .filter_map(|d| serde_norway::from_str::<serde_json::Value>(d).ok())
                .filter(|d| d.is_object())
                .collect()
        };
        Release {
            version: "0.0.0".into(),
            images: ReleaseImages {
                pyo: ours("pyo"),
                agent: ours("agent"),
                builder: ours("builder"),
                flows: ours("flows"),
                waf: ours("waf"),
                geoip: ours("geoip"),
                db_controller: ours("db-controller"),
                kv: ours("kv"),
                pyo_static: ours("static"),
                mysql_operator: ours("mysql-operator"),
                mysql_backup: ours("mysql-backup"),
                postgres16: format!("ghcr.io/upsetdev/pyo-postgres:16-{tag}"),
                postgres17: format!("ghcr.io/upsetdev/pyo-postgres:17-{tag}"),
                postgres18: format!("ghcr.io/upsetdev/pyo-postgres:18-{tag}"),
                sandbox_base: format!("ghcr.io/upsetdev/pyo-sandbox-images/base@sha256:{D}"),
                sandbox_desktop: format!("ghcr.io/upsetdev/pyo-sandbox-images/desktop@sha256:{D}"),
            },
            manifests: ReleaseManifests {
                platform: manifests(include_str!("../../../deploy/k8s/platform.yaml")),
                pyo: manifests(include_str!("../../../deploy/k8s/pyo.yaml")),
            },
            ..Default::default()
        }
    }

    /// The rule installed Pyos (0.1.0 to 0.52.0) run on a release before
    /// they update to it, copied from v0.51.0's `Release::problems` as it
    /// shipped. It can't change on those installs. The folder of the
    /// release's `pyo` image is Pyo's own: a manifest image in it must be
    /// one the release pins.
    fn refused_by_0_51_0(r: &Release) -> Vec<String> {
        let ours: Vec<&str> = r.images.all().iter().map(|(_, i)| *i).collect();
        let prefix = image_repo(&r.images.pyo)
            .rsplit_once('/')
            .map(|(p, _)| format!("{p}/"))
            .unwrap_or_default();
        let mut out = vec![];
        for o in r.manifests.platform.iter().chain(&r.manifests.pyo) {
            let mut images = vec![];
            collect_images(o, &mut images);
            for i in images {
                if !prefix.is_empty() && i.starts_with(&prefix) && !ours.contains(&i.as_str()) {
                    out.push(i);
                }
            }
        }
        out
    }

    /// Installed Pyos check a release with their own rule before they
    /// update to it, and can't be changed once shipped. Every Pyo from
    /// 0.1.0 to 0.52.0 refuses a release whose manifests use an image in
    /// the folder of the release's `pyo` image that the release doesn't
    /// pin. With flat names that folder is ghcr.io/upsetdev/, so no
    /// third-party image may be there (they come from Docker Hub). So the
    /// release this tree makes must pass that rule. cargo test runs in CI
    /// and in the release workflow's first job, before anything is
    /// published.
    #[test]
    fn installed_pyos_accept_the_release_this_tree_makes() {
        let r = release_of_this_tree();
        assert!(r.manifests.platform.len() > 3 && r.manifests.pyo.len() > 1);
        let problems = r.problems();
        assert!(
            problems.is_empty(),
            "Installed Pyos would refuse to update to this release:\n{}",
            problems.join("\n")
        );
        // The rule as 0.51.0 and 0.52.0 run it, on this release: Pyo's
        // own folder is ghcr.io/upsetdev/.
        assert_eq!(image_repo(&r.images.pyo), "ghcr.io/upsetdev/pyo");
        let refused = refused_by_0_51_0(&r);
        assert!(
            refused.is_empty(),
            "Pyo 0.51.0 and 0.52.0 would refuse to update to this release. These images are \
             under ghcr.io/upsetdev/ but the release doesn't pin them: {refused:?}. Third-party \
             images come from Docker Hub (deploy/mirrors.txt)."
        );
        // v0.51.0's rule for its own nested names, kept here as is: a
        // change to problems() mustn't hide what installed Pyos refuse.
        let pinned: Vec<&str> = r.images.all().iter().map(|(_, i)| *i).collect();
        let mut images = vec![];
        for o in r.manifests.platform.iter().chain(&r.manifests.pyo) {
            collect_images(o, &mut images);
        }
        let refused: Vec<&String> = images
            .iter()
            .filter(|i| i.starts_with("ghcr.io/upsetdev/pyo/") && !pinned.contains(&i.as_str()))
            .collect();
        assert!(
            refused.is_empty(),
            "Pyo 0.51.0 would refuse to update to this release. These images are under \
             ghcr.io/upsetdev/pyo/ but aren't Pyo's own: {refused:?}. Third-party images \
             come from Docker Hub (deploy/mirrors.txt)."
        );
        // The manifests use Pyo's flat names and third-party images, so the
        // rule had something to see.
        assert!(images.iter().any(|i| i.starts_with("docker.io/")), "{images:?}");
        assert!(
            images
                .iter()
                .any(|i| i.starts_with("ghcr.io/upsetdev/pyo-agent:")),
            "{images:?}"
        );
    }

    /// The rule with flat names: Pyo's folder is ghcr.io/upsetdev/, so an
    /// image there that the release doesn't pin is refused, by this Pyo
    /// and by 0.51.0 and 0.52.0. That's why third-party images left
    /// ghcr.io/upsetdev/pyo-mirror/ with the rename, and why a manifest
    /// can't use an old nested name.
    #[test]
    fn the_folder_of_pyos_own_images_is_ghcr_io_upsetdev() {
        let r = release_of_this_tree();
        let with = |image: String| {
            let mut bad = r.clone();
            bad.manifests.platform.push(json!({ "kind": "Pod", "spec": { "containers": [{
                "name": "x", "image": image,
            }] } }));
            (bad.problems(), refused_by_0_51_0(&bad))
        };
        for image in [
            // A copy of a third-party image under Pyo's folder.
            format!("ghcr.io/upsetdev/pyo-mirror/registry:3.1.2@sha256:{D}"),
            // An old nested name of one of Pyo's images.
            format!("ghcr.io/upsetdev/pyo/agent:0.0.0@sha256:{D}"),
            // Another image of Pyo's that the release doesn't pin.
            format!("ghcr.io/upsetdev/pyo-agent:9.9.9@sha256:{D}"),
        ] {
            let (now, then) = with(image.clone());
            assert!(
                now.iter().any(|p| p.contains(&image) && p.contains("isn't one of")),
                "{image}: {now:?}"
            );
            assert_eq!(then, vec![image]);
        }
        // Third-party images from Docker Hub are outside it.
        for image in [
            format!("docker.io/library/registry:3.1.2@sha256:{D}"),
            "docker.io/library/busybox:1".to_owned(),
        ] {
            let (now, then) = with(image);
            assert!(now.is_empty() && then.is_empty(), "{now:?} {then:?}");
        }
        // The sandbox templates' images are in it, and pinned.
        let (now, then) = with(r.images.sandbox_base.clone());
        assert!(now.is_empty() && then.is_empty(), "{now:?} {then:?}");
    }

    #[test]
    fn min_from() {
        let mut r = release();
        assert!(r.allows_from("0.0.1"));
        r.min_from = Some("0.1.5".into());
        assert!(r.allows_from("0.1.5"));
        assert!(r.allows_from("0.1.9"));
        assert!(!r.allows_from("0.1.4"));
        assert!(!r.allows_from("dev"));
        // A candidate counts by its numbers.
        assert!(r.allows_from("0.1.5-rc.1"));
        assert!(r.allows_from("0.1.9-rc.3"));
        assert!(!r.allows_from("0.1.4-rc.1"));
        assert!(!r.allows_from("0.1.5-beta.1"));
    }

    /// release.json names a release: a candidate's version is refused
    /// there (the release workflow checks a candidate's copy without it).
    #[test]
    fn a_release_names_a_release_version() {
        let mut r = release();
        r.version = "0.52.0-rc.1".into();
        assert!(r.problems().iter().any(|p| p.contains("isn't a release version")), "{:?}", r.problems());
        r.version = "0.52.0".into();
        r.min_from = Some("0.51.0-rc.1".into());
        assert!(r.problems().iter().any(|p| p.contains("minFrom")), "{:?}", r.problems());
    }

    #[test]
    fn update_commands_round_trip() {
        let c = Command::UpgradePyo(Box::new(UpgradeSpec {
            update_id: "upd_1".into(),
            image: release().images.agent,
            release: release(),
        }));
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["kind"], "upgrade_pyo");
        assert!(
            matches!(serde_json::from_value::<Command>(v).unwrap(), Command::UpgradePyo(s) if s.release == release())
        );
        let v = serde_json::to_value(Command::UpdateAgent { image: "x".into() }).unwrap();
        assert_eq!(v, json!({ "kind": "update_agent", "image": "x" }));
    }
}

#[cfg(test)]
mod usage_compat {
    use super::*;

    /// A heartbeat from an agent older than disk and network usage still parses
    #[test]
    fn webhooks_not_up_yet_are_transient() {
        assert!(transient_error(
            r#"Internal error occurred: failed calling webhook "mcluster.cnpg.io": failed to call webhook: Post "https://cnpg-webhook-service.cnpg-system.svc:443/mutate": no endpoints available for service "cnpg-webhook-service""#
        ));
        assert!(transient_error(
            "dial tcp 10.43.0.5:443: connect: connection refused"
        ));
        assert!(!transient_error("instances must be 1 to 5"));
        assert!(!transient_error(
            "admission webhook denied the request: bad storage"
        ));
    }

    /// (N/N-1), with the new figures absent.
    #[test]
    fn older_heartbeat_parses() {
        let old = serde_json::json!({
            "protocol": 1, "agentVersion": "0.1.0", "kubernetesVersion": "v1.36.5+k3s1",
            "servers": [{
                "name": "sg-a", "roles": ["worker"], "status": "ready", "schedulable": true, "maintenance": false,
                "kubeletVersion": "v1", "osImage": "Ubuntu", "arch": "amd64", "containerRuntime": "containerd",
                "internalIP": "10.0.0.1", "externalIP": null,
                "capacity": { "cpu": 4.0, "memoryGi": 8.0, "pods": 110 }, "usage": { "cpu": 1.0, "memoryGi": 2.0 },
                "podCount": 3, "conditions": [], "createdAt": 0
            }],
            "workloads": [],
            "services": [{ "serviceId": "svc_1", "desired": 1, "readyReplicas": 1, "restarts": 0, "cpuMillis": 5.0, "memoryMi": 30.0, "since": null,
                       "replicas": [{ "name": "web-1", "server": "sg-a", "ready": true, "startedAt": null }] }],
            "volumes": [{ "volumeId": "vol_1", "status": "bound", "message": null }],
            "capabilities": { "ingressController": "envoy", "loadBalancer": "servicelb", "loadBalancerIps": [], "certManager": false,
                              "metricsServer": true, "storageClasses": [], "podCidr": "", "serviceCidr": "" }
        });
        let hb: Heartbeat = serde_json::from_value(old).expect("an older heartbeat parses");
        assert_eq!(hb.servers[0].usage.root_fs, None);
        assert_eq!(hb.servers[0].usage.net_rx_bps, None);
        assert_eq!(hb.services[0].storage_mi, None);
        assert_eq!(hb.services[0].replicas[0].ephemeral_mi, None);
        assert_eq!(hb.volumes[0].usage, None);
        // And absent fields aren't written back out (an older API sees what it knew).
        let out = serde_json::to_value(&hb.servers[0].usage).unwrap();
        assert_eq!(out, serde_json::json!({ "cpu": 1.0, "memoryGi": 2.0 }));
    }
}

#[cfg(test)]
mod pod_problems {
    use super::*;

    #[test]
    fn kubernetes_words_become_plain_ones() {
        for r in ["ErrImagePull", "ImagePullBackOff", "InvalidImageName"] {
            assert_eq!(pod_problem(r), Some(CANT_DOWNLOAD_IMAGE), "{r}");
        }
        for r in ["CreateContainerConfigError", "CreateContainerError"] {
            assert_eq!(pod_problem(r), Some(SETTING_MISSING), "{r}");
        }
        assert_eq!(pod_problem("CrashLoopBackOff"), Some(KEEPS_STOPPING));
        // Anything else gets a plain line, never the word itself.
        for r in ["OOMKilled", "Error", "RunContainerError", "Something new"] {
            assert_eq!(pod_problem(r), Some(NOT_RUNNING_YET), "{r}");
        }
        // Still being made: nothing to say.
        for r in ["", " ", "ContainerCreating", "PodInitializing"] {
            assert_eq!(pod_problem(r), None, "{r:?}");
        }
    }

    #[test]
    fn plain_words_stay_as_they_are() {
        for p in WORKLOAD_PROBLEMS.into_iter().chain([NOT_RUNNING_YET]) {
            assert_eq!(pod_problem(p), Some(p));
        }
        assert_eq!(workload_problem(NOT_RUNNING_YET), None);
        assert_eq!(workload_problem("ContainerCreating"), None);
    }
}

#[cfg(test)]
mod tailnet_web {
    use super::*;

    #[test]
    fn websites_go_on_tailscale_addresses_only_while_the_tailnet_switch_is_on() {
        assert!(tailnet_web_wanted("tailscale", None), "an older Pyo's reply");
        assert!(tailnet_web_wanted("tailscale", Some(true)));
        assert!(!tailnet_web_wanted("tailscale", Some(false)));
        assert!(!tailnet_web_wanted("public", Some(true)));
        assert!(!tailnet_web_wanted("tunnel", None));
        // An older agent reads a reply with the field as before.
        let r: HeartbeatReply = serde_json::from_value(serde_json::json!({ "tailnetWeb": false })).unwrap();
        assert_eq!(r.tailnet_web, Some(false));
        let r: HeartbeatReply = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(r.tailnet_web, None);
    }
}
