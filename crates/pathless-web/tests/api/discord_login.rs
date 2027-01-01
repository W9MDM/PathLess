//! Discord login against a stand-in for Discord on this machine.

use std::collections::HashMap;
use std::sync::Mutex;

use axum::extract::State;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Form, Json};
use pathless_web::settings::LoginRequired;

use super::*;

const SECRET: &str = "fake-client-secret-value";
const ACCESS_TOKEN: &str = "fake-access-token-value";
const BASE: &str = "https://plan.example.org";

#[derive(Default)]
struct Fake {
    user: Mutex<(String, String)>,
    /// Codes not yet swapped, with the PKCE challenge each was issued for.
    codes: Mutex<HashMap<String, String>>,
    token_calls: AtomicU32,
}

async fn token(State(f): State<Arc<Fake>>, Form(form): Form<HashMap<String, String>>) -> Response {
    f.token_calls.fetch_add(1, Ordering::Relaxed);
    let challenge = f.codes.lock().unwrap().remove(&form["code"]);
    let digest = ring::digest::digest(&ring::digest::SHA256, form["code_verifier"].as_bytes());
    let sent = base64::Engine::encode(&base64::prelude::BASE64_URL_SAFE_NO_PAD, digest);
    let ok = challenge == Some(sent)
        && form["client_secret"] == SECRET
        && form["client_id"] == "12345"
        && form["grant_type"] == "authorization_code"
        && form["redirect_uri"] == format!("{BASE}/auth/discord/callback");
    if !ok {
        let body = json!({"error": "invalid_grant", "error_description": "raw Discord text"});
        return (StatusCode::BAD_REQUEST, Json(body)).into_response();
    }
    Json(json!({"access_token": ACCESS_TOKEN, "token_type": "Bearer", "scope": "identify"})).into_response()
}

async fn me(State(f): State<Arc<Fake>>, headers: HeaderMap) -> Response {
    if headers[header::AUTHORIZATION] != format!("Bearer {ACCESS_TOKEN}") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (id, name) = f.user.lock().unwrap().clone();
    Json(json!({"id": id, "username": "handle", "global_name": name, "email": "never@example.org"})).into_response()
}

pub(super) struct Site {
    pub(super) s: Server,
    fake: Arc<Fake>,
}

impl Site {
    pub(super) async fn new() -> Site {
        Self::with_feed(None).await
    }

    pub(super) async fn with_feed(feed: Option<String>) -> Site {
        let fake = Arc::new(Fake::default());
        *fake.user.lock().unwrap() = ("111".into(), "Ann".into());
        let app = Router::new().route("/token", post(token)).route("/me", get(me)).with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let s = Server::with_upstreams(
            Endpoints { authorize: format!("{at}/authorize"), token: format!("{at}/token"), me: format!("{at}/me") },
            feed,
        );
        let settings =
            Settings { public_base_url: BASE.into(), discord_client_id: "12345".into(), ..Settings::default() };
        s.state.store.save(settings).unwrap();
        s.state.store.set_discord_secret(Some(SECRET)).unwrap();
        Site { s, fake }
    }

    /// Start a login; the state Discord was given, and the visitor's cookie.
    async fn start(&self, cookie: &str, return_to: &str) -> (String, String) {
        let r = self.s.get(&format!("/auth/discord/login?return={return_to}"), cookie).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        let to = url::Url::parse(location(&r)).unwrap();
        let q: HashMap<String, String> = to.query_pairs().into_owned().collect();
        assert_eq!((q["scope"].as_str(), q["response_type"].as_str()), ("identify", "code"));
        assert_eq!(q["redirect_uri"], format!("{BASE}/auth/discord/callback"));
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(!to.as_str().contains(SECRET));
        self.fake.codes.lock().unwrap().insert(format!("code-{}", q["state"]), q["code_challenge"].clone());
        let cookie = if r.headers.contains_key(header::SET_COOKIE) { r.cookie() } else { cookie.to_string() };
        (q["state"].clone(), cookie)
    }

