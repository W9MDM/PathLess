//! HTTP API: one `POST /api/<command>` per desktop command, with the same
//! JSON arguments and results.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Path as UrlPath, Request, State};
use axum::http::{header, Extensions, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use pathless_data::BBox;
use pathless_engine::antennas::{AntennaLibrary, AntennaSummary};
use pathless_engine::dataset::{self, DataPlan, DataStatus, Dataset};
use pathless_engine::link::{self, LinkReport};
use pathless_engine::project::Project;
use pathless_engine::{coverage, Progress};
use pathless_rf::antenna::AntennaPattern;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::admin;
use crate::discord;
use crate::jobs::{self, Kind, Refused};
use crate::plan;
use crate::reports;
use crate::saved;
use crate::session::{Held, Session};
use crate::settings::LoginRequired;
use crate::state::AppState;
use crate::validate::{self, Area, FREQ_MAX_MHZ, FREQ_MIN_MHZ};
use crate::{ducting, nodes, towers};

pub(crate) const SESSION_COOKIE: &str = "pathless_session";
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_ANTENNA_BYTES: usize = 256 * 1024;
const MAX_FILE_NAME_CHARS: usize = 100;
pub(crate) const NODE_CATALOG: &str = include_str!("../data/mesh-nodes.json");

/// MapLibre runs its workers from blobs and fetches tiles itself, so the tile
/// hosts are needed for both images and connections.
const UI_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
    worker-src 'self' blob:; child-src blob:; \
    img-src 'self' data: blob: https://basemap.nationalmap.gov https://tile.openstreetmap.org https://www.mrlc.gov; \
    connect-src 'self' data: blob: https://basemap.nationalmap.gov https://tile.openstreetmap.org https://www.mrlc.gov; \
    object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'";

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    /// One more field of the answer, for the page to act on.
    extra: Option<(&'static str, Value)>,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiError { status, message: message.into(), extra: None }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        ApiError::new(StatusCode::BAD_REQUEST, message)
    }

    /// The flag lets the UI offer the login instead of only showing the text.
    pub fn login_required() -> Self {
        ApiError::new(StatusCode::UNAUTHORIZED, "Log in with Discord to do this").with("loginRequired", json!(true))
    }

    pub fn with(self, key: &'static str, value: Value) -> Self {
        ApiError { extra: Some((key, value)), ..self }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some((key, value)) = self.extra {
            body[key] = value;
        }
        (self.status, Json(body)).into_response()
    }
}

/// `Json` whose rejections use the API's error shape.
pub struct ApiJson<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(ApiJson(v)),
            Err(e @ JsonRejection::BytesRejection(_)) => Err(ApiError::new(e.status(), e.body_text())),
            Err(e) => Err(ApiError::new(e.status(), format!("Invalid request: {}", e.body_text()))),
        }
    }
}

pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

pub(crate) fn is_https(headers: &HeaderMap) -> bool {
    let proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).unwrap_or_default();
    proto.split(',').next().is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
}

fn session(state: &AppState, headers: &HeaderMap) -> Option<Arc<Session>> {
    state.session(cookie(headers, SESSION_COOKIE)?)
}

pub(crate) fn session_cookie(token: &str, headers: &HeaderMap) -> HeaderValue {
    let secure = if is_https(headers) { "; Secure" } else { "" };
    let value = format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax{secure}");
    HeaderValue::from_str(&value).expect("cookie is ASCII")
}

/// The caller's session, minting one (and its cookie) if needed.
pub(crate) fn ensure_session(state: &AppState, headers: &HeaderMap) -> ApiResult<(Arc<Session>, HeaderMap)> {
    let mut set = HeaderMap::new();
    if let Some(s) = session(state, headers) {
        return Ok((s, set));
    }
    let Some((token, s)) = state.sessions.create(state.store.get().max_sessions) else {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "The server is full right now. Try again later"));
    };
    set.insert(header::SET_COOKIE, session_cookie(&token, headers));
    Ok((s, set))
}

/// Run a short computation off the async threads, a bounded number at a time.
pub(crate) async fn short<T: Send + 'static>(state: &AppState, f: impl FnOnce() -> T + Send + 'static) -> ApiResult<T> {
    let _permit = tokio::time::timeout(Duration::from_secs(20), state.short_work.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "The server is busy. Try again shortly"))?;
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        tracing::error!("request work crashed: {e}");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "The calculation stopped unexpectedly")
    })
}

