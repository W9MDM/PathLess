//! Operator login and the settings page.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString};
use argon2::Argon2;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, Extensions, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use subtle::ConstantTimeEq as _;

use crate::discord;
use crate::routes::{cookie, is_https, ApiError, ApiJson, ApiResult};
use crate::settings::{Secret, Settings, FIELDS};
use crate::state::AppState;
use crate::{ducting, nodes, towers};
use crate::{lock, random_token};

const ADMIN_COOKIE: &str = "pathless_admin";
const CSRF_HEADER: &str = "x-csrf-token";
const ADMIN_IDLE: Duration = Duration::from_secs(2 * 3600);
const THROTTLE_WINDOW: Duration = Duration::from_secs(15 * 60);
const TRIES_PER_ADDRESS: u32 = 5;
/// Holds even if the client address is forged through a second proxy.
const TRIES_TOTAL: u32 = 60;
pub const MIN_PASSWORD_CHARS: usize = 12;

struct AdminSession {
    csrf: String,
    /// Changing the password ends sessions opened with the old one.
    hash: String,
    last_active: Instant,
}

/// Counts tries per address (or other key) and overall in a fixed window.
pub(crate) struct Throttle<K = IpAddr> {
    per_key: u32,
    overall: u32,
    window: Option<Instant>,
    total: u32,
    by_key: HashMap<K, u32>,
}

pub struct AdminAuth {
    sessions: Mutex<HashMap<String, AdminSession>>,
    throttle: Mutex<Throttle>,
}

impl Default for AdminAuth {
    fn default() -> Self {
        let throttle = Mutex::new(Throttle::new(TRIES_PER_ADDRESS, TRIES_TOTAL));
        AdminAuth { sessions: Mutex::default(), throttle }
    }
}

impl<K: Eq + Hash> Throttle<K> {
    pub fn new(per_key: u32, overall: u32) -> Self {
        Throttle { per_key, overall, window: None, total: 0, by_key: HashMap::new() }
    }

    /// Called before the try is checked, so parallel guesses count too.
    pub fn admit(&mut self, key: K) -> bool {
        if self.window.is_none_or(|w| w.elapsed() >= THROTTLE_WINDOW) {
            *self = Throttle { window: Some(Instant::now()), ..Throttle::new(self.per_key, self.overall) };
        }
        let tries = self.by_key.get(&key).copied().unwrap_or(0);
        if tries >= self.per_key || self.total >= self.overall {
            return false;
        }
        self.by_key.insert(key, tries + 1);
        self.total += 1;
        true
    }

    pub fn forgive(&mut self, key: K) {
        let tries = self.by_key.remove(&key).unwrap_or(0);
        self.total = self.total.saturating_sub(tries);
    }
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        anyhow::bail!("The password needs at least {MIN_PASSWORD_CHARS} characters");
    }
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| anyhow::anyhow!("random source: {e}"))?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| anyhow::anyhow!("salt: {e}"))?;
    let hash = Argon2::default().hash_password(password.as_bytes(), &salt);
    Ok(hash.map_err(|e| anyhow::anyhow!("hashing: {e}"))?.to_string())
}

fn verify(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

/// The visitor's address. Forwarding headers count only from a proxy on this machine.
pub(crate) fn client_ip(ext: &Extensions, headers: &HeaderMap) -> IpAddr {
    let peer = ext.get::<ConnectInfo<SocketAddr>>().map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |c| c.0.ip());
    if !peer.is_loopback() {
        return peer;
    }
    let first = |name: &str| headers.get(name)?.to_str().ok()?.split(',').next()?.trim().parse().ok();
    first("cf-connecting-ip").or_else(|| first("x-forwarded-for")).unwrap_or(peer)
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ApiError {
    tracing::error!("admin: {e:#}");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "The server could not do that. See its log")
}

