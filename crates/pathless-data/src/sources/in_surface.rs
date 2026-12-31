//! Indiana's 2025 leaf-on digital surface model: the height of whatever is visible from
//! the air (tree canopy, roofs, crops, open ground), from the state's ImageServer.
//!
//! The service gives whole or fractional US survey feet above NAVD88, the vertical datum
//! 3DEP uses, so the two can be subtracted. It comes from matching aerial photographs taken
//! in summer 2025, not from lidar: water and some smooth fields are voids. CC0.
//!
//! Asked for 10 m pixels the server returns point-like samples, 2 to 5 m off the true cell
//! average in woods and towns. So a tile is fetched at a finer pitch, as whole feet (which
//! take a quarter of the bytes), and averaged here. A cached value is therefore the *mean*
//! surface over the cell in metres: a cell half covered by a 6 m house reads about 3 m
//! above the ground.

use crate::geotiff::read_geotiff;
use crate::grid::{DemResolution, TileGrid};
use crate::http::Http;
use crate::sources::{average_down, resample_nearest};
use crate::types::{BBox, GeoTransform};
use crate::{Error, Result};

pub const EXPORT_URL: &str = "https://di-ingov.img.arcgis.com/arcgis/rest/services/DynamicWebMercator/Indiana_2025_LeafOn_DSM/ImageServer/exportImage";

/// Short id used as the cache directory name.
pub const ID: &str = "in-dsm25";
/// Box around the state. Tiles outside it are never requested.
pub const COVERAGE: BBox = BBox::new(-88.12, 37.76, -84.77, 41.78);

const VOID: f64 = -9_999.0;
const M_PER_US_FT: f64 = 1_200.0 / 3_937.0;
/// Cached heights are rounded to this, which makes the tiles about a third of the size.
const STEP_M: f64 = 0.125;
/// A mean over fewer valid samples than this share of the cell is not used.
const MIN_VALID: f64 = 0.5;

/// Samples per cell side. Images are limited to 4100 rows.
fn oversample(res: DemResolution) -> u32 {
    match res {
        DemResolution::Meter1 => 1,
        _ => 2,
    }
}

pub fn estimated_tile_download_bytes(res: DemResolution) -> u64 {
    let n = u64::from(res.grid().tile_px * oversample(res));
    n * n * 95 / 100
}

pub fn tile_url(server: &str, res: DemResolution, tx: i64, ty: i64) -> String {
    let grid = res.grid();
    let b = grid.tile_bbox(tx, ty);
    let n = grid.tile_px * oversample(res);
    format!(
        "{server}?bbox={:.10},{:.10},{:.10},{:.10}&bboxSR=4326&imageSR=4326&size={n},{n}\
         &format=tiff&pixelType=S16&interpolation=RSP_BilinearInterpolation&noData=-9999\
         &compression=LZ77&f=image",
        b.min_lon, b.min_lat, b.max_lon, b.max_lat
    )
}

/// Turn a downloaded image into the tile: mean surface in metres above NAVD88, NaN = void.
pub fn decode_tile(bytes: &[u8], grid: TileGrid, k: u32, tx: i64, ty: i64) -> Result<Vec<f32>> {
    let r = read_geotiff::<f32>(bytes, f32::NAN)?.raster;
    let (n, k) = (grid.tile_px as usize, k as usize);
    let b = grid.tile_bbox(tx, ty);
    let px = grid.pixel_deg() / k as f64;
    let dst = GeoTransform { origin_lon: b.min_lon, origin_lat: b.max_lat, px_lon: px, px_lat: -px };
    let mut fine = resample_nearest(&r, &dst, n * k, n * k, f32::NAN);
    for v in &mut fine {
        // Voids, and the service's own wild values.
        if f64::from(*v) <= VOID + 1.0 || *v > 10_000.0 {
            *v = f32::NAN;
        }
    }
    let mut out = average_down(&fine, n * k, k, MIN_VALID);
    for v in &mut out {
        *v = ((f64::from(*v) * M_PER_US_FT / STEP_M).round() * STEP_M) as f32;
    }
    Ok(out)
}