#[derive(Deserialize)]
struct ProjectArgs {
    project: Project,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkArgs {
    project: Project,
    link_id: String,
}

#[derive(Deserialize)]
struct PointArgs {
    lat: f64,
    lon: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatternArgs {
    id: String,
    frequency_mhz: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportArgs {
    file_name: String,
    text: String,
}

type Shared = State<Arc<AppState>>;

fn check_project(state: &AppState, p: &Project) -> ApiResult<Area> {
    let s = state.store.get();
    validate::project(p, &s).and_then(|()| validate::data_area(p, &s)).map_err(ApiError::bad)
}

/// `[west, south, east, north]`
fn edges(b: BBox) -> [f64; 4] {
    [b.min_lon, b.min_lat, b.max_lon, b.max_lat]
}

async fn web_config(State(state): Shared, ext: Extensions, headers: HeaderMap) -> ApiResult<Response> {
    // Every page sends this when it opens.
    if let Err(e) = state.store.count_visit(admin::client_ip(&ext, &headers)) {
        tracing::error!("counting visitors: {e}");
    }
    let (_, set) = ensure_session(&state, &headers)?;
    let s = state.store.get();
    let region = s.region.enabled.then(|| {
        json!({
            "name": s.region.name,
            "bbox": edges(s.region.outer()),
            "coreBbox": edges(s.region.core()),
            "bufferKm": s.region.buffer_km,
        })
    });
    let body = json!({
        "web": true,
        "version": env!("CARGO_PKG_VERSION"),
        "freqMinMhz": FREQ_MIN_MHZ,
        "freqMaxMhz": FREQ_MAX_MHZ,
        "region": region,
        "towers": s.towers_enabled,
        "ducting": s.ducting_enabled,
        "auth": {
            "discord": discord::configured(&state.store),
            "loginRequired": discord::policy(&state.store),
            "user": discord::login_name(&state, &headers).map(|name| json!({ "name": name })),
        },
        "surface": s.surface_enabled,
        "reports": reports::offered(&state),
        "limits": {
            "maxAreaKm2": s.max_area_km2,
            "maxRadiusKm": s.max_radius_km,
            "maxPlannerKm": s.max_planner_km,
            "minResolutionM": s.min_resolution_m,
            "maxCoverageCells": s.max_coverage_cells,
            "maxSites": s.max_sites,
            "maxLinks": s.max_links,
            "demResolutions": s.dem_resolutions,
            "maxPlansPerUser": s.max_plans_per_user,
            "maxPlanKb": s.max_plan_kb,
            "maxReportsPerUser": s.max_reports_per_user,
        },
    });
    Ok((set, Json(body)).into_response())
}

async fn node_catalog() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], NODE_CATALOG).into_response()
}

async fn plan_data(State(state): Shared, ApiJson(mut a): ApiJson<ProjectArgs>) -> ApiResult<Json<DataPlan>> {
    a.project.data.use_surface &= state.store.get().surface_enabled;
    let area = check_project(&state, &a.project)?;
    let dm = state.data();
    let mut plan = short(&state, move || dataset::plan_area(&dm, &a.project, area.bbox)).await?;
    if area.clipped {
        plan.warnings.push(validate::clip_warning(&state.store.get()));
    }
    Ok(Json(plan))
}

pub(crate) fn accepted(job: Result<Arc<jobs::Job>, Refused>, set: HeaderMap) -> ApiResult<Response> {
    match job {
        Ok(j) => Ok((StatusCode::ACCEPTED, set, Json(json!({ "jobId": j.id }))).into_response()),
        Err(Refused::AlreadyActive) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "You already have a job running, here or in another browser. Wait for it to finish",
        )),
        Err(Refused::QueueFull) => {
            Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "The queue is full. Try again in a few minutes"))
        }
    }
}

async fn fetch_data(State(state): Shared, headers: HeaderMap, ApiJson(a): ApiJson<ProjectArgs>) -> ApiResult<Response> {
    let area = check_project(&state, &a.project)?;
    let (session, set) = ensure_session(&state, &headers)?;
    let job = jobs::submit(&state, &session, Kind::Fetch, |job| {
        let (state, session) = (state.clone(), session.clone());
        async move {
            let progress = move |p: Progress| job.set_progress(p);
            let result = fetch_work(&state, &session, &a.project, area.bbox, progress).await;
            let trim = state.clone();
            let _ = tokio::task::spawn_blocking(move || trim.trim_cache()).await;
            result.map_err(|e| state.public_error(e))
        }
    });
    accepted(job, set)
}

