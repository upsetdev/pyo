//! What Pyo puts outside its projects, from one place, so the admission
//! policy (rbac.rs) can hold the agent to exactly this content.
//!
//! - The HelmCharts of cert-manager and Envoy Gateway (the gateway):
//!   in the install manifest, applied by whoever connects the cluster, never
//!   by the agent (k3s's helm controller installs charts with full rights).
//!   Envoy Gateway's CRDs (and the Gateway API's, where the cluster has
//!   none) are applied by connect.sh too ([`ENVOY_GATEWAY_VALUES`]).
//! - The proxy's settings (EnvoyProxy), its GatewayClass, the shared HTTP
//!   Gateway, the client traffic policies, the issuers and the GPU
//!   RuntimeClass: written by the agent once their APIs exist, pinned to this
//!   content.
//!
//! The gateway: Envoy Gateway's controller runs in `pyo-gateway` and
//! may only read that namespace (its Secrets included: certificates live
//! there); the Envoy proxies that face the internet run there too, as a
//! DaemonSet on every server but build-only ones ([`gateway_affinity`]),
//! with no cluster credentials (`automountServiceAccountToken: false`): they
//! get their configuration and certificates from the controller. Whether
//! they're published on the servers' addresses is the cluster's public
//! traffic setting ([`envoy_proxy`]).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// cert-manager release (Helm chart from charts.jetstack.io).
pub const CERT_MANAGER_VERSION: &str = "v1.21.2";

/// Envoy Gateway release (Helm chart [`ENVOY_GATEWAY_CHART`]).
/// v1.9.4: the newest patch of 1.9, with Envoy 1.39.6.
pub const ENVOY_GATEWAY_VERSION: &str = "v1.9.4";

/// Envoy Gateway's chart, its controller's image (also its certificate job
/// and the proxies' shutdown manager) and Envoy's, for
/// [`ENVOY_GATEWAY_VERSION`]: envoyproxy's on Docker Hub, pinned by digest
/// (deploy/mirrors.txt). The controller's is in
/// [`ENVOY_GATEWAY_VALUES`] too. The proxies' settings set Envoy's and the
/// shutdown manager's ([`envoy_proxy`]). A chart is pulled by tag: Helm
/// takes no digest.
pub const ENVOY_GATEWAY_CHART: &str = "oci://docker.io/envoyproxy/gateway-helm";
pub const ENVOY_GATEWAY_IMAGE: &str = "docker.io/envoyproxy/gateway:v1.9.4@sha256:defcc385af0998a5e879d56c2760825cd6f107b2ddd62002166c3731f8173164";
pub const ENVOY_IMAGE: &str = "docker.io/envoyproxy/envoy:distroless-v1.39.6@sha256:1cac8b3a2f72d5a0918f54d7b49e68aae0b0ba325c2d50c8a9a3fff7a4d1f994";

/// The agent's relay for Vector's server figures (pyo-agent's relay.rs), on
/// its pod's address. platform.yaml's pyo-agent policy lets Vector in here.
pub const AGENT_RELAY_PORT: u16 = 8089;

/// The gateway's namespace: its controller, its proxies, the Gateways,
/// routes and certificates.
pub const GATEWAY_NS: &str = "pyo-gateway";

/// The shared Gateway: one HTTP listener on :80 for every domain (redirects,
/// plain HTTP and Let's Encrypt's challenges).
pub const HTTP_GATEWAY: &str = "pyo";

/// Label on Pyo's Gateways: "http" (the shared one) or "https" (a service's).
pub const GATEWAY_LABEL: &str = "pyo.dev/gateway";

/// Prefix of certificate Secrets in `pyo-gateway`.
pub const TLS_SECRET_PREFIX: &str = "pyo-tls-";

/// The access log the proxies write (JSON on stdout), field by field: what
/// analytics reads (pyo-api's observability.rs maps it).
pub const ACCESS_LOG_FIELDS: [(&str, &str); 20] = [
    ("start_time", "%START_TIME%"),
    ("host", "%REQ(:AUTHORITY)%"),
    ("method", "%REQ(:METHOD)%"),
    ("path", "%REQ(X-ENVOY-ORIGINAL-PATH?:PATH)%"),
    ("status", "%RESPONSE_CODE%"),
    ("duration_ms", "%DURATION%"),
    ("bytes", "%BYTES_SENT%"),
    // The TCP peer; the visitor is worked out from it and the headers.
    ("peer", "%DOWNSTREAM_DIRECT_REMOTE_ADDRESS_WITHOUT_PORT%"),
    ("x_forwarded_for", "%REQ(X-FORWARDED-FOR)%"),
    ("x_real_ip", "%REQ(X-REAL-IP)%"),
    ("user_agent", "%REQ(USER-AGENT)%"),
    ("referer", "%REQ(REFERER)%"),
    // The visitor as the proxy sees them: the PROXY protocol header's
    // address when one came, else the TCP peer. X-Forwarded-For never
    // counts ([`client_policy_spec`]).
    ("remote", "%DOWNSTREAM_REMOTE_ADDRESS_WITHOUT_PORT%"),
    // TCP and UDP ports (connections): where they came in, what they sent,
    // which route took them (`tcproute/pyo-gateway/<route>/rule/0`), and
    // how they ended.
    ("local_port", "%DOWNSTREAM_LOCAL_PORT%"),
    ("bytes_in", "%BYTES_RECEIVED%"),
    ("upstream", "%UPSTREAM_CLUSTER%"),
    ("upstream_host", "%UPSTREAM_HOST%"),
    ("flags", "%RESPONSE_FLAGS%"),
    ("termination", "%CONNECTION_TERMINATION_DETAILS%"),
    // Why the proxy answered itself: a firewall rule
    // (`rbac_access_denied_matched_policy[<rule>]`) or the rate limit.
    ("details", "%RESPONSE_CODE_DETAILS%"),
];

/// Also logged: the response's type (a page view is HTML).
pub const ACCESS_LOG_CONTENT_TYPE: (&str, &str) = ("content_type", "%RESP(CONTENT-TYPE)%");

/// The GeoIP country database the proxies place visitors with, for the
/// firewall's country rules (GeoLite2 Country): an image with just the file
/// (deploy/images/geoip.Dockerfile, tagged with the database's date and
/// built when that changes, not with each release), mounted
/// read-only as an image volume, so the proxies need no credentials or
/// downloads for it. The WAF and the traffic store (pyo-agent's traffic/,
/// for analytics' countries) mount the same image: one copy per cluster.
/// All of them restart when its reference changes.
///
/// Its image comes from the installation (`PYO_GEOIP_IMAGE`), like the
/// WAF's: the agent's install manifest gives it to the agent and pins it in
/// the admission policy. This is the default where none is set: a local build.
pub const GEOIP_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/geoip:dev";
pub const GEOIP_PATH: &str = "/geoip/GeoLite2-Country.mmdb";

/// What a website's visitor gets when its firewall refuses them (a route
/// with access rules, its BackendTrafficPolicy): a short plain message, like
/// the WAF's, not Envoy's "RBAC: access denied". Only that refusal: it's
/// the proxy's own 403 (not the service's) whose body is exactly those 19
/// bytes, so the WAF's 403 keeps its own message. A rate limit's 429 is left
/// as it is: an override would drop its x-ratelimit-* headers.
pub fn firewall_response_override() -> Value {
    json!([{
        "source": "Local",
        "match": {
            "statusCodes": [{ "type": "Value", "value": 403 }],
            "responseHeaders": [{ "name": "content-length", "value": { "type": "Exact", "value": "19" } }],
        },
        "response": { "contentType": "text/plain", "body": { "type": "Inline", "inline": "Blocked by the firewall.\n" } },
    }])
}

/// The firewall for UDP ports through the proxy: a network policy on the
/// proxy's pods (pyo-agent's firewall.rs), which see the visitor's address.
pub const FIREWALL_POLICY: &str = "pyo-firewall-udp";

/// The proxy's pods, as Envoy Gateway labels them.
pub fn proxy_pods() -> Value {
    json!({ "matchLabels": { "app.kubernetes.io/component": "proxy", "app.kubernetes.io/managed-by": "envoy-gateway", "gateway.envoyproxy.io/owning-gatewayclass": "pyo" } })
}

/// The web application firewall (built in, set per service; its engine runs
/// on a cluster while a service there has it on): Coraza with the
/// OWASP Core Rule Set as an external processor beside the proxies (the
/// repository's `waf/`, image `deploy/images/waf.Dockerfile`). Measured cost: about 70 MiB and 2 ms a
/// request, against some 300 MiB for the same rules inside Envoy as Wasm.
///
/// Its image comes from the installation (`PYO_WAF_IMAGE`, like the agent's
/// and builder's): the API sends it with the WAF's settings, the agent's
/// install manifest gives it to the agent, and the admission policy pins
/// it. A release tags it with a hash of its sources, so its pods restart
/// only when those change (scripts/image-tags.sh). This is the default
/// where none is set: a local build.
pub const WAF_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/waf:dev";

/// The WAF's image: `PYO_WAF_IMAGE`, else the default.
pub fn waf_image_from_env() -> String {
    image_from_env("PYO_WAF_IMAGE", WAF_IMAGE_DEFAULT)
}

/// The GeoIP database's image: `PYO_GEOIP_IMAGE`, else the default.
pub fn geoip_image_from_env() -> String {
    image_from_env("PYO_GEOIP_IMAGE", GEOIP_IMAGE_DEFAULT)
}

/// The databases system's own images (bundles.rs's `databases_bundle`):
/// pyo-db-controller, pyo-kv, Pyo's Postgres per major version and the
/// MySQL operator and its backup image (MOCO with Pyo's patches), built
/// with each Pyo release (deploy/images/pyo.Dockerfile's db-controller and
/// kv targets, postgres.Dockerfile, moco/moco.Dockerfile). Like the
/// WAF's, they come from the installation (`PYO_DB_CONTROLLER_IMAGE`,
/// `PYO_KV_IMAGE`, `PYO_POSTGRES_IMAGE_<major>`, `PYO_MYSQL_OPERATOR_IMAGE`,
/// `PYO_MYSQL_BACKUP_IMAGE`): the API and the agent's install manifest both
/// have them, and the admission policy pins them. The defaults are a local
/// build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbImages {
    pub controller: String,
    pub kv: String,
    /// Postgres 16, 17 and 18, in that order ([`POSTGRES_MAJORS`]). Their
    /// tags start with the version ("postgres:18-0.1.0"): CloudNativePG
    /// reads the version from the tag.
    pub postgres: [String; 3],
    /// The MySQL operator (`--target operator`) and the image of its
    /// backup and restore Jobs (`--target backup`).
    pub mysql_operator: String,
    pub mysql_backup: String,
}

/// The Postgres versions Pyo has an image for.
pub const POSTGRES_MAJORS: [&str; 3] = ["16", "17", "18"];

pub const DB_CONTROLLER_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/db-controller:dev";
pub const KV_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/kv:dev";
pub const MYSQL_OPERATOR_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/mysql-operator:dev";
pub const MYSQL_BACKUP_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/mysql-backup:dev";

/// The databases system's images: from the environment, else the defaults.
pub fn db_images_from_env() -> DbImages {
    DbImages {
        controller: image_from_env("PYO_DB_CONTROLLER_IMAGE", DB_CONTROLLER_IMAGE_DEFAULT),
        kv: image_from_env("PYO_KV_IMAGE", KV_IMAGE_DEFAULT),
        postgres: POSTGRES_MAJORS.map(|m| {
            image_from_env(
                &format!("PYO_POSTGRES_IMAGE_{m}"),
                &format!("127.0.0.1:5005/pyo/postgres:{m}-dev"),
            )
        }),
        mysql_operator: image_from_env("PYO_MYSQL_OPERATOR_IMAGE", MYSQL_OPERATOR_IMAGE_DEFAULT),
        mysql_backup: image_from_env("PYO_MYSQL_BACKUP_IMAGE", MYSQL_BACKUP_IMAGE_DEFAULT),
    }
}

fn image_from_env(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}
/// Pyo Static: one `pyo-static` per cluster serves every static site
/// there (site.rs), in its own namespace (a bundle's: bundles.rs's
/// `static_bundle`), while the cluster has a static site.
pub const STATIC_NAME: &str = "pyo-static";
pub const STATIC_NS: &str = "pyo-static";
pub const STATIC_PORT: i32 = 8080;
/// What the gateway sets on each request it sends to `pyo-static`:
/// `<service id>/<deployment id>`, the site and the folder to serve.
pub const STATIC_HEADER: &str = "x-pyo-site";
/// The Secret with its login to Pyo (`url`, `token`): written by the agent,
/// read only by `pyo-static`, which reads deploys' files through Pyo.
pub const STATIC_LOGIN: &str = "pyo-static-login";
/// The field manager the agent writes the login with (not the bundle's,
/// so applying the bundle again keeps it).
pub const STATIC_LOGIN_MANAGER: &str = "pyo-agent-static-login";
pub const STATIC_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/static:dev";

/// `pyo-static`'s image: `PYO_STATIC_IMAGE`, else the default.
pub fn static_image_from_env() -> String {
    image_from_env("PYO_STATIC_IMAGE", STATIC_IMAGE_DEFAULT)
}

pub const AGENT_IMAGE_DEFAULT: &str = "127.0.0.1:5005/pyo/agent:dev";

/// The agents' image, as this Pyo has it: `PYO_AGENT_IMAGE`, else the
/// default. The outbound servers' pods run it too (outbound.rs).
pub fn agent_image_from_env() -> String {
    image_from_env("PYO_AGENT_IMAGE", AGENT_IMAGE_DEFAULT)
}

pub fn static_labels() -> Value {
    json!({ "app.kubernetes.io/name": STATIC_NAME, "app.kubernetes.io/managed-by": "pyo" })
}

/// The Backend a static site's routes send to: `pyo-static` by cluster DNS
/// name, like services' routes. Each route sets [`STATIC_HEADER`].
pub fn static_backend_spec() -> Value {
    fqdn_backend_spec(
        &format!("{STATIC_NAME}.{STATIC_NS}.svc.cluster.local"),
        STATIC_PORT,
    )
}

/// During a traffic split: the version a request goes to, "current" or
/// "new", for the service to read.
pub const VERSION_HEADER: &str = "x-pyo-version";

/// How a split's route policy picks a version: by a hash of the visitor's
/// address, so a visitor stays on one. `tableSize` is Envoy Gateway's
/// default, written out: the admission policy compares the object after the
/// cluster filled its defaults in.
pub fn by_visitor() -> Value {
    json!({ "type": "ConsistentHash", "consistentHash": { "type": "SourceIP", "tableSize": 65537 } })
}

/// The header filter on a static site's route rules.
pub fn static_filter(service_id: &str, deploy: &str) -> Value {
    json!({ "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": [{ "name": STATIC_HEADER, "value": format!("{service_id}/{deploy}") }] } })
}

/// Its login's Secret, empty: the agent fills it in ([`STATIC_LOGIN_MANAGER`]).
pub fn static_login() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": STATIC_LOGIN, "namespace": STATIC_NS, "labels": static_labels() },
    })
}

/// Its Deployment: one small copy (a few MiB of memory; files are read
/// from its cache on disk, not held in memory). Its cache keeps every
/// folder it served on the pod's disk, so a storage hiccup doesn't take
/// sites down. Non-root, read-only, no cluster credentials. Updated
/// new-before-old.
pub fn static_deployment(image: &str) -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": { "name": STATIC_NAME, "namespace": STATIC_NS, "labels": static_labels() },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app.kubernetes.io/name": STATIC_NAME } },
            "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxSurge": 1, "maxUnavailable": 0 } },
            "template": {
                "metadata": { "labels": static_labels() },
                "spec": {
                    "automountServiceAccountToken": false,
                    "securityContext": { "runAsNonRoot": true, "runAsUser": 65532, "runAsGroup": 65532, "fsGroup": 65532, "seccompProfile": { "type": "RuntimeDefault" } },
                    "affinity": gateway_affinity(),
                    "tolerations": [{ "key": crate::GPU_RESOURCE, "operator": "Exists", "effect": "NoSchedule" }],
                    "containers": [{
                        "name": "static", "image": image,
                        "args": ["--listen", format!("0.0.0.0:{STATIC_PORT}"), "--cache", "/cache", "--login", "/etc/pyo-static", "--store", STATIC_STORE_MOUNT],
                        "ports": [{ "name": "http", "containerPort": STATIC_PORT }],
                        "resources": { "requests": { "cpu": "10m", "memory": "16Mi" }, "limits": { "memory": "128Mi" } },
                        "securityContext": { "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"] } },
                        "readinessProbe": { "httpGet": { "path": "/_pyo/ready", "port": STATIC_PORT }, "periodSeconds": 5 },
                        "volumeMounts": [{ "name": "cache", "mountPath": "/cache" }, { "name": "login", "mountPath": "/etc/pyo-static", "readOnly": true }, { "name": "store", "mountPath": STATIC_STORE_MOUNT, "readOnly": true }],
                    }],
                    // Its key to the cluster's store, when the cluster has one
                    // (empty otherwise: files are read through Pyo).
                    "volumes": [{ "name": "cache", "emptyDir": { "sizeLimit": "2Gi" } }, { "name": "login", "secret": { "secretName": STATIC_LOGIN, "optional": true } }, { "name": "store", "secret": { "secretName": STATIC_STORE_READ, "optional": true } }],
                },
            },
        },
    })
}

/// Its Service: the gateway's Backend and the agent reach it here.
pub fn static_service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": STATIC_NAME, "namespace": STATIC_NS, "labels": static_labels() },
        "spec": {
            "selector": { "app.kubernetes.io/name": STATIC_NAME },
            "ports": [{ "name": "http", "port": STATIC_PORT, "targetPort": STATIC_PORT }],
        },
    })
}

/// The cluster's own store for its static sites' files, where Pyo has no
/// store of its own (a hosted Pyo, which can't reach the cluster): Garage,
/// one node, in [`STATIC_NS`] beside `pyo-static` (bundles.rs's
/// `static_bundle` with the store). The agent makes its secrets and keys,
/// so none of them leave the cluster, and sets it up over its admin API
/// (pyo-agent's sitestore.rs). The builder puts a deploy's files in it,
/// `pyo-static` reads them, and the agent deletes the ones Pyo no longer
/// keeps. Its S3 API wants region [`STATIC_STORE_REGION`], path-style.
pub const STATIC_STORE_NAME: &str = "pyo-static-store";
pub const STATIC_STORE_S3_PORT: i32 = 3900;
pub const STATIC_STORE_ADMIN_PORT: i32 = 3903;
pub const STATIC_STORE_BUCKET: &str = "pyo-sites";
pub const STATIC_STORE_REGION: &str = "garage";
/// Its RPC secret and admin token (`rpc-secret`, `admin-token`).
pub const STATIC_STORE_ADMIN: &str = "pyo-static-store-admin";
/// `pyo-static`'s key, read only (`key-id`, `secret`).
pub const STATIC_STORE_READ: &str = "pyo-static-store-read";
/// Where `pyo-static` has it.
pub const STATIC_STORE_MOUNT: &str = "/etc/pyo-static-store";
/// The builders' key, read and write (`key-id`, `secret`), in pyo-system:
/// copied into each builder's settings when the agent starts it.
pub const SITE_STORE_WRITE: &str = "pyo-builder-site-store";
/// The agent's own copy of the store's secrets, in pyo-system: it may
/// write the bundle's Secrets but not read them back, so it keeps them
/// here (`rpc-secret`, `admin-token`, `read-key-id`, `read-secret`).
pub const STATIC_STORE_KEYS: &str = "pyo-static-store-keys";
/// Garage, from Docker Hub by digest (deploy/mirrors.txt), as Pyo's own store.
pub const STATIC_STORE_IMAGE: &str = "docker.io/dxflrs/garage:v2.5.0@sha256:677e5b758e4425a325b811c425c026bf35a4bf42f7ddbaa773de3f4fd779a5a5";

/// Its S3 API, in the cluster.
pub fn static_store_url() -> String {
    format!("http://{STATIC_STORE_NAME}.{STATIC_NS}.svc.cluster.local:{STATIC_STORE_S3_PORT}")
}

/// Its admin API, in the cluster.
pub fn static_store_admin_url() -> String {
    format!("http://{STATIC_STORE_NAME}.{STATIC_NS}.svc.cluster.local:{STATIC_STORE_ADMIN_PORT}")
}

/// Where a deploy's file is in its bucket.
pub fn static_store_object(deploy: &str, path: &str) -> String {
    format!("sites/{deploy}/{path}")
}

fn store_labels() -> Value {
    json!({ "app.kubernetes.io/name": STATIC_STORE_NAME, "app.kubernetes.io/managed-by": "pyo" })
}

/// `pyo-static`'s key to the cluster's store, read only: filled in by the
/// agent from the keys it keeps. The same key reads the old store in
/// [`STATIC_NS`] and Pyo Storage, so `pyo-static` mounts one Secret.
pub fn static_store_read_secret() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": STATIC_STORE_READ, "namespace": STATIC_NS, "labels": store_labels() },
    })
}

/// A one-node Garage called `name` in `ns`: its settings, Service and
/// StatefulSet, with its RPC secret and admin token from the Secret
/// `admin`, and a volume of `disk` for its files.
fn garage(ns: &str, name: &str, admin: &str, labels: &Value, disk: &str) -> Vec<Value> {
    let config = format!(
        "metadata_dir = \"/var/lib/garage/meta\"\ndata_dir = \"/var/lib/garage/data\"\ndb_engine = \"lmdb\"\nreplication_factor = 1\nblock_ram_buffer_max = \"32MiB\"\nrpc_bind_addr = \"127.0.0.1:3901\"\nrpc_public_addr = \"127.0.0.1:3901\"\n\n[s3_api]\ns3_region = \"{STATIC_STORE_REGION}\"\napi_bind_addr = \"0.0.0.0:{STATIC_STORE_S3_PORT}\"\n\n[admin]\napi_bind_addr = \"0.0.0.0:{STATIC_STORE_ADMIN_PORT}\"\nmetrics_require_token = true\n"
    );
    vec![
        json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": name, "namespace": ns, "labels": labels },
            "data": { "garage.toml": config },
        }),
        json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": { "name": name, "namespace": ns, "labels": labels },
            "spec": {
                "selector": { "app.kubernetes.io/name": name },
                "ports": [
                    { "name": "s3", "port": STATIC_STORE_S3_PORT, "targetPort": STATIC_STORE_S3_PORT },
                    { "name": "admin", "port": STATIC_STORE_ADMIN_PORT, "targetPort": STATIC_STORE_ADMIN_PORT },
                ],
            },
        }),
        json!({
            "apiVersion": "apps/v1", "kind": "StatefulSet",
            "metadata": { "name": name, "namespace": ns, "labels": labels },
            "spec": {
                "serviceName": name,
                "replicas": 1,
                "selector": { "matchLabels": { "app.kubernetes.io/name": name } },
                "template": {
                    "metadata": { "labels": labels },
                    "spec": {
                        "automountServiceAccountToken": false,
                        "securityContext": { "runAsNonRoot": true, "runAsUser": 1000, "runAsGroup": 1000, "fsGroup": 1000, "seccompProfile": { "type": "RuntimeDefault" } },
                        "tolerations": [{ "key": crate::GPU_RESOURCE, "operator": "Exists", "effect": "NoSchedule" }],
                        "containers": [{
                            "name": "garage", "image": STATIC_STORE_IMAGE,
                            "command": ["/garage", "-c", "/etc/garage/garage.toml", "server"],
                            "env": [
                                { "name": "GARAGE_RPC_SECRET", "valueFrom": { "secretKeyRef": { "name": admin, "key": "rpc-secret" } } },
                                { "name": "GARAGE_ADMIN_TOKEN", "valueFrom": { "secretKeyRef": { "name": admin, "key": "admin-token" } } },
                            ],
                            "ports": [{ "name": "s3", "containerPort": STATIC_STORE_S3_PORT }, { "name": "admin", "containerPort": STATIC_STORE_ADMIN_PORT }],
                            // Ready once it listens: the agent sets up its
                            // layout over the admin API after that.
                            "readinessProbe": { "tcpSocket": { "port": STATIC_STORE_S3_PORT }, "periodSeconds": 5 },
                            "securityContext": { "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"] } },
                            "volumeMounts": [{ "name": "config", "mountPath": "/etc/garage", "readOnly": true }, { "name": "data", "mountPath": "/var/lib/garage" }],
                            "resources": { "requests": { "cpu": "10m", "memory": "16Mi" }, "limits": { "memory": "256Mi" } },
                        }],
                        "volumes": [{ "name": "config", "configMap": { "name": name } }],
                    },
                },
                "volumeClaimTemplates": [{
                    "metadata": { "name": "data" },
                    "spec": { "accessModes": ["ReadWriteOnce"], "resources": { "requests": { "storage": disk } } },
                }],
            },
        }),
    ]
}

/// Its objects: its two Secrets, empty (the agent fills them in), its
/// settings, Service and StatefulSet. Idle it holds a few MiB.
pub fn static_store_objects() -> Vec<Value> {
    let mut out = vec![
        json!({
            "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": { "name": STATIC_STORE_ADMIN, "namespace": STATIC_NS, "labels": store_labels() },
        }),
        static_store_read_secret(),
    ];
    out.extend(garage(
        STATIC_NS,
        STATIC_STORE_NAME,
        STATIC_STORE_ADMIN,
        &store_labels(),
        "10Gi",
    ));
    out
}

