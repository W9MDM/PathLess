//! Area coverage: for every grid cell inside the study area, extract the
//! terrain (+ clutter) profile from the transmitter and evaluate the path
//! model, antenna pattern and link budget. Cells run in parallel with rayon.
//! [`run`] maps one site; [`network`] maps the strongest of many transmitters.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{bail, Context as _};
use pathless_data::{geodesy, profile, BBox, LatLon, Progress};
use pathless_rf::antenna::{AntennaPattern, InterpolationMethod};
use rayon::prelude::*;
use serde::Serialize;

use crate::antennas::AntennaLibrary;
use crate::clutter;
use crate::dataset::{area_polygon, Dataset};
use crate::link::{clutter_along, terminal_loss};
use crate::planner::TargetNode;
use crate::project::{CoverageOutput, CoverageSettings, LegendEntry, Project, Site};
use crate::propagation::{choose_method, elevation_angle_deg, Method, PathModel};
use crate::render;
use crate::surface::{self, Obstacle};

/// Upper bound on grid cells; finer requests are coarsened with a warning.
const MAX_CELLS: usize = 4_000_000;
/// Upper bound on profile points per cell (longer paths use a coarser step).
const MAX_PROFILE_POINTS: usize = 800;
const M_PER_DEG_LAT: f64 = 111_320.0;

/// The computed grid, kept by the app for hover read-outs.
#[derive(Debug, Clone)]
pub struct CoverageGrid {
    pub values: Vec<f32>,
    pub width: usize,
    pub height: usize,
    pub west: f64,
    pub north: f64,
    pub dlon: f64,
    pub dlat: f64,
}

impl CoverageGrid {
    pub fn value_at(&self, lat: f64, lon: f64) -> Option<f64> {
        let x = ((lon - self.west) / self.dlon).floor();
        let y = ((self.north - lat) / self.dlat).floor();
        if x < 0.0 || y < 0.0 || x >= self.width as f64 || y >= self.height as f64 {
            return None;
        }
        let v = self.values[y as usize * self.width + x as usize];
        v.is_finite().then_some(v as f64)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageSummary {
    pub image_data_url: String,
    /// `[west, south, east, north]`.
    pub bounds: [f64; 4],
    pub width: usize,
    pub height: usize,
    pub compute_ms: u128,
    pub covered_pct: f64,
    pub model: String,
    pub output: CoverageOutput,
    pub unit: &'static str,
    pub legend: Vec<LegendEntry>,
    pub site_id: String,
    pub frequency_mhz: f64,
    pub warnings: Vec<String>,
}

/// Ray-casting point-in-polygon on lon/lat.
fn in_polygon(poly: &[LatLon], p: LatLon) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.lat > p.lat) != (b.lat > p.lat) && p.lon < (b.lon - a.lon) * (p.lat - a.lat) / (b.lat - a.lat) + a.lon {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[derive(Default)]
pub(crate) struct Scratch {
    terrain: Vec<f64>,
    clutter: Vec<f64>,
    classes: Vec<u8>,
    obstacles: Vec<Obstacle>,
    heights: Vec<f64>,
    distances: Vec<f64>,
    profile: clutter::ProfileScratch,
}

/// One transmitting station with everything that is the same for every cell.
pub(crate) struct Transmitter {
    at: LatLon,
    height_m: f64,
    amsl_m: f64,
    terminal_db: f64,
    /// Power into the antenna, plus any gain on top of the pattern.
    pub power_dbm: f64,
    pattern: AntennaPattern,
    azimuth_deg: f64,
    downtilt_deg: f64,
    pub model: PathModel,
}

impl Transmitter {
    /// More than an isotropic antenna `d` metres away can receive without clutter.
    fn best_dbm(&self, d: f64) -> f64 {
        self.power_dbm + self.pattern.gain_dbi - self.model.fspl_db(d) + BELOW_FREE_SPACE_DB
    }
}

/// What every path in one run has in common.
pub(crate) struct Paths<'a> {
    pub project: &'a Project,
    ds: &'a Dataset,
    method: Method,
    itu_clutter: bool,
}

impl<'a> Paths<'a> {
    pub fn new(project: &'a Project, ds: &'a Dataset) -> Self {
        let f = project.coverage.frequency_mhz;
        let method = choose_method(project.env.model, f, false);
        Paths { project, ds, method, itu_clutter: clutter::uses_itu(&project.env, method, f) }
    }

