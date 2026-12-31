//! Mesh site planning: which known nodes a new site would reach, and how a set
//! of candidate sites connect to each other.
//!
//! Every pair goes through [`link::analyze`], at its full profile resolution, so
//! the planner and the link report always agree. Antennas are never assumed to
//! be aimed at the far end: one mesh antenna serves every neighbour, so each
//! site's azimuth and downtilt apply.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{bail, Context as _};
use pathless_data::{geodesy, LatLon, Progress};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::antennas::AntennaLibrary;
use crate::dataset::Dataset;
use crate::link::{self, MIN_PATH_M};
use crate::lora::{self, LinkClass, Modem, Noise, Signal};
use crate::project::{Link, Pol, Project, Site};

/// Targets accepted in one request.
pub const MAX_INPUT_TARGETS: usize = 20_000;
/// Targets evaluated in one request; the nearest are kept.
pub const MAX_EVALUATED_TARGETS: usize = 1_000;
/// Skipped targets listed individually; the counts always cover all of them.
pub const MAX_LISTED_SKIPS: usize = 1_000;
pub const MAX_MESH_SITES: usize = 40;
pub const MAX_DISTANCE_KM: f64 = 500.0;

const PAIR_LINK_ID: &str = "pair";

type Skip = (SkipReason, Option<String>);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioSettings {
    pub frequency_mhz: f64,
    pub sf: u8,
    pub bw_khz: f64,
    #[serde(default = "vertical")]
    pub polarization: Pol,
    #[serde(default = "default_noise_figure")]
    pub noise_figure_db: f64,
    /// Noise rise at receivers without their own value, dB.
    #[serde(default)]
    pub noise_rise_db: f64,
}

fn vertical() -> Pol {
    Pol::Vertical
}

fn default_noise_figure() -> f64 {
    lora::DEFAULT_NOISE_FIGURE_DB
}

impl RadioSettings {
    pub(crate) fn modem(&self) -> Modem {
        Modem { sf: self.sf, bw_khz: self.bw_khz }
    }

    pub(crate) fn noise(&self, rise_db: Option<f64>) -> Noise {
        Noise { noise_figure_db: self.noise_figure_db, noise_rise_db: rise_db.unwrap_or(self.noise_rise_db) }
    }

    fn validate(&self) -> anyhow::Result<()> {
        if !(100.0..=2_500.0).contains(&self.frequency_mhz) {
            bail!("LoRa frequency must be 100 to 2500 MHz");
        }
        self.modem().validate()?;
        self.noise(None).validate()
    }
}

/// A known node that might hear, and be heard by, the candidate site.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetNode {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub antenna_height_m: f64,
    pub antenna_gain_dbi: f64,
    pub tx_power_dbm: f64,
    #[serde(default)]
    pub rx_sensitivity_dbm: Option<f64>,
    #[serde(default)]
    pub noise_rise_db: Option<f64>,
    #[serde(default)]
    pub position_approximate: bool,
    /// Names of fields that are assumptions rather than known values.
    #[serde(default)]
    pub assumed: Vec<String>,
}

impl TargetNode {
    pub(crate) fn at(name: String, p: LatLon, height_m: f64, gain_dbi: f64, tx_power_dbm: f64) -> Self {
        TargetNode {
            id: name.clone(),
            name,
            lat: p.lat,
            lon: p.lon,
            antenna_height_m: height_m,
            antenna_gain_dbi: gain_dbi,
            tx_power_dbm,
            rx_sensitivity_dbm: None,
            noise_rise_db: None,
            position_approximate: false,
            assumed: Vec::new(),
        }
    }

