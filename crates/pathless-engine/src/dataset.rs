//! Terrain + clutter loaded for a project: works out the data area from the
//! study polygon and sites, plans tiles, fetches and holds the mosaics.

use pathless_data::{BBox, DataManager, DemResolution, LatLon, Progress, Raster, TilePlan};
use serde::Serialize;

use crate::project::{DemChoice, Project};

/// Padding around the study area / sites so profiles near the edge stay inside data.
const AREA_PAD_M: f64 = 1_000.0;

pub fn dem_resolution(c: DemChoice) -> DemResolution {
    match c {
        DemChoice::ArcSec1 => DemResolution::ArcSec1,
        DemChoice::ArcSecThird => DemResolution::ArcSecThird,
        DemChoice::ArcSecNinth => DemResolution::ArcSecNinth,
        DemChoice::Meter1 => DemResolution::Meter1,
    }
}

/// Polygon to `LatLon` vertices.
pub fn area_polygon(project: &Project) -> Vec<LatLon> {
    project.area.iter().map(|p| LatLon::new(p[1], p[0])).collect()
}

/// Bounding box of everything that needs terrain: the study polygon, every
/// site, and — when no polygon is drawn — the coverage radius around the
/// coverage site.
pub fn data_area(project: &Project) -> anyhow::Result<BBox> {
    let mut pts = area_polygon(project);
    for s in &project.sites {
        pts.push(LatLon::new(s.lat, s.lon));
    }
    if project.area.len() < 3 {
        if let Some(s) = project.coverage.site_id.as_deref().and_then(|id| project.site(id)) {
            let r = project.coverage.max_radius_km * 1000.0;
            for brg in [0.0, 90.0, 180.0, 270.0] {
                pts.push(pathless_data::geodesy::destination(LatLon::new(s.lat, s.lon), brg, r));
            }
        }
    }
    let bbox = BBox::from_polygon(&pts).ok_or_else(|| anyhow::anyhow!("Draw a study area or add sites first"))?;
    Ok(bbox.expand_m(AREA_PAD_M))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanSummary {
    pub tile_count: usize,
    pub cached: usize,
    pub to_download: usize,
    pub total_pixels: u64,
    pub estimated_bytes: u64,
    pub mosaic_width: usize,
    pub mosaic_height: usize,
}

impl From<&TilePlan> for PlanSummary {
    fn from(p: &TilePlan) -> Self {
        PlanSummary {
            tile_count: p.tiles.len(),
            cached: p.cached,
            to_download: p.to_download,
            total_pixels: p.total_pixels,
            estimated_bytes: p.estimated_bytes,
            mosaic_width: p.mosaic_width,
            mosaic_height: p.mosaic_height,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataPlan {
    pub bbox: BBox,
    pub area_km2: f64,
    pub elevation: PlanSummary,
    pub landcover: Option<PlanSummary>,
    /// Measured heights; `None` when switched off or outside Indiana.
    pub surface: Option<PlanSummary>,
    pub buildings: Option<PlanSummary>,
    pub warnings: Vec<String>,
}

pub fn plan(dm: &DataManager, project: &Project) -> anyhow::Result<DataPlan> {
    Ok(plan_area(dm, project, data_area(project)?))
}

/// [`plan`] for a given box, for callers that restrict where data may be loaded.
pub fn plan_area(dm: &DataManager, project: &Project, bbox: BBox) -> DataPlan {
    let res = dem_resolution(project.data.dem_resolution);
    let elev = dm.plan_elevation(&bbox, res);
    let mut warnings = Vec::new();
    if elev.exceeds_limit {
        let better = DemResolution::finest_within(&bbox, dm.max_mosaic_pixels());
        warnings.push(format!(
            "The area is too large for this resolution ({:.0} M pixels). Try {} (~{:.0} m).",
            elev.total_pixels as f64 / 1e6,
            better.id(),
            better.approx_pixel_m()
        ));
    }
    let lc = project.data.use_clutter.then(|| dm.plan_landcover(&bbox));
    let measured = |p: TilePlan| (project.data.use_surface && !p.tiles.is_empty()).then(|| (&p).into());
    DataPlan {
        bbox,
        area_km2: bbox.area_km2(),
        elevation: (&elev).into(),
        landcover: lc.as_ref().map(Into::into),
        surface: measured(dm.plan_surface(&bbox, res)),
        buildings: measured(dm.plan_buildings(&bbox, res)),
        warnings,
    }
}

/// What stands on the ground, measured, on the same grid as the terrain.
pub struct Surface {
    /// Height of trees and structures above the ground, m, as the mean over the
    /// cell: 3 m where a 6 m house fills half of it. Summer 2025, so crops
    /// count too. NaN where unknown; use the land cover class there.
    pub height_m: Raster<f32>,
    /// Share of each cell covered by buildings, 0 to 100. `None` when no
    /// footprints are loaded.
    pub building_pct: Option<Raster<u8>>,
}

/// Outside this the ground has changed since the lidar flight or the surface model is wrong.
const BELOW_GROUND_M: f32 = 5.0;
const TALLEST_M: f32 = 300.0;

impl Surface {
    /// Heights above `ground` from surface elevations on the same grid. `None` when nothing
    /// is known.
    pub fn new(ground: &Raster<f32>, mut top: Raster<f32>, building_pct: Option<Raster<u8>>) -> Option<Self> {
        if (top.width, top.height) != (ground.width, ground.height) {
            return None;
        }
        let mut known = false;
        for (t, g) in top.data.iter_mut().zip(&ground.data) {
            let h = *t - g;
            *t = if (-BELOW_GROUND_M..=TALLEST_M).contains(&h) { h.max(0.0) } else { f32::NAN };
            known |= !t.is_nan();
        }
        let building_pct = building_pct.filter(|b| (b.width, b.height) == (ground.width, ground.height));
        known.then_some(Surface { height_m: top, building_pct })
    }
}

/// Loaded terrain (and optionally land cover) for the project's data area.
pub struct Dataset {
    pub bbox: BBox,
    pub resolution: DemResolution,
    pub dem: Raster<f32>,
    pub landcover: Option<Raster<u8>>,
    pub surface: Option<Surface>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RasterInfo {
    pub width: usize,
    pub height: usize,
    pub pixel_m: f64,
    pub min_m: Option<f32>,
    pub max_m: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataStatus {
    pub bbox: BBox,
    pub dem_resolution: String,
    pub elevation: RasterInfo,
    pub landcover: Option<RasterInfo>,
    pub surface: Option<SurfaceInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceInfo {
    /// Share of the area with a measured height.
    pub known_pct: f64,
    pub tallest_m: Option<f32>,
    pub buildings: bool,
}

pub async fn fetch(
    dm: &DataManager,
    project: &Project,
    progress: impl Fn(Progress) + Send + Sync + Clone,
) -> anyhow::Result<Dataset> {
    fetch_area(dm, project, data_area(project)?, progress).await
}

/// [`fetch`] for a given box, for callers that restrict where data may be loaded.
pub async fn fetch_area(
    dm: &DataManager,
    project: &Project,
    bbox: BBox,
    progress: impl Fn(Progress) + Send + Sync + Clone,
) -> anyhow::Result<Dataset> {
    Ok(load_area(dm, project, bbox, progress).await?.0)
}

const NO_LANDCOVER: &str = "Land cover could not be loaded, so trees and buildings are left out. Try again later";
const TYPICAL: &str = "Typical heights for the land cover are used instead";

/// [`fetch_area`], with a note for each optional part that could not be loaded.
pub async fn load_area(
    dm: &DataManager,
    project: &Project,
    bbox: BBox,
    progress: impl Fn(Progress) + Send + Sync + Clone,
) -> anyhow::Result<(Dataset, Vec<String>)> {
    let mut notes = Vec::new();
    let res = dem_resolution(project.data.dem_resolution);
    let dem = dm.fetch_elevation(&bbox, res, progress.clone()).await?;
    if dem.min_max().is_none() {
        anyhow::bail!("No elevation data is available for this area (3DEP covers the US and territories)");
    }
    let landcover = if project.data.use_clutter {
        match dm.fetch_landcover(&bbox, progress.clone()).await {
            Ok(lc) => Some(lc),
            Err(e) => {
                tracing::warn!("land cover unavailable: {e}");
                notes.push(NO_LANDCOVER.to_string());
                None
            }
        }
    } else {
        None
    };
    let surface = if project.data.use_surface {
        measured_heights(dm, &bbox, res, &dem, progress, &mut notes).await
    } else {
        None
    };
    Ok((Dataset { bbox, resolution: res, dem, landcover, surface }, notes))
}

async fn measured_heights(
    dm: &DataManager,
    bbox: &BBox,
    res: DemResolution,
    ground: &Raster<f32>,
    progress: impl Fn(Progress) + Send + Sync + Clone,
    notes: &mut Vec<String>,
) -> Option<Surface> {
    let outside = || format!("Measured tree and building heights only cover Indiana. {TYPICAL}");
    if dm.plan_surface(bbox, res).tiles.is_empty() {
        notes.push(outside());
        return None;
    }
    let mut some_missing = |what: &str, missing: usize, total: usize| {
        if missing > 0 {
            notes.push(format!("{missing} of {total} tiles of {what} could not be loaded. Try again later"));
        }
    };
    let top = match dm.fetch_surface(bbox, res, progress.clone()).await {
        Ok(top) => top,
        Err(e) => {
            tracing::warn!("measured heights unavailable: {e}");
            notes.push(format!("Measured tree and building heights could not be loaded. {TYPICAL}"));
            return None;
        }
    };
    some_missing("measured heights", top.missing, top.total);
    if top.raster.data.iter().all(|v| v.is_nan()) {
        if top.missing == 0 {
            notes.push(outside());
        }
        return None;
    }
    let buildings = match dm.fetch_buildings(bbox, res, progress).await {
        Ok(b) => {
            some_missing("building outlines", b.missing, b.total);
            Some(b.raster)
        }
        Err(e) => {
            tracing::warn!("building outlines unavailable: {e}");
            notes.push("Building outlines could not be loaded. Try again later".to_string());
            None
        }
    };
    Surface::new(ground, top.raster, buildings)
}

impl Dataset {
    pub fn status(&self) -> DataStatus {
        let mm = self.dem.min_max();
        DataStatus {
            bbox: self.bbox,
            dem_resolution: self.resolution.id().to_string(),
            elevation: RasterInfo {
                width: self.dem.width,
                height: self.dem.height,
                pixel_m: self.resolution.approx_pixel_m(),
                min_m: mm.map(|m| m.0),
                max_m: mm.map(|m| m.1),
            },
            landcover: self.landcover.as_ref().map(|lc| RasterInfo {
                width: lc.width,
                height: lc.height,
                pixel_m: 30.0,
                min_m: None,
                max_m: None,
            }),
            surface: self.surface.as_ref().map(|s| {
                let h = &s.height_m;
                SurfaceInfo {
                    known_pct: 100.0 * (1.0 - h.nodata_count() as f64 / h.data.len().max(1) as f64),
                    tallest_m: h.min_max().map(|m| m.1),
                    buildings: s.building_pct.is_some(),
                }
            }),
        }
    }

    pub fn elevation_at(&self, lat: f64, lon: f64) -> Option<f64> {
        self.dem.sample_bilinear(LatLon::new(lat, lon)).map(f64::from)
    }

    pub fn landcover_at(&self, p: LatLon) -> u8 {
        self.landcover.as_ref().and_then(|lc| lc.sample_nearest(p)).unwrap_or(0)
    }

    pub fn contains(&self, p: LatLon) -> bool {
        self.dem.bbox().contains(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathless_data::GeoTransform;

    #[test]
    fn heights_are_measured_from_the_ground() {
        let geo = GeoTransform { origin_lon: -86.0, origin_lat: 40.0, px_lon: 0.1, px_lat: -0.1 };
        let raster = |data: &[f32]| Raster { width: data.len(), height: 1, data: data.to_vec(), geo, nodata: None };
        let x = f32::NAN;
        let ground = raster(&[200.0, 200.0, 200.0, 200.0, 200.0, x, 200.0]);
        let top = raster(&[212.5, 199.0, 190.0, x, 900.0, 210.0, 200.0]);
        let s = Surface::new(&ground, top, None).unwrap();
        let h = &s.height_m.data;
        assert_eq!((h[0], h[1], h[6]), (12.5, 0.0, 0.0));
        assert!(h[2..6].iter().all(|v| v.is_nan()), "{h:?}");
        assert!(Surface::new(&ground, raster(&[x; 7]), None).is_none());
        assert!(Surface::new(&ground, raster(&[210.0]), None).is_none());
    }
}