    pub fn transmitter(&self, site: &Site, extra_gain_dbi: f64, lib: &AntennaLibrary) -> anyhow::Result<Transmitter> {
        let (project, ds) = (self.project, self.ds);
        let cov = &project.coverage;
        let f = cov.frequency_mhz;
        let at = LatLon::new(site.lat, site.lon);
        let height_m = site.antenna_height_m;
        Ok(Transmitter {
            at,
            height_m,
            amsl_m: ds.elevation_at(site.lat, site.lon).unwrap_or(0.0) + height_m,
            terminal_db: terminal_loss(project, ds.landcover_at(at), height_m, f),
            power_dbm: site.tx_power_dbm - site.line_loss_db - site.other_loss_db + extra_gain_dbi,
            pattern: lib.pattern(site.antenna_id.as_deref(), f)?,
            azimuth_deg: site.azimuth_deg,
            downtilt_deg: site.downtilt_deg,
            model: PathModel::new(&project.env, self.method, f, cov.polarization, height_m, cov.rx_height_m),
        })
    }

    /// Path loss to `p`, `d` metres away, and the level an isotropic antenna
    /// would receive there. Stops early with `None` once the level cannot
    /// exceed `beat_dbm`.
    pub fn evaluate(&self, tx: &Transmitter, p: LatLon, d: f64, beat_dbm: f64, s: &mut Scratch) -> Option<(f64, f64)> {
        let (project, ds) = (self.project, self.ds);
        let cov = &project.coverage;
        let n = ((d / ds.resolution.approx_pixel_m()).ceil() as usize + 1).clamp(2, MAX_PROFILE_POINTS);
        let info = profile::terrain_profile_n_into(&mut s.terrain, &ds.dem, tx.at, p, n);
        if info.all_nodata {
            return None;
        }
        let step = info.step_m;
        clutter_along(project, ds, tx.at, p, n, step, &mut s.classes, &mut s.clutter);
        let rx_amsl = s.terrain[n - 1] + cov.rx_height_m;
        let path_loss = if self.itu_clutter {
            surface::along(project, ds, tx.at, p, n, &s.classes, &mut s.obstacles);
            let h = (tx.height_m, cov.rx_height_m);
            let give_up_db = tx.best_dbm(d) - beat_dbm;
            let c = clutter::itu_clutter_loss(
                &project.env,
                &tx.model,
                &s.terrain,
                &s.classes,
                &s.obstacles,
                step,
                h,
                give_up_db,
                &mut s.profile,
            );
            let clutter_db = c.end_a_db + c.end_b_db + c.woodland_db + c.building_db;
            if clutter_db >= give_up_db {
                return None;
            }
            let raised = tx.model.with_heights(c.height_a_m, c.height_b_m);
            raised.loss(&s.terrain, &[], step, tx.amsl_m, rx_amsl)?.total_db + clutter_db
        } else {
            s.heights.clear();
            s.heights.extend(s.terrain.iter().zip(&s.clutter).map(|(t, c)| t + c));
            if self.method == Method::Microwave {
                s.distances.clear();
                s.distances.extend((0..n).map(|i| i as f64 * step));
            }
            let rx_class = s.classes.get(n - 1).copied().unwrap_or(0);
            let rx_terminal = terminal_loss(project, rx_class, cov.rx_height_m, cov.frequency_mhz);
            let loss = tx.model.loss(&s.heights, &s.distances, step, tx.amsl_m, rx_amsl)?;
            loss.total_db + tx.terminal_db + rx_terminal
        };
        let az = geodesy::initial_bearing_deg(tx.at, p);
        let el = elevation_angle_deg(tx.amsl_m, rx_amsl, d, tx.model.k_factor);
        let g_tx = tx.pattern.gain_toward(tx.azimuth_deg, tx.downtilt_deg, az, el, InterpolationMethod::Weighted);
        Some((path_loss, tx.power_dbm + g_tx - path_loss))
    }
}

/// The model's name and a warning about gaps, from the share of the map's cells
/// that have measured heights.
fn describe_model(paths: &Paths, region: &BBox, width: usize, height: usize) -> (String, Option<String>) {
    let label = paths.method.label();
    let Some(s) = surface::wanted(paths.project, paths.ds).filter(|_| paths.itu_clutter) else {
        return (label.into(), None);
    };
    let (dlat, dlon) = (region.height_deg() / height as f64, region.width_deg() / width as f64);
    let measured = |y: usize, x: usize| {
        let p = LatLon::new(region.max_lat - (y as f64 + 0.5) * dlat, region.min_lon + (x as f64 + 0.5) * dlon);
        s.height_m.sample_nearest(p).is_some_and(f32::is_finite)
    };
    let count: usize = (0..height).into_par_iter().map(|y| (0..width).filter(|&x| measured(y, x)).count()).sum();
    if count == 0 {
        return (label.into(), None);
    }
    let share = count as f64 / (width * height) as f64;
    (format!("{label}{}", surface::MEASURED), surface::gap_note(share, "area"))
}

fn check_frequency(cov: &CoverageSettings) -> anyhow::Result<f64> {
    let f = cov.frequency_mhz;
    if f.is_nan() || f <= 0.0 {
        bail!("Set a coverage frequency");
    }
    Ok(f)
}

fn antenna_warning(site: &Site, lib: &AntennaLibrary, f: f64) -> Option<String> {
    let spec = site.antenna_id.as_deref().and_then(|id| lib.spec(id)).filter(|s| !s.covers(f))?;
    Some(format!("Antenna '{}' is specified for {:.0} to {:.0} MHz", spec.name, spec.min_mhz, spec.max_mhz))
}

/// Reports a finished row, about fifty times a run.
struct Rows<P> {
    progress: P,
    done: AtomicUsize,
    total: usize,
}

impl<P: Fn(Progress)> Rows<P> {
    fn start(progress: P, total: usize) -> Self {
        let rows = Rows { progress, done: AtomicUsize::new(0), total };
        rows.send(0, "Computing coverage…".into());
        rows
    }

