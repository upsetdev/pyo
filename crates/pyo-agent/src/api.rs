//! HTTP client for the Pyo API's agent endpoints.

use std::time::Duration;

use anyhow::Context;
use pyo_proto::{
    AGENT_INSTANCE_HEADER, AGENT_VERSION_HEADER, CommandEnvelope, CommandResult,
    DeploymentProgress, Heartbeat, RegistryLogin, TlsCertificate,
};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};

#[derive(Clone)]
pub struct PyoApi {
    base: String,
    http: reqwest::Client,
    token: String,
    /// With a client certificate (trust.rs): the same TLS for terminals.
    tls: Option<std::sync::Arc<rustls::ClientConfig>>,
    /// Signed commands only (trust.rs).
    verifier: Option<std::sync::Arc<crate::trust::Verifier>>,
    /// Every request signed with the agent's key (trust.rs `KeyIdentity`).
    signer: Option<std::sync::Arc<crate::trust::KeyIdentity>>,
}

impl PyoApi {
    /// Whether Pyo runs on this cluster (we reach it in-cluster). For the
    /// agent's own choices only: Pyo goes by `host_proof`.
    pub fn same_cluster(&self) -> bool {
        pyo_proto::in_cluster_url(&self.base)
    }

    /// The proof that this is Pyo's own cluster (pyo-proto `host_proof`),
    /// when the host's bootstrap key is here to make it.
    pub async fn host_proof(&self, kube: &kube::Client) -> Option<String> {
        let secret = kube::Api::<k8s_openapi::api::core::v1::Secret>::namespaced(
            kube.clone(),
            pyo_proto::rbac::NS,
        )
        .get_opt(pyo_proto::BOOTSTRAP_SECRET)
        .await
        .ok()??;
        let key = secret
            .data?
            .get("key")
            .and_then(|k| String::from_utf8(k.0.clone()).ok())?;
        let key = key.trim();
        (!key.is_empty()).then(|| pyo_proto::host_proof(key, &pyo_proto::token_hash(&self.token)))
    }

    pub fn new(url: &str, token: &str) -> anyhow::Result<Self> {
        Self::with_trust(url, token, None, None, None)
    }