/// Download one tile: `tile_px²` metres above NAVD88 (NaN = void) and the bytes downloaded.
pub async fn fetch_tile(http: &Http, server: &str, res: DemResolution, tx: i64, ty: i64) -> Result<(Vec<f32>, u64)> {
    let resp = http.get_careful(&tile_url(server, res, tx, ty)).await?;
    if resp.status != 200 || !(resp.bytes.starts_with(b"II") || resp.bytes.starts_with(b"MM")) {
        return Err(Error::Service(format!("Indiana surface model: HTTP {} {}", resp.status, resp.preview())));
    }
    let size = resp.bytes.len() as u64;
    let data = tokio::task::spawn_blocking(move || decode_tile(&resp.bytes, res.grid(), oversample(res), tx, ty))
        .await
        .map_err(|e| Error::Decode(e.to_string()))??;
    Ok((data, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uncompressed little-endian 16-bit GeoTIFF of whole feet.
    fn tiff(n: u16, west: f64, north: f64, px: f64, feet: &[i16]) -> Vec<u8> {
        let doubles = |v: &[f64]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let pixels: Vec<u8> = feet.iter().flat_map(|x| x.to_le_bytes()).collect();
        let (scale, tie) = (doubles(&[px, px, 0.0]), doubles(&[0.0, 0.0, 0.0, west, north, 0.0]));
        let at = 8 + 2 + 12 * 10 + 4;
        let entry = |tag: u16, typ: u16, count: u32, value: u32| {
            let mut e = Vec::new();
            e.extend(tag.to_le_bytes());
            e.extend(typ.to_le_bytes());
            e.extend(count.to_le_bytes());
            e.extend(value.to_le_bytes());
            e
        };
        let mut out = b"II\x2a\0\x08\0\0\0\x0a\0".to_vec();
        for (tag, typ, count, value) in [
            (256, 3, 1, u32::from(n)),
            (257, 3, 1, u32::from(n)),
            (258, 3, 1, 16),
            (259, 3, 1, 1),
            (273, 4, 1, at + 72),
            (278, 3, 1, u32::from(n)),
            (279, 4, 1, pixels.len() as u32),
            (339, 3, 1, 2),
            (33550, 12, 3, at),
            (33922, 12, 6, at + 24),
        ] {
            out.extend(entry(tag, typ, count, value));
        }
        out.extend([0; 4]);
        out.extend(scale);
        out.extend(tie);
        out.extend(pixels);
        out
    }

    #[test]
    fn a_tile_is_the_mean_in_metres_and_voids_stay_unknown() {
        let grid = TileGrid { px_per_deg: 10_800, tile_px: 2 };
        let b = grid.tile_bbox(5000, 2600);
        let v = -9_999;
        #[rustfmt::skip]
        let feet = [
            700, 720,   v,   v,
            700, 720, 800,   v,
              v, 600, 650, 650,
              v, 600, 650, 650,
        ];
        let bytes = tiff(4, b.min_lon, b.max_lat, grid.pixel_deg() / 2.0, &feet);
        let t = decode_tile(&bytes, grid, 2, 5000, 2600).unwrap();
        // 710, 600 and 650 ft to the nearest eighth of a metre; three voids are too many.
        assert!(t[0] == 216.375 && t[1].is_nan() && t[2] == 182.875 && t[3] == 198.125, "{t:?}");
        assert!(decode_tile(b"{\"error\":1}", grid, 2, 5000, 2600).is_err());
    }

    #[test]
    fn requests_stay_within_the_image_limit() {
        for res in DemResolution::ALL {
            assert!(res.grid().tile_px * oversample(res) <= 4_100, "{res:?}");
        }
        let url = tile_url(EXPORT_URL, DemResolution::ArcSecThird, 743, 389);
        assert!(url.contains("bbox=-87.1250000000,41.2500000000,-87.0000000000,41.3750000000"), "{url}");
        assert!(url.contains("size=2700,2700") && url.contains("pixelType=S16"));
    }
}
