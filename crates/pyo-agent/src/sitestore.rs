//! The cluster's own store for its static sites' files (pyo-proto system.rs
//! `STATIC_STORE_*`), on a Pyo with no store of its own (Pyo Cloud):
//! Garage, in Pyo Static's bundle.
//!
//! - Its secrets and keys are made here and never leave the cluster: its
//!   RPC secret and admin token and `pyo-static`'s read key, filled into
//!   the bundle's empty Secrets before it's applied and kept across applies
//!   ([`fill`]); and the builders' key ([`write_key`], in pyo-system),
//!   copied into each builder's settings (builder.rs).
//! - Once Garage runs, [`setup`] puts its node in the layout, imports both
//!   keys and makes the bucket: the builders' key reads and writes it,
//!   `pyo-static`'s only reads. Each step only when needed.
//! - [`keeper`] deletes the folders Pyo no longer keeps, from a list Pyo
//!   signs for this cluster (api.rs `static_removed`), then says so.

use std::time::Duration;

use anyhow::{Context, bail};
use k8s_openapi::api::core::v1::Secret;
use kube::{Api, api::PostParams};
use pyo_proto::{
    bundles::SystemBundle,
    s3::{self, Key},
    system::{
        SITE_STORE_WRITE, STATIC_NS, STATIC_STORE_ADMIN, STATIC_STORE_BUCKET, STATIC_STORE_READ,
        STATIC_STORE_REGION,
    },
};
use serde_json::{Map, Value, json};

use crate::{Agent, MANAGER};

/// Where the builders' key is kept.
const SYSTEM_NS: &str = "pyo-system";
/// The node's zone in the layout (one node: any name).
const ZONE: &str = "pyo";

fn field(s: &Secret, k: &str) -> Option<String> {
    let v = s.data.as_ref()?.get(k)?;
    String::from_utf8(v.0.clone())
        .ok()
        .filter(|v| !v.is_empty())
}

async fn read(kube: &kube::Client, ns: &str, name: &str) -> anyhow::Result<Option<Secret>> {
    Ok(Api::<Secret>::namespaced(kube.clone(), ns)
        .get_opt(name)
        .await?)
}

/// What a Secret of the bundle holds, made new.
fn fresh(name: &str) -> Map<String, Value> {
    let mut m = Map::new();
    if name == STATIC_STORE_ADMIN {
        m.insert("rpc-secret".into(), json!(s3::random_hex(32)));
        m.insert("admin-token".into(), json!(s3::random_hex(32)));
    } else {
        let k = s3::new_key();
        m.insert("key-id".into(), json!(k.id));
        m.insert("secret".into(), json!(k.secret));
    }
    m
}

/// The fields a Secret of the bundle has.
fn fields(name: &str) -> Option<&'static [&'static str]> {
    match name {
        STATIC_STORE_ADMIN => Some(&["rpc-secret", "admin-token"]),
        STATIC_STORE_READ => Some(&["key-id", "secret"]),
        _ => None,
    }
}

/// Fills in the bundle's store Secrets: what they hold already, else new
/// values (the first install, before the agent may read its namespace).
pub async fn fill(agent: &Agent, bundle: &mut SystemBundle) {
    for o in &mut bundle.objects {
        let name = o["metadata"]["name"].as_str().unwrap_or("").to_owned();
        let Some(want) = (o["kind"] == "Secret").then(|| fields(&name)).flatten() else {
            continue;
        };
        let have = match read(&agent.kube, STATIC_NS, &name).await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(secret = %name, error = %format!("{e:#}"), "couldn't read the store's secret: making it new");
                None
            }
        };
        let kept: Option<Map<String, Value>> = have.and_then(|s| {
            want.iter()
                .map(|f| field(&s, f).map(|v| ((*f).to_owned(), json!(v))))
                .collect()
        });
        o["stringData"] = Value::Object(kept.unwrap_or_else(|| fresh(&name)));
    }
}

/// The builders' key to the store: the one kept in pyo-system, else a new
/// one kept there (the first made wins when two are made at once).
pub async fn write_key(kube: &kube::Client) -> anyhow::Result<Key> {
    let of = |s: &Secret| {
        Some(Key {
            id: field(s, "key-id")?,
            secret: field(s, "secret")?,
        })
    };
    if let Some(k) = read(kube, SYSTEM_NS, SITE_STORE_WRITE)
        .await?
        .as_ref()
        .and_then(of)
    {
        return Ok(k);
    }
    let k = s3::new_key();
    let secret: Secret = serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": SITE_STORE_WRITE, "namespace": SYSTEM_NS, "labels": { "app.kubernetes.io/managed-by": MANAGER } },
        "stringData": { "key-id": k.id, "secret": k.secret },
    }))?;
    match Api::<Secret>::namespaced(kube.clone(), SYSTEM_NS)
        .create(&PostParams::default(), &secret)
        .await
    {
        Ok(_) => Ok(k),
        Err(kube::Error::Api(e)) if e.code == 409 => read(kube, SYSTEM_NS, SITE_STORE_WRITE)
            .await?
            .as_ref()
            .and_then(of)
            .context("the builders' store key was made meanwhile but can't be read"),
        Err(e) => Err(e.into()),
    }
}