    /// With a hosted Pyo's TLS (a pinned CA and a client certificate) and its
    /// command signatures, when the install sets them (trust.rs).
    pub fn with_trust(
        url: &str,
        token: &str,
        tls: Option<rustls::ClientConfig>,
        verifier: Option<std::sync::Arc<crate::trust::Verifier>>,
        signer: Option<std::sync::Arc<crate::trust::KeyIdentity>>,
    ) -> anyhow::Result<Self> {
        let mut headers = HeaderMap::new();
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("token has invalid characters")?;
        auth.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth);
        headers.insert(
            AGENT_VERSION_HEADER,
            HeaderValue::from_static(crate::AGENT_VERSION),
        );
        let instance = format!("{:x}{:x}", std::process::id(), pyo_proto::now_ms());
        headers.insert(AGENT_INSTANCE_HEADER, HeaderValue::from_str(&instance)?);
        let mut http = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10));
        if let Some(tls) = &tls {
            http = http.use_preconfigured_tls(tls.clone());
        }
        Ok(Self {
            base: format!("{}/api/agent/v1", url.trim_end_matches('/')),
            http: http.build()?,
            token: token.to_owned(),
            tls: tls.map(std::sync::Arc::new),
            verifier,
            signer,
        })
    }

    /// A request to `path` (with its query) under the agent routes, signed
    /// when the agent signs its requests.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> reqwest::Result<reqwest::Response> {
        self.send_with(method, path, body, timeout, &[]).await
    }

    async fn send_with(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: Duration,
        extra: &[(&str, &str)],
    ) -> reqwest::Result<reqwest::Response> {
        let url = format!("{}{path}", self.base);
        let mut req = self.http.request(method.clone(), &url).timeout(timeout);
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let bytes = body.unwrap_or_default();
        if let Some(signer) = &self.signer {
            let signed_path = reqwest::Url::parse(&url)
                .map(|u| match u.query() {
                    Some(q) => format!("{}?{q}", u.path()),
                    None => u.path().to_owned(),
                })
                .unwrap_or_default();
            for (k, v) in signer.headers(method.as_str(), &signed_path, &bytes) {
                req = req.header(k, v);
            }
        }
        if !bytes.is_empty() {
            req = req.header(reqwest::header::CONTENT_TYPE, "application/json").body(bytes);
        }
        req.send().await
    }

    fn json<T: serde::Serialize>(v: &T) -> Option<Vec<u8>> {
        Some(serde_json::to_vec(v).unwrap_or_default())
    }

    async fn check(res: reqwest::Response) -> anyhow::Result<reqwest::Response> {
        let status = res.status();
        if status.is_success() {
            return Ok(res);
        }
        let body = res.text().await.unwrap_or_default();
        anyhow::bail!("{status}: {body}")
    }

    /// A request whose answer the agent acts on. With signed commands only
    /// (trust.rs), the answer must be signed for this cluster and this
    /// request (a fresh nonce): anything else is refused, and none of it used.
    async fn reply(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> anyhow::Result<serde_json::Value> {
        let nonce = pyo_proto::signing::new_nonce();
        let res = self
            .send_with(method, path, body, Duration::from_secs(20), &[(pyo_proto::REPLY_NONCE_HEADER, &nonce)])
            .await?;
        let v: serde_json::Value = Self::check(res).await?.json().await?;
        match &self.verifier {
            Some(verifier) => verifier.check_reply(&v, &nonce).map_err(|why| {
                anyhow::anyhow!("refused Pyo's answer to {path}: {why}. This cluster acts only on answers Pyo's signer signed for it.")
            }),
            None => Ok(v),
        }
    }

    /// Report the cluster; the reply carries what the API wants applied (node location labels).
    pub async fn heartbeat(&self, hb: &Heartbeat) -> anyhow::Result<pyo_proto::HeartbeatReply> {
        let v = self.reply(reqwest::Method::POST, "/heartbeat", Self::json(hb)).await?;
        Ok(serde_json::from_value(v).unwrap_or_default())
    }

    pub async fn poll(&self, wait_secs: u64) -> anyhow::Result<Vec<CommandEnvelope>> {
        let res = self
            .send(
                reqwest::Method::GET,
                &format!("/commands?wait={wait_secs}"),
                None,
                Duration::from_secs(wait_secs + 15),
            )
            .await?;
        let mut items: Vec<serde_json::Value> = Self::check(res).await?.json().await?;
        if let Some(v) = &self.verifier {
            let (ok, refused) = v.check(items).await;
            items = ok;
            for (id, why) in refused {
                tracing::warn!(%id, %why, "refused a command");
                let result = crate::failed(format!(
                    "Refused: {why}. This cluster runs only commands Pyo's signer signed for it."
                ));
                if let Err(e) = self.command_result(&id, &result).await {
                    tracing::warn!(%id, error = %e, "couldn't report a refused command");
                }
            }
        }
        let (commands, unreadable) = read_commands(items);
        for (id, why) in unreadable {
            tracing::warn!(%id, error = %why, "got a command this agent can't read; is it out of date?");
            let result = crate::failed(format!(
                "This cluster's agent is out of date and can't do this. Update it and try again. ({why})"
            ));
            if let Err(e) = self.command_result(&id, &result).await {
                tracing::warn!(%id, error = %e, "couldn't report an unreadable command");
            }
        }
        Ok(commands)
    }

    pub async fn command_result(&self, id: &str, r: &CommandResult) -> anyhow::Result<()> {
        let res = self
            .send(reqwest::Method::POST, &format!("/commands/{id}"), Self::json(r), Duration::from_secs(20))
            .await?;
        Self::check(res).await?;
        Ok(())
    }

    /// The WebSocket a terminal session relays through.
    pub async fn terminal_socket(
        &self,
        session_id: &str,
    ) -> anyhow::Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    > {
        self.socket(&format!("/terminals/{session_id}")).await
    }

    /// A WebSocket to `path` under the agent's endpoints, signed like its
    /// other requests: a terminal's, or a log follow's.
    pub async fn socket(
        &self,
        path: &str,
    ) -> anyhow::Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    > {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let url = format!("{}{path}", self.base).replacen("http", "ws", 1);
        let mut req = url.into_client_request()?;
        req.headers_mut().insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", self.token))?,
        );
        if let Some(signer) = &self.signer {
            let path = req.uri().path().to_owned();
            for (k, v) in signer.headers("GET", &path, b"") {
                req.headers_mut().insert(k, HeaderValue::from_str(&v)?);
            }
        }
        let connector = self
            .tls
            .clone()
            .map(tokio_tungstenite::Connector::Rustls);
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async_tls_with_config(req, None, false, connector),
        )
        .await
        .context("timed out")??;
        Ok(ws)
    }

    /// A private registry's login, for a service's pull secret.
    pub async fn registry_login(&self, id: &str) -> anyhow::Result<RegistryLogin> {
        let v = self.reply(reqwest::Method::GET, &format!("/registry-logins/{id}"), None).await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Pyo's address (what this agent reaches it at) and a token for this
    /// cluster's pyo-static, which reads static sites' folders with it.
    pub async fn static_login(&self) -> anyhow::Result<(String, String)> {
        let res = self
            .send(reqwest::Method::GET, "/static-login", None, Duration::from_secs(20))
            .await?;
        let v: serde_json::Value = Self::check(res).await?.json().await?;
        let token = v["token"].as_str().unwrap_or("").to_owned();
        anyhow::ensure!(!token.is_empty(), "Pyo sent no token");
        Ok((self.base_url(), token))
    }

    /// Vector's batch, sent on as this agent's own request (relay.rs): Pyo's
    /// status and answer.
    pub async fn relay(&self, path: &str, body: Vec<u8>) -> anyhow::Result<(u16, String)> {
        let res = self.send(reqwest::Method::POST, path, Some(body), Duration::from_secs(30)).await?;
        let status = res.status().as_u16();
        Ok((status, res.text().await.unwrap_or_default()))
    }

    /// Pyo's view of this cluster's traffic for its traffic store: which
    /// hosts and ports are services', firewalls, the IP setting and the
    /// team's limits. Signed like any answer the agent acts on.
    pub async fn traffic_context(&self) -> anyhow::Result<pyo_proto::traffic::TrafficContext> {
        let v = self.reply(reqwest::Method::GET, "/traffic-context", None).await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Finished minutes of traffic totals, sent on from the traffic store.
    pub async fn traffic_totals(&self, batch: &pyo_proto::traffic::TotalsBatch) -> anyhow::Result<()> {
        let res = self
            .send(reqwest::Method::POST, "/traffic-totals", Self::json(batch), Duration::from_secs(30))
            .await?;
        Self::check(res).await?;
        Ok(())
    }

    /// Static sites' folders Pyo no longer keeps whose files are in this
    /// cluster's store: (deployment, its files). Signed like any answer the
    /// agent acts on.
    pub async fn static_removed(&self) -> anyhow::Result<Vec<(String, Vec<String>)>> {
        let v = self.reply(reqwest::Method::GET, "/static-sites/removed", None).await?;
        Ok(v["deploys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let files = d["files"].as_array()?.iter().filter_map(|f| f.as_str().map(str::to_owned)).collect();
                Some((d["deploy"].as_str()?.to_owned(), files))
            })
            .collect())
    }

    /// Those folders' files are gone from this cluster's store.
    pub async fn static_removed_done(&self, deploys: &[String]) -> anyhow::Result<()> {
        let res = self
            .send(
                reqwest::Method::POST,
                "/static-sites/removed",
                Self::json(&serde_json::json!({ "deploys": deploys })),
                Duration::from_secs(30),
            )
            .await?;
        Self::check(res).await?;
        Ok(())
    }

    /// Pyo's address, as this agent reaches it (for its components).
    pub fn base_url(&self) -> String {
        self.base.trim_end_matches("/api/agent/v1").to_owned()
    }

    /// Whether a component's key is still one Pyo knows for this cluster.
    pub async fn component_key_live(&self, key_id: &str) -> anyhow::Result<bool> {
        let res = self
            .send(reqwest::Method::GET, &format!("/component-keys/{key_id}"), None, Duration::from_secs(20))
            .await?;
        match res.status() {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            _ => Err(Self::check(res).await.err().unwrap_or_else(|| anyhow::anyhow!("unexpected answer"))),
        }
    }

    /// Registers a component's public key (trust.rs `component_key`): its key id.
    pub async fn register_component_key(
        &self,
        component: &str,
        builder_id: Option<&str>,
        public_key: &str,
    ) -> anyhow::Result<String> {
        let body = serde_json::json!({ "component": component, "builderId": builder_id, "publicKey": public_key });
        let res = self
            .send(reqwest::Method::POST, "/component-keys", Self::json(&body), Duration::from_secs(20))
            .await?;
        let v: serde_json::Value = Self::check(res).await?.json().await?;
        let id = v["keyId"].as_str().unwrap_or("").to_owned();
        anyhow::ensure!(!id.is_empty(), "Pyo sent no key id");
        Ok(id)
    }

    /// An uploaded certificate and its key, for a domain using it.
    pub async fn certificate(&self, id: &str) -> anyhow::Result<TlsCertificate> {
        let v = self.reply(reqwest::Method::GET, &format!("/certificates/{id}"), None).await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Retries briefly: a lost stage report leaves the dashboard stale. How
    /// the deployment ended is sent until Pyo takes it: without it, Pyo
    /// fails the deployment later, also one that's live.
    pub async fn progress(
        &self,
        deployment_id: &str,
        p: &DeploymentProgress,
    ) -> anyhow::Result<()> {
        let ended = matches!(p.status.as_str(), "succeeded" | "failed" | "cancelled");
        let started = tokio::time::Instant::now();
        let mut attempt = 0;
        loop {
            let sent = self
                .send(
                    reqwest::Method::POST,
                    &format!("/deployments/{deployment_id}/progress"),
                    Self::json(p),
                    Duration::from_secs(20),
                )
                .await;
            let gone = matches!(&sent, Ok(res) if res.status() == reqwest::StatusCode::NOT_FOUND);
            let e = match sent {
                Ok(res) => match Self::check(res).await {
                    Ok(_) => return Ok(()),
                    Err(e) => e,
                },
                Err(e) => e.into(),
            };
            attempt += 1;
            if gone || (attempt >= 4 && !(ended && started.elapsed() < PYO_GIVES_UP)) {
                return Err(e);
            }
            tokio::time::sleep(Duration::from_millis(500 * attempt.min(10))).await;
        }
    }
}

/// How long Pyo waits for a rollout's end before it fails the deployment
/// itself (pyo-api's `sweep`).
const PYO_GIVES_UP: Duration = Duration::from_secs(420);

/// Commands are read one at a time: an API newer than this agent may send
/// kinds it doesn't know, and those mustn't take the rest of the batch with
/// them, since the API has already marked the whole batch as sent.
fn read_commands(items: Vec<serde_json::Value>) -> (Vec<CommandEnvelope>, Vec<(String, String)>) {
    let mut commands = Vec::with_capacity(items.len());
    let mut unreadable = vec![];
    for item in items {
        let id = item["id"].as_str().unwrap_or("").to_owned();
        match serde_json::from_value(item) {
            Ok(c) => commands.push(c),
            Err(e) if !id.is_empty() => unreadable.push((id, e.to_string())),
            Err(e) => tracing::warn!(error = %e, "got a command with no id"),
        }
    }
    (commands, unreadable)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use pyo_proto::DeploymentProgress;
    use reqwest::StatusCode;
    use serde_json::json;

    #[test]
    fn an_unknown_command_doesnt_lose_the_rest_of_the_batch() {
        let service = json!({ "serviceId": "svc_1", "name": "web", "namespace": "shop", "workloadKind": "Deployment" });
        let (ok, bad) = super::read_commands(vec![
            json!({ "id": "c1", "command": { "kind": "stop", "serviceId": "svc_1", "name": "web", "namespace": "shop", "workloadKind": "Deployment" } }),
            json!({ "id": "c2", "command": { "kind": "from_the_future", "service": service } }),
            json!({ "id": "c3", "command": { "kind": "scale", "service": service, "replicas": 3 } }),
        ]);
        assert_eq!(
            ok.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["c1", "c3"]
        );
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, "c2");
    }

    /// Pyo answers the first `fails` reports with `status`. Gives how many
    /// it got, and whether the report was taken.
    async fn reported(fails: usize, status: u16, p: &DeploymentProgress) -> (usize, bool) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let got = Arc::new(AtomicUsize::new(0));
        let seen = got.clone();
        let pyo = axum::Router::new().fallback(move || {
            let n = seen.fetch_add(1, Ordering::SeqCst);
            async move { StatusCode::from_u16(if n < fails { status } else { 200 }).unwrap() }
        });
        tokio::spawn(async move { axum::serve(listener, pyo).await.unwrap() });
        let taken = super::PyoApi::new(&url, "t").unwrap().progress("dpl_1", p).await.is_ok();
        (got.load(Ordering::SeqCst), taken)
    }

    #[tokio::test]
    async fn how_a_deployment_ended_is_sent_until_pyo_takes_it() {
        let report = |status: &str| DeploymentProgress { status: status.into(), ..Default::default() };
        let (ended, stage) = (report("succeeded"), report("starting"));
        let (late, short, gone) = tokio::join!(
            reported(5, 500, &ended),
            reported(5, 500, &stage),
            reported(5, 404, &ended),
        );
        assert_eq!(late, (6, true));
        assert_eq!(short, (4, false), "a stage is sent again with the next poll");
        assert_eq!(gone, (1, false), "the deployment was deleted");
    }
}