    async fn come_back(&self, state: &str, cookie: &str) -> Reply {
        self.s.get(&format!("/auth/discord/callback?code=code-{state}&state={state}"), cookie).await
    }

    pub(super) async fn log_in(&self, cookie: &str) -> String {
        let (state, cookie) = self.start(cookie, "/").await;
        let r = self.come_back(&state, &cookie).await;
        assert_eq!(location(&r), "/");
        r.cookie()
    }

    /// Log in from a new browser as someone else.
    pub(super) async fn log_in_as(&self, id: &str, name: &str) -> String {
        *self.fake.user.lock().unwrap() = (id.into(), name.into());
        self.log_in("").await
    }

    async fn auth(&self, cookie: &str) -> Value {
        self.s.post("web_config", cookie, json!({})).await.body["auth"].clone()
    }
}

fn location(r: &Reply) -> &str {
    r.headers[header::LOCATION].to_str().unwrap()
}

pub(super) fn needs_login(r: &Reply) -> bool {
    r.status == StatusCode::UNAUTHORIZED && r.body["loginRequired"] == true && !r.error().is_empty()
}

#[tokio::test]
async fn login_rotates_the_session_and_keeps_its_terrain() {
    let site = Site::new().await;
    let s = &site.s;
    fill_cache(&s.dir);
    let first = site.log_in("").await;
    assert_eq!(site.auth(&first).await, json!({"discord": true, "loginRequired": "compute", "user": {"name": "Ann"}}));
    let fetch = s.post("fetch_data", &first, args()).await;
    assert_eq!(s.finish(&fetch, &first).await["state"], "done");

    let (state, _) = site.start(&first, "/?view=1").await;
    let r = site.come_back(&state, &first).await;
    assert_eq!(location(&r), "/?view=1");
    let set = r.headers[header::SET_COOKIE].to_str().unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax"), "{set}");
    let second = r.cookie();
    assert_ne!(first, second);
    assert!(s.post("data_status", &second, json!({})).await.body.is_object());
    assert!(s.post("data_status", &first, json!({})).await.body.is_null());
    assert!(site.auth(&first).await["user"].is_null());

    assert_eq!(s.post("logout", &second, json!({})).await.status, StatusCode::OK);
    assert!(site.auth(&second).await["user"].is_null());
    assert!(needs_login(&s.post("run_coverage", &second, args()).await));

    let (users, _) = s.state.store.users("", 10).unwrap();
    assert_eq!((users[0].id.as_str(), users[0].name.as_str()), ("111", "Ann"));
}

#[tokio::test]
async fn state_is_bound_to_the_browser_and_works_once() {
    let site = Site::new().await;
    let (state, cookie) = site.start("", "/").await;
    let stranger = site.s.new_session().await;
    for (state, cookie) in [("wrong", cookie.as_str()), ("", &cookie), (&state, ""), (&state, &stranger)] {
        let r = site.come_back(state, cookie).await;
        assert_eq!((r.status, location(&r)), (StatusCode::SEE_OTHER, "/?login=failed"));
    }
    assert_eq!(site.fake.token_calls.load(Ordering::Relaxed), 0);

    let r = site.come_back(&state, &cookie).await;
    assert_eq!(location(&r), "/");
    let cookie = r.cookie();
    let replay = site.come_back(&state, &cookie).await;
    assert_eq!(location(&replay), "/?login=failed");
    assert_eq!(site.fake.token_calls.load(Ordering::Relaxed), 1);
    assert_eq!(site.auth(&cookie).await["user"]["name"], "Ann");
}

