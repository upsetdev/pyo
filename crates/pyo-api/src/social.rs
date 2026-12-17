//! Signing in with Google or GitHub.
//!
//! - `GET /api/auth/{google,github}/start` sends the browser to the
//!   provider with a random state. A cookie that lasts 10 minutes holds
//!   the same state, so only the browser that started a sign-in can
//!   finish it. Google gets PKCE too.
//! - The provider sends the browser back: Google to
//!   `/api/auth/google/callback`, GitHub to the GitHub App's callback
//!   (`/api/github/authorized`, which hands sign-ins here).
//! - A provider account linked before opens its Pyo account. Otherwise a
//!   verified email that a Pyo account has links the two (decided
//!   2026-12-18). A new email makes an account when sign-up is open or
//!   when an invite to that address came along. Such an account has no
//!   password until "Forgot password" sets one.
//! - Two-factor, when on, asks for its code next (`/login#challenge=`),
//!   and an installation admin signs in only from where the limit allows.
//! - Anything that goes wrong lands on `/login?signInError=<reason>`, and
//!   the page says what to do.
//!
//! Google needs an OAuth client an admin saves in Settings → Security.
//! GitHub uses the installation's GitHub App, which needs the "Email
//! addresses" account permission (read).

use axum::{
    Router,
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AppState,
    admin_sign_in::Source,
    auth::User,
    cookies::{Cookie, CookieJar},
    error::{ApiError, ApiResult, Query},
    github::{GithubApp, api_base, http},
    ids::{new_id, secret_token},
};

/// Holds a sign-in in progress (see the module docs).
const COOKIE: &str = "pyo_sign_in_with";
const COOKIE_SECS: i64 = 600;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/google/start", get(start_google))
        .route("/github/start", get(start_github))
        .route("/google/callback", get(google_callback))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    Google,
    Github,
}

impl Provider {
    fn as_str(self) -> &'static str {
        match self {
            Provider::Google => "google",
            Provider::Github => "github",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Provider::Google => "Google",
            Provider::Github => "GitHub",
        }
    }
}

// ── Settings ───────────────────────────────────────────────────────────────

/// Google's OAuth client, kept in `pyo.settings` ('google'). The secret is
/// sealed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GoogleSettings {
    pub client_id: String,
    pub client_secret_sealed: String,
    /// Where Pyo is reached: Google sends people back to
    /// {public_url}/api/auth/google/callback.
    pub public_url: String,
}

impl GoogleSettings {
    /// For the dashboard (its admin): no secret.
    pub fn public(&self) -> Value {
        json!({ "clientId": self.client_id, "redirectUri": google_redirect(self) })
    }
}

pub async fn google(db: &sqlx::PgPool) -> ApiResult<Option<GoogleSettings>> {
    let v: Option<Value> =
        sqlx::query_scalar("SELECT value FROM pyo.settings WHERE key = 'google'")
            .fetch_optional(db)
            .await?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok())
        .filter(|g: &GoogleSettings| !g.client_id.is_empty()))
}

/// The address Google's redirect URI starts with: what the dashboard
/// says, except on a hosted Pyo with `PYO_PUBLIC_URL` set (as the GitHub
/// App's).
pub fn public_base(given: &str) -> String {
    let given = if crate::hosted() {
        crate::oauth::configured_public_url().unwrap_or(given)
    } else {
        given
    };
    given.trim().trim_end_matches('/').to_owned()
}

pub fn validate_google(g: &GoogleSettings) -> ApiResult<()> {
    if g.client_id.is_empty() || g.client_id.contains(char::is_whitespace) {
        return Err(ApiError::bad_request(
            "Enter the client ID from Google Cloud.",
        ));
    }
    if g.client_secret_sealed.is_empty() {
        return Err(ApiError::bad_request(
            "Enter the client secret from Google Cloud.",
        ));
    }
    if !(g.public_url.starts_with("http://") || g.public_url.starts_with("https://")) {
        return Err(ApiError::bad_request(
            "The dashboard URL starts with http:// or https://.",
        ));
    }
    Ok(())
}

fn google_redirect(g: &GoogleSettings) -> String {
    format!("{}/api/auth/google/callback", g.public_url)
}