/// Pyo Storage: the cluster's own object store, one Garage per cluster in
/// [`STORAGE_NS`] (bundles.rs's `storage_bundle`). Static sites' files
/// ([`STORAGE_SITES_BUCKET`]) and file imports' dumps
/// ([`STORAGE_IMPORTS_BUCKET`]) are kept there. Installed the first time a
/// cluster needs it, and kept. The agent makes its secrets and keys, so none
/// of them leave the cluster, and sets it up over its admin API (pyo-agent's
/// storage.rs). It replaces the store that came with Pyo Static
/// ([`STATIC_STORE_NAME`]): the agent copies that one's files over once.
/// Same S3 API, region and ports as that one.
pub const STORAGE_NS: &str = "pyo-storage";
pub const STORAGE_NAME: &str = "pyo-storage";
/// Its RPC secret and admin token (`rpc-secret`, `admin-token`).
pub const STORAGE_ADMIN: &str = "pyo-storage-admin";
/// The agent's own copy of its secrets and the imports key, in pyo-system
/// (`rpc-secret`, `admin-token`, `imports-key-id`, `imports-secret`). The
/// builders' and `pyo-static`'s keys are the ones the old store has
/// ([`SITE_STORE_WRITE`], [`STATIC_STORE_KEYS`]), imported here too.
pub const STORAGE_KEYS: &str = "pyo-storage-keys";
/// Static sites' files, as in the old store ([`static_store_object`]).
pub const STORAGE_SITES_BUCKET: &str = STATIC_STORE_BUCKET;
/// File imports' dumps ([`storage_import_object`]).
pub const STORAGE_IMPORTS_BUCKET: &str = "pyo-imports";
/// The size its volume asks for. Local-path volumes don't hold to it: the
/// server's free disk is the limit there, which the agent reports.
pub const STORAGE_DISK: &str = "20Gi";

/// Its S3 API, in the cluster.
pub fn storage_url() -> String {
    format!("http://{STORAGE_NAME}.{STORAGE_NS}.svc.cluster.local:{STATIC_STORE_S3_PORT}")
}

/// Its admin API, in the cluster.
pub fn storage_admin_url() -> String {
    format!("http://{STORAGE_NAME}.{STORAGE_NS}.svc.cluster.local:{STATIC_STORE_ADMIN_PORT}")
}

/// Where an upload's dump is in [`STORAGE_IMPORTS_BUCKET`].
pub fn storage_import_object(upload_id: &str) -> String {
    format!("imports/{upload_id}")
}

/// An import Secret's value that names a dump in Pyo Storage:
/// `$PYO_STORAGE/` and its object. The agent puts a presigned URL to it
/// in its place, and the import's Job reads it without a token.
pub const STORAGE_DUMP_PREFIX: &str = "$PYO_STORAGE/";

pub fn storage_labels() -> Value {
    json!({ "app.kubernetes.io/name": STORAGE_NAME, "app.kubernetes.io/managed-by": "pyo" })
}

/// Its objects: its admin Secret, empty (the agent fills it in), its
/// settings, Service and StatefulSet.
pub fn storage_objects() -> Vec<Value> {
    let mut out = vec![json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": STORAGE_ADMIN, "namespace": STORAGE_NS, "labels": storage_labels() },
    })];
    out.extend(garage(
        STORAGE_NS,
        STORAGE_NAME,
        STORAGE_ADMIN,
        &storage_labels(),
        STORAGE_DISK,
    ));
    out
}

/// Its DaemonSet, Service and settings ConfigMap, in [`WAF_NS`] (a
/// bundle's namespace: bundles.rs's `waf_bundle`).
pub const WAF_NAME: &str = "pyo-waf";
pub const WAF_NS: &str = "pyo-waf";
pub const WAF_PORT: i32 = 9002;

/// The Backend (in the gateway's namespace, named [`WAF_NAME`]) the routes'
/// WAF policies send to: its Service by cluster DNS name, like services'
/// routes, since Envoy Gateway only reads its own namespace (a reference to
/// the Service in [`WAF_NS`] never resolves). The agent writes it with the
/// gateway's fixed objects; the admission policy pins it.
pub fn waf_backend() -> Value {
    json!({
        "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "Backend",
        "metadata": { "name": WAF_NAME, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": waf_backend_spec(),
    })
}

pub fn waf_backend_spec() -> Value {
    let mut spec = fqdn_backend_spec(&format!("{WAF_NAME}.{WAF_NS}.svc.cluster.local"), WAF_PORT);
    // gRPC: HTTP/2 without TLS.
    spec["appProtocols"] = json!(["gateway.envoyproxy.io/h2c"]);
    spec
}

/// How the proxy calls it, on each route with a domain that has the WAF on:
/// requests go to it first. When it can't be reached or doesn't answer in
/// time, a service in block mode refuses the request (a WAF that's down
/// mustn't let attacks through), and any other passes it uninspected (an
/// extra, not a gate: log only, or custom rules alone).
///
/// Timeouts, measured on a test cluster (Envoy Gateway 1.9):
/// - Connecting: 1 s (Envoy's default is 10). The WAF is on the proxy's own
///   server, so a connection takes well under a millisecond; one that's
///   not answered means the copy there is gone (with
///   internalTrafficPolicy Local its packets are dropped, not refused).
///   Block mode answers 503 after it, the rest pass after the message
///   timeout.
/// - Each message (headers, then the body): block mode waits up to
///   [`WAF_BLOCK_TIMEOUT`] and answers 504 after it, so a slow or hung WAF
///   never holds a request longer; the rest keep [`WAF_PASS_TIMEOUT`], so a
///   slow WAF costs a request little. (Their OWASP rules, which only log,
///   don't hold a body at all: the WAF runs them after answering. That
///   matters: streamed, Envoy cancels a message's timeout when it gets the
///   answer to an earlier piece, so the last piece would otherwise wait
///   for the WAF however long it took.)
///
/// The WAF inspects a body's first 128 KiB (custom rules and OWASP rules;
/// pyo-waf's `inspectBody`): the OWASP rules' time grows faster than a
/// field's length, and must stay well under block mode's timeout. The rest
/// passes uninspected.
///
/// What doesn't need the body (custom rules on the request line, headers,
/// address and country; block mode's OWASP rules on the request line and
/// headers) is decided on the headers, so such a 403 never waits for the
/// body and nothing of the request reaches the service.
///
/// The body, in block mode: `BufferedPartial`. The proxy holds the whole
/// request, headers included, until the WAF has answered on the body's
/// first [`WAF_BODY_LIMIT`] (the proxy's buffer, [`client_policy_spec`]),
/// sent as one message: nothing reaches the service before the verdict.
/// A larger body (an upload) isn't refused: it goes on after that. Not
/// `Buffered`: that answers 413 to any body over the buffer, and a buffer
/// big enough for uploads would hold each one whole in the proxy's memory.
///
/// In any other mode: `Streamed`, a piece at a time, each passed on once
/// the WAF has answered it, so a request isn't slowed down. Custom rules
/// on the body decide when the body ends; the service may get the headers
/// and the first pieces before that (a custom rule on the body holds back
/// only the end of it). The service gets the body chunked (no
/// Content-Length).
///
/// An upgrade (a WebSocket) sends nothing before its 101, so a request
/// held for its body would wait forever, in either mode. The WAF decides
/// one on its request line and headers, and answers with `mode_override`
/// (no body), which the proxy takes only with `allowModeOverride`. The
/// WAF sends it for upgrades only, so every other request keeps the mode
/// set here. An older WAF never sends it.
pub fn waf_ext_proc(block: bool) -> Value {
    json!({
        "backendRefs": [{ "group": "gateway.envoyproxy.io", "kind": "Backend", "name": WAF_NAME }],
        "backendSettings": { "timeout": { "tcp": { "connectTimeout": "1s" } } },
        "failOpen": !block,
        "messageTimeout": if block { WAF_BLOCK_TIMEOUT } else { WAF_PASS_TIMEOUT },
        "statusOnError": 503,
        "processingMode": {
            "request": { "body": if block { "BufferedPartial" } else { "Streamed" }, "attributes": ["source.address"] },
            "allowModeOverride": true,
        },
    })
}

/// How much of a request's body the proxies hold (their per-connection
/// buffer, [`client_policy_spec`]): what block mode's WAF gets before the
/// request goes on ([`waf_ext_proc`]). More than the 128 KiB the WAF
/// inspects, so a body the proxy cuts short is cut there too (Envoy
/// Gateway's default, 32 KiB, isn't); and a slow client can't make a proxy
/// hold more than this per connection.
pub const WAF_BODY_LIMIT: &str = "256Ki";

/// How long the proxy waits for the WAF's answer to one message, for a
/// service in block mode ([`waf_ext_proc`]).
pub const WAF_BLOCK_TIMEOUT: &str = "5s";
/// The same, for any other.
pub const WAF_PASS_TIMEOUT: &str = "500ms";

/// A route's WAF policy refuses requests when the WAF is unavailable: its
/// service blocks ([`waf_ext_proc`]).
pub fn waf_fails_closed(route: &WafRoute) -> bool {
    route.settings.mode == "block"
}

/// On a route's WAF policy: its hosts and the service's WAF (JSON,
/// [`WafRoute`]), from which the WAF's settings are rebuilt.
pub const WAF_ANNOTATION: &str = "pyo.dev/waf";

/// What a block-mode route's WAF annotation (its [`WafRoute`] as JSON)
/// always contains and no other's can: the settings come right after the
/// hosts, the mode first, and a quote inside a host or rule value is
/// escaped. The admission policy matches failOpen against it.
pub const WAF_BLOCK_MARK: &str = r#""settings":{"mode":"block""#;

pub fn waf_labels() -> Value {
    json!({ "app.kubernetes.io/name": WAF_NAME, "app.kubernetes.io/managed-by": "pyo" })
}

/// The priority of Pyo's pods that run on every server (the proxies, the
/// WAF, the tailnet pods, Vector): Kubernetes' own for such pods. A server
/// short of disk or memory never evicts them, and starts them all the same.
/// Without it, a DaemonSet's pod evicted there is replaced at once, the
/// replacement is refused, and so on: thousands of Failed pods an hour,
/// which can stall the cluster's datastore.
pub const SERVER_CRITICAL: &str = "system-node-critical";

/// Which servers run a proxy: every one but build-only servers (labelled
/// [`crate::BUILDER_NODE_LABEL`]; GPU servers too). The WAF's processor
/// runs on exactly the same ones.
pub fn gateway_affinity() -> Value {
    json!({ "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": { "nodeSelectorTerms": [
        { "matchExpressions": [{ "key": crate::BUILDER_NODE_LABEL, "operator": "NotIn", "values": ["true"] }] },
    ] } } })
}

/// Its DaemonSet: one copy on every server that runs a proxy, which only
/// ever calls the copy on its own server (the Service's
/// internalTrafficPolicy Local), so the WAF adds no network hop. Updated
/// new-before-old, and a copy that's stopping finishes the requests it has
/// and sends new ones to its replacement first (pyo-waf's
/// `stopGracefully`), so block-mode services see no errors. Non-root,
/// read-only, no cluster credentials, settings from the ConfigMap, and the
/// proxies' GeoIP database for country conditions.
pub fn waf_daemonset(image: &str, geoip_image: &str) -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "DaemonSet",
        "metadata": { "name": WAF_NAME, "namespace": WAF_NS, "labels": waf_labels() },
        "spec": {
            "selector": { "matchLabels": { "app.kubernetes.io/name": WAF_NAME } },
            "updateStrategy": { "type": "RollingUpdate", "rollingUpdate": { "maxSurge": 1, "maxUnavailable": 0 } },
            "template": {
                "metadata": { "labels": waf_labels() },
                "spec": {
                    // Its token reads its settings' ConfigMap, nothing else ([`waf_access`]).
                    "serviceAccountName": WAF_NAME,
                    "automountServiceAccountToken": true,
                    "securityContext": { "runAsNonRoot": true, "runAsUser": 65532, "runAsGroup": 65532, "seccompProfile": { "type": "RuntimeDefault" } },
                    "priorityClassName": SERVER_CRITICAL,
                    "affinity": gateway_affinity(),
                    "tolerations": [{ "key": crate::GPU_RESOURCE, "operator": "Exists", "effect": "NoSchedule" }],
                    "containers": [{
                        "name": "waf", "image": image,
                        "args": ["-listen", format!(":{WAF_PORT}"), "-config", "/etc/pyo-waf/config.json", "-configmap", WAF_NAME, "-geoip", GEOIP_PATH],
                        "ports": [{ "name": "grpc", "containerPort": WAF_PORT }],
                        "resources": { "requests": { "cpu": "50m", "memory": "96Mi" }, "limits": { "memory": "384Mi" } },
                        "securityContext": { "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"] } },
                        // Often: routes point at it once it's ready, and a copy
                        // that's stopping (it reports not ready first) is left.
                        "readinessProbe": { "grpc": { "port": WAF_PORT }, "periodSeconds": 2 },
                        // Coraza checks it can write a temporary file at start.
                        "volumeMounts": [{ "name": "settings", "mountPath": "/etc/pyo-waf", "readOnly": true }, { "name": "tmp", "mountPath": "/tmp" }, { "name": "geoip", "mountPath": "/geoip", "readOnly": true }],
                    }],
                    "volumes": [{ "name": "settings", "configMap": { "name": WAF_NAME } }, { "name": "tmp", "emptyDir": { "sizeLimit": "16Mi" } }, { "name": "geoip", "image": { "reference": geoip_image, "pullPolicy": "IfNotPresent" } }],
                },
            },
        },
    })
}

/// What the processor may read: its settings' ConfigMap, followed through
/// the API (a mounted ConfigMap reaches the pod only on the kubelet's next
/// sync, a minute or more after a change: so long a service whose WAF was
/// just turned on would pass uninspected). Its account, role and binding.
pub fn waf_access() -> [Value; 3] {
    let meta = json!({ "name": WAF_NAME, "namespace": WAF_NS, "labels": waf_labels() });
    [
        json!({ "apiVersion": "v1", "kind": "ServiceAccount", "metadata": meta }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "Role", "metadata": meta,
            "rules": [{ "apiGroups": [""], "resources": ["configmaps"], "resourceNames": [WAF_NAME], "verbs": ["get", "list", "watch"] }],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "RoleBinding", "metadata": meta,
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": WAF_NAME },
            "subjects": [{ "kind": "ServiceAccount", "name": WAF_NAME, "namespace": WAF_NS }],
        }),
    ]
}

/// Its Service. The proxies reach it by its address (routingType Service),
/// and with internalTrafficPolicy Local only ever the copy on their own
/// server; when that one is down, requests there pass uninspected (or are
/// refused, for a service in block mode: [`waf_ext_proc`]), never a slower
/// trip to another server.
pub fn waf_service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": WAF_NAME, "namespace": WAF_NS, "labels": waf_labels() },
        "spec": {
            "selector": { "app.kubernetes.io/name": WAF_NAME },
            "internalTrafficPolicy": "Local",
            "ports": [{ "name": "grpc", "port": WAF_PORT, "targetPort": WAF_PORT, "appProtocol": "kubernetes.io/h2c" }],
        },
    })
}

/// What a route's WAF policy carries (as an annotation): its hostnames and
/// the service's WAF, from which the processor's settings are rebuilt.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafRoute {
    pub hosts: Vec<String>,
    /// The path its route matches ("/" for all of the hosts): a path of a
    /// hostname shared by services goes by its own WAF.
    #[serde(default, skip_serializing_if = "crate::rules::is_root")]
    pub path: String,
    #[serde(default)]
    pub settings: crate::WafSettings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<crate::WafRule>,
}

/// The routes a WAF policy's annotation ([`WAF_ANNOTATION`]) carries: a
/// list, one per route it targets, in their order (a policy for a route
/// and the routes split from it, `pyo-agent`'s `policy_family`), or one
/// route alone (before 0.51.1). None when it doesn't parse.
pub fn waf_routes(annotation: &str) -> Vec<WafRoute> {
    serde_json::from_str::<Vec<WafRoute>>(annotation)
        .or_else(|_| serde_json::from_str::<WafRoute>(annotation).map(|r| vec![r]))
        .unwrap_or_default()
}

/// Its settings: each distinct combination of OWASP settings once (compiled
/// once in pyo-waf) and each distinct list of custom rules once, and which
/// host uses which. A host with neither isn't inspected. A route of one
/// path of a hostname goes in as "<host><path>" (`example.com/api`): the
/// WAF picks the longest path that matches, then the host.
pub fn waf_config(routes: &[WafRoute]) -> Value {
    // Sets by what's compiled.
    type Key<'a> = (&'a str, u8, &'a [u32], u32);
    fn key(d: &crate::WafSettings) -> Key<'_> {
        (
            d.mode.as_str(),
            d.level,
            d.exceptions.as_slice(),
            d.threshold,
        )
    }
    let mut sets: Vec<Key> = routes
        .iter()
        .map(|r| &r.settings)
        .filter(|d| d.on())
        .map(key)
        .collect();
    sets.sort();
    sets.dedup();
    let mut lists: Vec<&[crate::WafRule]> = routes
        .iter()
        .map(|r| r.rules.as_slice())
        .filter(|l| !l.is_empty())
        .collect();
    lists.sort();
    lists.dedup();
    let mut set_map = serde_json::Map::new();
    for (i, (mode, level, exceptions, threshold)) in sets.iter().enumerate() {
        set_map.insert(format!("s{i}"), json!({ "engine": if *mode == "block" { "On" } else { "DetectionOnly" }, "level": (*level).clamp(1, 4), "exceptions": exceptions, "threshold": threshold }));
    }
    let list_map: serde_json::Map<String, Value> = lists
        .iter()
        .enumerate()
        .map(|(i, l)| (format!("l{i}"), json!(l)))
        .collect();
    let (mut hosts, mut host_rules) = (serde_json::Map::new(), serde_json::Map::new());
    for r in routes {
        for h in &r.hosts {
            let h = if crate::rules::is_root(&r.path) {
                h.to_lowercase()
            } else {
                format!("{}{}", h.to_lowercase(), r.path)
            };
            if r.settings.on() {
                let i = sets
                    .iter()
                    .position(|x| *x == key(&r.settings))
                    .unwrap_or(0);
                hosts.insert(h.clone(), json!(format!("s{i}")));
            }
            if !r.rules.is_empty() {
                let i = lists
                    .iter()
                    .position(|x| *x == r.rules.as_slice())
                    .unwrap_or(0);
                host_rules.insert(h, json!(format!("l{i}")));
            }
        }
    }
    json!({ "sets": set_map, "hosts": hosts, "lists": list_map, "hostRules": host_rules })
}

/// Envoy Gateway's chart values: it watches only `pyo-gateway` (so its roles
/// are Roles there, and it reads no other namespace's Secrets), with the
/// Backend API (routes reach services by their cluster DNS name, see
/// `gateway.rs` in the agent; the WAF's policies too, [`waf_backend`]).
/// Anything it must resolve has to be in `pyo-gateway`: a reference into
/// another namespace is never found.
///
/// Without the chart's CRDs (`crds.enabled: false`): they come with the
/// Gateway API's experimental channel, which k3s 1.37+ refuses on top of
/// the standard one it brings (its safe-upgrades admission policy), so the
/// chart never installed there. Pyo uses only standard kinds (Gateway,
/// HTTPRoute, TCPRoute, UDPRoute), so connect.sh applies Envoy Gateway's own
/// CRDs, and the Gateway API's standard channel where the cluster has none
/// (k3s before 1.37), before this chart: pyo-api's
/// `/install/gateway-crds.yaml`. Envoy Gateway only watches kinds whose CRDs
/// exist when it starts.
///
/// The shutdown manager's image in the controller's settings is
/// [`CHART_SHUTDOWN_MANAGER_IMAGE`], not the controller's own: see there.
pub const ENVOY_GATEWAY_VALUES: &str = r#"crds:
  enabled: false
global:
  images:
    envoyGateway:
      image: docker.io/envoyproxy/gateway:v1.9.4@sha256:defcc385af0998a5e879d56c2760825cd6f107b2ddd62002166c3731f8173164
config:
  envoyGateway:
    gateway:
      controllerName: gateway.envoyproxy.io/gatewayclass-controller
    provider:
      type: Kubernetes
      kubernetes:
        watch:
          type: Namespaces
          namespaces: [pyo-gateway]
        shutdownManager:
          image: docker.io/envoyproxy/gateway:v1.9.3
    extensionApis:
      enableBackend: true
    logging:
      level:
        default: info
topologyInjector:
  enabled: false
deployment:
  envoyGateway:
    resources:
      limits: { memory: 512Mi }
      requests: { cpu: 50m, memory: 64Mi }
"#;

/// The shutdown manager's image in Envoy Gateway's own settings: what its
/// chart gave by default up to Pyo 0.51.0, which set no images. Never
/// pulled: the proxies' settings set the image ([`envoy_proxy`]), and
/// those override it.
///
/// It stays the same so that a chart upgrade alone renders the proxies of
/// an older EnvoyProxy exactly as before. Then an update restarts the
/// proxies once, whether the new chart or the new agent's EnvoyProxy lands
/// first (connect.sh applies both at once, and the agent writes its
/// EnvoyProxy when it starts). Were it the controller's image, the chart
/// would restart them a second time.
pub const CHART_SHUTDOWN_MANAGER_IMAGE: &str = "docker.io/envoyproxy/gateway:v1.9.3";

/// The HelmChart that installs Envoy Gateway in `pyo-gateway`.
pub fn envoy_gateway_chart() -> Value {
    json!({
        "apiVersion": "helm.cattle.io/v1", "kind": "HelmChart",
        "metadata": { "name": "envoy-gateway", "namespace": "kube-system", "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "chart": ENVOY_GATEWAY_CHART, "version": ENVOY_GATEWAY_VERSION,
            "targetNamespace": GATEWAY_NS, "createNamespace": true,
            "valuesContent": ENVOY_GATEWAY_VALUES,
        },
    })
}

/// The proxies: a DaemonSet on every server but build-only ones (GPU
/// servers too, [`gateway_affinity`]). With `public` (the cluster takes
/// public traffic), behind a LoadBalancer Service with externalTrafficPolicy
/// Local, so ServiceLB publishes their ports on those servers and hands a
/// request to the proxy on the server it reached. Without, a ClusterIP
/// Service: nothing is published on the servers, and only the tailnet
/// listeners' own Service (the host's, with its Tailscale address) reaches
/// them from outside. One proxy fleet for every Gateway (mergeGateways).
/// Backends are reached through their Service (routingType Service), so
/// "keep traffic in its region" still works. `geoip_image`: the
/// installation's GeoIP database image.
pub fn envoy_proxy(geoip_image: &str, public: bool) -> Value {
    let mut log = serde_json::Map::new();
    for (k, v) in ACCESS_LOG_FIELDS.iter().chain([&ACCESS_LOG_CONTENT_TYPE]) {
        log.insert((*k).into(), json!(v));
    }
    json!({
        "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "EnvoyProxy",
        "metadata": { "name": "pyo", "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "mergeGateways": true,
            "routingType": "Service",
            // The default, written out: the admission policy compares it all.
            "logging": { "level": { "default": "warn" } },
            "provider": {
                "type": "Kubernetes",
                "kubernetes": {
                    "envoyDaemonSet": {
                        // New before old, like the WAF: a server's new proxy
                        // is ready before its old one stops. Envoy has no
                        // host ports, so two fit on one server.
                        "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxSurge": 1, "maxUnavailable": 0 } },
                        "pod": {
                            "priorityClassName": SERVER_CRITICAL,
                            "affinity": gateway_affinity(),
                            "tolerations": [{ "key": crate::GPU_RESOURCE, "operator": "Exists", "effect": "NoSchedule" }],
                            "volumes": [{ "name": "geoip", "image": { "reference": geoip_image, "pullPolicy": "IfNotPresent" } }],
                        },
                        "container": {
                            "image": ENVOY_IMAGE,
                            // ~30 MiB at rest (measured); traffic and routes add to it.
                            "resources": { "requests": { "cpu": "50m", "memory": "48Mi" }, "limits": { "memory": "512Mi" } },
                            "volumeMounts": [{ "name": "geoip", "mountPath": "/geoip", "readOnly": true }],
                        },
                        // No cluster credentials in the pods that face the internet.
                        // Envoy Gateway's shutdown manager asks for 32 MiB and holds a few.
                        // Its image is set here, not by the controller's settings
                        // ([`CHART_SHUTDOWN_MANAGER_IMAGE`]): only this changes the pods.
                        "patch": { "type": "StrategicMerge", "value": { "spec": { "template": { "spec": {
                            "automountServiceAccountToken": false,
                            "terminationGracePeriodSeconds": 40,
                            "containers": [{
                                "name": "shutdown-manager",
                                "image": ENVOY_GATEWAY_IMAGE,
                                "resources": { "requests": { "cpu": "10m", "memory": "16Mi" } },
                            }, {
                                // PreStop runs alongside the drain. Keep the network
                                // up after Envoy exits so clients' FINs can reach it.
                                // Otherwise conntrack can send a reused port to a dead pod.
                                "name": "network-hold",
                                "image": "docker.io/rancher/mirrored-pause:3.10@sha256:ee6521f290b2168b6e0935a181d4cff9be1ac3f505666ef0e3c98fae8199917a",
                                "lifecycle": { "preStop": { "sleep": { "seconds": 18 } } },
                                "securityContext": {
                                    "runAsUser": 65535, "runAsNonRoot": true, "allowPrivilegeEscalation": false,
                                    "capabilities": { "drop": ["ALL"] }, "seccompProfile": { "type": "RuntimeDefault" },
                                },
                            }],
                        } } } } },
                    },
                    "envoyService": envoy_service(public),
                },
            },
            // A stopping proxy drains its connections, then exits. Envoy's
            // PreStop waits for the shutdown manager, which closes that wait
            // at 10 s (the EOF it failed with), so the drain ends before.
            "shutdown": { "drainTimeout": "6s", "minDrainDuration": "3s" },
            "bootstrap": { "type": "Merge", "value": OVERLOAD_BOOTSTRAP },
            // The firewall's country rules place visitors with this.
            "geoIP": { "provider": { "type": "MaxMind", "maxMind": { "countryDbSource": { "local": { "path": GEOIP_PATH } } } } },
            "telemetry": { "accessLog": { "settings": [{
                "format": { "type": "JSON", "json": log },
                "sinks": [{ "type": "File", "file": { "path": "/dev/stdout" } }],
            }] } },
        },
    })
}