/// The CSRF token of a valid admin session, if the request has one.
fn admin_csrf(state: &AppState, headers: &HeaderMap) -> ApiResult<Option<String>> {
    let hash = state.store.password_hash().map_err(internal)?;
    let mut all = lock(&state.admin.sessions);
    all.retain(|_, s| Some(&s.hash) == hash.as_ref() && s.last_active.elapsed() < ADMIN_IDLE);
    let session = cookie(headers, ADMIN_COOKIE).and_then(|t| all.get_mut(t));
    Ok(session.map(|s| {
        s.last_active = Instant::now();
        s.csrf.clone()
    }))
}

/// Every admin action: a valid session and its CSRF token in a header.
pub fn require_admin(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    let Some(csrf) = admin_csrf(state, headers)? else {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "Admin login required"));
    };
    let sent = headers.get(CSRF_HEADER).map(HeaderValue::as_bytes).unwrap_or_default();
    if bool::from(sent.ct_eq(csrf.as_bytes())) {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::FORBIDDEN, "Missing or wrong CSRF token"))
    }
}

fn admin_cookie(value: &str, headers: &HeaderMap, max_age: Option<u32>) -> HeaderValue {
    let secure = if is_https(headers) { "; Secure" } else { "" };
    let age = max_age.map(|a| format!("; Max-Age={a}")).unwrap_or_default();
    HeaderValue::from_str(&format!("{ADMIN_COOKIE}={value}; Path=/api; HttpOnly; SameSite=Strict{secure}{age}"))
        .expect("cookie is ASCII")
}

#[derive(Deserialize)]
pub struct Login {
    password: String,
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    ext: Extensions,
    headers: HeaderMap,
    ApiJson(body): ApiJson<Login>,
) -> ApiResult<Response> {
    let Some(hash) = state.store.password_hash().map_err(internal)? else {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Admin is disabled until a password is set on the server"));
    };
    let ip = client_ip(&ext, &headers);
    if !lock(&state.admin.throttle).admit(ip) {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Try again in 15 minutes"));
    }
    let checked = hash.clone();
    let ok = tokio::task::spawn_blocking(move || verify(&body.password, &checked)).await.map_err(internal)?;
    if !ok {
        tracing::warn!("admin login failed");
        state.store.audit("login", "failed").map_err(internal)?;
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "Wrong password"));
    }
    lock(&state.admin.throttle).forgive(ip);
    state.store.audit("login", "ok").map_err(internal)?;
    let (token, csrf) = (random_token(), random_token());
    lock(&state.admin.sessions)
        .insert(token.clone(), AdminSession { csrf: csrf.clone(), hash, last_active: Instant::now() });
    Ok(([(header::SET_COOKIE, admin_cookie(&token, &headers, None))], Json(json!({ "csrf": csrf }))).into_response())
}

pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Response> {
    require_admin(&state, &headers)?;
    if let Some(t) = cookie(&headers, ADMIN_COOKIE) {
        lock(&state.admin.sessions).remove(t);
    }
    Ok(([(header::SET_COOKIE, admin_cookie("", &headers, Some(0)))], Json(json!({}))).into_response())
}

/// What the page needs to choose a view. The token is safe to return here:
/// another site can send this request but cannot read the answer.
pub async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let enabled = state.store.password_hash().map_err(internal)?.is_some();
    Ok(Json(json!({ "enabled": enabled, "csrf": admin_csrf(&state, &headers)? })))
}

pub async fn overview(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_admin(&state, &headers)?;
    Ok(Json(json!({
        "settings": &*state.store.get(),
        "fields": FIELDS,
        "discord": discord_view(&state),
        "nodeFeeds": nodes::admin_view(&state).map_err(internal)?,
        "towers": towers::admin_view(&state).map_err(internal)?,
        "ducting": ducting::admin_view(&state),
        "audit": state.store.recent_audit(50).map_err(internal)?,
        "savedPlans": state.store.plan_totals().map_err(internal)?,
        "visitors": state.store.visit_days(14).map_err(internal)?,
        "sessions": state.sessions.len(),
        "memoryBytes": state.memory.used(),
        "version": env!("CARGO_PKG_VERSION"),
    })))
}

