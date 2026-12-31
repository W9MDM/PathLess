//! Best places for new nodes: which spots in an area would cover the most of
//! what the known nodes leave uncovered. High ground is tried first in a coarse
//! pattern, then more closely around each winner. Later spots build on earlier
//! ones.

use std::time::Instant;

use anyhow::{bail, Context as _};
use pathless_data::{geodesy, BBox, LatLon, Progress};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::antennas::AntennaLibrary;
use crate::coverage::{self, grid_size, NetworkRequest, Paths, Scratch, BELOW_FREE_SPACE_DB};
use crate::dataset::Dataset;
use crate::lora;
use crate::planner::{Linker, RadioSettings, Reporter, TargetNode};
use crate::project::{LegendEntry, Project, Site};
use crate::render;

pub const MAX_SPOTS: usize = 5;
/// Places in the area where coverage is checked.
const CHECKED_CELLS: f64 = 5_000.0;
/// Blocks the area is split into; each offers one or two high points.
const BLOCKS: f64 = 200.0;
/// Nearest nodes a spot is tested against for a link.
const NEAREST_NODES: usize = 40;
/// A spot has to add at least this share of the counted places.
const MIN_GAIN: f64 = 0.0025;
const LISTED_LINKS: usize = 3;
pub(crate) const COVERED: &str = "#8fb8de";
const COLORS: [&str; MAX_SPOTS] = ["#e69f00", "#009e73", "#cc79a7", "#d55e00", "#f0e442"];
pub(crate) const WATER: u8 = 11;

/// The node to place. Cable loss is part of the gain.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewNode {
    pub antenna_height_m: f64,
    pub antenna_gain_dbi: f64,
    pub tx_power_dbm: f64,
}

