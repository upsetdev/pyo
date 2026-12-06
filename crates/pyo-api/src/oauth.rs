//! OAuth 2.1 authorization server for MCP clients, as the MCP
//! authorization spec describes:
//!
//! - discovery: protected resource metadata (RFC 9728) for `/api/mcp`, and
//!   authorization server metadata (RFC 8414);
//! - dynamic client registration (RFC 7591): public clients, no secret;
//! - client ID metadata documents (MCP 2025-11-25): a client_id that is an
//!   https:// URL names a JSON document there with the client's name and
//!   redirect URIs. Pyo fetches it from the internet only (outbound.rs's
//!   checks with private networks off: never this machine, a LAN, the
//!   tailnet or a reserved range, and no redirects), at most 5 KB, and
//!   keeps it for 5 minutes. Its client_id has to be the URL, and only the
//!   redirect URIs it lists that pass the usual rules count. The consent
//!   page shows the URL's host with the name, so a document can't pass for
//!   another app;
//! - authorization code with PKCE (S256 only): the signed-in user approves
//!   on the dashboard's `/oauth/authorize` page;
//! - access tokens (1 hour) and refresh tokens (30 days, rotated on use),
//!   bound to the MCP resource. Only hashes are stored.
//!
//! API keys (Profile → API keys) stay the way scripts call the REST API.

use crate::error::Json;
use crate::error::Query;
use axum::{
    Form, Router,
    extract::{FromRequestParts, RawQuery, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use crate::{
    AppState,
    auth::{KeyAccess, KeyScope, SessionUser, User},
    error::{ApiError, ApiResult},
    ids::{new_id, secret_token, sha256_hex},
};

const SCOPE: &str = "pyo";
/// What a connected assistant may do, the same levels as API keys: "pyo"
/// (everything you can), "pyo:deploy" (look, and deploy, roll back,
/// restart, stop and scale), "pyo:sandboxes" (look, and create and use
/// sandboxes) or "pyo:read" (look only). The user picks on the consent page.
const SCOPES: [&str; 4] = [SCOPE, "pyo:deploy", "pyo:sandboxes", "pyo:read"];

/// A grant's scope as API key access. A scope without one of Pyo's is full
/// access, as an authorization request without a scope gets.
pub fn scope_access(scope: &str) -> KeyAccess {
    let has = |s: &str| scope.split_whitespace().any(|t| t == s);
    if has(SCOPE) {
        KeyAccess::Full
    } else if has("pyo:deploy") {
        KeyAccess::Deploy
    } else if has("pyo:sandboxes") {
        KeyAccess::Sandboxes
    } else if has("pyo:read") {
        KeyAccess::Read
    } else {
        KeyAccess::Full
    }
}

/// The scope stored for an access level.
fn access_scope(a: KeyAccess) -> &'static str {
    match a {
        KeyAccess::Full => SCOPE,
        KeyAccess::Deploy => "pyo:deploy",
        KeyAccess::Sandboxes => "pyo:sandboxes",
        KeyAccess::Read => "pyo:read",
    }
}
const ACCESS_SECS: i64 = 3600;
const REFRESH_DAYS: i64 = 30;

/// This installation's address: `PYO_PUBLIC_URL` when set, else its HTTPS
/// address on the tailnet when the request came for that host, else plain
/// http at the request's Host (this machine, the tailnet's :8000).
/// X-Forwarded-Host/Proto aren't read: anyone could send them.
pub fn base_url(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:8000");
    pick_base_url(configured_public_url(), &crate::web::https_urls(), host)
}

pub(crate) fn configured_public_url() -> Option<&'static str> {
    static U: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    U.get_or_init(|| {
        std::env::var("PYO_PUBLIC_URL")
            .ok()
            .map(|u| u.trim().trim_end_matches('/').to_owned())
            .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
    })
    .as_deref()
}

fn pick_base_url(configured: Option<&str>, https: &[String], host: &str) -> String {
    if let Some(u) = configured {
        return u.to_owned();
    }
    let host =
        if host.is_empty() || host.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
            "localhost:8000"
        } else {
            host
        };
    let bare = host.strip_suffix(":443").unwrap_or(host);
    match https.iter().find(|t| {
        t.strip_prefix("https://")
            .is_some_and(|h| h.eq_ignore_ascii_case(bare))
    }) {
        Some(t) => t.clone(),
        None => format!("http://{host}"),
    }
}

pub fn mcp_resource(headers: &HeaderMap) -> String {
    format!("{}/api/mcp", base_url(headers))
}

/// Discovery documents live at the site root.
pub fn well_known() -> Router<AppState> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/api/mcp",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(server_metadata),
        )
        .route("/.well-known/openid-configuration", get(server_metadata))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/register", post(register))
        .route("/token", post(token))
        .route("/client", get(client_info))
        .route("/approve", post(approve))
}

