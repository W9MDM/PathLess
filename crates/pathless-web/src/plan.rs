//! Planner jobs: which known nodes a site would reach, how a set of sites link
//! up, what a whole network covers, and where new nodes would help it most. Each job loads the terrain it needs beside whatever the visitor has
//! loaded, and drops it when it is done.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use pathless_data::{geodesy, BBox, LatLon, Progress};
use pathless_engine::compare::{self, Direction};
use pathless_engine::coverage::{self, NetworkRequest};
use pathless_engine::dataset::{self, Dataset};
use pathless_engine::lora::Modem;
use pathless_engine::planner::{self, MeshRequest, RadioSettings, ReachRequest, TargetNode};
use pathless_engine::project::{CoverageOutput, DemChoice, Project, Site};
use pathless_engine::spots::{self, NewNode, SpotsRequest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::admin::internal;
use crate::jobs::{self, Job, Kind};
use crate::nodes::{self, Node};
use crate::routes::{
    accepted, ensure_session, library, load_terrain, short, ApiError, ApiJson, ApiResult, NODE_CATALOG,
};
use crate::session::{Held, Session};
use crate::settings::Settings;
use crate::state::AppState;
use crate::validate;

/// Around the outermost nodes, because a great circle bulges past their box.
const PAD_M: f64 = 2_000.0;
const FROM_CATALOG: &str = "Transmit power and antenna gain are the published figures where the hardware is known. \
    Owners may have changed them";

#[derive(Deserialize)]
pub struct Args<T> {
    project: Project,
    request: T,
}

/// What to assume about a node when nothing better is known.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Defaults {
    pub antenna_height_m: f64,
    pub antenna_gain_dbi: f64,
    pub tx_power_dbm: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reach {
    site_id: String,
    radio: RadioSettings,
    max_distance_km: f64,
    #[serde(default)]
    site_noise_rise_db: Option<f64>,
    #[serde(flatten)]
    known: Known,
}

/// Which known nodes a job uses, and what it takes them to be.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Known {
    /// Empty means every network.
    #[serde(default)]
    networks: Vec<String>,
    /// Only nodes heard this recently; without it, every remembered node.
    #[serde(default)]
    max_age_days: Option<f64>,
    defaults: Defaults,
    /// Catalog device the visitor chose for a node, by node id. It replaces the
    /// hardware the node reports.
    #[serde(default)]
    devices: HashMap<String, String>,
}

/// Published figures for one hardware model.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hardware {
    tx_power_dbm: Option<f64>,
    antenna_gain_dbi: Option<f64>,
}

/// A catalog entry, or the figures shared by all entries a reported name fits.
#[derive(Debug, Clone, PartialEq)]
struct Device {
    hardware: Hardware,
    /// Id and name, unless the reported name fits several products.
    entry: Option<(String, String)>,
}

#[derive(Default)]
struct Catalog {
    by_id: HashMap<String, Device>,
    /// By the name a node reports. Some names cover several products; a figure
    /// they disagree on is left unknown.
    by_model: HashMap<String, Device>,
    presets: HashMap<String, Value>,
}

fn read_catalog(text: &str) -> Catalog {
    let catalog: Value = serde_json::from_str(text).unwrap_or_default();
    let mut out = Catalog::default();
    for p in catalog["presets"].as_array().into_iter().flatten() {
        if let Some(id) = p["id"].as_str() {
            out.presets.insert(id.into(), p.clone());
        }
    }
    for node in catalog["nodes"].as_array().into_iter().flatten() {
        let this = Device {
            hardware: Hardware {
                tx_power_dbm: node["txPowerDbm"].as_f64(),
                antenna_gain_dbi: node["stockAntennaGainDbi"].as_f64(),
            },
            entry: node["id"].as_str().zip(node["name"].as_str()).map(|(id, name)| (id.into(), name.into())),
        };
        if let Some((id, _)) = &this.entry {
            out.by_id.insert(id.clone(), this.clone());
        }
        for model in node["hwModels"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            out.by_model
                .entry(model.to_string())
                .and_modify(|known| {
                    let (k, t) = (&mut known.hardware, this.hardware);
                    k.tx_power_dbm = k.tx_power_dbm.filter(|v| Some(*v) == t.tx_power_dbm);
                    k.antenna_gain_dbi = k.antenna_gain_dbi.filter(|v| Some(*v) == t.antenna_gain_dbi);
                    known.entry = None;
                })
                .or_insert_with(|| this.clone());
        }
    }
    out
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| read_catalog(NODE_CATALOG));

