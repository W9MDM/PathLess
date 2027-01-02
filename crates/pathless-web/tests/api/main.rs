//! The HTTP API end to end, offline: terrain tiles are written into the cache
//! up front, so nothing is downloaded.

mod discord_login;
mod ducting;
mod node_layers;
mod planning;
mod reports;
mod saved_plans;
mod towers;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt as _;
use pathless_data::{cache, BBox, DataManager, DemResolution};
use pathless_web::discord::Endpoints;
use pathless_web::settings::{Region, Settings, Store};
use pathless_web::{admin, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt as _;

const PASSWORD: &str = "a long test password";

struct Server {
    state: Arc<AppState>,
    app: Router,
    dir: PathBuf,
    endpoints: Endpoints,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn cookie(&self) -> String {
        let c = self.headers[header::SET_COOKIE].to_str().unwrap();
        c.split(';').next().unwrap().to_string()
    }

    fn error(&self) -> &str {
        self.body["error"].as_str().unwrap()
    }
}

impl Server {
    fn new() -> Server {
        Self::with_upstreams(Endpoints::default(), None)
    }

    fn with_upstreams(endpoints: Endpoints, feed: Option<String>) -> Server {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pathless-web-api-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        std::fs::write(dir.join("ui/index.html"), "<title>PathLess</title>").unwrap();
        let state = Self::start(&dir, &endpoints, feed);
        Server { app: router(state.clone()), state, dir, endpoints }
    }

    fn start(dir: &Path, endpoints: &Endpoints, feed: Option<String>) -> Arc<AppState> {
        let (store, cache, ui) = (Store::open(&dir.join("pathless.db")).unwrap(), dir.join("cache"), dir.join("ui"));
        AppState::with_upstreams(store, cache, ui, endpoints.clone(), feed).unwrap()
    }

    /// Everything that is only in memory is lost.
    fn restart(&mut self) {
        self.state = Self::start(&self.dir, &self.endpoints, None);
        self.app = router(self.state.clone());
    }

    async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply { status, headers, body }
    }

    async fn post(&self, command: &str, cookie: &str, body: Value) -> Reply {
        self.post_with(command, cookie, &[], body).await
    }

    async fn post_with(&self, command: &str, cookie: &str, extra: &[(&str, &str)], body: Value) -> Reply {
        let mut req = Request::post(format!("/api/{command}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, cookie);
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        self.send(req.body(Body::from(body.to_string())).unwrap()).await
    }

    async fn get(&self, path: &str, cookie: &str) -> Reply {
        self.send(Request::get(path).header(header::COOKIE, cookie).body(Body::empty()).unwrap()).await
    }

    async fn new_session(&self) -> String {
        self.post("web_config", "", json!({})).await.cookie()
    }

    /// Poll a job until it ends.
    async fn finish(&self, accepted: &Reply, cookie: &str) -> Value {
        assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
        let path = format!("/api/jobs/{}", accepted.body["jobId"].as_str().unwrap());
        for _ in 0..600 {
            let r = self.get(&path, cookie).await;
            assert_eq!(r.status, StatusCode::OK);
            if ["done", "failed"].contains(&r.body["state"].as_str().unwrap()) {
                return r.body;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("job did not finish");
    }

    async fn login(&self) -> (String, String) {
        self.state.store.set_password_hash(&admin::hash_password(PASSWORD).unwrap()).unwrap();
        let r = self.post("admin/login", "", json!({"password": PASSWORD})).await;
        assert_eq!(r.status, StatusCode::OK);
        (r.cookie(), r.body["csrf"].as_str().unwrap().to_string())
    }
}

fn project() -> Value {
    let site = |id: &str, lat: f64, lon: f64| {
        json!({"id": id, "name": id, "lat": lat, "lon": lon, "antennaHeightM": 10, "antennaId": "omni-900-5dbi",
               "azimuthDeg": 0, "downtiltDeg": 0, "txPowerDbm": 22, "lineLossDb": 0.5, "otherLossDb": 0,
               "rxSensitivityDbm": -129})
    };
    json!({
        "name": "t", "area": [],
        "data": {"demResolution": "arcSec1", "useClutter": true},
        "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                "kFactor": 1.3333, "timePct": 50, "locationPct": 50, "situationPct": 90,
                "variability": "accidental", "model": "auto", "clutterHeights": {"41": 15}},
        "sites": [site("a", 41.60, -87.20), site("b", 41.62, -87.17)],
        "links": [{"id": "l", "name": "l", "siteA": "a", "siteB": "b", "frequencyMhz": 906.875,
                   "polarization": "vertical", "rainZone": "K", "customR001": null, "dn1": -200,
                   "targetAvailabilityPct": 99.9}],
        "coverage": {"siteId": "a", "frequencyMhz": 906.875, "polarization": "vertical", "rxHeightM": 1.5,
                     "rxGainDbi": 0, "rxLineLossDb": 0, "resolutionM": 100, "maxRadiusKm": 3,
                     "output": "rxDbm", "legend": [{"value": -120, "color": "#1a9850"}]}
    })
}

fn args() -> Value {
    json!({"project": project()})
}

/// Flat terrain at 200 m and forest around the test sites.
fn fill_cache(dir: &Path) {
    let dm = DataManager::new(Some(dir.join("cache"))).unwrap();
    let area = BBox::new(-87.35, 41.5, -87.05, 41.75);
    for t in dm.plan_elevation(&area, DemResolution::ArcSec1).tiles {
        let grid = DemResolution::ArcSec1.grid();
        let data = vec![200.0f32; (t.width * t.height) as usize];
        let h = cache::TileHeader::new("f32", &t.source, grid, t.tx, t.ty);
        cache::write_atomic(&t.path, &cache::encode_f32(h, &data).unwrap()).unwrap();
    }
    for t in dm.plan_landcover(&area).tiles {
        let data = vec![41u8; (t.width * t.height) as usize];
        let h = cache::TileHeader::new("u8", &t.source, dm.landcover_source().grid(), t.tx, t.ty);
        cache::write_atomic(&t.path, &cache::encode_u8(h, &data, 0).unwrap()).unwrap();
    }
}

#[tokio::test]
async fn whole_flow_and_session_isolation() {
    let s = Server::new();
    fill_cache(&s.dir);
    let (me, other) = (s.new_session().await, s.new_session().await);
    assert_ne!(me, other);

    let r = s.post("run_coverage", &me, args()).await;
    assert_eq!((r.status, r.error()), (StatusCode::BAD_REQUEST, "No terrain loaded. Fetch data first"));

    let plan = s.post("plan_data", &me, args()).await;
    assert_eq!(plan.body["elevation"]["toDownload"], 0, "{}", plan.body);

    let fetch = s.post("fetch_data", &me, args()).await;
    let job = s.finish(&fetch, &me).await;
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["result"]["elevation"]["minM"], 200.0);
    assert!(job["progress"]["stage"].is_string() && job["position"].is_null() && job["error"].is_null());
    assert_eq!(s.post("data_status", &me, json!({})).await.body, job["result"]);

    let link = s.post("analyze_link", &me, json!({"project": project(), "linkId": "l"})).await;
    assert_eq!(link.status, StatusCode::OK, "{}", link.body);
    assert_eq!(link.body["frequencyMhz"], 906.875);

    let run = s.post("run_coverage", &me, args()).await;
    let cov = s.finish(&run, &me).await;
    assert_eq!(cov["state"], "done", "{cov}");
    assert!(cov["result"]["imageDataUrl"].as_str().unwrap().starts_with("data:image/png;base64,"));

    let near = json!({"lat": 41.605, "lon": -87.20});
    assert_eq!(s.post("elevation_at", &me, near.clone()).await.body, 200.0);
    assert!(s.post("coverage_value_at", &me, near.clone()).await.body.is_f64());

    // Someone else sees none of it, with or without a session, or with a made-up id.
    let path = format!("/api/jobs/{}", run.body["jobId"].as_str().unwrap());
    for cookie in [other.as_str(), "", "pathless_session=chosen-by-me"] {
        assert_eq!(s.get(&path, cookie).await.status, StatusCode::NOT_FOUND);
        assert!(s.post("data_status", cookie, json!({})).await.body.is_null());
        assert!(s.post("elevation_at", cookie, near.clone()).await.body.is_null());
        assert!(s.post("coverage_value_at", cookie, near.clone()).await.body.is_null());
        assert_eq!(
            s.post("analyze_link", cookie, json!({"project": project(), "linkId": "l"})).await.status,
            StatusCode::BAD_REQUEST
        );
    }
    assert!(s.state.memory.used() > 0);
    s.state.sessions.expire(Duration::ZERO);
    assert_eq!(s.state.memory.used(), 0);
}

#[tokio::test]
async fn measured_heights_are_loaded_counted_and_can_be_switched_off() {
    let s = Server::new();
    fill_cache(&s.dir);
    let dm = DataManager::new(Some(s.dir.join("cache"))).unwrap();
    let area = BBox::new(-87.35, 41.5, -87.05, 41.75);
    let grid = DemResolution::ArcSec1.grid();
    for t in dm.plan_surface(&area, DemResolution::ArcSec1).tiles {
        let h = cache::TileHeader::new("f32", &t.source, grid, t.tx, t.ty);
        let data = vec![209.0f32; (t.width * t.height) as usize];
        cache::write_atomic(&t.path, &cache::encode_f32(h, &data).unwrap()).unwrap();
    }
    for t in dm.plan_buildings(&area, DemResolution::ArcSec1).tiles {
        let h = cache::TileHeader::new("u8", &t.source, grid, t.tx, t.ty);
        let data = vec![20u8; (t.width * t.height) as usize];
        cache::write_atomic(&t.path, &cache::encode_u8(h, &data, 0).unwrap()).unwrap();
    }
    let me = s.new_session().await;
    let load = async |use_surface: bool| {
        let mut p = project();
        p["data"]["useSurface"] = json!(use_surface);
        let plan = s.post("plan_data", &me, json!({"project": p})).await.body;
        let job = s.finish(&s.post("fetch_data", &me, json!({"project": p})).await, &me).await;
        assert_eq!(job["state"], "done", "{job}");
        (plan, job["result"].clone(), s.state.memory.used())
    };
    let (plan, without, small) = load(false).await;
    assert!(plan["surface"].is_null() && without["surface"].is_null());
    let (plan, with, large) = load(true).await;
    assert_eq!((&plan["surface"]["toDownload"], &plan["buildings"]["toDownload"]), (&json!(0), &json!(0)));
    assert_eq!(with["surface"], json!({"knownPct": 100.0, "tallestM": 9.0, "buildings": true}));
    assert!(with["warnings"].is_null());
    let cells = with["elevation"]["width"].as_u64().unwrap() * with["elevation"]["height"].as_u64().unwrap();
    assert_eq!(large - small, cells * 5);

    assert_eq!(s.post("web_config", "", json!({})).await.body["surface"], true);
    s.state.store.save(Settings { surface_enabled: false, ..Settings::default() }).unwrap();
    let (plan, off, _) = load(true).await;
    assert!(plan["surface"].is_null() && off["surface"].is_null() && off["warnings"].is_null());
    assert_eq!(s.post("web_config", "", json!({})).await.body["surface"], false);
}

#[tokio::test]
async fn band_lock_on_every_path() {
    let s = Server::new();
    let me = s.new_session().await;
    let mut p = project();
    p["links"][0]["frequencyMhz"] = json!(450.0);
    let r = s.post("analyze_link", &me, json!({"project": p, "linkId": "l"})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.error().contains("902 to 928 MHz"), "{}", r.error());

    let mut p = project();
    p["coverage"]["frequencyMhz"] = json!(2_400.0);
    let r = s.post("run_coverage", &me, json!({"project": p})).await;
    assert!(r.error().contains("902 to 928 MHz"), "{}", r.error());

    for (f, status) in [(901.9, 400), (902.0, 200), (928.0, 200), (928.1, 400)] {
        let r = s.post("antenna_pattern", &me, json!({"id": "omni-900-3dbi", "frequencyMhz": f})).await;
        assert_eq!(r.status.as_u16(), status, "{f}");
    }
    let c = s.post("web_config", &me, json!({})).await.body;
    assert_eq!((&c["freqMinMhz"], &c["freqMaxMhz"], &c["web"]), (&json!(902.0), &json!(928.0), &json!(true)));
}

#[tokio::test]
async fn region_is_reported_and_enforced() {
    let s = Server::new();
    let c = s.post("web_config", "", json!({})).await.body;
    assert_eq!(c["region"]["name"], "Indiana");
    assert_eq!(c["region"]["coreBbox"], json!([-88.098, 37.771, -84.784, 41.761]));
    assert!(c["region"]["bbox"][3].as_f64().unwrap() > 42.2);

    let mut p = project();
    p["sites"] = json!([p["sites"][0]]);
    p["sites"][0]["lat"] = json!(39.74);
    p["sites"][0]["lon"] = json!(-104.99);
    for command in ["plan_data", "fetch_data", "run_coverage"] {
        let r = s.post(command, "", json!({"project": p})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{command}");
        assert!(r.error().contains("Indiana"), "{}", r.error());
    }
    let region = Region { enabled: false, ..Region::default() };
    s.state.store.save(Settings { region, ..Settings::default() }).unwrap();
    assert_eq!(s.post("plan_data", "", json!({"project": p})).await.status, StatusCode::OK);
    assert!(s.post("web_config", "", json!({})).await.body["region"].is_null());
}

#[tokio::test]
async fn radius_is_cut_at_the_region_edge_with_a_warning() {
    let s = Server::new();
    let mut p = project();
    p["sites"][0]["lat"] = json!(42.1);
    p["coverage"]["maxRadiusKm"] = json!(25);
    let r = s.post("plan_data", "", json!({"project": p})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["warnings"][0].as_str().unwrap().contains("Indiana"));
    let edge = s.post("web_config", "", json!({})).await.body["region"]["bbox"][3].clone();
    assert_eq!(r.body["bbox"]["max_lat"], edge);
}

#[tokio::test]
async fn queue_positions_and_limits() {
    let s = Server::new();
    fill_cache(&s.dir);
    let settings = Settings { max_running_fetches: 1, max_queued_jobs: 1, ..Settings::default() };
    s.state.store.save(settings).unwrap();
    let hold = s.state.cache_gate.write().await;
    let (a, b, c) = (s.new_session().await, s.new_session().await, s.new_session().await);

    let first = s.post("fetch_data", &a, args()).await;
    let second = s.post("fetch_data", &b, args()).await;
    assert_eq!(s.post("fetch_data", &a, args()).await.status, StatusCode::CONFLICT);
    assert_eq!(s.post("fetch_data", &c, args()).await.status, StatusCode::TOO_MANY_REQUESTS);
    let poll = |r: &Reply| format!("/api/jobs/{}", r.body["jobId"].as_str().unwrap());
    assert_eq!(s.get(&poll(&first), &a).await.body["state"], "running");
    let waiting = s.get(&poll(&second), &b).await.body;
    assert_eq!((&waiting["state"], &waiting["position"]), (&json!("queued"), &json!(1)));

    drop(hold);
    assert_eq!(s.finish(&first, &a).await["state"], "done");
    assert_eq!(s.finish(&second, &b).await["state"], "done");
}

#[tokio::test]
async fn failed_job_reports_an_error_without_server_paths() {
    let s = Server::new();
    fill_cache(&s.dir);
    let dm = DataManager::new(Some(s.dir.join("cache"))).unwrap();
    let area = BBox::new(-87.25, 41.55, -87.1, 41.65);
    for t in dm.plan_elevation(&area, DemResolution::ArcSec1).tiles {
        std::fs::write(&t.path, b"junk").unwrap();
    }
    let me = s.new_session().await;
    let r = s.post("fetch_data", &me, args()).await;
    let job = s.finish(&r, &me).await;
    assert_eq!(job["state"], "failed");
    let e = job["error"].as_str().unwrap();
    assert!(e.contains("corrupt") && !e.contains(s.dir.to_str().unwrap()), "{e}");
    assert_eq!(s.state.memory.used(), 0);
}

#[tokio::test]
async fn antennas_are_private_and_capped() {
    let s = Server::new();
    s.state.store.save(Settings { max_antennas_per_session: 1, ..Settings::default() }).unwrap();
    let text = s.state.antennas.pattern(Some("yagi-900-6el"), 915.0).unwrap().to_msi_string();
    let r = s.post("import_antenna", "", json!({"fileName": "../mine.msi", "text": text})).await;
    assert_eq!((r.status, &r.body["id"]), (StatusCode::OK, &json!("user:mine")));
    let me = r.cookie();
    let pattern = json!({"id": "user:mine", "frequencyMhz": 915});
    assert_eq!(s.post("antenna_pattern", &me, pattern.clone()).await.status, StatusCode::OK);
    assert_eq!(s.post("antenna_pattern", "", pattern).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(s.post("import_antenna", &me, json!({"fileName": "b.msi", "text": text})).await.status, 400);
    assert_eq!(
        s.post("import_antenna", &me, json!({"fileName": "c.msi", "text": "x".repeat(300_000)})).await.status,
        413
    );

    let list = s.post("antenna_catalog", &me, json!({})).await.body;
    let ids: Vec<&str> = list.as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"user:mine") && ids.contains(&"omni-900-8dbi") && !ids.contains(&"omni-uhf-6dbi"));
}

#[tokio::test]
async fn admin_needs_a_password_a_session_and_a_csrf_token() {
    let s = Server::new();
    let r = s.post("admin/login", "", json!({"password": ""})).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(s.post("clear_cache", "", json!({})).await.status, StatusCode::UNAUTHORIZED);

    let (cookie, csrf) = s.login().await;
    assert_eq!(s.post("admin/login", "", json!({"password": "wrong"})).await.status, StatusCode::UNAUTHORIZED);
    for command in ["cache_info", "clear_cache", "admin/overview", "admin/logout"] {
        assert_eq!(s.post(command, "", json!({})).await.status, StatusCode::UNAUTHORIZED, "{command}");
        assert_eq!(s.post(command, &cookie, json!({})).await.status, StatusCode::FORBIDDEN, "{command}");
        let wrong = s.post_with(command, &cookie, &[("x-csrf-token", "nope")], json!({})).await;
        assert_eq!(wrong.status, StatusCode::FORBIDDEN, "{command}");
    }
    let token = [("x-csrf-token", csrf.as_str())];
    let info = s.post_with("cache_info", &cookie, &token, json!({})).await;
    assert_eq!(info.body, json!({"bytes": 0}));

    let mut settings = s.post_with("admin/overview", &cookie, &token, json!({})).await.body["settings"].clone();
    settings["maxRadiusKm"] = json!(7);
    let body = json!({"settings": settings});
    assert_eq!(s.post("admin/settings", &cookie, body.clone()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(s.post_with("admin/settings", &cookie, &token, body).await.status, StatusCode::OK);
    assert_eq!(s.post("web_config", "", json!({})).await.body["limits"]["maxRadiusKm"], 7.0);
    settings["maxRadiusKm"] = json!(-1);
    let r = s.post_with("admin/settings", &cookie, &token, json!({"settings": settings})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // A new password ends the old session.
    s.state.store.set_password_hash(&admin::hash_password("another long password").unwrap()).unwrap();
    assert_eq!(s.post_with("cache_info", &cookie, &token, json!({})).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_attempts_are_throttled() {
    let s = Server::new();
    s.login().await;
    for _ in 0..5 {
        assert_eq!(s.post("admin/login", "", json!({"password": "wrong"})).await.status, StatusCode::UNAUTHORIZED);
    }
    let r = s.post("admin/login", "", json!({"password": PASSWORD})).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn cookies_headers_errors_and_files() {
    let s = Server::new();
    let r = s.post_with("web_config", "", &[("x-forwarded-proto", "https")], json!({})).await;
    let c = r.headers[header::SET_COOKIE].to_str().unwrap();
    assert!(c.starts_with("pathless_session=") && c.ends_with("Path=/; HttpOnly; SameSite=Lax; Secure"), "{c}");
    assert!(!s.post("web_config", "", json!({})).await.headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Secure"));

    let r = s.get("/api/health", "").await;
    assert_eq!((&r.body["ok"], r.body["uptime"].is_u64()), (&json!(true), true));
    assert_eq!(r.body["version"], env!("CARGO_PKG_VERSION"));
    assert!(!r.headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));

    for (command, status) in [("save_project", 404), ("load_project", 404), ("nope", 404), ("health", 405)] {
        let r = s.post(command, "", json!({})).await;
        assert_eq!(r.status.as_u16(), status, "{command}");
        assert!(!r.error().is_empty());
    }
    let r = s.post("elevation_at", "", json!({"lat": "x"})).await;
    assert!(r.status.is_client_error() && r.error().starts_with("Invalid request"));
    let r = s.post("plan_data", "", json!({"project": "x".repeat(2_000_000)})).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!r.error().is_empty());
    let r = s.post("node_catalog", "", json!({})).await;
    assert!(r.body["nodes"].is_array());

    let r = s.get("/", "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("tile.openstreetmap.org"));
    assert_eq!(r.headers[header::REFERRER_POLICY], "strict-origin-when-cross-origin");
    let r = s.get("/admin", "").await;
    assert!(r.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("default-src 'none'"));
    assert_eq!(s.get("/missing.js", "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/..%2fcache", "").await.status, StatusCode::NOT_FOUND);
}