    fn send(&self, done: usize, message: String) {
        (self.progress)(Progress { stage: "coverage".into(), done, total: self.total, bytes: 0, message });
    }

    fn tick(&self) {
        let c = self.done.fetch_add(1, Ordering::Relaxed) + 1;
        if c.is_multiple_of((self.total / 50).max(1)) {
            self.send(c, format!("Computing coverage… row {c} of {}", self.total));
        }
    }
}

/// Columns and rows of `res_m` cells that fill `region`.
pub(crate) fn grid_size(region: &BBox, res_m: f64) -> (usize, usize) {
    let w = region.width_deg() * M_PER_DEG_LAT * region.center().lat.to_radians().cos() / res_m;
    let h = region.height_deg() * M_PER_DEG_LAT / res_m;
    ((w.ceil() as usize).max(1), (h.ceil() as usize).max(1))
}

pub fn run(
    project: &Project,
    ds: &Dataset,
    lib: &AntennaLibrary,
    progress: impl Fn(Progress) + Send + Sync,
) -> anyhow::Result<(CoverageGrid, CoverageSummary)> {
    let started = Instant::now();
    let cov = &project.coverage;
    let site_id = cov.site_id.as_deref().context("Choose a transmitting site")?;
    let site = project.site(site_id).context("Coverage site not found")?;
    let f = check_frequency(cov)?;
    let tx = LatLon::new(site.lat, site.lon);
    if !ds.contains(tx) {
        bail!("{} is outside the loaded terrain — fetch data again", site.name);
    }
    let mut warnings = Vec::new();

    // Region: polygon (if any) ∩ radius circle ∩ loaded data.
    let radius_m = (cov.max_radius_km * 1000.0).max(100.0);
    let poly = area_polygon(project);
    let use_poly = poly.len() >= 3;
    let circle = BBox::from_polygon(&[0.0, 90.0, 180.0, 270.0].map(|b| geodesy::destination(tx, b, radius_m)))
        .context("Invalid radius")?;
    let mut region = circle.intersection(&ds.dem.bbox()).context("Coverage area is outside the loaded terrain")?;
    if use_poly {
        let pb = BBox::from_polygon(&poly).context("Invalid study polygon")?;
        region = region.intersection(&pb).context("The coverage radius does not reach the study area")?;
    }

    // Grid.
    let mut res_m = cov.resolution_m.max(ds.resolution.approx_pixel_m() * 0.5).max(1.0);
    let (mut width, mut height) = grid_size(&region, res_m);
    if width * height > MAX_CELLS {
        res_m *= ((width * height) as f64 / MAX_CELLS as f64).sqrt();
        (width, height) = grid_size(&region, res_m);
        warnings.push(format!("Grid coarsened to {res_m:.0} m to stay under {} M cells", MAX_CELLS / 1_000_000));
    }
    let dlon = (region.max_lon - region.min_lon) / width as f64;
    let dlat = (region.max_lat - region.min_lat) / height as f64;

    let paths = Paths::new(project, ds);
    let from = paths.transmitter(site, 0.0, lib)?;
    warnings.extend(antenna_warning(site, lib, f));
    let rows = Rows::start(progress, height);

    let mut values = vec![f32::NAN; width * height];
    values.par_chunks_mut(width).enumerate().for_each_init(Scratch::default, |s, (y, row)| {
        let lat = region.max_lat - (y as f64 + 0.5) * dlat;
        for (x, out) in row.iter_mut().enumerate() {
            let p = LatLon::new(lat, region.min_lon + (x as f64 + 0.5) * dlon);
            if use_poly && !in_polygon(&poly, p) {
                continue;
            }
            let d = geodesy::haversine_m(tx, p);
            if d > radius_m || d < 1.0 {
                continue;
            }
            let Some((path_loss, iso_rx)) = paths.evaluate(&from, p, d, f64::NEG_INFINITY, s) else {
                continue;
            };
            *out = match cov.output {
                CoverageOutput::RxDbm => iso_rx + cov.rx_gain_dbi - cov.rx_line_loss_db,
                CoverageOutput::FieldDbuvm => pathless_rf::budget::field_strength_dbuv_m_from_dbm(iso_rx, f, 0.0),
                CoverageOutput::PathLossDb => path_loss,
            } as f32;
        }
        rows.tick();
    });

    let higher_is_better = cov.output != CoverageOutput::PathLossDb;
    let (image_data_url, covered) = render::coverage_png(&values, width, height, &cov.legend, higher_is_better)?;
    let (model, gaps) = describe_model(&paths, &region, width, height);
    warnings.extend(gaps);
    let grid = CoverageGrid { values, width, height, west: region.min_lon, north: region.max_lat, dlon, dlat };
    let summary = CoverageSummary {
        image_data_url,
        bounds: [region.min_lon, region.min_lat, region.max_lon, region.max_lat],
        width,
        height,
        compute_ms: started.elapsed().as_millis(),
        covered_pct: covered * 100.0,
        model,
        output: cov.output,
        unit: cov.output.unit(),
        legend: cov.legend.clone(),
        site_id: site.id.clone(),
        frequency_mhz: f,
        warnings,
    };
    Ok((grid, summary))
}

/// Paths [`network`] works out at most; a larger job gets a coarser grid.
const MAX_NETWORK_PATHS: f64 = 6_000_000.0;
/// How far the models can come out below free-space loss, dB, with some to spare.
pub(crate) const BELOW_FREE_SPACE_DB: f64 = 6.0;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInfo {
    /// Transmitters that were used.
    pub used: usize,
    /// Transmitters without loaded terrain, or with values that cannot be used.
    pub skipped: usize,
    /// Size of a grid cell, m.
    pub resolution_m: f64,
}

/// Where to map, and everything that transmits there.
pub struct NetworkRequest<'a> {
    pub area: BBox,
    /// Largest grid to work out; a finer one is made coarser.
    pub max_cells: usize,
    pub sites: &'a [&'a Site],
    pub nodes: &'a [TargetNode],
}

