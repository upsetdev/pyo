//! Deployments: from a service's saved configuration to a DeploySpec the agent
//! applies, then the stages it reports until the rollout settles.

use std::time::Duration;

use pyo_proto::{
    BuildResult, Command, DeploySpec, DeploymentProgress, EnvVar, HealthCheck, PortSpec, Resources,
    ServiceRef, TagLookup, VolumeSpec, now_ms,
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{
    AppState,
    error::{ApiError, ApiResult},
    ids::new_id,
    ops::log_activity,
};

/// A rollout that hasn't settled after this long is reported failed.
pub const ROLLOUT_TIMEOUT_SECS: u64 = 300;

/// Stages an image deploy goes through, in order.
const STAGES: [&str; 6] = [
    "queued",
    "applying",
    "scheduling",
    "pulling",
    "starting",
    "waiting_ready",
];
/// A Git deploy builds and pushes the image first.
const GIT_STAGES: [&str; 8] = [
    "queued",
    "building",
    "pushing",
    "applying",
    "scheduling",
    "pulling",
    "starting",
    "waiting_ready",
];

/// Pyo's registry, by who reaches it how (all host:port, plain HTTP):
/// - its door on the tailnet ([`registry_push`]);
/// - `pull`: the name every node pulls by: on Pyo's node, the registry
///   itself through pyo-host; elsewhere mirrored to the door (registries.yaml).
/// - `internal`: the registry itself, in the cluster only (Pyo's own calls).
pub struct Registry {
    pub pull: String,
    pub internal: String,
}
pub static REGISTRY: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
pub const PULL_DEFAULT: &str = "127.0.0.1:5005";
pub const INTERNAL_DEFAULT: &str = "pyo-registry.pyo-system.svc.cluster.local:5000";
/// The door in the cluster, for builders on Pyo's own cluster.
pub const DOOR_IN_CLUSTER: &str = "pyo-registry-door.pyo-system.svc.cluster.local:5006";

pub fn registry() -> &'static Registry {
    REGISTRY.get_or_init(|| Registry {
        pull: PULL_DEFAULT.into(),
        internal: INTERNAL_DEFAULT.into(),
    })
}

/// The registry's door on the tailnet (pyo-forward, `<tailnet IP>:5006`),
/// where other machines' builders push and their containerd pulls, with a
/// login. Empty until this machine is on the tailnet.
pub fn registry_push() -> String {
    crate::web::tailnet_ip()
        .map(|ip| format!("{ip}:5006"))
        .unwrap_or_default()
}

/// Every other cluster keeps the images it builds in its own registry
/// (`PYO_CLUSTER_REGISTRY=in-cluster`, hosted): connect.sh's
/// `--local-registry` sets it up, and its servers pull them from
/// 127.0.0.1:5005 as on Pyo's own.
pub fn in_cluster_registries() -> bool {
    std::env::var("PYO_CLUSTER_REGISTRY").is_ok_and(|v| v.trim() == "in-cluster")
}

/// Where a builder on this cluster pushes: the door in the cluster on Pyo's
/// own, its own registry with in-cluster registries, else Pyo's door at its
/// tailnet address (None without one).
pub fn builder_registry(on_pyos_cluster: bool) -> Option<String> {
    if on_pyos_cluster {
        return Some(DOOR_IN_CLUSTER.into());
    }
    if in_cluster_registries() {
        return Some(INTERNAL_DEFAULT.into());
    }
    let push = registry_push();
    (!push.is_empty()).then_some(push)
}

/// A build job for a deployment's Git source, or for a folder uploaded
/// with `pyo deploy` (source_uploads.rs), built with the same settings.
fn build_job(
    id: &str,
    deployment_id: &str,
    service_id: &str,
    source: &Value,
    upload_site: bool,
    upload: Option<pyo_proto::SourceUpload>,
) -> pyo_proto::BuildJob {
    let r = registry();
    let mut job = pyo_proto::BuildJob {
        id: id.to_owned(),
        deployment_id: deployment_id.to_owned(),
        repo_url: str_at(source, &["repoUrl"]).trim().to_owned(),
        branch: match str_at(source, &["branch"]).trim() {
            "" => "main".to_owned(),
            b => b.to_owned(),
        },
        commit: str_at(source, &["commit"]).trim().to_owned(),
        dockerfile_path: match str_at(source, &["dockerfilePath"]).trim() {
            "" => "Dockerfile".to_owned(),
            d => d.trim_start_matches("./").to_owned(),
        },
        build_context: match str_at(source, &["buildContext"]).trim() {
            "" => ".".to_owned(),
            c => c.to_owned(),
        },
        build_args: source["buildArgs"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|x| !str_at(x, &["key"]).is_empty())
                    .map(|x| EnvVar {
                        key: str_at(x, &["key"]).to_owned(),
                        value: str_at(x, &["value"]).to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        // The builder that takes it pushes to its own address for the
        // registry (builders.rs `poll`).
        push_repository: format!("{}/pyo/services/{service_id}", r.pull),
        registry_host: r.pull.clone(),
        timeout_seconds: 30 * 60,
        github_installation_id: source["installationId"].as_i64(),
        git_connection_id: source["gitConnectionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        clone_token: None,
        clone_username: None,
        upload_site,
        site_on_cluster: false,
        site_storage: false,
        source_upload: None,
    };
    if let Some(u) = upload {
        // Nothing to clone, and no repository to report a commit status to.
        job.repo_url = String::new();
        job.branch = String::new();
        job.commit = String::new();
        job.github_installation_id = None;
        job.git_connection_id = None;
        job.source_upload = Some(u);
    }
    job
}

/// A deployment's source for a folder uploaded with `pyo deploy`: where it
/// came from, for the dashboard ("Uploaded from …"), and the service's
/// build settings (a Git service's too, deployed with `--local`).
fn upload_source(service_source: &Value, u: &crate::source_uploads::Claimed) -> Value {
    let mut src = json!({
        "type": "upload",
        "uploadId": u.job.id,
        "sha256": u.job.sha256,
        "size": u.job.size,
        "files": u.files,
        "folder": u.folder,
        "machine": u.machine,
    });
    for k in ["dockerfilePath", "buildContext", "buildArgs"] {
        if !service_source[k].is_null() {
            src[k] = service_source[k].clone();
        }
    }
    if service_source["type"] == json!("git") {
        src["fromGit"] = json!(true);
    }
    src
}
const FINAL: [&str; 3] = ["succeeded", "failed", "cancelled"];

pub fn is_final(status: &str) -> bool {
    FINAL.contains(&status)
}

/// A deployment's page on the dashboard, under the team: in its service's
/// Deployments tab, "/shop/web/deployments/dpl_1". Without a service, the
/// team's own deployment page, "/deployments/dpl_1".
pub fn deployment_page(project_namespace: Option<&str>, service: Option<&str>, id: &str) -> String {
    match (project_namespace, service) {
        (Some(p), Some(s)) => format!("/{p}/{s}/deployments/{id}"),
        _ => format!("/deployments/{id}"),
    }
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_str().unwrap_or("")
}

fn int_at(v: &Value, path: &[&str], default: i64) -> i64 {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_i64()
        .or_else(|| cur.as_f64().map(|f| f as i64))
        .unwrap_or(default)
}

/// "nginx" + "1.27" -> "nginx:1.27"; digests use "@".
pub fn image_ref(source: &Value) -> ApiResult<String> {
    match str_at(source, &["type"]) {
        "image" | "template" => {
            let image = str_at(source, &["image"]).trim();
            let reference = str_at(source, &["reference"]).trim();
            if image.is_empty() {
                return Err(ApiError::bad_request("The service has no image."));
            }
            Ok(match reference {
                "" => image.to_owned(),
                r if r.starts_with("sha256:") => format!("{image}@{r}"),
                r => format!("{image}:{r}"),
            })
        }
        // From a folder (`pyo deploy`): each deploy uploads it, or reuses
        // the image built last.
        "upload" => {
            for (k, what) in [
                ("dockerfilePath", "Dockerfile path"),
                ("buildContext", "Build context"),
            ] {
                let v = str_at(source, &[k]);
                if v.contains("..") || v.contains(['#', ':', ' ']) {
                    return Err(ApiError::bad_request(format!(
                        "{what} can't contain '..', '#', ':' or spaces."
                    )));
                }
            }
            Ok(String::new())
        }
        // Built by a builder; the image is known once the build finishes.
        "git" => {
            let url = str_at(source, &["repoUrl"]).trim();
            if !(url.starts_with("https://") || url.starts_with("http://"))
                || url.contains(char::is_whitespace)
            {
                return Err(ApiError::bad_request(
                    "Use the repository's HTTPS URL, e.g. https://github.com/owner/repo.",
                ));
            }
            for (k, what) in [
                ("dockerfilePath", "Dockerfile path"),
                ("buildContext", "Build context"),
                ("branch", "Branch"),
            ] {
                let v = str_at(source, &[k]);
                if v.contains("..") || v.contains(['#', ':', ' ']) {
                    return Err(ApiError::bad_request(format!(
                        "{what} can't contain '..', '#', ':' or spaces."
                    )));
                }
            }
            Ok(String::new())
        }
        _ => Err(ApiError::bad_request("Unknown service source.")),
    }
}

/// A port as the agent gets it, from a saved one. A public TCP or UDP port
/// goes through the gateway unless `proxy` is false; its options
/// (all off unless set) only apply then.
pub fn port_spec(p: &Value) -> Option<PortSpec> {
    let exposure = str_at(p, &["exposure"]).to_owned();
    let protocol = str_at(p, &["protocol"]).to_owned();
    let proxy =
        (exposure == "loadbalancer" && p["proxy"] != json!(false)).then(|| pyo_proto::PortProxy {
            ip_filter: p["ipFilter"].is_object().then(|| pyo_proto::IpFilter {
                mode: str_at(p, &["ipFilter", "mode"]).to_owned(),
                cidrs: p["ipFilter"]["cidrs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.as_str().and_then(normalize_cidr))
                    .collect(),
            }),
            connection_limit: p["connectionLimit"]
                .as_u64()
                .map(|n| n.min(u32::MAX as u64) as u32),
            send_proxy_protocol: str_at(p, &["sendProxyProtocol"]).to_owned(),
            accept_proxy_protocol: p["acceptProxyProtocol"].as_bool().unwrap_or(false),
        });
    Some(PortSpec {
        name: str_at(p, &["name"]).to_owned(),
        container_port: int_at(p, &["containerPort"], 0) as i32,
        protocol,
        exposure,
        public_port: p["publicPort"].as_i64().map(|x| x as i32),
        proxy,
    })
}

/// Each container port is listed once per protocol (HTTP is TCP): Kubernetes
/// tells a container's ports apart by number and protocol, and refuses the
/// deployment otherwise.
pub fn check_ports_once(ports: &[PortSpec]) -> ApiResult<()> {
    for (i, p) in ports.iter().enumerate() {
        if ports[..i]
            .iter()
            .any(|o| o.container_port == p.container_port && o.transport() == p.transport())
        {
            return Err(ApiError::bad_request(format!(
                "Port {}/{} is defined twice.",
                p.container_port,
                p.transport()
            )));
        }
    }
    Ok(())
}

/// No public port the servers need themselves. A service saved with one
/// before this was checked keeps running, and deploys with another.
pub fn check_server_ports(ports: &[PortSpec]) -> ApiResult<()> {
    for p in ports.iter().filter(|p| p.exposure == "loadbalancer") {
        if let Some(why) = pyo_proto::refused_server_port(p.transport(), p.public()) {
            return Err(port_refused(p, why));
        }
    }
    Ok(())
}

fn port_refused(p: &PortSpec, why: &str) -> ApiError {
    ApiError::bad_request(format!("Port {}/{}: {why}", p.public(), p.transport()))
}

/// The public ports in `ports` that `had` doesn't have are ones a service
/// can still get on its cluster (`refused_new_port`).
pub async fn new_ports_ok(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    ports: &[PortSpec],
    had: &[PortSpec],
) -> ApiResult<()> {
    let public = |p: &&PortSpec| p.exposure == "loadbalancer";
    let new: Vec<&PortSpec> = ports
        .iter()
        .filter(public)
        .filter(|p| {
            !had.iter().filter(public).any(|h| {
                h.transport() == p.transport()
                    && h.public() == p.public()
                    // A UDP port that only now goes through the gateway is new there.
                    && (p.transport() != "UDP" || h.proxied() || !p.proxied())
            })
        })
        .collect();
    if new.is_empty() {
        return Ok(());
    }
    let here = pyo_here(&mut **tx, cluster_id).await?;
    for p in new {
        if let Some(why) = pyo_proto::refused_new_port(p.transport(), p.public(), p.proxied(), here) {
            return Err(port_refused(p, why));
        }
    }
    Ok(())
}

/// The ports a deployment's spec has, as [`port_spec`] made them.
pub fn deployed_ports(ports: Option<Value>) -> Vec<PortSpec> {
    ports.and_then(|p| serde_json::from_value(p).ok()).unwrap_or_default()
}

/// Whether Pyo itself runs on this cluster (also while the host's setup is
/// connecting it).
pub async fn pyo_here(db: impl sqlx::PgExecutor<'_>, cluster_id: &str) -> ApiResult<bool> {
    Ok(sqlx::query_scalar("SELECT same_cluster OR from_host_setup FROM pyo.clusters WHERE id = $1")
        .bind(cluster_id)
        .fetch_optional(db)
        .await?
        .unwrap_or(false))
}

/// An address or range as a range ("203.0.113.7" is "203.0.113.7/32"),
/// with the host bits cleared; none when it's neither.
pub fn normalize_cidr(s: &str) -> Option<String> {
    let s = s.trim();
    let (addr, bits) = match s.split_once('/') {
        Some((a, b)) => (a, Some(b.parse::<u8>().ok()?)),
        None => (s, None),
    };
    match addr.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(v) => {
            let bits = bits.unwrap_or(32);
            if bits > 32 {
                return None;
            }
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - bits)
            };
            Some(format!(
                "{}/{bits}",
                std::net::Ipv4Addr::from(u32::from(v) & mask)
            ))
        }
        std::net::IpAddr::V6(v) => {
            let bits = bits.unwrap_or(128);
            if bits > 128 {
                return None;
            }
            let mask = if bits == 0 {
                0
            } else {
                u128::MAX << (128 - bits)
            };
            Some(format!(
                "{}/{bits}",
                std::net::Ipv6Addr::from(u128::from(v) & mask)
            ))
        }
    }
}

/// The spec the agent applies, from the service's saved configuration.
/// Which issuer signs a domain's certificate: Let's Encrypt for public
/// domains; self-signed for ones only a tailnet or LAN can reach, which Let's
/// Encrypt can't validate; none when HTTPS is off.
pub fn tls_issuer(mode: &str, hostname: &str) -> &'static str {
    match mode {
        "off" => "",
        "letsencrypt" => "letsencrypt",
        "selfsigned" => "selfsigned",
        "custom" => "custom",
        _ if private_host(hostname) => "selfsigned",
        _ => "letsencrypt",
    }
}

/// Reachable only privately: local names, or nip.io/sslip.io names of a
/// private, tailnet or loopback address.
pub fn private_host(host: &str) -> bool {
    let h = host.to_lowercase();
    if [
        ".localhost",
        ".local",
        ".internal",
        ".lan",
        ".home.arpa",
        ".test",
    ]
    .iter()
    .any(|s| h.ends_with(s))
        || h == "localhost"
    {
        return true;
    }
    // "app.100.64.0.2.nip.io", or the dashed "app.100-64-0-2.nip.io".
    crate::freedomain::ip_in(&h).is_some_and(|ip| !crate::freedomain::public(&ip.into()))
}