/// Whether the catalog has a device with this id.
pub(crate) fn known_device(id: &str) -> bool {
    CATALOG.by_id.contains_key(id)
}

/// Name, network and radio settings of a modem preset in the catalog.
pub(crate) fn preset(id: &str) -> Option<(String, String, RadioSettings)> {
    let p = CATALOG.presets.get(id)?;
    let radio = json!({ "frequencyMhz": p["defaultFreqMhz"], "sf": p["sf"], "bwKhz": p["bwKhz"] });
    Some((p["name"].as_str()?.into(), p["ecosystem"].as_str()?.into(), serde_json::from_value(radio).ok()?))
}

/// A known node as the planner needs it, and what is known about its hardware.
pub(crate) fn known_target(node: Node, defaults: Defaults) -> (TargetNode, Value) {
    target(node, &CATALOG, None, defaults)
}

/// Published transmit power and antenna gain of the hardware a node reports.
pub(crate) fn published(hw_model: &str) -> (Option<f64>, Option<f64>) {
    CATALOG.by_model.get(hw_model).map_or((None, None), |d| (d.hardware.tx_power_dbm, d.hardware.antenna_gain_dbi))
}

/// The node as the planner needs it, and what the visitor is told about its
/// hardware. `chosen` is the catalog id the visitor picked for it.
fn target(node: Node, catalog: &Catalog, chosen: Option<&String>, defaults: Defaults) -> (TargetNode, Value) {
    let picked = chosen.and_then(|id| catalog.by_id.get(id));
    let device = picked.or_else(|| node.hw_model.as_ref().and_then(|m| catalog.by_model.get(m)));
    let hardware = device.map(|d| d.hardware);
    let entry = device.and_then(|d| d.entry.as_ref());
    let mut assumed = vec!["antennaHeightM".to_string()];
    let mut or_default = |known: Option<f64>, field: &str, default: f64| {
        known.unwrap_or_else(|| {
            assumed.push(field.to_string());
            default
        })
    };
    let antenna_gain_dbi =
        or_default(hardware.and_then(|h| h.antenna_gain_dbi), "antennaGainDbi", defaults.antenna_gain_dbi);
    let tx_power_dbm = or_default(hardware.and_then(|h| h.tx_power_dbm), "txPowerDbm", defaults.tx_power_dbm);
    let about = json!({
        "reported": node.hw_model,
        "deviceId": entry.map(|e| &e.0),
        "device": entry.map(|e| &e.1),
        "chosen": picked.is_some(),
        "txPowerDbm": tx_power_dbm,
        "antennaGainDbi": antenna_gain_dbi,
    });
    let target = TargetNode {
        id: node.id,
        name: node.name,
        lat: node.lat,
        lon: node.lon,
        antenna_height_m: defaults.antenna_height_m,
        antenna_gain_dbi,
        tx_power_dbm,
        rx_sensitivity_dbm: None,
        noise_rise_db: None,
        position_approximate: node.position_approximate,
        assumed,
    };
    (target, about)
}

impl Known {
    fn check(&self) -> Result<(), String> {
        validate::range("Default antenna height (m)", self.defaults.antenna_height_m, 0.0, 1_000.0)?;
        validate::range("Default antenna gain (dBi)", self.defaults.antenna_gain_dbi, -50.0, 60.0)?;
        validate::range("Default transmit power (dBm)", self.defaults.tx_power_dbm, -50.0, 80.0)?;
        validate::range("Node age (days)", self.max_age_days.unwrap_or(1.0), 0.01, 3_650.0)?;
        if let Some(n) = self.networks.iter().find(|n| !nodes::networks().any(|known| known == *n)) {
            return Err(format!("Unknown network '{}'", n.chars().take(40).collect::<String>()));
        }
        if self.devices.values().any(|id| !CATALOG.by_id.contains_key(id)) {
            return Err("A chosen device is not in the catalog".into());
        }
        Ok(())
    }