/// The strongest received level in the area from any of the transmitters, each
/// followed out to the coverage radius. Uses the receiver, frequency,
/// resolution and legend of `project.coverage`; the output is always dBm.
pub fn network(
    project: &Project,
    ds: &Dataset,
    lib: &AntennaLibrary,
    request: &NetworkRequest,
    progress: impl Fn(Progress) + Send + Sync,
) -> anyhow::Result<(CoverageGrid, CoverageSummary, NetworkInfo)> {
    let started = Instant::now();
    let NetworkRequest { area, max_cells, sites, nodes } = *request;
    let cov = &project.coverage;
    let f = check_frequency(cov)?;
    let radius_m = (cov.max_radius_km * 1000.0).max(100.0);
    let region = area.intersection(&ds.dem.bbox()).context("Coverage area is outside the loaded terrain")?;
    let paths = Paths::new(project, ds);
    let mut warnings = Vec::new();

    let known: Vec<Site> = nodes.iter().map(TargetNode::as_site).collect();
    let all = sites.iter().map(|s| (*s, 0.0)).chain(known.iter().zip(nodes).map(|(s, n)| (s, n.antenna_gain_dbi)));
    let mut from = Vec::with_capacity(sites.len() + nodes.len());
    for (site, extra_gain_dbi) in all {
        let usable = [site.antenna_height_m, site.tx_power_dbm, extra_gain_dbi].iter().all(|v| v.is_finite())
            && ds.contains(LatLon::new(site.lat, site.lon))
            && ds.elevation_at(site.lat, site.lon).is_some();
        if usable {
            from.push(paths.transmitter(site, extra_gain_dbi, lib)?);
            warnings.extend(antenna_warning(site, lib, f));
        }
    }
    warnings.dedup();
    let skipped = sites.len() + nodes.len() - from.len();
    if from.is_empty() {
        bail!("No nodes with terrain data are near this area");
    }

    // Paths at 1 m cells: how much of each transmitter's circle is in the area.
    let box_m2 =
        |b: &BBox| b.width_deg() * b.height_deg() * M_PER_DEG_LAT * M_PER_DEG_LAT * b.center().lat.to_radians().cos();
    let reach_m2: f64 = from
        .iter()
        .filter_map(|t| BBox::from_polygon(&[t.at])?.expand_m(radius_m).intersection(&region))
        .map(|b| box_m2(&b).min(std::f64::consts::PI * radius_m * radius_m))
        .sum();
    let asked_m = cov.resolution_m.max(ds.resolution.approx_pixel_m() * 0.5).max(1.0);
    let coarsest_needed =
        (reach_m2 / MAX_NETWORK_PATHS).max(box_m2(&region) / max_cells.clamp(1, MAX_CELLS) as f64).sqrt();
    let resolution_m = asked_m.max(coarsest_needed.ceil());
    if resolution_m > asked_m {
        warnings.push(format!(
            "Grid cells are {resolution_m:.0} m instead of {asked_m:.0} m, because of the size of the area and the number of nodes"
        ));
    }
    let (width, height) = grid_size(&region, resolution_m);
    let dlon = region.width_deg() / width as f64;
    let dlat = region.height_deg() / height as f64;
    let rx_gain = cov.rx_gain_dbi - cov.rx_line_loss_db;
    let rows = Rows::start(progress, height);

    let mut values = vec![f32::NAN; width * height];
    values.par_chunks_mut(width).enumerate().for_each_init(
        || (Scratch::default(), Vec::new()),
        |(s, near), (y, row)| {
            let lat = region.max_lat - (y as f64 + 0.5) * dlat;
            for (x, out) in row.iter_mut().enumerate() {
                let p = LatLon::new(lat, region.min_lon + (x as f64 + 0.5) * dlon);
                near.clear();
                near.extend(from.iter().filter_map(|t| {
                    // A cheap look at latitude first: most are too far away.
                    if (t.at.lat - lat).abs() * M_PER_DEG_LAT > radius_m * 1.01 {
                        return None;
                    }
                    let d = geodesy::haversine_m(t.at, p);
                    let best = t.best_dbm(d);
                    (d <= radius_m && d >= 1.0).then_some((best, d, t))
                }));
                near.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
                let mut strongest = f64::NEG_INFINITY;
                for (best, d, t) in near.iter() {
                    // Nothing further down the list can beat what was found.
                    if *best <= strongest {
                        break;
                    }
                    if let Some((_, level)) = paths.evaluate(t, p, *d, strongest, s) {
                        strongest = strongest.max(level);
                    }
                }
                if strongest.is_finite() {
                    *out = (strongest + rx_gain) as f32;
                }
            }
            rows.tick();
        },
    );

    let reached = values.iter().filter(|v| v.is_finite()).count() as f64 / values.len() as f64;
    let (image_data_url, covered) = render::coverage_png(&values, width, height, &cov.legend, true)?;
    let (model, gaps) = describe_model(&paths, &region, width, height);
    warnings.extend(gaps);
    let grid = CoverageGrid { values, width, height, west: region.min_lon, north: region.max_lat, dlon, dlat };
    let summary = CoverageSummary {
        image_data_url,
        bounds: [region.min_lon, region.min_lat, region.max_lon, region.max_lat],
        width,
        height,
        compute_ms: started.elapsed().as_millis(),
        // Of the whole area, so places out of range of every node count as gaps.
        covered_pct: covered * reached * 100.0,
        model,
        output: CoverageOutput::RxDbm,
        unit: CoverageOutput::RxDbm.unit(),
        legend: cov.legend.clone(),
        site_id: String::new(),
        frequency_mhz: f,
        warnings,
    };
    Ok((grid, summary, NetworkInfo { used: from.len(), skipped, resolution_m }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_in_polygon() {
        let sq = [LatLon::new(0.0, 0.0), LatLon::new(0.0, 1.0), LatLon::new(1.0, 1.0), LatLon::new(1.0, 0.0)];
        assert!(in_polygon(&sq, LatLon::new(0.5, 0.5)));
        assert!(!in_polygon(&sq, LatLon::new(1.5, 0.5)));
    }
}