async fn fetch_work(
    state: &Arc<AppState>,
    session: &Arc<Session>,
    project: &Project,
    bbox: BBox,
    progress: impl Fn(Progress) + Send + Sync + Clone,
) -> anyhow::Result<Value> {
    let (held, notes) = load_terrain(state, session, project, bbox, true, progress).await?;
    let mut status = serde_json::to_value(held.value.status())?;
    if !notes.is_empty() {
        status["warnings"] = json!(notes);
    }
    let mut d = session.data();
    d.dataset = Some(Arc::new(held));
    d.coverage = None;
    Ok(status)
}

/// Download what is missing and build the terrain for a box, within the time
/// and memory limits. `replaces` says it takes the place of what is loaded.
/// Also returns a note for each optional part that could not be had.
pub(crate) async fn load_terrain(
    state: &Arc<AppState>,
    session: &Arc<Session>,
    project: &Project,
    bbox: BBox,
    replaces: bool,
    progress: impl Fn(Progress) + Send + Sync + Clone,
) -> anyhow::Result<(Held<Dataset>, Vec<String>)> {
    let settings = state.store.get();
    let mut project = project.clone();
    project.data.use_surface &= settings.surface_enabled;
    let _gate = state.cache_gate.read().await;
    let dm = state.data();
    let plan = dataset::plan_area(&dm, &project, bbox);
    if plan.elevation.total_pixels > settings.max_mosaic_pixels {
        anyhow::bail!("{}", plan.warnings.join(". "));
    }
    let bytes = plan.elevation.total_pixels * 4
        + plan.landcover.map_or(0, |l| l.total_pixels)
        + plan.surface.map_or(0, |s| s.total_pixels * 4)
        + plan.buildings.map_or(0, |b| b.total_pixels);
    let limit = settings.max_memory_mb * 1_000_000;
    let lease = state.sessions.reserve(&state.memory, session, replaces, bytes, limit).map_err(anyhow::Error::msg)?;
    let time_limit = Duration::from_secs(settings.fetch_timeout_minutes * 60);
    let (value, notes) =
        tokio::time::timeout(time_limit, dataset::load_area(&dm, &project, bbox, progress))
            .await
            .map_err(|_| anyhow::anyhow!("The download took too long. Finished tiles were kept, so try again"))??;
    Ok((Held { value, lease }, notes))
}

const NO_TERRAIN: &str = "No terrain loaded. Fetch data first";

struct Loaded {
    session: Arc<Session>,
    terrain: Arc<Held<Dataset>>,
    antennas: Arc<AntennaLibrary>,
}

/// Shared handles to the caller's data, so no lock is held while computing.
fn loaded(state: &AppState, headers: &HeaderMap) -> ApiResult<Loaded> {
    let session = session(state, headers).ok_or_else(|| ApiError::bad(NO_TERRAIN))?;
    let (terrain, antennas) = {
        let d = session.data();
        (d.dataset.clone(), d.antennas.clone())
    };
    let terrain = terrain.ok_or_else(|| ApiError::bad(NO_TERRAIN))?;
    Ok(Loaded { session, terrain, antennas: antennas.unwrap_or_else(|| state.antennas.clone()) })
}

