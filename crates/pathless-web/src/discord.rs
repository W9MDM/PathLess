//! Visitor login through Discord: OAuth2 authorization code flow with PKCE,
//! scope `identify`. Discord's tokens are used once to read who it is and then
//! dropped; only the id and the display name are kept.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _};
use axum::extract::{RawQuery, Request, State};
use axum::http::{header, Extensions, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{json, Value};
use subtle::ConstantTimeEq as _;
use url::Url;

use crate::admin::{client_ip, internal, Throttle};
use crate::routes::{cookie, ensure_session, session_cookie, ApiError, ApiResult, SESSION_COOKIE};
use crate::session::{Login, PendingLogin};
use crate::settings::{base_origin, LoginRequired, Secret, Store};
use crate::state::AppState;
use crate::{lock, random_token};

const PENDING_FOR: Duration = Duration::from_secs(10 * 60);
const MAX_REPLY_BYTES: usize = 64 * 1024;
const MAX_NAME_CHARS: usize = 64;
/// Discord bans an address that sends too many bad codes, so guesses stop here.
const TRIES_PER_ADDRESS: u32 = 30;
const TRIES_TOTAL: u32 = 600;
const USER_AGENT: &str = concat!("DiscordBot (", env!("CARGO_PKG_REPOSITORY"), ", ", env!("CARGO_PKG_VERSION"), ")");

#[derive(Clone)]
pub struct Endpoints {
    pub authorize: String,
    pub token: String,
    pub me: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            authorize: "https://discord.com/oauth2/authorize".into(),
            token: "https://discord.com/api/v10/oauth2/token".into(),
            me: "https://discord.com/api/v10/users/@me".into(),
        }
    }
}

pub struct Discord {
    endpoints: Endpoints,
    http: reqwest::Client,
    throttle: Mutex<Throttle>,
}

impl Discord {
    pub fn new(endpoints: Endpoints) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Discord { endpoints, http, throttle: Mutex::new(Throttle::new(TRIES_PER_ADDRESS, TRIES_TOTAL)) })
    }
}

struct Config {
    client_id: String,
    secret: String,
    redirect_uri: String,
}

pub fn redirect_uri(store: &Store) -> Option<String> {
    base_origin(&store.get().public_base_url).ok().map(|base| format!("{base}/auth/discord/callback"))
}

/// `None` until the address, client id and secret are all set.
fn config(store: &Store) -> Option<Config> {
    let client_id = store.get().discord_client_id.clone();
    let Secret::Set(secret) = store.discord_secret() else { return None };
    (!client_id.is_empty()).then_some(Config { client_id, secret, redirect_uri: redirect_uri(store)? })
}

pub fn configured(store: &Store) -> bool {
    config(store).is_some()
}

/// The login policy in force: nothing needs a login while Discord is not set
/// up, or nobody could get in.
pub fn policy(store: &Store) -> LoginRequired {
    if configured(store) {
        store.get().login_required
    } else {
        LoginRequired::None
    }
}

/// Middleware for calls that need a login when the policy is `at` or stricter.
pub async fn gate(
    State((state, at)): State<(Arc<AppState>, LoginRequired)>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    let policy = policy(&state.store);
    let needed = policy == LoginRequired::All || (policy == LoginRequired::Compute && at == LoginRequired::Compute);
    if needed && login_name(&state, &headers).is_none() {
        return ApiError::login_required().into_response();
    }
    next.run(req).await
}

fn current_login(state: &AppState, headers: &HeaderMap) -> Option<Login> {
    let s = state.session(cookie(headers, SESSION_COOKIE)?)?;
    let d = s.data();
    d.login.clone()
}

/// The display name of the logged-in caller.
pub fn login_name(state: &AppState, headers: &HeaderMap) -> Option<String> {
    current_login(state, headers).map(|l| l.name)
}

/// The Discord id of the logged-in caller.
pub fn login_id(state: &AppState, headers: &HeaderMap) -> Option<String> {
    current_login(state, headers).map(|l| l.user_id)
}