pub struct SpotsRequest<'a> {
    pub area: BBox,
    pub sites: &'a [&'a Site],
    pub nodes: &'a [TargetNode],
    pub radio: &'a RadioSettings,
    pub new_node: NewNode,
    /// How many spots to look for.
    pub count: usize,
    /// Margin that counts as covered, and as linked, dB.
    pub margin_db: f64,
    /// Only count places with houses, shops or industry.
    pub built_up_only: bool,
    /// Only spots with a link to a known node or an earlier spot.
    pub must_connect: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotLink {
    pub name: String,
    pub distance_km: f64,
    /// Of the weaker direction.
    pub margin_db: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Spot {
    pub lat: f64,
    pub lon: f64,
    pub ground_m: f64,
    /// Share of the counted places this spot adds to those before it.
    pub added_pct: f64,
    pub added_km2: f64,
    /// Links to the nearest known nodes and earlier spots.
    pub links: usize,
    pub best_links: Vec<SpotLink>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotsResult {
    pub image_data_url: String,
    /// `[west, south, east, north]`.
    pub bounds: [f64; 4],
    pub compute_ms: u128,
    pub resolution_m: f64,
    pub min_level_dbm: f64,
    pub covered_before_pct: f64,
    pub covered_after_pct: f64,
    /// Known nodes and sites that were counted.
    pub used: usize,
    pub candidates: usize,
    pub covered_color: &'static str,
    pub colors: Vec<&'static str>,
    pub spots: Vec<Spot>,
    pub warnings: Vec<String>,
}

fn woodland(class: u8) -> bool {
    matches!(class, 41..=43 | 90)
}

fn built_up(class: u8) -> bool {
    matches!(class, 21..=24)
}

/// The highest point of each block, and the highest outside woodland when that
/// is somewhere else. Blocks of open water have none.
fn high_points(ds: &Dataset, area: &BBox, columns: usize, rows: usize) -> Vec<LatLon> {
    const STEPS: usize = 24;
    let (dx, dy) = (area.width_deg() / columns as f64, area.height_deg() / rows as f64);
    let highest = |points: &[(f64, u8, LatLon)], accept: fn(u8) -> bool| {
        points.iter().filter(|p| accept(p.1)).max_by(|a, b| a.0.total_cmp(&b.0)).map(|p| p.2)
    };
    (0..columns * rows)
        .into_par_iter()
        .flat_map_iter(|i| {
            let west = area.min_lon + (i % columns) as f64 * dx;
            let south = area.min_lat + (i / columns) as f64 * dy;
            let points: Vec<_> = (0..STEPS * STEPS)
                .filter_map(|j| {
                    let at = |k: usize| (k as f64 + 0.5) / STEPS as f64;
                    let p = LatLon::new(south + at(j / STEPS) * dy, west + at(j % STEPS) * dx);
                    Some((ds.elevation_at(p.lat, p.lon)?, ds.landcover_at(p), p))
                })
                .collect();
            let any = highest(&points, |c| c != WATER);
            let open = highest(&points, |c| c != WATER && !woodland(c));
            any.into_iter().chain(open.filter(|p| Some(*p) != any))
        })
        .collect()
}

/// A place a new node could go.
struct Candidate {
    at: LatLon,
    /// Uncovered cells it would cover.
    cells: Vec<u32>,
    linked: bool,
    /// Anchors that were tried for a link so far.
    tested: usize,
}

struct Search<'a> {
    request: &'a SpotsRequest<'a>,
    paths: Paths<'a>,
    lib: &'a AntennaLibrary,
    linker: Linker<'a>,
    radius_m: f64,
    min_level_dbm: f64,
    /// Counted places, by index into the grid.
    places: Vec<(u32, LatLon)>,
    covered: Vec<bool>,
    /// What a spot can link to: known nodes, sites and earlier spots.
    anchors: Vec<(Site, f64)>,
}

impl Search<'_> {
    fn new_node(&self, at: LatLon, name: String) -> (Site, f64) {
        let n = self.request.new_node;
        let node = TargetNode::at(name, at, n.antenna_height_m, n.antenna_gain_dbi, n.tx_power_dbm);
        (node.as_site(), n.antenna_gain_dbi)
    }

    /// `at` with the uncovered cells a node there would cover.
    fn candidate(&self, at: LatLon, s: &mut Scratch) -> Option<Candidate> {
        let cov = &self.paths.project.coverage;
        let rx_gain = cov.rx_gain_dbi - cov.rx_line_loss_db;
        let (site, gain) = self.new_node(at, String::new());
        let tx = self.paths.transmitter(&site, gain, self.lib).ok()?;
        let hears = |p: LatLon, s: &mut Scratch| {
            let d = geodesy::haversine_m(at, p);
            let best = tx.power_dbm - tx.model.fspl_db(d.max(1.0)) + BELOW_FREE_SPACE_DB + rx_gain;
            d <= self.radius_m
                && best >= self.min_level_dbm
                && (d < 1.0
                    || self
                        .paths
                        .evaluate(&tx, p, d, self.min_level_dbm - rx_gain, s)
                        .is_some_and(|(_, l)| l + rx_gain >= self.min_level_dbm))
        };
        let open = self.places.iter().filter(|(i, _)| !self.covered[*i as usize]);
        let cells = open.filter(|(_, p)| hears(*p, s)).map(|(i, _)| *i).collect();
        Some(Candidate { at, cells, linked: false, tested: 0 })
    }

    /// The nearest of `anchors` within range of `at`, with their distance.
    fn nearest<'b>(&self, at: LatLon, anchors: &'b [(Site, f64)]) -> Vec<(f64, &'b (Site, f64))> {
        let mut near: Vec<_> = anchors
            .iter()
            .map(|a| (geodesy::haversine_m(at, LatLon::new(a.0.lat, a.0.lon)), a))
            .filter(|(d, _)| *d <= self.radius_m)
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        near.truncate(NEAREST_NODES);
        near
    }

    /// The link from `from` to an anchor `d` metres away, if it is good enough.
    fn link(&self, from: &(Site, f64), d: f64, to: &(Site, f64)) -> Option<SpotLink> {
        // Two radios on one spot always hear each other.
        let margin_db =
            if d < 1.0 { f64::from(u8::MAX) } else { self.linker.margin_db((&from.0, from.1), (&to.0, to.1))? };
        let name = to.0.name.clone();
        (margin_db >= self.request.margin_db).then_some(SpotLink { name, distance_km: d / 1000.0, margin_db })
    }

    /// All links from a node at `at`, best first.
    fn links(&self, at: LatLon) -> Vec<SpotLink> {
        let from = self.new_node(at, String::new());
        let near = self.nearest(at, &self.anchors);
        let mut links: Vec<_> = near.par_iter().filter_map(|(d, to)| self.link(&from, *d, to)).collect();
        links.sort_by(|a, b| b.margin_db.total_cmp(&a.margin_db));
        links
    }

    /// The candidate that covers the most, among those allowed.
    fn best(&self, candidates: &mut [Candidate], at_least: usize) -> Option<usize> {
        let mut order: Vec<usize> = (0..candidates.len()).filter(|i| candidates[*i].cells.len() >= at_least).collect();
        order.sort_by_key(|i| std::cmp::Reverse(candidates[*i].cells.len()));
        if !self.request.must_connect {
            return order.first().copied();
        }
        // Links are slow to check, so a few candidates are tried at a time.
        for few in order.chunks(rayon::current_num_threads()) {
            let linked: Vec<bool> = few
                .par_iter()
                .map(|i| {
                    let c = &candidates[*i];
                    // Only anchors added since the last try can change the answer.
                    let from = self.new_node(c.at, String::new());
                    let mut near = self.nearest(c.at, &self.anchors[c.tested..]).into_iter();
                    c.linked || near.any(|(d, to)| self.link(&from, d, to).is_some())
                })
                .collect();
            for (i, linked) in few.iter().zip(&linked) {
                candidates[*i].linked = *linked;
                candidates[*i].tested = self.anchors.len();
            }
            if let Some(k) = linked.iter().position(|yes| *yes) {
                return Some(few[k]);
            }
        }
        None
    }
}

