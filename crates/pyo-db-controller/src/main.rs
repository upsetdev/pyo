//! pyo-db-controller runs Pyo's built-in databases on a cluster: Postgres
//! through CloudNativePG, Valkey with Sentinel and MySQL through MOCO, from
//! the Database resources the Pyo agent writes.
//!
//! ```text
//! PYO_DB_POSTGRES_IMAGE     Postgres image repository; the version is the tag (ghcr.io/cloudnative-pg/postgresql)
//! PYO_DB_POSTGRES_IMAGE_<major>  Pyo's Postgres image for that version (16, 17, 18), used instead
//! PYO_DB_VALKEY_IMAGE       Valkey image repository (docker.io/valkey/valkey)
//! PYO_DB_VALKEY_BUNDLE_IMAGE  Valkey 8.1 with its modules, run while a Database loads any (docker.io/valkey/valkey-bundle:8.1.12@sha256:...)
//! PYO_DB_PYO_KV_IMAGE       pyo-kv image (ghcr.io/upsetdev/pyo-kv:latest)
//! PYO_DB_MYSQL_IMAGE        MySQL 8.4's mysqld image (ghcr.io/cybozu-go/moco/mysql:8.4.10.1)
//! PYO_DB_DEFAULT_POSTGRES   version when a Database doesn't say (18)
//! PYO_DB_DEFAULT_VALKEY     version when a Database doesn't say (8.1)
//! PYO_DB_CLUSTER_DOMAIN     the cluster's DNS domain (cluster.local)
//! PYO_DB_PROBE_ADDR         health endpoint (0.0.0.0:8081)
//! POD_NAME, POD_NAMESPACE   this replica and where its Lease lives (leader election)
//! ```

mod controller;
mod crd;
mod extensions;
mod history;
mod import;
mod leader;
mod modules;
mod mysql;
mod postgres;
mod valkey;

use std::sync::Arc;

