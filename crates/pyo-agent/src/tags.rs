//! A tag looked up in its registry before a rollout: the digest it points
//! to now (`DeploySpec::resolve_tag`). The pods then run `image@digest`, so
//! a server that has an older image by the same tag can't run that one,
//! and a restart later runs the same bytes.

use std::time::Duration;

use pyo_proto::{RegistryLogin, TagLookup, TagProblem as Problem};
use sha2::{Digest, Sha256};

/// Manifests and indexes, as containerd asks for them.
const MANIFEST_TYPES: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("pyo")
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
}

/// A digest as a registry sends it: `sha256:` and 64 lowercase hex.
fn valid_digest(d: &str) -> bool {
    d.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// A field of a `WWW-Authenticate` challenge: `realm="…"`.
fn field(params: &str, k: &str) -> Option<String> {
    params
        .split(',')
        .find_map(|p| p.trim().strip_prefix(&format!("{k}=\"")))
        .map(|v| v.trim_end_matches('"').to_owned())
}

/// The digest `l.tag` points to now. With the team's login when the
/// service has one: sent to the registry, and to the token service it
/// names only over https.
pub async fn digest(l: &TagLookup, login: Option<&RegistryLogin>) -> Result<String, Problem> {
    digest_with(&http(), l, login).await
}

async fn digest_with(
    http: &reqwest::Client,
    l: &TagLookup,
    login: Option<&RegistryLogin>,
) -> Result<String, Problem> {
    let url = format!(
        "{}/v2/{}/manifests/{}",
        l.registry.trim_end_matches('/'),
        l.repository,
        l.tag
    );
    let unreachable = |e: reqwest::Error| {
        Problem::Unreachable(if e.is_timeout() {
            "it didn't answer in time".into()
        } else {
            "it couldn't be reached".into()
        })
    };
    let ask = |auth: Option<Auth>, head: bool| {
        let mut req = (if head { http.head(&url) } else { http.get(&url) })
            .header(reqwest::header::ACCEPT, MANIFEST_TYPES);
        match auth {
            Some(Auth::Bearer(t)) => req = req.bearer_auth(t),
            Some(Auth::Basic(u, p)) => req = req.basic_auth(u, Some(p)),
            None => {}
        }
        req.send()
    };
    // HEAD first: Docker Hub doesn't count it against its pull limit.
    let mut res = ask(None, true).await.map_err(unreachable)?;
    let mut auth = None;
    if res.status() == reqwest::StatusCode::UNAUTHORIZED {
        let challenge = res
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        auth = Some(authorize(http, &challenge, &l.repository, login).await?);
        res = ask(auth.clone(), true).await.map_err(unreachable)?;
    }
    match res.status() {
        s if s.is_success() => {}
        reqwest::StatusCode::NOT_FOUND => return Err(Problem::NotFound),
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            return Err(Problem::Refused);
        }
        s => return Err(Problem::Answered(format!("it answered {s}"))),
    }
    if let Some(d) = res
        .headers()
        .get("docker-content-digest")
        .and_then(|v| v.to_str().ok())
        .filter(|d| valid_digest(d))
    {
        return Ok(d.to_owned());
    }
    // No digest on the HEAD: the manifest's own bytes, hashed.
    let res = ask(auth, false).await.map_err(unreachable)?;
    if !res.status().is_success() {
        return Err(Problem::Answered(format!("it answered {}", res.status())));
    }
    let body = res.bytes().await.map_err(unreachable)?;
    if body.len() > 4 << 20 {
        return Err(Problem::Answered("its manifest is too big".into()));
    }
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(&body))))
}

#[derive(Clone)]
enum Auth {
    Bearer(String),
    Basic(String, String),
}