pub fn find(
    project: &Project,
    ds: &Dataset,
    lib: &AntennaLibrary,
    request: &SpotsRequest,
    progress: impl Fn(Progress) + Send + Sync,
) -> anyhow::Result<SpotsResult> {
    let started = Instant::now();
    let SpotsRequest { sites, nodes, radio, .. } = *request;
    if !(1..=MAX_SPOTS).contains(&request.count) {
        bail!("Look for 1 to {MAX_SPOTS} spots");
    }
    let modem = radio.modem();
    let min_level_dbm = lora::noise_floor_dbm(&modem, &radio.noise(None))? + modem.min_snr_db()? + request.margin_db;
    let area = request.area.intersection(&ds.dem.bbox()).context("This area is outside the loaded terrain")?;
    let mut project = project.clone();
    project.coverage.frequency_mhz = radio.frequency_mhz;
    project.coverage.polarization = radio.polarization;
    project.coverage.legend.clear();
    let resolution_m = (area.area_km2() * 1e6 / CHECKED_CELLS).sqrt().max(30.0);
    project.coverage.resolution_m = resolution_m;

    // What is covered now.
    let mut warnings = Vec::new();
    let (values, (width, height), used) = if sites.is_empty() && nodes.is_empty() {
        let (w, h) = grid_size(&area, resolution_m);
        (vec![f32::NAN; w * h], (w, h), 0)
    } else {
        let network = NetworkRequest { area, max_cells: usize::MAX, sites, nodes };
        let (grid, _, info) = coverage::network(&project, ds, lib, &network, &progress)?;
        if info.skipped > 0 {
            warnings.push(format!("{} nodes have no terrain data and were left out", info.skipped));
        }
        (grid.values, (grid.width, grid.height), info.used)
    };
    let (dlon, dlat) = (area.width_deg() / width as f64, area.height_deg() / height as f64);
    let covered: Vec<bool> = values.iter().map(|v| f64::from(*v) >= min_level_dbm).collect();
    if request.built_up_only && ds.landcover.is_none() {
        bail!("Built-up areas are only known when land cover is switched on");
    }
    let places: Vec<(u32, LatLon)> = (0..width * height)
        .filter_map(|i| {
            let (x, y) = ((i % width) as f64 + 0.5, (i / width) as f64 + 0.5);
            let p = LatLon::new(area.max_lat - y * dlat, area.min_lon + x * dlon);
            let class = ds.landcover_at(p);
            let counts = if request.built_up_only { built_up(class) } else { class != WATER };
            (counts && ds.elevation_at(p.lat, p.lon).is_some()).then_some((i as u32, p))
        })
        .collect();
    if places.is_empty() {
        bail!("There is nothing to cover here: no land, or no built-up area");
    }

    let known = nodes.iter().map(|n| (n.as_site(), n.antenna_gain_dbi));
    let anchors: Vec<_> = sites.iter().map(|s| ((*s).clone(), 0.0)).chain(known).collect();
    let mut search = Search {
        request,
        paths: Paths::new(&project, ds),
        lib,
        linker: Linker::new(&project, radio, ds, lib),
        radius_m: (project.coverage.max_radius_km * 1000.0).max(100.0),
        min_level_dbm,
        places,
        covered,
        anchors,
    };
    let total = search.places.len() as f64;
    let before = search.places.iter().filter(|(i, _)| search.covered[*i as usize]).count();
    let mut colored: Vec<f32> = vec![f32::NAN; values.len()];
    for (i, _) in search.places.iter().filter(|(i, _)| search.covered[*i as usize]) {
        colored[*i as usize] = 0.0;
    }

    // Blocks about as wide as they are high.
    let aspect = width as f64 / height as f64;
    let columns = ((BLOCKS * aspect).sqrt().round() as usize).clamp(1, BLOCKS as usize);
    let rows = ((BLOCKS / columns as f64).round() as usize).max(1);
    let points = high_points(ds, &area, columns, rows);
    let reporter = Reporter::start(&progress, points.len(), "Trying places:");
    let mut candidates: Vec<Candidate> = points
        .par_iter()
        .map_init(Scratch::default, |s, p| {
            let c = search.candidate(*p, s);
            reporter.tick();
            c
        })
        .flatten()
        .collect();
    let tried = candidates.len();

    let mut spots: Vec<Spot> = Vec::new();
    let worthwhile = (total * MIN_GAIN).ceil() as usize;
    let cell_km2 = area.area_km2() / (width * height) as f64;
    while spots.len() < request.count {
        let Some(first) = search.best(&mut candidates, worthwhile) else { break };
        // Look more closely around it.
        let mut winner = candidates.swap_remove(first);
        let (hx, hy) = (area.width_deg() / columns as f64 / 2.0, area.height_deg() / rows as f64 / 2.0);
        let c = winner.at;
        let around = BBox::new(c.lon - hx, c.lat - hy, c.lon + hx, c.lat + hy);
        if let Some(around) = around.intersection(&area) {
            let mut closer: Vec<Candidate> = high_points(ds, &around, 5, 5)
                .par_iter()
                .map_init(Scratch::default, |s, p| search.candidate(*p, s))
                .flatten()
                .collect();
            if let Some(i) = search.best(&mut closer, winner.cells.len() + 1) {
                winner = closer.swap_remove(i);
            }
        }

        let number = spots.len() + 1;
        let links = search.links(winner.at);
        for i in &winner.cells {
            search.covered[*i as usize] = true;
            colored[*i as usize] = number as f32;
        }
        spots.push(Spot {
            lat: winner.at.lat,
            lon: winner.at.lon,
            ground_m: ds.elevation_at(winner.at.lat, winner.at.lon).unwrap_or(0.0),
            added_pct: winner.cells.len() as f64 / total * 100.0,
            added_km2: winner.cells.len() as f64 * cell_km2,
            links: links.len(),
            best_links: links.into_iter().take(LISTED_LINKS).collect(),
        });
        search.anchors.push(search.new_node(winner.at, format!("Spot {number}")));
        for c in &mut candidates {
            c.cells.retain(|i| !search.covered[*i as usize]);
        }
    }
    if spots.len() < request.count {
        warnings.push(if spots.is_empty() {
            "No place was found that adds coverage. Try a higher antenna, a longer range or a lower margin".into()
        } else {
            format!("Only {} worthwhile places were found", spots.len())
        });
    }

    let after = search.places.iter().filter(|(i, _)| search.covered[*i as usize]).count();
    let bands = std::iter::once(COVERED).chain(COLORS).enumerate();
    let legend: Vec<_> = bands.map(|(i, c)| LegendEntry { value: i as f64, color: c.into() }).collect();
    let (image_data_url, _) = render::coverage_png(&colored, width, height, &legend, true)?;
    Ok(SpotsResult {
        image_data_url,
        bounds: [area.min_lon, area.min_lat, area.max_lon, area.max_lat],
        compute_ms: started.elapsed().as_millis(),
        resolution_m,
        min_level_dbm,
        covered_before_pct: before as f64 / total * 100.0,
        covered_after_pct: after as f64 / total * 100.0,
        used,
        candidates: tried,
        covered_color: COVERED,
        colors: COLORS[..spots.len()].to_vec(),
        spots,
        warnings,
    })
}
