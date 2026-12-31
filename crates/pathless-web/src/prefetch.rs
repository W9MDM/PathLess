//! Fill the tile cache for the whole region ahead of time.

use std::sync::Arc;

use anyhow::bail;
use pathless_data::{DataKind, DataManager, DemResolution, TilePlan, TileRequest, DEFAULT_CONCURRENCY};
use pathless_engine::dataset::dem_resolution;
use pathless_engine::project::DemChoice;
use tokio::task::JoinSet;

use crate::settings::Settings;

/// Stop when the data service is clearly down instead of trying every tile.
const MAX_FAILURES_IN_A_ROW: usize = 10;
const MB: f64 = 1e6;

pub struct Plan {
    pub resolution: DemResolution,
    pub elevation: TilePlan,
    pub landcover: TilePlan,
    /// Measured heights and building outlines, unless they are switched off.
    pub state: Option<[TilePlan; 2]>,
}

/// The most the tiles can take on disk: their uncompressed size. The state's tiles are
/// rounded, and take about 1.2 bytes a cell for heights and 0.4 for buildings at most.
fn disk_bytes(tiles: &[TileRequest]) -> u64 {
    let size = |t: &TileRequest| match t.kind {
        DataKind::Elevation => 4,
        DataKind::Surface => 2,
        DataKind::LandCover | DataKind::Buildings => 1,
    };
    tiles.iter().map(|t| u64::from(t.width) * u64::from(t.height) * size(t)).sum()
}

impl Plan {
    pub fn new(dm: &DataManager, settings: &Settings, choice: DemChoice) -> anyhow::Result<Plan> {
        if !settings.region.enabled {
            bail!("The region limit is off, so there is no region to prefetch. Turn it on in the admin page");
        }
        let area = settings.region.outer();
        let resolution = dem_resolution(choice);
        let state = settings
            .surface_enabled
            .then(|| [dm.plan_surface(&area, resolution), dm.plan_buildings(&area, resolution)]);
        let (elevation, landcover) = (dm.plan_elevation(&area, resolution), dm.plan_landcover(&area));
        Ok(Plan { resolution, elevation, landcover, state })
    }

    pub fn disk_mb(&self) -> f64 {
        let plans = [&self.elevation, &self.landcover].into_iter().chain(self.state.iter().flatten());
        plans.map(|p| disk_bytes(&p.tiles)).sum::<u64>() as f64 / MB
    }

    pub fn describe(&self, settings: &Settings) -> String {
        let line = |name: &str, p: &TilePlan| {
            format!(
                "{name}: {} tiles, {} cached, {} to download, about {:.0} MB of downloads, at most {:.0} MB on disk",
                p.tiles.len(),
                p.cached,
                p.to_download,
                p.estimated_bytes as f64 / MB,
                disk_bytes(&p.tiles) as f64 / MB
            )
        };
        let r = &settings.region;
        let mut lines = vec![
            format!("Region: {} plus {} km", r.name, r.buffer_km),
            line(&format!("Elevation ({})", self.resolution.id()), &self.elevation),
            line("Land cover", &self.landcover),
        ];
        if let Some([heights, buildings]) = &self.state {
            lines.push(line("Measured heights", heights));
            lines.push(line("Buildings", buildings));
        }
        let (most, limit) = (self.disk_mb(), settings.max_cache_mb);
        lines.push(format!("Total: at most {most:.0} MB on disk; the cache limit is {limit} MB"));
        lines.join("\n")
    }
}

/// Download every missing tile. Tiles are saved one by one, so a stopped run
/// continues where it left off.
pub async fn run(dm: &DataManager, settings: &Settings, plan: Plan) -> anyhow::Result<()> {
    if plan.disk_mb() > settings.max_cache_mb as f64 {
        bail!(
            "The tiles could need {:.0} MB and the server trims its cache to {} MB. Raise the cache limit first",
            plan.disk_mb(),
            settings.max_cache_mb
        );
    }
    let resolution = plan.resolution;
    let state = plan.state.into_iter().flatten().flat_map(|p| p.tiles);
    let missing: Vec<TileRequest> =
        plan.elevation.tiles.into_iter().chain(plan.landcover.tiles).chain(state).filter(|t| !t.cached).collect();
    let total = missing.len();
    let mut waiting = missing.into_iter();
    let dm = Arc::new(dm.clone());
    let mut running = JoinSet::new();
    let (mut done, mut failed, mut in_a_row) = (0usize, 0usize, 0usize);
    let mut told_to_wait = false;
    loop {
        while running.len() < DEFAULT_CONCURRENCY && in_a_row < MAX_FAILURES_IN_A_ROW && !told_to_wait {
            let Some(t) = waiting.next() else { break };
            let dm = dm.clone();
            running.spawn(async move {
                match t.kind {
                    DataKind::Surface | DataKind::Buildings => dm.cache_state_tile(&t).await,
                    DataKind::Elevation => dm.fetch_elevation(&t.bbox, resolution, |_| {}).await.map(|_| ()),
                    DataKind::LandCover => dm.fetch_landcover(&t.bbox, |_| {}).await.map(|_| ()),
                }
            });
        }
        let Some(result) = running.join_next().await else { break };
        match result? {
            Ok(()) => {
                done += 1;
                in_a_row = 0;
            }
            Err(e) => {
                failed += 1;
                in_a_row += 1;
                told_to_wait |= matches!(e, pathless_data::Error::RateLimited(_));
                eprintln!("tile failed: {e}");
            }
        }
        if (done + failed).is_multiple_of(25) {
            println!("{done} of {total} tiles done, {failed} failed");
        }
    }
    println!("{done} of {total} tiles done, {failed} failed");
    if done < total {
        bail!("{} tiles are still missing. Run the same command again to continue", total - done);
    }
    Ok(())
}
