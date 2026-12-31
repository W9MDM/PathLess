//! Building footprints from IndianaMap, kept as the share of each cell they cover.
//!
//! Two layers are combined. The statewide one was traced from the 2016 to 2020 lidar. The
//! 2025 one was traced from photographs, so far only for the central third of the state and
//! the Lake Michigan shore, and adds what was built since. A building that was torn down in
//! between still counts, but the 2025 surface model shows no height there.

use std::f64::consts::PI;

use serde::Deserialize;

use crate::grid::{DemResolution, TileGrid};
use crate::http::Http;
use crate::types::BBox;
use crate::{Error, Result};

pub const SERVICES: &str = "https://gisdata.in.gov/server/rest/services/Hosted";
pub const LAYERS: [&str; 2] = ["Building_Footprints", "Imagery_Derived_Building_Footprints_2025"];

/// Short id used as the cache directory name.
pub const ID: &str = "in-buildings";

/// The service's page size.
const PAGE: usize = 2_000;
/// Far above the densest tile; stops a service that never says it is done.
const MAX_PAGES: usize = 1_000;
/// Corners closer to a straight line than this (degrees, about half a metre) are dropped
/// by the server. The 2025 outlines follow pixel edges and are seven times larger without.
const SIMPLIFY_DEG: &str = "0.000005";
/// Height of the strips an outline is cut into, m.
const STRIP_M: f64 = 2.6;

pub fn estimated_tile_download_bytes(res: DemResolution) -> u64 {
    // About 64 buildings per km2 in the state, 150 bytes each compressed.
    (res.grid().tile_deg().powi(2) * 9_500.0 * 64.0 * 150.0) as u64
}

pub fn page_url(server: &str, layer: &str, b: &BBox, offset: usize) -> String {
    format!(
        "{server}/{layer}/FeatureServer/0/query?where=1%3D1&geometry={:.8},{:.8},{:.8},{:.8}\
         &geometryType=esriGeometryEnvelope&inSR=4326&outSR=4326&spatialRel=esriSpatialRelIntersects\
         &outFields=objectid&orderByFields=objectid&resultOffset={offset}&resultRecordCount={PAGE}\
         &geometryPrecision=6&maxAllowableOffset={SIMPLIFY_DEG}&f=json",
        b.min_lon, b.min_lat, b.max_lon, b.max_lat
    )
}

type Ring = Vec<[f64; 2]>;

#[derive(Deserialize)]
struct Outline {
    #[serde(default)]
    rings: Vec<Ring>,
}

#[derive(Deserialize)]
struct Feature {
    geometry: Option<Outline>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    features: Option<Vec<Feature>>,
    #[serde(default)]
    exceeded_transfer_limit: bool,
    error: Option<serde_json::Value>,
}

/// Collects outlines and works out how much of each cell of a tile they cover. Strips are
/// a fraction of a cell high and exact in width; overlapping outlines count once.
pub struct Footprints {
    origin: (f64, f64),
    px_deg: f64,
    n: usize,
    strips: usize,
    /// Covered column ranges per strip, in cells.
    spans: Vec<Vec<(f32, f32)>>,
}

impl Footprints {
    pub fn new(grid: TileGrid, tx: i64, ty: i64) -> Self {
        let b = grid.tile_bbox(tx, ty);
        let cell_m = 6_371_008.8 * PI / 180.0 * grid.pixel_deg();
        let strips = (cell_m / STRIP_M).ceil() as usize;
        let n = grid.tile_px as usize;
        Footprints {
            origin: (b.min_lon, b.max_lat),
            px_deg: grid.pixel_deg(),
            n,
            strips,
            spans: vec![Vec::new(); n * strips],
        }
    }

    /// Add one building; inner rings are holes.
    pub fn add(&mut self, rings: &[Ring]) {
        let strips = self.strips as f64;
        // Corners in cells eastward and strips southward.
        let at = |p: &[f64; 2]| ((p[0] - self.origin.0) / self.px_deg, (self.origin.1 - p[1]) / self.px_deg * strips);
        let edges: Vec<_> = rings
            .iter()
            .filter(|r| r.len() >= 3)
            .flat_map(|r| r.iter().zip(r.iter().cycle().skip(1)))
            .map(|(a, b)| (at(a), at(b)))
            .filter(|(a, b)| [a.0, a.1, b.0, b.1].iter().all(|v| v.is_finite()))
            .collect();
        let (top, bottom) =
            edges.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(t, m), (a, _)| (t.min(a.1), m.max(a.1)));
        if edges.is_empty() {
            return;
        }
        let last = self.spans.len() as f64;
        let mut crossings = Vec::new();
        for s in top.floor().clamp(0.0, last) as usize..bottom.ceil().clamp(0.0, last) as usize {
            let y = s as f64 + 0.5;
            crossings.clear();
            for ((x0, y0), (x1, y1)) in &edges {
                if (*y0 <= y) != (*y1 <= y) {
                    crossings.push(x0 + (y - y0) / (y1 - y0) * (x1 - x0));
                }
            }
            crossings.sort_unstable_by(f64::total_cmp);
            for pair in crossings.as_chunks::<2>().0 {
                let (x0, x1) = (pair[0].max(0.0), pair[1].min(self.n as f64));
                if x0 < x1 {
                    self.spans[s].push((x0 as f32, x1 as f32));
                }
            }
        }
    }

    /// Percent of each cell covered, row by row from the north.
    pub fn percent(mut self) -> Vec<u8> {
        let mut out = vec![0u8; self.n * self.n];
        let mut row = vec![0f32; self.n];
        for (y, strips) in self.spans.chunks_mut(self.strips).enumerate() {
            row.fill(0.0);
            for spans in strips {
                spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let mut done = 0f32;
                for &(x0, x1) in spans.iter() {
                    let mut x = x0.max(done);
                    while x < x1 {
                        let cell = x as usize;
                        let end = x1.min((cell + 1) as f32);
                        row[cell.min(self.n - 1)] += end - x;
                        x = end;
                    }
                    done = done.max(x1);
                }
            }
            for (o, covered) in out[y * self.n..].iter_mut().zip(&row) {
                *o = (covered / self.strips as f32 * 100.0).round().min(100.0) as u8;
            }
        }
        out
    }
}