/// What the registry's challenge asks for: a pull token from its token
/// service (with the login when there is one), or the login itself.
async fn authorize(
    http: &reqwest::Client,
    challenge: &str,
    repository: &str,
    login: Option<&RegistryLogin>,
) -> Result<Auth, Problem> {
    if let Some(params) = challenge.strip_prefix("Bearer ") {
        let realm = field(params, "realm").ok_or(Problem::Refused)?;
        let mut realm = reqwest::Url::parse(&realm).map_err(|_| Problem::Refused)?;
        // The login goes to a token service over https only.
        if realm.scheme() != "https" && login.is_some() {
            return Err(Problem::Refused);
        }
        {
            let mut q = realm.query_pairs_mut();
            q.append_pair("scope", &format!("repository:{repository}:pull"));
            if let Some(service) = field(params, "service") {
                q.append_pair("service", &service);
            }
            if let Some(l) = login {
                q.append_pair("account", &l.username);
            }
        }
        let mut req = http.get(realm);
        if let Some(l) = login {
            req = req.basic_auth(&l.username, Some(&l.password));
        }
        let res = req
            .send()
            .await
            .map_err(|_| Problem::Unreachable("its token service couldn't be reached".into()))?;
        if matches!(
            res.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            return Err(Problem::Refused);
        }
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|_| Problem::Answered("its token service sent no token".into()))?;
        return v["token"]
            .as_str()
            .or_else(|| v["access_token"].as_str())
            .map(|t| Auth::Bearer(t.to_owned()))
            .ok_or_else(|| Problem::Answered("its token service sent no token".into()));
    }
    match login {
        Some(l) if challenge.starts_with("Basic") => {
            Ok(Auth::Basic(l.username.clone(), l.password.clone()))
        }
        _ => Err(Problem::Refused),
    }
}