/// Whether the GitHub App may read the emails of who signs in with it.
/// Not known until Pyo has asked GitHub (previews/github.rs): offered, and
/// a sign-in without it says what's missing.
pub fn github_reads_emails(app: &GithubApp) -> bool {
    !app.permissions.is_object() || !app.permissions["email_addresses"].is_null()
}

/// The providers the sign-in page offers.
pub async fn available(db: &sqlx::PgPool) -> ApiResult<Vec<&'static str>> {
    let mut out = vec![];
    if google(db).await?.is_some() {
        out.push("google");
    }
    if crate::github::app(db)
        .await?
        .is_some_and(|a| github_reads_emails(&a))
    {
        out.push("github");
    }
    Ok(out)
}

// ── Starting ───────────────────────────────────────────────────────────────

/// A sign-in in progress, as the cookie holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Pending {
    provider: String,
    state: String,
    /// PKCE's verifier (Google).
    verifier: String,
    /// An invite link's secret, from the sign-up page.
    invite: Option<String>,
    /// Where to go after: a path on this dashboard.
    next: String,
}

fn encode(p: &Pending) -> String {
    let json = serde_json::to_vec(p).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
}

fn decode(s: &str) -> Option<Pending> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The pending sign-in, when this browser holds one.
fn pending(jar: &CookieJar) -> Option<Pending> {
    jar.get(COOKIE).and_then(decode)
}

/// Whether a GitHub callback is a sign-in this browser started, rather
/// than a team connecting GitHub (github.rs).
pub(crate) fn is_github_sign_in(jar: &CookieJar, state: Option<&str>) -> bool {
    pending(jar).is_some_and(|p| p.provider == "github" && Some(p.state.as_str()) == state)
}

/// A path on this dashboard, or "/": never another site.
fn safe_next(next: Option<&str>) -> String {
    match next.map(str::trim) {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && !n.starts_with("/\\")
                && !n.chars().any(|c| c.is_control() || c == '\\') =>
        {
            n.to_owned()
        }
        _ => "/".to_owned(),
    }
}

/// A dashboard path with its query, encoded.
fn path_with(path: &str, params: &[(&str, &str)]) -> String {
    let url = reqwest::Url::parse_with_params(&format!("http://pyo{path}"), params);
    match url {
        Ok(u) => match u.query().filter(|q| !q.is_empty()) {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_owned(),
        },
        Err(_) => path.to_owned(),
    }
}

/// S256: the challenge sent for PKCE's verifier.
fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Deserialize)]
struct StartQuery {
    next: Option<String>,
    invite: Option<String>,
}

async fn start_google(
    State(s): State<AppState>,
    jar: CookieJar,
    Query(q): Query<StartQuery>,
) -> Response {
    start(&s, jar, Provider::Google, q).await
}

async fn start_github(
    State(s): State<AppState>,
    jar: CookieJar,
    Query(q): Query<StartQuery>,
) -> Response {
    start(&s, jar, Provider::Github, q).await
}

async fn start(s: &AppState, jar: CookieJar, provider: Provider, q: StartQuery) -> Response {
    let p = Pending {
        provider: provider.as_str().to_owned(),
        state: secret_token(),
        verifier: secret_token(),
        invite: q.invite.filter(|i| !i.trim().is_empty()),
        next: safe_next(q.next.as_deref()),
    };
    let url = match provider {
        Provider::Google => match google(&s.db).await {
            Ok(Some(g)) => reqwest::Url::parse_with_params(
                "https://accounts.google.com/o/oauth2/v2/auth",
                [
                    ("client_id", g.client_id.as_str()),
                    ("redirect_uri", google_redirect(&g).as_str()),
                    ("response_type", "code"),
                    ("scope", "openid email profile"),
                    ("state", p.state.as_str()),
                    ("code_challenge", challenge(&p.verifier).as_str()),
                    ("code_challenge_method", "S256"),
                    ("prompt", "select_account"),
                ],
            )
            .map(String::from)
            .ok(),
            _ => None,
        },
        Provider::Github => match crate::github::app(&s.db).await {
            Ok(Some(app)) => Some(crate::github::authorize_url(&app, &p.state)),
            _ => None,
        },
    };
    let Some(url) = url.filter(|u| !u.is_empty()) else {
        return fail(jar, "unavailable");
    };
    match jar.add(Cookie {
        name: COOKIE,
        value: &encode(&p),
        max_age: COOKIE_SECS,
        secure: s.config.cookie_secure,
    }) {
        Ok(jar) => (jar, Redirect::to(&url)).into_response(),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "sign-in cookie");
            Redirect::to(&fail_path("failed")).into_response()
        }
    }
}