fn param(query: &str, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

/// A path on this site to go back to, or `/`. Browsers read `//host` and
/// `/\host` as another site, also when it only appears after `..` is resolved.
fn safe_return(path: Option<&str>) -> String {
    let base = Url::parse("http://site.invalid/").expect("constant URL");
    let checked = path.and_then(|p| {
        if p.len() > 500 || !p.starts_with('/') || p.contains('\\') || p.chars().any(char::is_control) {
            return None;
        }
        let mut u = base.join(p).ok()?;
        let page = u.path().to_string();
        if u.origin() != base.origin() || page.starts_with("//") {
            return None;
        }
        if page.starts_with("/auth/") || page.starts_with("/api/") {
            return None;
        }
        let kept: Vec<(String, String)> = u.query_pairs().into_owned().filter(|(k, _)| k != "login").collect();
        if kept.is_empty() {
            u.set_query(None);
        } else {
            u.query_pairs_mut().clear().extend_pairs(kept);
        }
        Some(match u.query() {
            Some(q) => format!("{page}?{q}"),
            None => page,
        })
    });
    checked.unwrap_or_else(|| "/".into())
}

/// Send the browser on, with `?login=<problem>` if there was one.
fn go(to: &str, problem: Option<&str>, mut headers: HeaderMap) -> Response {
    let to = match problem {
        Some(p) => format!("{to}{}login={p}", if to.contains('?') { '&' } else { '?' }),
        None => to.to_string(),
    };
    let to = HeaderValue::from_str(&to).unwrap_or(HeaderValue::from_static("/"));
    headers.insert(header::LOCATION, to);
    (StatusCode::SEE_OTHER, headers).into_response()
}

fn challenge(verifier: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()))
}

pub async fn login(State(state): State<Arc<AppState>>, headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let return_to = safe_return(param(&q.unwrap_or_default(), "return").as_deref());
    let Some(config) = config(&state.store) else {
        return go(&return_to, Some("failed"), HeaderMap::new());
    };
    let (session, set) = match ensure_session(&state, &headers) {
        Ok(s) => s,
        Err(_) => return go(&return_to, Some("failed"), HeaderMap::new()),
    };
    let (token, verifier) = (random_token(), random_token());
    let Ok(mut to) = Url::parse(&state.discord.endpoints.authorize) else {
        return go(&return_to, Some("failed"), set);
    };
    to.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &config.client_id)
        .append_pair("scope", "identify")
        .append_pair("redirect_uri", &config.redirect_uri)
        .append_pair("state", &token)
        .append_pair("code_challenge", &challenge(&verifier))
        .append_pair("code_challenge_method", "S256")
        .append_pair("prompt", "none");
    session.data().pending_login = Some(PendingLogin { state: token, verifier, return_to, started: Instant::now() });
    go(to.as_str(), None, set)
}

pub async fn callback(
    State(state): State<Arc<AppState>>,
    ext: Extensions,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let q = q.unwrap_or_default();
    let sent = param(&q, "state").unwrap_or_default();
    let token = cookie(&headers, SESSION_COOKIE).unwrap_or_default();
    // Taken out before anything else happens, so a state works once.
    let pending = state.session(token).and_then(|s| {
        let mut d = s.data();
        let known = d.pending_login.as_ref().is_some_and(|p| bool::from(p.state.as_bytes().ct_eq(sent.as_bytes())));
        if known {
            d.pending_login.take()
        } else {
            None
        }
    });
    let Some(pending) = pending else { return go("/", Some("failed"), HeaderMap::new()) };
    let failed = || go(&pending.return_to, Some("failed"), HeaderMap::new());
    // Without a code the visitor pressed Cancel, or Discord refused.
    let (Some(code), true) = (param(&q, "code"), pending.started.elapsed() < PENDING_FOR) else { return failed() };
    let ip = client_ip(&ext, &headers);
    if !lock(&state.discord.throttle).admit(ip) {
        return failed();
    }
    let identity = match identify(&state, &code, &pending.verifier).await {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!("Discord login failed: {e:#}");
            return failed();
        }
    };
    lock(&state.discord.throttle).forgive(ip);
    match admit(&state, token, &identity) {
        Ok(Some(new)) => {
            let set = HeaderMap::from_iter([(header::SET_COOKIE, session_cookie(&new, &headers))]);
            go(&pending.return_to, None, set)
        }
        Ok(None) => go(&pending.return_to, Some("blocked"), HeaderMap::new()),
        Err(e) => {
            tracing::error!("Discord login: {e:#}");
            failed()
        }
    }
}