    /// The nodes at positions that `near` accepts.
    async fn find(&self, state: &Arc<AppState>, near: impl Fn(LatLon) -> bool) -> ApiResult<Vec<Node>> {
        if !nodes::enabled(&state.store.get()) {
            return Err(ApiError::bad("This server has no list of known nodes"));
        }
        let (known, networks, age) = (state.clone(), self.networks.clone(), self.max_age_days);
        let found = short(state, move || {
            let mut all = Vec::new();
            for n in nodes::networks().filter(|n| networks.is_empty() || networks.iter().any(|x| x == n)) {
                all.extend(nodes::list(&known, n, nodes::since_days(age))?);
            }
            Ok(all)
        });
        let mut found: Vec<Node> = found.await?.map_err(|e: anyhow::Error| internal(e))?;
        found.retain(|n| near(LatLon::new(n.lat, n.lon)));
        Ok(found)
    }

    /// The nodes as the engine needs them, with what is told about each.
    fn targets(&self, found: Vec<Node>) -> Vec<(TargetNode, Value)> {
        found
            .into_iter()
            .map(|n| {
                let chosen = self.devices.get(&n.id);
                target(n, &CATALOG, chosen, self.defaults)
            })
            .collect()
    }
}

/// Height is always assumed, so fewer than three means the catalog was used.
fn catalog_note(targets: &[TargetNode]) -> Option<String> {
    targets.iter().any(|t| t.assumed.len() < 3).then(|| FROM_CATALOG.to_string())
}

fn check(p: &Project, s: &Settings, radio: &RadioSettings, max_distance_km: f64) -> Result<(), String> {
    validate::project(p, s)?;
    validate::band("Radio frequency", radio.frequency_mhz)?;
    Modem { sf: radio.sf, bw_khz: radio.bw_khz }.validate().map_err(|e| e.to_string())?;
    validate::range("Maximum distance (km)", max_distance_km, 0.1, s.max_planner_km)
}

/// The terrain a job loads: a box, and the project with the resolution to use.
pub(crate) struct Terrain {
    bbox: BBox,
    project: Project,
    note: String,
}

/// The box around `points`, at the project's resolution or the finest coarser
/// one that fits the terrain limit.
pub(crate) fn terrain(mut project: Project, points: &[LatLon], s: &Settings) -> Result<Terrain, String> {
    let bbox = BBox::from_polygon(points).ok_or("Nothing to load terrain for")?.expand_m(PAD_M);
    let bbox = if s.region.enabled { bbox.intersection(&s.region.outer()).unwrap_or(bbox) } else { bbox };
    let pixels = |c: DemChoice| {
        let per_deg = f64::from(dataset::dem_resolution(c).px_per_deg());
        (bbox.width_deg() * per_deg + 2.0) * (bbox.height_deg() * per_deg + 2.0)
    };
    let asked = project.data.dem_resolution;
    let used = [DemChoice::Meter1, DemChoice::ArcSecNinth, DemChoice::ArcSecThird, DemChoice::ArcSec1]
        .into_iter()
        .skip_while(|c| *c != asked)
        // The coarsest is always allowed: it costs the least.
        .filter(|c| *c == DemChoice::ArcSec1 || s.dem_resolutions.contains(c))
        .find(|c| pixels(*c) <= s.max_mosaic_pixels as f64)
        .ok_or("This covers too large an area. Lower the maximum distance or choose sites closer together")?;
    let metres = |c: DemChoice| dataset::dem_resolution(c).approx_pixel_m().round();
    let mut note = format!("Terrain with a resolution of about {} m was used", metres(used));
    if used != asked {
        note += &format!(" instead of {} m, because of the size of the area", metres(asked));
    }
    project.data.dem_resolution = used;
    Ok(Terrain { bbox, project, note })
}

