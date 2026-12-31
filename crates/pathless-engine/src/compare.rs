//! Additions to combined coverage: hearing, being heard or both, and what a
//! set of sites adds to the known nodes.

use std::time::Instant;

use pathless_data::{BBox, LatLon, Progress};
use serde::{Deserialize, Serialize};

use crate::antennas::AntennaLibrary;
use crate::coverage::{self, CoverageGrid, CoverageSummary, NetworkInfo, NetworkRequest};
use crate::dataset::Dataset;
use crate::lora;
use crate::planner::{RadioSettings, TargetNode};
use crate::project::{LegendEntry, Project, Site};
use crate::render;
use crate::spots::{COVERED, WATER};

const UNCOVERED: &str = "#6b6b6b";
const ADDED: &str = "#e69f00";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Direction {
    /// The person hears a node.
    #[default]
    Hear,
    /// A node hears the person.
    Heard,
    /// One and the same node hears the person and is heard.
    Both,
}

impl Direction {
    /// The power a node has to be given so that its level at the person's radio
    /// stands for this direction, `person_dbm` being the person's own power.
    ///
    /// Path loss, antenna gains and cable losses are the same both ways, so the
    /// two received levels differ by the two transmit powers alone. With equal
    /// noise at both ends, as the planner assumes, the lower level is the
    /// weaker direction.
    pub fn power_dbm(self, node_dbm: f64, person_dbm: f64) -> f64 {
        match self {
            Direction::Hear => node_dbm,
            Direction::Heard => person_dbm,
            Direction::Both => node_dbm.min(person_dbm),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    /// Level from which a place counts as covered.
    pub min_level_dbm: f64,
    pub before_pct: f64,
    pub after_pct: f64,
    pub before_km2: f64,
    pub after_km2: f64,
    /// Land in the area, which the shares are of.
    pub counted_km2: f64,
    pub uncovered_color: &'static str,
    pub covered_color: &'static str,
    pub added_color: &'static str,
}

/// What `added` contributes to the network of `nodes`, at a usable level of
/// `margin_db` above the weakest signal the radio decodes. The grid holds the
/// levels with everything in place; the image shows covered, newly covered and
/// uncovered land.
#[allow(clippy::too_many_arguments)]
pub fn compare(
    project: &Project,
    ds: &Dataset,
    lib: &AntennaLibrary,
    (area, max_cells): (BBox, usize),
    added: &[&Site],
    nodes: &[TargetNode],
    radio: &RadioSettings,
    margin_db: f64,
    progress: impl Fn(Progress) + Send + Sync,
) -> anyhow::Result<(CoverageGrid, CoverageSummary, NetworkInfo, Comparison)> {
    let started = Instant::now();
    let modem = radio.modem();
    let min_level_dbm = lora::noise_floor_dbm(&modem, &radio.noise(None))? + modem.min_snr_db()? + margin_db;
    let mut project = project.clone();
    let mut run = |sites: &[&Site], nodes: &[TargetNode]| {
        let request = NetworkRequest { area, max_cells, sites, nodes };
        let result = coverage::network(&project, ds, lib, &request, &progress)?;
        // Later runs get the same grid, or a coarser one if they need it.
        project.coverage.resolution_m = result.2.resolution_m;
        anyhow::Ok(result)
    };

    let mut before = if nodes.is_empty() { None } else { Some(run(&[], nodes)?) };
    let (mut grid, mut summary, mut info) = run(added, &[])?;
    if let Some(b) = &mut before {
        if (b.0.width, b.0.height) != (grid.width, grid.height) {
            *b = run(&[], nodes)?;
        }
        summary.warnings.splice(0..0, std::mem::take(&mut b.1.warnings));
        summary.warnings.dedup();
        info.used += b.2.used;
        info.skipped += b.2.skipped;
    }

    let mut classes = vec![f32::NAN; grid.values.len()];
    let (mut land, mut covered, mut new) = (0usize, 0usize, 0usize);
    for (i, class) in classes.iter_mut().enumerate() {
        let known = before.as_ref().map_or(f32::NAN, |b| b.0.values[i]);
        let was = f64::from(known) >= min_level_dbm;
        grid.values[i] = grid.values[i].max(known);
        let (x, y) = ((i % grid.width) as f64 + 0.5, (i / grid.width) as f64 + 0.5);
        let p = LatLon::new(grid.north - y * grid.dlat, grid.west + x * grid.dlon);
        if ds.landcover_at(p) == WATER || ds.elevation_at(p.lat, p.lon).is_none() {
            continue;
        }
        let is = f64::from(grid.values[i]) >= min_level_dbm;
        land += 1;
        covered += usize::from(was);
        new += usize::from(is && !was);
        *class = if was { 1.0 } else { f32::from(u8::from(is)) * 2.0 };
    }
    if land == 0 {
        anyhow::bail!("There is no land in this area");
    }
    if ds.landcover.is_none() {
        summary.warnings.push("Land cover is switched off, so open water counts as land".into());
    }

    let bands = [UNCOVERED, COVERED, ADDED].into_iter().enumerate();
    let bands: Vec<_> = bands.map(|(i, c)| LegendEntry { value: i as f64, color: c.into() }).collect();
    summary.image_data_url = render::coverage_png(&classes, grid.width, grid.height, &bands, true)?.0;
    let [west, south, east, north] = summary.bounds;
    let cell_km2 = BBox::new(west, south, east, north).area_km2() / classes.len() as f64;
    let share = |cells: usize| cells as f64 / land as f64 * 100.0;
    let comparison = Comparison {
        min_level_dbm,
        before_pct: share(covered),
        after_pct: share(covered + new),
        before_km2: covered as f64 * cell_km2,
        after_km2: (covered + new) as f64 * cell_km2,
        counted_km2: land as f64 * cell_km2,
        uncovered_color: UNCOVERED,
        covered_color: COVERED,
        added_color: ADDED,
    };
    summary.covered_pct = comparison.after_pct;
    summary.compute_ms = started.elapsed().as_millis();
    Ok((grid, summary, info, comparison))
}
