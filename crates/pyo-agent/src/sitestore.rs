//! The cluster's own store for its static sites' files (pyo-proto system.rs
//! `STATIC_STORE_*`), on a Pyo with no store of its own (Pyo Cloud):
//! Garage, in Pyo Static's bundle.
//!
//! - Its secrets and keys are made here and never leave the cluster. The
//!   agent may write the bundle's Secrets but not read them back, so it
//!   keeps its own copy in pyo-system ([`store_keys`]: the RPC secret, the
//!   admin token and `pyo-static`'s read key) and fills the bundle's empty
//!   Secrets from it before each apply ([`fill`]): the same each time. The
//!   builders' key is kept there too ([`write_key`]), copied into each
//!   builder's settings (builder.rs).
//! - Once Garage runs, [`setup`] puts its node in the layout, imports both
//!   keys and makes the bucket: the builders' key reads and writes it,
//!   `pyo-static`'s only reads. Each step only when needed.
//! - [`keeper`] deletes the folders Pyo no longer keeps, from a list Pyo
//!   signs for this cluster (api.rs `static_removed`), then says so. From
//!   this store and from Pyo Storage (storage.rs), which takes this one's
//!   place: a folder may be in both while the files move.

use std::time::Duration;

use anyhow::{Context, bail};
use k8s_openapi::api::{apps::v1::StatefulSet, core::v1::Secret};
use kube::{Api, api::PostParams};
use pyo_proto::{
    bundles::SystemBundle,
    s3::{self, Key},
    system::{
        SITE_STORE_WRITE, STATIC_NS, STATIC_STORE_ADMIN, STATIC_STORE_BUCKET, STATIC_STORE_KEYS,
        STATIC_STORE_NAME, STATIC_STORE_READ, STATIC_STORE_REGION,
    },
};
use serde_json::{Map, Value, json};

use crate::{Agent, MANAGER};

/// Where the builders' key is kept.
const SYSTEM_NS: &str = "pyo-system";
/// The node's zone in the layout (one node: any name).
const ZONE: &str = "pyo";

pub(crate) fn field(s: &Secret, k: &str) -> Option<String> {
    let v = s.data.as_ref()?.get(k)?;
    String::from_utf8(v.0.clone())
        .ok()
        .filter(|v| !v.is_empty())
}

pub(crate) async fn read(kube: &kube::Client, ns: &str, name: &str) -> anyhow::Result<Option<Secret>> {
    Ok(Api::<Secret>::namespaced(kube.clone(), ns)
        .get_opt(name)
        .await?)
}

/// A Secret of the agent's in pyo-system with these `fields`: what it
/// holds, else made with `fresh` (the first made wins when two are made at
/// once).
pub(crate) async fn kept(
    kube: &kube::Client,
    name: &str,
    fields: &[&str],
    fresh: impl Fn() -> Map<String, Value>,
) -> anyhow::Result<Map<String, Value>> {
    let of = |s: &Secret| -> Option<Map<String, Value>> {
        fields
            .iter()
            .map(|f| field(s, f).map(|v| ((*f).to_owned(), json!(v))))
            .collect()
    };
    if let Some(m) = read(kube, SYSTEM_NS, name).await?.as_ref().and_then(of) {
        return Ok(m);
    }
    let m = fresh();
    let secret: Secret = serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": name, "namespace": SYSTEM_NS, "labels": { "app.kubernetes.io/managed-by": MANAGER } },
        "stringData": m,
    }))?;
    match Api::<Secret>::namespaced(kube.clone(), SYSTEM_NS)
        .create(&PostParams::default(), &secret)
        .await
    {
        Ok(_) => Ok(m),
        Err(kube::Error::Api(e)) if e.code == 409 => read(kube, SYSTEM_NS, name)
            .await?
            .as_ref()
            .and_then(of)
            .with_context(|| format!("{name} was made meanwhile but can't be read")),
        Err(e) => Err(e.into()),
    }
}