/// `service_id` is the label id its Kubernetes objects carry.
/// A service's autoscaling, unless it can't run several replicas side by side.
pub fn autoscale_for(spec: &Value, deploy: &DeploySpec) -> Option<pyo_proto::Autoscale> {
    let single_writer = deploy
        .volumes
        .iter()
        .any(|v| v.access_mode == "ReadWriteOnce");
    if deploy.service.workload_kind != "Deployment" || single_writer {
        return None;
    }
    serde_json::from_value(spec["autoscale"].clone()).ok()
}

pub fn build_spec(
    deployment_id: &str,
    service_id: &str,
    project_id: &str,
    namespace: &str,
    spec: &Value,
    volumes: &[Value],
) -> ApiResult<DeploySpec> {
    let name = str_at(spec, &["name"]).to_owned();
    let workload_kind = match str_at(spec, &["workloadKind"]) {
        "StatefulSet" => "StatefulSet",
        "CronJob" => "CronJob",
        "Deployment" | "" => "Deployment",
        other => {
            return Err(ApiError::bad_request(format!(
                "{other} workloads aren't supported yet."
            )));
        }
    };
    let ports: Vec<PortSpec> = spec["ports"]
        .as_array()
        .map(|ps| ps.iter().filter_map(port_spec).collect())
        .unwrap_or_default();
    let domains = crate::routes::domain_specs(&spec["domains"]);
    let mut env: Vec<EnvVar> = spec["env"]
        .as_array()
        .map(|es| {
            es.iter()
                .filter(|e| !str_at(e, &["key"]).is_empty())
                .map(|e| EnvVar {
                    key: str_at(e, &["key"]).to_owned(),
                    value: str_at(e, &["value"]).to_owned(),
                })
                .collect()
        })
        .unwrap_or_default();
    // Most frameworks listen on $PORT, so zero-config builds serve on the
    // service's port without any setup. A PORT the service sets wins.
    if let Some(p) = ports.first()
        && !env.iter().any(|e| e.key == "PORT")
    {
        env.push(EnvVar {
            key: "PORT".into(),
            value: p.container_port.to_string(),
        });
    }
    let r = &spec["resources"];
    let h = &spec["healthCheck"];
    Ok(DeploySpec {
        fallback: None,
        resolve_tag: None,
        pull_always: false,
        pull_login_id: String::new(),
        network_isolation: false,
        firewall: None,
        waf: None,
        site: None,
        // Servers and tags picked (placement.rs), set again by `create`.
        server_names: crate::placement::Placement::of(spec).servers,
        server_tags: crate::placement::Placement::of(spec).tags,
        outbound: crate::outbound_server::of(spec),
        node_selector: {
            let mut m: std::collections::BTreeMap<String, String> = Default::default();
            if let Some((region, zone)) = pyo_proto::location_labels(str_at(spec, &["location"])) {
                m.insert(pyo_proto::REGION_LABEL.to_owned(), region);
                if let Some(z) = zone {
                    m.insert(pyo_proto::ZONE_LABEL.to_owned(), z);
                }
            }
            m
        },
        deployment_id: deployment_id.to_owned(),
        service: ServiceRef {
            service_id: service_id.to_owned(),
            name,
            namespace: namespace.to_owned(),
            workload_kind: workload_kind.to_owned(),
        },
        project_id: project_id.to_owned(),
        team_id: String::new(),
        image: image_ref(&spec["source"])?,
        replicas: int_at(spec, &["replicas"], 1).clamp(0, i32::MAX as i64) as i32,
        schedule: str_at(spec, &["schedule"]).trim().to_owned(),
        command: str_at(spec, &["command"]).trim().to_owned(),
        container: serde_json::from_value::<pyo_proto::ContainerOverrides>(
            spec["container"].clone(),
        )
        .ok()
        .filter(|c| !c.is_empty()),
        cron_jobs: vec![],
        traffic_mode: String::new(),
        autoscale: None,
        env,
        ports,
        domains,
        routes_revision: 0,
        request_timeout: crate::routes::request_timeout(spec),
        compression: false,
        idle_timeout: None,
        split: None,
        resources: Resources {
            cpu_request: int_at(r, &["cpuRequest"], 100),
            cpu_limit: int_at(r, &["cpuLimit"], 500),
            memory_request: int_at(r, &["memoryRequest"], 128),
            memory_limit: int_at(r, &["memoryLimit"], 512),
            gpu: int_at(r, &["gpu"], 0).clamp(0, 8) as u32,
        },
        health_check: HealthCheck {
            kind: match str_at(h, &["type"]) {
                "" => "none".into(),
                t => t.to_owned(),
            },
            path: str_at(h, &["path"]).to_owned(),
            port: int_at(h, &["port"], 0) as i32,
            command: str_at(h, &["command"]).to_owned(),
            initial_delay_seconds: int_at(h, &["initialDelaySeconds"], 5) as i32,
            period_seconds: int_at(h, &["periodSeconds"], 10) as i32,
        },
        volumes: volume_specs(volumes),
        timeout_seconds: ROLLOUT_TIMEOUT_SECS,
    })
}

/// The volumes a rollout mounts, from their rows (with `id`).
pub fn volume_specs(volumes: &[Value]) -> Vec<VolumeSpec> {
    volumes
        .iter()
        .filter(|v| !str_at(v, &["mountPath"]).is_empty())
        .map(|v| VolumeSpec {
            volume_id: str_at(v, &["id"]).to_owned(),
            name: str_at(v, &["name"]).to_owned(),
            mount_path: str_at(v, &["mountPath"]).to_owned(),
            size_gi: int_at(v, &["sizeGi"], 1),
            storage_class: str_at(v, &["storageClass"]).to_owned(),
            access_mode: match str_at(v, &["accessMode"]) {
                "" => "ReadWriteOnce".into(),
                m => m.to_owned(),
            },
        })
        .collect()
}

/// A service's volumes as they are now (attached, not being deleted).
async fn attached_volumes(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
) -> ApiResult<Vec<Value>> {
    Ok(sqlx::query_scalar("SELECT data || jsonb_build_object('id', id) FROM pyo.volumes WHERE service_id = $1 AND NOT deleting ORDER BY created_at")
        .bind(service_id)
        .fetch_all(&mut **tx)
        .await?)
}

pub struct DeployRequest<'a> {
    pub deployment_id: &'a str,
    pub service_id: &'a str,
    pub trigger: &'a str,
    pub actor: &'a str,
    pub rollback_of: Option<&'a str>,
    pub retry_of: Option<&'a str>,
    /// Run exactly what this deployment of the service's split runs
    /// (splits.rs `finish`), with the service's own settings.
    pub promote: Option<&'a str>,
    /// Build this commit instead of the source's pin or branch head (a push).
    pub commit: Option<&'a str>,
    /// Build this uploaded folder (source_uploads.rs) instead of the
    /// service's source.
    pub upload: Option<&'a str>,
    /// Run this tag or digest of the service's own image repository, and
    /// keep it as the service's reference ([`check_reference`]).
    pub reference: Option<&'a str>,
}

/// A deploy's `reference`: a tag (the OCI distribution spec's grammar,
/// `[a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}`) or a digest (`sha256:` and 64
/// lowercase hex). Nothing else, so it can't name another repository or
/// registry.
pub fn check_reference(r: &str) -> ApiResult<()> {
    check_reference_or(
        r,
        "Send only a tag or a digest. A deploy can't change the service's image repository.",
    )
}

/// [`check_reference`] for a service's saved tag or digest (`saveService`,
/// `createService`): the same rules, said for the setting.
pub fn check_saved_reference(r: &str) -> ApiResult<()> {
    check_reference_or(
        r,
        "The tag takes only a tag or a digest. Put the registry and repository in the image.",
    )
}

fn check_reference_or(r: &str, other_repository: &'static str) -> ApiResult<()> {
    if let Some(hex) = r.strip_prefix("sha256:") {
        if hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Ok(());
        }
        return Err(ApiError::bad_request(
            "A digest is sha256: and 64 lowercase hex characters.",
        ));
    }
    if r.contains(['/', '@', ':']) {
        return Err(ApiError::bad_request(other_repository));
    }
    let mut chars = r.chars();
    let tag_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && r.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !tag_ok {
        return Err(ApiError::bad_request(
            "A tag is up to 128 letters, digits, '_', '.' or '-', and doesn't start with '.' or '-'.",
        ));
    }
    Ok(())
}

/// A reference as the activity and audit log say it, in full: the audit
/// log has only the title.
pub fn reference_label(r: &str) -> String {
    if r.starts_with("sha256:") {
        format!("digest {r}")
    } else {
        format!("tag {r}")
    }
}

/// Where a deploy's tag is looked up, so it runs what the tag points to
/// now and never an older image a server has by the same tag.
#[derive(Debug, PartialEq)]
enum TagAt {
    /// An image of Pyo's own registry: by this API, from the registry
    /// itself ([`Registry::internal`]).
    Here { repository: String, tag: String },
    /// Anywhere else, the cluster's own registry on a hosted Pyo included: by
    /// the agent, which reaches what the servers reach and has the team's
    /// login ([`DeploySpec::resolve_tag`]).
    Agent(TagLookup),
}

/// [`TagAt`] for a deploy's image, as servers pull it. None for a digest.
fn tag_at(image: &str, in_this_cluster: bool) -> Option<TagAt> {
    if image.is_empty() || image.contains('@') {
        return None;
    }
    let pull = &registry().pull;
    if image.starts_with(&format!("{pull}/")) {
        let (repository, tag) = crate::registry::repo_and_reference(image, pull)?;
        return Some(if in_this_cluster {
            TagAt::Agent(TagLookup {
                registry: format!("http://{INTERNAL_DEFAULT}"),
                repository,
                tag,
            })
        } else {
            TagAt::Here { repository, tag }
        });
    }
    let host = crate::registry::image_host(image);
    let (repository, tag) = crate::registry::repo_and_reference(image, &host)?;
    Some(TagAt::Agent(TagLookup {
        registry: crate::registry::api_base(&host),
        repository,
        tag,
    }))
}

/// A tag deploy to a cluster whose agent doesn't look tags up.
pub const OLD_AGENT_TAG: &str = "This cluster's agent is older than 0.52.1, so it may run an older image already on the server for this tag. Update the cluster, or deploy a digest.";

/// The cluster's agent has reported, and is older than 0.52.1: it runs a
/// tag as a server has it ([`pyo_proto::Capabilities::resolve_tag`]). A
/// cluster that never reported isn't said to be old.
async fn agent_predates_tag_lookup(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
) -> ApiResult<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT capabilities IS NOT NULL AND capabilities ? 'ingressController'
                AND NOT coalesce((capabilities->>'resolveTag')::boolean, false)
           FROM pyo.clusters WHERE id = $1",
    )
    .bind(cluster_id)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or(false))
}