/// Add one page of a query's answer. Returns how many buildings it held and whether more follow.
pub fn read_page(bytes: &[u8], into: &mut Footprints) -> Result<(usize, bool)> {
    let page: Page = serde_json::from_slice(bytes).map_err(|e| Error::Decode(format!("building footprints: {e}")))?;
    if let Some(e) = page.error {
        return Err(Error::Service(format!("building footprints: {e}")));
    }
    // An answer without the list is not an empty area.
    let features = page.features.ok_or_else(|| Error::Service("building footprints: unexpected answer".into()))?;
    for f in &features {
        if let Some(g) = &f.geometry {
            into.add(&g.rings);
        }
    }
    Ok((features.len(), page.exceeded_transfer_limit))
}

/// Download one tile: `tile_px²` percentages and the bytes downloaded.
pub async fn fetch_tile(http: &Http, server: &str, res: DemResolution, tx: i64, ty: i64) -> Result<(Vec<u8>, u64)> {
    let grid = res.grid();
    let area = grid.tile_bbox(tx, ty);
    let mut found = Footprints::new(grid, tx, ty);
    let mut total = 0u64;
    for layer in LAYERS {
        let mut offset = 0;
        for page in 0.. {
            if page == MAX_PAGES {
                return Err(Error::Service("building footprints: too many pages".into()));
            }
            let resp = http.get_careful(&page_url(server, layer, &area, offset)).await?;
            if resp.status != 200 {
                return Err(Error::Service(format!("building footprints: HTTP {} {}", resp.status, resp.preview())));
            }
            total += resp.received;
            let (count, more);
            (found, count, more) = tokio::task::spawn_blocking(move || {
                read_page(&resp.bytes, &mut found).map(|(count, more)| (found, count, more))
            })
            .await
            .map_err(|e| Error::Decode(e.to_string()))??;
            offset += count;
            if !more || count == 0 {
                break;
            }
        }
    }
    let data = tokio::task::spawn_blocking(move || found.percent()).await.map_err(|e| Error::Decode(e.to_string()))?;
    Ok((data, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: TileGrid = TileGrid { px_per_deg: 10_800, tile_px: 10 };

    /// Rectangle in cells from the tile's north-west corner.
    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Ring {
        let b = GRID.tile_bbox(1000, 500);
        let p = |x: f64, y: f64| [b.min_lon + x * GRID.pixel_deg(), b.max_lat - y * GRID.pixel_deg()];
        vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1), p(x0, y0)]
    }

    fn percent(buildings: &[Vec<Ring>]) -> Vec<u8> {
        let mut f = Footprints::new(GRID, 1000, 500);
        assert_eq!(f.strips, 4);
        buildings.iter().for_each(|b| f.add(b));
        f.percent()
    }

    #[test]
    fn covers_the_right_share_of_each_cell() {
        let p = percent(&[vec![rect(2.5, 3.0, 4.25, 5.0)]]);
        assert_eq!(&p[30..40], &[0, 0, 50, 100, 25, 0, 0, 0, 0, 0]);
        assert_eq!(p[40..50], p[30..40]);
        assert_eq!(p.iter().filter(|v| **v > 0).count(), 6);
        // Half a cell high.
        assert_eq!(percent(&[vec![rect(0.0, 0.0, 1.0, 0.5)]])[0], 50);
    }

    #[test]
    fn overlaps_count_once_holes_are_open_and_edges_are_cut() {
        let same = vec![rect(1.0, 1.0, 3.0, 2.0)];
        assert_eq!(percent(&[same.clone(), same.clone()]), percent(&[same]));
        let ring = percent(&[vec![rect(1.0, 1.0, 4.0, 4.0), rect(2.0, 2.0, 3.0, 3.0)]]);
        assert_eq!((ring[22], ring[21], ring[11]), (0, 100, 100));
        let over = percent(&[vec![rect(-5.0, -5.0, 1.0, 1.0)], vec![rect(9.0, 9.0, 50.0, 50.0)]]);
        assert_eq!((over[0], over[99], over.iter().filter(|v| **v > 0).count()), (100, 100, 2));
        assert!(percent(&[vec![], vec![vec![[f64::NAN, 1.0]; 4]]]).iter().all(|v| *v == 0));
    }

    #[test]
    fn answers_are_read_and_errors_are_not_empty_areas() {
        let mut f = Footprints::new(GRID, 1000, 500);
        let r = rect(1.0, 1.0, 2.0, 2.0);
        let page = serde_json::json!({"features": [{"geometry": {"rings": [r]}}, {"geometry": null}], "exceededTransferLimit": true});
        assert_eq!(read_page(page.to_string().as_bytes(), &mut f).unwrap(), (2, true));
        assert_eq!(read_page(br#"{"features":[]}"#, &mut f).unwrap(), (0, false));
        assert_eq!(f.percent()[11], 100);
        let mut f = Footprints::new(GRID, 1000, 500);
        for bad in [r#"{"error":{"code":500}}"#, "{}", "<html>"] {
            assert!(read_page(bad.as_bytes(), &mut f).is_err(), "{bad}");
        }
    }
}