// ── Finishing ──────────────────────────────────────────────────────────────

fn fail_path(reason: &str) -> String {
    path_with("/login", &[("signInError", reason)])
}

/// Back to the sign-in page, which says what went wrong.
fn fail(jar: CookieJar, reason: &str) -> Response {
    (jar, Redirect::to(&fail_path(reason))).into_response()
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

async fn google_callback(
    State(s): State<AppState>,
    from: Source,
    headers: HeaderMap,
    jar: CookieJar,
    Query(q): Query<CallbackQuery>,
) -> Response {
    finish(&s, &from, &headers, jar, Provider::Google, q.code, q.state).await
}

/// What the provider says about who signed in.
#[derive(Debug, Clone)]
struct Profile {
    /// The provider's id for the account.
    subject: String,
    email: String,
    /// The provider checked the email belongs to them.
    verified: bool,
    name: String,
}

/// A step that failed: the reason the sign-in page shows.
type Step<T> = Result<T, &'static str>;

fn broken<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> &'static str {
    move |e| {
        tracing::warn!(error = %e, "{what}");
        "failed"
    }
}

/// The provider sent the browser back with `code`: sign in, or say why not.
pub(crate) async fn finish(
    s: &AppState,
    from: &Source,
    headers: &HeaderMap,
    jar: CookieJar,
    provider: Provider,
    code: Option<String>,
    state: Option<String>,
) -> Response {
    let p = pending(&jar);
    let jar = match jar.remove(COOKIE, s.config.cookie_secure) {
        Ok(j) => j,
        Err(_) => CookieJar::default(),
    };
    let Some(p) = p.filter(|p| p.provider == provider.as_str() && Some(&p.state) == state.as_ref())
    else {
        return fail(jar, "expired");
    };
    let Some(code) = code.filter(|c| !c.is_empty()) else {
        return fail(jar, "denied");
    };
    let profile = match provider {
        Provider::Google => google_profile(s, &code, &p.verifier).await,
        Provider::Github => github_profile(s, &code).await,
    };
    let profile = match profile {
        Ok(v) => v,
        Err(reason) => return fail(jar, reason),
    };
    match sign_in(s, from, headers, jar, provider, &profile, &p).await {
        Ok(r) => r,
        Err((jar, reason)) => fail(jar, reason),
    }
}