#[tokio::test]
async fn failures_never_show_discord_text_and_returns_stay_here() {
    let site = Site::new().await;
    // Cancelled at Discord.
    let (state, cookie) = site.start("", "/?a=1").await;
    let path = format!("/auth/discord/callback?error=access_denied&error_description=raw+text&state={state}");
    assert_eq!(location(&site.s.get(&path, &cookie).await), "/?a=1&login=failed");
    // A code Discord refuses.
    let (state, cookie) = site.start(&cookie, "/").await;
    site.fake.codes.lock().unwrap().clear();
    let r = site.come_back(&state, &cookie).await;
    assert_eq!((location(&r), &r.body), ("/?login=failed", &Value::Null));
    // Somewhere else to return to.
    for evil in
        ["https://evil.example/", "//evil.example", "/%5Cevil.example", "/.//evil.example", "%2F%2Fevil.example"]
    {
        let (state, cookie) = site.start("", evil).await;
        assert_eq!(location(&site.come_back(&state, &cookie).await), "/", "{evil}");
    }
}

#[tokio::test]
async fn host_header_does_not_change_the_redirect_uri() {
    let site = Site::new().await;
    let req = Request::get("/auth/discord/login")
        .header(header::HOST, "evil.example")
        .header("x-forwarded-host", "evil.example")
        .body(Body::empty());
    let r = site.s.send(req.unwrap()).await;
    assert!(location(&r).contains("plan.example.org") && !location(&r).contains("evil"));
}