/// The store's secrets, new: its RPC secret, admin token and
/// `pyo-static`'s read key.
fn fresh_keys() -> Map<String, Value> {
    let k = s3::new_key();
    let mut m = Map::new();
    m.insert("rpc-secret".into(), json!(s3::random_hex(32)));
    m.insert("admin-token".into(), json!(s3::random_hex(32)));
    m.insert("read-key-id".into(), json!(k.id));
    m.insert("read-secret".into(), json!(k.secret));
    m
}

/// The store's secrets, kept in pyo-system ([`STATIC_STORE_KEYS`]).
pub(crate) async fn store_keys(kube: &kube::Client) -> anyhow::Result<Map<String, Value>> {
    kept(
        kube,
        STATIC_STORE_KEYS,
        &["rpc-secret", "admin-token", "read-key-id", "read-secret"],
        fresh_keys,
    )
    .await
}

/// What each of the bundle's store Secrets holds, from the kept secrets.
fn bundle_secret(name: &str, keys: &Map<String, Value>) -> Option<Value> {
    let pick = |pairs: &[(&str, &str)]| {
        Value::Object(
            pairs
                .iter()
                .map(|(to, from)| ((*to).to_owned(), keys[*from].clone()))
                .collect(),
        )
    };
    match name {
        STATIC_STORE_ADMIN => Some(pick(&[
            ("rpc-secret", "rpc-secret"),
            ("admin-token", "admin-token"),
        ])),
        STATIC_STORE_READ => Some(pick(&[
            ("key-id", "read-key-id"),
            ("secret", "read-secret"),
        ])),
        _ => None,
    }
}

/// Fills in the bundle's store Secrets from the kept secrets: the old
/// store's two, or only `pyo-static`'s read key where the files are in
/// Pyo Storage (storage.rs). Without them (pyo-system unreadable) they
/// stay empty, and Garage and `pyo-static` wait for them.
pub async fn fill(agent: &Agent, bundle: &mut SystemBundle) {
    if !bundle.objects.iter().any(|o| {
        o["kind"] == "Secret"
            && (o["metadata"]["name"] == STATIC_STORE_ADMIN
                || o["metadata"]["name"] == STATIC_STORE_READ)
    }) {
        return;
    }
    let keys = match store_keys(&agent.kube).await {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "couldn't keep the static sites' store secrets");
            return;
        }
    };
    for o in &mut bundle.objects {
        let name = o["metadata"]["name"].as_str().unwrap_or("").to_owned();
        if o["kind"] == "Secret"
            && let Some(data) = bundle_secret(&name, &keys)
        {
            o["stringData"] = data;
        }
    }
}

/// The builders' key to the store, kept in pyo-system.
pub async fn write_key(kube: &kube::Client) -> anyhow::Result<Key> {
    let m = kept(kube, SITE_STORE_WRITE, &["key-id", "secret"], || {
        let k = s3::new_key();
        let mut m = Map::new();
        m.insert("key-id".into(), json!(k.id));
        m.insert("secret".into(), json!(k.secret));
        m
    })
    .await?;
    Ok(Key {
        id: m["key-id"].as_str().unwrap_or("").to_owned(),
        secret: m["secret"].as_str().unwrap_or("").to_owned(),
    })
}

/// Whether this cluster has the store: its StatefulSet is there.
pub(crate) async fn installed(kube: &kube::Client) -> anyhow::Result<bool> {
    Ok(Api::<StatefulSet>::namespaced(kube.clone(), STATIC_NS)
        .get_opt(STATIC_STORE_NAME)
        .await?
        .is_some())
}

/// A store's admin API (v2), with its token.
pub(crate) struct Admin {
    pub http: reqwest::Client,
    pub base: String,
    pub token: String,
}