/// `image` pinned to `digest` in place of `tag`, as Pyo pins what ran:
/// "ghcr.io/acme/web:v2" -> "ghcr.io/acme/web@sha256:…".
pub fn pinned(image: &str, tag: &str, digest: &str) -> String {
    let name = image.strip_suffix(&format!(":{tag}")).unwrap_or(image);
    format!("{name}@{digest}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use axum::{
        Router,
        extract::State,
        http::{HeaderMap, Method, StatusCode, header},
        response::{IntoResponse, Response},
        routing::get,
    };

    const D1: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const D2: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";

    /// A registry with one repository, `acme/web`, whose tags point where
    /// `tags` says, behind a token service when `token` is set. It sends
    /// the digest on a HEAD unless `no_digest_header`.
    #[derive(Clone, Default)]
    struct Registry {
        tags: Arc<Mutex<Vec<(String, String)>>>,
        token: bool,
        basic: Option<(String, String)>,
        no_digest_header: bool,
        asked: Arc<Mutex<Vec<String>>>,
    }

    async fn manifest(
        State(r): State<Registry>,
        method: Method,
        headers: HeaderMap,
        axum::extract::Path(tag): axum::extract::Path<String>,
    ) -> Response {
        r.asked.lock().unwrap().push(method.to_string());
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
        if r.token && auth != "Bearer pull-token" {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, format!("Bearer realm=\"http://{host}/token\",service=\"test\""))],
            )
                .into_response();
        }
        if let Some((u, p)) = &r.basic {
            let want = format!(
                "Basic {}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, format!("{u}:{p}"))
            );
            if auth != want {
                return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Basic realm=\"x\"")])
                    .into_response();
            }
        }
        let found = r.tags.lock().unwrap().iter().find(|(t, _)| *t == tag).map(|(_, d)| d.clone());
        match found {
            Some(d) => {
                let mut res = if method == Method::HEAD { ().into_response() } else { d.clone().into_response() };
                if !r.no_digest_header {
                    res.headers_mut().insert("docker-content-digest", d.parse().unwrap());
                }
                res
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn serve(r: Registry) -> String {
        let app = Router::new()
            .route("/v2/acme/web/manifests/{tag}", get(manifest))
            .route("/token", get(|| async { axum::Json(serde_json::json!({ "token": "pull-token" })) }))
            .with_state(r);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn lookup(registry: &str, tag: &str) -> TagLookup {
        TagLookup { registry: registry.into(), repository: "acme/web".into(), tag: tag.into() }
    }

    /// The production case: a tag that moved resolves to where it points
    /// now, not where it pointed at the last deploy.
    #[tokio::test]
    async fn a_tag_that_moved_resolves_to_its_new_digest() {
        let r = Registry { token: true, ..Default::default() };
        r.tags.lock().unwrap().push(("go".into(), D1.into()));
        let base = serve(r.clone()).await;
        assert_eq!(digest(&lookup(&base, "go"), None).await, Ok(D1.into()));
        r.tags.lock().unwrap()[0].1 = D2.into();
        assert_eq!(digest(&lookup(&base, "go"), None).await, Ok(D2.into()));
        assert_eq!(pinned("registry.example.com/acme/web:go", "go", D2), format!("registry.example.com/acme/web@{D2}"));
        assert_eq!(pinned("nginx", "latest", D2), format!("nginx@{D2}"));
        // Only HEADs: nothing counted against a pull limit.
        assert!(r.asked.lock().unwrap().iter().all(|m| m == "HEAD"));
    }

    #[tokio::test]
    async fn a_missing_tag_fails_plainly() {
        let base = serve(Registry::default()).await;
        let e = digest(&lookup(&base, "nope"), None).await.unwrap_err();
        assert_eq!(e, Problem::NotFound);
        assert_eq!(
            e.message("registry.example.com/acme/web", "nope", false),
            "The registry has no tag nope for registry.example.com/acme/web. Push it, or deploy another tag."
        );
    }

    #[tokio::test]
    async fn basic_logins_are_sent_and_refusals_said() {
        let r = Registry { basic: Some(("ci".into(), "secret".into())), ..Default::default() };
        r.tags.lock().unwrap().push(("v1".into(), D1.into()));
        let base = serve(r).await;
        let login = |p: &str| RegistryLogin { host: "registry.example.com".into(), username: "ci".into(), password: p.into() };
        assert_eq!(digest(&lookup(&base, "v1"), Some(&login("secret"))).await, Ok(D1.into()));
        assert_eq!(digest(&lookup(&base, "v1"), Some(&login("wrong"))).await, Err(Problem::Refused));
        assert_eq!(digest(&lookup(&base, "v1"), None).await, Err(Problem::Refused));
    }

    /// A login never goes to a token service over plain HTTP.
    #[tokio::test]
    async fn a_login_goes_to_https_token_services_only() {
        let r = Registry { token: true, ..Default::default() };
        r.tags.lock().unwrap().push(("v1".into(), D1.into()));
        let base = serve(r).await;
        let login = RegistryLogin { host: "registry.example.com".into(), username: "ci".into(), password: "secret".into() };
        assert_eq!(digest(&lookup(&base, "v1"), Some(&login)).await, Err(Problem::Refused));
    }

    #[tokio::test]
    async fn without_a_digest_header_the_manifest_is_hashed() {
        let r = Registry { no_digest_header: true, ..Default::default() };
        r.tags.lock().unwrap().push(("v1".into(), "a manifest".into()));
        let base = serve(r).await;
        let want = format!("sha256:{}", hex::encode(Sha256::digest(b"a manifest")));
        assert_eq!(digest(&lookup(&base, "v1"), None).await, Ok(want));
    }

    /// A registry that answers, but with an error, isn't "unreachable":
    /// that deploy still fails. Only one that can't be reached goes on
    /// with the tag pulled fresh (rollout.rs `resolve_tag`).
    #[tokio::test]
    async fn a_registry_that_answers_badly_isnt_unreachable() {
        let app = Router::new().route(
            "/v2/acme/web/manifests/{tag}",
            get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let e = digest(&lookup(&format!("http://{addr}"), "v1"), None).await.unwrap_err();
        assert_eq!(e, Problem::Answered("it answered 503 Service Unavailable".into()));
        assert_eq!(e.reason(), "TagLookupFailed");
    }

    #[tokio::test]
    async fn an_unreachable_registry_fails_plainly() {
        let e = digest(&lookup("http://127.0.0.1:1", "v1"), None).await.unwrap_err();
        assert!(matches!(e, Problem::Unreachable(_)));
        assert_eq!(
            e.message("registry.example.com/acme/web", "v1", false),
            "Couldn't ask the registry what tag v1 of registry.example.com/acme/web is now (it couldn't be reached). Deploy again, or deploy a digest."
        );
        // What the deploy says instead, as it goes on.
        assert_eq!(
            Problem::pulled_fresh("registry.example.com/acme/web", "v1", "it couldn't be reached"),
            "Couldn't ask the registry what tag v1 of registry.example.com/acme/web is now (it couldn't be reached). The servers pull the tag fresh instead, and Pyo records its digest once it runs."
        );
    }
}