async fn run_coverage(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<ProjectArgs>,
) -> ApiResult<Response> {
    let project = a.project;
    let s = state.store.get();
    let area = check_project(&state, &project)?;
    validate::coverage(&project, &s).map_err(ApiError::bad)?;
    let Loaded { session, terrain, antennas } = loaded(&state, &headers)?;
    let cells = validate::coverage_cells(&project, &s) as u64;
    let clip_warning = area.clipped.then(|| validate::clip_warning(&s));
    let job = jobs::submit(&state, &session, Kind::Coverage, |job| {
        let (state, session) = (state.clone(), session.clone());
        async move {
            // 4 bytes a cell for the grid and about as much for the image.
            let limit = state.store.get().max_memory_mb * 1_000_000;
            let lease = state.sessions.reserve(&state.memory, &session, false, cells * 8, limit)?;
            let run = move || coverage::run(&project, &terrain.value, &antennas, move |p| job.set_progress(p));
            let (value, mut summary) = tokio::task::spawn_blocking(run)
                .await
                .map_err(|e| {
                    tracing::error!("coverage crashed: {e}");
                    "The calculation stopped unexpectedly".to_string()
                })?
                .map_err(|e| state.public_error(e))?;
            summary.warnings.extend(clip_warning);
            session.data().coverage = Some(Arc::new(Held { value, lease }));
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
    });
    accepted(job, HeaderMap::new())
}

async fn job_status(State(state): Shared, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let job = session(&state, &headers).and_then(|s| s.data().job.clone()).filter(|j| j.id == id);
    let job = job.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Unknown job"))?;
    Ok(Json(state.jobs.view(&job)))
}

async fn data_status(State(state): Shared, headers: HeaderMap) -> ApiResult<Json<Option<DataStatus>>> {
    let ds = session(&state, &headers).and_then(|s| s.data().dataset.clone());
    match ds {
        // Scans the whole raster for its height range.
        Some(ds) => Ok(Json(Some(short(&state, move || ds.value.status()).await?))),
        None => Ok(Json(None)),
    }
}

async fn elevation_at(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<PointArgs>,
) -> ApiResult<Json<Option<f64>>> {
    validate::coordinates(a.lat, a.lon).map_err(ApiError::bad)?;
    let ds = session(&state, &headers).and_then(|s| s.data().dataset.clone());
    Ok(Json(ds.and_then(|d| d.value.elevation_at(a.lat, a.lon))))
}

async fn coverage_value_at(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<PointArgs>,
) -> ApiResult<Json<Option<f64>>> {
    validate::coordinates(a.lat, a.lon).map_err(ApiError::bad)?;
    let grid = session(&state, &headers).and_then(|s| s.data().coverage.clone());
    Ok(Json(grid.and_then(|g| g.value.value_at(a.lat, a.lon))))
}

async fn analyze_link(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<LinkArgs>,
) -> ApiResult<Json<LinkReport>> {
    check_project(&state, &a.project)?;
    validate::link(&a.project, &a.link_id).map_err(ApiError::bad)?;
    let Loaded { terrain, antennas, .. } = loaded(&state, &headers)?;
    let report = short(&state, move || link::analyze(&a.project, &a.link_id, &terrain.value, &antennas)).await?;
    report.map(Json).map_err(|e| ApiError::bad(state.public_error(e)))
}

pub(crate) fn library(state: &AppState, headers: &HeaderMap) -> Arc<AntennaLibrary> {
    session(state, headers).and_then(|s| s.data().antennas.clone()).unwrap_or_else(|| state.antennas.clone())
}

/// Built-in antennas for other bands are left out; imported ones always show.
async fn antenna_catalog(State(state): Shared, headers: HeaderMap) -> Json<Vec<AntennaSummary>> {
    let mut list = library(&state, &headers).list();
    list.retain(|a| a.source == "user" || (a.min_mhz <= FREQ_MIN_MHZ && a.max_mhz >= FREQ_MAX_MHZ));
    Json(list)
}

async fn antenna_pattern(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<PatternArgs>,
) -> ApiResult<Json<AntennaPattern>> {
    validate::band("Frequency", a.frequency_mhz).map_err(ApiError::bad)?;
    let pattern = library(&state, &headers).pattern(Some(&a.id), a.frequency_mhz);
    pattern.map(Json).map_err(|e| ApiError::bad(state.public_error(e)))
}

async fn import_antenna(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<ImportArgs>,
) -> ApiResult<Response> {
    if a.text.len() > MAX_ANTENNA_BYTES {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "Antenna files are limited to 256 KB"));
    }
    if a.file_name.chars().count() > MAX_FILE_NAME_CHARS {
        return Err(ApiError::bad("The file name is too long"));
    }
    let (session, set) = ensure_session(&state, &headers)?;
    let mut d = session.data();
    let mut lib = AntennaLibrary::clone(d.antennas.as_ref().unwrap_or(&state.antennas));
    let summary = lib.import_str(&a.file_name, &a.text).map_err(|e| ApiError::bad(format!("{e:#}")))?;
    let max = state.store.get().max_antennas_per_session;
    if lib.user_count() > max {
        return Err(ApiError::bad(format!("You can import up to {max} antennas")));
    }
    d.antennas = Some(Arc::new(lib));
    drop(d);
    Ok((set, Json(summary)).into_response())
}

async fn cache_info(State(state): Shared, headers: HeaderMap) -> ApiResult<Json<Value>> {
    admin::require_admin(&state, &headers)?;
    let dm = state.data();
    Ok(Json(json!({ "bytes": short(&state, move || dm.cache_size_bytes()).await? })))
}

async fn clear_cache(State(state): Shared, headers: HeaderMap) -> ApiResult<Json<Value>> {
    admin::require_admin(&state, &headers)?;
    let Ok(_gate) = state.cache_gate.try_write() else {
        return Err(ApiError::new(StatusCode::CONFLICT, "A download is running. Try again when it has finished"));
    };
    let failed = |e: String| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e);
    state.store.audit("cache", "cleared").map_err(|e| failed(state.public_error(e)))?;
    let dm = state.data();
    short(&state, move || dm.clear_cache()).await?.map_err(|e| failed(state.public_error(e)))?;
    Ok(Json(Value::Null))
}