async fn google_profile(s: &AppState, code: &str, verifier: &str) -> Step<Profile> {
    let g = google(&s.db)
        .await
        .map_err(|e| broken("Google settings")(format!("{e:?}")))?
        .ok_or("unavailable")?;
    let secret = s
        .sealer
        .open(&g.client_secret_sealed)
        .map_err(broken("Google client secret"))?;
    let redirect = google_redirect(&g);
    // Google takes a form: the same encoding a URL's query has.
    let form = reqwest::Url::parse_with_params(
        "http://form/",
        [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", g.client_id.as_str()),
            ("client_secret", secret.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", verifier),
        ],
    )
    .map_err(broken("Google token form"))?
    .query()
    .unwrap_or("")
    .to_owned();
    let res = http()
        .post("https://oauth2.googleapis.com/token")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(form)
        .send()
        .await
        .map_err(broken("Google token"))?;
    let v: Value = res.json().await.map_err(broken("Google token"))?;
    let Some(token) = v["access_token"].as_str().filter(|t| !t.is_empty()) else {
        let error = &v["error"];
        tracing::warn!(%error, "Google gave no token");
        return Err("failed");
    };
    let res = http()
        .get("https://openidconnect.googleapis.com/v1/userinfo")
        .bearer_auth(token)
        .send()
        .await
        .map_err(broken("Google profile"))?;
    if !res.status().is_success() {
        tracing::warn!(status = %res.status(), "Google profile");
        return Err("failed");
    }
    let v: Value = res.json().await.map_err(broken("Google profile"))?;
    google_profile_of(&v).ok_or("no-email")
}

/// Google's userinfo answer, as a profile.
fn google_profile_of(v: &Value) -> Option<Profile> {
    Some(Profile {
        subject: v["sub"].as_str().filter(|s| !s.is_empty())?.to_owned(),
        email: v["email"].as_str().filter(|s| !s.is_empty())?.to_owned(),
        verified: v["email_verified"].as_bool().unwrap_or(false),
        name: v["name"].as_str().unwrap_or("").to_owned(),
    })
}

async fn github_profile(s: &AppState, code: &str) -> Step<Profile> {
    let app = crate::github::app(&s.db)
        .await
        .map_err(|e| broken("GitHub settings")(format!("{e:?}")))?
        .ok_or("unavailable")?;
    let token = crate::github::user_token(s, &app, code)
        .await
        .map_err(|e| broken("GitHub token")(format!("{e:#}")))?;
    let get = |path: &str| {
        http()
            .get(format!("{}{path}", api_base()))
            .bearer_auth(&token)
            .header("accept", "application/vnd.github+json")
            .send()
    };
    let res = get("/user").await.map_err(broken("GitHub user"))?;
    if !res.status().is_success() {
        tracing::warn!(status = %res.status(), "GitHub user");
        return Err("failed");
    }
    let user: Value = res.json().await.map_err(broken("GitHub user"))?;
    let res = get("/user/emails").await.map_err(broken("GitHub emails"))?;
    // The app hasn't the "Email addresses" permission.
    if matches!(res.status().as_u16(), 403 | 404) {
        return Err("github-email");
    }
    if !res.status().is_success() {
        tracing::warn!(status = %res.status(), "GitHub emails");
        return Err("failed");
    }
    let emails: Value = res.json().await.map_err(broken("GitHub emails"))?;
    github_profile_of(&user, &emails).ok_or("no-email")
}

/// GitHub's `/user` and `/user/emails` answers, as a profile: the primary
/// email, and only when it's verified.
fn github_profile_of(user: &Value, emails: &Value) -> Option<Profile> {
    let id = user["id"].as_i64()?;
    let primary = emails
        .as_array()?
        .iter()
        .find(|e| e["primary"].as_bool() == Some(true))?;
    Some(Profile {
        subject: id.to_string(),
        email: primary["email"]
            .as_str()
            .filter(|s| !s.is_empty())?
            .to_owned(),
        verified: primary["verified"].as_bool().unwrap_or(false),
        name: user["name"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .or(user["login"].as_str())
            .unwrap_or("")
            .to_owned(),
    })
}

/// The Pyo account for a provider's account.
#[derive(Debug)]
enum Account {
    /// Linked before, or now by its verified email.
    Existing(User),
    /// Made now. `invited`: it joined the invite's team.
    Created(User, bool),
    /// None, and none may be made: the reason.
    Refused(&'static str),
}

/// Find, link or make the account (see the module docs).
async fn account_for(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    allow_signup: bool,
    provider: Provider,
    profile: &Profile,
    invite: Option<&str>,
) -> ApiResult<Account> {
    let linked: Option<User> = sqlx::query_as(
        "SELECT u.id, u.name, u.email, u.timezone, u.is_admin, u.must_set_up
           FROM pyo.user_identities i JOIN pyo.users u ON u.id = i.user_id
          WHERE i.provider = $1 AND i.subject = $2",
    )
    .bind(provider.as_str())
    .bind(&profile.subject)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(u) = linked {
        return Ok(Account::Existing(u));
    }
    if !profile.verified {
        return Ok(Account::Refused("no-email"));
    }
    let Ok(email) = crate::auth::normalize_email(&profile.email) else {
        return Ok(Account::Refused("no-email"));
    };
    let link = |user_id: String| {
        sqlx::query(
            "INSERT INTO pyo.user_identities (provider, subject, user_id, email) VALUES ($1, $2, $3, $4)",
        )
        .bind(provider.as_str())
        .bind(profile.subject.clone())
        .bind(user_id)
        .bind(email.clone())
    };
    let existing: Option<User> = sqlx::query_as(
        "SELECT id, name, email, timezone, is_admin, must_set_up FROM pyo.users WHERE email = $1",
    )
    .bind(&email)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(u) = existing {
        // The installer's printed sign-in is replaced on the dashboard.
        if u.must_set_up {
            return Ok(Account::Refused("closed"));
        }
        link(u.id.clone()).execute(&mut **tx).await?;
        return Ok(Account::Existing(u));
    }
    let invite = match invite {
        Some(t) => crate::auth::find_invite(&mut **tx, t).await?,
        None => None,
    };
    let invite = match invite {
        Some(i) if i.email == email => Some(i),
        Some(_) => return Ok(Account::Refused("invite-email")),
        None if allow_signup => None,
        None => return Ok(Account::Refused("closed")),
    };
    let name: String = {
        let n = profile.name.trim();
        let n = if n.is_empty() {
            email.split('@').next().unwrap_or("")
        } else {
            n
        };
        n.chars().filter(|c| !c.is_control()).take(80).collect()
    };
    let user = User {
        id: new_id("usr"),
        name,
        email: email.clone(),
        timezone: "UTC".into(),
        is_admin: false,
        must_set_up: false,
        key: None,
    };
    // No password: an empty hash never matches one.
    sqlx::query("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, $3, '')")
        .bind(&user.id)
        .bind(&user.email)
        .bind(&user.name)
        .execute(&mut **tx)
        .await?;
    link(user.id.clone()).execute(&mut **tx).await?;
    let invited = invite.is_some();
    match &invite {
        Some(i) => crate::auth::accept_invite(&mut **tx, i, &user.id).await?,
        None => crate::auth::create_own_team(tx, &user).await?,
    }
    Ok(Account::Created(user, invited))
}

/// Sign in to the account `profile` opens: a session, or the code step.
async fn sign_in(
    s: &AppState,
    from: &Source,
    headers: &HeaderMap,
    jar: CookieJar,
    provider: Provider,
    profile: &Profile,
    p: &Pending,
) -> Result<Response, (CookieJar, &'static str)> {
    macro_rules! tried {
        ($e:expr, $what:literal) => {
            match $e {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(error = ?e, $what);
                    return Err((jar, "failed"));
                }
            }
        };
    }
    let mut tx = tried!(s.db.begin().await, "sign-in transaction");
    let account = tried!(
        account_for(
            &mut tx,
            s.config.allow_signup,
            provider,
            profile,
            p.invite.as_deref(),
        )
        .await,
        "sign-in account"
    );
    let (user, created, invited) = match account {
        Account::Existing(u) => (u, false, false),
        Account::Created(u, invited) => (u, true, invited),
        Account::Refused(reason) => return Err((jar, reason)),
    };
    tried!(tx.commit().await, "sign-in commit");
    let how = format!("with {}", provider.label());
    if !tried!(
        crate::admin_sign_in::sign_in_allowed(s, &user, from, &how).await,
        "admin sign-in check"
    ) {
        // As a password sign-in: nothing tells it's an admin account.
        return Err((jar, "failed"));
    }
    if tried!(
        crate::twofactor::enabled(&s.db, &user.id).await,
        "two-factor check"
    ) {
        let challenge = tried!(
            crate::twofactor::start_challenge(&s.db, &user.id, provider.as_str()).await,
            "two-factor challenge"
        );
        // In the fragment: it never reaches a server or a Referer.
        let to = format!(
            "{}#challenge={challenge}",
            path_with("/login", &[("next", p.next.as_str())])
        );
        return Ok((jar, Redirect::to(&to)).into_response());
    }
    crate::audit::account_event(
        &s.db,
        &user.id,
        &crate::audit::Who::person(&user),
        crate::audit::Entry {
            action: "auth.sign_in",
            title: &format!("Signed in {how}"),
            target: json!({}),
            failed: false,
        },
    )
    .await;
    let jar = match crate::auth::start_session(s, jar, &user.id, headers).await {
        Ok(j) => j,
        Err(e) => {
            tracing::warn!(error = ?e, "sign-in session");
            return Err((CookieJar::default(), "failed"));
        }
    };
    Ok((jar, Redirect::to(&landing(created, invited, &p.next))).into_response())
}

/// Where a finished sign-in goes. A new account that nobody invited and
/// has nowhere else to go: onboarding, as after signing up.
fn landing(created: bool, invited: bool, next: &str) -> String {
    if created && invited {
        // The invite is accepted: its page has nothing left to do.
        "/".to_owned()
    } else if created && next == "/" {
        "/?onboarding=1".to_owned()
    } else {
        next.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_stays_on_the_dashboard() {
        assert_eq!(safe_next(Some("/acme/projects?x=1")), "/acme/projects?x=1");
        assert_eq!(
            safe_next(Some("/cli-login?id=clg_1")),
            "/cli-login?id=clg_1"
        );
        for bad in [
            "//evil.example",
            "/\\evil.example",
            "https://evil.example",
            "evil",
            "/a\nb",
            "",
        ] {
            assert_eq!(safe_next(Some(bad)), "/", "{bad:?}");
        }
        assert_eq!(safe_next(None), "/");
    }

    #[test]
    fn pending_round_trips_and_ignores_junk() {
        let p = Pending {
            provider: "google".into(),
            state: "s".into(),
            verifier: "v".into(),
            invite: Some("inv".into()),
            next: "/a?b=c&d=e".into(),
        };
        let v = encode(&p);
        assert!(
            v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{v}"
        );
        assert_eq!(decode(&v), Some(p));
        assert_eq!(decode("not base64!"), None);
        assert_eq!(decode("e30"), None, "{{}} misses fields");
    }

    #[test]
    fn github_sign_in_only_with_its_own_state() {
        let p = Pending {
            provider: "github".into(),
            state: "abc".into(),
            verifier: String::new(),
            invite: None,
            next: "/".into(),
        };
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::COOKIE,
            format!("{COOKIE}={}", encode(&p)).parse().unwrap(),
        );
        let jar = CookieJar::from_headers(&h);
        assert!(is_github_sign_in(&jar, Some("abc")));
        assert!(!is_github_sign_in(&jar, Some("abd")));
        assert!(!is_github_sign_in(&jar, None));
        assert!(!is_github_sign_in(&CookieJar::default(), Some("abc")));
        let google = Pending {
            provider: "google".into(),
            ..p
        };
        h.insert(
            axum::http::header::COOKIE,
            format!("{COOKIE}={}", encode(&google)).parse().unwrap(),
        );
        assert!(!is_github_sign_in(
            &CookieJar::from_headers(&h),
            Some("abc")
        ));
    }

    #[test]
    fn paths_encode_their_query() {
        assert_eq!(
            path_with("/login", &[("next", "/a?b=c&d=e")]),
            "/login?next=%2Fa%3Fb%3Dc%26d%3De"
        );
        assert_eq!(fail_path("closed"), "/login?signInError=closed");
    }

    #[test]
    fn pkce_challenge_is_rfc_7636() {
        // RFC 7636 appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn github_uses_the_verified_primary_email() {
        let user = json!({ "id": 42, "login": "ada", "name": null });
        let emails = json!([
            { "email": "old@example.com", "primary": false, "verified": true },
            { "email": "ada@example.com", "primary": true, "verified": true },
        ]);
        let p = github_profile_of(&user, &emails).unwrap();
        assert_eq!(
            (
                p.subject.as_str(),
                p.email.as_str(),
                p.verified,
                p.name.as_str()
            ),
            ("42", "ada@example.com", true, "ada")
        );
        let unverified =
            json!([{ "email": "ada@example.com", "primary": true, "verified": false }]);
        assert!(!github_profile_of(&user, &unverified).unwrap().verified);
        assert!(github_profile_of(&user, &json!([])).is_none());
        assert!(github_profile_of(&json!({}), &emails).is_none());
    }

    #[test]
    fn google_needs_an_id_and_an_email() {
        let p = google_profile_of(&json!({
            "sub": "1", "email": "ada@example.com", "email_verified": true, "name": "Ada"
        }))
        .unwrap();
        assert!(p.verified && p.name == "Ada");
        let p = google_profile_of(&json!({ "sub": "1", "email": "ada@example.com" })).unwrap();
        assert!(!p.verified, "unverified unless Google says so");
        assert!(google_profile_of(&json!({ "email": "ada@example.com" })).is_none());
    }

    #[test]
    fn github_sign_in_needs_the_email_permission_once_known() {
        let mut app = GithubApp::default();
        assert!(github_reads_emails(&app), "not checked yet");
        app.permissions = json!({ "contents": "read" });
        assert!(!github_reads_emails(&app));
        app.permissions = json!({ "contents": "read", "email_addresses": "read" });
        assert!(github_reads_emails(&app));
    }

    #[test]
    fn landings() {
        assert_eq!(landing(true, false, "/"), "/?onboarding=1");
        assert_eq!(landing(true, false, "/cli-login?id=1"), "/cli-login?id=1");
        assert_eq!(landing(true, true, "/invite?invite=x"), "/");
        assert_eq!(landing(false, false, "/acme"), "/acme");
    }

    /// Against a real Postgres (DATABASE_URL, a throwaway one): a provider
    /// account links to the verified email's account, makes one only when
    /// sign-up is open or an invite to it came along, and opens the same
    /// account after.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    async fn accounts_link_or_are_made() {
        let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
            .await
            .unwrap();
        crate::migrate::run(&pool).await.unwrap();
        let tag = new_id("t").to_lowercase();
        let existing = new_id("usr");
        sqlx::query(
            "INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, 'E', 'x')",
        )
        .bind(&existing)
        .bind(format!("{tag}-e@social.test"))
        .execute(&pool)
        .await
        .unwrap();
        let profile = |sub: &str, email: &str, verified: bool| Profile {
            subject: format!("{tag}-{sub}"),
            email: format!("{tag}-{email}@social.test"),
            verified,
            name: "Ada Lovelace".into(),
        };
        let run = |allow: bool, p: Profile, invite: Option<String>| {
            let pool = pool.clone();
            async move {
                let mut tx = pool.begin().await.unwrap();
                let a = account_for(&mut tx, allow, Provider::Google, &p, invite.as_deref())
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
                a
            }
        };

        // A verified email links to its account, closed sign-up or not.
        let Account::Existing(u) = run(false, profile("1", "e", true), None).await else {
            panic!("not linked")
        };
        assert_eq!(u.id, existing);
        // Then the provider account opens it, whatever its email says now.
        let Account::Existing(u) = run(false, profile("1", "other", false), None).await else {
            panic!("not opened by its link")
        };
        assert_eq!(u.id, existing);

        // Unverified: nothing.
        assert!(matches!(
            run(true, profile("2", "e", false), None).await,
            Account::Refused("no-email")
        ));
        // New email, sign-up closed: nothing. Open: an account and a team.
        assert!(matches!(
            run(false, profile("3", "new", true), None).await,
            Account::Refused("closed")
        ));
        let Account::Created(u, false) = run(true, profile("3", "new", true), None).await else {
            panic!("not made")
        };
        assert_eq!(u.name, "Ada Lovelace");
        let (hash, teams): (String, i64) = sqlx::query_as(
            "SELECT u.password_hash, (SELECT count(*) FROM pyo.members m WHERE m.user_id = u.id) FROM pyo.users u WHERE u.id = $1",
        )
        .bind(&u.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((hash.as_str(), teams), ("", 1));
        assert!(!crate::auth::has_password(&pool, &u.id).await.unwrap());
        assert!(crate::auth::has_password(&pool, &existing).await.unwrap());

        // Sign-up closed, with an invite: only for the invite's address.
        let team = new_id("team");
        sqlx::query("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, 'T', $1)")
            .bind(&team)
            .execute(&pool)
            .await
            .unwrap();
        let member = new_id("mem");
        sqlx::query("INSERT INTO pyo.members (id, team_id, email, role, status) VALUES ($1, $2, $3, 'member', 'invited')")
            .bind(&member)
            .bind(&team)
            .bind(format!("{tag}-inv@social.test"))
            .execute(&pool)
            .await
            .unwrap();
        let token = {
            let mut tx = pool.begin().await.unwrap();
            let t = crate::auth::new_invite(&mut *tx, &member).await.unwrap();
            tx.commit().await.unwrap();
            t
        };
        assert!(matches!(
            run(false, profile("4", "someone", true), Some(token.clone())).await,
            Account::Refused("invite-email")
        ));
        let Account::Created(u, true) = run(false, profile("5", "inv", true), Some(token)).await
        else {
            panic!("invite not used")
        };
        let joined: String =
            sqlx::query_scalar("SELECT status FROM pyo.members WHERE id = $1 AND user_id = $2")
                .bind(&member)
                .bind(&u.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(joined, "active");

        // Only what this test made: its users' own teams, its team, its users.
        sqlx::query(
            "DELETE FROM pyo.teams WHERE id = $2 OR id IN (
               SELECT m.team_id FROM pyo.members m JOIN pyo.users u ON u.id = m.user_id
                WHERE u.email LIKE $1 AND m.role = 'owner')",
        )
        .bind(format!("{tag}-%"))
        .bind(&team)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM pyo.users WHERE email LIKE $1")
            .bind(format!("{tag}-%"))
            .execute(&pool)
            .await
            .unwrap();
    }
}