    /// The node as a site with no antenna pattern and no losses. Its antenna
    /// gain has to be added on top.
    pub(crate) fn as_site(&self) -> Site {
        Site {
            id: self.id.clone(),
            name: self.name.clone(),
            lat: self.lat,
            lon: self.lon,
            color: String::new(),
            antenna_height_m: self.antenna_height_m,
            antenna_id: None,
            azimuth_deg: 0.0,
            downtilt_deg: 0.0,
            tx_power_dbm: self.tx_power_dbm,
            line_loss_db: 0.0,
            coax: None,
            other_loss_db: 0.0,
            rx_sensitivity_dbm: self.rx_sensitivity_dbm.unwrap_or(0.0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReachRequest {
    /// Candidate site, by id, in the project sent with the request.
    pub site_id: String,
    pub radio: RadioSettings,
    pub max_distance_km: f64,
    /// Noise rise at the candidate site, dB.
    #[serde(default)]
    pub site_noise_rise_db: Option<f64>,
    pub targets: Vec<TargetNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshRequest {
    /// Sites to include; empty means every site in the project.
    #[serde(default)]
    pub site_ids: Vec<String>,
    pub radio: RadioSettings,
    pub max_distance_km: f64,
    /// Noise rise per site id, dB.
    #[serde(default)]
    pub site_noise_rise_db: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LimitedBy {
    /// The LoRa demodulation limit at the predicted noise floor.
    Snr,
    /// The receiver's stated sensitivity.
    Sensitivity,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Direction {
    pub rx_level_dbm: f64,
    #[serde(flatten)]
    pub signal: Signal,
    /// Received level minus stated sensitivity and site noise rise, dB.
    pub sensitivity_margin_db: Option<f64>,
    /// Smaller of the SNR and sensitivity margins, dB.
    pub margin_db: f64,
    pub limited_by: LimitedBy,
    pub class: LinkClass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WeakerDirection {
    Forward,
    Reverse,
}

/// Forward is candidate to target in `reach`, and site A to site B in `mesh`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairReport {
    pub distance_km: f64,
    /// Azimuth from the first end toward the second, degrees true.
    pub bearing_deg: f64,
    pub line_of_sight: bool,
    pub fresnel60_clear: bool,
    pub worst_clearance_ratio: f64,
    pub model: String,
    pub path_loss_db: f64,
    pub forward: Direction,
    pub reverse: Direction,
    pub weaker: WeakerDirection,
    /// Margin and class of the weaker direction.
    pub margin_db: f64,
    pub class: LinkClass,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    TooFar,
    TooClose,
    OutsideTerrain,
    NoElevation,
    InvalidData,
    OverLimit,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkipCounts {
    pub too_far: usize,
    pub too_close: usize,
    pub outside_terrain: usize,
    pub no_elevation: usize,
    pub invalid_data: usize,
    pub over_limit: usize,
    pub failed: usize,
}

impl SkipCounts {
    fn add(&mut self, r: SkipReason) {
        *match r {
            SkipReason::TooFar => &mut self.too_far,
            SkipReason::TooClose => &mut self.too_close,
            SkipReason::OutsideTerrain => &mut self.outside_terrain,
            SkipReason::NoElevation => &mut self.no_elevation,
            SkipReason::InvalidData => &mut self.invalid_data,
            SkipReason::OverLimit => &mut self.over_limit,
            SkipReason::Failed => &mut self.failed,
        } += 1;
    }

    /// Nothing was left out other than by the distance the user asked for, or
    /// for being at the same spot.
    fn complete(&self) -> bool {
        self.outside_terrain + self.no_elevation + self.invalid_data + self.over_limit + self.failed == 0
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReachedNode {
    pub id: String,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub position_approximate: bool,
    pub assumed: Vec<String>,
    #[serde(flatten)]
    pub pair: PairReport,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedNode {
    pub id: String,
    pub name: String,
    pub distance_km: Option<f64>,
    pub position_approximate: bool,
    pub reason: SkipReason,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReachResult {
    pub site_id: String,
    pub requested: usize,
    pub evaluated: usize,
    pub clear: usize,
    pub marginal: usize,
    pub no_link: usize,
    /// False when nodes within range could not be evaluated.
    pub complete: bool,
    /// Best margin first.
    pub nodes: Vec<ReachedNode>,
    pub skipped_counts: SkipCounts,
    /// Nearest first, at most [`MAX_LISTED_SKIPS`].
    pub skipped: Vec<SkippedNode>,
    pub skipped_truncated: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshPair {
    pub site_a: String,
    pub site_b: String,
    #[serde(flatten)]
    pub pair: PairReport,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedPair {
    pub site_a: String,
    pub site_b: String,
    pub distance_km: f64,
    pub reason: SkipReason,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshResult {
    pub site_ids: Vec<String>,
    pub pairs: Vec<MeshPair>,
    pub skipped: Vec<SkippedPair>,
    pub skipped_counts: SkipCounts,
    /// False when a pair within range could not be evaluated, so the groups and
    /// single points of failure may be wrong.
    pub complete: bool,
    /// Groups of sites joined by links that close in both directions, largest first.
    pub components: Vec<Vec<String>>,
    pub connected: bool,
    /// Sites whose loss would split their group.
    pub single_points_of_failure: Vec<String>,
    pub warnings: Vec<String>,
}

fn valid_position(lat: f64, lon: f64) -> bool {
    (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)
}

fn valid_radio_values(height_m: f64, gain_dbi: f64, power_dbm: f64) -> bool {
    (0.0..=3_000.0).contains(&height_m) && (-50.0..=60.0).contains(&gain_dbi) && (-50.0..=80.0).contains(&power_dbm)
}

fn validate_site(s: &Site, lib: &AntennaLibrary, f_mhz: f64) -> anyhow::Result<()> {
    let finite = [s.azimuth_deg, s.downtilt_deg, s.line_loss_db, s.other_loss_db, s.rx_sensitivity_dbm];
    if !valid_position(s.lat, s.lon)
        || !valid_radio_values(s.antenna_height_m, 0.0, s.tx_power_dbm)
        || finite.iter().any(|v| !v.is_finite())
    {
        bail!("{}: check the position, antenna height, power and losses", s.name);
    }
    lib.pattern(s.antenna_id.as_deref(), f_mhz).with_context(|| s.name.clone())?;
    Ok(())
}

fn validate_distance(km: f64) -> anyhow::Result<()> {
    if !(km > 0.0 && km <= MAX_DISTANCE_KM) {
        bail!("Maximum distance must be above 0 and at most {MAX_DISTANCE_KM} km");
    }
    Ok(())
}

fn terrain_problem(ds: &Dataset, lat: f64, lon: f64) -> Option<SkipReason> {
    if !ds.contains(LatLon::new(lat, lon)) {
        Some(SkipReason::OutsideTerrain)
    } else if ds.elevation_at(lat, lon).is_none() {
        Some(SkipReason::NoElevation)
    } else {
        None
    }
}

fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    geodesy::geodesic_distance_m(LatLon::new(a.0, a.1), LatLon::new(b.0, b.1))
}

struct End<'a> {
    site: &'a Site,
    /// Gain on top of the site's antenna pattern, dBi.
    extra_gain_dbi: f64,
    sensitivity_dbm: Option<f64>,
    noise: Noise,
}

fn direction(rx_level_dbm: f64, rx: &End, modem: &Modem) -> anyhow::Result<Direction> {
    let signal = lora::predict(rx_level_dbm, modem, &rx.noise)?;
    let sensitivity_margin_db = rx.sensitivity_dbm.map(|s| rx_level_dbm - s - rx.noise.noise_rise_db);
    let (margin_db, limited_by) = match sensitivity_margin_db {
        Some(m) if m < signal.snr_margin_db => (m, LimitedBy::Sensitivity),
        _ => (signal.snr_margin_db, LimitedBy::Snr),
    };
    Ok(Direction {
        rx_level_dbm,
        signal,
        sensitivity_margin_db,
        margin_db,
        limited_by,
        class: lora::classify(margin_db),
    })
}

/// `base` is a project without sites or links that carries the environment.
fn evaluate(
    base: &Project,
    radio: &RadioSettings,
    ds: &Dataset,
    lib: &AntennaLibrary,
    a: &End,
    b: &End,
) -> anyhow::Result<PairReport> {
    let mut project = base.clone();
    project.sites = vec![Site { id: "a".into(), ..a.site.clone() }, Site { id: "b".into(), ..b.site.clone() }];
    project.links = vec![Link {
        id: PAIR_LINK_ID.into(),
        name: String::new(),
        site_a: "a".into(),
        site_b: "b".into(),
        frequency_mhz: radio.frequency_mhz,
        polarization: radio.polarization,
        rain_zone: "K".into(),
        custom_r001: None,
        dn1: -200.0,
        target_availability_pct: 99.0,
        align_antennas: false,
    }];
    let r = link::analyze(&project, PAIR_LINK_ID, ds, lib)?;
    let gain = a.extra_gain_dbi + b.extra_gain_dbi;
    let modem = radio.modem();
    let forward = direction(r.budget_ab.rx_level_dbm + gain, b, &modem)?;
    let reverse = direction(r.budget_ba.rx_level_dbm + gain, a, &modem)?;
    let (weaker, margin_db, class) = if reverse.margin_db < forward.margin_db {
        (WeakerDirection::Reverse, reverse.margin_db, reverse.class)
    } else {
        (WeakerDirection::Forward, forward.margin_db, forward.class)
    };
    Ok(PairReport {
        distance_km: r.distance_km,
        bearing_deg: r.site_a.azimuth_deg,
        line_of_sight: r.clearance.line_of_sight,
        fresnel60_clear: r.clearance.fresnel60_clear,
        worst_clearance_ratio: r.clearance.worst_ratio,
        model: r.model,
        path_loss_db: r.loss.total_db,
        forward,
        reverse,
        weaker,
        margin_db,
        class,
        warnings: r.warnings,
    })
}

/// Checks single links between sites, each given with extra antenna gain.
pub(crate) struct Linker<'a> {
    base: Project,
    radio: &'a RadioSettings,
    ds: &'a Dataset,
    lib: &'a AntennaLibrary,
}

impl<'a> Linker<'a> {
    pub fn new(project: &Project, radio: &'a RadioSettings, ds: &'a Dataset, lib: &'a AntennaLibrary) -> Self {
        Linker { base: base_project(project), radio, ds, lib }
    }

    /// Margin of the weaker direction, or `None` when the link cannot be worked out.
    pub fn margin_db(&self, a: (&Site, f64), b: (&Site, f64)) -> Option<f64> {
        let end =
            |(site, extra_gain_dbi)| End { site, extra_gain_dbi, sensitivity_dbm: None, noise: self.radio.noise(None) };
        evaluate(&self.base, self.radio, self.ds, self.lib, &end(a), &end(b)).ok().map(|r| r.margin_db)
    }
}

fn base_project(project: &Project) -> Project {
    let mut p = Project { sites: Vec::new(), links: Vec::new(), area: Vec::new(), ..project.clone() };
    p.coverage.legend.clear();
    p
}

pub(crate) struct Reporter<'a, F> {
    progress: &'a F,
    done: AtomicUsize,
    total: usize,
    message: &'static str,
}

impl<'a, F: Fn(Progress) + Send + Sync> Reporter<'a, F> {
    pub fn start(progress: &'a F, total: usize, message: &'static str) -> Self {
        let r = Reporter { progress, done: AtomicUsize::new(0), total, message };
        r.send(0);
        r
    }

    fn send(&self, done: usize) {
        (self.progress)(Progress {
            stage: "planner".into(),
            done,
            total: self.total,
            bytes: 0,
            message: format!("{} {done} of {}", self.message, self.total),
        });
    }

    pub fn tick(&self) {
        let done = self.done.fetch_add(1, Ordering::Relaxed) + 1;
        if done.is_multiple_of((self.total / 50).max(1)) {
            self.send(done);
        }
    }
}

/// Evaluate one candidate site against a list of known nodes.
pub fn reach(
    project: &Project,
    req: &ReachRequest,
    ds: &Dataset,
    lib: &AntennaLibrary,
    progress: impl Fn(Progress) + Send + Sync,
) -> anyhow::Result<ReachResult> {
    let site = project.site(&req.site_id).context("Choose a candidate site")?;
    req.radio.validate()?;
    validate_distance(req.max_distance_km)?;
    validate_site(site, lib, req.radio.frequency_mhz)?;
    let site_noise = req.radio.noise(req.site_noise_rise_db);
    site_noise.validate()?;
    if req.targets.len() > MAX_INPUT_TARGETS {
        bail!("Too many nodes: {} (limit {MAX_INPUT_TARGETS})", req.targets.len());
    }
    if terrain_problem(ds, site.lat, site.lon).is_some() {
        bail!("{} has no loaded terrain; fetch data again", site.name);
    }

    let mut counts = SkipCounts::default();
    let mut skipped: Vec<SkippedNode> = Vec::new();
    let mut skip = |t: &TargetNode, d: Option<f64>, reason: SkipReason, detail: Option<String>| {
        counts.add(reason);
        skipped.push(SkippedNode {
            id: t.id.clone(),
            name: t.name.clone(),
            distance_km: d.map(|d| d / 1000.0),
            position_approximate: t.position_approximate,
            reason,
            detail,
        });
    };

    let mut chosen: Vec<(f64, &TargetNode)> = Vec::new();
    for t in &req.targets {
        if !valid_position(t.lat, t.lon) {
            skip(t, None, SkipReason::InvalidData, None);
            continue;
        }
        let d = distance_m((site.lat, site.lon), (t.lat, t.lon));
        let reason = if d > req.max_distance_km * 1000.0 {
            Some(SkipReason::TooFar)
        } else if d < MIN_PATH_M {
            Some(SkipReason::TooClose)
        } else if !valid_radio_values(t.antenna_height_m, t.antenna_gain_dbi, t.tx_power_dbm)
            || t.rx_sensitivity_dbm.is_some_and(|s| !s.is_finite())
            || req.radio.noise(t.noise_rise_db).validate().is_err()
        {
            Some(SkipReason::InvalidData)
        } else {
            terrain_problem(ds, t.lat, t.lon)
        };
        match reason {
            Some(r) => skip(t, Some(d), r, None),
            None => chosen.push((d, t)),
        }
    }
    chosen.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (d, t) in chosen.split_off(chosen.len().min(MAX_EVALUATED_TARGETS)) {
        skip(t, Some(d), SkipReason::OverLimit, None);
    }

    let base = base_project(project);
    let candidate =
        End { site, extra_gain_dbi: 0.0, sensitivity_dbm: Some(site.rx_sensitivity_dbm), noise: site_noise };
    let reporter = Reporter::start(&progress, chosen.len(), "Checking nodes:");
    let results: Vec<_> = chosen
        .par_iter()
        .map(|(_, t)| {
            let target_site = t.as_site();
            let target = End {
                site: &target_site,
                extra_gain_dbi: t.antenna_gain_dbi,
                sensitivity_dbm: t.rx_sensitivity_dbm,
                noise: req.radio.noise(t.noise_rise_db),
            };
            let r = evaluate(&base, &req.radio, ds, lib, &candidate, &target);
            reporter.tick();
            r
        })
        .collect();

    let mut nodes = Vec::with_capacity(chosen.len());
    for ((d, t), r) in chosen.iter().zip(results) {
        match r {
            Ok(pair) => nodes.push(ReachedNode {
                id: t.id.clone(),
                name: t.name.clone(),
                lat: t.lat,
                lon: t.lon,
                position_approximate: t.position_approximate,
                assumed: t.assumed.clone(),
                pair,
            }),
            Err(e) => skip(t, Some(*d), SkipReason::Failed, Some(format!("{e:#}"))),
        }
    }
    nodes.sort_by(|a, b| b.pair.margin_db.total_cmp(&a.pair.margin_db));
    skipped.sort_by(|a, b| a.distance_km.unwrap_or(f64::INFINITY).total_cmp(&b.distance_km.unwrap_or(f64::INFINITY)));
    let skipped_truncated = skipped.len() > MAX_LISTED_SKIPS;
    skipped.truncate(MAX_LISTED_SKIPS);

    let mut warnings = Vec::new();
    if counts.over_limit > 0 {
        warnings.push(format!(
            "Only the nearest {MAX_EVALUATED_TARGETS} nodes were checked; {} more were in range",
            counts.over_limit
        ));
    }
    let no_terrain = counts.outside_terrain + counts.no_elevation;
    if no_terrain > 0 {
        warnings.push(format!("{no_terrain} nodes in range have no loaded terrain and were not checked"));
    }
    if counts.invalid_data + counts.failed > 0 {
        warnings.push(format!("{} nodes could not be evaluated", counts.invalid_data + counts.failed));
    }
    let approximate = nodes.iter().filter(|n| n.position_approximate).count();
    if approximate > 0 {
        warnings.push(format!("{approximate} nodes have approximate positions, so their results are rough"));
    }
    let count = |c: LinkClass| nodes.iter().filter(|n| n.pair.class == c).count();
    Ok(ReachResult {
        site_id: site.id.clone(),
        requested: req.targets.len(),
        evaluated: nodes.len(),
        clear: count(LinkClass::Clear),
        marginal: count(LinkClass::Marginal),
        no_link: count(LinkClass::NoLink),
        complete: counts.complete(),
        nodes,
        skipped_counts: counts,
        skipped,
        skipped_truncated,
        warnings,
    })
}

/// Connected groups of `n` nodes, ignoring `without`, largest first.
fn components(n: usize, edges: &[(usize, usize)], without: Option<usize>) -> Vec<Vec<usize>> {
    let mut seen = vec![false; n];
    if let Some(w) = without {
        seen[w] = true;
    }
    let mut out = Vec::new();
    for start in 0..n {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut group = vec![start];
        let mut i = 0;
        while i < group.len() {
            let u = group[i];
            i += 1;
            for &(a, b) in edges {
                let v = if a == u {
                    b
                } else if b == u {
                    a
                } else {
                    continue;
                };
                if !seen[v] {
                    seen[v] = true;
                    group.push(v);
                }
            }
        }
        group.sort_unstable();
        out.push(group);
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.len()));
    out
}

/// Evaluate every pair among a set of candidate sites.
pub fn mesh(
    project: &Project,
    req: &MeshRequest,
    ds: &Dataset,
    lib: &AntennaLibrary,
    progress: impl Fn(Progress) + Send + Sync,
) -> anyhow::Result<MeshResult> {
    req.radio.validate()?;
    validate_distance(req.max_distance_km)?;
    let sites: Vec<&Site> = if req.site_ids.is_empty() {
        project.sites.iter().collect()
    } else {
        req.site_ids
            .iter()
            .map(|id| project.site(id).with_context(|| format!("Unknown site '{id}'")))
            .collect::<anyhow::Result<_>>()?
    };
    if sites.len() < 2 {
        bail!("Choose at least two sites");
    }
    if sites.len() > MAX_MESH_SITES {
        bail!("Too many sites: {} (limit {MAX_MESH_SITES})", sites.len());
    }
    let mut ids = HashSet::new();
    let mut ends = Vec::with_capacity(sites.len());
    for s in &sites {
        if !ids.insert(s.id.as_str()) {
            bail!("Site '{}' is listed twice", s.id);
        }
        validate_site(s, lib, req.radio.frequency_mhz)?;
        let noise = req.radio.noise(req.site_noise_rise_db.get(&s.id).copied());
        noise.validate().with_context(|| s.name.clone())?;
        ends.push(End { site: s, extra_gain_dbi: 0.0, sensitivity_dbm: Some(s.rx_sensitivity_dbm), noise });
    }

    let all: Vec<(usize, usize)> = (0..sites.len()).flat_map(|i| (i + 1..sites.len()).map(move |j| (i, j))).collect();
    let base = base_project(project);
    let reporter = Reporter::start(&progress, all.len(), "Checking site pairs:");
    let results: Vec<(f64, Result<PairReport, Skip>)> = all
        .par_iter()
        .map(|&(i, j)| {
            let (a, b) = (sites[i], sites[j]);
            let d = distance_m((a.lat, a.lon), (b.lat, b.lon));
            let r = if d > req.max_distance_km * 1000.0 {
                Err((SkipReason::TooFar, None))
            } else if d < MIN_PATH_M {
                Err((SkipReason::TooClose, None))
            } else if let Some(p) = terrain_problem(ds, a.lat, a.lon).or(terrain_problem(ds, b.lat, b.lon)) {
                Err((p, None))
            } else {
                evaluate(&base, &req.radio, ds, lib, &ends[i], &ends[j])
                    .map_err(|e| (SkipReason::Failed, Some(format!("{e:#}"))))
            };
            reporter.tick();
            (d, r)
        })
        .collect();

    let mut counts = SkipCounts::default();
    let mut pairs = Vec::new();
    let mut skipped = Vec::new();
    let mut edges = Vec::new();
    for (&(i, j), (d, r)) in all.iter().zip(results) {
        let (site_a, site_b) = (sites[i].id.clone(), sites[j].id.clone());
        match r {
            Ok(pair) => {
                if pair.class != LinkClass::NoLink {
                    edges.push((i, j));
                }
                pairs.push(MeshPair { site_a, site_b, pair });
            }
            Err((reason, detail)) => {
                counts.add(reason);
                skipped.push(SkippedPair { site_a, site_b, distance_km: d / 1000.0, reason, detail });
            }
        }
    }

    let groups = components(sites.len(), &edges, None);
    let single_points_of_failure = (0..sites.len())
        .filter(|&i| {
            let isolated = !edges.iter().any(|&(a, b)| a == i || b == i);
            !isolated && components(sites.len(), &edges, Some(i)).len() > groups.len()
        })
        .map(|i| sites[i].id.clone())
        .collect();
    let mut warnings = Vec::new();
    if !counts.complete() {
        warnings.push(
            "Some pairs in range could not be evaluated, so groups and single points of failure may be wrong".into(),
        );
    }
    if counts.too_close > 0 {
        warnings
            .push(format!("{} site pairs are less than {MIN_PATH_M} m apart and were not linked", counts.too_close));
    }
    Ok(MeshResult {
        site_ids: sites.iter().map(|s| s.id.clone()).collect(),
        pairs,
        skipped,
        complete: counts.complete(),
        skipped_counts: counts,
        connected: groups.len() == 1,
        components: groups.into_iter().map(|g| g.into_iter().map(|i| sites[i].id.clone()).collect()).collect(),
        single_points_of_failure,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_and_cut_points() {
        // Chain 0-1-2 plus an isolated 3.
        let edges = [(0, 1), (1, 2)];
        assert_eq!(components(4, &edges, None), vec![vec![0, 1, 2], vec![3]]);
        assert_eq!(components(4, &edges, Some(1)).len(), 3);
        assert_eq!(components(4, &edges, Some(0)).len(), 2);
    }
}