/// What Pyo adds to Envoy's overload manager, merged into Envoy Gateway's
/// own bootstrap (a merge appends to its lists and leaves the admin and
/// xDS settings alone). Envoy Gateway already watches the heap: from the
/// proxies' memory limit (512Mi) it sets a fixed_heap monitor at 80% of
/// it (about 410 MiB), shrinks the heap at 95% of that and stops taking
/// requests at 98%. At 98% the proxy also stops accepting connections, as
/// Envoy's edge proxy guide does, so new connections can't push it into
/// the container's limit. Its readiness listener bypasses the overload
/// manager and keeps answering.
pub const OVERLOAD_BOOTSTRAP: &str = "overload_manager:
  actions:
  - name: envoy.overload_actions.stop_accepting_connections
    triggers:
    - name: envoy.resource_monitors.fixed_heap
      threshold:
        value: 0.98
";

/// The proxies' Service: published on the servers or not. Envoy Gateway's
/// schema gives externalTrafficPolicy Local either way (it's only used for
/// a LoadBalancer), written out so the admission policy compares it all.
///
/// It never carries the tailnet listeners' ports ([`TAILNET_PORTS`]): one
/// proxy fleet serves every Gateway, so Envoy Gateway would list them on
/// this Service too, and ServiceLB would then publish them on every
/// address of the server, the Tailscale one included. A connection there
/// would go through ServiceLB's pod (arriving from that pod, which the
/// tailnet-only policy refuses), competing with `TAILNET_VIP_SERVICE`,
/// which alone takes them. The patch drops them from what Envoy Gateway renders.
fn envoy_service(public: bool) -> Value {
    let drop: Vec<Value> = TAILNET_PORTS
        .iter()
        .map(|p| json!({ "port": p, "$patch": "delete" }))
        .collect();
    json!({
        "type": if public { "LoadBalancer" } else { "ClusterIP" },
        "externalTrafficPolicy": "Local",
        "patch": { "type": "StrategicMerge", "value": { "spec": { "ports": drop } } },
    })
}

/// Whether the proxies' settings (an EnvoyProxy's spec) publish them.
pub fn envoy_proxy_public(spec: &Value) -> bool {
    spec["provider"]["kubernetes"]["envoyService"]["type"] != "ClusterIP"
}

/// [`envoy_proxy`] without its pods' priority: the proxies as an install
/// whose admission policy is older than this agent's lists them (it
/// compares their whole settings, and 0.5.5's had no priority). None when
/// there's no priority to leave out.
pub fn envoy_proxy_without_priority(proxy: &Value) -> Option<Value> {
    let mut older = proxy.clone();
    older["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["pod"]
        .as_object_mut()?
        .remove("priorityClassName")?;
    Some(older)
}

/// [`envoy_proxy`] as an install whose admission policy is older than this
/// release lists it: without the network hold, with the bootstrap only
/// if the install already has it, and
/// with Envoy's and the shutdown manager's images as the cluster's
/// EnvoyProxy has them now (`stored`, its spec: the release before wrote
/// it). So the proxies keep running what they run until the cluster is
/// refreshed. An image `stored` doesn't set is left out too.
pub fn envoy_proxy_as_stored(proxy: &Value, stored: &Value) -> Option<Value> {
    let mut older = proxy.clone();
    if stored.get("bootstrap").is_none() {
        older["spec"].as_object_mut()?.remove("bootstrap");
    }
    let ds = &mut older["spec"]["provider"]["kubernetes"]["envoyDaemonSet"];
    let was = &stored["provider"]["kubernetes"]["envoyDaemonSet"];
    let container = ds["container"].as_object_mut()?;
    match was["container"]["image"].as_str() {
        Some(image) => container.insert("image".into(), json!(image)),
        None => container.remove("image"),
    };
    let shutdown = |patch: &Value| -> Option<Value> {
        patch["spec"]["template"]["spec"]["containers"]
            .as_array()?
            .iter()
            .find(|c| c["name"] == "shutdown-manager")
            .and_then(|c| c.get("image").cloned())
    };
    let was_shutdown = shutdown(&was["patch"]["value"]);
    let pod = &mut ds["patch"]["value"]["spec"]["template"]["spec"];
    pod.as_object_mut()?.remove("terminationGracePeriodSeconds");
    let containers = pod["containers"].as_array_mut()?;
    containers.retain(|c| c["name"] != "network-hold");
    let c = containers
        .iter_mut()
        .find(|c| c["name"] == "shutdown-manager")?
        .as_object_mut()?;
    match was_shutdown {
        Some(image) => c.insert("image".into(), image),
        None => c.remove("image"),
    };
    Some(older)
}

pub fn gateway_class() -> Value {
    json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "GatewayClass",
        "metadata": { "name": "pyo", "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "controllerName": "gateway.envoyproxy.io/gatewayclass-controller",
            "parametersRef": { "group": "gateway.envoyproxy.io", "kind": "EnvoyProxy", "name": "pyo", "namespace": GATEWAY_NS },
        },
    })
}

/// The shared Gateway's spec: plain HTTP on :80, routes from `pyo-gateway`.
pub fn http_gateway_spec() -> Value {
    json!({
        "gatewayClassName": "pyo",
        "listeners": [{ "name": "http", "port": 80, "protocol": "HTTP", "allowedRoutes": { "namespaces": { "from": "Same" } } }],
    })
}

pub fn http_gateway() -> Value {
    json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
        "metadata": { "name": HTTP_GATEWAY, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo", GATEWAY_LABEL: "http" } },
        "spec": http_gateway_spec(),
    })
}

// ── The public dashboard ────────────────────────────────────────────────────
//
// On the cluster Pyo runs on, until an admin closes it: the dashboard and
// API over HTTPS at "pyo.<public IP>.nip.io", with Let's Encrypt's
// certificate, on the public Gateway like a service's domain. Its Backend
// is pinned by the admission policy (rbac.rs); the rest passes as any
// service's HTTPS objects do.

/// The Gateway, its route and the Backend.
pub const PUBLIC_DASHBOARD: &str = "pyo-public";
/// The redirect to HTTPS on the shared :80 listener.
pub const PUBLIC_DASHBOARD_REDIRECT: &str = "pyo-public-redirect";
/// Its certificate's Secret (and Certificate): no service's or tailnet
/// name's can be this (those never have a "-" after the prefix's).
pub const PUBLIC_DASHBOARD_TLS: &str = "pyo-tls---dashboard";

/// "pyo.203.0.113.7.nip.io", for a public IPv4 address.
pub fn public_dashboard_host(ip: &str) -> Option<String> {
    let v4: std::net::Ipv4Addr = ip.trim().parse().ok()?;
    Some(format!("pyo.{v4}.nip.io"))
}

/// Its objects in pyo-gateway, for `host`.
pub fn public_dashboard_objects(host: &str) -> Vec<Value> {
    let (_, backend_host, port) = TAILNET_DASHBOARD;
    let meta = |n: &str, https: bool| {
        let mut m = json!({ "name": n, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } });
        if https {
            m["labels"][GATEWAY_LABEL] = json!("https");
        }
        m
    };
    vec![
        json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "Backend", "metadata": meta(PUBLIC_DASHBOARD, false), "spec": fqdn_backend_spec(backend_host, port) }),
        json!({ "apiVersion": "cert-manager.io/v1", "kind": "Certificate", "metadata": meta(PUBLIC_DASHBOARD_TLS, false),
            "spec": { "secretName": PUBLIC_DASHBOARD_TLS, "dnsNames": [host], "issuerRef": { "name": "pyo-letsencrypt", "kind": "ClusterIssuer" } } }),
        json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway", "metadata": meta(PUBLIC_DASHBOARD, true),
            "spec": { "gatewayClassName": "pyo", "listeners": [{
                "name": "dashboard", "port": 443, "protocol": "HTTPS", "hostname": host,
                "tls": { "mode": "Terminate", "certificateRefs": [{ "kind": "Secret", "name": PUBLIC_DASHBOARD_TLS }] },
                "allowedRoutes": { "namespaces": { "from": "Same" } },
            }] } }),
        json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(PUBLIC_DASHBOARD, false),
            "spec": { "parentRefs": [{ "name": PUBLIC_DASHBOARD }], "hostnames": [host],
                // No request timeout: long-polls and uploads take their time.
                "rules": [{ "backendRefs": [{ "group": "gateway.envoyproxy.io", "kind": "Backend", "name": PUBLIC_DASHBOARD }], "timeouts": { "request": "0s" } }] } }),
        json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(PUBLIC_DASHBOARD_REDIRECT, false),
            "spec": { "parentRefs": [{ "name": HTTP_GATEWAY, "sectionName": "http" }], "hostnames": [host],
                "rules": [{ "filters": [{ "type": "RequestRedirect", "requestRedirect": { "scheme": "https", "statusCode": 301 } }] }] } }),
    ]
}

// ── Names on the tailnet (Tailscale Services) ───────────────────────────────
//
// Pyo itself ("pyo.<tailnet>.ts.net", the dashboard and API), its registry
// ("registry.<tailnet>.ts.net") and services' tailnet domains
// ("blog.<tailnet>.ts.net") are Tailscale Services: each a name with its
// own Tailscale addresses (VIPs), hosted by every server that runs a proxy.
// tailscaled hands a VIP's packets to the server (a `Tun` serve entry,
// pyo-tailnet's DaemonSet), and `TAILNET_VIP_SERVICE` (externalIPs,
// externalTrafficPolicy Local) takes ports 80 and 443 to this Gateway's own
// listeners on the proxy there, which sees the device's own address.
// Tailscale's certificate for each name is a Secret
// (`tailnet_tls_secret`), fetched on one of the servers.
//
// The listeners' ports are kept off the proxies' own Service
// ([`envoy_proxy`]), so ServiceLB never publishes them (it would, on every
// address of the server, and hand those connections over from its own pod,
// which the policy below refuses). The SecurityPolicy on the whole Gateway
// still refuses everyone but tailnet addresses and the servers, whatever
// Host or SNI they send. No other SecurityPolicy targets its routes (one
// would replace it), and the public Gateways never carry a tailnet name.

/// The Gateway of the names on the tailnet.
pub const TAILNET_GATEWAY: &str = "pyo-tailnet";
/// Its HTTPS listener (port 443 of the VIPs).
pub const TAILNET_HTTPS_PORT: i32 = 7443;
/// Its HTTP listener (port 80 of the VIPs): a redirect to HTTPS.
pub const TAILNET_HTTP_PORT: i32 = 7080;
/// The listeners' names.
pub const TAILNET_HTTPS_SECTION: &str = "web";
pub const TAILNET_HTTP_SECTION: &str = "web-http";
/// Ports of the tailnet listeners; services can't publish them.
pub const TAILNET_PORTS: [i32; 2] = [TAILNET_HTTPS_PORT, TAILNET_HTTP_PORT];
/// Tailscale's address ranges: the only sources the listeners admit.
pub const TAILNET_CIDRS: [&str; 2] = ["100.64.0.0/10", "fd7a:115c:a1e0::/48"];
/// Prefix of the Secrets with Tailscale's certificates (pyo-gateway): a
/// [`TLS_SECRET_PREFIX`] one no service's can be (those go on with a
/// namespace, which never starts with "-").
pub const TAILNET_TLS_PREFIX: &str = "pyo-tls--";
/// The redirect to HTTPS on the HTTP listener.
pub const TAILNET_REDIRECT: &str = "pyo-tailnet-redirect";
/// The Service that takes the VIPs' ports 80 and 443 to the listeners.
pub const TAILNET_VIP_SERVICE: &str = "pyo-tailnet-vip";
/// Tailnet names end with this (MagicDNS).
pub const TAILNET_SUFFIX: &str = ".ts.net";
/// A tailnet name, as the admission policy checks Pyo's own routes' ones.
pub const TAILNET_HOST_RE: &str =
    r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+\.ts\.net$";
/// Services' routes on the tailnet Gateway start with this ("tn--<base>-<port>",
/// never a project's: those start with its namespace).
pub const TAILNET_ROUTE_PREFIX: &str = "tn--";
/// The ConfigMap with the Services the servers host (pyo-gateway), for the
/// servers' tailnet pods, and its one key.
pub const TAILNET_WANTED: &str = "pyo-tailnet-services";
pub const TAILNET_WANTED_KEY: &str = "services.json";

/// A tailnet name ("blog.tail1234.ts.net").
pub fn is_tailnet_host(host: &str) -> bool {
    host.to_ascii_lowercase().ends_with(TAILNET_SUFFIX)
}

/// The Secret with Tailscale's certificate for a Service ("blog").
pub fn tailnet_tls_secret(service: &str) -> String {
    format!("{TAILNET_TLS_PREFIX}{service}")
}

/// The Gateway's spec. The HTTPS listener comes once a certificate is
/// there (`certs`: Secrets, sorted): Envoy picks one by SNI.
pub fn tailnet_gateway_spec(certs: &[String]) -> Value {
    let mut listeners = vec![json!({
        "name": TAILNET_HTTP_SECTION, "port": TAILNET_HTTP_PORT, "protocol": "HTTP",
        "allowedRoutes": { "namespaces": { "from": "Same" } },
    })];
    if !certs.is_empty() {
        let refs: Vec<Value> = certs
            .iter()
            .map(|c| json!({ "group": "", "kind": "Secret", "name": c }))
            .collect();
        listeners.push(json!({
            "name": TAILNET_HTTPS_SECTION, "port": TAILNET_HTTPS_PORT, "protocol": "HTTPS",
            "tls": { "mode": "Terminate", "certificateRefs": refs },
            "allowedRoutes": { "namespaces": { "from": "Same" } },
        }));
    }
    json!({ "gatewayClassName": "pyo", "listeners": listeners })
}

/// Pyo's own routes: (route and backend name, in-cluster host, port).
pub const TAILNET_DASHBOARD: (&str, &str, i32) =
    ("pyo-dashboard", "pyo.pyo-system.svc.cluster.local", 8000);
pub const TAILNET_REGISTRY: (&str, &str, i32) = (
    "pyo-registry-door",
    "pyo-registry-door.pyo-system.svc.cluster.local",
    5006,
);
/// Sandboxes' web pages ("sandboxes.<tailnet>.ts.net"): Pyo's API too,
/// which passes them on to each sandbox server's daemon. A name of their
/// own keeps sandboxes' pages off the dashboard's origin.
pub const TAILNET_SANDBOXES: (&str, &str, i32) =
    ("pyo-sandboxes", "pyo.pyo-system.svc.cluster.local", 8000);
/// Pyo's own routes on the tailnet Gateway.
pub const TAILNET_OWN_ROUTES: [(&str, &str, i32); 3] =
    [TAILNET_DASHBOARD, TAILNET_REGISTRY, TAILNET_SANDBOXES];
/// Names of the objects the Gateway's fixed part uses.
pub const TAILNET_NAMES: [&str; 5] = [
    TAILNET_DASHBOARD.0,
    TAILNET_REGISTRY.0,
    TAILNET_SANDBOXES.0,
    TAILNET_REDIRECT,
    TAILNET_ANCHOR,
];

/// A Backend's spec as the API server keeps it: with the `type` Envoy
/// Gateway's schema fills in, so the admission policy can compare the
/// stored object to it exactly.
pub fn fqdn_backend_spec(host: &str, port: i32) -> Value {
    json!({ "endpoints": [{ "fqdn": { "hostname": host, "port": port } }], "type": "Endpoints" })
}

pub fn tailnet_backend_spec(host: &str, port: i32) -> Value {
    fqdn_backend_spec(host, port)
}

/// One of Pyo's own routes on the HTTPS listener, for its tailnet name.
pub fn tailnet_route_spec(name: &str, hostname: &str) -> Value {
    json!({
        "parentRefs": [{ "name": TAILNET_GATEWAY, "sectionName": TAILNET_HTTPS_SECTION }],
        "hostnames": [hostname],
        // No request timeout: image layers and long-polls take their time.
        "rules": [{ "backendRefs": [{ "group": "gateway.envoyproxy.io", "kind": "Backend", "name": name }], "timeouts": { "request": "0s" } }],
    })
}

/// The HTTP listener's one route: everything to HTTPS.
pub fn tailnet_redirect_spec() -> Value {
    json!({
        "parentRefs": [{ "name": TAILNET_GATEWAY, "sectionName": TAILNET_HTTP_SECTION }],
        "rules": [{ "filters": [{ "type": "RequestRedirect", "requestRedirect": { "scheme": "https", "statusCode": 301 } }] }],
    })
}

/// The servers themselves: a server's own connections to its tailnet name
/// (its browser, its docker pushing to the registry) don't keep their
/// address. kube-proxy masquerades the host's traffic to a Service's
/// external address, so it reaches the proxy from the server's end of the
/// pod network: the bridge (cni0, the first address of the server's pod
/// range) when the proxy runs there, flannel's tunnel (its network address)
/// when it runs on another server. Pods get neither: their own connections
/// keep their pod address. So each server's pod range gives its first two
/// addresses, as one /31 (/127 for IPv6), and only private IPv4 ranges or
/// IPv6 ranges whose network address ends in `::` qualify: what
/// [`TAILNET_SERVER_CIDR_V4`] / [`TAILNET_SERVER_CIDR_V6`] admit.
pub fn tailnet_server_cidrs<'a>(pod_cidrs: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = pod_cidrs
        .into_iter()
        .filter_map(|c| {
            let (ip, len) = c.trim().split_once('/')?;
            let len: u32 = len.parse().ok()?;
            match ip.parse::<std::net::IpAddr>().ok()? {
                std::net::IpAddr::V4(a) if len <= 30 => {
                    let net = std::net::Ipv4Addr::from(
                        u32::from(a) & u32::MAX.checked_shl(32 - len).unwrap_or(0),
                    );
                    let o = net.octets();
                    let private = o[0] == 10
                        || (o[0] == 172 && (16..32).contains(&o[1]))
                        || (o[0] == 192 && o[1] == 168);
                    (private && o[3] == 0).then(|| format!("{net}/31"))
                }
                std::net::IpAddr::V6(a) if len <= 126 => {
                    let net = std::net::Ipv6Addr::from(
                        u128::from(a) & u128::MAX.checked_shl(128 - len).unwrap_or(0),
                    )
                    .to_string();
                    (net.ends_with("::") && net != "::").then(|| format!("{net}/127"))
                }
                _ => None,
            }
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What the admission policy lets the servers' rule hold (CEL `matches`,
/// RE2): the first /31 of a private IPv4 range that starts at `.0`, the
/// first /127 of an IPv6 range.
pub const TAILNET_SERVER_CIDR_V4: &str =
    r"^(10\.[0-9]{1,3}|172\.(1[6-9]|2[0-9]|3[01])|192\.168)\.[0-9]{1,3}\.0/31$";
pub const TAILNET_SERVER_CIDR_V6: &str = r"^[0-9a-f]{1,4}(:[0-9a-f]{1,4}){0,6}::/127$";

/// Name of the policy's rule for the servers themselves.
pub const TAILNET_SERVERS_RULE: &str = "servers";

/// The tailnet listeners' policy: Tailscale's ranges, and the servers
/// themselves ([`tailnet_server_cidrs`], from the servers' pod ranges).
pub fn tailnet_policy_spec(servers: &[String]) -> Value {
    let mut rules = vec![
        json!({ "name": "tailnet", "action": "Allow", "principal": { "clientCIDRs": TAILNET_CIDRS } }),
    ];
    if !servers.is_empty() {
        rules.push(json!({ "name": TAILNET_SERVERS_RULE, "action": "Allow", "principal": { "clientCIDRs": servers } }));
    }
    json!({
        "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": TAILNET_GATEWAY }],
        "authorization": { "defaultAction": "Deny", "rules": rules },
    })
}

/// The tailnet listeners' SecurityPolicy.
pub fn tailnet_policy(servers: &[String]) -> Value {
    json!({
        "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "SecurityPolicy",
        "metadata": { "name": TAILNET_GATEWAY, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": tailnet_policy_spec(servers),
    })
}

/// The tailnet listeners' client policy: the headers that name a visitor
/// are removed ([`visitor_headers`]), as on the public listeners. Nothing
/// sits in front of these listeners but Tailscale, so the visitor is the
/// connection (the proxies' default). HTTP/2 limits, path handling and
/// the key exchange groups as on the public listeners.
pub fn tailnet_client_policy_spec() -> Value {
    tailnet_client_policy_for(false)
}

/// [`tailnet_client_policy_spec`] with the cluster's TLS minimum: 1.3
/// only with `tls13` (every HTTPS connection there drains once).
pub fn tailnet_client_policy_for(tls13: bool) -> Value {
    let mut spec = json!({
        "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": TAILNET_GATEWAY }],
        "headers": visitor_headers(&[]),
        "http2": http2_limits(),
        "path": path_settings(),
        "tls": { "ecdhCurves": ECDH_CURVES },
    });
    if tls13 {
        spec["tls"]["minVersion"] = json!("1.3");
    }
    spec
}

/// The tailnet Gateway's anchor route (on its HTTPS listener) and policy.
pub const TAILNET_ANCHOR: &str = "pyo-tailnet-anchor";

/// The policy on each of Pyo's own tailnet routes (named after it): the
/// idle rate limit services' ts.net routes carry too. So the rate limit
/// filter stays on the tailnet HTTPS chain whether or not services have
/// ts.net routes, and the Tailnet switch never drains Pyo's own names.
pub fn tailnet_own_policy_spec(route: &str) -> Value {
    json!({
        "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": route }],
        "rateLimit": crate::firewall::idle_rate_limit(),
    })
}

/// Pyo's own tailnet names, on the cluster Pyo runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailnetOwn {
    /// "pyo.tail1234.ts.net": the dashboard and API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashboard: Option<String>,
    /// "registry.tail1234.ts.net": the registry's door.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    /// "sandboxes.tail1234.ts.net": sandboxes' web pages, through the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandboxes: Option<String>,
}

/// The Gateway's fixed objects, in pyo-gateway (`servers`:
/// [`tailnet_server_cidrs`]; `certs`: the certificates' Secrets that are
/// there; `own`: Pyo's own names, on the cluster it runs on). Services'
/// tailnet routes come with their other routes (the agent's gateway.rs).
pub fn tailnet_objects(servers: &[String], certs: &[String], own: &TailnetOwn) -> Vec<Value> {
    tailnet_objects_with(servers, certs, own, false)
}

/// [`tailnet_objects`] with the cluster's TLS minimum (`tls13`), and the
/// HTTPS listener's anchor route and policies: the compressors and the
/// rate limit filter stay on its chain whatever routes come and go.
pub fn tailnet_objects_with(servers: &[String], certs: &[String], own: &TailnetOwn, tls13: bool) -> Vec<Value> {
    let meta = |name: &str| json!({ "name": name, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } });
    let mut out = vec![
        json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway", "metadata": meta(TAILNET_GATEWAY), "spec": tailnet_gateway_spec(certs) }),
        tailnet_policy(servers),
        json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "metadata": meta(TAILNET_GATEWAY), "spec": tailnet_client_policy_for(tls13) }),
        json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(TAILNET_REDIRECT), "spec": tailnet_redirect_spec() }),
        json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(TAILNET_ANCHOR), "spec": anchor_route_spec(TAILNET_GATEWAY, Some(TAILNET_HTTPS_SECTION)) }),
        json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "BackendTrafficPolicy", "metadata": meta(TAILNET_ANCHOR), "spec": anchor_policy_spec(TAILNET_GATEWAY) }),
    ];
    for ((name, host, port), hostname) in [
        (TAILNET_DASHBOARD, own.dashboard.as_deref()),
        (TAILNET_REGISTRY, own.registry.as_deref()),
        (TAILNET_SANDBOXES, own.sandboxes.as_deref()),
    ] {
        let Some(hostname) = hostname else { continue };
        out.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "Backend", "metadata": meta(name), "spec": tailnet_backend_spec(host, port) }));
        out.push(json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(name), "spec": tailnet_route_spec(name, hostname) }));
        out.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "BackendTrafficPolicy", "metadata": meta(name), "spec": tailnet_own_policy_spec(name) }));
    }
    out
}