/// Asked for at the whole tool list's address (`/api/mcp?tools=all`), it
/// names that address, as RFC 9728 has a resource's metadata do.
async fn resource_metadata(headers: HeaderMap, RawQuery(query): RawQuery) -> Json<Value> {
    let mut resource = mcp_resource(&headers);
    if query.as_deref() == Some(crate::mcp::ALL_TOOLS) {
        resource = format!("{resource}?{}", crate::mcp::ALL_TOOLS);
    }
    Json(json!({
        "resource": resource,
        "authorization_servers": [base_url(&headers)],
        "scopes_supported": SCOPES,
        "bearer_methods_supported": ["header"],
        "resource_name": "Pyo",
    }))
}

async fn server_metadata(headers: HeaderMap) -> Json<Value> {
    let base = base_url(&headers);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/api/oauth/token"),
        "registration_endpoint": format!("{base}/api/oauth/register"),
        "client_id_metadata_document_supported": true,
        "scopes_supported": SCOPES,
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
    }))
}

/// OAuth errors are JSON with `error` and `error_description` (RFC 6749).
fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        Json(json!({ "error": error, "error_description": description })),
    )
        .into_response()
}

/// Redirect URIs: https with a host, http on this machine (CLI clients
/// and editors), or a native app's own scheme (cursor://,
/// com.example.app:/). Never one with credentials, a fragment, or a scheme
/// a browser runs or reads locally.
fn redirect_ok(uri: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(uri) else {
        return false;
    };
    if u.fragment().is_some() || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match u.scheme() {
        "https" => u.host_str().is_some_and(|h| !h.is_empty()),
        "http" => matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        "javascript" | "data" | "file" | "vbscript" | "blob" | "about" | "filesystem" | "ws"
        | "wss" | "ftp" => false,
        // Native apps' private schemes (e.g. cursor://).
        s => s.contains('.') || s.chars().all(|c| c.is_ascii_lowercase()),
    }
}

/// Where a redirect URI sends people, for the consent page: the scheme and
/// host (and port), which the app's name can't disguise.
fn redirect_origin(uri: &str) -> String {
    let Ok(u) = reqwest::Url::parse(uri) else {
        return String::new();
    };
    match (u.scheme(), u.host_str()) {
        (scheme, Some(host)) => match u.port() {
            Some(p) => format!("{scheme}://{host}:{p}"),
            None => format!("{scheme}://{host}"),
        },
        (scheme, None) => format!("{scheme}:"),
    }
}

/// The resource a client asked for must be this server's MCP endpoint
/// (RFC 8707), at one of the addresses it has: a token is only ever good
/// there. None asked: fine. Its whole tool list's address
/// (`/api/mcp?tools=all`, mcp.rs) is the same endpoint.
fn resource_ok(asked: Option<&str>, ours: &[String]) -> bool {
    asked.is_none_or(|r| {
        r.is_empty()
            || ours
                .iter()
                .any(|o| endpoint(o).eq_ignore_ascii_case(endpoint(r)))
    })
}

/// An MCP address without `?tools=all` or a trailing slash. Any other query
/// stays, so it matches nothing of ours.
fn endpoint(r: &str) -> &str {
    r.strip_suffix(crate::mcp::ALL_TOOLS)
        .and_then(|b| b.strip_suffix('?'))
        .filter(|b| !b.is_empty())
        .unwrap_or(r)
        .trim_end_matches('/')
}

/// This installation's MCP endpoint at each of its addresses: the one the
/// request came to, the configured and tailnet ones, and this machine's.
fn our_resources(headers: &HeaderMap) -> Vec<String> {
    let mut bases = vec![base_url(headers)];
    bases.extend(configured_public_url().map(str::to_owned));
    bases.extend(crate::web::https_urls());
    bases.extend(crate::web::tailnet_api_url());
    bases.extend([
        "http://localhost:8000".to_owned(),
        "http://127.0.0.1:8000".to_owned(),
    ]);
    bases.into_iter().map(|b| format!("{b}/api/mcp")).collect()
}

// ── Registration ─────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct RegisterBody {
    #[serde(default)]
    client_name: String,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

async fn register(
    State(s): State<AppState>,
    crate::ratelimit::ClientIp(ip): crate::ratelimit::ClientIp,
    Json(b): Json<RegisterBody>,
) -> Response {
    if b.redirect_uris.is_empty()
        || b.redirect_uris.len() > 10
        || !b.redirect_uris.iter().all(|u| redirect_ok(u))
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "Use https redirect URIs, or http on localhost.",
        );
    }
    // Unauthenticated, and each one is a row: all of them count.
    match crate::ratelimit::take(&s.db, &[(crate::ratelimit::OAUTH_REGISTER_IP, &ip)]).await {
        Ok(()) => {}
        Err(e) if e.status == StatusCode::TOO_MANY_REQUESTS => {
            let mut r = oauth_error(
                StatusCode::TOO_MANY_REQUESTS,
                "temporarily_unavailable",
                &e.message,
            );
            if let Some(secs) = e.retry_after {
                r.headers_mut().insert(header::RETRY_AFTER, secs.into());
            }
            return r;
        }
        Err(_) => {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Couldn't register the client.",
            );
        }
    }
    let name: String = if b.client_name.trim().is_empty() {
        "An MCP client".into()
    } else {
        b.client_name.trim().chars().take(80).collect()
    };
    let id = match add_client(&s.db, &name, &b.redirect_uris).await {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(error = %e, "client registration");
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Couldn't register the client.",
            );
        }
    };
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": id, "client_name": name, "redirect_uris": b.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none",
            "client_id_issued_at": pyo_proto::now_ms() / 1000,
        })),
    )
        .into_response()
}