use futures::StreamExt;
use k8s_openapi::api::apps::v1::{Deployment, StatefulSet};
use kube::{
    Api, Client, CustomResourceExt,
    api::{DynamicObject, GroupVersionKind},
    core::ApiResource,
    runtime::{
        Controller, Predicate, WatchStreamExt,
        events::{Recorder, Reporter},
        predicates, reflector, watcher,
    },
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// valkey-bundle 8.1.12 (Valkey 8.1.12 with valkey-json 1.0.3, valkey-bloom
/// 1.0.1 and valkey-search 1.0.3), the multi-platform index, from Docker
/// Hub by digest (deploy/mirrors.txt).
const VALKEY_BUNDLE: &str = "docker.io/valkey/valkey-bundle:8.1.12@sha256:ca9d1c30a6b3c30de34691ff5ddff6fb77f5c8c727a63723c62d8ebd280e7921";

fn env(k: &str, def: &str) -> String {
    std::env::var(k)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| def.to_owned())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("print-crd") {
        // The schema derived from the Rust types (deploy/crd.yaml adds the
        // validation rules on top).
        println!("{}", serde_json::to_string_pretty(&crd::Database::crd())?);
        return Ok(());
    }
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .ok();
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let client = Client::try_default().await?;
    let pod = env("POD_NAME", "pyo-db-controller");
    let ctx = Arc::new(controller::Ctx {
        client: client.clone(),
        recorder: Recorder::new(
            client.clone(),
            Reporter {
                controller: controller::OWNER.into(),
                instance: Some(pod.clone()),
            },
        ),
        announced: Default::default(),
        pruned: Default::default(),
        handed_over: Default::default(),
        started: postgres::rfc3339(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64),
        ),
        images: controller::Images {
            postgres_repo: env("PYO_DB_POSTGRES_IMAGE", "ghcr.io/cloudnative-pg/postgresql"),
            postgres: ["16", "17", "18"]
                .iter()
                .filter_map(|m| {
                    std::env::var(format!("PYO_DB_POSTGRES_IMAGE_{m}"))
                        .ok()
                        .filter(|v| !v.is_empty())
                        .map(|v| (m.to_string(), v))
                })
                .collect(),
            valkey_repo: env("PYO_DB_VALKEY_IMAGE", "docker.io/valkey/valkey"),
            valkey_bundle: env("PYO_DB_VALKEY_BUNDLE_IMAGE", VALKEY_BUNDLE),
            pyo_kv: env("PYO_DB_PYO_KV_IMAGE", "ghcr.io/upsetdev/pyo-kv:latest"),
            mysql_84: env(
                "PYO_DB_MYSQL_IMAGE",
                "ghcr.io/cybozu-go/moco/mysql:8.4.10.1",
            ),
        },
        default_postgres: env("PYO_DB_DEFAULT_POSTGRES", "18"),
        default_valkey: env("PYO_DB_DEFAULT_VALKEY", "8.1"),
        domain: env("PYO_DB_CLUSTER_DOMAIN", "cluster.local"),
    });
    tokio::spawn(probes(env("PYO_DB_PROBE_ADDR", "0.0.0.0:8081")));
    tracing::info!(images = ?ctx.images, "starting");

    // Replicas take turns: only the one holding the lease reconciles.
    let leader = leader::Leader::new(client.clone(), &env("POD_NAMESPACE", "pyo-databases"), pod);
    leader.acquire().await;
    tracing::info!("leading");

    let ours = watcher::Config::default().labels(&format!(
        "{}={}",
        controller::LABEL_MANAGED_BY,
        controller::OWNER
    ));
    // Reconcile on spec changes, not on the status this controller writes:
    // read replicas' lag changes all the time, and each status write would
    // otherwise start the next reconcile at once.
    let (reader, writer) = reflector::store();
    let databases = watcher(
        Api::<crd::Database>::all(client.clone()),
        watcher::Config::default(),
    )
    .default_backoff()
    .reflect(writer)
    .applied_objects()
    .predicate_filter(
        predicates::generation
            .combine(predicates::labels)
            .combine(predicates::annotations),
        Default::default(),
    );
    let cnpg = ApiResource::from_gvk(&GroupVersionKind::gvk("postgresql.cnpg.io", "v1", "Cluster"));
    let moco = ApiResource::from_gvk(&GroupVersionKind::gvk("moco.cybozu.com", "v1beta2", "MySQLCluster"));
    let run = Controller::for_stream(databases, reader)
        .owns(Api::<StatefulSet>::all(client.clone()), ours.clone())
        .owns(Api::<Deployment>::all(client.clone()), ours.clone())
        // The operators' clusters: a pass as soon as one is ready, fails or
        // changes primary, instead of at the next requeue (up to 10s).
        .owns_stream_with(operator_clusters(&client, &cnpg, ours.clone()), cnpg)
        .owns_stream_with(operator_clusters(&client, &moco, ours), moco)
        .shutdown_on_signal()
        .run(controller::reconcile, controller::error_policy, ctx)
        .for_each(|r| async move {
            if let Err(e) = r {
                tracing::debug!(error = %e, "reconcile");
            }
        });
    tokio::select! {
        _ = run => {}
        _ = leader.hold() => {
            // Another replica leads now: stop at once, and start over as a
            // follower (the pod restarts).
            tracing::warn!("lost the lease");
            std::process::exit(1);
        }
    }
    Ok(())
}

/// Answers 200 to anything: the process is up and its loop is running.
async fn probes(addr: String) {
    let Ok(l) = tokio::net::TcpListener::bind(&addr).await else {
        tracing::warn!(%addr, "probe listener");
        return;
    };
    serve_probes(l).await;
}