/// Queue a job that loads `terrain`, runs `work` on it and adds `notes` to the
/// result's warnings.
pub(crate) fn submit<R: Serialize + Send + 'static>(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    kind: Kind,
    terrain: Terrain,
    mut notes: Vec<String>,
    work: impl FnOnce(&Project, &Dataset, &Arc<Job>, &Arc<Session>) -> anyhow::Result<R> + Send + 'static,
) -> ApiResult<Response> {
    let (session, set) = ensure_session(state, headers)?;
    let job = jobs::submit(state, &session, kind, |job| {
        let (state, session) = (state.clone(), session.clone());
        async move {
            let Terrain { bbox, project, note } = terrain;
            let reporter = job.clone();
            let progress = move |p: Progress| reporter.set_progress(p);
            let loaded = load_terrain(&state, &session, &project, bbox, false, progress).await;
            let trim = state.clone();
            let _ = tokio::task::spawn_blocking(move || trim.trim_cache()).await;
            let (held, missing) = loaded.map_err(|e| state.public_error(e))?;
            let result = tokio::task::spawn_blocking(move || {
                let result = work(&project, &held.value, &job, &session)?;
                Ok::<_, anyhow::Error>(serde_json::to_value(result)?)
            });
            let mut result = result
                .await
                .map_err(|e| {
                    tracing::error!("planner crashed: {e}");
                    "The calculation stopped unexpectedly".to_string()
                })?
                .map_err(|e| state.public_error(e))?;
            notes.push(note);
            notes.extend(missing);
            if let Some(w) = result.get_mut("warnings").and_then(Value::as_array_mut) {
                w.extend(notes.into_iter().map(Value::from));
            }
            Ok(result)
        }
    });
    accepted(job, set)
}

pub async fn plan_reach(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(Args { project, request: r }): ApiJson<Args<Reach>>,
) -> ApiResult<Response> {
    let s = state.store.get();
    let checked = || -> Result<LatLon, String> {
        check(&project, &s, &r.radio, r.max_distance_km)?;
        r.known.check()?;
        let site = project.site(&r.site_id).ok_or("Choose a site")?;
        validate::site_in_region(site, &s)?;
        Ok(LatLon::new(site.lat, site.lon))
    };
    let site = checked().map_err(ApiError::bad)?;
    let in_range = |p| geodesy::geodesic_distance_m(site, p) <= r.max_distance_km * 1000.0;
    let found = r.known.find(&state, in_range).await?;

    let points: Vec<LatLon> = found.iter().map(|n| LatLon::new(n.lat, n.lon)).chain([site]).collect();
    let terrain = terrain(project, &points, &s).map_err(ApiError::bad)?;
    let mut notes = Vec::new();
    if found.is_empty() {
        notes.push("No known nodes are within the maximum distance".to_string());
    }
    let mut hardware = HashMap::new();
    let mut targets = Vec::with_capacity(found.len());
    for (t, about) in r.known.targets(found) {
        hardware.insert(t.id.clone(), about);
        targets.push(t);
    }
    notes.extend(catalog_note(&targets));
    let request = ReachRequest {
        site_id: r.site_id,
        radio: r.radio,
        max_distance_km: r.max_distance_km,
        site_noise_rise_db: r.site_noise_rise_db,
        targets,
    };
    let antennas = library(&state, &headers);
    submit(&state, &headers, Kind::Planner, terrain, notes, move |project, ds, job, _| {
        let result = planner::reach(project, &request, ds, &antennas, |p| job.set_progress(p))?;
        let mut result = serde_json::to_value(result)?;
        for n in result["nodes"].as_array_mut().into_iter().flatten() {
            let about = n["id"].as_str().and_then(|id| hardware.remove(id));
            n["hardware"] = about.unwrap_or_default();
        }
        Ok(result)
    })
}