/// A registered client's row; its id.
async fn add_client(
    db: &sqlx::PgPool,
    name: &str,
    redirect_uris: &[String],
) -> sqlx::Result<String> {
    let id = new_id("mcpc");
    sqlx::query("INSERT INTO pyo.oauth_clients (id, name, redirect_uris) VALUES ($1, $2, $3)")
        .bind(&id)
        .bind(name)
        .bind(json!(redirect_uris))
        .execute(db)
        .await?;
    Ok(id)
}

// ── Client ID metadata documents ─────────────────────────────────────────────

/// The largest client metadata document Pyo reads.
const DOCUMENT_MAX: usize = 5 << 10;
/// How long a fetched document is used before it's fetched again.
const DOCUMENT_TTL: Duration = Duration::from_secs(300);

/// A client as the consent page and the token endpoint see it.
#[derive(Clone, Debug)]
struct Client {
    name: String,
    redirect_uris: Vec<String>,
    /// A metadata document's client: its URL's host, which it can't fake.
    host: Option<String>,
}

impl Client {
    /// Whether the client may be sent back to this redirect URI: one it
    /// registered or its document lists.
    fn returns_to(&self, uri: &str) -> bool {
        self.redirect_uris.iter().any(|u| u == uri)
    }
}

/// Whether a client_id is the address of a metadata document rather than
/// an id registered here.
fn is_document(client_id: &str) -> bool {
    client_id.starts_with("https://") || client_id.starts_with("http://")
}

fn document_error(what: &str) -> String {
    format!("{what} Check the app's client_id, or connect it again from the app.")
}

/// A metadata document's address: https, with a path, and written the way
/// it parses (no dot segments, default port or uppercase host), with no
/// login or fragment.
fn document_url(client_id: &str) -> Result<reqwest::Url, String> {
    let bad = || document_error("This app's client_id isn't a valid https:// address.");
    let url = reqwest::Url::parse(client_id).map_err(|_| bad())?;
    if url.scheme() != "https"
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() == "/"
        || url.as_str() != client_id
    {
        return Err(bad());
    }
    Ok(url)
}

/// The client a fetched document describes. Its client_id has to be the
/// address it came from; only the redirect URIs Pyo accepts count.
fn parse_document(url: &reqwest::Url, body: &[u8]) -> Result<Client, String> {
    #[derive(Deserialize)]
    struct Document {
        client_id: String,
        #[serde(default)]
        client_name: String,
        #[serde(default)]
        redirect_uris: Vec<String>,
    }
    if body.len() > DOCUMENT_MAX {
        return Err(document_error(
            "This app's metadata document is over 5 KB, which is more than Pyo reads.",
        ));
    }
    let d: Document = serde_json::from_slice(body)
        .map_err(|_| document_error("This app's metadata document isn't JSON with a client_id."))?;
    if d.client_id != url.as_str() {
        return Err(document_error(
            "This app's metadata document is for another client_id.",
        ));
    }
    let host = url.host_str().unwrap_or("").to_owned();
    let name = d.client_name.trim();
    Ok(Client {
        name: if name.is_empty() {
            host.clone()
        } else {
            name.chars().take(80).collect()
        },
        redirect_uris: d
            .redirect_uris
            .into_iter()
            .filter(|u| redirect_ok(u))
            .collect(),
        host: Some(host),
    })
}

/// Fetches a metadata document from the internet only: never this
/// machine, a private or reserved network, whatever the installation
/// allows teams, and no redirects.
async fn fetch_document(url: &reqwest::Url) -> Result<Vec<u8>, String> {
    let reach = crate::outbound::Reach { private: false };
    crate::outbound::check(url, reach).await.map_err(|e| {
        document_error(&format!(
            "Pyo can't fetch this app's metadata document. {e}"
        ))
    })?;
    let failed = || document_error("This app's metadata document didn't load.");
    let http = crate::outbound::client(reach, Duration::from_secs(10)).map_err(|_| failed())?;
    let mut res = http
        .get(url.clone())
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| failed())?;
    // A redirect too: it isn't followed.
    if res.status() != StatusCode::OK {
        return Err(failed());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| failed())? {
        body.extend_from_slice(&chunk);
        if body.len() > DOCUMENT_MAX {
            break;
        }
    }
    Ok(body)
}

/// The client a metadata document describes, fetched again after a few
/// minutes.
async fn document_client(client_id: &str) -> Result<Client, String> {
    type Cache = Mutex<HashMap<String, (Instant, Client)>>;
    static CACHE: LazyLock<Cache> = LazyLock::new(Default::default);
    let url = document_url(client_id)?;
    if let Some((at, c)) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(client_id)
        && at.elapsed() < DOCUMENT_TTL
    {
        return Ok(c.clone());
    }
    let client = parse_document(&url, &fetch_document(&url).await?)?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, (at, _)| at.elapsed() < DOCUMENT_TTL);
    if cache.len() >= 1000 {
        cache.clear();
    }
    cache.insert(client_id.to_owned(), (Instant::now(), client.clone()));
    Ok(client)
}