/// The servers' tailnet pods: the agent's tailnet mode (its own image), on
/// every server that runs a proxy, with tailscaled's socket. They report
/// each server's Tailscale (their log), set the Services it hosts (a `Tun`
/// serve entry each, through LocalAPI) and keep Tailscale's certificates in
/// their Secrets ([`tailnet_tls_secret`]). Root in the pod: tailscaled
/// lets only root change its settings. No capabilities, no host network.
pub const TAILNET_DAEMONSET: &str = "pyo-tailnet";
/// tailscaled's socket directory on the servers.
pub const TAILSCALE_SOCKET_DIR: &str = "/var/run/tailscale";
/// tailscaled's drop-in on servers whose k3s runs over the tailnet. A
/// tailscaled restart (an update) makes tailscale0 anew, and flannel, which
/// runs over it, loses its routes to the other servers until k3s restarts.
/// So k3s restarts after tailscaled starts, when k3s runs. tailscaled keeps
/// [`TAILSCALE_SOCKET_DIR`] while it restarts, so the tailnet pods' mount
/// of it keeps the socket. The scripts' `pyo:k3s-tailnet` block writes the
/// same.
pub const TAILSCALED_DROP_IN: &str = "/etc/systemd/system/tailscaled.service.d/pyo-k3s.conf";
pub const TAILSCALED_DROP_IN_TEXT: &str = "# Managed by Pyo: k3s restarts with tailscaled, which keeps its socket folder.
[Service]
RuntimeDirectoryPreserve=yes
ExecStartPost=-/bin/sh -c 'systemctl try-restart --no-block k3s.service k3s-agent.service'
";

pub fn tailnet_daemonset(image: &str) -> Value {
    let labels = json!({ "app.kubernetes.io/name": TAILNET_DAEMONSET, "app.kubernetes.io/managed-by": "pyo" });
    json!({
        "apiVersion": "apps/v1", "kind": "DaemonSet",
        "metadata": { "name": TAILNET_DAEMONSET, "namespace": "pyo-system", "labels": labels },
        "spec": {
            "selector": { "matchLabels": { "app.kubernetes.io/name": TAILNET_DAEMONSET } },
            "updateStrategy": { "type": "RollingUpdate", "rollingUpdate": { "maxUnavailable": "100%" } },
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "serviceAccountName": TAILNET_DAEMONSET,
                    "priorityClassName": SERVER_CRITICAL,
                    "affinity": gateway_affinity(),
                    "tolerations": [{ "key": crate::GPU_RESOURCE, "operator": "Exists", "effect": "NoSchedule" }],
                    "containers": [{
                        "name": "tailnet",
                        "image": image,
                        "args": ["tailnet"],
                        "env": [
                            { "name": "RUST_LOG", "value": "pyo_agent=info" },
                            { "name": "PYO_NODE_NAME", "valueFrom": { "fieldRef": { "fieldPath": "spec.nodeName" } } },
                        ],
                        "resources": { "requests": { "cpu": "5m", "memory": "16Mi" }, "limits": { "memory": "64Mi" } },
                        "securityContext": { "runAsUser": 0, "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"] } },
                        "volumeMounts": [{ "name": "tailscale", "mountPath": TAILSCALE_SOCKET_DIR, "readOnly": true }],
                    }],
                    "volumes": [{ "name": "tailscale", "hostPath": { "path": TAILSCALE_SOCKET_DIR, "type": "Directory" } }],
                },
            },
        },
    })
}

/// The VIP Service's ports: (name, the VIP's port, the listener's).
pub const TAILNET_VIP_PORTS: [(&str, i32, i32); 2] = [
    ("http", 80, TAILNET_HTTP_PORT),
    ("https", 443, TAILNET_HTTPS_PORT),
];

pub fn tailnet_vip_ports() -> Value {
    Value::Array(
        TAILNET_VIP_PORTS
            .iter()
            .map(|(name, port, target)| json!({ "name": name, "port": port, "targetPort": target, "protocol": "TCP" }))
            .collect(),
    )
}

/// The Service that takes the Tailscale Services' VIPs (`addrs`, at least
/// one) to the tailnet listeners on the proxy of the server they reach.
pub fn tailnet_vip_service(addrs: &[String]) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": TAILNET_VIP_SERVICE, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "type": "ClusterIP",
            "externalIPs": addrs,
            "externalTrafficPolicy": "Local",
            "selector": proxy_pods()["matchLabels"],
            "ports": tailnet_vip_ports(),
        },
    })
}

// ── Websites on the servers' Tailscale addresses ────────────────────────────
//
// When a cluster's free domains point at its Tailscale IP
// ("<name>.100.x.y.z.nip.io"), the agent publishes the websites' ports (80
// and 443; 10080 and 10443 in the proxy) on every server's Tailscale
// address that runs a proxy, whether or not the cluster takes public
// traffic: a Service of its own, `TAILNET_WEB_SERVICE`. Like
// `TAILNET_VIP_SERVICE`: externalIPs, externalTrafficPolicy Local, so kube-proxy takes a
// connection straight to the proxy on that server and the proxy sees the
// visitor's own tailnet address: a service's access rules and WAF apply as
// on the internet. The admission policy pins it: this name, these ports,
// the proxies' pods, and Tailscale's addresses only.

/// The agent's Service for websites on the servers' Tailscale addresses.
pub const TAILNET_WEB_SERVICE: &str = "pyo-tailnet-web";
/// Its ports: the websites' (port, the proxy's port).
pub const TAILNET_WEB_PORTS: [(&str, i32, i32); 2] = [("http", 80, 10080), ("https", 443, 10443)];
/// A Tailscale IPv4 address (100.64.0.0/10), as the admission policy checks it.
pub const TAILNET_IPV4_RE: &str = r"^100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])\.(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])$";
/// A Tailscale IPv6 address (fd7a:115c:a1e0::/48).
pub const TAILNET_IPV6_RE: &str = r"^fd7a:115c:a1e0:[0-9a-f:]*$";

/// Its ports, as the API server keeps them (protocol filled in).
pub fn tailnet_web_ports() -> Value {
    Value::Array(
        TAILNET_WEB_PORTS
            .iter()
            .map(|(name, port, target)| json!({ "name": name, "port": port, "targetPort": target, "protocol": "TCP" }))
            .collect(),
    )
}

/// The Service, on these Tailscale addresses (`ips`, at least one).
pub fn tailnet_web_service(ips: &[String]) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": TAILNET_WEB_SERVICE, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "type": "ClusterIP",
            "externalIPs": ips,
            "externalTrafficPolicy": "Local",
            "selector": proxy_pods()["matchLabels"],
            "ports": tailnet_web_ports(),
        },
    })
}

// ── The public IP behind the cloud's NAT ───────────────────────────────────
//
// A cloud server whose public IP the cloud maps to it (1:1 NAT, locate.rs)
// doesn't have that IP itself: a request from the server to it (cert-
// manager's check of its own HTTP-01 answer before Let's Encrypt is asked,
// a service calling another's address) would leave for the cloud's NAT and
// may never come back (clouds don't all send it back in). The agent's
// `PUBLIC_NAT_SERVICE` puts those IPs' ports 80 and 443 on the proxies
// within the cluster, as the internet reaches them from outside: kube-proxy
// takes such a request to a proxy (externalIPs). Nothing from outside
// carries these addresses (the NAT made them the private ones), so this
// changes nothing for visitors. The same Service has the servers' own
// addresses where ServiceLB publishes the gateway (below).

/// The agent's Service for the public IPs behind the cloud's NAT, and for
/// the servers' own addresses ([`visitor_service`]).
pub const PUBLIC_NAT_SERVICE: &str = "pyo-public-nat";
/// An IPv4 address, as the admission policy checks it.
pub const IPV4_RE: &str = r"^((25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])$";
/// An IPv4 address that isn't public: this network, private, tailnet
/// (CGNAT), loopback, link-local, multicast or reserved.
pub const NOT_PUBLIC_IPV4_RE: &str = r"^(0|10|127|22[4-9]|2[3-5][0-9])\.|^169\.254\.|^192\.168\.|^172\.(1[6-9]|2[0-9]|3[01])\.|^100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.";

/// The Service, on these public IPs (`ips`, at least one).
pub fn public_nat_service(ips: &[String]) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": PUBLIC_NAT_SERVICE, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "type": "ClusterIP",
            "externalIPs": ips,
            "externalTrafficPolicy": "Local",
            "selector": proxy_pods()["matchLabels"],
            "ports": tailnet_web_ports(),
        },
    })
}

// ── The visitor's address on every address of a server ─────────────────────
//
// k3s's ServiceLB publishes the gateway with a pod on each server. Only what
// arrives on the address Kubernetes knows a server by skips that pod. On any
// other (a public one next to a Tailscale node address, a second or floating
// one) the pod passes the connection on as its own, and the gateway sees the
// pod's address where the visitor's should be: address rules, rate limits
// and the access log then go by the wrong one. So `PUBLIC_NAT_SERVICE` also
// names the servers' own addresses, with every port the gateway publishes:
// kube-proxy takes what arrives on them straight to the server's gateway
// pod, the visitor's address kept. ServiceLB stays, and answers on what
// this doesn't name.
//
// It's that Service and not one of its own because older agents keep that
// one too: after a rollback they bring it back to what they know, or remove
// it with public traffic off. One they don't know would stay, and keep the
// gateway reachable. The admission policy pins its name, the proxies' pods,
// the gateway's ports and addresses a visitor can arrive on.
//
// Kubernetes deprecated `externalIPs` in 1.36 and warns on each write. The
// plan is off by default in kube-proxy from 1.40 (it can be turned back on)
// and gone from 1.43, both at the earliest: something else has to do this
// before Pyo runs on those.

/// The most addresses and ports it holds (the admission policy's limits).
/// ServiceLB answers on the rest.
pub const VISITOR_MAX_IPS: usize = 1024;
pub const VISITOR_MAX_PORTS: usize = 256;
/// An IPv4 address no visitor arrives on, or that isn't this Service's:
/// this network, loopback, link-local, multicast, reserved, and Tailscale's
/// (those have `TAILNET_WEB_SERVICE` and `TAILNET_VIP_SERVICE`).
pub const NOT_VISITOR_IPV4_RE: &str = r"^(0|127|22[4-9]|2[3-5][0-9])\.|^169\.254\.|^100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.";

/// An IPv4 address a visitor can arrive on, public or private: what the
/// admission policy lets the Service name ([`NOT_VISITOR_IPV4_RE`]).
pub fn visitor_v4(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>().is_ok_and(|a| {
        let [x, y, ..] = a.octets();
        !(x == 0 || a.is_loopback() || a.is_link_local() || x >= 224 || (x == 100 && (64..=127).contains(&y)))
    })
}

/// [`PUBLIC_NAT_SERVICE`] with these addresses and (protocol, public
/// port)s. None without either.
pub fn visitor_service(ips: &[String], ports: &[(String, i32)]) -> Option<Value> {
    if ips.is_empty() || ports.is_empty() {
        return None;
    }
    Some(json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": PUBLIC_NAT_SERVICE, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "type": "ClusterIP",
            "externalIPs": ips.iter().take(VISITOR_MAX_IPS).collect::<Vec<_>>(),
            "externalTrafficPolicy": "Local",
            "selector": proxy_pods()["matchLabels"],
            "ports": gateway_ports(ports).into_iter().take(VISITOR_MAX_PORTS).collect::<Vec<_>>(),
        },
    }))
}

/// Spec fields the API server may fill in on it, besides those it sets.
pub const TAILNET_WEB_DEFAULTED: [&str; 6] = [
    "clusterIP",
    "clusterIPs",
    "ipFamilies",
    "ipFamilyPolicy",
    "sessionAffinity",
    "internalTrafficPolicy",
];

/// How long a request to a service's domains may take, start to end of its
/// response, unless the service sets its own (`requestTimeout`): Envoy's
/// own default is 15 seconds, too short for long polls and slow pages.
pub const REQUEST_TIMEOUT_SECS: u32 = 300;
/// The longest request timeout a service may set (0 is no limit).
pub const MAX_REQUEST_TIMEOUT_SECS: u32 = 3600;

/// A service's request timeout as its routes have it (Gateway API
/// `timeouts.request`): "300s", or "0s" for no limit.
pub fn request_timeout(secs: Option<u32>) -> String {
    format!(
        "{}s",
        secs.unwrap_or(REQUEST_TIMEOUT_SECS)
            .min(MAX_REQUEST_TIMEOUT_SECS)
    )
}

/// How long a WebSocket or another long stream may stay quiet on a public
/// website before the proxy closes it (Envoy's own default is 5 minutes).
pub const STREAM_IDLE_TIMEOUT: &str = "1h";
/// [`STREAM_IDLE_TIMEOUT`] in seconds: the cluster's idle timeout default
/// until someone changes it. Routes carry none then.
pub const IDLE_TIMEOUT_SECS: u32 = 3600;
/// The shortest and longest idle timeout a cluster may set (1 minute, 24
/// hours), as the admission policy holds the agent to.
pub const MIN_IDLE_TIMEOUT_SECS: u32 = 60;
pub const MAX_IDLE_TIMEOUT_SECS: u32 = 86_400;

/// A route's idle timeout (BackendTrafficPolicy `timeout`): Envoy's route
/// `idle_timeout`, which wins over the client policy's 1 hour. Routes only,
/// so changing it never drains a listener. None: the client policy's.
pub fn route_idle_timeout(secs: Option<u32>) -> Option<Value> {
    let s = secs?.clamp(MIN_IDLE_TIMEOUT_SECS, MAX_IDLE_TIMEOUT_SECS);
    Some(json!({ "http": { "streamIdleTimeout": format!("{s}s") } }))
}

/// How the proxies place a website's visitor, for the client policies,
/// and the websites' listener settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WebSettings {
    /// HTTPS requires the CDN's client certificate.
    pub origin_pull: bool,
    /// A PROXY protocol header is read when one is sent.
    pub proxy_protocol: bool,
    /// HTTPS also answers HTTP/3 (QUIC on UDP 443).
    pub http3: bool,
    /// HTTPS accepts TLS 1.3 only (else 1.2 and 1.3, Envoy Gateway's own).
    pub tls13: bool,
}

/// The TLS minimums a cluster may set, as the API takes them.
pub const TLS_MIN_VERSIONS: [&str; 2] = ["1.2", "1.3"];

// ── Compression ─────────────────────────────────────────────────────────────
//
// On a cluster with compression on, every HTTPS route of a service carries
// these compressors on its BackendTrafficPolicy (Zstd, then Brotli, then
// Gzip: the one the client accepts first in that order). Envoy Gateway puts
// the compressor filters on a filter chain while one route there
// compresses, and builds them from the first such route, so every route
// lists the same three in the same order, each with its type's own object
// (without it Envoy Gateway v1.9.3 drops the entry silently,
// `buildCompression`). One route per HTTPS Gateway always compresses (the
// anchor, below): the filters are then always on every chain, and turning
// compression on or off changes routes only. Plain HTTP on :80 isn't
// compressed.

/// The compressors, as every compressing route lists them.
pub fn compressors() -> Value {
    json!([
        { "type": "Zstd", "zstd": {} },
        { "type": "Brotli", "brotli": {} },
        { "type": "Gzip", "gzip": {} },
    ])
}

/// The path the anchor routes answer, with 404.
pub const ANCHOR_PATH: &str = "/.well-known/pyo/anchor";
/// The HTTPRouteFilter the anchor routes answer with: a 404, no backend.
pub const NOT_FOUND_FILTER: &str = "pyo-not-found";

pub fn not_found_filter_spec() -> Value {
    json!({ "directResponse": { "statusCode": 404 } })
}

pub fn not_found_filter() -> Value {
    json!({
        "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "HTTPRouteFilter",
        "metadata": { "name": NOT_FOUND_FILTER, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": not_found_filter_spec(),
    })
}

/// A route filter that answers with [`NOT_FOUND_FILTER`].
pub fn not_found_ref() -> Value {
    json!({ "group": "gateway.envoyproxy.io", "kind": "HTTPRouteFilter", "name": NOT_FOUND_FILTER })
}

/// An HTTPS Gateway's anchor route and its policy: `<gateway>-anchor`.
pub fn anchor_name(gateway: &str) -> String {
    format!("{gateway}-anchor")
}

/// The anchor's route on a Gateway (all its listeners, or `section`): no
/// hostnames, one exact path, answered with [`NOT_FOUND_FILTER`]. No
/// backend, so it's no way around a service's firewall.
pub fn anchor_route_spec(gateway: &str, section: Option<&str>) -> Value {
    let mut parent = json!({ "name": gateway });
    if let Some(s) = section {
        parent["sectionName"] = json!(s);
    }
    json!({
        "parentRefs": [parent],
        "rules": [{
            "matches": [{ "path": { "type": "Exact", "value": ANCHOR_PATH } }],
            "filters": [{ "type": "ExtensionRef", "extensionRef": not_found_ref() }],
        }],
    })
}

/// The anchor's BackendTrafficPolicy: the compressors, and the idle rate
/// limit every website route carries (so the rate limit filter is always
/// on its chains too).
pub fn anchor_policy_spec(gateway: &str) -> Value {
    json!({
        "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": anchor_name(gateway) }],
        "rateLimit": crate::firewall::idle_rate_limit(),
        "compressor": compressors(),
    })
}

/// The country the anchors' firewall rule names. ZZ is a code ISO leaves
/// to users: no GeoIP database places anyone there.
pub const ANCHOR_COUNTRY: &str = "ZZ";

/// The anchor's SecurityPolicy: one country rule that allows, where
/// everyone is allowed anyway, so it changes nothing a visitor sees.
/// Envoy Gateway puts its geoip filter on a filter chain only while a
/// route there has a country rule, and a chain whose filters change drops
/// its open connections. With this rule on the anchor, the filter is
/// always on the anchor's chains, and a service's first or last country
/// rule changes only its routes. Envoy Gateway v1.9.3 has no way to turn
/// the filter off per route: it looks up the address of every request on
/// those chains (about 2 µs of a proxy's CPU when the address is in the
/// database, measured with Envoy v1.39.5).
///
/// A listener that reads the visitor from X-Forwarded-For (behind a CDN,
/// through the tunnel) takes no GeoIP country rule in Envoy Gateway
/// v1.9.3: there this policy is refused for that listener, the anchor's
/// path answers 500 instead of 404, and its chain gets no geoip filter.
/// Services' country rules there match Cloudflare's header instead
/// (firewall.rs `COUNTRY_HEADER`), which needs no filter.
pub fn anchor_security_spec(gateway: &str) -> Value {
    json!({
        "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": anchor_name(gateway) }],
        "authorization": {
            "defaultAction": "Allow",
            "rules": [{ "name": "geoip", "action": "Allow", "principal": { "clientIPGeoLocations": [{ "country": ANCHOR_COUNTRY }] } }],
        },
    })
}

/// The shared :80 listener's anchor (route and SecurityPolicy): every
/// service's plain HTTP routes are on its one filter chain, so the geoip
/// filter stays there whichever services have country rules.
pub const HTTP_ANCHOR: &str = "pyo-anchor";

/// The shared :80 listener's anchor route and its SecurityPolicy
/// ([`anchor_security_spec`]). No compression there, so no
/// BackendTrafficPolicy.
pub fn http_anchor_objects() -> Vec<Value> {
    let meta = json!({ "name": HTTP_ANCHOR, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } });
    vec![
        json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta, "spec": anchor_route_spec(HTTP_GATEWAY, Some("http")) }),
        json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "SecurityPolicy", "metadata": meta, "spec": anchor_security_spec(HTTP_GATEWAY) }),
    ]
}

/// A website route's BackendTrafficPolicy with the cluster's compression
/// and idle timeout added to what it has.
pub fn with_route_settings(mut spec: Value, compression: bool, idle_timeout: Option<u32>) -> Value {
    if compression {
        spec["compressor"] = compressors();
    }
    if let Some(t) = route_idle_timeout(idle_timeout) {
        spec["timeout"] = t;
    }
    spec
}

/// Request headers that name the visitor's address and that CDNs set
/// themselves, replacing whatever the visitor sent: Cloudflare's
/// (CF-Connecting-IP, and CF-Connecting-IPv6 next to its pseudo IPv4),
/// True-Client-IP (Akamai's, and Cloudflare Enterprise's), Fastly's.
pub const CDN_VISITOR_HEADERS: [&str; 4] = [
    "cf-connecting-ip",
    "cf-connecting-ipv6",
    "true-client-ip",
    "fastly-client-ip",
];

/// Request headers that name the visitor's address (or, for Forwarded, its
/// address, host and scheme) and that neither Pyo's proxies nor a CDN in
/// front set. Whatever is there is the client's own claim.
pub const OTHER_VISITOR_HEADERS: [&str; 3] = ["x-real-ip", "x-client-ip", "forwarded"];

/// The visitor headers a CDN a website is behind (`Firewall::behind`) sets
/// itself on every request it passes on.
pub fn cdn_own_headers(cdn: &str) -> &'static [&'static str] {
    match cdn {
        // The tunnel's connectors pass on what Cloudflare set.
        "cloudflare" | TUNNEL_CDN => &["cf-connecting-ip", "cf-connecting-ipv6"],
        _ => &[],
    }
}

/// The start of the request headers Envoy Gateway's own filters set and
/// its authorization reads (`x-eg-internal-geoip-country` and the rest of
/// the GeoIP lookup's). Its GeoIP filter writes one only when the lookup
/// finds a value, so a client's own would decide a country rule for an
/// address the database doesn't have. Envoy Gateway removes them only
/// before the request goes on, after its authorization.
pub const INTERNAL_HEADER_PREFIX: &str = "x-eg-internal-";

/// The proxies' header settings: every visitor header but `kept` is
/// removed from requests as they come in ([`CDN_VISITOR_HEADERS`],
/// [`OTHER_VISITOR_HEADERS`]), so neither Pyo's API nor a service behind
/// the proxies sees an address a client made up. A proxy only takes such a
/// header from a CDN that is the only one who can connect (origin pull, or
/// a service behind it). X-Forwarded-For stays: the proxies append the
/// address they saw, and Pyo reads it right to left. Every header Envoy
/// Gateway keeps for itself ([`INTERNAL_HEADER_PREFIX`]) is removed too,
/// on every listener, before any HTTP filter runs (Envoy's early header
/// mutation, part of the listener, so no route changes it). A header with
/// an underscore in its name is dropped ([`UNDERSCORE_HEADERS`]).
pub fn visitor_headers(kept: &[&str]) -> Value {
    let remove: Vec<&str> = CDN_VISITOR_HEADERS
        .iter()
        .chain(OTHER_VISITOR_HEADERS.iter())
        .filter(|h| !kept.contains(h))
        .copied()
        .collect();
    json!({
        "earlyRequestHeaders": {
            "remove": remove,
            "removeOnMatch": [{ "type": "Prefix", "value": INTERNAL_HEADER_PREFIX }],
        },
        "withUnderscoresAction": UNDERSCORE_HEADERS,
    })
}

/// What the proxies do with a request header whose name has an
/// underscore: drop it and serve the request. Proxies and frameworks
/// treat `x_user` and `x-user` as the same header in different ways, so
/// a client could slip one past a rule that checks the other. Envoy
/// Gateway's default refuses the whole request (400).
pub const UNDERSCORE_HEADERS: &str = "DropHeader";

/// The key exchange groups HTTPS offers, in order: the post-quantum
/// hybrid first, then Envoy's own default (X25519, P-256), so a client
/// without the hybrid still connects. HTTP/3 doesn't read this: Envoy's
/// QUIC handshake uses BoringSSL's own list, which already starts with
/// X25519MLKEM768.
pub const ECDH_CURVES: [&str; 3] = ["X25519MLKEM768", "X25519", "P-256"];

/// HTTP/2 limits per connection: 100 streams at once, a 64 KiB window per
/// stream and 1 MiB per connection (Envoy's edge values). Envoy Gateway
/// uses the same when none are set. Written out so they're pinned.
pub fn http2_limits() -> Value {
    json!({ "maxConcurrentStreams": 100, "initialStreamWindowSize": "64Ki", "initialConnectionWindowSize": "1Mi" })
}

/// Path handling: `//` merges into `/`, and a path with an escaped slash
/// (`%2F`) is redirected to its unescaped form, so a route matches the
/// path the backend sees. Envoy Gateway's default, written out so it's
/// pinned.
pub fn path_settings() -> Value {
    json!({ "escapedSlashesAction": "UnescapeAndRedirect", "disableMergeSlashes": false })
}