/// [`probes`] on a listener. The request's head is read before the answer:
/// closing a socket with unread data resets the connection, and the kubelet
/// then counts that probe as failed.
async fn serve_probes(l: tokio::net::TcpListener) {
    while let Ok((mut s, _)) = l.accept().await {
        tokio::spawn(async move {
            // At most 8 KB and 5 seconds: a silent client holds nothing.
            let head = async {
                let mut buf = [0u8; 8192];
                let mut n = 0;
                while n < buf.len() && !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => break,
                        Ok(m) => n += m,
                    }
                }
            };
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), head).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .await;
            let _ = s.shutdown().await;
        });
    }
}

/// An operator's clusters (CloudNativePG's or MOCO's) this controller made,
/// as a trigger: only when what a pass acts on changes ([`cluster_state`]),
/// not at every status write of theirs.
fn operator_clusters(
    client: &Client,
    ar: &ApiResource,
    wc: watcher::Config,
) -> impl futures::Stream<Item = Result<DynamicObject, watcher::Error>> + Send + 'static {
    // kube's predicate_filter needs a type known at compile time: the same
    // by hand, each cluster's last state by its uid.
    let mut seen: std::collections::HashMap<String, u64> = Default::default();
    watcher(Api::<DynamicObject>::all_with(client.clone(), ar), wc)
        .default_backoff()
        .applied_objects()
        .filter(move |r| {
            let pass = match r {
                Ok(o) => {
                    let state = cluster_state(o);
                    seen.insert(o.metadata.uid.clone().unwrap_or_default(), state) != Some(state)
                }
                Err(_) => true,
            };
            futures::future::ready(pass)
        })
}

/// What a pass acts on in an operator's cluster, hashed: its generation,
/// phase, ready instances, primary and the conditions' states.
fn cluster_state(o: &DynamicObject) -> u64 {
    use std::hash::{Hash, Hasher};
    let s = &o.data["status"];
    let mut h = std::collections::hash_map::DefaultHasher::new();
    o.metadata.generation.hash(&mut h);
    for k in ["phase", "readyInstances", "currentPrimary", "currentPrimaryIndex", "syncedReplicas"] {
        s[k].to_string().hash(&mut h);
    }
    for c in s["conditions"].as_array().into_iter().flatten() {
        c["type"].to_string().hash(&mut h);
        c["status"].to_string().hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    /// A probe gets its whole answer and then the end of the stream. The
    /// request is already waiting when the connection is taken, as the
    /// kubelet's is: answered unread, the close resets the connection and
    /// the read fails.
    #[tokio::test]
    async fn a_probe_is_read_before_it_is_answered() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = tokio::net::TcpStream::connect(l.local_addr().unwrap())
            .await
            .unwrap();
        s.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        tokio::spawn(serve_probes(l));
        let mut answer = vec![];
        s.read_to_end(&mut answer).await.unwrap();
        assert_eq!(
            answer,
            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok"
        );
    }
}

#[cfg(test)]
mod operator_tests {
    use super::*;

    fn cluster(status: serde_json::Value) -> DynamicObject {
        let ar = ApiResource::from_gvk(&GroupVersionKind::gvk("postgresql.cnpg.io", "v1", "Cluster"));
        let mut o = DynamicObject::new("main", &ar);
        o.data = serde_json::json!({ "status": status });
        o
    }

    #[test]
    fn a_pass_follows_what_it_acts_on_and_nothing_else() {
        let setting_up = cluster(serde_json::json!({ "phase": "Setting up primary", "readyInstances": 0 }));
        let ready = cluster(serde_json::json!({ "phase": "Cluster in healthy state", "readyInstances": 1, "currentPrimary": "main-1" }));
        assert_ne!(cluster_state(&setting_up), cluster_state(&ready));
        // A status write that changes nothing a pass reads: no pass.
        let noisy = cluster(serde_json::json!({ "phase": "Cluster in healthy state", "readyInstances": 1, "currentPrimary": "main-1", "lastUpdate": "now" }));
        assert_eq!(cluster_state(&ready), cluster_state(&noisy));
    }
}