/// A client by its client_id: registered here, or described by the
/// metadata document at that address.
async fn find_client(db: &sqlx::PgPool, client_id: &str) -> ApiResult<Client> {
    if is_document(client_id) {
        return document_client(client_id)
            .await
            .map_err(ApiError::bad_request);
    }
    let row: Option<(String, Value)> =
        sqlx::query_as("SELECT name, redirect_uris FROM pyo.oauth_clients WHERE id = $1")
            .bind(client_id)
            .fetch_optional(db)
            .await?;
    let (name, uris) = row.ok_or_else(|| {
        ApiError::bad_request(
            "This app isn't registered with Pyo. Try connecting again from the app.",
        )
    })?;
    Ok(Client {
        name,
        redirect_uris: serde_json::from_value(uris).unwrap_or_default(),
        host: None,
    })
}

/// A metadata document's client, kept as a client row while it has codes
/// and grants: by its name and host, as lists of connected apps show it.
async fn remember_client(db: &sqlx::PgPool, client_id: &str, c: &Client) -> sqlx::Result<()> {
    let name = match &c.host {
        Some(h) if *h != c.name => format!("{} ({h})", c.name),
        _ => c.name.clone(),
    };
    sqlx::query(
        "INSERT INTO pyo.oauth_clients (id, name, redirect_uris) VALUES ($1, $2, $3)
         ON CONFLICT (id) DO UPDATE SET name = EXCLUDED.name, redirect_uris = EXCLUDED.redirect_uris",
    )
    .bind(client_id)
    .bind(name)
    .bind(json!(c.redirect_uris))
    .execute(db)
    .await?;
    Ok(())
}

// ── Consent (the dashboard's /oauth/authorize page) ─────────────────────────

#[derive(Deserialize)]
struct AuthorizeParams {
    client_id: String,
    redirect_uri: String,
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    resource: Option<String>,
}

/// Checks the request the consent page shows; errors are for the page, not
/// redirects (an unknown client's redirect URI isn't trusted).
async fn checked(s: &AppState, headers: &HeaderMap, p: &AuthorizeParams) -> ApiResult<Client> {
    let client = find_client(&s.db, &p.client_id).await?;
    if !client.returns_to(&p.redirect_uri) {
        return Err(ApiError::bad_request(
            "This app asked to return somewhere it didn't register.",
        ));
    }
    if p.response_type != "code" {
        return Err(ApiError::bad_request(
            "Unsupported response_type. Pyo only issues authorization codes.",
        ));
    }
    if p.code_challenge_method != "S256" || p.code_challenge.len() < 43 {
        return Err(ApiError::bad_request(
            "This app didn't send a PKCE (S256) challenge, which Pyo requires.",
        ));
    }
    if !resource_ok(p.resource.as_deref(), &our_resources(headers)) {
        return Err(ApiError::bad_request(
            "This app asked for access to something other than Pyo's MCP server.",
        ));
    }
    Ok(client)
}