/// Client traffic policies, on every Pyo Gateway: the visitor is the
/// connection's address (or, with `proxy_protocol`, a PROXY protocol
/// header's when one is sent; plain connections still work), never
/// X-Forwarded-For. Nothing sits in front of the proxies that adds that
/// header: ServiceLB and the tailnet Services hand them the visitor's own
/// connection, so whoever could send it there (a tailnet device, a machine
/// on the servers' network, a connection ServiceLB passed on from its pod)
/// would pick any address past the firewall's address rules, rate limits
/// and analytics. Country rules need it this way too. On HTTPS, with origin
/// pull on, a client certificate from the CDN's CAs (ConfigMap
/// `cdn-origin-pull`). Each connection's buffer is [`WAF_BODY_LIMIT`]: the
/// part of a body block mode's WAF inspects before the request goes on. Its
/// other setting is written out as Envoy Gateway's CRD defaults it, so the
/// stored spec is exactly one the admission policy lists. A WebSocket or a
/// stream stays open while quiet for [`STREAM_IDLE_TIMEOUT`]. Headers that
/// name the visitor are removed ([`visitor_headers`]), except a CDN's own
/// on HTTPS with origin pull on, where only the CDN gets through. HTTP/2
/// limits ([`http2_limits`]) and path handling ([`path_settings`]) on
/// every listener, and on HTTPS the key exchange groups ([`ECDH_CURVES`]).
pub fn client_policy_spec(https: bool, w: WebSettings) -> Value {
    let (origin_pull, proxy_protocol) = (w.origin_pull, w.proxy_protocol);
    let kept: &[&str] = if https && origin_pull {
        &CDN_VISITOR_HEADERS
    } else {
        &[]
    };
    let mut spec = json!({
        "targetSelectors": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "matchLabels": { GATEWAY_LABEL: if https { "https" } else { "http" } } }],
        "clientIPDetection": { "directSourceIP": {} },
        "connection": { "bufferLimit": WAF_BODY_LIMIT, "maxAcceptPerSocketEvent": 1 },
        "headers": visitor_headers(kept),
        "http2": http2_limits(),
        "path": path_settings(),
        "timeout": { "http": { "streamIdleTimeout": STREAM_IDLE_TIMEOUT } },
    });
    // The key exchange groups: every HTTPS filter chain changes, so every
    // HTTPS connection drains once when this first lands.
    if https {
        spec["tls"] = json!({ "ecdhCurves": ECDH_CURVES });
    }
    if https && origin_pull {
        spec["tls"]["clientValidation"] = json!({ "caCertificateRefs": [{ "group": "", "kind": "ConfigMap", "name": ORIGIN_PULL_SECRET }] });
    }
    // TLS 1.3 only: every HTTPS filter chain changes, so every HTTPS
    // connection drains once when it's saved. 1.2 is Envoy Gateway's
    // default, left unwritten so the policies stay as they were.
    if https && w.tls13 {
        spec["tls"]["minVersion"] = json!("1.3");
    }
    // HTTP/3: a QUIC listener on UDP 443 next to the TCP ones, and alt-svc
    // on the routes. The TCP filter chains don't change.
    if https && w.http3 {
        spec["http3"] = json!({});
    }
    if proxy_protocol {
        spec["proxyProtocol"] = json!({ "optional": true });
    }
    spec
}

pub fn client_policy(https: bool, w: WebSettings) -> Value {
    json!({
        "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy",
        "metadata": { "name": if https { "pyo-https" } else { "pyo-http" }, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": client_policy_spec(https, w),
    })
}

/// Label on a service's client policy for its HTTPS behind a CDN: the CDN's
/// name. The agent rewrites these when the websites' settings change.
pub const CDN_LABEL: &str = "pyo.dev/cdn";

/// The most CDN ranges a service's HTTPS trusts, and the widest one
/// (prefix lengths), as the admission policy holds the agent to.
pub const MAX_TRUSTED_CIDRS: usize = 128;
pub const MIN_TRUSTED_V4_PREFIX: u8 = 8;
pub const MIN_TRUSTED_V6_PREFIX: u8 = 24;
/// A trusted IPv4 range, /8 to /32 ([`MIN_TRUSTED_V4_PREFIX`]).
pub const TRUSTED_V4_RE: &str = r"^([0-9]{1,3}\.){3}[0-9]{1,3}/([89]|[12][0-9]|3[0-2])$";
/// A trusted IPv6 range, /24 to /128 ([`MIN_TRUSTED_V6_PREFIX`]).
pub const TRUSTED_V6_RE: &str = r"^[0-9a-fA-F:]+/(2[4-9]|[3-9][0-9]|1[01][0-9]|12[0-8])$";

/// A service's client policy for its HTTPS listeners (`sections` of its
/// Gateway `gateway`) behind a CDN: as [`client_policy_spec`] (which it
/// overrides on those listeners only: a listener's own policy wins over
/// one for every Gateway), except that the visitor is read from
/// X-Forwarded-For, and only on connections from the CDN's ranges
/// (`trusted`): the last address there that isn't the CDN's, the one the
/// CDN appended. Any other connection is its own address, whatever it
/// sends. Envoy's custom header detection (CF-Connecting-IP) would trust
/// the header from anyone, so it's never used. The CDN's own visitor
/// headers pass ([`cdn_own_headers`]): the firewall's gate lets only the
/// CDN's requests through. Every other one is removed.
pub fn cdn_client_policy_spec(
    cdn: &str,
    gateway: &str,
    sections: &[String],
    w: WebSettings,
    trusted: &[String],
) -> Value {
    let mut spec = client_policy_spec(true, w);
    if let Some(m) = spec.as_object_mut() {
        m.remove("targetSelectors");
    }
    spec["targetRefs"] = json!(
        sections
            .iter()
            .map(|s| json!({ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": gateway, "sectionName": s }))
            .collect::<Vec<_>>()
    );
    spec["clientIPDetection"] = json!({ "xForwardedFor": { "trustedCIDRs": trusted } });
    spec["headers"] = visitor_headers(cdn_own_headers(cdn));
    spec
}

/// A client policy's spec as the release before wrote it, without the
/// listener hardening: no key exchange groups ([`ECDH_CURVES`]), HTTP/2
/// limits, path handling or underscore rule. That's what an install whose
/// admission policy is older lists, until the cluster is refreshed. None
/// when there's nothing to leave out (a port's policy, or one already so).
pub fn client_policy_before_hardening(spec: &Value) -> Option<Value> {
    let mut older = spec.clone();
    let m = older.as_object_mut()?;
    let mut changed = m.remove("http2").is_some();
    changed |= m.remove("path").is_some();
    if let Some(tls) = m.get_mut("tls").and_then(Value::as_object_mut) {
        changed |= tls.remove("ecdhCurves").is_some();
        if tls.is_empty() {
            m.remove("tls");
        }
    }
    if let Some(headers) = m.get_mut("headers").and_then(Value::as_object_mut) {
        changed |= headers.remove("withUnderscoresAction").is_some();
    }
    changed.then_some(older)
}

/// Every client policy spec the agent may write (the admission policy's list).
pub fn client_policy_variants(https: bool) -> Vec<Value> {
    let mut v = vec![];
    let both = |on: bool| [false, true].into_iter().filter(move |x| on || !x);
    for origin_pull in both(https) {
        for proxy_protocol in [false, true] {
            for http3 in both(https) {
                for tls13 in both(https) {
                    v.push(client_policy_spec(
                        https,
                        WebSettings {
                            origin_pull,
                            proxy_protocol,
                            http3,
                            tls13,
                        },
                    ));
                }
            }
        }
    }
    v
}

/// Label value on a service's Gateway for its public TCP and UDP ports.
pub const L4_GATEWAY: &str = "ports";

/// The most addresses one port's IP rule holds.
pub const MAX_IP_FILTER: usize = 100;

/// NVIDIA's device plugin, run on GPU servers.
pub const DEVICE_PLUGIN_IMAGE: &str = "nvcr.io/nvidia/k8s-device-plugin:v0.20.1";

/// k3s's CoreDNS Deployment in kube-system. With two or more servers the
/// agent runs 2 of it (its scale only: k3s's manifest already spreads them
/// one per server and leaves the count alone), with this budget.
pub const COREDNS: &str = "coredns";
pub const COREDNS_BUDGET: &str = "pyo-coredns";

/// The disruption budget that keeps one CoreDNS up while a server drains.
/// A pod that isn't ready (on a frozen server) never holds a drain up.
pub fn coredns_budget() -> Value {
    json!({
        "apiVersion": "policy/v1", "kind": "PodDisruptionBudget",
        "metadata": { "name": COREDNS_BUDGET, "namespace": "kube-system", "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "minAvailable": 1,
            "selector": { "matchLabels": { "k8s-app": "kube-dns" } },
            "unhealthyPodEvictionPolicy": "AlwaysAllow",
        },
    })
}

/// cert-manager's chart values. Gateway API: Let's Encrypt's HTTP
/// challenge goes through the proxy. Owner references: a Certificate owns
/// its Secret, so the Secret goes when the Certificate is deleted (a
/// deleted service's in `pyo-gateway`, a deleted MySQL database's in
/// `pyo-databases`); without it cert-manager keeps every one.
pub const CERT_MANAGER_VALUES: &str = "crds:
  enabled: true
enableCertificateOwnerRef: true
config:
  apiVersion: controller.config.cert-manager.io/v1alpha1
  kind: ControllerConfiguration
  enableGatewayAPI: true
";

/// The HelmChart that installs cert-manager, with its CRDs.
pub fn cert_manager_chart() -> Value {
    json!({
        "apiVersion": "helm.cattle.io/v1", "kind": "HelmChart",
        "metadata": { "name": "cert-manager", "namespace": "kube-system", "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "repo": "https://charts.jetstack.io", "chart": "cert-manager", "version": CERT_MANAGER_VERSION,
            "targetNamespace": "cert-manager", "createNamespace": true,
            "valuesContent": CERT_MANAGER_VALUES,
        },
    })
}

/// The two ClusterIssuers: Let's Encrypt over HTTP-01 through the gateway, and
/// self-signed for private domains. (name, spec)
pub fn cluster_issuers() -> [(&'static str, Value); 2] {
    [
        (
            "pyo-letsencrypt",
            json!({ "acme": {
                "server": "https://acme-v02.api.letsencrypt.org/directory",
                "privateKeySecretRef": { "name": "pyo-letsencrypt-account" },
                "solvers": [{ "http01": { "gatewayHTTPRoute": { "parentRefs": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": HTTP_GATEWAY, "namespace": GATEWAY_NS, "sectionName": "http" }] } } }],
            } }),
        ),
        ("pyo-selfsigned", json!({ "selfSigned": {} })),
    ]
}

/// The CDN's CA certificates (a ConfigMap in `pyo-gateway`) the HTTPS
/// listeners check client certificates against, with origin pull on.
pub const ORIGIN_PULL_SECRET: &str = "cdn-origin-pull";

/// The GPU RuntimeClass's scheduling: only GPU servers.
pub fn gpu_runtime_scheduling() -> Value {
    json!({ "nodeSelector": { crate::GPU_LABEL: "nvidia" } })
}

/// A JSON value as a CEL literal, to compare an object's fields with.
pub fn cel_literal(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let mut out = String::from("'");
            for c in s.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\'' => out.push_str("\\'"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c => out.push(c),
                }
            }
            out.push('\'');
            out
        }
        // dyn(): CEL's maps and lists hold one type, and these mix them.
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(|v| format!("dyn({})", cel_literal(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{}: dyn({})", cel_literal(&json!(k)), cel_literal(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

// ── Cloudflare Tunnel ──────────────────────────────────────────────────────
//
// A cluster's websites through Cloudflare with no open ports
// (docs/cloudflare-tunnel.md). The agent runs the connector (cloudflared)
// in pyo-system with the tunnel's token, and points it at
// `TUNNEL_ORIGIN_SERVICE`, its own Service in front of the proxies'
// HTTPS listener. Tunnel domains' listeners trust X-Forwarded-For only from
// the connector's pods (a client policy labelled [`TUNNEL_CDN`]).

/// cloudflared 2026.12.0, as a hosted Pyo runs it, from Docker Hub by digest
/// (deploy/mirrors.txt). Renovate keeps it current.
pub const CLOUDFLARED_IMAGE: &str = "docker.io/cloudflare/cloudflared:2026.12.0@sha256:cfe98613e211b393c5dd7dfd7adc4d302a16d87d7601b5f193edf343cc1e0254";
/// The connector's Deployment, Secret and disruption budget in pyo-system.
pub const TUNNEL_NAME: &str = "pyo-tunnel";
/// The label on its pods (and the selector).
pub const TUNNEL_APP: &str = "pyo-tunnel";
/// The Secret's label with the tunnel id its token is for.
pub const TUNNEL_ID_LABEL: &str = "pyo.dev/tunnel-id";
/// The Secret's key with the token.
pub const TUNNEL_TOKEN_KEY: &str = "token";
/// The connector's pod template annotation with [`tunnel_token_hash`]:
/// cloudflared reads its token only when it starts, so a new token changes
/// the Deployment and its pods restart with it.
pub const TUNNEL_TOKEN_HASH_ANNOTATION: &str = "pyo.dev/token-hash";
/// The connector's init container: `pyo-agent tunnel-gate`, on the agent's
/// image. It asks the agent, through [`TUNNEL_GATE_SERVICE`], whether the
/// tunnel listeners trust its pod's addresses yet (`POD_IPS`).
pub const TUNNEL_GATE: &str = "tunnel-gate";
/// The gate's protocol: its question to the agent and the answer. Bump it
/// when either changes, so connectors whose gate runs an older agent image
/// get the new one (the agent otherwise keeps the gate's image, see
/// [`TUNNEL_TEMPLATE_ANNOTATION`]). On the pod template.
pub const TUNNEL_GATE_VERSION_ANNOTATION: &str = "pyo.dev/tunnel-gate-version";
pub const TUNNEL_GATE_VERSION: &str = "1";
/// The pod template's hash with the gate's image left out
/// ([`tunnel_template_hash`]). The agent keeps the gate image the
/// connector already runs while this stays the same, so a new agent image
/// alone never restarts the connector.
pub const TUNNEL_TEMPLATE_ANNOTATION: &str = "pyo.dev/tunnel-template";
/// The agent's Service for the gate's question, in pyo-system, its port
/// (the agent's own, apart from Vector's relay) and the path asked.
pub const TUNNEL_GATE_SERVICE: &str = "pyo-tunnel-gate";
pub const TUNNEL_GATE_PORT: u16 = 8092;
pub const TUNNEL_GATE_PATH: &str = "/tunnel/trusted";
/// The agent's pods, as its Deployment labels them (the connect command's
/// manifest).
pub const AGENT_APP: &str = "pyo-agent";
/// The longest a new connector waits for its address to be trusted. Then
/// it starts anyway, so an agent that's down never holds the tunnel back.
pub const TUNNEL_GATE_SECONDS: u64 = 120;
/// How long cloudflared lets requests finish after it stopped taking new
/// ones (it leaves Cloudflare's edge at once), and the pod's whole stop.
pub const TUNNEL_GRACE_SECONDS: i64 = 20;
pub const TUNNEL_STOP_SECONDS: i64 = 35;
/// Connectors: two, spread across servers where it can.
pub const TUNNEL_REPLICAS: i32 = 2;
/// Where cloudflared serves `/ready` (nothing reaches it: pyo-system
/// denies ingress).
pub const TUNNEL_METRICS_PORT: i32 = 2000;
/// The Service cloudflared sends requests to: the proxies' HTTPS.
pub const TUNNEL_ORIGIN_SERVICE: &str = "pyo-tunnel-origin";
/// The label on a service's client policy for its tunnel listeners
/// ([`CDN_LABEL`]): not a CDN users pick (`firewall::BEHIND`).
pub const TUNNEL_CDN: &str = "tunnel";
/// The Service that keeps public TCP and UDP ports on the servers in
/// tunnel mode, when the proxies' own Service isn't published.
pub const PUBLIC_PORTS_SERVICE: &str = "pyo-public-ports";

/// The Secret's key with cloudflared's local config
/// ([`tunnel_local_config`]), and where the connector reads it. Only this
/// key is mounted, never the token.
pub const TUNNEL_CONFIG_KEY: &str = "config.yml";
pub const TUNNEL_CONFIG_DIR: &str = "/etc/pyo-tunnel";
/// The connector's pod template annotation with the local config's hash:
/// cloudflared reads it only when it starts.
pub const TUNNEL_CONFIG_HASH_ANNOTATION: &str = "pyo.dev/tunnel-config";

/// Where cloudflared sends requests: [`TUNNEL_ORIGIN_SERVICE`]'s HTTPS.
pub fn tunnel_origin_url() -> String {
    format!("https://{TUNNEL_ORIGIN_SERVICE}.{GATEWAY_NS}.svc.cluster.local:443")
}

/// cloudflared's local config: every request to Pyo Gateway, as Pyo's
/// routes at Cloudflare send each tunnel domain (the visitor's host as SNI).
///
/// A connector started with the token alone answers 503 to every request
/// until Cloudflare sends it the tunnel's routes, a moment after it
/// connects, and Cloudflare sends it visitors from the moment it connects.
/// With this config it serves them from the start. Cloudflare's routes
/// replace it as soon as they arrive (any version of them is newer than a
/// local config's), so a name with no route of its own still gets
/// Cloudflare's 404 from then on. Durations as text: a bare number would
/// read as nanoseconds.
pub fn tunnel_local_config() -> String {
    format!(
        "# Pyo's routes until Cloudflare's arrive (docs/cloudflare-tunnel.md §7.2).\n\
         ingress:\n  \
           - service: {}\n    \
             originRequest:\n      \
               matchSNItoHost: true\n      \
               connectTimeout: 10s\n      \
               keepAliveTimeout: 90s\n",
        tunnel_origin_url()
    )
}

/// The connector's token, labelled with its tunnel, and its local config.
pub fn tunnel_secret(tunnel_id: &str, token: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": { "name": TUNNEL_NAME, "namespace": crate::rbac::NS, "labels": { "app.kubernetes.io/managed-by": "pyo", TUNNEL_ID_LABEL: tunnel_id } },
        "type": "Opaque",
        "stringData": { TUNNEL_TOKEN_KEY: token, TUNNEL_CONFIG_KEY: tunnel_local_config() },
    })
}

/// A token's hash for [`TUNNEL_TOKEN_HASH_ANNOTATION`]: the first 16 hex
/// digits of its SHA-256, never the token.
pub fn tunnel_token_hash(token: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(token.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The Service [`TUNNEL_GATE`] asks the agent through: inside the cluster
/// only. On the cluster Pyo runs on, only the connectors' pods reach it
/// (deploy/k8s/platform.yaml, the agent's network policy).
pub fn tunnel_gate_service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": TUNNEL_GATE_SERVICE, "namespace": crate::rbac::NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "type": "ClusterIP",
            "selector": { "app.kubernetes.io/name": AGENT_APP },
            "ports": [{ "name": "gate", "port": TUNNEL_GATE_PORT, "targetPort": TUNNEL_GATE_PORT, "protocol": "TCP" }],
        },
    })
}

/// Where [`TUNNEL_GATE`] asks: the Service's name and port.
pub fn tunnel_gate_address() -> String {
    format!(
        "{TUNNEL_GATE_SERVICE}.{}.svc.cluster.local:{TUNNEL_GATE_PORT}",
        crate::rbac::NS
    )
}

/// The connector: cloudflared over HTTP/2 (QUIC is often blocked, and its
/// fallback is slow enough that the probe restarts it first), non-root,
/// read only, no capabilities. Never on build-only servers, spread across
/// servers where it can be. `token_hash` is [`tunnel_token_hash`] of the
/// token in its Secret.
///
/// Before cloudflared starts, [`TUNNEL_GATE`] (on `gate_image`, an agent
/// image: the one the connector already runs, or the agent's own) waits until the tunnel listeners trust the pod's
/// addresses, so Cloudflare never sends it a request the gateway would
/// refuse. Without `gate_image` (an agent that can't tell its own image)
/// there's no gate. Neither container gets a service account token.
///
/// It starts with [`tunnel_local_config`] (the Secret's
/// [`TUNNEL_CONFIG_KEY`] only, read only), so it serves visitors before
/// Cloudflare's routes reach it.
///
/// On stop, cloudflared leaves Cloudflare's edge at once and lets requests
/// finish for [`TUNNEL_GRACE_SECONDS`], inside the pod's
/// [`TUNNEL_STOP_SECONDS`].
pub fn tunnel_deployment(image: &str, gate_image: Option<&str>, token_hash: &str) -> Value {
    let app = json!({ "app.kubernetes.io/name": TUNNEL_APP });
    let locked = json!({ "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"] } });
    let probe = json!({ "httpGet": { "path": "/ready", "port": TUNNEL_METRICS_PORT } });
    let mut deployment = json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": { "name": TUNNEL_NAME, "namespace": crate::rbac::NS, "labels": { "app.kubernetes.io/name": TUNNEL_APP, "app.kubernetes.io/managed-by": "pyo" } },
        "spec": {
            "replicas": TUNNEL_REPLICAS,
            "selector": { "matchLabels": app },
            "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxSurge": 1, "maxUnavailable": 0 } },
            "template": {
                "metadata": { "labels": app, "annotations": {
                    TUNNEL_TOKEN_HASH_ANNOTATION: token_hash,
                    TUNNEL_CONFIG_HASH_ANNOTATION: tunnel_token_hash(&tunnel_local_config()),
                } },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": TUNNEL_STOP_SECONDS,
                    "affinity": gateway_affinity(),
                    "topologySpreadConstraints": [{ "maxSkew": 1, "topologyKey": "kubernetes.io/hostname", "whenUnsatisfiable": "ScheduleAnyway", "labelSelector": { "matchLabels": app } }],
                    "securityContext": { "runAsNonRoot": true, "runAsUser": 65532, "seccompProfile": { "type": "RuntimeDefault" } },
                    "volumes": [{ "name": "config", "secret": {
                        "secretName": TUNNEL_NAME, "defaultMode": 0o444,
                        "items": [{ "key": TUNNEL_CONFIG_KEY, "path": TUNNEL_CONFIG_KEY }],
                    } }],
                    "containers": [{
                        "name": "cloudflared",
                        "image": image,
                        // --grace-period and --config are the tunnel command's own: before `run`.
                        "args": ["tunnel", "--no-autoupdate", "--protocol", "http2", "--grace-period", format!("{TUNNEL_GRACE_SECONDS}s"), "--metrics", format!("0.0.0.0:{TUNNEL_METRICS_PORT}"), "--loglevel", "info",
                                 "--config", format!("{TUNNEL_CONFIG_DIR}/{TUNNEL_CONFIG_KEY}"), "run"],
                        "volumeMounts": [{ "name": "config", "mountPath": TUNNEL_CONFIG_DIR, "readOnly": true }],
                        "env": [{ "name": "TUNNEL_TOKEN", "valueFrom": { "secretKeyRef": { "name": TUNNEL_NAME, "key": TUNNEL_TOKEN_KEY } } }],
                        "readinessProbe": { "httpGet": probe["httpGet"], "periodSeconds": 10 },
                        "livenessProbe": { "httpGet": probe["httpGet"], "initialDelaySeconds": 60, "periodSeconds": 30, "failureThreshold": 6 },
                        "resources": { "requests": { "cpu": "10m", "memory": "32Mi" }, "limits": { "memory": "128Mi" } },
                        "securityContext": locked,
                    }],
                },
            },
        },
    });
    if let Some(gate_image) = gate_image {
        deployment["spec"]["template"]["spec"]["initContainers"] = json!([{
            "name": TUNNEL_GATE,
            "image": gate_image,
            "args": [TUNNEL_GATE],
            "env": [
                { "name": "RUST_LOG", "value": "pyo_agent=info" },
                { "name": "POD_IPS", "valueFrom": { "fieldRef": { "fieldPath": "status.podIPs" } } },
            ],
            "resources": { "requests": { "cpu": "5m", "memory": "16Mi" }, "limits": { "memory": "64Mi" } },
            "securityContext": locked,
        }]);
        deployment["spec"]["template"]["metadata"]["annotations"][TUNNEL_GATE_VERSION_ANNOTATION] =
            json!(TUNNEL_GATE_VERSION);
    }
    let hash = tunnel_template_hash(&deployment);
    deployment["spec"]["template"]["metadata"]["annotations"][TUNNEL_TEMPLATE_ANNOTATION] = json!(hash);
    deployment
}

/// The hash for [`TUNNEL_TEMPLATE_ANNOTATION`]: the first 16 hex digits of
/// the SHA-256 of the connector's pod template, without the gate's image
/// and without this annotation. It changes with cloudflared's image, the
/// token's hash, the gate's version and anything else in the template.
pub fn tunnel_template_hash(deployment: &Value) -> String {
    use sha2::{Digest, Sha256};
    let mut t = deployment["spec"]["template"].clone();
    if let Some(a) = t
        .get_mut("metadata")
        .and_then(|m| m.get_mut("annotations"))
        .and_then(Value::as_object_mut)
    {
        a.remove(TUNNEL_TEMPLATE_ANNOTATION);
    }
    if let Some(inits) = t
        .get_mut("spec")
        .and_then(|s| s.get_mut("initContainers"))
        .and_then(Value::as_array_mut)
    {
        for c in inits.iter_mut().filter(|c| c["name"] == TUNNEL_GATE) {
            if let Some(c) = c.as_object_mut() {
                c.remove("image");
            }
        }
    }
    Sha256::digest(t.to_string().as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One connector stays up through a server's drain or a rollout.
pub fn tunnel_budget() -> Value {
    json!({
        "apiVersion": "policy/v1", "kind": "PodDisruptionBudget",
        "metadata": { "name": TUNNEL_NAME, "namespace": crate::rbac::NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": { "minAvailable": 1, "selector": { "matchLabels": { "app.kubernetes.io/name": TUNNEL_APP } } },
    })
}

/// The origin Service's one port: HTTPS onto the proxies' 443 listener.
pub fn tunnel_origin_ports() -> Value {
    json!([{ "name": "https", "port": 443, "targetPort": 10443, "protocol": "TCP" }])
}

/// The Service cloudflared sends requests to, inside the cluster only.
pub fn tunnel_origin_service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": TUNNEL_ORIGIN_SERVICE, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": { "type": "ClusterIP", "selector": proxy_pods()["matchLabels"], "ports": tunnel_origin_ports() },
    })
}