pub async fn plan_mesh(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(Args { project, request }): ApiJson<Args<MeshRequest>>,
) -> ApiResult<Response> {
    let s = state.store.get();
    let checked = || -> Result<Vec<LatLon>, String> {
        check(&project, &s, &request.radio, request.max_distance_km)?;
        let sites = if request.site_ids.is_empty() {
            project.sites.iter().collect()
        } else {
            let find = |id: &String| project.site(id).ok_or("Unknown site");
            request.site_ids.iter().map(find).collect::<Result<Vec<_>, _>>()?
        };
        if sites.len() < 2 {
            return Err("Choose at least two sites".into());
        }
        validate::count("sites to compare", sites.len(), planner::MAX_MESH_SITES)?;
        for site in &sites {
            validate::site_in_region(site, &s)?;
        }
        Ok(sites.iter().map(|x| LatLon::new(x.lat, x.lon)).collect())
    };
    let points = checked().map_err(ApiError::bad)?;
    let terrain = terrain(project, &points, &s).map_err(ApiError::bad)?;
    let antennas = library(&state, &headers);
    submit(&state, &headers, Kind::Planner, terrain, Vec::new(), move |project, ds, job, _| {
        planner::mesh(project, &request, ds, &antennas, |p| job.set_progress(p))
    })
}

/// The known nodes in and around an area, and optionally the project's sites.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkArea {
    /// West, south, east, north.
    bbox: [f64; 4],
    #[serde(flatten)]
    known: Known,
    /// Count the project's own sites as part of the network.
    #[serde(default)]
    include_sites: bool,
}

struct Network {
    area: BBox,
    counts: HashMap<&'static str, usize>,
    sites: Vec<Site>,
    targets: Vec<TargetNode>,
    terrain: Terrain,
    notes: Vec<String>,
}