/// What the consent page shows: who is asking, and where it sends you back.
/// The name is the app's own claim (anyone can register one), so the page
/// also shows where it sends you back, and the host of a metadata
/// document's client.
async fn client_info(
    State(s): State<AppState>,
    headers: HeaderMap,
    SessionUser(_user): SessionUser,
    Query(p): Query<AuthorizeParams>,
) -> ApiResult<Json<Value>> {
    let client = checked(&s, &headers, &p).await?;
    Ok(Json(json!({
        "name": client.name,
        "clientHost": client.host,
        "redirectHost": redirect_origin(&p.redirect_uri),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApproveBody {
    #[serde(flatten)]
    params: AuthorizeParams,
    allow: bool,
}

/// The user's answer: a redirect back to the client with a code, or with
/// access_denied.
async fn approve(
    State(s): State<AppState>,
    headers: HeaderMap,
    SessionUser(user): SessionUser,
    Json(b): Json<ApproveBody>,
) -> ApiResult<Json<Value>> {
    let p = &b.params;
    let client = checked(&s, &headers, p).await?;
    let mut url = reqwest::Url::parse(&p.redirect_uri)
        .map_err(|_| ApiError::bad_request("The redirect URI isn't a valid URL."))?;
    let code = if b.allow {
        if is_document(&p.client_id) {
            remember_client(&s.db, &p.client_id, &client).await?;
        }
        let code = secret_token();
        let resource = p
            .resource
            .clone()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| mcp_resource(&headers));
        sqlx::query(
            "INSERT INTO pyo.oauth_codes (code_hash, client_id, user_id, redirect_uri, code_challenge, scope, resource, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, now() + interval '5 minutes')",
        )
        .bind(sha256_hex(&code))
        .bind(&p.client_id)
        .bind(&user.id)
        .bind(&p.redirect_uri)
        .bind(&p.code_challenge)
        .bind(access_scope(scope_access(p.scope.as_deref().unwrap_or(SCOPE))))
        .bind(&resource)
        .execute(&s.db)
        .await?;
        Some(code)
    } else {
        None
    };
    {
        let mut q = url.query_pairs_mut();
        match &code {
            Some(c) => q.append_pair("code", c),
            None => q.append_pair("error", "access_denied"),
        };
        if let Some(st) = &p.state {
            q.append_pair("state", st);
        }
        q.append_pair("iss", &base_url(&headers));
    }
    Ok(Json(json!({ "redirect": url.to_string() })))
}

// ── Tokens ───────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    code_verifier: String,
    #[serde(default)]
    refresh_token: String,
    /// RFC 8707: when sent, it has to be the grant's.
    #[serde(default)]
    resource: Option<String>,
}

fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    if !(43..=128).contains(&verifier.len()) {
        return false;
    }
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest) == challenge
}

/// A fresh access/refresh pair for a grant, replacing the previous one
/// (whose refresh token is remembered, to notice it coming back).
async fn issue(s: &AppState, grant_id: &str, scope: &str) -> sqlx::Result<Value> {
    let access = format!("pyoa_{}", secret_token());
    let refresh = format!("pyor_{}", secret_token());
    sqlx::query(
        "UPDATE pyo.oauth_grants SET access_hash = $2, access_expires_at = now() + make_interval(secs => $4),
                previous_refresh_hash = refresh_hash,
                refresh_hash = $3, refresh_expires_at = now() + make_interval(days => $5) WHERE id = $1",
    )
    .bind(grant_id)
    .bind(sha256_hex(&access))
    .bind(sha256_hex(&refresh))
    .bind(ACCESS_SECS as f64)
    .bind(REFRESH_DAYS as i32)
    .execute(&s.db)
    .await?;
    Ok(
        json!({ "access_token": access, "token_type": "Bearer", "expires_in": ACCESS_SECS, "refresh_token": refresh, "scope": scope }),
    )
}

async fn token(State(s): State<AppState>, Form(f): Form<TokenForm>) -> Response {
    let r: Result<Response, sqlx::Error> = async {
        match f.grant_type.as_str() {
            "authorization_code" => {
                // A code works once, even if the exchange fails.
                let row: Option<(String, String, String, String, String, String)> = sqlx::query_as(
                    "DELETE FROM pyo.oauth_codes WHERE code_hash = $1 AND expires_at > now()
                     RETURNING client_id, user_id, redirect_uri, code_challenge, scope, resource",
                )
                .bind(sha256_hex(&f.code))
                .fetch_optional(&s.db)
                .await?;
                let Some((client_id, user_id, redirect_uri, challenge, scope, resource)) = row else {
                    return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "The code is unknown, used or expired."));
                };
                if client_id != f.client_id || redirect_uri != f.redirect_uri || !pkce_ok(&f.code_verifier, &challenge) {
                    return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "The code doesn't match this client, redirect URI or PKCE verifier."));
                }
                // A metadata document's client: its document still lists
                // where the code went.
                if is_document(&client_id) && !document_client(&client_id).await.is_ok_and(|c| c.returns_to(&redirect_uri)) {
                    return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_client", "This app's metadata document didn't load, or no longer lists this redirect URI."));
                }
                if !resource_ok(f.resource.as_deref(), std::slice::from_ref(&resource)) {
                    return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_target", "The code was issued for another resource."));
                }
                let grant = new_id("grant");
                sqlx::query("INSERT INTO pyo.oauth_grants (id, client_id, user_id, scope, resource) VALUES ($1, $2, $3, $4, $5)")
                    .bind(&grant)
                    .bind(&client_id)
                    .bind(&user_id)
                    .bind(&scope)
                    .bind(&resource)
                    .execute(&s.db)
                    .await?;
                Ok(Json(issue(&s, &grant, &scope).await?).into_response())
            }
            "refresh_token" => {
                let hash = sha256_hex(&f.refresh_token);
                let row: Option<(String, String, String, String)> = sqlx::query_as("SELECT id, client_id, scope, resource FROM pyo.oauth_grants WHERE refresh_hash = $1 AND refresh_expires_at > now()")
                    .bind(&hash)
                    .fetch_optional(&s.db)
                    .await?;
                let Some((grant, client_id, scope, resource)) = row else {
                    // A refresh token that was already exchanged: someone
                    // else has a copy. The grant ends for both.
                    let revoked = sqlx::query("DELETE FROM pyo.oauth_grants WHERE previous_refresh_hash = $1").bind(&hash).execute(&s.db).await?.rows_affected();
                    if revoked > 0 {
                        tracing::warn!("a used OAuth refresh token came back; its grant is revoked");
                    }
                    return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "The refresh token is unknown, used or expired. Connect again."));
                };
                if !f.client_id.is_empty() && f.client_id != client_id {
                    return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "This refresh token belongs to another client."));
                }
                if !resource_ok(f.resource.as_deref(), std::slice::from_ref(&resource)) {
                    return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_target", "This refresh token is for another resource."));
                }
                Ok(Json(issue(&s, &grant, &scope).await?).into_response())
            }
            _ => Ok(oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", "Use authorization_code or refresh_token.")),
        }
    }
    .await;
    let mut resp = r.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "token endpoint");
        oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "Couldn't issue a token.",
        )
    });
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    resp
}