/// What a deployment says to look out for, made by [`create`]: one line,
/// for an operation's or a hook's `warning`.
pub async fn warning_of(
    tx: &mut Transaction<'_, Postgres>,
    deployment_id: &str,
) -> ApiResult<Option<String>> {
    let w: Option<Value> =
        sqlx::query_scalar::<_, Option<Value>>("SELECT data->'warnings' FROM pyo.deployments WHERE id = $1")
            .bind(deployment_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    Ok(join_warnings(
        w.as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    ))
}

/// Warnings as one line, or none.
pub fn join_warnings(w: impl IntoIterator<Item = String>) -> Option<String> {
    let all: Vec<String> = w.into_iter().filter(|w| !w.is_empty()).collect();
    (!all.is_empty()).then(|| all.join(" "))
}

/// What a deployment needs of its service: team, project, cluster, spec,
/// namespace, status, current deployment.
type ServiceRow = (
    String,
    String,
    String,
    Value,
    String,
    String,
    Option<String>,
);

/// Queue a deployment for a service and hand it to the cluster's agent.
pub async fn create(
    tx: &mut Transaction<'_, Postgres>,
    req: DeployRequest<'_>,
) -> ApiResult<String> {
    let row: Option<ServiceRow> = sqlx::query_as(
        "SELECT a.team_id, a.project_id, a.cluster_id, a.spec, p.namespace, a.status, a.current_deployment_id
           FROM pyo.services a JOIN pyo.projects p ON p.id = a.project_id
          WHERE a.id = $1 AND NOT a.deleting FOR UPDATE OF a",
    )
    .bind(req.service_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (team_id, project_id, cluster_id, mut spec, namespace, prev_status, live_id) =
        row.ok_or_else(|| ApiError::not_found("Service"))?;
    crate::check_deploy(tx, &team_id).await?;
    crate::volumes::not_restoring(tx, req.service_id).await?;
    if req.promote.is_none() {
        crate::splits::none_running(tx, req.service_id, crate::splits::DEPLOY_REFUSED).await?;
    }
    // Values are sealed at rest (vault.rs); the deploy needs them in the clear.
    crate::vault::get().open_env(&mut spec).await?;

    let in_flight: Option<String> = sqlx::query_scalar("SELECT id FROM pyo.deployments WHERE service_id = $1 AND status NOT IN ('succeeded', 'failed', 'cancelled') LIMIT 1")
        .bind(req.service_id)
        .fetch_optional(&mut **tx)
        .await?;
    if in_flight.is_some() {
        return Err(ApiError::conflict(
            "A deployment of this service is already in progress. Wait for it or cancel it first.",
        ));
    }

    let service_kind = str_at(&spec, &["source", "type"]).to_owned();
    let upload = match req.upload {
        Some(id) => {
            if !matches!(service_kind.as_str(), "git" | "upload") {
                return Err(ApiError::bad_request(
                    "This service runs an image, so it isn't built from a folder.",
                ));
            }
            Some(crate::source_uploads::claim(tx, id, &team_id, req.deployment_id).await?)
        }
        None => None,
    };

    // A new tag or digest of the service's own image. Only the reference
    // changes: the repository and registry stay the service's, so a deploy
    // key or a hook can't point it at another image. Kept on the service,
    // so the next deploy and the dashboard have it.
    // The service's reference before this deploy, for when it fails
    // (`settle_service`).
    let reference_before = str_at(&spec, &["source", "reference"]).trim().to_owned();
    if let Some(r) = req.reference {
        if req.rollback_of.is_some() || req.retry_of.is_some() || req.upload.is_some() {
            return Err(ApiError::bad_request(
                "A reference deploys on its own, not with a rollback, retry or upload.",
            ));
        }
        if service_kind != "image" {
            return Err(ApiError::bad_request(
                "Only a service that runs an image takes a reference. Deploy this one without it.",
            ));
        }
        check_reference(r)?;
        // Made from a Compose file, and not synced since 0.52.1: it doesn't
        // remember the file's image yet (compose_sync.rs). Its image was
        // the file's until now, so a sync of the same file keeps this one.
        if spec["compose"].is_object() && spec["compose"].get("image").is_none() {
            let file_image = crate::compose::image_words(
                str_at(&spec, &["source", "image"]).trim(),
                str_at(&spec, &["source", "reference"]),
            );
            sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{compose,image}', to_jsonb($2::text)) WHERE id = $1")
                .bind(req.service_id)
                .bind(file_image)
                .execute(&mut **tx)
                .await?;
        }
        spec["source"]["reference"] = json!(r);
        sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{source,reference}', to_jsonb($2::text)) WHERE id = $1")
            .bind(req.service_id)
            .bind(r)
            .execute(&mut **tx)
            .await?;
    }

    // What the split's new version runs. An image service keeps its tag.
    let promoted: Option<(Value, Value)> = match req.promote {
        Some(id) => {
            let p: (Value, Value) =
                sqlx::query_as("SELECT spec, data FROM pyo.deployments WHERE id = $1 AND team_id = $2")
                    .bind(id)
                    .bind(&team_id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Deployment"))?;
            let tag = str_at(&p.1, &["source", "reference"]).trim();
            if service_kind == "image" && tag != str_at(&spec, &["source", "reference"]).trim() {
                spec["source"]["reference"] = json!(tag);
                sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{source,reference}', to_jsonb($2::text)) WHERE id = $1")
                    .bind(req.service_id)
                    .bind(tag)
                    .execute(&mut **tx)
                    .await?;
            }
            Some(p)
        }
        None => None,
    };

    // Rollbacks and retries reuse the exact spec of an earlier deployment.
    let earlier = req.rollback_of.or(req.retry_of);
    let (mut deploy_spec, source) = if let Some(prev_id) = earlier {
        let (prev_spec, prev_data): (Value, Value) = sqlx::query_as(
            "SELECT spec, data FROM pyo.deployments WHERE id = $1 AND service_id = $2",
        )
        .bind(prev_id)
        .bind(req.service_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| ApiError::not_found("Deployment"))?;
        if req.rollback_of.is_some() && prev_data["imageExpired"] == json!(true) {
            return Err(ApiError::conflict(
                "That version's image was cleaned up to save space, so it can't be rolled back to. Pick a newer deployment.",
            ));
        }
        // A rollback of an image service takes its reference back too, so
        // the next plain deploy runs the version rolled back to, not the
        // newer one. Only within the same repository: a reference of
        // another one would name an image the service never had.
        if req.rollback_of.is_some() && service_kind == "image" {
            let then = str_at(&prev_data, &["source", "reference"]).trim().to_owned();
            let same_repo = str_at(&prev_data, &["source", "image"]).trim()
                == str_at(&spec, &["source", "image"]).trim();
            if same_repo && then != str_at(&spec, &["source", "reference"]).trim() {
                if then.is_empty() {
                    sqlx::query("UPDATE pyo.services SET spec = spec #- '{source,reference}' WHERE id = $1")
                        .bind(req.service_id)
                        .execute(&mut **tx)
                        .await?;
                } else {
                    sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{source,reference}', to_jsonb($2::text)) WHERE id = $1")
                        .bind(req.service_id)
                        .bind(&then)
                        .execute(&mut **tx)
                        .await?;
                }
                spec["source"]["reference"] = json!(then);
            }
        }
        let mut prev_spec = prev_spec;
        crate::vault::get().open_env(&mut prev_spec).await?;
        let mut s: DeploySpec = serde_json::from_value(prev_spec).map_err(anyhow::Error::from)?;
        s.deployment_id = req.deployment_id.to_owned();
        // The exact image that ran then, even if its tag has moved since.
        if req.rollback_of.is_some()
            && let Some(img) = prev_data["pinnedImage"].as_str()
        {
            s.image = img.to_owned();
        }
        (s, prev_data["source"].clone())
    } else {
        let volumes = attached_volumes(tx, req.service_id).await?;
        let mut built = build_spec(
            req.deployment_id,
            req.service_id,
            &project_id,
            &namespace,
            &spec,
            &volumes,
        )?;
        crate::secretstores::import_env(tx, &team_id, &spec, &mut built.env).await?;
        // `${{postgres.DATABASE_URL}}` and the like, from the project's services.
        crate::refs::resolve(tx, &project_id, &namespace, &mut built.env).await?;
        match &upload {
            _ if promoted.is_some() => {
                let (from, data) = promoted.as_ref().unwrap_or(&(Value::Null, Value::Null)).clone();
                let mut source = spec["source"].clone();
                source["commit"] = data["source"]["commit"].clone();
                // A static site's files are each service's own, so it's
                // built again from the same commit.
                if from["site"].is_null() {
                    built.image = data["pinnedImage"]
                        .as_str()
                        .or(from["image"].as_str())
                        .unwrap_or("")
                        .to_owned();
                }
                (built, source)
            }
            Some(u) => (built, upload_source(&spec["source"], u)),
            // A service from a folder deployed again without one: the image
            // built last, with the settings it has now.
            None if service_kind == "upload" => {
                let live: Option<(Value, Value)> = match &live_id {
                    Some(l) => {
                        sqlx::query_as("SELECT spec, data FROM pyo.deployments WHERE id = $1")
                            .bind(l)
                            .fetch_optional(&mut **tx)
                            .await?
                    }
                    None => None,
                };
                let image = live.as_ref().and_then(|(spec, data)| {
                    data["pinnedImage"]
                        .as_str()
                        .or(spec["image"].as_str())
                        .filter(|i| !i.is_empty())
                        .map(str::to_owned)
                });
                let Some(image) = image else {
                    return Err(ApiError::conflict(
                        "This service is built from a folder. Deploy it from there: pyo deploy",
                    ));
                };
                built.image = image;
                (
                    built,
                    live.map(|(_, d)| d["source"].clone()).unwrap_or_default(),
                )
            }
            None => (built, spec["source"].clone()),
        }
    };
    // A retried build of an upload builds the same folder, while Pyo has it.
    let retried_upload = match (req.retry_of, &source["type"]) {
        (Some(_), t) if t == "upload" && deploy_spec.image.is_empty() => Some(
            crate::source_uploads::reclaim(
                tx,
                str_at(&source, &["uploadId"]),
                &team_id,
                req.deployment_id,
            )
            .await?,
        ),
        _ => None,
    };
    // A static deploy's folder, when it's still kept and the service still
    // serves static builds as files; else its image runs as a service.
    if let Some(site) = deploy_spec.site.take() {
        deploy_spec.site = crate::sites::site_for(tx, &spec, &site.deploy).await?;
    }
    // One on a cluster whose install can't start pyo-static yet: its
    // connect command first.
    if deploy_spec.site.is_some() && crate::bundles::static_blocked(tx, &cluster_id).await? {
        return Err(ApiError::conflict(crate::install::outdated_deploy()));
    }
    // Its port list may be from before saves checked it. A static site runs
    // no container, and what a build is, is known once it's done
    // (`finish_build`).
    if deploy_spec.site.is_none() && !deploy_spec.image.is_empty() {
        check_ports_once(&deploy_spec.ports)?;
    }
    // One that's built first fails once it is (`finish_build`), so a push
    // shows why on its deployment.
    if !deploy_spec.image.is_empty() {
        check_server_ports(&deploy_spec.ports)?;
    }
    // An earlier deployment brings its own ports: only those the service
    // still has, or that are live.
    if earlier.is_some() {
        let live: Option<Value> = sqlx::query_scalar("SELECT spec->'ports' FROM pyo.deployments WHERE id = $1")
            .bind(&live_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
        let mut had = deployed_ports(live);
        had.extend(spec["ports"].as_array().into_iter().flatten().filter_map(port_spec));
        new_ports_ok(tx, &cluster_id, &deploy_spec.ports, &had).await?;
    }
    // Its volumes as they are now, rollbacks included: a volume detached
    // (or attached) since isn't mounted (or is) by an older version.
    deploy_spec.volumes = volume_specs(&attached_volumes(tx, req.service_id).await?);
    // Where it runs as set now, rollbacks included: a placement change
    // went live without a deploy (placement.rs).
    {
        let p = crate::placement::Placement::of(&spec);
        deploy_spec.server_names = p.servers;
        deploy_spec.server_tags = p.tags;
        deploy_spec
            .node_selector
            .retain(|k, _| !k.starts_with(pyo_proto::TAG_LABEL_PREFIX));
    }
    // The server its traffic leaves from too (outbound_server.rs). A static
    // site sends none.
    deploy_spec.outbound = crate::outbound_server::of(&spec).filter(|_| deploy_spec.site.is_none());
    if deploy_spec.outbound.is_some() {
        crate::outbound_server::deploying(tx, &cluster_id).await?;
    }
    // The cluster's traffic mode now, rollbacks included.
    deploy_spec.traffic_mode = sqlx::query_scalar::<_, Option<String>>(
        "SELECT traffic_mode FROM pyo.clusters WHERE id = $1",
    )
    .bind(&cluster_id)
    .fetch_one(&mut **tx)
    .await?
    .unwrap_or_else(|| pyo_proto::TRAFFIC_REGION.into());

    // A private registry's login, matched by the image's host (built images
    // come from Pyo's own registry and need none).
    // The service's setting today, even when rolling back to an older spec.
    deploy_spec.autoscale = autoscale_for(&spec, &deploy_spec);
    // And its cron jobs, which are managed apart from deploys.
    deploy_spec.cron_jobs = serde_json::from_value(spec["cronJobs"].clone()).unwrap_or_default();
    deploy_spec.network_isolation =
        sqlx::query_scalar("SELECT network_isolation FROM pyo.projects WHERE id = $1")
            .bind(&project_id)
            .fetch_one(&mut **tx)
            .await?;
    // Its namespace's team label, which lets it reach the team's databases.
    deploy_spec.team_id = team_id.clone();
    // Its firewall as it is now, rollbacks included.
    crate::firewall::fill(tx, &cluster_id, req.service_id, &mut deploy_spec).await?;
    // An image in Pyo registry, by whatever name it's given (the door's,
    // the tailnet's, localhost's...): as servers pull it. Then, whoever's it
    // is: a build of one of the team's services, or a repository the team
    // pushed first (names stay put when a team, project or service is
    // renamed). Nothing else of Pyo registry's, and nothing else on this
    // machine's own addresses.
    // A hosted Pyo: an image the team pushed to this cluster's own registry,
    // by its door's tailnet name. The servers pull it from the registry
    // itself, and the door only took the team's own.
    let mut in_this_cluster = false;
    if let Some(door) = crate::registrydoor::cluster_address(tx, &cluster_id).await?
        && let Some(rest) = deploy_spec.image.strip_prefix(&format!("{door}/"))
    {
        deploy_spec.image = format!("{}/{rest}", registry().pull);
        in_this_cluster = true;
    }
    match pyo_registry_image(&deploy_spec.image) {
        _ if in_this_cluster => {}
        Some(Ok(pulled)) => deploy_spec.image = pulled,
        Some(Err(why)) => return Err(ApiError::forbidden(why)),
        None => {}
    }
    if !in_this_cluster
        && let Some(rest) = deploy_spec
            .image
            .strip_prefix(&format!("{}/", registry().pull))
    {
        let repo = rest.split('@').next().unwrap_or(rest);
        let repo = repo
            .rsplit_once(':')
            .filter(|(_, t)| !t.contains('/'))
            .map_or(repo, |(r, _)| r);
        let ours = match repo.strip_prefix("pyo/services/") {
            Some(service) => {
                sqlx::query_scalar::<_, String>("SELECT team_id FROM pyo.services WHERE id = $1")
                    .bind(service)
                    .fetch_optional(&mut **tx)
                    .await?
            }
            None if repo.starts_with("pyo/") => None,
            None => {
                sqlx::query_scalar("SELECT team_id FROM pyo.registry_repos WHERE repo = $1")
                    .bind(repo)
                    .fetch_optional(&mut **tx)
                    .await?
            }
        };
        if ours.as_deref() != Some(team_id.as_str()) {
            return Err(ApiError::forbidden(
                "That image isn't one of your team's in Pyo registry.",
            ));
        }
    }
    if !deploy_spec.image.is_empty() {
        deploy_spec.pull_login_id = sqlx::query_scalar(
            "SELECT id FROM pyo.registry_logins WHERE team_id = $1 AND host = $2",
        )
        .bind(&team_id)
        .bind(crate::registry::image_host(&deploy_spec.image))
        .fetch_optional(&mut **tx)
        .await?
        .unwrap_or_default();
    }
    // A tag of an image service: what it points to now. A rollback runs
    // the exact image it pinned instead, and other sources are built and
    // pushed by digest.
    deploy_spec.resolve_tag = None;
    deploy_spec.pull_always = false;
    let mut resolved_here = false;
    // Why the tag couldn't be looked up here, when the servers pull it fresh.
    let mut unresolved: Option<String> = None;
    if service_kind == "image" && req.rollback_of.is_none() && req.promote.is_none() {
        match tag_at(&deploy_spec.image, in_this_cluster) {
            Some(TagAt::Here { repository, tag }) => {
                let digest = crate::registry::tag_digest(
                    &format!("http://{}", registry().internal),
                    &repository,
                    &tag,
                )
                .await;
                let name = deploy_spec
                    .image
                    .strip_suffix(&format!(":{tag}"))
                    .unwrap_or(&deploy_spec.image)
                    .to_owned();
                // Said by the name the team gave it, not the one servers pull.
                let said = str_at(&spec, &["source", "image"]).trim().to_owned();
                match digest {
                    Ok(digest) => {
                        // As Pyo pins what ran: the name and the digest.
                        deploy_spec.image = format!("{name}@{digest}");
                        resolved_here = true;
                    }
                    // Not reachable from here: the servers pull it fresh,
                    // as the agent does for other registries.
                    Err(pyo_proto::TagProblem::Unreachable(why)) => {
                        deploy_spec.pull_always = true;
                        unresolved = Some(pyo_proto::TagProblem::pulled_fresh(&said, &tag, &why));
                    }
                    Err(p) => return Err(ApiError::conflict(p.message(&said, &tag, false))),
                }
            }
            Some(TagAt::Agent(l)) => deploy_spec.resolve_tag = Some(l),
            None => {}
        }
    }
    let mut warnings: Vec<String> = vec![];
    // An agent before 0.52.1 ignores both and runs the tag as a server has
    // it. Said, not refused: the deploy goes on.
    if (deploy_spec.resolve_tag.is_some() || deploy_spec.pull_always)
        && agent_predates_tag_lookup(tx, &cluster_id).await?
    {
        warnings.push(OLD_AGENT_TAG.to_owned());
    }
    if let Some(u) = &unresolved {
        warnings.push(u.clone());
    }
    let mut source = source;
    if let Some(c) = req.commit.filter(|c| !c.is_empty()) {
        source["commit"] = json!(c);
    }
    // No image yet: a Git source that has to be built first.
    let needs_build = deploy_spec.image.is_empty();
    if needs_build {
        // A builder of the service's cluster builds it (builders.rs), or
        // one of another cluster when images go to Pyo's registry.
        let anywhere = crate::builders::builds_for_other_clusters();
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pyo.builders WHERE team_id = $1 AND status = 'ready' AND ($3 OR cluster_id = $2))",
        )
        .bind(&team_id)
        .bind(&cluster_id)
        .bind(anywhere)
        .fetch_one(&mut **tx)
        .await?;
        if !ready {
            return Err(ApiError::conflict(
                match (anywhere, source["type"] == json!("upload")) {
                    (true, false) => {
                        "Git deploys need a builder. Add one in Builders, then deploy again."
                    }
                    (false, false) => {
                        "Git deploys need a builder in the service's cluster. Add one in Builders, then deploy again."
                    }
                    (true, true) => {
                        "Deploying a folder needs a builder. Add one in Builders, then deploy again."
                    }
                    (false, true) => {
                        "Deploying a folder needs a builder in the service's cluster. Add one in Builders, then deploy again."
                    }
                },
            ));
        }
    }
    let now = now_ms();
    let revision_label = if needs_build && source["type"] == json!("upload") {
        str_at(&source, &["sha256"]).chars().take(7).collect()
    } else if needs_build {
        match str_at(&source, &["commit"]) {
            "" => str_at(&source, &["branch"]).to_owned(),
            c => c.chars().take(7).collect(),
        }
    } else if matches!(source["type"].as_str(), Some("git" | "upload")) {
        // A rollback or retry of a build: same image, same commit.
        deploy_spec
            .image
            .rsplit('@')
            .next()
            .map(|d| d.trim_start_matches("sha256:").chars().take(7).collect())
            .unwrap_or_default()
    } else {
        match str_at(&source, &["reference"]) {
            "" => "latest".to_owned(),
            r => r.chars().take(19).collect(),
        }
    };
    let revision_label = match &promoted {
        Some((_, data)) => str_at(data, &["revisionLabel"]).to_owned(),
        None => revision_label,
    };
    let stages: &[&str] = if needs_build { &GIT_STAGES } else { &STAGES };
    let mut data = json!({
        "source": source,
        "revision": deploy_spec.image,
        "revisionLabel": revision_label,
        "trigger": req.trigger,
        "actor": req.actor,
        "stages": stages.iter().map(|s| if *s == "queued" { json!({ "stage": s, "startedAt": now }) } else { json!({ "stage": s }) }).collect::<Vec<_>>(),
        "stageStartedAt": now,
        "events": [],
        "rollbackOf": req.rollback_of,
        // What was live when this rollback started, for "Undo".
        "rollbackFrom": if req.rollback_of.is_some() { json!(live_id) } else { json!(null) },
        "retryOf": req.retry_of,
        "prevServiceStatus": prev_status,
        "config": {
            "replicas": deploy_spec.replicas,
            "resources": deploy_spec.resources,
            "envKeys": deploy_spec.env.iter().map(|e| e.key.clone()).collect::<Vec<_>>(),
        },
    });
    // What runs, known already (the agent reports it for a tag it looks up).
    if resolved_here {
        data["imageId"] = json!(deploy_spec.image);
    }
    // The digest isn't known before the rollout: the pods' own says it.
    if unresolved.is_some() {
        data["tagUnresolved"] = json!(true);
    }
    if !warnings.is_empty() {
        data["warnings"] = json!(warnings);
    }
    // This deploy changed the service's reference: a failure puts the one
    // before back (`settle_service`), so the next plain deploy doesn't
    // retry it.
    let reference_now = str_at(&spec, &["source", "reference"]).trim().to_owned();
    if service_kind == "image" && reference_now != reference_before {
        data["referenceBefore"] = json!(reference_before);
    }
    sqlx::query("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'queued', $6, $7)")
        .bind(req.deployment_id)
        .bind(&team_id)
        .bind(&project_id)
        .bind(req.service_id)
        .bind(&cluster_id)
        .bind(&data)
        .bind({
            let mut stored = serde_json::to_value(&deploy_spec).map_err(anyhow::Error::from)?;
            crate::vault::get().seal_env(&team_id, &mut stored).await?;
            stored
        })
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE pyo.services SET status = 'deploying', pending_changes = false, delete_error = NULL, updated_at = now() WHERE id = $1")
        .bind(req.service_id)
        .execute(&mut **tx)
        .await?;
    let label = deploy_spec.service.name.clone();
    // A rollback to a static deploy: pyo-static first.
    if deploy_spec.site.is_some() {
        crate::sites::sync(tx, &cluster_id).await?;
    }
    if needs_build {
        let job_id = new_id("bld");
        let job = build_job(
            &job_id,
            req.deployment_id,
            &crate::splits::image_owner(tx, req.service_id).await?,
            &source,
            crate::sites::serves_static(&spec),
            upload.map(|u| u.job).or(retried_upload),
        );
        sqlx::query(
            "INSERT INTO pyo.build_jobs (id, team_id, deployment_id, job) VALUES ($1, $2, $3, $4)",
        )
        .bind(&job_id)
        .bind(&team_id)
        .bind(req.deployment_id)
        .bind(serde_json::to_value(&job).map_err(anyhow::Error::from)?)
        .execute(&mut **tx)
        .await?;
    } else {
        send_or_hold(tx, &cluster_id, req.service_id, &prev_status, deploy_spec).await?;
    }
    log_activity(
        tx,
        &team_id,
        req.actor,
        "deployment.started",
        "info",
        &match req.reference {
            Some(r) => format!("Deploying {label} with {}", reference_label(r)),
            None => format!("Deploying {label}"),
        },
        json!({ "kind": "deployment", "id": req.deployment_id, "label": req.deployment_id }),
        match req.reference {
            Some(r) => {
                json!({ "projectId": project_id, "serviceId": req.service_id, "clusterId": cluster_id, "reference": r })
            }
            None => {
                json!({ "projectId": project_id, "serviceId": req.service_id, "clusterId": cluster_id })
            }
        },
    )
    .await?;
    Ok(cluster_id)
}

/// Cancels a deployment that hasn't finished: the agent stops watching it
/// (and settles it cancelled), a build that hasn't finished is dropped, and
/// a rollout it hasn't picked up yet is withdrawn. Its cluster, to wake.
pub async fn cancel(tx: &mut Transaction<'_, Postgres>, deployment_id: &str) -> ApiResult<String> {
    let cluster_id: String =
        sqlx::query_scalar("SELECT cluster_id FROM pyo.deployments WHERE id = $1")
            .bind(deployment_id)
            .fetch_one(&mut **tx)
            .await?;
    enqueue(
        tx,
        &cluster_id,
        Command::Cancel {
            deployment_id: deployment_id.to_owned(),
        },
    )
    .await?;
    // A build that hasn't finished is dropped; its result is ignored.
    sqlx::query("UPDATE pyo.build_jobs SET status = 'cancelled', finished_at = now() WHERE deployment_id = $1 AND status IN ('queued', 'running')")
        .bind(deployment_id)
        .execute(&mut **tx)
        .await?;
    crate::source_uploads::drop_for(&mut **tx, deployment_id).await?;
    // Queued work the agent hasn't picked up yet is withdrawn here.
    sqlx::query("UPDATE pyo.commands SET status = 'failed', done_at = now(), result = '{\"ok\":false,\"message\":\"Cancelled\",\"logs\":[]}' WHERE status = 'pending' AND command->>'kind' = 'deploy' AND command->>'deploymentId' = $1")
        .bind(deployment_id)
        .execute(&mut **tx)
        .await?;
    Ok(cluster_id)
}

/// How long a rollout waits for its service's databases before it fails.
pub const DATABASE_WAIT_SECS: i64 = 15 * 60;

/// How long a database may say it can't start (no server has room for an
/// instance) before the rollout waiting for it fails: a server may still be
/// joining, or freeing room.
pub const DATABASE_STUCK_SECS: i64 = 2 * 60;

/// How long an instance may have no server, when the database doesn't say
/// why (its controller is older), before the rollout fails. Longer: its
/// volume may still be being made.
pub const DATABASE_NO_SERVER_SECS: i64 = 5 * 60;

/// The service's connected databases that don't serve yet, by name, with
/// their status. A degraded one serves (some of its instances are still
/// coming up).
async fn unready_databases(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
) -> ApiResult<Vec<(String, Value)>> {
    Ok(sqlx::query_as(
        "SELECT m.name, m.status FROM pyo.database_links l JOIN pyo.databases m ON m.id = l.database_id
          WHERE l.service_id = $1 AND m.state = 'active' AND coalesce(m.status->>'phase', '') NOT IN ('Ready', 'Degraded')
          ORDER BY m.name",
    )
    .bind(service_id)
    .fetch_all(&mut **tx)
    .await?)
}

/// Send a rollout to the cluster now, or, while a database the service is
/// connected to isn't ready yet (one just made with it), hold it at
/// "waiting_database" until it is (`release_waiting`). A service whose
/// databases all serve goes straight on.
async fn send_or_hold(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    service_id: &str,
    prev_status: &str,
    spec: DeploySpec,
) -> ApiResult<()> {
    let waiting = unready_databases(tx, service_id).await?;
    if waiting.is_empty() {
        // The rollout's own timeout starts now (see `sweep`), not when the
        // deployment was made: a build or a wait came first.
        sqlx::query("UPDATE pyo.deployments SET data = data || jsonb_build_object('sentAt', $2::bigint) WHERE id = $1")
            .bind(&spec.deployment_id)
            .bind(now_ms())
            .execute(&mut **tx)
            .await?;
        let spec = with_fallback(tx, service_id, prev_status, spec).await?;
        enqueue(tx, cluster_id, Command::Deploy(Box::new(spec))).await?;
        return Ok(());
    }
    let deployment_id = spec.deployment_id;
    let mut data: Value = sqlx::query_scalar("SELECT data FROM pyo.deployments WHERE id = $1")
        .bind(&deployment_id)
        .fetch_one(&mut **tx)
        .await?;
    let now = now_ms();
    if let Some(stages) = data["stages"].as_array_mut() {
        for s in stages.iter_mut() {
            if s["startedAt"].is_number() && !s["finishedAt"].is_number() {
                s["finishedAt"] = json!(now);
            }
        }
        let at = stages
            .iter()
            .position(|s| s["stage"] == json!("applying"))
            .unwrap_or(stages.len());
        stages.insert(at, json!({ "stage": "waiting_database", "startedAt": now }));
    }
    data["stageStartedAt"] = json!(now);
    data["waitingSince"] = json!(now);
    sqlx::query("UPDATE pyo.deployments SET status = 'waiting_database', data = $2 WHERE id = $1")
        .bind(&deployment_id)
        .bind(&data)
        .execute(&mut **tx)
        .await?;
    for (name, _) in &waiting {
        sqlx::query("INSERT INTO pyo.deployment_logs (deployment_id, at, level, source, message) VALUES ($1, now(), 'info', 'pyo', $2)")
            .bind(&deployment_id)
            .bind(format!("Waiting for database {name}"))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Rollouts held for their databases: sent once those are ready, failed
/// after `DATABASE_WAIT_SECS`.
async fn release_waiting(state: &AppState) -> ApiResult<()> {
    let held: Vec<String> =
        sqlx::query_scalar("SELECT id FROM pyo.deployments WHERE status = 'waiting_database'")
            .fetch_all(&state.db)
            .await?;
    for id in held {
        let mut tx = state.db.begin().await?;
        // Still held, and nobody asked to cancel it (the agent settles that).
        let row: Option<(String, String, Value, Value)> = sqlx::query_as(
            "SELECT cluster_id, service_id, spec, data FROM pyo.deployments d
              WHERE id = $1 AND status = 'waiting_database'
                AND NOT EXISTS (SELECT 1 FROM pyo.commands c WHERE c.command->>'kind' = 'cancel' AND c.command->>'deployment_id' = d.id)
              FOR UPDATE",
        )
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((cluster_id, service_id, mut spec, data)) = row else {
            continue;
        };
        let waiting = unready_databases(&mut tx, &service_id).await?;
        if waiting.is_empty() {
            crate::vault::get().open_env(&mut spec).await?;
            let deploy: DeploySpec = serde_json::from_value(spec).map_err(anyhow::Error::from)?;
            send_or_hold(
                &mut tx,
                &cluster_id,
                &service_id,
                data["prevServiceStatus"].as_str().unwrap_or(""),
                deploy,
            )
            .await?;
            tx.commit().await?;
            state.wake(&cluster_id).await;
            continue;
        }
        let since = data["waitingSince"].as_i64().unwrap_or(0);
        let now = now_ms();
        let had = data.get("stuckSince").cloned().unwrap_or(json!({}));
        let (stuck_since, cannot) = stuck(&waiting, &had, now);
        if stuck_since != had {
            sqlx::query("UPDATE pyo.deployments SET data = data || jsonb_build_object('stuckSince', $2::jsonb) WHERE id = $1")
                .bind(&id)
                .bind(&stuck_since)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        let failure = match cannot {
            Some(message) => Some(("DatabaseUnschedulable", message)),
            None if now - since > DATABASE_WAIT_SECS * 1000 => {
                let names: Vec<String> = waiting.into_iter().map(|(n, _)| n).collect();
                Some(("DatabaseNotReady", not_ready_message(&names)))
            }
            None => None,
        };
        if let Some((reason, message)) = failure {
            let p = DeploymentProgress {
                status: "failed".into(),
                failure: Some(pyo_proto::Failure {
                    stage: "waiting_database".into(),
                    reason: reason.into(),
                    message,
                }),
                ..Default::default()
            };
            apply_progress(state, &cluster_id, &id, p).await?;
        }
    }
    Ok(())
}

/// A rollout that needs what the cluster's outdated install refuses.
fn outdated_failure() -> DeploymentProgress {
    not_sent("AgentOutdated", crate::install::outdated_deploy())
}

/// A deployment that fails here, before it goes to the agent.
fn not_sent(reason: &str, message: String) -> DeploymentProgress {
    DeploymentProgress {
        status: "failed".into(),
        failure: Some(pyo_proto::Failure {
            stage: "applying".into(),
            reason: reason.into(),
            message: message.clone(),
        }),
        logs: vec![pyo_proto::LogLine {
            at: now_ms(),
            level: "error".into(),
            source: "pyo".into(),
            message,
        }],
        ..Default::default()
    }
}

/// A failure the agent reported, as the user reads it: a write the
/// cluster's install refused, while that install is older than Pyo's, is
/// the connect command's to fix (the agent's log line keeps Kubernetes'
/// words).
fn shown_failure(f: &mut pyo_proto::Failure, install: &str) {
    if crate::install::shown(Some(&f.message), install).as_deref() == Some(crate::install::OUTDATED)
    {
        f.reason = "AgentOutdated".into();
        f.message = crate::install::outdated_deploy();
    }
}

/// Why a database can't start, from its status, to follow "can't start: ",
/// and how long it may say so first. A setup that failed (the reason
/// SetupFailed) at once. Its controller's words when it gives the reason
/// Unschedulable; from older controllers, which don't, an instance that
/// has no server.
fn cannot_start(status: &Value) -> Option<(String, i64)> {
    const NO_ROOM: &str = "no server has room for it";
    // It won't get further by waiting: someone has to start it over.
    if status["reason"] == crate::databases::SETUP_FAILED {
        return Some(("its setup failed. Use Retry setup on its page".into(), 0));
    }
    if status["reason"] == "Unschedulable" {
        let mut words = status["message"].as_str().unwrap_or_default().chars();
        let why = match words.next() {
            Some(first) => first.to_lowercase().chain(words).collect(),
            None => NO_ROOM.into(),
        };
        return Some((why, DATABASE_STUCK_SECS));
    }
    status["members"]
        .as_array()?
        .iter()
        .any(|m| m["node"].as_str() == Some("") && m["ready"] != true)
        .then(|| (NO_ROOM.into(), DATABASE_NO_SERVER_SECS))
}

/// Since when (ms) each waiting database can't start, by name, kept from
/// the last pass's (`before`), and the failure once one has been so for
/// longer than it may.
fn stuck(waiting: &[(String, Value)], before: &Value, now: i64) -> (Value, Option<String>) {
    let mut since = serde_json::Map::new();
    let mut failure = None;
    for (name, status) in waiting {
        let Some((why, grace)) = cannot_start(status) else {
            continue;
        };
        let at = before[name].as_i64().unwrap_or(now);
        since.insert(name.clone(), json!(at));
        if failure.is_none() && now - at > grace * 1000 {
            failure = Some(format!("Database {name} can't start: {why}."));
        }
    }
    (Value::Object(since), failure)
}

fn not_ready_message(names: &[String]) -> String {
    let mins = DATABASE_WAIT_SECS / 60;
    match names {
        [one] => format!("Database {one} wasn't ready after {mins} minutes."),
        many => format!(
            "Databases {} weren't ready after {mins} minutes.",
            many.join(", ")
        ),
    }
}

/// Attach the live version to a rollout so the agent can put it back if the
/// rollout fails or is cancelled. Not for stopped services (that would start
/// them) or services that opted out.
async fn with_fallback(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    service_status: &str,
    mut spec: DeploySpec,
) -> ApiResult<DeploySpec> {
    if service_status == "stopped" {
        return Ok(spec);
    }
    let live: Option<(Value, Value, Option<String>)> = sqlx::query_as(
        "SELECT coalesce(a.spec->'autoRollback', 'true'), d.spec, d.data->>'pinnedImage' FROM pyo.services a JOIN pyo.deployments d ON d.id = a.current_deployment_id
          WHERE a.id = $1 AND d.status = 'succeeded' AND d.id <> $2",
    )
    .bind(service_id)
    .bind(&spec.deployment_id)
    .fetch_optional(&mut **tx)
    .await?;
    let live = match live {
        Some((auto, mut prev, pinned)) => {
            crate::vault::get().open_env(&mut prev).await?;
            Some((auto, prev, pinned))
        }
        None => None,
    };
    if let Some((auto, prev, pinned)) = live
        && auto != json!(false)
        && let Ok(mut prev) = serde_json::from_value::<DeploySpec>(prev)
    {
        prev.fallback = None;
        // Exactly what runs now, even if its tag has moved since: never
        // looked up again.
        // A tag that was pulled fresh, too: its digest is pinned once it ran.
        if let Some(p) = pinned.filter(|p| !p.is_empty()) {
            prev.image = p;
            prev.pull_always = false;
        }
        prev.resolve_tag = None;
        // The volumes as they are now, as the rollout has them.
        prev.volumes = spec.volumes.clone();
        spec.fallback = Some(Box::new(prev));
    }
    Ok(spec)
}

pub async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    command: Command,
) -> ApiResult<String> {
    let id = new_id("cmd");
    // Queued commands keep env values sealed; the agent gets them opened.
    let mut stored = serde_json::to_value(&command).map_err(anyhow::Error::from)?;
    let team: String = sqlx::query_scalar("SELECT team_id FROM pyo.clusters WHERE id = $1")
        .bind(cluster_id)
        .fetch_one(&mut **tx)
        .await?;
    // A hosted team's plan paused or ended: no changes (gate.rs).
    crate::gate::check_queue(tx, &team, stored["kind"].as_str().unwrap_or("")).await?;
    crate::vault::get().seal_env(&team, &mut stored).await?;
    crate::teambackup::seal_command(&team, &mut stored).await?;
    // clock_timestamp(), not now(): commands queued in one transaction keep
    // their order (the WAF's install, then the routes that use it).
    sqlx::query("INSERT INTO pyo.commands (id, cluster_id, command, created_at) VALUES ($1, $2, $3, clock_timestamp())")
        .bind(&id)
        .bind(cluster_id)
        .bind(stored)
        .execute(&mut **tx)
        .await?;
    Ok(id)
}

/// Record a step the agent reports. Final statuses settle the service.
pub async fn apply_progress(
    state: &AppState,
    cluster_id: &str,
    deployment_id: &str,
    p: DeploymentProgress,
) -> ApiResult<()> {
    let mut tx = state.db.begin().await?;
    // Its end changes the service too: that first, as every change to one does.
    if is_final(&p.status) {
        let service: Option<String> = sqlx::query_scalar("SELECT service_id FROM pyo.deployments WHERE id = $1 AND cluster_id = $2")
            .bind(deployment_id)
            .bind(cluster_id)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some(service) = service {
            crate::splits::lock(&mut tx, &service).await?;
        }
    }
    let row: Option<(String, String, String, Value)> = sqlx::query_as("SELECT service_id, team_id, status, data FROM pyo.deployments WHERE id = $1 AND cluster_id = $2 FOR UPDATE")
        .bind(deployment_id)
        .bind(cluster_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((service_id, team_id, status, mut data)) = row else {
        return Err(ApiError::not_found("Deployment"));
    };

    for l in &p.logs {
        sqlx::query("INSERT INTO pyo.deployment_logs (deployment_id, at, level, source, message) VALUES ($1, to_timestamp($2 / 1000.0), $3, $4, $5)")
            .bind(deployment_id)
            .bind(l.at as f64)
            .bind(&l.level)
            .bind(&l.source)
            .bind(l.message.chars().take(4000).collect::<String>())
            .execute(&mut *tx)
            .await?;
    }
    if !p.events.is_empty() {
        let events = data["events"]
            .as_array_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        let mut all: Vec<Value> = events;
        all.extend(
            p.events
                .iter()
                .map(|e| serde_json::to_value(e).unwrap_or_default()),
        );
        let skip = all.len().saturating_sub(200);
        data["events"] = Value::Array(all.into_iter().skip(skip).collect());
    }
    // What the node actually ran; a tag gets pinned to it on success.
    if let Some(rev) = &p.revision {
        data["imageId"] = json!(rev);
    }
    if let Some(rb) = p.rolled_back {
        data["autoRolledBack"] = json!(rb);
    }
    // Its tag couldn't be looked up: pulled fresh, the digest known once
    // the pods run (`revision`).
    if let Some(why) = &p.tag_unresolved {
        data["tagUnresolved"] = json!(true);
        let mut w: Vec<Value> = data["warnings"].as_array().cloned().unwrap_or_default();
        if !w.contains(&json!(why)) {
            w.push(json!(why));
        }
        data["warnings"] = Value::Array(w);
    }

    // A late report for a rollout that already settled only adds logs.
    if is_final(&status) || p.status.is_empty() || p.status == status {
        sqlx::query("UPDATE pyo.deployments SET data = $2 WHERE id = $1")
            .bind(deployment_id)
            .bind(&data)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(());
    }

    let now = now_ms();
    if let Some(stages) = data["stages"].as_array_mut() {
        // Rolling back isn't planned up front; it's added when it happens.
        if !is_final(&p.status) && !stages.iter().any(|s| s["stage"] == json!(p.status)) {
            stages.push(json!({ "stage": p.status }));
        }
        for s in stages.iter_mut() {
            if s["startedAt"].is_number()
                && !s["finishedAt"].is_number()
                && s["stage"] != json!(p.status)
            {
                s["finishedAt"] = json!(now);
            }
            if s["stage"] == json!(p.status) && !s["startedAt"].is_number() {
                s["startedAt"] = json!(now);
            }
        }
    }
    data["stageStartedAt"] = json!(now);
    if let Some(mut f) = p.failure.clone() {
        if f.reason == "ApplyFailed" {
            shown_failure(
                &mut f,
                &crate::install::state_of(&mut *tx, cluster_id).await?,
            );
        }
        data["failure"] = serde_json::to_value(&f).unwrap_or_default();
    }

    let finished = is_final(&p.status);
    let mut wake: Vec<String> = vec![];
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE pyo.deployments SET status = $2, data = $3{} WHERE id = $1",
        if finished {
            ", finished_at = now()"
        } else {
            ""
        }
    )))
    .bind(deployment_id)
    .bind(&p.status)
    .bind(&data)
    .execute(&mut *tx)
    .await?;

    if finished {
        // Follow-ups as jobs in this transaction: they happen even if this
        // process stops right after the commit.
        for (repo, digest) in settle_service(
            &mut tx,
            &service_id,
            &team_id,
            deployment_id,
            &p.status,
            &data,
        )
        .await?
        {
            crate::jobs::enqueue(
                &mut *tx,
                "registry.delete",
                json!({ "repo": repo, "digest": digest }),
            )
            .await?;
        }
        crate::splits::deployment_settled(&mut tx, &service_id, deployment_id, &p.status, &mut wake)
            .await?;
        if crate::git::reports_status(&data["source"]) {
            let msg = data["failure"]["message"].as_str().unwrap_or("");
            let (gh, text) = match p.status.as_str() {
                "succeeded" => ("success", "Deployed"),
                "cancelled" => ("error", "Cancelled"),
                _ => (
                    "failure",
                    if msg.is_empty() {
                        "The deploy failed"
                    } else {
                        msg
                    },
                ),
            };
            crate::jobs::enqueue(
                &mut *tx,
                "git.status",
                crate::jobs::git_status(deployment_id, gh, text),
            )
            .await?;
        }
    }
    // Its routes are written at the end of "applying" (a static site's
    // that becomes a service, at the end), with the firewall it was handed.
    if (finished || status == "applying")
        && crate::firewall::resend_if_changed(&mut tx, cluster_id, &service_id, deployment_id)
            .await?
    {
        wake.push(cluster_id.to_owned());
    }
    tx.commit().await?;
    for c in wake {
        state.wake(&c).await;
    }
    Ok(())
}

/// After a rollout ends: which deployment is live and what the service's status
/// is. Returns registry images that are no longer kept, to delete.
async fn settle_service(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    team_id: &str,
    deployment_id: &str,
    outcome: &str,
    data: &Value,
) -> ApiResult<Vec<(String, String)>> {
    let (name, project_id, cluster_id, current): (String, String, String, Option<String>) =
        sqlx::query_as("SELECT name, project_id, cluster_id, current_deployment_id FROM pyo.services WHERE id = $1")
            .bind(service_id)
            .fetch_one(&mut **tx)
            .await?;
    let ctx = json!({ "projectId": project_id, "serviceId": service_id, "clusterId": cluster_id });
    let target = json!({ "kind": "deployment", "id": deployment_id, "label": deployment_id });
    match outcome {
        "succeeded" => {
            sqlx::query("UPDATE pyo.services SET status = 'running', current_deployment_id = $2, updated_at = now() WHERE id = $1")
                .bind(service_id)
                .bind(deployment_id)
                .execute(&mut **tx)
                .await?;
            // Its domains route now (TLS status from the agent's reports).
            crate::routes::mark_routed(tx, service_id, None).await?;
            pin_image(tx, deployment_id, data).await?;
            // A static site has no replicas of its own: its runtime says
            // it's served as files (a service's comes with heartbeats).
            sqlx::query("UPDATE pyo.services SET runtime = '{\"desired\":0,\"readyReplicas\":0,\"cpuMillis\":0,\"memoryMi\":0,\"restarts\":0,\"replicas\":[],\"static\":true}'
                          WHERE id = $1 AND EXISTS (SELECT 1 FROM pyo.deployments d WHERE d.id = $2 AND jsonb_typeof(d.spec->'site') = 'object')")
                .bind(service_id)
                .bind(deployment_id)
                .execute(&mut **tx)
                .await?;
            // pyo-static goes once no site there needs it.
            crate::sites::sync(tx, &cluster_id).await?;
            let rollback = data["rollbackOf"].is_string();
            let kind = if rollback {
                "deployment.rollback"
            } else {
                "deployment.succeeded"
            };
            let title = if rollback {
                format!("Rolled back {name}")
            } else {
                format!("Deployed {name}")
            };
            log_activity(tx, team_id, "pyo", kind, "success", &title, target, ctx).await?;
            return prune_images(tx, service_id, team_id).await;
        }
        "failed" => {
            let rolled_back = data["autoRolledBack"] == json!(true);
            // Nothing applied (a tag the registry couldn't say): the live
            // version runs as it did.
            let untouched = pyo_proto::TagProblem::applied_nothing(
                data["failure"]["reason"].as_str().unwrap_or(""),
            );
            // Rolled back: the previous version serves again. Otherwise a
            // failed rolling update still keeps the previous pods serving.
            let status = if current.is_none() {
                "failed"
            } else if rolled_back || untouched {
                "running"
            } else {
                "degraded"
            };
            sqlx::query("UPDATE pyo.services SET status = $2, updated_at = now() WHERE id = $1")
                .bind(service_id)
                .bind(status)
                .execute(&mut **tx)
                .await?;
            let reason = data["failure"]["message"]
                .as_str()
                .unwrap_or("Rollout failed");
            let title = if rolled_back {
                format!("{name} deploy failed and was rolled back: {reason}")
            } else {
                format!("{name} deploy failed: {reason}")
            };
            log_activity(
                tx,
                team_id,
                "pyo",
                "deployment.failed",
                "failure",
                &title,
                target,
                ctx,
            )
            .await?;
            restore_reference(tx, service_id, deployment_id, &name, data).await?;
        }
        _ => {
            let prev = data["prevServiceStatus"].as_str().unwrap_or("stopped");
            let status = if data["autoRolledBack"] == json!(true) {
                "running"
            } else if prev == "deploying" {
                if current.is_some() {
                    "running"
                } else {
                    "stopped"
                }
            } else {
                prev
            };
            sqlx::query("UPDATE pyo.services SET status = $2, updated_at = now() WHERE id = $1")
                .bind(service_id)
                .bind(status)
                .execute(&mut **tx)
                .await?;
            log_activity(
                tx,
                team_id,
                "pyo",
                "deployment.cancelled",
                "warning",
                &format!("Cancelled deploy of {name}"),
                target,
                ctx,
            )
            .await?;
            restore_reference(tx, service_id, deployment_id, &name, data).await?;
        }
    }
    crate::sites::sync(tx, &cluster_id).await?;
    Ok(vec![])
}

/// A deploy that set a new reference and didn't succeed (failed, rolled
/// back by the agent, or cancelled): the service gets the one before
/// back, so its next plain deploy doesn't try the failed one again. Not
/// when the reference was changed again since (in the dashboard, by
/// another deploy): that one stays.
async fn restore_reference(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    deployment_id: &str,
    name: &str,
    data: &Value,
) -> ApiResult<()> {
    let Some(before) = data.get("referenceBefore").and_then(Value::as_str) else {
        return Ok(());
    };
    let tried = str_at(data, &["source", "reference"]).trim();
    let restored = sqlx::query(
        "UPDATE pyo.services SET spec = CASE WHEN $2 = '' THEN spec #- '{source,reference}'
                                             ELSE jsonb_set(spec, '{source,reference}', to_jsonb($2::text)) END
          WHERE id = $1 AND coalesce(trim(spec->'source'->>'reference'), '') = $3",
    )
    .bind(service_id)
    .bind(before)
    .bind(tried)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        > 0;
    if restored {
        let label = |r: &str| reference_label(if r.is_empty() { "latest" } else { r });
        sqlx::query("INSERT INTO pyo.deployment_logs (deployment_id, at, level, source, message) VALUES ($1, now(), 'info', 'pyo', $2)")
            .bind(deployment_id)
            .bind(format!(
                "{name} is set back to {}. The next deploy runs it, not {}.",
                label(before),
                label(tried)
            ))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// "nginx:1.27-alpine" + "docker.io/library/nginx@sha256:ab…" ->
/// "nginx@sha256:ab…": the same name, pinned to what actually ran, so a
/// rollback gets exactly these bytes even if the tag moves later.
fn pinned(image: &str, image_id: &str) -> Option<String> {
    if image.contains('@') {
        return None;
    }
    let digest = image_id.rsplit_once('@')?.1;
    if !digest.starts_with("sha256:") || digest.len() != 71 {
        return None;
    }
    let (dir, last) = image
        .rsplit_once('/')
        .map(|(d, l)| (Some(d), l))
        .unwrap_or((None, image));
    let repo = last.split(':').next().unwrap_or(last);
    Some(match dir {
        Some(d) => format!("{d}/{repo}@{digest}"),
        None => format!("{repo}@{digest}"),
    })
}

/// Record the pinned image next to the spec. The spec stays as applied, so
/// putting this version back after a failed rollout matches its running
/// pods exactly; a rollback started later uses the pinned image.
async fn pin_image(
    tx: &mut Transaction<'_, Postgres>,
    deployment_id: &str,
    data: &Value,
) -> ApiResult<()> {
    let image: String = sqlx::query_scalar(
        "SELECT coalesce(spec->>'image', '') FROM pyo.deployments WHERE id = $1",
    )
    .bind(deployment_id)
    .fetch_one(&mut **tx)
    .await?;
    if let Some(p) = pinned(&image, data["imageId"].as_str().unwrap_or("")) {
        sqlx::query("UPDATE pyo.deployments SET data = jsonb_set(data, '{pinnedImage}', to_jsonb($2::text)) WHERE id = $1").bind(deployment_id).bind(&p).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Keep the images of the team's `retainDeployments` newest successful
/// deployments of a service (and the live one); older images Pyo built are
/// marked expired and returned as (repository, digest) to delete, unless
/// something else still runs or keeps the same image.
async fn prune_images(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    team_id: &str,
) -> ApiResult<Vec<(String, String)>> {
    let keep: i64 = sqlx::query_scalar("SELECT coalesce((preferences->>'retainDeployments')::bigint, 20) FROM pyo.teams WHERE id = $1").bind(team_id).fetch_one(&mut **tx).await?;
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT d.id, coalesce(d.spec->>'image', ''), coalesce(d.id = a.current_deployment_id, false) OR coalesce((d.data->>'imageExpired')::bool, false)
           FROM pyo.deployments d JOIN pyo.services a ON a.id = d.service_id
          WHERE d.service_id = $1 AND d.status = 'succeeded' ORDER BY d.created_at DESC, d.id DESC",
    )
    .bind(service_id)
    .fetch_all(&mut **tx)
    .await?;
    let keep = keep.max(1) as usize;
    let pull = &registry().pull;
    // The same image elsewhere: another service's live or kept deployment,
    // or any rollout still going.
    let candidates: Vec<String> = rows
        .iter()
        .skip(keep)
        .filter(|r| !r.2)
        .map(|r| r.1.clone())
        .collect();
    let elsewhere: Vec<String> = if candidates.is_empty() {
        vec![]
    } else {
        sqlx::query_scalar(
            "SELECT DISTINCT d.spec->>'image' FROM pyo.deployments d
              WHERE d.spec->>'image' = ANY($2)
                AND (d.status NOT IN ('succeeded', 'failed', 'cancelled')
                     OR (d.service_id <> $1 AND d.status = 'succeeded' AND NOT coalesce((d.data->>'imageExpired')::bool, false)))",
        )
        .bind(service_id)
        .bind(&candidates)
        .fetch_all(&mut **tx)
        .await?
    };
    let elsewhere = elsewhere
        .iter()
        .filter_map(|i| built_image(pull, i))
        .collect();
    let (expired, delete) = retention(&rows, keep, pull, &elsewhere);
    for id in expired {
        sqlx::query(
            "UPDATE pyo.deployments SET data = data || '{\"imageExpired\": true}' WHERE id = $1",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(delete)
}

/// An image Pyo built, as (repository, digest): "<pull>/pyo/services/<id>@sha256:…".
fn built_image(pull: &str, image: &str) -> Option<(String, String)> {
    let (repo, digest) = image
        .strip_prefix(pull)?
        .strip_prefix('/')?
        .split_once('@')?;
    (repo.starts_with("pyo/services/") && digest.starts_with("sha256:"))
        .then(|| (repo.to_owned(), digest.to_owned()))
}

/// Which of a service's succeeded deployments (id, image, live or already
/// expired; newest first) lose their image, and the images to delete. The
/// newest `keep`, the live one and those already expired keep theirs; an
/// older one whose image is still in use (by one of those, or `elsewhere`)
/// keeps it too, so it can still be rolled back to. Registry deletes are by
/// repository and digest: one image deployed twice is deleted once.
fn retention<'a>(
    rows: &'a [(String, String, bool)],
    keep: usize,
    pull: &str,
    elsewhere: &std::collections::HashSet<(String, String)>,
) -> (Vec<&'a str>, Vec<(String, String)>) {
    let (kept, older) = rows.split_at(keep.min(rows.len()));
    let mut in_use: std::collections::HashSet<(String, String)> = elsewhere.clone();
    in_use.extend(
        kept.iter()
            .chain(older.iter().filter(|r| r.2))
            .filter_map(|r| built_image(pull, &r.1)),
    );
    let mut expired = vec![];
    let mut delete: Vec<(String, String)> = vec![];
    for (id, image, skip) in older {
        let Some(key) = (!*skip).then(|| built_image(pull, image)).flatten() else {
            continue;
        };
        if in_use.contains(&key) {
            continue;
        }
        expired.push(id.as_str());
        if !delete.contains(&key) {
            delete.push(key);
        }
    }
    (expired, delete)
}

/// An image in Pyo registry, named by any of its addresses (the door's on
/// the tailnet or in the cluster, the registry's own, or this machine's
/// loopback on the pull port), as servers pull it: Some(Ok(name)). An image
/// on another port of this machine's own addresses: Some(Err(why)). None
/// for any other registry.
pub fn pyo_registry_image(image: &str) -> Option<Result<String, &'static str>> {
    let r = registry();
    if let Some(p) = crate::registrydoor::as_pulled(image) {
        return Some(Ok(p));
    }
    let (host, rest) = image.split_once('/')?;
    // Docker Hub's short names ("library/nginx") have no host.
    if !(host.contains('.') || host.contains(':') || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let pulled = || Some(Ok(format!("{}/{rest}", r.pull)));
    if host == r.pull || host == r.internal || host == DOOR_IN_CLUSTER || {
        let push = registry_push();
        !push.is_empty() && host == push.to_ascii_lowercase()
    } {
        return pulled();
    }
    let (name, port) = split_port(&host);
    // The registry and its door by any of their in-cluster names.
    if name.starts_with("pyo-registry")
        && (name.ends_with(".pyo-system") || name.contains(".pyo-system.svc"))
    {
        return pulled();
    }
    if loopback(name) {
        let pull_port = split_port(&r.pull).1;
        return if port == pull_port {
            pulled()
        } else {
            Some(Err(
                "Pyo doesn't pull images from its own machine's addresses.",
            ))
        };
    }
    None
}

/// "host:port" (or "[v6]:port") → (host, port).
fn split_port(host: &str) -> (&str, Option<&str>) {
    if let Some(v6) = host.strip_prefix('[') {
        let (h, rest) = v6.split_once(']').unwrap_or((v6, ""));
        return (h, rest.strip_prefix(':'));
    }
    match host.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h, Some(p)),
        _ => (host, None),
    }
}

/// This machine, by any name: localhost, the loopback ranges, "any".
fn loopback(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback() || v4.is_unspecified(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
        Err(_) => false,
    }
}

/// Remove a manifest from Pyo's registry (a job). Its layers are freed by
/// the registry's garbage collection.
pub async fn delete_image(repo: &str, digest: &str) -> anyhow::Result<()> {
    let url = format!(
        "http://{}/v2/{repo}/manifests/{digest}",
        registry().internal
    );
    let r = reqwest::Client::new()
        .delete(&url)
        .timeout(Duration::from_secs(20))
        .send()
        .await?;
    if r.status().is_success() || r.status() == reqwest::StatusCode::NOT_FOUND {
        tracing::info!(%repo, %digest, "deleted old image");
        Ok(())
    } else {
        anyhow::bail!(
            "the registry answered {} deleting {repo}@{digest}",
            r.status()
        )
    }
}

/// Rollouts nobody reports on any more: sent to the agent ($1 seconds)
/// ago, or made that long ago and never sent. A deployment whose build is
/// queued or running isn't one: the builders' watcher looks after builds
/// (builders.rs), and its rollout starts when the build is done.
pub(crate) const STALE_ROLLOUTS: &str = "SELECT d.id, d.cluster_id FROM pyo.deployments d
      WHERE d.status NOT IN ('succeeded', 'failed', 'cancelled', 'waiting_database')
        AND NOT EXISTS (SELECT 1 FROM pyo.build_jobs j WHERE j.deployment_id = d.id AND j.status IN ('queued', 'running'))
        AND coalesce(to_timestamp((d.data->>'sentAt')::bigint / 1000.0), d.created_at) < now() - make_interval(secs => $1)";

/// Marks clusters whose agent went quiet as unreachable, and fails rollouts
/// nobody is reporting on any more.
pub async fn sweeper(state: AppState) {
    let started = tokio::time::Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    loop {
        tick.tick().await;
        let Some(r) = crate::bg::as_leader(&state.db, crate::bg::LOCK_SWEEPER, || async {
            let _ = crate::jobs::prune(&state).await;
            // Once a day: teams that keep analytics shorter.
            crate::retention::nightly(&state).await;
            let _ = crate::certs::warn_expiring(&state).await;
            if let Err(e) = crate::alerts::flush(&state.db).await {
                tracing::warn!(error = ?e.message, "sending held alerts failed");
            }
            if let Err(e) = release_waiting(&state).await {
                tracing::warn!(error = ?e.message, "releasing rollouts held for databases failed");
            }
            if let Err(e) = crate::gate::resume(&state).await {
                tracing::warn!(error = ?e.message, "sending held back syncs again failed");
            }
            sweep(&state, started.elapsed() > AGENTS_BACK).await
        })
        .await
        else {
            continue;
        };
        if let Err(e) = r {
            tracing::warn!(error = ?e.message, "sweep failed");
        }
    }
}

/// After Pyo starts, how long agents get to report in before a quiet one
/// counts as unreachable: they couldn't while Pyo was down.
const AGENTS_BACK: Duration = Duration::from_secs(90);

async fn sweep(state: &AppState, mark_unreachable: bool) -> ApiResult<()> {
    // A drained server whose machine was uninstalled (it went offline) is
    // deleted from its cluster, finishing its removal.
    let gone: Vec<(String, String)> = sqlx::query_as(
        "UPDATE pyo.servers SET removal = removal || '{\"state\": \"removing\"}'
          WHERE removal->>'state' = 'drained' AND report->>'status' <> 'ready'
          RETURNING cluster_id, name",
    )
    .fetch_all(&state.db)
    .await?;
    for (cluster_id, node) in gone {
        let mut tx = state.db.begin().await?;
        enqueue(
            &mut tx,
            &cluster_id,
            Command::RemoveServer {
                server: node,
                force: true,
            },
        )
        .await?;
        tx.commit().await?;
        state.wake(&cluster_id).await;
    }
    let lost: Vec<(String, String, String)> = if mark_unreachable {
        sqlx::query_as(
            "UPDATE pyo.clusters SET status = 'unreachable' WHERE status IN ('connected', 'degraded') AND last_seen_at < now() - interval '60 seconds'
             RETURNING id, team_id, name",
        )
        .fetch_all(&state.db)
        .await?
    } else {
        vec![]
    };
    for (id, team_id, name) in lost {
        let mut tx = state.db.begin().await?;
        log_activity(
            &mut tx,
            &team_id,
            "pyo",
            "cluster.unreachable",
            "failure",
            &format!("{name} is unreachable"),
            json!({ "kind": "cluster", "id": id, "label": name }),
            json!({ "clusterId": id }),
        )
        .await?;
        tx.commit().await?;
    }
    // Clusters Add cluster made without a name that never connected: the
    // page opens with one ready, so a visit that goes nowhere leaves it.
    // Gone after a day (a named one stays until it's removed).
    sqlx::query(
        "WITH gone AS (
           DELETE FROM pyo.clusters c
            WHERE c.status = 'pending' AND c.name_from_host AND c.created_at < now() - interval '1 day'
              AND NOT EXISTS (SELECT 1 FROM pyo.services a WHERE a.cluster_id = c.id)
              AND NOT EXISTS (SELECT 1 FROM pyo.builders b WHERE b.cluster_id = c.id)
           RETURNING c.id)
         UPDATE pyo.teams SET default_cluster_id = NULL WHERE default_cluster_id IN (SELECT id FROM gone)",
    )
    .execute(&state.db)
    .await?;
    let stale: Vec<(String, String)> = sqlx::query_as(STALE_ROLLOUTS)
        .bind((ROLLOUT_TIMEOUT_SECS + 120) as f64)
        .fetch_all(&state.db)
        .await?;
    for (id, cluster_id) in stale {
        let p = DeploymentProgress {
            status: "failed".into(),
            failure: Some(pyo_proto::Failure {
                stage: "waiting_ready".into(),
                reason: "AgentTimeout".into(),
                message: "The cluster's agent stopped reporting on this rollout.".into(),
            }),
            ..Default::default()
        };
        apply_progress(state, &cluster_id, &id, p).await?;
    }
    Ok(())
}

/// A builder finished a job: on success the image (pinned by digest) goes to
/// the cluster's agent; on failure the deployment fails with the reason.
pub async fn finish_build(
    state: &AppState,
    job_id: &str,
    builder_id: &str,
    r: BuildResult,
) -> ApiResult<Option<String>> {
    let mut tx = state.db.begin().await?;
    let row: Option<(String, String)> = sqlx::query_as(
        "UPDATE pyo.build_jobs SET status = $3, result = $4, finished_at = now()
          WHERE id = $1 AND builder_id = $2 AND status = 'running' RETURNING deployment_id, team_id",
    )
    .bind(job_id)
    .bind(builder_id)
    .bind(if r.ok { "succeeded" } else { "failed" })
    .bind(serde_json::to_value(&r).map_err(anyhow::Error::from)?)
    .fetch_optional(&mut *tx)
    .await?;
    // Cancelled meanwhile (or not this builder's): nothing to do.
    let Some((deployment_id, _team)) = row else {
        tx.commit().await?;
        return Ok(None);
    };
    // Built (or not): an uploaded folder isn't needed any more.
    crate::source_uploads::drop_for(&mut *tx, &deployment_id).await?;
    // The service's id, not the label in the spec: the builder pushed to
    // pyo/services/<id> (build_job).
    let (cluster_id, service_id, status, mut spec, mut data): (String, String, String, Value, Value) =
        sqlx::query_as("SELECT cluster_id, service_id, status, spec, data FROM pyo.deployments WHERE id = $1 FOR UPDATE").bind(&deployment_id).fetch_one(&mut *tx).await?;
    if is_final(&status) {
        tx.commit().await?;
        return Ok(None);
    }
    match (&r.digest, r.ok) {
        (Some(digest), true) => {
            let owner = crate::splits::image_owner(&mut tx, &service_id).await?;
            let image = format!("{}/pyo/services/{owner}@{digest}", registry().pull);
            // First deploy of a service whose single port is still the wizard's
            // guess: use the port the Dockerfile EXPOSEs instead.
            if let Some(&port) = r.exposed_ports.first() {
                let (current, service_spec): (Option<String>, Value) = sqlx::query_as(
                    "SELECT current_deployment_id, spec FROM pyo.services WHERE id = $1",
                )
                .bind(&service_id)
                .fetch_one(&mut *tx)
                .await?;
                let ports = service_spec["ports"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let guessed = ports.len() == 1
                    && ports[0]["containerPort"] == json!(8080)
                    && !r.exposed_ports.contains(&8080);
                if current.is_none() && guessed {
                    sqlx::query(
                        "UPDATE pyo.services SET spec = jsonb_set(jsonb_set(spec, '{ports,0,containerPort}', to_jsonb($2::int)), '{healthCheck,port}', to_jsonb($2::int)) WHERE id = $1",
                    )
                    .bind(&service_id)
                    .bind(port as i32)
                    .execute(&mut *tx)
                    .await?;
                    spec["ports"][0]["containerPort"] = json!(port);
                    spec["healthCheck"]["port"] = json!(port);
                    sqlx::query("INSERT INTO pyo.deployment_logs (deployment_id, at, level, source, message) VALUES ($1, now(), 'info', 'pyo', $2)")
                        .bind(&deployment_id)
                        .bind(format!("Using port {port} from the Dockerfile's EXPOSE (the service was set to 8080)."))
                        .execute(&mut *tx)
                        .await?;
                }
            }
            // A health check Pyo chose follows what the build found.
            let service_spec: Value =
                sqlx::query_scalar("SELECT spec FROM pyo.services WHERE id = $1")
                    .bind(&service_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if let Some(h) = auto_health_check(&service_spec, r.static_site) {
                sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{healthCheck}', $2) WHERE id = $1")
                    .bind(&service_id)
                    .bind(&h)
                    .execute(&mut *tx)
                    .await?;
                for k in ["type", "path", "port", "command"] {
                    spec["healthCheck"][k] = h[k].clone();
                }
                let how = if r.static_site {
                    "Checking that / answers, as it's a static site."
                } else {
                    "Checking that its port is open, as it's no longer a static site."
                };
                sqlx::query("INSERT INTO pyo.deployment_logs (deployment_id, at, level, source, message) VALUES ($1, now(), 'info', 'pyo', $2)")
                    .bind(&deployment_id)
                    .bind(how)
                    .execute(&mut *tx)
                    .await?;
            }
            spec["image"] = json!(image);
            // A static build whose folder is uploaded: served as files by
            // the cluster's pyo-static, which runs from now on.
            spec["site"] = match &r.site {
                Some(_) => {
                    json!(crate::sites::site_for(&mut tx, &service_spec, &deployment_id).await?)
                }
                None => Value::Null,
            };
            if !spec["site"].is_null() {
                sqlx::query("INSERT INTO pyo.deployment_logs (deployment_id, at, level, source, message) VALUES ($1, now(), 'info', 'pyo', $2)")
                    .bind(&deployment_id)
                    .bind("Serving the build's output as static files.")
                    .execute(&mut *tx)
                    .await?;
            }
            // An uploaded folder has no commit: its label stays the archive's.
            if !r.commit.is_empty() {
                data["revision"] = json!(r.commit);
                data["revisionLabel"] = json!(r.commit.chars().take(7).collect::<String>());
                data["source"]["commit"] = json!(r.commit);
            }
            // "Dockerfile" or "Containerfile", or the framework Railpack detected.
            if let Some(how) = &r.detected {
                data["source"]["builder"] =
                    json!(if matches!(how.as_str(), "Dockerfile" | "Containerfile") {
                        "dockerfile"
                    } else {
                        "railpack"
                    });
                data["source"]["buildpackLanguage"] = json!(how);
            }
            sqlx::query("UPDATE pyo.deployments SET spec = $2, data = $3 WHERE id = $1")
                .bind(&deployment_id)
                .bind(&spec)
                .bind(&data)
                .execute(&mut *tx)
                .await?;
            // A cluster whose install can't start pyo-static yet: the
            // deploy fails now, not after waiting for it.
            if !spec["site"].is_null()
                && crate::bundles::static_blocked(&mut tx, &cluster_id).await?
            {
                tx.commit().await?;
                apply_progress(state, &cluster_id, &deployment_id, outdated_failure()).await?;
                return Ok(None);
            }
            // pyo-static on the cluster before the deploy that needs it (the
            // agent runs its commands in order).
            if !spec["site"].is_null() {
                crate::sites::sync(&mut tx, &cluster_id).await?;
            }
            crate::vault::get().open_env(&mut spec).await?;
            let deploy: DeploySpec = serde_json::from_value(spec).map_err(anyhow::Error::from)?;
            // It runs a container, which can't list a port twice (`create`).
            if deploy.site.is_none()
                && let Err(e) = check_ports_once(&deploy.ports)
            {
                tx.commit().await?;
                let p = not_sent("PortRepeated", e.message);
                apply_progress(state, &cluster_id, &deployment_id, p).await?;
                return Ok(None);
            }
            // Nor take a port the servers need, static or not.
            if let Err(e) = check_server_ports(&deploy.ports) {
                tx.commit().await?;
                let p = not_sent("PortTaken", e.message);
                apply_progress(state, &cluster_id, &deployment_id, p).await?;
                return Ok(None);
            }
            send_or_hold(
                &mut tx,
                &cluster_id,
                &service_id,
                data["prevServiceStatus"].as_str().unwrap_or(""),
                deploy,
            )
            .await?;
            tx.commit().await?;
            Ok(Some(cluster_id))
        }
        _ => {
            tx.commit().await?;
            let message = r.message.unwrap_or_else(|| "The build failed.".into());
            let p = DeploymentProgress {
                status: "failed".into(),
                failure: Some(pyo_proto::Failure {
                    stage: "building".into(),
                    reason: "BuildFailed".into(),
                    message: message.clone(),
                }),
                logs: vec![pyo_proto::LogLine {
                    at: now_ms(),
                    level: "error".into(),
                    source: "builder".into(),
                    message,
                }],
                ..Default::default()
            };
            apply_progress(state, &cluster_id, &deployment_id, p).await?;
            Ok(None)
        }
    }
}

/// The health check for a service whose check Pyo picks (`auto`), once a
/// build shows what it is. A static site's web server answers `/` (2xx and
/// 3xx count as ready), and one that stops being static gets a check that
/// its port is open. None: it stays as it is, always so for a check the
/// user chose.
pub fn auto_health_check(service: &Value, static_site: bool) -> Option<Value> {
    let h = &service["healthCheck"];
    let auto = h["auto"].as_str()?;
    // The port the service's PORT variable says (build_spec).
    let port = service["ports"][0]["containerPort"]
        .as_i64()
        .or_else(|| h["port"].as_i64())
        .unwrap_or(8080);
    let (kind, path, auto) = match (static_site, auto) {
        (true, _) => ("http", "/", "static"),
        (false, "static") => ("tcp", "", "default"),
        _ => return None,
    };
    let mut new = h.clone();
    new["type"] = json!(kind);
    new["path"] = json!(path);
    new["port"] = json!(port);
    new["command"] = json!("");
    new["auto"] = json!(auto);
    (new != *h).then_some(new)
}

#[cfg(test)]
mod deployment_page_tests {
    use super::deployment_page;

    #[test]
    fn deployment_pages_sit_in_the_service() {
        assert_eq!(
            deployment_page(Some("shop"), Some("web"), "dpl_1"),
            "/shop/web/deployments/dpl_1"
        );
        assert_eq!(deployment_page(None, None, "dpl_1"), "/deployments/dpl_1");
        assert_eq!(deployment_page(Some("shop"), None, "dpl_1"), "/deployments/dpl_1");
    }
}

#[cfg(test)]
mod auto_health_tests {
    use super::auto_health_check;
    use serde_json::{Value, json};

    fn service(h: Value) -> Value {
        json!({ "ports": [{ "name": "http", "containerPort": 8080, "protocol": "HTTP" }], "healthCheck": h })
    }

    #[test]
    fn a_static_site_gets_a_check_of_its_root() {
        let s = service(
            json!({ "type": "http", "path": "/healthz", "port": 8080, "command": "", "initialDelaySeconds": 10, "periodSeconds": 10, "auto": "default" }),
        );
        let h = auto_health_check(&s, true).unwrap();
        assert_eq!(
            h,
            json!({ "type": "http", "path": "/", "port": 8080, "command": "", "initialDelaySeconds": 10, "periodSeconds": 10, "auto": "static" })
        );
        // Already so: nothing to change.
        assert_eq!(auto_health_check(&service(h), true), None);
        // The import's TCP check too.
        let tcp = service(json!({ "type": "tcp", "path": "", "port": 8080, "auto": "default" }));
        assert_eq!(auto_health_check(&tcp, true).unwrap()["path"], "/");
    }

    #[test]
    fn other_services_keep_the_default() {
        let s =
            service(json!({ "type": "http", "path": "/healthz", "port": 8080, "auto": "default" }));
        assert_eq!(auto_health_check(&s, false), None);
        let tcp = service(json!({ "type": "tcp", "path": "", "port": 8080, "auto": "default" }));
        assert_eq!(auto_health_check(&tcp, false), None);
    }

    #[test]
    fn no_longer_static_goes_back_to_an_open_port() {
        let s = service(json!({ "type": "http", "path": "/", "port": 8080, "auto": "static" }));
        let h = auto_health_check(&s, false).unwrap();
        assert_eq!((&h["type"], &h["auto"]), (&json!("tcp"), &json!("default")));
    }

    #[test]
    fn a_check_the_user_chose_is_kept() {
        for h in [
            json!({ "type": "http", "path": "/healthz", "port": 8080 }),
            json!({ "type": "none", "path": "", "port": 0 }),
            json!({ "type": "tcp", "path": "", "port": 8080 }),
        ] {
            assert_eq!(auto_health_check(&service(h.clone()), true), None, "{h}");
            assert_eq!(auto_health_check(&service(h.clone()), false), None, "{h}");
        }
        // A service without one at all.
        assert_eq!(auto_health_check(&json!({}), true), None);
    }

    #[test]
    fn uses_the_services_port() {
        let s = json!({ "ports": [{ "containerPort": 3000 }], "healthCheck": { "type": "tcp", "port": 8080, "auto": "default" } });
        assert_eq!(auto_health_check(&s, true).unwrap()["port"], 3000);
    }
}

#[cfg(test)]
mod outdated_tests {
    use super::{outdated_failure, shown_failure};

    fn failure(message: &str) -> pyo_proto::Failure {
        pyo_proto::Failure {
            stage: "applying".into(),
            reason: "ApplyFailed".into(),
            message: message.into(),
        }
    }

    /// A tailnet route a v0.2 install refused, after Pyo's update.
    const REFUSED: &str = "HTTPRoute web-tn: admission webhook \"validation.policy\" denied the request: ValidatingAdmissionPolicy 'pyo-agent' with binding 'pyo-agent' denied request";

    #[test]
    fn a_refusal_by_an_outdated_install_asks_for_the_connect_command() {
        let mut f = failure(REFUSED);
        shown_failure(&mut f, "outdated");
        assert_eq!(f.reason, "AgentOutdated");
        assert!(f.message.contains("Refresh this cluster"));
        // A current install refused something else: as the agent said.
        let mut f = failure(REFUSED);
        shown_failure(&mut f, "current");
        assert_eq!(f.message, REFUSED);
        // Not a refusal: as the agent said.
        let mut f = failure("ImagePullBackOff");
        shown_failure(&mut f, "outdated");
        assert_eq!(f.reason, "ApplyFailed");
    }

    #[test]
    fn a_blocked_static_deploy_fails_with_the_same_words() {
        let p = outdated_failure();
        assert_eq!(p.status, "failed");
        let f = p.failure.unwrap();
        assert_eq!(f.message, crate::install::outdated_deploy());
        assert_eq!(p.logs[0].message, f.message);
    }
}

#[cfg(test)]
mod build_job_tests {
    use serde_json::json;

    #[test]
    fn build_arguments_go_to_the_builder() {
        let source = json!({
            "type": "git", "repoUrl": "https://github.com/acme/site", "branch": "main",
            "buildArgs": [{ "key": "RAILPACK_SPA_OUTPUT_DIR", "value": "build" }, { "key": "", "value": "dropped" }],
        });
        let job = super::build_job("bld_1", "dpl_1", "svc_1", &source, true, None);
        assert_eq!(job.build_args.len(), 1);
        assert_eq!(
            (
                job.build_args[0].key.as_str(),
                job.build_args[0].value.as_str()
            ),
            ("RAILPACK_SPA_OUTPUT_DIR", "build")
        );
        assert!(job.source_upload.is_none());
    }

    #[test]
    fn an_upload_builds_with_the_services_settings_and_clones_nothing() {
        let git = json!({
            "type": "git", "repoUrl": "https://github.com/acme/site", "branch": "main", "installationId": 7,
            "dockerfilePath": "docker/Dockerfile", "buildContext": "web",
            "buildArgs": [{ "key": "A", "value": "1" }],
        });
        let claimed = crate::source_uploads::Claimed {
            job: pyo_proto::SourceUpload {
                id: "src_1".into(),
                size: 10,
                sha256: "ab".repeat(32),
            },
            files: 3,
            folder: "site".into(),
            machine: "laptop".into(),
        };
        let source = super::upload_source(&git, &claimed);
        assert_eq!(source["type"], "upload");
        assert_eq!(source["machine"], "laptop");
        assert_eq!(source["fromGit"], true);
        assert!(source["repoUrl"].is_null());
        let job = super::build_job(
            "bld_1",
            "dpl_1",
            "svc_1",
            &source,
            false,
            Some(claimed.job.clone()),
        );
        assert_eq!(job.repo_url, "");
        assert_eq!(job.github_installation_id, None);
        assert_eq!(
            (job.dockerfile_path.as_str(), job.build_context.as_str()),
            ("docker/Dockerfile", "web")
        );
        assert_eq!(job.build_args.len(), 1);
        assert_eq!(
            job.source_upload.as_ref().map(|u| u.id.as_str()),
            Some("src_1")
        );
        assert!(
            super::image_ref(&json!({ "type": "upload" }))
                .unwrap()
                .is_empty()
        );
        assert!(super::image_ref(&json!({ "type": "upload", "buildContext": "../x" })).is_err());
    }
}

#[cfg(test)]
mod retention_tests {
    use super::{built_image, retention};
    use std::collections::HashSet;

    const PULL: &str = "127.0.0.1:5005";

    fn img(service: &str, d: char) -> String {
        format!(
            "{PULL}/pyo/services/{service}@sha256:{}",
            d.to_string().repeat(64)
        )
    }
    fn key(service: &str, d: char) -> (String, String) {
        built_image(PULL, &img(service, d)).unwrap()
    }
    fn row(id: &str, image: String, skip: bool) -> (String, String, bool) {
        (id.into(), image, skip)
    }

    #[test]
    fn reads_built_images_only() {
        assert_eq!(
            key("svc_x", 'a'),
            (
                "pyo/services/svc_x".into(),
                format!("sha256:{}", "a".repeat(64))
            )
        );
        assert_eq!(built_image(PULL, "docker.io/library/nginx:1.27"), None);
        assert_eq!(built_image(PULL, &format!("{PULL}/acme/shop/web:v1")), None);
        assert_eq!(
            built_image(PULL, &format!("{PULL}/pyo/services/svc_x:abc")),
            None
        );
        assert_eq!(
            built_image(
                PULL,
                &format!("{PULL}2/pyo/services/svc_x@sha256:{}", "a".repeat(64))
            ),
            None
        );
    }

    #[test]
    fn keeps_the_newest_and_deletes_older() {
        let rows = vec![
            row("d4", img("svc_x", '4'), false),
            row("d3", img("svc_x", '3'), false),
            row("d2", img("svc_x", '2'), false),
            row("d1", img("svc_x", '1'), false),
        ];
        let (expired, delete) = retention(&rows, 2, PULL, &HashSet::new());
        assert_eq!(expired, vec!["d2", "d1"]);
        assert_eq!(delete, vec![key("svc_x", '2'), key("svc_x", '1')]);
    }

    #[test]
    fn never_deletes_the_live_image() {
        // Rolled back to d1: it's live though it's the oldest.
        let rows = vec![
            row("d3", img("svc_x", '3'), false),
            row("d2", img("svc_x", '2'), false),
            row("d1", img("svc_x", '1'), true),
        ];
        let (expired, delete) = retention(&rows, 1, PULL, &HashSet::new());
        assert_eq!(expired, vec!["d2"]);
        assert_eq!(delete, vec![key("svc_x", '2')]);
    }

    #[test]
    fn keeps_a_digest_a_kept_deployment_shares() {
        // A redeploy and a rollback reuse an older deployment's image.
        let rows = vec![
            row("d3", img("svc_x", 'a'), false),
            row("d2", img("svc_x", 'b'), false),
            row("d1", img("svc_x", 'a'), false),
        ];
        let (expired, delete) = retention(&rows, 1, PULL, &HashSet::new());
        assert_eq!(
            expired,
            vec!["d2"],
            "d1 runs what d3 runs: it can still be rolled back to"
        );
        assert_eq!(delete, vec![key("svc_x", 'b')]);
    }

    #[test]
    fn keeps_what_the_live_one_shares() {
        let rows = vec![
            row("d3", img("svc_x", 'c'), false),
            row("d2", img("svc_x", 'a'), true),
            row("d1", img("svc_x", 'a'), false),
        ];
        let (expired, delete) = retention(&rows, 1, PULL, &HashSet::new());
        assert!(expired.is_empty() && delete.is_empty());
    }

    #[test]
    fn keeps_what_another_service_uses() {
        let rows = vec![
            row("d2", img("svc_x", '2'), false),
            row("d1", img("svc_x", '1'), false),
        ];
        let elsewhere: HashSet<_> = [key("svc_x", '1')].into();
        let (expired, delete) = retention(&rows, 1, PULL, &elsewhere);
        assert!(expired.is_empty() && delete.is_empty());
    }

    #[test]
    fn deletes_a_shared_digest_once() {
        // The same bytes deployed three times.
        let d = 'e';
        let rows = vec![
            row("d4", img("svc_x", 'f'), false),
            row("d3", img("svc_x", d), false),
            row("d2", img("svc_x", d), false),
            row("d1", img("svc_x", d), false),
        ];
        let (expired, delete) = retention(&rows, 1, PULL, &HashSet::new());
        assert_eq!(expired, vec!["d3", "d2", "d1"]);
        assert_eq!(delete, vec![key("svc_x", d)]);
    }

    #[test]
    fn leaves_images_pyo_did_not_build_and_expired_ones() {
        let rows = vec![
            row("d4", img("svc_x", '4'), false),
            row("d3", "docker.io/library/nginx:1.27".into(), false),
            row(
                "d2",
                format!("{PULL}/acme/shop/web@sha256:{}", "2".repeat(64)),
                false,
            ),
            row("d1", img("svc_x", '1'), true),
        ];
        let (expired, delete) = retention(&rows, 1, PULL, &HashSet::new());
        assert!(expired.is_empty() && delete.is_empty());
    }

    #[test]
    fn keeps_at_least_everything_when_there_are_few() {
        let rows = vec![row("d1", img("svc_x", '1'), false)];
        assert_eq!(
            retention(&rows, 20, PULL, &HashSet::new()),
            (vec![], vec![])
        );
    }
}

#[cfg(test)]
mod registry_name_tests {
    use super::pyo_registry_image;

    #[test]
    fn every_name_of_pyo_registry_is_its_pull_name() {
        let p = |i: &str| pyo_registry_image(i);
        let ok = |rest: &str| Some(Ok(format!("127.0.0.1:5005/{rest}")));
        assert_eq!(p("127.0.0.1:5005/acme/shop/web:1"), ok("acme/shop/web:1"));
        assert_eq!(
            p("localhost:5005/acme/shop/web:1"),
            ok("acme/shop/web:1"),
            "localhost is the same registry"
        );
        assert_eq!(
            p("LOCALHOST:5005/pyo/services/svc_x@sha256:aa"),
            ok("pyo/services/svc_x@sha256:aa")
        );
        assert_eq!(
            p("127.0.0.2:5005/a/b/c"),
            ok("a/b/c"),
            "the whole loopback range"
        );
        assert_eq!(p("[::1]:5005/a/b/c"), ok("a/b/c"));
        assert_eq!(p("0.0.0.0:5005/a/b/c"), ok("a/b/c"));
        assert_eq!(p("[::ffff:127.0.0.1]:5005/a/b/c"), ok("a/b/c"));
        assert_eq!(
            p("pyo-registry.pyo-system.svc.cluster.local:5000/a/b/c"),
            ok("a/b/c")
        );
        assert_eq!(
            p("pyo-registry-door.pyo-system.svc.cluster.local:5006/a/b/c"),
            ok("a/b/c")
        );
        assert_eq!(p("pyo-registry.pyo-system:5000/a/b/c"), ok("a/b/c"));
        assert!(
            matches!(p("localhost:8000/x"), Some(Err(_))),
            "another port on this machine"
        );
        assert!(matches!(p("127.0.0.1:2375/x"), Some(Err(_))));
        assert_eq!(p("docker.io/library/nginx:1"), None);
        assert_eq!(p("ghcr.io/acme/web:1"), None);
        assert_eq!(p("library/nginx"), None);
        assert_eq!(p("nginx:1.27"), None);
        assert_eq!(p("registry.example.com:5005/x"), None);
    }
}

#[cfg(test)]
mod reference_tests {
    use super::{check_reference, image_ref, reference_label};
    use serde_json::json;

    const D: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn tags_and_digests_are_taken() {
        for r in ["web", "v1.2.3", "latest", "_x", "1.27-alpine", "a".repeat(128).as_str(), D] {
            assert!(check_reference(r).is_ok(), "{r}");
        }
        // They name the service's own repository.
        let source = |r: &str| json!({ "type": "image", "image": "registry.example.com/app", "reference": r });
        assert_eq!(image_ref(&source("v1.2.3")).unwrap(), "registry.example.com/app:v1.2.3");
        assert_eq!(image_ref(&source(D)).unwrap(), format!("registry.example.com/app@{D}"));
    }

    #[test]
    fn anything_else_is_refused() {
        for r in [
            "",
            ".hidden",
            "-x",
            "v1 2",
            "v1+build",
            "ü",
            "a".repeat(129).as_str(),
            "sha256:abc",
            "sha256:0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
            "sha512:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(check_reference(r).is_err(), "{r}");
        }
    }

    #[test]
    fn a_reference_cant_name_another_repository() {
        for r in [
            "registry.example.com/other:v1",
            "other:v1",
            "../other",
            &format!("other@{D}"),
            "registry.example.com:5000/app",
        ] {
            let e = check_reference(r).unwrap_err();
            assert!(e.message.contains("can't change the service's image repository"), "{r}: {}", e.message);
        }
    }

    #[test]
    fn a_saved_reference_is_held_to_the_same() {
        use super::check_saved_reference;
        for r in ["v1.2.3", "latest", D] {
            assert!(check_saved_reference(r).is_ok(), "{r}");
        }
        assert!(check_saved_reference("v1 2").unwrap_err().message.starts_with("A tag is"));
        assert!(check_saved_reference("sha256:abc").unwrap_err().message.starts_with("A digest is"));
        assert_eq!(
            check_saved_reference("ghcr.io/acme/web:v1").unwrap_err().message,
            "The tag takes only a tag or a digest. Put the registry and repository in the image."
        );
    }

    #[test]
    fn logs_name_it_in_full() {
        assert_eq!(reference_label("v1.2.3"), "tag v1.2.3");
        assert_eq!(reference_label(D), format!("digest {D}"));
    }
}

#[cfg(test)]
mod tag_tests {
    use super::{TagAt, tag_at};
    use pyo_proto::TagLookup;

    fn agent(registry: &str, repository: &str, tag: &str) -> Option<TagAt> {
        Some(TagAt::Agent(TagLookup { registry: registry.into(), repository: repository.into(), tag: tag.into() }))
    }

    #[test]
    fn tags_are_looked_up_where_servers_pull_them() {
        assert_eq!(tag_at("ghcr.io/acme/web:go", false), agent("https://ghcr.io", "acme/web", "go"));
        assert_eq!(tag_at("nginx:1.27", false), agent("https://registry-1.docker.io", "library/nginx", "1.27"));
        assert_eq!(tag_at("acme/api", false), agent("https://registry-1.docker.io", "acme/api", "latest"));
        assert_eq!(
            tag_at("registry.example.com:5000/team/web:v1", false),
            agent("https://registry.example.com:5000", "team/web", "v1")
        );
        // Pyo's registry: here, or by the agent when it's the cluster's own.
        assert_eq!(
            tag_at("127.0.0.1:5005/acme/shop/web:v2", false),
            Some(TagAt::Here { repository: "acme/shop/web".into(), tag: "v2".into() })
        );
        assert_eq!(
            tag_at("127.0.0.1:5005/acme/shop/web:v2", true),
            agent("http://pyo-registry.pyo-system.svc.cluster.local:5000", "acme/shop/web", "v2")
        );
    }

    #[test]
    fn digests_arent() {
        let d = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(tag_at(&format!("ghcr.io/acme/web@{d}"), false), None);
        assert_eq!(tag_at(&format!("ghcr.io/acme/web:go@{d}"), false), None);
        assert_eq!(tag_at("", false), None);
    }
}

#[cfg(test)]
mod pin_tests {
    use super::pinned;

    #[test]
    fn pins_tags_to_what_ran() {
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(
            pinned("nginx:1.27-alpine", &format!("docker.io/library/nginx@{d}")),
            Some(format!("nginx@{d}"))
        );
        assert_eq!(
            pinned("ghcr.io/acme/web", &format!("ghcr.io/acme/web@{d}")),
            Some(format!("ghcr.io/acme/web@{d}"))
        );
        assert_eq!(
            pinned("localhost:5000/x:v2", &format!("localhost:5000/x@{d}")),
            Some(format!("localhost:5000/x@{d}"))
        );
        assert_eq!(
            pinned(
                &format!("nginx@{d}"),
                &format!("docker.io/library/nginx@{d}")
            ),
            None
        );
        assert_eq!(pinned("nginx:1", "sha256:short"), None);
    }
}

/// The addresses a hostname resolves to; empty when it doesn't (yet).
pub async fn resolve(host: &str) -> Vec<String> {
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host(format!("{host}:80")),
    )
    .await
    .ok()
    .and_then(|r| r.ok())
    .map(|a| a.map(|x| x.ip().to_string()).collect())
    .unwrap_or_default()
}

/// Why a domain that doesn't go through a tunnel isn't live yet.
pub fn not_resolving(host: &str) -> String {
    format!("{host} doesn't resolve yet. Point its DNS at the cluster's servers.")
}

/// Record a domain's DNS check: active once it resolves, else still waiting.
pub async fn set_domain_dns(
    db: &sqlx::PgPool,
    service_id: &str,
    domain_id: &str,
    resolves: bool,
    host: &str,
) -> ApiResult<()> {
    let (status, error) = if resolves {
        ("active", None)
    } else {
        ("pending_dns", Some(not_resolving(host)))
    };
    sqlx::query(
        "UPDATE pyo.services SET spec = jsonb_set(spec, '{domains}', (
           SELECT coalesce(jsonb_agg(CASE WHEN d->>'id' = $2
                    THEN (d - 'error') || jsonb_strip_nulls(jsonb_build_object('status', $3::text, 'error', $4::text, 'dnsCheckedAt', pyo.ms(now())))
                    ELSE d END), '[]')
             FROM jsonb_array_elements(CASE WHEN jsonb_typeof(spec->'domains') = 'array' THEN spec->'domains' ELSE '[]' END) d)) WHERE id = $1",
    )
    .bind(service_id)
    .bind(domain_id)
    .bind(status)
    .bind(&error)
    .execute(db)
    .await?;
    Ok(())
}

/// Checks the DNS of domains still waiting for it, so nobody has to press a
/// button: every 30 seconds for an hour after a domain is added, then every
/// 5 minutes for a day, then every 30 minutes.
/// Not tailnet domains: Pyo can't look those up (only devices on the
/// tailnet can), so they follow the cluster's tailnet (tailscale.rs).
pub async fn dns_watcher(state: AppState) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    loop {
        tick.tick().await;
        if let Some(Err(e)) = crate::bg::as_leader(&state.db, crate::bg::LOCK_DNS, || async {
            check_pending_dns(&state).await?;
            // Cloudflare records waiting for their certificate to be proxied.
            crate::cloudflare::proxy_ready(&state).await
        })
        .await
        {
            tracing::warn!(error = ?e.message, "DNS check failed");
        }
    }
}

pub(crate) async fn check_pending_dns(state: &AppState) -> ApiResult<()> {
    let due: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT a.id, a.team_id, d->>'id', d->>'hostname'
           FROM pyo.services a, jsonb_array_elements(CASE WHEN jsonb_typeof(a.spec->'domains') = 'array' THEN a.spec->'domains' ELSE '[]' END) d
          WHERE NOT a.deleting AND d->>'status' IN ('pending_dns', 'verifying')
            AND lower(d->>'hostname') NOT LIKE '%.ts.net'
            -- Through the Cloudflare Tunnel: its address is Cloudflare's,
            -- and the tunnel loop says when it's ready.
            AND coalesce(d->>'tunnel', '') = ''
            AND pyo.ms(now()) - coalesce((d->>'dnsCheckedAt')::bigint, 0) >=
                CASE WHEN pyo.ms(now()) - coalesce((d->>'createdAt')::bigint, 0) < 3600000 THEN 30000
                     WHEN pyo.ms(now()) - coalesce((d->>'createdAt')::bigint, 0) < 86400000 THEN 300000
                     ELSE 1800000 END
          LIMIT 200",
    )
    .fetch_all(&state.db)
    .await?;
    for (service_id, team_id, domain_id, host) in due {
        let resolves = !resolve(&host).await.is_empty();
        set_domain_dns(&state.db, &service_id, &domain_id, resolves, &host).await?;
        if resolves {
            let mut tx = state.db.begin().await?;
            crate::ops::log_activity(
                &mut tx,
                &team_id,
                "Pyo",
                "domain.verified",
                "success",
                &format!("{host} points to the cluster now"),
                json!({ "kind": "service", "id": service_id, "label": host }),
                json!({ "serviceId": service_id }),
            )
            .await?;
            tx.commit().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod stuck_tests {
    use super::*;

    #[test]
    fn a_database_that_cant_start_fails_the_rollout_early() {
        let no_room = json!({
            "phase": "Creating", "reason": "Unschedulable", "message": "Not enough memory on any server",
            "members": [{ "name": "ghost-db-0", "role": "primary", "ready": false, "node": "" }],
        });
        let waiting = vec![("ghost-db".to_owned(), no_room)];
        // First seen: noted, not failed yet.
        let (since, failed) = stuck(&waiting, &json!({}), 1_000);
        assert_eq!(since, json!({ "ghost-db": 1_000 }));
        assert_eq!(failed, None);
        // Still so after the grace: failed, with the reason.
        let (_, failed) = stuck(&waiting, &since, 1_000 + DATABASE_STUCK_SECS * 1000 + 1);
        assert_eq!(
            failed.as_deref(),
            Some("Database ghost-db can't start: not enough memory on any server.")
        );
        // Once it has a server, it starts over.
        let started = vec![(
            "ghost-db".to_owned(),
            json!({ "phase": "Creating", "members": [{ "name": "ghost-db-0", "ready": false, "node": "a" }] }),
        )];
        assert_eq!(stuck(&started, &since, 10_000_000), (json!({}), None));
    }

    #[test]
    fn a_database_whose_setup_failed_fails_the_rollout_at_once() {
        let failed_setup = json!({
            "phase": "Failed", "reason": "SetupFailed",
            "message": "Setup failed: Postgres couldn't set up its first instance. Retry setup to start over.",
        });
        let waiting = vec![("main".to_owned(), failed_setup)];
        let (since, failed) = stuck(&waiting, &json!({}), 1_000);
        assert_eq!(since, json!({ "main": 1_000 }));
        assert_eq!(failed, None);
        // The next pass, without a grace.
        assert_eq!(
            stuck(&waiting, &since, 1_001).1.as_deref(),
            Some("Database main can't start: its setup failed. Use Retry setup on its page.")
        );
    }

    #[test]
    fn older_controllers_fall_back_to_an_instance_without_a_server() {
        // No reason: an instance without a server, for longer.
        let old = json!({ "phase": "Creating", "message": "0 of 1 instances ready", "members": [{ "name": "ghost-db-0", "ready": false, "node": "" }] });
        let waiting = vec![("ghost-db".to_owned(), old)];
        let before = json!({ "ghost-db": 0 });
        assert_eq!(
            stuck(&waiting, &before, DATABASE_STUCK_SECS * 1000 + 1).1,
            None
        );
        assert_eq!(
            stuck(&waiting, &before, DATABASE_NO_SERVER_SECS * 1000 + 1)
                .1
                .as_deref(),
            Some("Database ghost-db can't start: no server has room for it.")
        );
        // Nothing to go by (no instances yet, or no status): the 15 minutes.
        for status in [json!({ "phase": "Creating", "members": [] }), json!({})] {
            let waiting = vec![("ghost-db".to_owned(), status)];
            assert_eq!(stuck(&waiting, &before, 10_000_000), (json!({}), None));
        }
    }
}

#[cfg(test)]
mod tls_tests {
    use super::tls_issuer;

    #[test]
    fn picks_issuers() {
        assert_eq!(tls_issuer("auto", "shop.example.com"), "letsencrypt");
        assert_eq!(tls_issuer("", "app.203-0-113-10.nip.io"), "letsencrypt");
        assert_eq!(tls_issuer("auto", "app.100-95-104-0.nip.io"), "selfsigned");
        assert_eq!(tls_issuer("auto", "app.192-168-1-48.nip.io"), "selfsigned");
        // Free domains in the dotted form.
        assert_eq!(
            tls_issuer("auto", "app.203.0.113.31.nip.io"),
            "letsencrypt"
        );
        assert_eq!(tls_issuer("auto", "app.100.64.0.2.nip.io"), "selfsigned");
        assert_eq!(tls_issuer("auto", "app.10.3.8.13.nip.io"), "selfsigned");
        assert_eq!(tls_issuer("auto", "app.169.254.1.1.sslip.io"), "selfsigned");
        assert_eq!(tls_issuer("auto", "hello.home.localhost"), "selfsigned");
        assert_eq!(tls_issuer("off", "shop.example.com"), "");
        assert_eq!(tls_issuer("selfsigned", "shop.example.com"), "selfsigned");
        assert_eq!(tls_issuer("custom", "hello.home.localhost"), "custom");
    }
}