/// The store's admin API (v2), with its token.
struct Admin {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl Admin {
    async fn call(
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

    async fn ok(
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
    use reqwest::Method;
    let admin = read(kube, STATIC_NS, STATIC_STORE_ADMIN)
        .await?
        .context("this cluster has no store for its static sites")?;
    let token = field(&admin, "admin-token").context("the store's admin token isn't there yet")?;
    let read_key = read(kube, STATIC_NS, STATIC_STORE_READ)
        .await?
        .and_then(|s| {
            Some(Key {
                id: field(&s, "key-id")?,
                secret: field(&s, "secret")?,
            })
        })
        .context("pyo-static's store key isn't there yet")?;
    let write = write_key(kube).await?;
    let a = Admin {
        http: reqwest::Client::new(),
        base: pyo_proto::system::static_store_admin_url(),
        token,
    };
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
        tracing::info!("static sites' store: node added to the layout");
    }
    for (k, name) in [(&write, "pyo-builders"), (&read_key, "pyo-static")] {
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
    let bucket = match a
        .call(
            Method::GET,
            "GetBucketInfo",
            &[("globalAlias", STATIC_STORE_BUCKET)],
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
                Some(json!({ "globalAlias": STATIC_STORE_BUCKET })),
            )
            .await?
        {
            (200, v) => v,
            (409, _) => {
                a.ok(
                    Method::GET,
                    "GetBucketInfo",
                    &[("globalAlias", STATIC_STORE_BUCKET)],
                    None,
                )
                .await?
            }
            (s, v) => bail!(
                "couldn't make the store's bucket ({s}: {})",
                v["message"].as_str().unwrap_or("")
            ),
        },
        (s, v) => bail!(
            "couldn't read the store's bucket ({s}: {})",
            v["message"].as_str().unwrap_or("")
        ),
    };
    let bucket_id = bucket["id"]
        .as_str()
        .context("the store's bucket has no id")?;
    for (k, write) in [(&write, true), (&read_key, false)] {
        a.ok(
            Method::POST,
            "AllowBucketKey",
            &[],
            Some(json!({ "bucketId": bucket_id, "accessKeyId": k.id, "permissions": { "read": true, "write": write, "owner": false } })),
        )
        .await?;
    }
    Ok(())
}

/// [`setup`] once the store answers: tried every 10 seconds for up to 15
/// minutes (its image may still be coming), after the bundle is applied.
pub async fn setup_when_ready(kube: kube::Client) {
    let mut last = String::new();
    for _ in 0..90 {
        match setup(&kube).await {
            Ok(()) => {
                tracing::info!("static sites' store is set up");
                return;
            }
            Err(e) => last = format!("{e:#}"),
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    tracing::warn!(error = %last, "couldn't set up the static sites' store");
}

/// Deletes a folder's files from the store; one already gone is fine.
async fn delete_folder(
    http: &reqwest::Client,
    key: &Key,
    deploy: &str,
    files: &[String],
) -> anyhow::Result<()> {
    for f in files {
        let object = pyo_proto::system::static_store_object(deploy, f);
        let (url, headers) = s3::signed(
            "DELETE",
            &pyo_proto::system::static_store_url(),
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

/// The folders Pyo no longer keeps, deleted from the store; without a
/// store here (its bundle removed, and its files with it) they're only
/// confirmed.
async fn clean(agent: &Agent, store: bool) -> anyhow::Result<()> {
    let removed = agent.api.static_removed().await?;
    if removed.is_empty() {
        return Ok(());
    }
    let mut done = vec![];
    if store {
        let key = write_key(&agent.kube).await?;
        let http = reqwest::Client::new();
        for (deploy, files) in &removed {
            match delete_folder(&http, &key, deploy, files).await {
                Ok(()) => done.push(deploy.clone()),
                Err(e) => {
                    tracing::warn!(deploy = %deploy, error = %format!("{e:#}"), "couldn't delete a static site's folder")
                }
            }
        }
    } else {
        done = removed.into_iter().map(|(d, _)| d).collect();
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

/// Every 10 minutes: the store set up (again, if it's here and something
/// was missed), then the folders Pyo no longer keeps deleted.
pub async fn keeper(agent: Agent) {
    let mut tick = tokio::time::interval(Duration::from_secs(600));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let store = match read(&agent.kube, STATIC_NS, STATIC_STORE_ADMIN).await {
            Ok(s) => s.is_some(),
            // Not known: nothing deleted, nothing confirmed.
            Err(_) => continue,
        };
        if store && let Err(e) = setup(&agent.kube).await {
            tracing::warn!(error = %format!("{e:#}"), "the static sites' store isn't set up");
            continue;
        }
        // An older Pyo has no such list: quietly nothing to do.
        if let Err(e) = clean(&agent, store).await {
            tracing::debug!(error = %format!("{e:#}"), "couldn't clean the static sites' store");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stores_secrets_are_made_with_what_they_need() {
        let admin = fresh(STATIC_STORE_ADMIN);
        assert_eq!(admin["rpc-secret"].as_str().unwrap().len(), 64);
        assert_eq!(admin["admin-token"].as_str().unwrap().len(), 64);
        let read = fresh(STATIC_STORE_READ);
        assert!(read["key-id"].as_str().unwrap().starts_with("GK"));
        assert_eq!(read["secret"].as_str().unwrap().len(), 64);
        assert_eq!(
            fields(STATIC_STORE_ADMIN).unwrap(),
            ["rpc-secret", "admin-token"]
        );
        assert!(fields("pyo-static-login").is_none());
        let layout = json!({ "roles": [{ "id": "n1" }] });
        assert!(in_layout(&layout, "n1") && !in_layout(&layout, "n2"));
    }
}