/// How far the Discord setup is. The secret itself never leaves the server.
fn discord_view(state: &AppState) -> Value {
    json!({
        "configured": discord::configured(&state.store),
        "redirectUri": discord::redirect_uri(&state.store),
        "secret": match state.store.discord_secret() {
            Secret::Missing => "missing",
            Secret::Unreadable => "unreadable",
            Secret::Set(_) => "set",
        },
    })
}

#[derive(Deserialize)]
pub struct DiscordSecret {
    /// `null` removes it.
    secret: Option<String>,
}

pub async fn set_discord_secret(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<DiscordSecret>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &headers)?;
    let secret = body.secret.as_deref().map(str::trim);
    if secret.is_some_and(|s| s.is_empty() || s.len() > 200 || !s.bytes().all(|b| b.is_ascii_graphic())) {
        return Err(ApiError::bad("That is not a Discord client secret"));
    }
    state.store.set_discord_secret(secret).map_err(internal)?;
    Ok(Json(discord_view(&state)))
}

#[derive(Deserialize)]
pub struct FindUsers {
    #[serde(default)]
    search: String,
}

pub async fn users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<FindUsers>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &headers)?;
    let (users, total) = state.store.users(body.search.trim(), 200).map_err(internal)?;
    Ok(Json(json!({ "users": users, "total": total })))
}

#[derive(Deserialize)]
pub struct BlockUser {
    id: String,
    blocked: bool,
}

pub async fn block_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<BlockUser>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &headers)?;
    if !state.store.set_blocked(&body.id, body.blocked).map_err(internal)? {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Unknown user"));
    }
    if body.blocked {
        state.sessions.end_logins(&body.id);
    }
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub struct SaveSettings {
    settings: Settings,
}

pub async fn save_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<SaveSettings>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &headers)?;
    body.settings.validate().map_err(ApiError::bad)?;
    state.store.save(body.settings).map_err(internal)?;
    state.nodes.settings_changed();
    state.towers.settings_changed();
    state.ducting.settings_changed();
    Ok(Json(json!({ "settings": &*state.store.get() })))
}

pub async fn page() -> Response {
    let csp = "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; \
               form-action 'none'; base-uri 'none'; frame-ancestors 'none'";
    let headers = [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CONTENT_SECURITY_POLICY, csp)];
    (headers, include_str!("assets/admin.html")).into_response()
}

pub async fn script() -> Response {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("assets/admin.js")).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hashing() {
        assert!(hash_password("short").is_err());
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify("correct horse battery", &h));
        assert!(!verify("wrong horse battery", &h));
        assert!(!verify("anything", "not a hash"));
    }

    #[test]
    fn throttle_limits_one_address_and_the_total() {
        let mut t = Throttle::new(TRIES_PER_ADDRESS, TRIES_TOTAL);
        let ip = |n: u8| IpAddr::V4(Ipv4Addr::new(192, 0, 2, n));
        for _ in 0..TRIES_PER_ADDRESS {
            assert!(t.admit(ip(1)));
        }
        assert!(!t.admit(ip(1)));
        assert!(t.admit(ip(2)));
        t.forgive(ip(1));
        assert!(t.admit(ip(1)));
        let admitted = (0..200u8).filter(|n| t.admit(ip(*n))).count() as u32;
        assert_eq!(admitted + 2, TRIES_TOTAL);
    }

    #[test]
    fn forwarded_address_only_counts_from_a_local_proxy() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", "203.0.113.9".parse().unwrap());
        let from = |peer: &str| {
            let mut e = Extensions::new();
            e.insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
            client_ip(&e, &headers).to_string()
        };
        assert_eq!(from("127.0.0.1:5000"), "203.0.113.9");
        assert_eq!(from("198.51.100.7:5000"), "198.51.100.7");
    }
}