/// Fields the API server fills in on a LoadBalancer Service with
/// externalTrafficPolicy Local, besides [`TAILNET_WEB_DEFAULTED`].
pub const LOAD_BALANCER_DEFAULTED: [&str; 2] = ["allocateLoadBalancerNodePorts", "healthCheckNodePort"];

/// Public TCP and UDP ports in tunnel mode: a LoadBalancer Service onto
/// the proxies for these (protocol, public port), and nothing else. The
/// visitor's own address reaches the proxy (externalTrafficPolicy Local).
/// None without ports.
pub fn public_ports_service(ports: &[(String, i32)]) -> Option<Value> {
    if ports.is_empty() {
        return None;
    }
    Some(json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": PUBLIC_PORTS_SERVICE, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
        "spec": { "type": "LoadBalancer", "externalTrafficPolicy": "Local", "selector": proxy_pods()["matchLabels"], "ports": gateway_ports(ports) },
    }))
}

/// (protocol, public port)s as a Service onto the proxies has them: in
/// order, once each.
fn gateway_ports(ports: &[(String, i32)]) -> Vec<Value> {
    let mut ports: Vec<(String, i32)> = ports.to_vec();
    ports.sort();
    ports.dedup();
    ports
        .iter()
        .map(|(proto, port)| {
            json!({ "name": format!("{}-{port}", proto.to_lowercase()), "port": port, "targetPort": crate::proxy_listen_port(*port), "protocol": proto })
        })
        .collect()
}

/// X-Forwarded-For as a service gets it on its tunnel routes: the visitor
/// the proxy worked out, alone. The proxy reads the visitor from the
/// header only on the connectors' connections, then appends the address
/// it's connected to, so the service would see `<visitor>, <connector's
/// pod>` and an app reading the last entry would take a pod for its
/// visitor. This route filter replaces the header once the proxy is done
/// with it: the visitor through the tunnel, and a direct client's own
/// address while a domain is switching, whatever either sent.
pub const FORWARDED_FOR_HEADER: &str = "X-Forwarded-For";
/// Envoy's own address for the request's client (never a header's text).
pub const FORWARDED_FOR_VISITOR: &str = "%DOWNSTREAM_REMOTE_ADDRESS_WITHOUT_PORT%";

/// The header a tunnel route's rules set ([`FORWARDED_FOR_HEADER`]).
pub fn forwarded_for_visitor() -> Value {
    json!({ "name": FORWARDED_FOR_HEADER, "value": FORWARDED_FOR_VISITOR })
}

/// A route rule to a service, as its tunnel routes have it: with
/// X-Forwarded-For set to the visitor ([`forwarded_for_visitor`]). A rule
/// takes one header filter, so a static site's gets it in the one it has.
pub fn tunnel_rule(mut rule: Value) -> Value {
    let header = forwarded_for_visitor();
    if let Some(set) = rule["filters"]
        .as_array_mut()
        .and_then(|fs| fs.iter_mut().find(|f| f["type"] == "RequestHeaderModifier"))
        .and_then(|f| f["requestHeaderModifier"]["set"].as_array_mut())
    {
        set.push(header);
        return rule;
    }
    let filter = json!({ "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": [header] } });
    match rule["filters"].as_array_mut() {
        Some(fs) => fs.push(filter),
        None => rule["filters"] = json!([filter]),
    }
    rule
}

/// A service's client policy for its tunnel listeners.
pub fn tunnel_policy_name(base: &str) -> String {
    format!("{base}-{TUNNEL_CDN}")
}