async fn health(State(state): Shared) -> Response {
    let ok = state.store.healthy();
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    let body = json!({
        "ok": ok,
        "version": env!("CARGO_PKG_VERSION"),
        "commit": option_env!("PATHLESS_COMMIT"),
        "uptime": state.started.elapsed().as_secs(),
    });
    (status, Json(body)).into_response()
}

async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "Unknown command")
}

async fn wrong_method() -> ApiError {
    ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed")
}

pub fn router(state: Arc<AppState>) -> Router {
    let gate = |at| axum::middleware::from_fn_with_state((state.clone(), at), discord::gate);
    let compute = Router::new()
        .route("/fetch_data", post(fetch_data))
        .route("/analyze_link", post(analyze_link))
        .route("/run_coverage", post(run_coverage))
        .route("/plan_reach", post(plan::plan_reach))
        .route("/plan_mesh", post(plan::plan_mesh))
        .route("/network_coverage", post(plan::network_coverage))
        .route("/find_spots", post(plan::find_spots))
        .route("/import_antenna", post(import_antenna))
        .route_layer(gate(LoginRequired::Compute));
    let read = Router::new()
        .route("/node_catalog", post(node_catalog))
        .route("/node_layers", post(nodes::node_layers))
        .route("/towers", post(towers::towers))
        .route("/ducting", get(ducting::index).post(ducting::index))
        .route("/ducting/{run}/{name}", get(ducting::image))
        .route("/ducting/point", get(ducting::point_query))
        .route("/ducting_point", post(ducting::point))
        .route("/plan_data", post(plan_data))
        .route("/data_status", post(data_status))
        .route("/elevation_at", post(elevation_at))
        .route("/coverage_value_at", post(coverage_value_at))
        .route("/antenna_catalog", post(antenna_catalog))
        .route("/antenna_pattern", post(antenna_pattern))
        .route("/jobs/{id}", get(job_status))
        .route_layer(gate(LoginRequired::All));
    let api = compute
        .merge(read)
        .route("/health", get(health))
        .route("/web_config", post(web_config))
        .route("/logout", post(discord::logout))
        // These check the login themselves, whatever the policy is.
        .route("/list_plans", post(saved::list))
        .route("/save_plan", post(saved::save))
        .route("/open_plan", post(saved::open))
        .route("/rename_plan", post(saved::rename))
        .route("/delete_plan", post(saved::delete))
        .route("/delete_all_plans", post(saved::delete_all))
        .route("/submit_report", post(reports::submit))
        .route("/list_reports", post(reports::list))
        .route("/delete_report", post(reports::delete))
        .route("/delete_all_reports", post(reports::delete_all))
        .route("/cache_info", post(cache_info))
        .route("/clear_cache", post(clear_cache))
        .route("/admin/status", post(admin::status))
        .route("/admin/login", post(admin::login))
        .route("/admin/logout", post(admin::logout))
        .route("/admin/overview", post(admin::overview))
        .route("/admin/settings", post(admin::save_settings))
        .route("/admin/discord_secret", post(admin::set_discord_secret))
        .route("/admin/users", post(admin::users))
        .route("/admin/block_user", post(admin::block_user))
        .route("/admin/reports", post(reports::admin_list))
        .route("/admin/delete_report", post(reports::admin_delete))
        .method_not_allowed_fallback(wrong_method)
        .route("/{*rest}", any(not_found))
        .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-store")));
    let auth = Router::new()
        .route("/auth/discord/login", get(discord::login))
        .route("/auth/discord/callback", get(discord::callback))
        .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-store")));
    // no-cache still allows 304 answers, and a deploy shows up at once.
    let files = Router::new()
        .route("/admin", get(admin::page))
        .route("/admin/admin.js", get(admin::script))
        .fallback_service(ServeDir::new(&state.ui_dir))
        .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-cache")))
        // The admin page sets a stricter policy of its own.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(UI_CSP),
        ));
    let fixed = |name: &'static str, value: &'static str| {
        SetResponseHeaderLayer::overriding(HeaderName::from_static(name), HeaderValue::from_static(value))
    };
    Router::new()
        .nest("/api", api)
        .merge(auth)
        .merge(files)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(fixed("x-content-type-options", "nosniff"))
        .layer(fixed("referrer-policy", "strict-origin-when-cross-origin"))
        .layer(fixed("x-frame-options", "SAMEORIGIN"))
        .with_state(state)
}
