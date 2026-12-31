//! Combined coverage of many transmitters, on synthetic terrain.

use pathless_data::{geodesy, BBox, DemResolution, GeoTransform, LatLon, Raster};
use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::coverage::{self, CoverageGrid, NetworkRequest};
use pathless_engine::dataset::{Dataset, Surface};
use pathless_engine::planner::TargetNode;
use pathless_engine::project::{Project, Site};
use serde_json::json;

const PX: f64 = 1.0 / 3600.0;
const N: usize = 1440;

/// 0.4 x 0.4 degrees of hills with patches of forest.
fn dataset() -> Dataset {
    let geo = GeoTransform { origin_lon: -87.30, origin_lat: 41.70, px_lon: PX, px_lat: -PX };
    let mut dem = Raster::filled(N, N, geo, 0.0f32, None);
    let mut landcover = Raster::filled(N, N, geo, 82u8, Some(0));
    for i in 0..N * N {
        let (x, y) = ((i % N) as f32, (i / N) as f32);
        dem.data[i] = 200.0 + 25.0 * (x / 60.0).sin() * (y / 85.0).cos();
        if (x / 40.0).sin() + (y / 50.0).sin() > 1.0 {
            landcover.data[i] = 41;
        }
    }
    Dataset { bbox: dem.bbox(), resolution: DemResolution::ArcSec1, dem, landcover: Some(landcover), surface: None }
}

/// Woods where the land cover says so, and a house in every third other cell.
fn surface(ds: &Dataset) -> Surface {
    let mut height_m = Raster::filled(N, N, ds.dem.geo, 0.3f32, None);
    let mut building_pct = Raster::filled(N, N, ds.dem.geo, 0u8, None);
    for (i, class) in ds.landcover.as_ref().unwrap().data.iter().enumerate() {
        if *class == 41 {
            height_m.data[i] = 15.0;
        } else if i % 3 == 0 {
            (height_m.data[i], building_pct.data[i]) = (1.5, 20);
        }
    }
    Surface { height_m, building_pct: Some(building_pct) }
}

fn project(resolution_m: f64, radius_km: f64) -> Project {
    serde_json::from_value(json!({
        "name": "t",
        "data": {"demResolution": "arcSec1", "useClutter": true},
        "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                "kFactor": 1.3333, "timePct": 50, "locationPct": 50, "situationPct": 50, "variability": "accidental",
                "model": "auto", "clutterHeights": {"41": 15}, "terminalClutterLoss": true},
        "sites": [{"id": "a", "name": "a", "lat": 41.5, "lon": -87.1, "antennaHeightM": 12, "antennaId": "omni-900-5dbi",
                   "azimuthDeg": 40, "downtiltDeg": 2, "txPowerDbm": 22, "lineLossDb": 1.5, "otherLossDb": 0.5,
                   "rxSensitivityDbm": -131}],
        "links": [],
        "coverage": {"siteId": "a", "frequencyMhz": 906.875, "polarization": "vertical", "rxHeightM": 2,
                     "rxGainDbi": 1, "rxLineLossDb": 0.5, "resolutionM": resolution_m, "maxRadiusKm": radius_km,
                     "output": "rxDbm", "legend": [{"value": -100, "color": "#1a9850"}]}
    }))
    .unwrap()
}

fn node(id: usize, lat: f64, lon: f64, tx_power_dbm: f64) -> TargetNode {
    serde_json::from_value(json!({"id": id.to_string(), "lat": lat, "lon": lon, "antennaHeightM": 5,
                                  "antennaGainDbi": 2, "txPowerDbm": tx_power_dbm}))
    .unwrap()
}

fn request<'a>(area: BBox, sites: &'a [&'a Site], nodes: &'a [TargetNode]) -> NetworkRequest<'a> {
    NetworkRequest { area, max_cells: 1_000_000, sites, nodes }
}

fn same(a: f32, b: f32) -> bool {
    a.is_nan() && b.is_nan() || (a - b).abs() < 1e-3
}

#[test]
fn one_site_gives_the_same_map_as_single_coverage() {
    let (ds, lib, p) = (dataset(), AntennaLibrary::load(None).unwrap(), project(150.0, 5.0));
    let (single, s1) = coverage::run(&p, &ds, &lib, |_| {}).unwrap();
    let at = LatLon::new(41.5, -87.1);
    let area = BBox::from_polygon(&[0.0, 90.0, 180.0, 270.0].map(|b| geodesy::destination(at, b, 5_000.0))).unwrap();
    let (grid, s2, info) = coverage::network(&p, &ds, &lib, &request(area, &[&p.sites[0]], &[]), |_| {}).unwrap();
    assert_eq!((grid.width, grid.height, s1.bounds), (single.width, single.height, s2.bounds));
    assert!(grid.values.iter().zip(&single.values).all(|(a, b)| same(*a, *b)));
    assert_eq!((info.used, info.skipped, info.resolution_m), (1, 0, 150.0));
    assert!(s2.covered_pct < s1.covered_pct, "the corners outside the circle count as gaps");
}

#[test]
fn each_cell_holds_the_strongest_node() {
    let (ds, lib, p) = (dataset(), AntennaLibrary::load(None).unwrap(), project(300.0, 12.0));
    let area = BBox::new(-87.2, 41.42, -87.0, 41.58);
    let nodes = [
        node(1, 41.5, -87.1, 22.0),
        node(2, 41.55, -87.18, 30.0),
        node(3, 41.45, -87.02, 14.0),
        node(4, 41.62, -87.1, 27.0),
        node(5, 45.0, -87.1, 27.0),
    ];
    let map = |n: &[TargetNode]| coverage::network(&p, &ds, &lib, &request(area, &[], n), |_| {}).unwrap();
    let alone: Vec<CoverageGrid> = nodes[..4].iter().map(|n| map(std::slice::from_ref(n)).0).collect();
    let (all, summary, info) = map(&nodes);
    assert_eq!((info.used, info.skipped), (4, 1));
    assert_eq!((summary.site_id.as_str(), summary.unit), ("", "dBm"));
    for (i, v) in all.values.iter().enumerate() {
        let best = alone.iter().map(|g| g.values[i]).fold(f32::NAN, f32::max);
        assert!(same(*v, best), "cell {i}: {v} is not {best}");
    }
    assert!(coverage::network(&p, &ds, &lib, &request(area, &[], &nodes[4..]), |_| {}).is_err());
}

/// `cargo test --release -p pathless-engine --test network -- --ignored --nocapture`
#[test]
#[ignore = "prints speed"]
fn show_speed() {
    let (mut ds, lib) = (dataset(), AntennaLibrary::load(None).unwrap());
    let area = BBox::new(-87.29, 41.31, -86.91, 41.69);
    for measured in [false, true] {
        if measured {
            ds.surface = Some(surface(&ds));
            println!("with measured heights:");
        }
        for count in [10, 100, 400] {
            let spot = |i: usize, k: f64| (i as f64 * k).fract();
            let nodes: Vec<_> = (0..count)
                .map(|i| node(i, 41.31 + 0.38 * spot(i, 0.618), -87.29 + 0.38 * spot(i, 0.7548), 22.0))
                .collect();
            for radius in [10.0, 25.0] {
                let (_, s, i) =
                    coverage::network(&project(50.0, radius), &ds, &lib, &request(area, &[], &nodes), |_| {}).unwrap();
                println!(
                    "{count} nodes, {radius} km: {} ms, {} m cells, {:.0}%",
                    s.compute_ms, i.resolution_m, s.covered_pct
                );
            }
        }
    }
}