/// Addresses as a client policy trusts them: each one alone (/32, /128),
/// sorted, deduped.
pub fn host_cidrs(ips: &[String]) -> Vec<String> {
    let mut out: Vec<String> = ips
        .iter()
        .filter_map(|ip| ip.parse::<std::net::IpAddr>().ok())
        .map(|ip| match ip {
            std::net::IpAddr::V4(v4) => format!("{v4}/32"),
            std::net::IpAddr::V6(v6) => format!("{v6}/128"),
        })
        .collect();
    out.sort();
    out.dedup();
    out.truncate(MAX_TRUSTED_CIDRS);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn public_dashboard() {
        assert_eq!(
            public_dashboard_host("203.0.113.7").as_deref(),
            Some("pyo.203.0.113.7.nip.io")
        );
        assert_eq!(public_dashboard_host("2001:db8::1"), None);
        let objs = public_dashboard_objects("pyo.203.0.113.7.nip.io");
        let kinds: Vec<&str> = objs.iter().map(|o| o["kind"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            [
                "Backend",
                "Certificate",
                "Gateway",
                "HTTPRoute",
                "HTTPRoute"
            ]
        );
        assert!(PUBLIC_DASHBOARD_TLS.starts_with(TLS_SECRET_PREFIX));
        assert!(
            !PUBLIC_DASHBOARD_TLS
                .starts_with(&tailnet_tls_secret("a")[..TAILNET_TLS_PREFIX.len() + 1])
        );
    }

    /// The chart installs no CRDs: its own would bring the experimental
    /// Gateway API, which k3s 1.37+ refuses (connect.sh applies them).
    #[test]
    fn envoy_gateway_chart_installs_no_crds() {
        let chart = super::envoy_gateway_chart();
        let values: serde_json::Value =
            serde_norway::from_str(chart["spec"]["valuesContent"].as_str().unwrap()).unwrap();
        assert_eq!(values["crds"]["enabled"], false);
        assert_eq!(
            values["config"]["envoyGateway"]["provider"]["kubernetes"]["watch"]["namespaces"],
            serde_json::json!([super::GATEWAY_NS])
        );
        assert_eq!(
            values["config"]["envoyGateway"]["extensionApis"]["enableBackend"],
            true
        );
        assert_eq!(chart["spec"]["version"], super::ENVOY_GATEWAY_VERSION);
    }

    /// The gateway's chart and images come from envoyproxy's on Docker
    /// Hub, pinned: the controller's through the chart's values, Envoy's
    /// through the proxies' settings. The controller's at the chart's
    /// version.
    #[test]
    fn gateway_pulls_from_envoyproxy() {
        let mirror = "docker.io/envoyproxy/";
        let chart = super::envoy_gateway_chart();
        assert_eq!(chart["spec"]["chart"], format!("oci://{mirror}gateway-helm"));
        let values: serde_json::Value =
            serde_norway::from_str(chart["spec"]["valuesContent"].as_str().unwrap()).unwrap();
        assert_eq!(
            values["global"]["images"]["envoyGateway"]["image"],
            super::ENVOY_GATEWAY_IMAGE
        );
        let controller = format!("{mirror}gateway:{}@sha256:", super::ENVOY_GATEWAY_VERSION);
        assert!(super::ENVOY_GATEWAY_IMAGE.starts_with(&controller));
        assert!(super::ENVOY_IMAGE.starts_with(&format!("{mirror}envoy:")));
        assert!(super::ENVOY_IMAGE.contains("@sha256:"));
        for public in [true, false] {
            let proxy = super::envoy_proxy("g", public);
            assert_eq!(
                proxy["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["container"]["image"],
                super::ENVOY_IMAGE
            );
            assert_eq!(
                shutdown_manager_patch(&proxy["spec"])["image"],
                super::ENVOY_GATEWAY_IMAGE
            );
        }
    }

    /// The shutdown manager's entry in the proxies' pod patch.
    fn shutdown_manager_patch(spec: &serde_json::Value) -> serde_json::Value {
        let containers = spec["provider"]["kubernetes"]["envoyDaemonSet"]["patch"]["value"]["spec"]
            ["template"]["spec"]["containers"]
            .as_array()
            .expect("the patch lists containers");
        containers
            .iter()
            .find(|c| c["name"] == "shutdown-manager")
            .cloned()
            .expect("the patch sets the shutdown manager")
    }

    /// A controller's own defaults: Envoy's image, and its version (the
    /// shutdown manager's tag when nothing names one). 0.51.0's chart ran
    /// Envoy Gateway v1.9.3, this release's runs [`super::ENVOY_GATEWAY_VERSION`].
    const OLD_CONTROLLER: (&str, &str) = ("docker.io/envoyproxy/envoy:distroless-v1.39.5", "v1.9.3");
    const NEW_CONTROLLER: (&str, &str) = ("docker.io/envoyproxy/envoy:distroless-v1.39.6", super::ENVOY_GATEWAY_VERSION);

    /// The controller's settings, as the chart renders them: what the
    /// values set, else the chart's own (`eg.default-envoy-gateway-config`:
    /// the shutdown manager runs the controller's image,
    /// `docker.io/envoyproxy/gateway:<version>` when the values name none).
    fn chart_shutdown_manager(values: &serde_json::Value, version: &str) -> String {
        let set = &values["config"]["envoyGateway"]["provider"]["kubernetes"]["shutdownManager"]["image"];
        if let Some(image) = set.as_str() {
            return image.to_owned();
        }
        match values["global"]["images"]["envoyGateway"]["image"].as_str() {
            Some(image) => image.to_owned(),
            None => format!("docker.io/envoyproxy/gateway:{version}"),
        }
    }

    /// The images of the proxies' pods, as a controller renders them from
    /// an EnvoyProxy and its own settings: the EnvoyProxy's when it sets
    /// them, else the controller's defaults.
    fn rendered_images(spec: &serde_json::Value, chart: &serde_json::Value, controller: (&str, &str)) -> (String, String) {
        let ds = &spec["provider"]["kubernetes"]["envoyDaemonSet"];
        let envoy = ds["container"]["image"]
            .as_str()
            .unwrap_or(controller.0)
            .to_owned();
        let containers = ds["patch"]["value"]["spec"]["template"]["spec"]["containers"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let shutdown = containers
            .iter()
            .find(|c| c["name"] == "shutdown-manager")
            .and_then(|c| c["image"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| chart_shutdown_manager(chart, controller.1));
        (envoy, shutdown)
    }

    /// An update from 0.51.0 restarts the proxies once, whichever lands
    /// first: the new chart (connect.sh) or the new agent's EnvoyProxy.
    /// 0.51.0's EnvoyProxy set no image, and its chart's values none either.
    /// Only a new controller whose own default Envoy moved changes Envoy
    /// before the EnvoyProxy does: then that update restarts them twice
    /// (RELEASING.md).
    #[test]
    fn an_update_restarts_the_proxies_once_whatever_lands_first() {
        let values = |text: &str| -> serde_json::Value { serde_norway::from_str(text).unwrap() };
        let new_chart = values(super::envoy_gateway_chart()["spec"]["valuesContent"].as_str().unwrap());
        let mut old_chart = new_chart.clone();
        old_chart.as_object_mut().unwrap().remove("global");
        old_chart["config"]["envoyGateway"]["provider"]["kubernetes"]
            .as_object_mut()
            .unwrap()
            .remove("shutdownManager");
        for public in [true, false] {
            let new_proxy = super::envoy_proxy("g", public)["spec"].clone();
            let mut old_proxy = new_proxy.clone();
            let ds = &mut old_proxy["provider"]["kubernetes"]["envoyDaemonSet"];
            ds["container"].as_object_mut().unwrap().remove("image");
            ds["patch"]["value"]["spec"]["template"]["spec"]["containers"][0]
                .as_object_mut()
                .unwrap()
                .remove("image");

            let before = rendered_images(&old_proxy, &old_chart, OLD_CONTROLLER);
            assert_eq!(
                before,
                (
                    "docker.io/envoyproxy/envoy:distroless-v1.39.5".to_owned(),
                    "docker.io/envoyproxy/gateway:v1.9.3".to_owned()
                )
            );
            let after = rendered_images(&new_proxy, &new_chart, NEW_CONTROLLER);
            assert_eq!(after, (super::ENVOY_IMAGE.to_owned(), super::ENVOY_GATEWAY_IMAGE.to_owned()));
            // The chart first: the shutdown manager stays until the
            // EnvoyProxy changes it. Envoy only moves when the new
            // controller's own default did.
            let chart_first = rendered_images(&old_proxy, &new_chart, NEW_CONTROLLER);
            assert_eq!(chart_first.1, before.1);
            assert_eq!(chart_first.0 == before.0, NEW_CONTROLLER.0 == OLD_CONTROLLER.0);
            // The EnvoyProxy first: the chart changes nothing after it.
            assert_eq!(rendered_images(&new_proxy, &old_chart, OLD_CONTROLLER), after);
        }
    }

    /// The controller's settings name the shutdown manager's image that
    /// 0.51.0's chart gave by default, so a chart upgrade alone restarts no
    /// proxy. The image the proxies run comes from their settings.
    #[test]
    fn the_chart_keeps_the_shutdown_manager_setting_of_0_51_0() {
        let chart = super::envoy_gateway_chart();
        let values: serde_json::Value =
            serde_norway::from_str(chart["spec"]["valuesContent"].as_str().unwrap()).unwrap();
        assert_eq!(
            values["config"]["envoyGateway"]["provider"]["kubernetes"]["shutdownManager"]["image"],
            super::CHART_SHUTDOWN_MANAGER_IMAGE
        );
        assert_eq!(super::CHART_SHUTDOWN_MANAGER_IMAGE, "docker.io/envoyproxy/gateway:v1.9.3");
        // The values set nothing else there that reaches the proxies.
        assert_eq!(
            values["config"]["envoyGateway"]["provider"]["kubernetes"]["shutdownManager"]
                .as_object()
                .unwrap()
                .len(),
            1
        );
        assert!(values["config"]["envoyGateway"].get("envoyProxy").is_none());
        assert!(values["global"]["images"].get("envoyProxy").is_none());
    }

    /// A Certificate owns its Secret, so deleting one (a service's domain,
    /// a MySQL database's) leaves no Secret behind; and cert-manager still
    /// answers Let's Encrypt's challenge through the gateway.
    #[test]
    fn cert_manager_secrets_go_with_their_certificates() {
        let chart = super::cert_manager_chart();
        let values: serde_json::Value =
            serde_norway::from_str(chart["spec"]["valuesContent"].as_str().unwrap()).unwrap();
        assert_eq!(values["enableCertificateOwnerRef"], true);
        assert_eq!(values["crds"]["enabled"], true);
        assert_eq!(values["config"]["enableGatewayAPI"], true);
        assert_eq!(chart["spec"]["version"], super::CERT_MANAGER_VERSION);
    }

    /// The proxies' Service (the public LoadBalancer when public traffic is
    /// on) never carries the tailnet listeners' ports, so ServiceLB never
    /// publishes them: Envoy Gateway renders one port per listener of every
    /// Gateway, and the patch (a strategic merge on the Service, keyed by
    /// port) deletes exactly the tailnet ones, keeping the websites' and
    /// teams' own TCP/UDP ports.
    #[test]
    fn public_service_never_publishes_the_tailnet_ports() {
        for public in [true, false] {
            let p = envoy_proxy("g", public);
            let svc = &p["spec"]["provider"]["kubernetes"]["envoyService"];
            assert_eq!(svc["patch"]["type"], "StrategicMerge");
            let patch = svc["patch"]["value"]["spec"]["ports"].as_array().unwrap();
            assert_eq!(svc["patch"]["value"].as_object().unwrap().len(), 1);
            assert_eq!(svc["patch"]["value"]["spec"].as_object().unwrap().len(), 1);
            // Only delete directives, one per tailnet port.
            assert_eq!(patch.len(), TAILNET_PORTS.len());
            assert!(
                patch
                    .iter()
                    .all(|e| e["$patch"] == "delete" && e.as_object().unwrap().len() == 2)
            );
            // What Envoy Gateway renders for the listeners, as merged.
            let rendered = [80, 443, TAILNET_HTTP_PORT, TAILNET_HTTPS_PORT, 2222, 5353];
            let kept: Vec<i32> = rendered
                .into_iter()
                .filter(|port| !patch.iter().any(|e| e["port"] == *port))
                .collect();
            assert_eq!(kept, [80, 443, 2222, 5353]);
            assert!(TAILNET_PORTS.iter().all(|t| !kept.contains(t)));
        }
    }

    /// Near the heap limit a proxy stops accepting connections. Pyo adds
    /// only that one action, merged into Envoy Gateway's bootstrap: no
    /// admin, listener, cluster or xDS settings of its own. The trigger is
    /// the heap monitor Envoy Gateway writes from the memory limit, so the
    /// limit stays set.
    #[test]
    fn proxies_stop_accepting_connections_near_their_heap_limit() {
        for public in [true, false] {
            let p = envoy_proxy("g", public);
            assert_eq!(p["spec"]["bootstrap"], json!({ "type": "Merge", "value": OVERLOAD_BOOTSTRAP }));
            let limit = &p["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["container"]["resources"]["limits"]["memory"];
            assert_eq!(limit, "512Mi");
        }
        let merged: Value = serde_norway::from_str(OVERLOAD_BOOTSTRAP).unwrap();
        assert_eq!(merged.as_object().unwrap().keys().collect::<Vec<_>>(), ["overload_manager"]);
        assert_eq!(merged["overload_manager"].as_object().unwrap().len(), 1, "no monitors or refresh interval of its own");
        assert_eq!(
            merged["overload_manager"]["actions"],
            json!([{
                "name": "envoy.overload_actions.stop_accepting_connections",
                "triggers": [{ "name": "envoy.resource_monitors.fixed_heap", "threshold": { "value": 0.98 } }],
            }])
        );
    }

    /// A server short of disk keeps its proxy, WAF and tailnet pod: the
    /// kubelet neither evicts nor refuses them, so their DaemonSets never
    /// replace them over and over.
    #[test]
    fn per_server_pods_are_critical() {
        for public in [true, false] {
            let p = envoy_proxy("g", public);
            assert_eq!(
                p["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["pod"]["priorityClassName"],
                SERVER_CRITICAL
            );
        }
        for ds in [waf_daemonset("w", "g"), tailnet_daemonset("a")] {
            assert_eq!(ds["kind"], "DaemonSet");
            assert_eq!(
                ds["spec"]["template"]["spec"]["priorityClassName"], SERVER_CRITICAL,
                "{}",
                ds["metadata"]["name"]
            );
        }
        // Kubernetes' built-in class for pods every server needs.
        assert_eq!(SERVER_CRITICAL, "system-node-critical");
    }

    /// An install older than this agent lists the proxies without their
    /// priority: that shape differs from this release's by the priority
    /// alone, published or not, and there's none to leave out twice.
    #[test]
    fn the_proxies_older_shape_drops_only_their_priority() {
        for public in [true, false] {
            let now = envoy_proxy("g", public);
            let mut older = envoy_proxy_without_priority(&now).expect("a priority to leave out");
            assert!(
                older["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["pod"]
                    .get("priorityClassName")
                    .is_none()
            );
            assert_eq!(envoy_proxy_public(&older["spec"]), public);
            assert_eq!(envoy_proxy_without_priority(&older), None);
            older["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["pod"]["priorityClassName"] =
                json!(SERVER_CRITICAL);
            assert_eq!(older, now);
        }
    }

    /// An update never leaves a server without a proxy: the new one starts
    /// first, and the old one drains within the shutdown manager's 10 s.
    #[test]
    fn proxies_update_new_before_old() {
        let p = envoy_proxy("g", true);
        let ds = &p["spec"]["provider"]["kubernetes"]["envoyDaemonSet"];
        assert_eq!(ds["strategy"]["rollingUpdate"]["maxSurge"], 1);
        assert_eq!(ds["strategy"]["rollingUpdate"]["maxUnavailable"], 0);
        let secs = |v: &serde_json::Value| -> u64 {
            v.as_str().unwrap().trim_end_matches('s').parse().unwrap()
        };
        let shutdown = &p["spec"]["shutdown"];
        assert!(secs(&shutdown["minDrainDuration"]) < secs(&shutdown["drainTimeout"]));
        assert!(secs(&shutdown["drainTimeout"]) + 2 < 10);
        let pod = &ds["patch"]["value"]["spec"]["template"]["spec"];
        let hold = pod["containers"].as_array().unwrap().iter().find(|c| c["name"] == "network-hold").unwrap();
        let delay = hold["lifecycle"]["preStop"]["sleep"]["seconds"].as_u64().unwrap();
        assert!(delay > 10 && delay < pod["terminationGracePeriodSeconds"].as_u64().unwrap());
    }

    /// A connector's stop: cloudflared leaves Cloudflare's edge at once and
    /// finishes its requests well inside the pod's time to stop, and a
    /// rollout always starts the new one first.
    #[test]
    fn connectors_stop_inside_their_grace() {
        let d = tunnel_deployment("c", Some("a"), "h");
        let pod = &d["spec"]["template"]["spec"];
        let stop = pod["terminationGracePeriodSeconds"].as_i64().unwrap();
        assert_eq!(stop, 35);
        let args: Vec<&str> = pod["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a.as_str())
            .collect();
        let at = |flag: &str| args.iter().position(|a| *a == flag).unwrap();
        let grace = args[at("--grace-period") + 1];
        assert_eq!(grace, "20s");
        // The tunnel command's own flag: before `run`.
        assert!(at("--grace-period") < at("run"));
        let grace: i64 = grace.trim_end_matches('s').parse().unwrap();
        assert!(grace + 10 <= stop, "cloudflared ends before it's killed");
        let roll = &d["spec"]["strategy"]["rollingUpdate"];
        assert_eq!((&roll["maxSurge"], &roll["maxUnavailable"]), (&json!(1), &json!(0)));
    }

    /// The template's hash leaves out only the gate's image: a new agent
    /// image alone keeps it, anything else in the template changes it.
    #[test]
    fn the_template_hash_leaves_out_the_gate_image() {
        let hash = |d: &Value| {
            let h = d["spec"]["template"]["metadata"]["annotations"][TUNNEL_TEMPLATE_ANNOTATION]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(h, tunnel_template_hash(d), "stamped as computed");
            assert_eq!(h.len(), 16);
            h
        };
        let a = tunnel_deployment("c:1", Some("agent:1"), "h");
        assert_eq!(
            a["spec"]["template"]["metadata"]["annotations"][TUNNEL_GATE_VERSION_ANNOTATION],
            TUNNEL_GATE_VERSION
        );
        assert_eq!(hash(&a), hash(&tunnel_deployment("c:1", Some("agent:2"), "h")));
        assert_ne!(hash(&a), hash(&tunnel_deployment("c:2", Some("agent:1"), "h")));
        assert_ne!(hash(&a), hash(&tunnel_deployment("c:1", Some("agent:1"), "h2")));
        let bare = tunnel_deployment("c:1", None, "h");
        assert_ne!(hash(&a), hash(&bare));
        assert!(
            bare["spec"]["template"]["metadata"]["annotations"]
                .get(TUNNEL_GATE_VERSION_ANNOTATION)
                .is_none()
        );
        // Another gate version is another template.
        let mut v2 = a.clone();
        v2["spec"]["template"]["metadata"]["annotations"][TUNNEL_GATE_VERSION_ANNOTATION] = json!("2");
        assert_ne!(hash(&a), tunnel_template_hash(&v2));
    }

    /// The tailnet listeners: their own ports, tailnet sources only. Public
    /// clients reach the same proxies, so the policy on the Gateway refuses
    /// them, whatever Host or SNI they send: it matches on the client's
    /// address, which the proxies keep (externalTrafficPolicy Local) through
    /// `TAILNET_VIP_SERVICE`.
    #[test]
    fn tailnet_listeners_admit_the_tailnet_only() {
        let own = TailnetOwn {
            dashboard: Some("pyo.tail1234.ts.net".into()),
            registry: Some("registry.tail1234.ts.net".into()),
            sandboxes: Some("sandboxes.tail1234.ts.net".into()),
        };
        let certs = vec![tailnet_tls_secret("blog"), tailnet_tls_secret("pyo")];
        let objs = tailnet_objects(&[], &certs, &own);
        let gw = objs.iter().find(|o| o["kind"] == "Gateway").unwrap();
        let listeners = gw["spec"]["listeners"].as_array().unwrap();
        let ports: Vec<i64> = listeners
            .iter()
            .map(|l| l["port"].as_i64().unwrap())
            .collect();
        assert_eq!(ports, [TAILNET_HTTP_PORT as i64, TAILNET_HTTPS_PORT as i64]);
        let https = &listeners[1];
        assert_eq!(https["protocol"], "HTTPS");
        assert!(
            https.get("hostname").is_none(),
            "one listener, a certificate per name"
        );
        assert_eq!(
            https["tls"]["certificateRefs"],
            json!([
                { "group": "", "kind": "Secret", "name": "pyo-tls--blog" },
                { "group": "", "kind": "Secret", "name": "pyo-tls--pyo" },
            ])
        );
        // Without a certificate yet: the HTTP listener alone.
        let bare = tailnet_gateway_spec(&[]);
        assert_eq!(bare["listeners"].as_array().unwrap().len(), 1);
        assert_eq!(bare["listeners"][0]["name"], TAILNET_HTTP_SECTION);

        let sp = objs.iter().find(|o| o["kind"] == "SecurityPolicy").unwrap();
        assert_eq!(
            sp["spec"]["targetRefs"],
            json!([{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": TAILNET_GATEWAY }]),
            "the whole Gateway: every listener and route"
        );
        assert_eq!(sp["spec"]["authorization"]["defaultAction"], "Deny");
        assert_eq!(
            sp["spec"]["authorization"]["rules"],
            json!([{ "name": "tailnet", "action": "Allow", "principal": { "clientCIDRs": ["100.64.0.0/10", "fd7a:115c:a1e0::/48"] } }])
        );
        // Pyo's own routes, each on its tailnet name; the redirect on HTTP;
        // the anchor on HTTPS.
        let routes: Vec<&Value> = objs.iter().filter(|o| o["kind"] == "HTTPRoute").collect();
        assert_eq!(routes.len(), 5);
        for r in &routes {
            assert_eq!(r["spec"]["parentRefs"][0]["name"], TAILNET_GATEWAY);
        }
        let dash = routes
            .iter()
            .find(|r| r["metadata"]["name"] == TAILNET_DASHBOARD.0)
            .unwrap();
        assert_eq!(dash["spec"]["hostnames"], json!(["pyo.tail1234.ts.net"]));
        // Sandboxes' pages: a name of their own, to the API too.
        let pages = routes
            .iter()
            .find(|r| r["metadata"]["name"] == TAILNET_SANDBOXES.0)
            .unwrap();
        assert_eq!(
            pages["spec"]["hostnames"],
            json!(["sandboxes.tail1234.ts.net"])
        );
        assert_eq!(pages["spec"]["rules"][0]["timeouts"]["request"], "0s");
        assert_eq!(
            (TAILNET_SANDBOXES.1, TAILNET_SANDBOXES.2),
            (TAILNET_DASHBOARD.1, TAILNET_DASHBOARD.2)
        );
        assert_eq!(
            dash["spec"]["parentRefs"][0]["sectionName"],
            TAILNET_HTTPS_SECTION
        );
        let redirect = routes
            .iter()
            .find(|r| r["metadata"]["name"] == TAILNET_REDIRECT)
            .unwrap();
        assert_eq!(
            redirect["spec"]["parentRefs"][0]["sectionName"],
            TAILNET_HTTP_SECTION
        );
        assert_eq!(
            redirect["spec"]["rules"][0]["filters"][0]["requestRedirect"]["scheme"],
            "https"
        );
        // On another cluster: no routes of Pyo's own (the redirect and the
        // anchor only).
        let other = tailnet_objects(&[], &certs, &TailnetOwn::default());
        assert_eq!(other.iter().filter(|o| o["kind"] == "HTTPRoute").count(), 2);
        assert_eq!(other.iter().filter(|o| o["kind"] == "Backend").count(), 0);
        // Websites' listeners stay on 80/443, and services can't take these ports.
        assert!(!TAILNET_PORTS.contains(&443) && !TAILNET_PORTS.contains(&80));
        for p in TAILNET_PORTS {
            assert!(crate::reserved_public_port("TCP", p).is_some(), "{p}");
            assert_ne!(crate::proxy_listen_port(p), 10080);
            assert_ne!(crate::proxy_listen_port(p), 10443);
        }
        assert!(is_tailnet_host("Blog.Tail1234.TS.NET") && !is_tailnet_host("blog.example.com"));
    }

    /// The VIPs' Service: ports 80 and 443 onto the tailnet listeners, on
    /// the proxies, Local (the proxy sees the device's own address).
    #[test]
    fn the_vips_reach_the_tailnet_listeners() {
        let addrs = vec!["100.100.1.2".to_owned(), "fd7a:115c:a1e0::1:2".to_owned()];
        let svc = tailnet_vip_service(&addrs);
        assert_eq!(svc["metadata"]["name"], TAILNET_VIP_SERVICE);
        assert_eq!(
            svc["spec"],
            json!({
                "type": "ClusterIP", "externalIPs": addrs, "externalTrafficPolicy": "Local",
                "selector": proxy_pods()["matchLabels"],
                "ports": [
                    { "name": "http", "port": 80, "targetPort": TAILNET_HTTP_PORT, "protocol": "TCP" },
                    { "name": "https", "port": 443, "targetPort": TAILNET_HTTPS_PORT, "protocol": "TCP" },
                ],
            })
        );
    }

    /// The servers themselves: their own connections to their tailnet name
    /// reach the proxy from the bridge's (`.1`) or flannel's tunnel's (`.0`)
    /// address of their pod range, so the first /31 (/127) of each; pods
    /// (from `.2`) and anything else stay out.
    #[test]
    fn the_servers_own_addresses_are_their_pod_ranges_first_two() {
        let got = tailnet_server_cidrs([
            "10.42.1.0/24",
            "10.42.0.0/24",
            "10.42.0.0/24",
            "10.42.2.7/24",
            " 172.20.4.0/22 ",
            "192.168.8.0/24",
            "fd00:42:0:1::/64",
            "2001:db8:42:100::/56",
            // Public, too narrow, not starting at .0, or not a range: none.
            "8.8.8.0/24",
            "10.42.3.0/31",
            "10.42.3.128/25",
            "10.42.4.0",
            "x/24",
            "::/0",
            "fd00::1/127",
        ]);
        assert_eq!(
            got,
            [
                "10.42.0.0/31",
                "10.42.1.0/31",
                "10.42.2.0/31",
                "172.20.4.0/31",
                "192.168.8.0/31",
                "2001:db8:42:100::/127",
                "fd00:42:0:1::/127"
            ]
        );
        // Exactly what the admission policy lets the rule hold.
        let v4 = regex::Regex::new(TAILNET_SERVER_CIDR_V4).unwrap();
        let v6 = regex::Regex::new(TAILNET_SERVER_CIDR_V6).unwrap();
        for c in &got {
            assert!(v4.is_match(c) || v6.is_match(c), "{c}");
        }
        for c in [
            "10.42.0.2/32",
            "10.42.0.0/24",
            "10.42.0.1/31",
            "10.42.0.0/31 ",
            "100.64.0.0/31",
            "172.32.0.0/31",
            "11.0.0.0/31",
            "0.0.0.0/0",
            "::/0",
            "fd00::/64",
            "fd00::1/127",
            "FD00::/127",
        ] {
            assert!(!v4.is_match(c) && !v6.is_match(c), "{c}");
        }

        let spec = tailnet_policy_spec(&got[..2]);
        assert_eq!(spec["authorization"]["defaultAction"], "Deny");
        assert_eq!(
            spec["authorization"]["rules"],
            json!([
                { "name": "tailnet", "action": "Allow", "principal": { "clientCIDRs": TAILNET_CIDRS } },
                { "name": "servers", "action": "Allow", "principal": { "clientCIDRs": ["10.42.0.0/31", "10.42.1.0/31"] } },
            ])
        );
        let objs = tailnet_objects(&got, &[], &TailnetOwn::default());
        let sp = objs.iter().find(|o| o["kind"] == "SecurityPolicy").unwrap();
        assert_eq!(sp["spec"], tailnet_policy_spec(&got));
        assert_eq!(sp["metadata"]["name"], TAILNET_GATEWAY);

        // Admission: the bare policy, or with the servers' rule whose
        // addresses must each match one of the two patterns.
        let policy = crate::rbac::admission("w", "g")[0].to_string();
        assert!(policy.contains(&format!(
            "object.spec == {} ||",
            cel_literal(&tailnet_policy_spec(&[]))
        )));
        assert!(
            policy.contains(
                "'clientCIDRs': dyn(object.spec.authorization.rules[1].principal.clientCIDRs)"
            ) && !policy.contains("SERVERS")
        );
        let matches = format!(
            "c.matches({}) || c.matches({})",
            cel_literal(&json!(TAILNET_SERVER_CIDR_V4)),
            cel_literal(&json!(TAILNET_SERVER_CIDR_V6))
        );
        assert!(
            policy.contains(json!(matches).to_string().trim_matches('"')),
            "{matches}"
        );
    }

    /// The agent's Service for websites on the servers' Tailscale
    /// addresses: the websites' ports onto the proxies' (10000 higher), on
    /// those addresses only, Local (the proxy sees the visitor's address).
    #[test]
    fn websites_on_the_tailnet_are_the_agents_own_service() {
        let ips = vec!["100.64.0.1".to_owned(), "100.64.0.2".to_owned()];
        let svc = tailnet_web_service(&ips);
        assert_eq!(svc["metadata"]["name"], TAILNET_WEB_SERVICE);
        assert_ne!(TAILNET_WEB_SERVICE, TAILNET_VIP_SERVICE);
        assert_eq!(svc["metadata"]["namespace"], GATEWAY_NS);
        assert_eq!(
            svc["spec"],
            json!({
                "type": "ClusterIP", "externalIPs": ips, "externalTrafficPolicy": "Local",
                "selector": proxy_pods()["matchLabels"],
                "ports": [
                    { "name": "http", "port": 80, "targetPort": 10080, "protocol": "TCP" },
                    { "name": "https", "port": 443, "targetPort": 10443, "protocol": "TCP" },
                ],
            })
        );
        let v4 = regex::Regex::new(TAILNET_IPV4_RE).unwrap();
        let v6 = regex::Regex::new(TAILNET_IPV6_RE).unwrap();
        for ip in [
            "100.64.0.0",
            "100.64.0.2",
            "100.127.255.255",
            "100.99.0.9",
        ] {
            assert!(v4.is_match(ip), "{ip}");
        }
        for ip in [
            "100.63.255.255",
            "100.128.0.1",
            "10.0.0.1",
            "203.0.113.31",
            "100.64.0.256",
            "100.64.0.01",
            "100.64.0",
            " 100.64.0.1",
        ] {
            assert!(!v4.is_match(ip), "{ip}");
        }
        assert!(v6.is_match("fd7a:115c:a1e0::6930:4303"));
        assert!(!v6.is_match("fd7a:115c:a1e1::1") && !v6.is_match("2001:db8::1"));
    }

    /// The API server keeps a Backend with the `type` Envoy Gateway's schema
    /// fills in, and admission sees it so: the specs the policy compares
    /// exactly must carry it, or the agent's own writes are refused.
    #[test]
    fn pinned_backends_carry_what_the_api_server_fills_in() {
        for (_, host, port) in TAILNET_OWN_ROUTES {
            assert_eq!(tailnet_backend_spec(host, port)["type"], "Endpoints");
        }
        assert_eq!(waf_backend_spec()["type"], "Endpoints");
        let policy = crate::rbac::admission("w", "g")[0].to_string();
        assert!(policy.contains(&format!(
            "object.spec == {}",
            cel_literal(&tailnet_backend_spec(
                TAILNET_DASHBOARD.1,
                TAILNET_DASHBOARD.2
            ))
        )));
        assert!(policy.contains(&format!(
            "object.spec == {}",
            cel_literal(&waf_backend_spec())
        )));
    }

    /// Envoy Gateway reads only its own namespace: the routes' WAF policies
    /// send to a Backend there, which reaches the WAF's Service by name.
    #[test]
    fn the_waf_is_reached_from_the_gateways_namespace() {
        let b = waf_backend();
        assert_eq!(b["metadata"]["namespace"], GATEWAY_NS);
        assert_eq!(
            b["spec"]["endpoints"],
            json!([{ "fqdn": { "hostname": "pyo-waf.pyo-waf.svc.cluster.local", "port": WAF_PORT } }])
        );
        let r = &waf_ext_proc(false)["backendRefs"];
        assert_eq!(
            r,
            &json!([{ "group": "gateway.envoyproxy.io", "kind": "Backend", "name": b["metadata"]["name"] }])
        );
        let policy = crate::rbac::admission("w", "g")[0].to_string();
        assert!(policy.contains(
            "variables.objName == 'pyo-waf' && (request.operation == 'DELETE' || object.spec == "
        ));
        assert!(policy.contains("b.kind == 'Backend' && b.group == 'gateway.envoyproxy.io'"));
    }

    /// A block-mode service's routes refuse requests when the WAF is
    /// unavailable, every other's pass them; the admission policy lets the
    /// agent write only that pairing, with this release's timeouts.
    /// A path of a shared hostname goes in by hostname and path, so the
    /// WAF tells it from the hostname's other paths.
    #[test]
    fn waf_settings_by_path() {
        use crate::WafSettings;
        let on = |mode: &str| WafSettings { mode: mode.into(), level: 1, ..Default::default() };
        let cfg = waf_config(&[
            WafRoute { hosts: vec!["Shop.example.com".into()], path: String::new(), settings: on("block"), rules: vec![] },
            WafRoute { hosts: vec!["Shop.example.com".into()], path: "/API".into(), settings: on("log"), rules: vec![] },
        ]);
        assert_eq!(cfg["hosts"]["shop.example.com"], "s0");
        assert_eq!(cfg["hosts"]["shop.example.com/API"], "s1");
    }

    #[test]
    fn waf_fails_closed_in_block_mode_only() {
        use crate::{WafCondition, WafRule, WafSettings};
        let route = |mode: &str, rules: Vec<WafRule>| WafRoute {
            hosts: vec!["shop.example.com".into()],
            path: String::new(),
            settings: WafSettings {
                mode: mode.into(),
                level: 2,
                ..Default::default()
            },
            rules,
        };
        // A value that spells the mark out stays escaped in the JSON.
        let tricky = WafRule {
            id: 1_000_001,
            name: r#""settings":{"mode":"block""#.into(),
            matching: "all".into(),
            conditions: vec![WafCondition {
                field: "path".into(),
                op: "contains".into(),
                values: vec![r#""settings":{"mode":"block""#.into()],
                ..Default::default()
            }],
            action: "block".into(),
        };
        for (mode, closed) in [("block", true), ("log", false), ("off", false)] {
            let r = route(mode, vec![tricky.clone()]);
            assert_eq!(waf_fails_closed(&r), closed, "{mode}");
            assert_eq!(
                serde_json::to_string(&r).unwrap().contains(WAF_BLOCK_MARK),
                closed,
                "{mode}"
            );
            assert_eq!(
                serde_json::to_string(&route(mode, vec![]))
                    .unwrap()
                    .contains(WAF_BLOCK_MARK),
                closed,
                "{mode}"
            );
            let p = waf_ext_proc(closed);
            assert_eq!(p["failOpen"], !closed, "{mode}");
            assert_eq!(
                p["messageTimeout"],
                if closed {
                    WAF_BLOCK_TIMEOUT
                } else {
                    WAF_PASS_TIMEOUT
                }
            );
            assert_eq!(
                p["backendSettings"]["timeout"]["tcp"]["connectTimeout"],
                "1s"
            );
            // Block mode holds each request until the verdict on its body's
            // first part; the rest stream it.
            assert_eq!(
                p["processingMode"]["request"]["body"],
                if closed {
                    "BufferedPartial"
                } else {
                    "Streamed"
                },
                "{mode}"
            );
            assert_eq!(
                p["processingMode"]["request"]["attributes"],
                json!(["source.address"])
            );
            // The WAF may answer an upgrade with "no body" (it sends nothing
            // before its 101), in every mode.
            assert_eq!(p["processingMode"]["allowModeOverride"], true, "{mode}");
        }
        // The part of a body block mode inspects is what the proxies buffer:
        // every client policy the agent may write sets it.
        for https in [false, true] {
            assert!(
                client_policy_variants(https)
                    .iter()
                    .all(|s| s["connection"]["bufferLimit"] == WAF_BODY_LIMIT)
            );
        }
        let spec = &crate::rbac::admission("w", "g")[0]["spec"];
        let all: String = ["variables", "validations"]
            .iter()
            .flat_map(|k| {
                spec[k]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|v| v["expression"].as_str())
            })
            .collect();
        assert!(all.contains(r#"object.metadata.annotations[?'pyo.dev/waf'].orValue('').contains('"settings":{"mode":"block"')) ? {"#), "{all}");
        assert!(all.contains("'failOpen': dyn(false)") && all.contains("'failOpen': dyn(true)"));
        assert!(
            all.contains("'messageTimeout': dyn('5s')")
                && all.contains("'messageTimeout': dyn('500ms')")
        );
        assert!(all.contains("'statusOnError': dyn(503)"));
        assert!(
            all.contains("dyn('BufferedPartial')") && all.contains("dyn('Streamed')"),
            "the body mode is pinned per mode"
        );
        assert!(all.contains("[dyn('backendSettings'), dyn('failOpen'), dyn('messageTimeout'), dyn('processingMode'), dyn('statusOnError')].all(k, k in object.spec.extProc[0] && "));
        assert!(!all.contains("failOpen == true"), "no longer open always");
        assert!(
            all.contains("'allowModeOverride': dyn(true)"),
            "the mode override is pinned"
        );
        // A website route's idle rate limit: exactly that one.
        assert!(all.contains(&format!(
            "object.spec.rateLimit == {}",
            cel_literal(&crate::firewall::idle_rate_limit())
        )));
    }

    #[test]
    fn admission_keeps_the_tailnet_gateway_to_itself() {
        let policy = crate::rbac::admission("w", "g")[0].to_string();
        // Its fixed part, and only services' tailnet routes may attach to
        // it: their own names, the HTTPS listener, tailnet names only. No
        // other route carries a tailnet name.
        assert!(policy.contains("variables.objName == 'pyo-tailnet' && (request.operation == 'DELETE' || object.spec == "));
        assert!(policy.contains("(p.name == 'pyo-tailnet' ? (variables.objName.startsWith('tn--') && has(p.sectionName) && p.sectionName == 'web' && has(object.spec.hostnames) && size(object.spec.hostnames) >= 1 && object.spec.hostnames.all(h, h.lowerAscii().endsWith('.ts.net')))"));
        assert!(policy.contains("(!variables.objName.startsWith('tn--') && (!has(object.spec.hostnames) || object.spec.hostnames.all(h, !h.lowerAscii().endsWith('.ts.net'))))"));
        // Public HTTPS listeners never take a tailnet name.
        assert!(policy.contains("has(l.hostname) && !l.hostname.lowerAscii().endsWith('.ts.net')"));
        // Its certificates: Tailscale's Secrets only.
        assert!(policy.contains("c.name.startsWith('pyo-tls--')"));
        // No firewall policy may replace the Gateway's on a tailnet route.
        assert!(policy.contains("variables.ownRoute && !variables.objName.startsWith('tn--')"));
        assert!(policy.contains("variables.objName == 'pyo-dashboard'"));
        assert!(policy.contains("variables.objName == 'pyo-sandboxes'"));
        assert!(policy.contains("pyo.pyo-system.svc.cluster.local"));
        // Other Backends still can't point into Pyo's namespaces.
        assert!(
            policy.contains(
                "!(variables.objName in [dyn('pyo-dashboard'), dyn('pyo-registry-door'), dyn('pyo-sandboxes'), dyn('pyo-tailnet-redirect'), dyn('pyo-tailnet-anchor')])"
            )
        );
    }

    use super::*;

    /// Fills in what a CRD's schema defaults (as the API server does
    /// before admission) where the object leaves it out.
    fn default_from(schema: &serde_json::Value, v: &mut Value) {
        match v {
            Value::Object(m) => {
                if let Some(props) = schema["properties"].as_object() {
                    for (k, sub) in props {
                        if !m.contains_key(k) && !sub["default"].is_null() {
                            m.insert(k.clone(), sub["default"].clone());
                        }
                        if let Some(x) = m.get_mut(k) {
                            default_from(sub, x);
                        }
                    }
                } else if schema["additionalProperties"].is_object() {
                    m.values_mut()
                        .for_each(|x| default_from(&schema["additionalProperties"], x));
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| default_from(&schema["items"], x)),
            _ => {}
        }
    }

    /// The objects the admission policy pins to exactly Pyo's spec come
    /// back from the API server unchanged: none leaves out a field the
    /// CRDs default (one that did would be refused on every write after).
    #[test]
    fn pinned_objects_survive_crd_defaults() {
        use serde::Deserialize;
        let mut schemas = std::collections::BTreeMap::new();
        for file in ["envoy-gateway-crds.yaml", "gateway-api-crds.yaml"] {
            let text = std::fs::read_to_string(format!(
                "{}/../pyo-api/assets/gateway/{file}",
                env!("CARGO_MANIFEST_DIR")
            ))
            .unwrap();
            for doc in serde_norway::Deserializer::from_str(&text) {
                let Ok(crd) = Value::deserialize(doc) else {
                    continue;
                };
                let kind = crd["spec"]["names"]["kind"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                for v in crd["spec"]["versions"].as_array().into_iter().flatten() {
                    let version = format!(
                        "{}/{}",
                        crd["spec"]["group"].as_str().unwrap_or_default(),
                        v["name"].as_str().unwrap_or_default()
                    );
                    schemas.insert(
                        (version, kind.clone()),
                        v["schema"]["openAPIV3Schema"]["properties"]["spec"].clone(),
                    );
                }
            }
        }
        let mut pinned = vec![
            envoy_proxy(GEOIP_IMAGE_DEFAULT, true),
            envoy_proxy(GEOIP_IMAGE_DEFAULT, false),
            gateway_class(),
            http_gateway(),
            waf_backend(),
        ];
        pinned.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "BackendTrafficPolicy", "metadata": { "name": "ns-web-https-http" },
            "spec": { "loadBalancer": by_visitor() } }));
        for https in [false, true] {
            pinned.extend(client_policy_variants(https).into_iter().map(|spec| json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "spec": spec })));
        }
        pinned.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "metadata": { "name": "ns-web-cdn" },
            "spec": cdn_client_policy_spec("cloudflare", "ns-web", &["h-1".into()], WebSettings { origin_pull: true, proxy_protocol: true, ..Default::default() }, &["173.245.48.0/20".into()]) }));
        pinned.extend(
            tailnet_objects(
                &tailnet_server_cidrs(["10.42.0.0/24"]),
                &[tailnet_tls_secret("pyo")],
                &TailnetOwn {
                    dashboard: Some("pyo.tail1234.ts.net".into()),
                    registry: None,
                    sandboxes: Some("sandboxes.tail1234.ts.net".into()),
                },
            )
            .into_iter()
            .filter(|o| o["kind"] != "HTTPRoute"),
        );
        // The Gateway section's: the 404 filter, and a service's anchor
        // policy (the tailnet's comes with its objects above).
        pinned.push(not_found_filter());
        pinned.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "BackendTrafficPolicy", "metadata": { "name": "ns-web-anchor" }, "spec": anchor_policy_spec("ns-web") }));
        // The anchors' country rule: a service's, and the shared :80's.
        pinned.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "SecurityPolicy", "metadata": { "name": "ns-web-anchor" }, "spec": anchor_security_spec("ns-web") }));
        pinned.extend(http_anchor_objects().into_iter().filter(|o| o["kind"] != "HTTPRoute"));
        for o in pinned {
            let key = (
                o["apiVersion"].as_str().unwrap().to_string(),
                o["kind"].as_str().unwrap().to_string(),
            );
            let schema = schemas
                .get(&key)
                .unwrap_or_else(|| panic!("no CRD for {key:?}"));
            let mut stored = o["spec"].clone();
            default_from(schema, &mut stored);
            assert_eq!(stored, o["spec"], "{key:?} {}", o["metadata"]["name"]);
        }
    }

    /// The Gateway section's listener settings: HTTP/3 and TLS 1.3 only on
    /// HTTPS, written only when on (1.2 stays unwritten, Envoy Gateway's
    /// default), and every combination is one the admission policy lists.
    #[test]
    fn listener_settings_on_https_only() {
        let w = |http3, tls13| WebSettings { http3, tls13, ..Default::default() };
        let off = client_policy_spec(true, WebSettings::default());
        assert!(off.get("http3").is_none(), "as before: {off}");
        assert_eq!(off["tls"], json!({ "ecdhCurves": ECDH_CURVES }), "the key exchange groups only");
        let on = client_policy_spec(true, w(true, true));
        assert_eq!(on["http3"], json!({}));
        assert_eq!(on["tls"], json!({ "ecdhCurves": ECDH_CURVES, "minVersion": "1.3" }));
        // Origin pull and TLS 1.3 together: one tls object.
        let both = client_policy_spec(true, WebSettings { origin_pull: true, tls13: true, ..Default::default() });
        assert_eq!(both["tls"]["minVersion"], "1.3");
        assert!(both["tls"]["clientValidation"].is_object());
        // Plain HTTP never: they're about HTTPS.
        assert_eq!(client_policy_spec(false, w(true, true)), client_policy_spec(false, WebSettings::default()));
        let variants = client_policy_variants(true);
        for http3 in [false, true] {
            for tls13 in [false, true] {
                for origin_pull in [false, true] {
                    for proxy_protocol in [false, true] {
                        let spec = client_policy_spec(true, WebSettings { origin_pull, proxy_protocol, http3, tls13 });
                        assert!(variants.contains(&spec), "{spec}");
                    }
                }
            }
        }
        // A tunnel's or CDN's policy carries them too.
        let cdn = cdn_client_policy_spec("tunnel", "shop-web", &["h-1".into()], w(true, true), &["10.0.0.1/32".into()]);
        assert_eq!(cdn["http3"], json!({}));
        assert_eq!(cdn["tls"]["minVersion"], "1.3");
        // The tailnet's: the TLS minimum only.
        assert_eq!(tailnet_client_policy_for(false), tailnet_client_policy_spec());
        assert_eq!(tailnet_client_policy_for(true)["tls"], json!({ "ecdhCurves": ECDH_CURVES, "minVersion": "1.3" }));
        assert!(tailnet_client_policy_for(true).get("http3").is_none());
    }

    /// Every client policy Pyo writes (the shared ones in each variant, a
    /// CDN's and the tunnel's, the tailnet's) carries the HTTP/2 limits,
    /// the path handling and the underscore rule, and on HTTPS the key
    /// exchange groups, post-quantum first. Plain HTTP has no TLS settings.
    #[test]
    fn client_policies_carry_the_listener_hardening() {
        assert_eq!(ECDH_CURVES, ["X25519MLKEM768", "X25519", "P-256"]);
        assert_eq!(http2_limits(), json!({ "maxConcurrentStreams": 100, "initialStreamWindowSize": "64Ki", "initialConnectionWindowSize": "1Mi" }));
        assert_eq!(path_settings(), json!({ "escapedSlashesAction": "UnescapeAndRedirect", "disableMergeSlashes": false }));
        let mut https = client_policy_variants(true);
        let w = WebSettings { origin_pull: true, proxy_protocol: true, http3: true, tls13: true };
        for cdn in ["cloudflare", TUNNEL_CDN] {
            https.push(cdn_client_policy_spec(cdn, "ns-web", &["h-1".into()], w, &["173.245.48.0/20".into()]));
            https.push(cdn_client_policy_spec(cdn, "ns-web", &["h-1".into()], WebSettings::default(), &["173.245.48.0/20".into()]));
        }
        https.extend([tailnet_client_policy_for(false), tailnet_client_policy_for(true)]);
        let http = client_policy_variants(false);
        assert_eq!(https.len(), 16 + 4 + 2);
        assert_eq!(http.len(), 2);
        for (spec, on_https) in https.iter().map(|s| (s, true)).chain(http.iter().map(|s| (s, false))) {
            assert_eq!(spec["http2"], http2_limits(), "{spec}");
            assert_eq!(spec["path"], path_settings(), "{spec}");
            assert_eq!(spec["headers"]["withUnderscoresAction"], UNDERSCORE_HEADERS, "{spec}");
            if on_https {
                assert_eq!(spec["tls"]["ecdhCurves"], json!(ECDH_CURVES), "{spec}");
            } else {
                assert!(spec.get("tls").is_none(), "{spec}");
            }
        }
    }

    /// An install not refreshed yet gets each client policy exactly as the
    /// release before wrote it: the hardening left out, everything else as
    /// it was, the visitor headers' removal included.
    #[test]
    fn client_policies_before_the_hardening_are_as_the_release_before_wrote_them() {
        let internal = json!([{ "type": "Prefix", "value": "x-eg-internal-" }]);
        // The release before's pyo-https with every setting on, and its pyo-http.
        let https = client_policy_spec(true, WebSettings { origin_pull: true, proxy_protocol: true, http3: true, tls13: true });
        assert_eq!(
            client_policy_before_hardening(&https),
            Some(json!({
                "targetSelectors": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "matchLabels": { GATEWAY_LABEL: "https" } }],
                "clientIPDetection": { "directSourceIP": {} },
                "connection": { "bufferLimit": WAF_BODY_LIMIT, "maxAcceptPerSocketEvent": 1 },
                "headers": { "earlyRequestHeaders": { "remove": OTHER_VISITOR_HEADERS, "removeOnMatch": internal } },
                "timeout": { "http": { "streamIdleTimeout": STREAM_IDLE_TIMEOUT } },
                "tls": { "clientValidation": { "caCertificateRefs": [{ "group": "", "kind": "ConfigMap", "name": ORIGIN_PULL_SECRET }] }, "minVersion": "1.3" },
                "http3": {},
                "proxyProtocol": { "optional": true },
            }))
        );
        let all: Vec<&str> = CDN_VISITOR_HEADERS.iter().chain(OTHER_VISITOR_HEADERS.iter()).copied().collect();
        assert_eq!(
            client_policy_before_hardening(&client_policy_spec(false, WebSettings::default())),
            Some(json!({
                "targetSelectors": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "matchLabels": { GATEWAY_LABEL: "http" } }],
                "clientIPDetection": { "directSourceIP": {} },
                "connection": { "bufferLimit": WAF_BODY_LIMIT, "maxAcceptPerSocketEvent": 1 },
                "headers": { "earlyRequestHeaders": { "remove": all, "removeOnMatch": internal } },
                "timeout": { "http": { "streamIdleTimeout": STREAM_IDLE_TIMEOUT } },
            }))
        );
        // HTTPS with nothing else in tls: no tls at all, as before.
        let plain = client_policy_before_hardening(&client_policy_spec(true, WebSettings::default())).unwrap();
        assert!(plain.get("tls").is_none(), "{plain}");
        // The tailnet's, with and without the TLS minimum.
        let tn = |tls13: bool| client_policy_before_hardening(&tailnet_client_policy_for(tls13)).unwrap();
        let mut was = json!({
            "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": TAILNET_GATEWAY }],
            "headers": { "earlyRequestHeaders": { "remove": all, "removeOnMatch": internal } },
        });
        assert_eq!(tn(false), was);
        was["tls"] = json!({ "minVersion": "1.3" });
        assert_eq!(tn(true), was);
        // A CDN's: its own headers still pass, the rest as pyo-https's.
        let cdn = cdn_client_policy_spec("cloudflare", "ns-web", &["h-1".into()], WebSettings::default(), &["173.245.48.0/20".into()]);
        let cdn_was = client_policy_before_hardening(&cdn).unwrap();
        let mut headers = visitor_headers(cdn_own_headers("cloudflare"));
        headers.as_object_mut().unwrap().remove("withUnderscoresAction");
        assert_eq!(cdn_was["headers"], headers);
        for k in ["http2", "path", "tls"] {
            assert!(cdn_was.get(k).is_none(), "{k}");
        }
        // Every variant has a previous form, and that has nothing more to leave out.
        for v in client_policy_variants(true).into_iter().chain(client_policy_variants(false)) {
            let was = client_policy_before_hardening(&v).expect("a previous form");
            assert_eq!(client_policy_before_hardening(&was), None);
            assert!(!was.to_string().contains("ecdhCurves") && !was.to_string().contains("withUnderscoresAction"));
        }
        // A port's policy: nothing to leave out.
        let port = json!({ "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": "ns-ports", "sectionName": "p-2222" }], "connection": { "maxAcceptPerSocketEvent": 1 } });
        assert_eq!(client_policy_before_hardening(&port), None);
    }

    /// An install not refreshed yet gets the proxies' settings as the
    /// release before wrote them: no bootstrap, and Envoy's and the
    /// shutdown manager's images as the cluster has them, published or not.
    #[test]
    fn proxies_before_the_hardening_keep_their_images() {
        let old_envoy = "docker.io/envoyproxy/envoy:distroless-v1.39.5@sha256:9d84";
        let old_controller = "docker.io/envoyproxy/gateway:v1.9.3@sha256:192f";
        for public in [true, false] {
            let now = envoy_proxy("g", public);
            let mut stored = now["spec"].clone();
            let pod = &mut stored["provider"]["kubernetes"]["envoyDaemonSet"]["patch"]["value"]["spec"]["template"]["spec"];
            pod.as_object_mut().unwrap().remove("terminationGracePeriodSeconds");
            pod["containers"].as_array_mut().unwrap().truncate(1);
            // 0.56.0 has the bootstrap. Switching public traffic before
            // a refresh must keep it and pass the old admission policy.
            let switched = envoy_proxy_as_stored(&envoy_proxy("g", !public), &stored).unwrap();
            assert_eq!(switched["spec"]["bootstrap"], stored["bootstrap"]);
            assert_eq!(switched["spec"]["provider"]["kubernetes"]["envoyDaemonSet"], stored["provider"]["kubernetes"]["envoyDaemonSet"]);
            assert_eq!(envoy_proxy_public(&switched["spec"]), !public);
            stored.as_object_mut().unwrap().remove("bootstrap");
            let ds = &mut stored["provider"]["kubernetes"]["envoyDaemonSet"];
            ds["container"]["image"] = json!(old_envoy);
            ds["patch"]["value"]["spec"]["template"]["spec"]["containers"][0]["image"] = json!(old_controller);
            let older = envoy_proxy_as_stored(&now, &stored).unwrap();
            assert_eq!(older["spec"], stored, "public {public}");
            assert_eq!(older["metadata"], now["metadata"]);
            // Written as an install from before the priority lists them.
            let mut no_priority = stored.clone();
            no_priority["provider"]["kubernetes"]["envoyDaemonSet"]["pod"].as_object_mut().unwrap().remove("priorityClassName");
            assert_eq!(envoy_proxy_without_priority(&older).unwrap()["spec"], no_priority);
            // One that set no images (0.51.0's): none.
            let mut bare = stored.clone();
            let ds = &mut bare["provider"]["kubernetes"]["envoyDaemonSet"];
            ds["container"].as_object_mut().unwrap().remove("image");
            ds["patch"]["value"]["spec"]["template"]["spec"]["containers"][0].as_object_mut().unwrap().remove("image");
            assert_eq!(envoy_proxy_as_stored(&now, &bare).unwrap()["spec"], bare);
        }
    }

    /// Compression: one list, each compressor with its type's own object
    /// (Envoy Gateway drops one without it), and an anchor route per HTTPS
    /// Gateway that always compresses and answers 404 with no backend.
    #[test]
    fn compression_and_its_anchor() {
        let c = compressors();
        let types: Vec<&str> = c.as_array().unwrap().iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["Zstd", "Brotli", "Gzip"]);
        for x in c.as_array().unwrap() {
            let own = x["type"].as_str().unwrap().to_ascii_lowercase();
            assert_eq!(x[own.as_str()], json!({}), "{x}");
            assert!(x.get("minContentLength").is_none());
        }
        let route = anchor_route_spec("shop-web", None);
        assert!(route.get("hostnames").is_none());
        assert_eq!(route["parentRefs"], json!([{ "name": "shop-web" }]));
        let rule = &route["rules"][0];
        assert!(rule.get("backendRefs").is_none(), "no way to the service");
        assert_eq!(rule["matches"], json!([{ "path": { "type": "Exact", "value": ANCHOR_PATH } }]));
        assert_eq!(rule["filters"][0]["extensionRef"]["name"], NOT_FOUND_FILTER);
        assert_eq!(not_found_filter()["spec"], json!({ "directResponse": { "statusCode": 404 } }));
        assert_eq!(anchor_route_spec(TAILNET_GATEWAY, Some(TAILNET_HTTPS_SECTION))["parentRefs"][0]["sectionName"], TAILNET_HTTPS_SECTION);
        let policy = anchor_policy_spec("shop-web");
        assert_eq!(policy["targetRefs"][0]["name"], "shop-web-anchor");
        assert_eq!(policy["compressor"], c);
        assert_eq!(policy["rateLimit"], crate::firewall::idle_rate_limit());
        // Route settings: added only when they're on.
        let base = json!({ "targetRefs": [], "rateLimit": {} });
        assert_eq!(with_route_settings(base.clone(), false, None), base);
        let on = with_route_settings(base.clone(), true, Some(600));
        assert_eq!(on["compressor"], c);
        assert_eq!(on["timeout"], json!({ "http": { "streamIdleTimeout": "600s" } }));
        // Clamped to what the admission policy takes.
        assert_eq!(route_idle_timeout(Some(5)).unwrap()["http"]["streamIdleTimeout"], "60s");
        assert_eq!(route_idle_timeout(Some(1_000_000)).unwrap()["http"]["streamIdleTimeout"], "86400s");
        assert_eq!(route_idle_timeout(None), None);
    }

    /// The anchors' country rule: on the anchor route only, naming a
    /// country no visitor is in, allowing where everyone is allowed. The
    /// shared :80 gets an anchor of its own, named as no service's object
    /// can be (a service's base name always has a "-" in it).
    #[test]
    fn anchors_keep_the_geoip_filter() {
        let sp = anchor_security_spec("shop-web");
        assert_eq!(sp["targetRefs"], json!([{ "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": "shop-web-anchor" }]));
        let a = &sp["authorization"];
        assert_eq!(a["defaultAction"], "Allow");
        let rules = a["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["action"], "Allow");
        assert_eq!(rules[0]["principal"], json!({ "clientIPGeoLocations": [{ "country": ANCHOR_COUNTRY }] }));
        assert_eq!(HTTP_ANCHOR, anchor_name(HTTP_GATEWAY));
        let objs = http_anchor_objects();
        assert_eq!(objs.len(), 2);
        let route = objs.iter().find(|o| o["kind"] == "HTTPRoute").unwrap();
        assert_eq!(route["metadata"]["name"], HTTP_ANCHOR);
        assert_eq!(route["spec"], anchor_route_spec(HTTP_GATEWAY, Some("http")));
        assert!(route["spec"].get("hostnames").is_none());
        let policy = objs.iter().find(|o| o["kind"] == "SecurityPolicy").unwrap();
        assert_eq!(policy["metadata"]["name"], HTTP_ANCHOR);
        assert_eq!(policy["spec"], anchor_security_spec(HTTP_GATEWAY));
        assert_eq!(policy["spec"]["targetRefs"][0]["name"], HTTP_ANCHOR);
    }

    /// The tailnet Gateway's objects: its anchor on the HTTPS listener, and
    /// each of Pyo's own routes with the idle rate limit services' ts.net
    /// routes carry, so the Tailnet switch never changes that listener.
    #[test]
    fn pyos_own_tailnet_routes_carry_their_policy() {
        let own = TailnetOwn { dashboard: Some("pyo.tail1234.ts.net".into()), registry: Some("registry.tail1234.ts.net".into()), sandboxes: None };
        let objs = tailnet_objects_with(&[], &["pyo-tls--pyo".into()], &own, true);
        let find = |kind: &str, name: &str| objs.iter().find(|o| o["kind"] == kind && o["metadata"]["name"] == name).cloned();
        for name in [TAILNET_DASHBOARD.0, TAILNET_REGISTRY.0] {
            let p = find("BackendTrafficPolicy", name).unwrap();
            assert_eq!(p["spec"]["targetRefs"][0]["name"], name);
            assert_eq!(p["spec"]["rateLimit"], crate::firewall::idle_rate_limit());
        }
        assert!(find("BackendTrafficPolicy", TAILNET_SANDBOXES.0).is_none());
        assert!(find("HTTPRoute", TAILNET_ANCHOR).is_some());
        assert_eq!(find("BackendTrafficPolicy", TAILNET_ANCHOR).unwrap()["spec"], anchor_policy_spec(TAILNET_GATEWAY));
        assert_eq!(find("ClientTrafficPolicy", TAILNET_GATEWAY).unwrap()["spec"], tailnet_client_policy_for(true));
        // Another cluster: the anchor still, none of Pyo's own.
        let other = tailnet_objects(&[], &[], &TailnetOwn::default());
        assert!(other.iter().any(|o| o["metadata"]["name"] == TAILNET_ANCHOR));
        assert!(!other.iter().any(|o| o["metadata"]["name"] == TAILNET_DASHBOARD.0));
    }

    /// Websites' visitors are their connection's address (or a PROXY
    /// protocol header's), never what X-Forwarded-For says: nothing Pyo runs
    /// in front of the proxies adds it, so any client that reaches them
    /// directly (a tailnet device, the servers' own network) could name any
    /// address past the firewall. The admission policy holds the agent to
    /// these, so it can't write one that trusts the header either.
    #[test]
    fn websites_never_trust_forwarded_addresses() {
        for https in [false, true] {
            let variants = client_policy_variants(https);
            assert_eq!(variants.len(), if https { 16 } else { 2 });
            for spec in &variants {
                assert_eq!(spec["clientIPDetection"], json!({ "directSourceIP": {} }));
                assert!(!spec.to_string().contains("xForwardedFor"), "{spec}");
                assert!(!spec.to_string().contains("100.64.0.0/10"), "{spec}");
            }
        }
        // Only a service's own HTTPS behind a CDN may read X-Forwarded-For,
        // from narrow trusted ranges (cdn_policy_trusts_only_the_cdn):
        // never a hop count or a custom header.
        let admission = json!(crate::rbac::admission("w", "g")).to_string();
        assert!(!admission.contains("numTrustedHops") && !admission.contains("customHeader"));
        let re = |r: &str, c: &str| regex::Regex::new(r).unwrap().is_match(c);
        for ok in [
            "173.245.48.0/20",
            "104.16.0.0/13",
            "10.0.0.0/8",
            "203.0.113.7/32",
        ] {
            assert!(re(TRUSTED_V4_RE, ok), "{ok}");
        }
        for bad in ["0.0.0.0/0", "0.0.0.0/7", "1.2.3.4", "1.2.3.4/33"] {
            assert!(!re(TRUSTED_V4_RE, bad), "{bad}");
        }
        for ok in ["2400:cb00::/32", "2a06:98c0::/29", "::1/128"] {
            assert!(re(TRUSTED_V6_RE, ok), "{ok}");
        }
        for bad in ["::/0", "2000::/3", "2400::/23", "::1/129"] {
            assert!(!re(TRUSTED_V6_RE, bad), "{bad}");
        }
    }

    /// A website behind a CDN reads the visitor from X-Forwarded-For only
    /// on its own HTTPS listeners, and only from the CDN's ranges: never
    /// a custom header (trusted from anyone), never a hop count.
    #[test]
    fn cdn_policy_trusts_only_the_cdn() {
        let trusted = vec!["173.245.48.0/20".to_owned(), "2400:cb00::/32".to_owned()];
        for w in [
            WebSettings::default(),
            WebSettings {
                origin_pull: true,
                proxy_protocol: true,
                ..Default::default()
            },
        ] {
            let spec = cdn_client_policy_spec("cloudflare", "ns-web", &["h-1".into(), "h-2".into()], w, &trusted);
            assert_eq!(
                spec["clientIPDetection"],
                json!({ "xForwardedFor": { "trustedCIDRs": trusted } })
            );
            assert!(spec.get("targetSelectors").is_none());
            assert_eq!(
                spec["targetRefs"][1],
                json!({ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": "ns-web", "sectionName": "h-2" })
            );
            // The rest as every website's HTTPS has it.
            let base = client_policy_spec(true, w);
            for k in ["connection", "tls", "proxyProtocol", "timeout"] {
                assert_eq!(spec.get(k), base.get(k), "{k}");
            }
            assert!(!spec.to_string().contains("numTrustedHops"));
            assert!(!spec.to_string().contains("customHeader"));
        }
    }

    /// A header that names the visitor reaches Pyo's API or a service only
    /// when a CDN that alone can connect set it: on every listener else
    /// (plain HTTP, HTTPS without origin pull, the tailnet), the proxies
    /// remove each one a client sent, CF-Connecting-IP first. Behind
    /// Cloudflare only Cloudflare's own pass. X-Forwarded-For is never
    /// removed: the proxies append to it and Pyo reads it right to left.
    #[test]
    fn visitor_headers_only_from_a_cdn() {
        let removed = |spec: &Value| -> Vec<String> {
            spec["headers"]["earlyRequestHeaders"]["remove"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h.as_str().unwrap().to_owned())
                .collect()
        };
        let all: Vec<String> = CDN_VISITOR_HEADERS
            .iter()
            .chain(OTHER_VISITOR_HEADERS.iter())
            .map(|h| h.to_string())
            .collect();
        for h in ["cf-connecting-ip", "true-client-ip", "x-real-ip", "forwarded"] {
            assert!(all.iter().any(|a| a == h), "{h}");
        }
        assert!(!all.iter().any(|h| h == "x-forwarded-for"));
        // Header names the CRD takes: lowercase tokens, no repeats.
        let mut sorted = all.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), all.len());
        assert!(all.iter().all(|h| h.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')));

        for https in [false, true] {
            for spec in client_policy_variants(https) {
                // Only the settings' headers and the underscore rule.
                assert_eq!(spec["headers"].as_object().unwrap().len(), 2, "{spec}");
                assert_eq!(spec["headers"]["withUnderscoresAction"], "DropHeader");
                assert_eq!(spec["headers"]["earlyRequestHeaders"].as_object().unwrap().len(), 2);
                // Envoy Gateway's own headers go on every listener.
                assert_eq!(
                    spec["headers"]["earlyRequestHeaders"]["removeOnMatch"],
                    json!([{ "type": "Prefix", "value": "x-eg-internal-" }])
                );
                let origin_pull = spec["tls"]["clientValidation"].is_object();
                if origin_pull {
                    // Only the CDN gets through: its headers pass, the rest go.
                    assert_eq!(removed(&spec), OTHER_VISITOR_HEADERS);
                } else {
                    assert_eq!(removed(&spec), all, "https {https}");
                }
            }
        }
        // Behind Cloudflare: Cloudflare's own pass, origin pull or not.
        for w in [
            WebSettings::default(),
            WebSettings {
                origin_pull: true,
                proxy_protocol: false,
                ..Default::default()
            },
        ] {
            let cdn = cdn_client_policy_spec("cloudflare", "ns-web", &["h-1".into()], w, &["173.245.48.0/20".into()]);
            let r = removed(&cdn);
            assert!(!r.iter().any(|h| h == "cf-connecting-ip" || h == "cf-connecting-ipv6"), "{r:?}");
            assert_eq!(cdn["headers"]["earlyRequestHeaders"]["removeOnMatch"], visitor_headers(&[])["earlyRequestHeaders"]["removeOnMatch"]);
            for h in ["true-client-ip", "fastly-client-ip", "x-real-ip", "x-client-ip", "forwarded"] {
                assert!(r.iter().any(|x| x == h), "{h}");
            }
        }
        // A CDN Pyo doesn't know keeps nothing.
        assert_eq!(visitor_headers(cdn_own_headers("other")), visitor_headers(&[]));
        // The tailnet listeners: everything goes, and that's all the policy sets.
        let tn = tailnet_client_policy_spec();
        assert_eq!(removed(&tn), all);
        assert_eq!(tn["headers"], visitor_headers(&[]));
        assert_eq!(
            tn["targetRefs"],
            json!([{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": TAILNET_GATEWAY }])
        );
        assert!(tn.get("clientIPDetection").is_none());
        let objects = tailnet_objects(&[], &[], &TailnetOwn::default());
        assert!(objects.iter().any(|o| o["kind"] == "ClientTrafficPolicy" && o["metadata"]["name"] == TAILNET_GATEWAY && o["spec"] == tn));
    }

    /// Every website's listeners keep a quiet WebSocket or stream open for
    /// an hour (Envoy closes them after 5 minutes by default), and the
    /// admission policy lets the agent write that, behind a CDN too.
    #[test]
    fn websites_keep_quiet_streams_open() {
        for https in [false, true] {
            for spec in client_policy_variants(https) {
                assert_eq!(spec["timeout"], json!({ "http": { "streamIdleTimeout": "1h" } }));
            }
        }
        let cdn = cdn_client_policy_spec("cloudflare", "ns-web", &["h-1".into()], WebSettings::default(), &["173.245.48.0/20".into()]);
        assert_eq!(cdn["timeout"]["http"]["streamIdleTimeout"], "1h");
        let policy = crate::rbac::admission("w", "g")[0].to_string();
        assert!(policy.contains("'proxyProtocol', 'timeout', 'http3', 'http2', 'path']"));
        // A request's own limit: 5 minutes unless the service sets one, 0 is none.
        assert_eq!(request_timeout(None), "300s");
        assert_eq!(request_timeout(Some(0)), "0s");
        assert_eq!(request_timeout(Some(90)), "90s");
        assert_eq!(request_timeout(Some(99_999)), "3600s");
    }

    /// The fixed objects, for checking them against a cluster:
    /// `cargo test -p pyo-proto print_objects -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_objects() {
        let issuers: Vec<Value> = cluster_issuers().iter().map(|(n, spec)| json!({ "apiVersion": "cert-manager.io/v1", "kind": "ClusterIssuer", "metadata": { "name": n }, "spec": spec })).collect();
        for o in [
            envoy_proxy(GEOIP_IMAGE_DEFAULT, true),
            envoy_proxy(GEOIP_IMAGE_DEFAULT, false),
            gateway_class(),
            http_gateway(),
            client_policy(false, WebSettings::default()),
            client_policy(
                true,
                WebSettings {
                    origin_pull: true,
                    proxy_protocol: true,
                    ..Default::default()
                },
            ),
        ]
        .into_iter()
        .chain(issuers)
        .chain(tailnet_objects(
            &tailnet_server_cidrs(["10.42.0.0/24"]),
            &[tailnet_tls_secret("pyo")],
            &TailnetOwn::default(),
        ))
        .chain([cert_manager_chart(), envoy_gateway_chart()])
        {
            println!("{o}");
        }
    }

    #[test]
    fn cel_literals() {
        assert_eq!(
            cel_literal(&json!({ "a": ["x'y", 1] })),
            "{'a': dyn([dyn('x\\'y'), dyn(1)])}"
        );
        assert_eq!(cel_literal(&json!("a\nb\\c")), "'a\\nb\\\\c'");
    }
}