#[tokio::test]
async fn blocking_ends_logins_at_once() {
    let site = Site::new().await;
    let me = site.log_in("").await;
    let (cookie, csrf) = site.s.login().await;
    let token = [("x-csrf-token", csrf.as_str())];
    let block = json!({"id": "111", "blocked": true});
    assert_eq!(site.s.post("admin/block_user", "", block.clone()).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(site.s.post("admin/block_user", &cookie, block.clone()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(site.s.post_with("admin/block_user", &cookie, &token, block).await.status, StatusCode::OK);
    assert!(site.auth(&me).await["user"].is_null());
    assert!(needs_login(&site.s.post("fetch_data", &me, args()).await));

    let (state, me) = site.start(&me, "/").await;
    let r = site.come_back(&state, &me).await;
    assert_eq!(location(&r), "/?login=blocked");
    assert!(site.auth(&me).await["user"].is_null());

    let list = site.s.post_with("admin/users", &cookie, &token, json!({"search": "an"})).await.body;
    assert_eq!((&list["total"], &list["users"][0]["blocked"]), (&json!(1), &json!(true)));
    let unblock = json!({"id": "111", "blocked": false});
    assert_eq!(site.s.post_with("admin/block_user", &cookie, &token, unblock).await.status, StatusCode::OK);
    site.log_in(&me).await;
}

#[tokio::test]
async fn one_job_per_user_across_browsers() {
    let site = Site::new().await;
    fill_cache(&site.s.dir);
    let (a, b) = (site.log_in("").await, site.log_in("").await);
    *site.fake.user.lock().unwrap() = ("222".into(), "Bob".into());
    let bob = site.log_in("").await;
    let hold = site.s.state.cache_gate.write().await;
    let first = site.s.post("fetch_data", &a, args()).await;
    assert_eq!(site.s.post("fetch_data", &b, args()).await.status, StatusCode::CONFLICT);
    // Logging out does not free the user's slot.
    site.s.post("logout", &a, json!({})).await;
    assert_eq!(site.s.post("fetch_data", &b, args()).await.status, StatusCode::CONFLICT);
    let other = site.s.post("fetch_data", &bob, args()).await;
    drop(hold);
    assert_eq!(site.s.finish(&first, &a).await["state"], "done");
    assert_eq!(site.s.finish(&other, &bob).await["state"], "done");
    let again = site.s.post("fetch_data", &b, args()).await;
    assert_eq!(site.s.finish(&again, &b).await["state"], "done");
}

#[tokio::test]
async fn policy_decides_what_needs_a_login() {
    let site = Site::new().await;
    let s = &site.s;
    let compute = [
        "fetch_data",
        "run_coverage",
        "analyze_link",
        "import_antenna",
        "plan_reach",
        "plan_mesh",
        "network_coverage",
        "find_spots",
    ];
    let open = ["plan_data", "node_catalog", "antenna_catalog", "data_status"];
    let gated = async |commands: &[&str]| {
        let mut n = 0;
        for c in commands {
            n += usize::from(needs_login(&s.post(c, "", args()).await));
        }
        n
    };
    assert_eq!((gated(&compute).await, gated(&open).await), (8, 0));
    let set = |login_required| {
        let settings = Settings { login_required, ..(*s.state.store.get()).clone() };
        s.state.store.save(settings).unwrap();
    };
    set(LoginRequired::All);
    assert_eq!((gated(&compute).await, gated(&open).await), (8, 4));
    assert!(needs_login(&s.get("/api/jobs/x", "").await));
    assert_eq!(s.post("web_config", "", json!({})).await.status, StatusCode::OK);
    set(LoginRequired::None);
    assert_eq!((gated(&compute).await, gated(&open).await), (0, 0));

    // Without the secret nobody could log in, so the policy is off.
    set(LoginRequired::All);
    s.state.store.set_discord_secret(None).unwrap();
    assert_eq!((gated(&compute).await, gated(&open).await), (0, 0));
    assert_eq!(site.auth("").await, json!({"discord": false, "loginRequired": "none", "user": null}));
    assert_eq!(location(&s.get("/auth/discord/login?return=/x", "").await), "/x?login=failed");
}

#[tokio::test]
async fn the_secret_goes_in_and_never_comes_out() {
    let site = Site::new().await;
    site.s.state.store.set_discord_secret(None).unwrap();
    let (cookie, csrf) = site.s.login().await;
    let token = [("x-csrf-token", csrf.as_str())];
    let body = json!({"secret": SECRET});
    assert_eq!(site.s.post("admin/discord_secret", "", body.clone()).await.status, StatusCode::UNAUTHORIZED);
    let saved = site.s.post_with("admin/discord_secret", &cookie, &token, body).await;
    let overview = site.s.post_with("admin/overview", &cookie, &token, json!({})).await;
    assert_eq!(
        overview.body["discord"],
        json!({"configured": true, "secret": "set", "redirectUri": format!("{BASE}/auth/discord/callback")})
    );
    assert!(overview.body["audit"].to_string().contains("discord secret"));
    let config = site.s.post("web_config", "", json!({})).await;
    for r in [saved, overview, config] {
        assert_eq!(r.status, StatusCode::OK);
        assert!(!r.body.to_string().contains(SECRET));
    }
    for bad in [json!(""), json!("two words"), json!("x".repeat(300))] {
        let r = site.s.post_with("admin/discord_secret", &cookie, &token, json!({"secret": bad})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn logins_survive_a_restart_until_they_are_ended() {
    let mut site = Site::new().await;
    let ann = site.log_in("").await;
    let twice = site.log_in(&ann).await;
    let bob = site.log_in_as("222", "Bob").await;
    let eve = site.log_in_as("333", "Eve").await;
    assert_eq!(site.s.post("logout", &bob, json!({})).await.status, StatusCode::OK);

    site.s.restart();
    // A page sends several calls at once.
    let (a, b) = tokio::join!(site.auth(&twice), site.auth(&twice));
    assert_eq!((&a["user"]["name"], &b["user"]["name"]), (&json!("Ann"), &json!("Ann")));
    assert_eq!(site.s.state.sessions.len(), 1);
    assert!(!needs_login(&site.s.post("fetch_data", &twice, args()).await));
    // Cookies from before the second login, of someone who logged out, and made up.
    for cookie in [&ann, &bob, "pathless_session=x", &format!("pathless_session={}", "0".repeat(64))] {
        assert!(site.auth(cookie).await["user"].is_null(), "{cookie}");
    }

    // Logging out and blocking hold for a login that only came back from the database.
    site.s.restart();
    assert_eq!(site.s.post("logout", &twice, json!({})).await.status, StatusCode::OK);
    assert!(site.s.state.store.set_blocked("333", true).unwrap());
    assert!(site.auth(&twice).await["user"].is_null() && site.auth(&eve).await["user"].is_null());
    site.s.restart();
    assert!(site.auth(&twice).await["user"].is_null() && site.auth(&eve).await["user"].is_null());
}