/// Log the session in under a new cookie value, or `None` for a blocked user.
fn admit(state: &AppState, token: &str, who: &Identity) -> anyhow::Result<Option<String>> {
    if !state.store.record_login(&who.id, &who.name)? {
        return Ok(None);
    }
    // Before the rotation, or the old cookie could bring the old login back.
    state.store.forget_login(token)?;
    let (new, session) = state.sessions.rotate(token).context("the session ended during the login")?;
    let s = state.store.get();
    let login = Login {
        user_id: who.id.clone(),
        name: who.name.clone(),
        until: Instant::now() + Duration::from_secs(s.login_max_hours * 3600),
        idle: Duration::from_secs(s.login_idle_hours * 3600),
    };
    state.store.keep_login(&new, &login)?;
    session.data().login = Some(login);
    // An admin may have blocked them since the first check.
    if state.store.is_blocked(&who.id)? {
        state.store.forget_logins(&who.id)?;
        state.sessions.end_logins(&who.id);
    }
    Ok(Some(new))
}

struct Identity {
    id: String,
    name: String,
}

/// Swap the code for a token, read the identity and forget the token. Errors
/// carry no reply text, since it could hold the token.
async fn identify(state: &AppState, code: &str, verifier: &str) -> anyhow::Result<Identity> {
    #[derive(Deserialize)]
    struct Token {
        access_token: String,
    }
    #[derive(Deserialize)]
    struct Me {
        id: String,
        username: String,
        global_name: Option<String>,
    }
    let d = &state.discord;
    let config = config(&state.store).context("not set up")?;
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", &config.redirect_uri),
        ("client_id", &config.client_id),
        ("client_secret", &config.secret),
        ("code_verifier", verifier),
    ];
    let reply = d.http.post(&d.endpoints.token).form(&form).send().await;
    let token: Token = parse(reply, "token").await?;
    let reply = d.http.get(&d.endpoints.me).bearer_auth(&token.access_token).send().await;
    let me: Me = parse(reply, "identity").await?;
    if me.id.is_empty() || me.id.len() > 20 || !me.id.bytes().all(|b| b.is_ascii_digit()) {
        bail!("identity reply has no usable id");
    }
    let clean = |n: String| n.chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect::<String>();
    let name = me.global_name.map(clean).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| clean(me.username));
    Ok(Identity { id: me.id, name })
}

async fn parse<T: serde::de::DeserializeOwned>(
    reply: reqwest::Result<reqwest::Response>,
    what: &str,
) -> anyhow::Result<T> {
    let reply = reply.map_err(reqwest::Error::without_url).with_context(|| format!("{what} request"))?;
    let status = reply.status();
    let body = read_capped(reply, MAX_REPLY_BYTES).await.with_context(|| format!("{what} reply"))?;
    if !status.is_success() {
        // The standard error code is safe to log and says what to fix.
        let code = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["error"].as_str().map(str::to_string));
        let code = code.filter(|c| c.len() <= 40 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        bail!("{what} request refused: {status} {}", code.unwrap_or_default());
    }
    serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("{what} reply was not understood"))
}

/// A whole reply body, or an error once it passes `max` bytes.
pub(crate) async fn read_capped(mut reply: reqwest::Response, max: usize) -> anyhow::Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(reqwest::Error::without_url)? {
        if body.len() + chunk.len() > max {
            bail!("larger than {max} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    if let Some(token) = cookie(&headers, SESSION_COOKIE) {
        // First, so that it cannot come back, and the page hears about a failure.
        state.store.forget_login(token).map_err(internal)?;
        if let Some(s) = state.sessions.get(token) {
            let mut d = s.data();
            d.login = None;
            d.pending_login = None;
        }
    }
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_paths_stay_on_this_site() {
        for (given, want) in [
            ("/", "/"),
            ("/?p=1&login=failed", "/?p=1"),
            ("/?login=blocked", "/"),
            ("/plan/x?a=b%20c", "/plan/x?a=b+c"),
            ("/a/../b", "/b"),
            ("//evil.example", "/"),
            ("/\\evil.example", "/"),
            ("/.//evil.example", "/"),
            ("/a/..//evil.example", "/"),
            ("/\t/evil.example", "/"),
            ("https://evil.example/", "/"),
            ("javascript:alert(1)", "/"),
            ("evil", "/"),
            ("/auth/discord/login", "/"),
            ("/api/health", "/"),
            ("", "/"),
        ] {
            assert_eq!(safe_return(Some(given)), want, "{given}");
        }
        assert_eq!(safe_return(None), "/");
        assert_eq!(safe_return(Some(&format!("/{}", "a".repeat(600)))), "/");
    }

    #[test]
    fn challenge_matches_the_rfc_example() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(challenge(verifier), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }
}