// ── Using a token (the MCP endpoint) ─────────────────────────────────────────

/// A user acting through an OAuth access token issued for the MCP resource,
/// and the name of the assistant they approved.
pub struct OAuthUser(pub User, pub String);

impl FromRequestParts<AppState> for OAuthUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self, Self::Rejection> {
        let Ok(crate::ratelimit::ClientIp(ip)) =
            crate::ratelimit::ClientIp::from_request_parts(parts, s).await;
        // 401 points the client at how to get a token (RFC 9728).
        let challenge = |error: Option<&str>| {
            let mut meta = format!(
                "{}/.well-known/oauth-protected-resource/api/mcp",
                base_url(&parts.headers)
            );
            // The whole tool list's address has its own (RFC 9728).
            if parts.uri.query() == Some(crate::mcp::ALL_TOOLS) {
                meta = format!("{meta}?{}", crate::mcp::ALL_TOOLS);
            }
            let value = match error {
                Some(e) => {
                    format!("Bearer error=\"{e}\", resource_metadata=\"{meta}\", scope=\"{SCOPE}\"")
                }
                None => format!("Bearer resource_metadata=\"{meta}\", scope=\"{SCOPE}\""),
            };
            let mut r = (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Sign in to Pyo: this MCP server uses OAuth." })),
            )
                .into_response();
            if let Ok(v) = header::HeaderValue::from_str(&value) {
                r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
            }
            r
        };
        let Some(token) = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
        else {
            return Err(challenge(None));
        };
        let hash = sha256_hex(token);
        type Grant = (String, String, String, String, bool, bool, String, String);
        let row: Option<Grant> = sqlx::query_as(
            "SELECT u.id, u.name, u.email, u.timezone, u.is_admin AND NOT pyo.needs_two_factor(u.id, $2), u.must_set_up, c.name, g.scope
               FROM pyo.oauth_grants g JOIN pyo.users u ON u.id = g.user_id JOIN pyo.oauth_clients c ON c.id = g.client_id
              WHERE g.access_hash = $1 AND g.access_expires_at > now()",
        )
        .bind(&hash)
        .bind(crate::hosted())
        .fetch_optional(&s.db)
        .await
        .map_err(|_| challenge(None))?;
        // Wrong tokens count per address; a token's requests per token.
        let Some((id, name, email, timezone, is_admin, must_set_up, client, scope)) = row else {
            crate::ratelimit::take(&s.db, &[(crate::ratelimit::API_KEY_WRONG_IP, &ip)])
                .await
                .map_err(IntoResponse::into_response)?;
            return Err(challenge(Some("invalid_token")));
        };
        crate::ratelimit::take(&s.db, &[(crate::ratelimit::API_KEY_REQUESTS, &hash)])
            .await
            .map_err(IntoResponse::into_response)?;
        // Still on the installer's printed sign-in: nothing works until it's replaced.
        if must_set_up {
            return Err(challenge(Some("invalid_token")));
        }
        // The same limits as an API key with the access the user chose, in
        // all their teams: what the account and the installation allow stays
        // with the dashboard. From where admins may not sign in, an admin's
        // assistant acts as a member only (admin_sign_in.rs).
        let is_admin = is_admin
            && crate::admin_sign_in::admits(
                &s.db,
                &crate::admin_sign_in::Source::from_parts(parts),
            )
            .await
            .map_err(|_| challenge(None))?;
        let user = User {
            id,
            name,
            email,
            timezone,
            is_admin,
            must_set_up,
            key: Some(KeyScope {
                access: scope_access(&scope),
                teams: None,
            }),
        };
        crate::audit::set_actor(&user, crate::audit::Via::Mcp, Some(&client));
        let _ = sqlx::query("UPDATE pyo.oauth_grants SET last_used_at = now() WHERE access_hash = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')")
            .bind(&hash)
            .execute(&s.db)
            .await;
        Ok(OAuthUser(user, client))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_are_access_levels() {
        assert_eq!(scope_access("pyo"), KeyAccess::Full);
        assert_eq!(scope_access("pyo:deploy"), KeyAccess::Deploy);
        assert_eq!(scope_access("pyo:read"), KeyAccess::Read);
        assert_eq!(scope_access("pyo:sandboxes"), KeyAccess::Sandboxes);
        assert_eq!(scope_access("openid pyo:read"), KeyAccess::Read);
        assert_eq!(scope_access(""), KeyAccess::Full);
        assert_eq!(access_scope(scope_access("pyo:deploy")), "pyo:deploy");
    }