impl Admin {
    pub(crate) async fn call(
        &self,
        method: reqwest::Method,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> anyhow::Result<(u16, Value)> {
        let query: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{k}={}", s3::enc(v, false)))
            .collect();
        let url = match query.is_empty() {
            true => format!("{}/v2/{endpoint}", self.base),
            false => format!("{}/v2/{endpoint}?{}", self.base, query.join("&")),
        };
        let mut req = self
            .http
            .request(method, url)
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(30));
        if let Some(b) = &body {
            req = req.json(b);
        }
        let res = req
            .send()
            .await
            .with_context(|| format!("the store's admin API ({endpoint})"))?;
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    pub(crate) async fn ok(
        &self,
        method: reqwest::Method,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> anyhow::Result<Value> {
        let (status, v) = self.call(method, endpoint, query, body).await?;
        if !(200..300).contains(&status) {
            bail!(
                "the store answered {endpoint} with {status}: {}",
                v["message"].as_str().unwrap_or("")
            );
        }
        Ok(v)
    }
}

/// Whether the layout has the node.
fn in_layout(layout: &Value, node: &str) -> bool {
    layout["roles"]
        .as_array()
        .is_some_and(|r| r.iter().any(|x| x["id"] == node))
}

/// Sets the store up: its node in the layout, both keys imported, the
/// bucket made, each key allowed what it may do. Each step only when
/// needed, so it's safe to run again.
pub async fn setup(kube: &kube::Client) -> anyhow::Result<()> {
    let keys = store_keys(kube).await?;
    let token = keys["admin-token"].as_str().unwrap_or("").to_owned();
    let write = write_key(kube).await?;
    let a = Admin {
        http: reqwest::Client::new(),
        base: pyo_proto::system::static_store_admin_url(),
        token,
    };
    let read_key = read_key(&keys);
    set_up(
        &a,
        &[(&write, "pyo-builders"), (&read_key, "pyo-static")],
        &[(STATIC_STORE_BUCKET, vec![(&write, true), (&read_key, false)])],
    )
    .await
}

/// `pyo-static`'s read key, from the kept secrets.
pub(crate) fn read_key(keys: &Map<String, Value>) -> Key {
    Key {
        id: keys["read-key-id"].as_str().unwrap_or("").to_owned(),
        secret: keys["read-secret"].as_str().unwrap_or("").to_owned(),
    }
}

/// A one-node Garage set up over its admin API: its node in the layout,
/// `keys` imported (with their names), and each of `buckets` made with
/// the keys it allows (true: read and write, false: read only).
pub(crate) async fn set_up(
    a: &Admin,
    keys: &[(&Key, &str)],
    buckets: &[(&str, Vec<(&Key, bool)>)],
) -> anyhow::Result<()> {
    use reqwest::Method;
    let node = a
        .ok(Method::GET, "GetNodeInfo", &[("node", "self")], None)
        .await?;
    let (id, info) = node["success"]
        .as_object()
        .and_then(|m| m.iter().next())
        .context("the store didn't say which node it is")?;
    let layout = a.ok(Method::GET, "GetClusterLayout", &[], None).await?;
    if !in_layout(&layout, id) {
        // Capacity only weighs nodes against each other; with one, its disk.
        let capacity = info["dataPartition"]["total"]
            .as_u64()
            .filter(|c| *c > 0)
            .unwrap_or(1 << 40);
        a.ok(
            Method::POST,
            "UpdateClusterLayout",
            &[],
            Some(
                json!({ "roles": [{ "id": id, "zone": ZONE, "capacity": capacity, "tags": [] }] }),
            ),
        )
        .await?;
        let version = layout["version"].as_u64().unwrap_or(0) + 1;
        let (status, v) = a
            .call(
                Method::POST,
                "ApplyClusterLayout",
                &[],
                Some(json!({ "version": version })),
            )
            .await?;
        if !(200..300).contains(&status)
            && !in_layout(&a.ok(Method::GET, "GetClusterLayout", &[], None).await?, id)
        {
            bail!(
                "the store answered ApplyClusterLayout with {status}: {}",
                v["message"].as_str().unwrap_or("")
            );
        }
        tracing::info!(store = %a.base, "store: node added to the layout");
    }
    for (k, name) in keys {
        match a
            .call(Method::GET, "GetKeyInfo", &[("id", k.id.as_str())], None)
            .await?
        {
            (200, _) => {}
            (404, _) => {
                a.ok(
                    Method::POST,
                    "ImportKey",
                    &[],
                    Some(json!({ "accessKeyId": k.id, "secretAccessKey": k.secret, "name": name })),
                )
                .await?;
            }
            (s, v) => bail!(
                "couldn't read the store's key {name} ({s}: {})",
                v["message"].as_str().unwrap_or("")
            ),
        }
    }
    for (bucket_name, allowed) in buckets {
        let bucket_name: &str = bucket_name;
        let bucket = match a
            .call(
                Method::GET,
                "GetBucketInfo",
                &[("globalAlias", bucket_name)],
                None,
            )
            .await?
        {
            (200, v) => v,
            (404, _) => match a
                .call(
                    Method::POST,
                    "CreateBucket",
                    &[],
                    Some(json!({ "globalAlias": bucket_name })),
                )
                .await?
            {
                (200, v) => v,
                (409, _) => {
                    a.ok(
                        Method::GET,
                        "GetBucketInfo",
                        &[("globalAlias", bucket_name)],
                        None,
                    )
                    .await?
                }
                (s, v) => bail!(
                    "couldn't make the store's bucket {bucket_name} ({s}: {})",
                    v["message"].as_str().unwrap_or("")
                ),
            },
            (s, v) => bail!(
                "couldn't read the store's bucket {bucket_name} ({s}: {})",
                v["message"].as_str().unwrap_or("")
            ),
        };
        let bucket_id = bucket["id"]
            .as_str()
            .with_context(|| format!("the store's bucket {bucket_name} has no id"))?;
        for (k, write) in allowed.iter() {
            a.ok(
                Method::POST,
                "AllowBucketKey",
                &[],
                Some(json!({ "bucketId": bucket_id, "accessKeyId": k.id, "permissions": { "read": true, "write": write, "owner": false } })),
            )
            .await?;
        }
    }
    Ok(())
}

/// The free and total bytes of the disk a store keeps its files on.
pub(crate) async fn disk(a: &Admin) -> anyhow::Result<(u64, u64)> {
    let node = a
        .ok(reqwest::Method::GET, "GetNodeInfo", &[("node", "self")], None)
        .await?;
    let (_, info) = node["success"]
        .as_object()
        .and_then(|m| m.iter().next())
        .context("the store didn't say which node it is")?;
    Ok((
        info["dataPartition"]["available"].as_u64().unwrap_or(0),
        info["dataPartition"]["total"].as_u64().unwrap_or(0),
    ))
}

/// [`setup`] once the store answers: tried every 10 seconds for up to 15
/// minutes (its image may still be coming), after the bundle is applied.
pub async fn setup_when_ready(kube: kube::Client) {
    let mut last = String::new();
    for i in 0..90 {
        match setup(&kube).await {
            Ok(()) => {
                tracing::info!("static sites' store is set up");
                return;
            }
            Err(e) => {
                let why = format!("{e:#}");
                // Said when it changes, and each minute, while it's tried.
                if why != last || i % 6 == 0 {
                    tracing::info!(error = %why, "static sites' store isn't set up yet");
                }
                last = why;
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    tracing::warn!(error = %last, "couldn't set up the static sites' store");
}

/// Deletes a folder's files from the store at `base`; one already gone
/// is fine.
async fn delete_folder(
    http: &reqwest::Client,
    key: &Key,
    base: &str,
    deploy: &str,
    files: &[String],
) -> anyhow::Result<()> {
    for f in files {
        let object = pyo_proto::system::static_store_object(deploy, f);
        let (url, headers) = s3::signed(
            "DELETE",
            base,
            STATIC_STORE_BUCKET,
            &object,
            s3::EMPTY_SHA256,
            STATIC_STORE_REGION,
            key,
        );
        let res = headers
            .into_iter()
            .fold(http.delete(&url), |r, (k, v)| r.header(k, v))
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        if !res.status().is_success() && res.status() != reqwest::StatusCode::NOT_FOUND {
            bail!("the store answered {} deleting {object}", res.status());
        }
    }
    Ok(())
}

/// The stores a removed folder's files may be in: the old one while it's
/// here, Pyo Storage once it's set up. Its files may be in both while
/// they move.
pub(crate) fn stores(old: bool, storage: bool) -> Vec<String> {
    let mut out = vec![];
    if old {
        out.push(pyo_proto::system::static_store_url());
    }
    if storage {
        out.push(pyo_proto::system::storage_url());
    }
    out
}

/// The folders Pyo no longer keeps, deleted from the stores; without
/// either here (removed, and their files with them) they're only
/// confirmed. Never while files move between them (storage.rs).
async fn clean(agent: &Agent, bases: &[String]) -> anyhow::Result<()> {
    let _moving = crate::storage::moving().lock().await;
    let removed = agent.api.static_removed().await?;
    if removed.is_empty() {
        return Ok(());
    }
    let mut done = vec![];
    if bases.is_empty() {
        done = removed.into_iter().map(|(d, _)| d).collect();
    } else {
        let key = write_key(&agent.kube).await?;
        let http = reqwest::Client::new();
        'folders: for (deploy, files) in &removed {
            for base in bases {
                if let Err(e) = delete_folder(&http, &key, base, deploy, files).await {
                    tracing::warn!(deploy = %deploy, error = %format!("{e:#}"), "couldn't delete a static site's folder");
                    continue 'folders;
                }
            }
            done.push(deploy.clone());
        }
    }
    if !done.is_empty() {
        agent.api.static_removed_done(&done).await?;
        tracing::info!(
            folders = done.len(),
            "deleted static sites' folders from the store"
        );
    }
    Ok(())
}

/// Every 10 minutes: the old store set up (again, if it's here and
/// something was missed), then the folders Pyo no longer keeps deleted.
pub async fn keeper(agent: Agent) {
    let mut tick = tokio::time::interval(Duration::from_secs(600));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let old = match installed(&agent.kube).await {
            Ok(s) => s,
            // Not known: nothing deleted, nothing confirmed.
            Err(_) => continue,
        };
        if old && let Err(e) = setup(&agent.kube).await {
            tracing::warn!(error = %format!("{e:#}"), "the static sites' store isn't set up");
            continue;
        }
        let storage = match crate::storage::installed(&agent.kube).await {
            // Installed but not set up yet: its folders wait for it.
            Ok(true) if !crate::storage::report().ready => continue,
            Ok(s) => s,
            Err(_) => continue,
        };
        // An older Pyo has no such list: quietly nothing to do.
        if let Err(e) = clean(&agent, &stores(old, storage)).await {
            tracing::debug!(error = %format!("{e:#}"), "couldn't clean the static sites' store");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundles_secrets_come_from_the_kept_ones() {
        let keys = fresh_keys();
        assert_eq!(keys["rpc-secret"].as_str().unwrap().len(), 64);
        assert_eq!(keys["admin-token"].as_str().unwrap().len(), 64);
        assert!(keys["read-key-id"].as_str().unwrap().starts_with("GK"));
        let admin = bundle_secret(STATIC_STORE_ADMIN, &keys).unwrap();
        assert_eq!(
            admin,
            json!({ "rpc-secret": keys["rpc-secret"], "admin-token": keys["admin-token"] })
        );
        let read = bundle_secret(STATIC_STORE_READ, &keys).unwrap();
        assert_eq!(
            read,
            json!({ "key-id": keys["read-key-id"], "secret": keys["read-secret"] })
        );
        // The same kept secrets give the same Secrets each apply.
        assert_eq!(bundle_secret(STATIC_STORE_READ, &keys).unwrap(), read);
        assert!(bundle_secret("pyo-static-login", &keys).is_none());
        let layout = json!({ "roles": [{ "id": "n1" }] });
        assert!(in_layout(&layout, "n1") && !in_layout(&layout, "n2"));
        // A removed folder goes from every store it may be in.
        assert!(stores(false, false).is_empty());
        assert_eq!(
            stores(true, true),
            [
                pyo_proto::system::static_store_url(),
                pyo_proto::system::storage_url()
            ]
        );
        assert_eq!(stores(false, true), [pyo_proto::system::storage_url()]);
    }
}