impl NetworkArea {
    /// Everything that transmits within the coverage radius of the area, and
    /// the terrain needed for it.
    async fn gather(&self, state: &Arc<AppState>, project: Project) -> ApiResult<Network> {
        let s = state.store.get();
        let radius_m = project.coverage.max_radius_km * 1000.0;
        let checked = || -> Result<BBox, String> {
            validate::project(&project, &s)?;
            validate::band("Coverage frequency", project.coverage.frequency_mhz)?;
            self.known.check()?;
            let [west, south, east, north] = self.bbox;
            let mut area = BBox::new(west, south, east, north);
            if !area.is_valid() {
                return Err("The area to map is not valid".into());
            }
            if s.region.enabled {
                area = area.intersection(&s.region.outer()).ok_or(format!("This area is outside {}", s.region.name))?;
            }
            let km2 = area.area_km2();
            if km2 > s.max_area_km2 {
                let most = s.max_area_km2;
                return Err(format!("This area is {km2:.0} km2, the limit is {most:.0} km2. Zoom in and try again"));
            }
            Ok(area)
        };
        let area = checked().map_err(ApiError::bad)?;
        let around = area.expand_m(radius_m);
        let found = self.known.find(state, |p| around.contains(p)).await?;
        let count = |network: &str| found.iter().filter(|n| n.network == network).count();
        let counts = nodes::networks().map(|n| (n, count(n))).collect();
        let own = if self.include_sites { project.sites.as_slice() } else { &[] };
        let sites: Vec<Site> = own.iter().filter(|x| around.contains(LatLon::new(x.lat, x.lon))).cloned().collect();
        let approximate = found.iter().filter(|n| n.position_approximate).count();
        let corners = [LatLon::new(area.min_lat, area.min_lon), LatLon::new(area.max_lat, area.max_lon)];
        let places = found.iter().map(|n| (n.lat, n.lon)).chain(sites.iter().map(|x| (x.lat, x.lon)));
        let points: Vec<LatLon> = places.map(|(lat, lon)| LatLon::new(lat, lon)).chain(corners).collect();
        let terrain = terrain(project, &points, &s)
            .map_err(|_| ApiError::bad("This covers too large an area. Zoom in or lower the distance for each node"))?;
        let targets: Vec<TargetNode> = self.known.targets(found).into_iter().map(|(t, _)| t).collect();
        let mut notes: Vec<String> = catalog_note(&targets).into_iter().collect();
        if approximate > 0 {
            notes.push(format!("{approximate} nodes have approximate positions, so the map is rough around them"));
        }
        Ok(Network { area, counts, sites, targets, terrain, notes })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkCoverage {
    #[serde(flatten)]
    network: NetworkArea,
    /// Who has to hear whom. Without it, the person only listens.
    #[serde(default)]
    person: Option<Person>,
    /// Show what the project's sites add to the known nodes.
    #[serde(default)]
    compare: Option<Compare>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Person {
    direction: Direction,
    tx_power_dbm: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Compare {
    /// Empty means every site.
    #[serde(default)]
    site_ids: Vec<String>,
    radio: RadioSettings,
    margin_db: f64,
}

impl NetworkCoverage {
    fn check(&self, project: &Project) -> Result<(), String> {
        if project.coverage.output != CoverageOutput::RxDbm {
            return Err("Combined coverage only shows received level".into());
        }
        if let Some(p) = &self.person {
            validate::range("Your transmit power (dBm)", p.tx_power_dbm, -50.0, 80.0)?;
        }
        if let Some(c) = &self.compare {
            Modem { sf: c.radio.sf, bw_khz: c.radio.bw_khz }.validate().map_err(|e| e.to_string())?;
            validate::range("Safety margin (dB)", c.margin_db, 0.0, 60.0)?;
            if c.site_ids.iter().any(|id| project.site(id).is_none()) {
                return Err("Unknown site".into());
            }
        }
        Ok(())
    }
}

/// Coverage of all known nodes together: the strongest signal at each place.
/// The receiver, frequency, distance, resolution and legend are the project's
/// coverage settings.
pub async fn network_coverage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(Args { project, request: mut r }): ApiJson<Args<NetworkCoverage>>,
) -> ApiResult<Response> {
    let s = state.store.get();
    r.check(&project).map_err(ApiError::bad)?;
    r.network.include_sites |= r.compare.is_some();
    let Network { area, counts, mut sites, mut targets, terrain, notes } = r.network.gather(&state, project).await?;
    if let Some(c) = &r.compare {
        sites.retain(|s| c.site_ids.is_empty() || c.site_ids.contains(&s.id));
        if sites.is_empty() {
            return Err(ApiError::bad("None of the chosen sites is in or near this area. Move the map to your sites"));
        }
    }
    if let Some(p) = r.person {
        for power in
            sites.iter_mut().map(|s| &mut s.tx_power_dbm).chain(targets.iter_mut().map(|t| &mut t.tx_power_dbm))
        {
            *power = p.direction.power_dbm(*power, p.tx_power_dbm);
        }
    }
    if targets.is_empty() && sites.is_empty() {
        return Err(ApiError::bad(
            "No nodes are in or near this area. Move the map, or include nodes heard longer ago",
        ));
    }
    let max_cells = s.max_coverage_cells as usize;
    let antennas = library(&state, &headers);
    let app = state.clone();
    submit(&state, &headers, Kind::Coverage, terrain, notes, move |project, ds, job, session| {
        // 4 bytes a cell for the grid and about as much for the image; a
        // comparison holds two of each.
        let asked = area.area_km2() * 1.1e6 / project.coverage.resolution_m.powi(2);
        let bytes = asked.min(max_cells as f64) as u64 * if r.compare.is_some() { 16 } else { 8 };
        let limit = app.store.get().max_memory_mb * 1_000_000;
        let lease = app.sessions.reserve(&app.memory, session, false, bytes, limit).map_err(anyhow::Error::msg)?;
        let site_refs: Vec<_> = sites.iter().collect();
        let progress = |p| job.set_progress(p);
        let (value, summary, info, comparison) = if let Some(c) = &r.compare {
            let (value, summary, info, comparison) = compare::compare(
                project,
                ds,
                &antennas,
                (area, max_cells),
                &site_refs,
                &targets,
                &c.radio,
                c.margin_db,
                progress,
            )?;
            (value, summary, info, Some(comparison))
        } else {
            let request = NetworkRequest { area, max_cells, sites: &site_refs, nodes: &targets };
            let (value, summary, info) = coverage::network(project, ds, &antennas, &request, progress)?;
            (value, summary, info, None)
        };
        session.data().coverage = Some(Arc::new(Held { value, lease }));
        let mut result = serde_json::to_value(summary)?;
        let mut network = serde_json::to_value(info)?;
        network["nodes"] = json!(counts);
        network["sites"] = json!(sites.len());
        result["network"] = network;
        if let Some(c) = comparison {
            result["compare"] = serde_json::to_value(c)?;
        }
        Ok(result)
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindSpots {
    #[serde(flatten)]
    network: NetworkArea,
    radio: RadioSettings,
    new_node: NewNode,
    count: usize,
    margin_db: f64,
    #[serde(default)]
    built_up_only: bool,
    #[serde(default)]
    must_connect: bool,
}

/// Where new nodes would cover the most of what the known nodes do not. The
/// receiver and distance are the project's coverage settings.
pub async fn find_spots(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(Args { mut project, request: r }): ApiJson<Args<FindSpots>>,
) -> ApiResult<Response> {
    let checked = || -> Result<(), String> {
        validate::band("Radio frequency", r.radio.frequency_mhz)?;
        Modem { sf: r.radio.sf, bw_khz: r.radio.bw_khz }.validate().map_err(|e| e.to_string())?;
        validate::range("New antenna height (m)", r.new_node.antenna_height_m, 0.0, 1_000.0)?;
        validate::range("New antenna gain (dBi)", r.new_node.antenna_gain_dbi, -50.0, 60.0)?;
        validate::range("New transmit power (dBm)", r.new_node.tx_power_dbm, -50.0, 80.0)?;
        validate::range("Safety margin (dB)", r.margin_db, 0.0, 60.0)?;
        if !(1..=spots::MAX_SPOTS).contains(&r.count) {
            return Err(format!("Look for 1 to {} spots", spots::MAX_SPOTS));
        }
        Ok(())
    };
    checked().map_err(ApiError::bad)?;
    project.coverage.frequency_mhz = r.radio.frequency_mhz;
    let Network { area, counts, sites, targets, terrain, notes } = r.network.gather(&state, project).await?;
    if r.must_connect && targets.is_empty() && sites.is_empty() {
        return Err(ApiError::bad("No nodes are in or near this area to link to. Allow spots without a link"));
    }
    let antennas = library(&state, &headers);
    submit(&state, &headers, Kind::Coverage, terrain, notes, move |project, ds, job, _| {
        let site_refs: Vec<_> = sites.iter().collect();
        let request = SpotsRequest {
            area,
            sites: &site_refs,
            nodes: &targets,
            radio: &r.radio,
            new_node: r.new_node,
            count: r.count,
            margin_db: r.margin_db,
            built_up_only: r.built_up_only,
            must_connect: r.must_connect,
        };
        let result = spots::find(project, ds, &antennas, &request, |p| job.set_progress(p))?;
        let mut result = serde_json::to_value(result)?;
        result["nodes"] = json!(counts);
        result["sites"] = json!(sites.len());
        Ok(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_figures_are_used_only_when_known_and_agreed() {
        let text = json!({"nodes": [
            {"id": "a", "name": "Dev A", "hwModels": ["A"], "txPowerDbm": 22, "stockAntennaGainDbi": 2},
            {"id": "b", "name": "Dev B", "hwModels": ["B", "C"], "txPowerDbm": 21, "stockAntennaGainDbi": null},
            {"id": "c", "name": "Dev C", "hwModels": ["C"], "txPowerDbm": 30},
            {"hwModels": null, "txPowerDbm": 5},
            {"txPowerDbm": 5},
        ]});
        let catalog = read_catalog(&text.to_string());
        let shared = &catalog.by_model["C"];
        assert_eq!(shared.hardware, Hardware { tx_power_dbm: None, antenna_gain_dbi: None });
        assert_eq!(shared.entry, None);
        assert!(read_catalog("junk").by_model.is_empty());

        let node = |hw: Option<&str>| Node {
            id: "x".into(),
            network: "meshtastic".into(),
            name: "x".into(),
            role: None,
            lat: 41.6,
            lon: -87.2,
            altitude_m: None,
            hw_model: hw.map(str::to_string),
            last_heard: 0,
            position_approximate: true,
            sources: vec![],
        };
        let defaults = Defaults { antenna_height_m: 4.0, antenna_gain_dbi: 1.0, tx_power_dbm: 20.0 };
        let t = |hw| target(node(hw), &catalog, None, defaults).0;
        let a = t(Some("A"));
        assert_eq!((a.tx_power_dbm, a.antenna_gain_dbi, a.antenna_height_m), (22.0, 2.0, 4.0));
        assert_eq!(a.assumed, ["antennaHeightM"]);
        let b = t(Some("B"));
        assert_eq!((b.tx_power_dbm, b.antenna_gain_dbi), (21.0, 1.0));
        assert_eq!(b.assumed, ["antennaHeightM", "antennaGainDbi"]);
        for unknown in [t(None), t(Some("Z"))] {
            assert_eq!(unknown.assumed, ["antennaHeightM", "antennaGainDbi", "txPowerDbm"]);
            assert!(unknown.position_approximate);
        }
        // A device the visitor picks wins over the reported one.
        let (c, about) = target(node(Some("A")), &catalog, Some(&"c".to_string()), defaults);
        assert_eq!((c.tx_power_dbm, c.antenna_gain_dbi), (30.0, 1.0));
        assert_eq!(
            (&about["device"], &about["chosen"], &about["reported"]),
            (&json!("Dev C"), &json!(true), &json!("A"))
        );
        let (_, about) = target(node(Some("C")), &catalog, None, defaults);
        assert_eq!(
            (&about["device"], &about["chosen"], &about["txPowerDbm"]),
            (&json!(null), &json!(false), &json!(20.0))
        );
    }

    #[test]
    fn resolution_drops_until_the_area_fits() {
        let p = validate::tests::sample();
        let with = |choice| {
            let mut p = p.clone();
            p.data.dem_resolution = choice;
            p
        };
        let s = Settings::default();
        let near = [LatLon::new(41.6, -87.2), LatLon::new(41.62, -87.17)];
        let far = [LatLon::new(40.4, -87.2), LatLon::new(41.7, -86.0)];
        let t = terrain(with(DemChoice::ArcSecThird), &near, &s).unwrap();
        assert_eq!(t.project.data.dem_resolution, DemChoice::ArcSecThird);
        assert!(t.note.contains("10 m") && !t.note.contains("instead"), "{}", t.note);
        let t = terrain(with(DemChoice::ArcSecThird), &far, &s).unwrap();
        assert_eq!(t.project.data.dem_resolution, DemChoice::ArcSec1);
        assert!(t.note.contains("31 m") && t.note.contains("instead of 10 m"), "{}", t.note);
        // Never finer than asked, and never one the server does not offer.
        assert_eq!(terrain(p.clone(), &near, &s).unwrap().project.data.dem_resolution, DemChoice::ArcSec1);
        let only_coarse = Settings { dem_resolutions: vec![DemChoice::Meter1], ..Settings::default() };
        assert_eq!(
            terrain(with(DemChoice::Meter1), &far, &only_coarse).unwrap().project.data.dem_resolution,
            DemChoice::ArcSec1
        );
        let edge = [LatLon::new(42.2, -87.2), LatLon::new(41.7, -87.0)];
        assert_eq!(terrain(p.clone(), &edge, &s).unwrap().bbox.max_lat, s.region.outer().max_lat);
        let state = [LatLon::new(37.8, -88.0), LatLon::new(41.7, -84.8)];
        assert!(terrain(p, &state, &s).is_err());
    }
}