    #[test]
    fn pkce_s256() {
        // RFC 7636 appendix B.
        assert!(pkce_ok(
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
        assert!(!pkce_ok(
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            "nope"
        ));
    }

    #[test]
    fn redirect_uris() {
        // What MCP clients register: Claude, Claude Code, Cursor, VS Code.
        for ok in [
            "https://claude.ai/api/mcp/auth_callback",
            "http://localhost:33418/callback",
            "http://127.0.0.1:5000/cb",
            "http://[::1]:5000/cb",
            "cursor://anysphere.cursor-retrieval/oauth/user-pyo/callback",
            "https://vscode.dev/redirect",
            "com.example.app:/oauth",
        ] {
            assert!(redirect_ok(ok), "{ok}");
        }
        for bad in [
            "http://evil.example.com/cb",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
            "vbscript:x",
            "https://x.example.com/cb#frag",
            "https://user:pw@x.example.com/cb",
            "http://localhost.evil.com/cb",
            "not a url",
        ] {
            assert!(!redirect_ok(bad), "{bad}");
        }
        assert_eq!(
            redirect_origin("https://claude.ai/api/mcp/auth_callback"),
            "https://claude.ai"
        );
        assert_eq!(
            redirect_origin("http://127.0.0.1:5000/cb"),
            "http://127.0.0.1:5000"
        );
        assert_eq!(
            redirect_origin("cursor://anysphere.cursor-retrieval/oauth"),
            "cursor://anysphere.cursor-retrieval"
        );
        assert_eq!(
            redirect_origin("com.example.app:/oauth"),
            "com.example.app:"
        );
    }

    #[test]
    fn tokens_are_for_this_mcp_server_only() {
        let ours = [
            "https://pyo.tail1.ts.net/api/mcp".to_owned(),
            "http://100.64.0.1:8000/api/mcp".to_owned(),
        ];
        assert!(resource_ok(None, &ours));
        assert!(resource_ok(Some(""), &ours));
        assert!(resource_ok(Some("https://pyo.tail1.ts.net/api/mcp"), &ours));
        assert!(resource_ok(Some("http://100.64.0.1:8000/api/mcp"), &ours));
        assert!(resource_ok(
            Some("https://pyo.tail1.ts.net/api/mcp/"),
            &ours
        ));
        assert!(!resource_ok(
            Some("https://other.example.com/api/mcp"),
            &ours
        ));
        assert!(!resource_ok(Some("https://pyo.tail1.ts.net/api"), &ours));
        // The whole tool list's address is the same endpoint.
        assert!(resource_ok(
            Some("https://pyo.tail1.ts.net/api/mcp?tools=all"),
            &ours
        ));
        assert!(resource_ok(
            Some("https://pyo.tail1.ts.net/api/mcp/?tools=all"),
            &ours
        ));
        assert!(resource_ok(
            Some("http://100.64.0.1:8000/api/mcp?tools=all"),
            &ours
        ));
        // A code or refresh token issued for it, sent back as either.
        let granted = ["https://pyo.tail1.ts.net/api/mcp?tools=all".to_owned()];
        assert!(resource_ok(
            Some("https://pyo.tail1.ts.net/api/mcp?tools=all"),
            &granted
        ));
        assert!(resource_ok(
            Some("https://pyo.tail1.ts.net/api/mcp"),
            &granted
        ));
        // Other queries and hosts aren't.
        for bad in [
            "https://pyo.tail1.ts.net/api/mcp?tools=some",
            "https://pyo.tail1.ts.net/api/mcp?x=1&tools=all",
            "https://pyo.tail1.ts.net/api/mcp?tools=all&x=1",
            "https://pyo.tail1.ts.net/api/mcp?tools=all/",
            "https://pyo.tail1.ts.net/api/mcptools=all",
            "https://pyo.tail1.ts.net/api?tools=all",
            "https://other.example.com/api/mcp?tools=all",
            "?tools=all",
            "tools=all",
        ] {
            assert!(!resource_ok(Some(bad), &ours), "{bad}");
        }
    }

    #[test]
    fn client_metadata_documents() {
        let id = "https://app.example.com/oauth/client.json";
        let url = document_url(id).unwrap();
        let doc = |v: Value| serde_json::to_vec(&v).unwrap();
        // Accepted: its name and host, and the redirect URIs Pyo accepts.
        let c = parse_document(
            &url,
            &doc(json!({
                "client_id": id, "client_name": "Example App", "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://app.example.com/cb", "http://localhost:3000/cb", "http://evil.example.com/cb", "javascript:alert(1)"],
            })),
        )
        .unwrap();
        assert_eq!(c.name, "Example App");
        assert_eq!(c.host.as_deref(), Some("app.example.com"));
        assert!(c.returns_to("https://app.example.com/cb"));
        assert!(c.returns_to("http://localhost:3000/cb"));
        // A redirect it doesn't list, or one Pyo doesn't accept.
        for uri in [
            "https://app.example.com/other",
            "https://evil.example.com/cb",
            "http://evil.example.com/cb",
            "javascript:alert(1)",
        ] {
            assert!(!c.returns_to(uri), "{uri}");
        }
        // Without a name: its host.
        let c = parse_document(&url, &doc(json!({ "client_id": id }))).unwrap();
        assert_eq!(c.name, "app.example.com");
        assert!(!c.returns_to("https://app.example.com/cb"));
        // Its client_id has to be the URL, exactly.
        for other in [
            "https://other.example.com/oauth/client.json",
            "https://app.example.com/oauth/client.json/",
            "https://app.example.com/oauth/other.json",
            "",
        ] {
            let e = parse_document(
                &url,
                &doc(
                    json!({ "client_id": other, "redirect_uris": ["https://app.example.com/cb"] }),
                ),
            )
            .unwrap_err();
            assert!(e.contains("another client_id"), "{other}: {e}");
        }
        assert!(parse_document(&url, b"not json").is_err());
        assert!(parse_document(&url, &doc(json!({ "client_name": "X" }))).is_err());
        // Over 5 KB: refused, whatever it says.
        let big = doc(json!({ "client_id": id, "client_name": "x".repeat(6000) }));
        let e = parse_document(&url, &big).unwrap_err();
        assert!(e.contains("5 KB"), "{e}");
        // The address: https with a path, written the way it parses.
        for bad in [
            "http://app.example.com/oauth/client.json",
            "https://app.example.com",
            "https://app.example.com/",
            "https://user@app.example.com/client.json",
            "https://app.example.com/client.json#x",
            "https://app.example.com/a/../client.json",
            "https://app.example.com/./client.json",
            "https://app.example.com:443/client.json",
            "https://APP.example.com/client.json",
            "ftp://app.example.com/client.json",
            "not a url",
        ] {
            assert!(document_url(bad).is_err(), "{bad}");
        }
        assert!(is_document(id) && is_document("http://app.example.com/client.json"));
        assert!(!is_document("mcpc_0dakmctwrd"));
    }

    /// Never fetched from this machine, a private network (a LAN, the
    /// tailnet) or a reserved one, and never over plain http.
    #[tokio::test]
    async fn documents_come_from_the_internet_only() {
        for id in [
            "https://127.0.0.1/client.json",
            "https://localhost/client.json",
            "https://[::1]/client.json",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.5/client.json",
            "https://10.43.0.1/client.json",
            "https://192.168.1.10/client.json",
            "https://100.64.0.1/client.json",
            "https://[fd12:3456::1]/client.json",
        ] {
            let e = document_client(id).await.unwrap_err();
            assert!(e.contains("can't fetch"), "{id}: {e}");
        }
        let e = document_client("http://app.example.com/client.json")
            .await
            .unwrap_err();
        assert!(e.contains("https://"), "{e}");
    }

    /// Dynamic registration stays, next to metadata documents.
    #[tokio::test]
    async fn metadata_offers_both_ways_to_be_a_client() {
        let Json(m) = server_metadata(HeaderMap::new()).await;
        assert_eq!(m["client_id_metadata_document_supported"], true);
        assert!(
            m["registration_endpoint"]
                .as_str()
                .unwrap()
                .ends_with("/api/oauth/register")
        );
    }

    /// Against a real Postgres (DATABASE_URL, a throwaway one): a
    /// registered client is found as before, and a metadata document's
    /// client is kept as one row, by its name and host.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn registered_clients() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        let uris = ["http://localhost:3000/cb".to_owned()];
        let id = add_client(&db, "Test client", &uris).await.unwrap();
        assert!(id.starts_with("mcpc_"), "{id}");
        let c = find_client(&db, &id).await.unwrap();
        assert_eq!((c.name.as_str(), c.host.as_deref()), ("Test client", None));
        assert!(c.returns_to("http://localhost:3000/cb"));
        assert!(!c.returns_to("https://evil.example.com/cb"));
        let e = find_client(&db, "mcpc_notregistered").await.unwrap_err();
        assert!(e.message.contains("isn't registered"), "{}", e.message);

        let doc_id = format!("https://{}.example.com/client.json", id.replace('_', "-"));
        let doc = Client {
            name: "Example".into(),
            redirect_uris: vec!["https://app.example.com/cb".into()],
            host: Some("app.example.com".into()),
        };
        remember_client(&db, &doc_id, &doc).await.unwrap();
        let renamed = Client {
            name: "Example 2".into(),
            ..doc.clone()
        };
        remember_client(&db, &doc_id, &renamed).await.unwrap();
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT name FROM pyo.oauth_clients WHERE id = $1")
                .bind(&doc_id)
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(rows, [("Example 2 (app.example.com)".to_owned(),)]);
    }

    #[test]
    fn the_issuer_isnt_read_from_forwarded_headers() {
        let tailnet = &["https://pyo.tail1.ts.net".to_owned()];
        // Set: always that.
        assert_eq!(
            pick_base_url(Some("https://pyo.example.com"), tailnet, "evil.example.com"),
            "https://pyo.example.com"
        );
        // The tailnet name: https.
        assert_eq!(
            pick_base_url(None, tailnet, "pyo.tail1.ts.net"),
            "https://pyo.tail1.ts.net"
        );
        assert_eq!(
            pick_base_url(None, tailnet, "PYO.tail1.ts.net"),
            "https://pyo.tail1.ts.net"
        );
        // Anything else: plain http at that host, as it came.
        assert_eq!(
            pick_base_url(None, tailnet, "100.64.0.1:8000"),
            "http://100.64.0.1:8000"
        );
        assert_eq!(
            pick_base_url(None, &[], "localhost:8000"),
            "http://localhost:8000"
        );
        assert_eq!(
            pick_base_url(None, &[], "evil.com/x@"),
            "http://localhost:8000"
        );
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "localhost:8000".parse().unwrap());
        h.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        assert!(!base_url(&h).contains("evil"));
    }
}
