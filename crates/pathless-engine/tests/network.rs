//! Combined coverage of many transmitters and best spots for new ones, on
//! synthetic terrain.

use pathless_data::{geodesy, BBox, DemResolution, GeoTransform, LatLon, Raster};
use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::compare::{compare, Direction};
use pathless_engine::coverage::{self, CoverageGrid, NetworkRequest};
use pathless_engine::dataset::{Dataset, Surface};
use pathless_engine::planner::{reach, RadioSettings, ReachRequest, TargetNode};
use pathless_engine::project::{Project, Site};
use pathless_engine::spots::{self, NewNode, SpotsRequest, SpotsResult};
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

fn measured() -> Dataset {
    let ds = dataset();
    Dataset { surface: Some(surface(&ds)), ..ds }
}

fn project(resolution_m: f64, radius_km: f64) -> Project {
    serde_json::from_value(json!({
        "name": "t",
        "data": {"demResolution": "arcSec1", "useClutter": true, "useSurface": true},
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

const PERSON_DBM: f64 = 20.0;

/// `nodes` with the power that makes combined coverage show `direction`.
fn facing(nodes: &[TargetNode], direction: Direction) -> Vec<TargetNode> {
    let power = |n: &TargetNode| direction.power_dbm(n.tx_power_dbm, PERSON_DBM);
    nodes.iter().map(|n| TargetNode { tx_power_dbm: power(n), ..n.clone() }).collect()
}

/// Strong and weak nodes close together, so that the best node to hear is often
/// not the best one to be heard by.
fn mixed_nodes() -> Vec<TargetNode> {
    vec![
        node(1, 41.5, -87.1, 10.0),
        node(2, 41.52, -87.12, 30.0),
        node(3, 41.45, -87.02, 14.0),
        node(4, 41.46, -87.05, 37.0),
        node(5, 41.55, -87.18, 20.0),
        TargetNode { antenna_gain_dbi: 8.0, ..node(6, 41.44, -87.17, 5.0) },
    ]
}

#[test]
fn both_directions_match_brute_force() {
    check_both_directions(dataset());
}

#[test]
fn both_directions_match_brute_force_with_measured_heights() {
    check_both_directions(measured());
}

fn check_both_directions(ds: Dataset) {
    let (lib, p) = (AntennaLibrary::load(None).unwrap(), project(300.0, 12.0));
    let area = BBox::new(-87.2, 41.42, -87.0, 41.58);
    let map = |n: &[TargetNode]| coverage::network(&p, &ds, &lib, &request(area, &[], n), |_| {}).unwrap().0;
    let nodes = mixed_nodes();
    // One map per node, so nothing is pruned. What the node hears is its own
    // level with the two powers swapped.
    let alone: Vec<_> = nodes.iter().map(|n| (map(std::slice::from_ref(n)), n.tx_power_dbm as f32)).collect();
    let person = PERSON_DBM as f32;
    let brute = |i: usize, f: &dyn Fn(f32, f32) -> f32| {
        alone.iter().map(|(g, power)| f(g.values[i], g.values[i] - power + person)).fold(f32::NAN, f32::max)
    };
    let hear = map(&facing(&nodes, Direction::Hear));
    let heard = map(&facing(&nodes, Direction::Heard));
    let both = map(&facing(&nodes, Direction::Both));
    let mut differs = 0;
    for i in 0..hear.values.len() {
        assert!(same(hear.values[i], brute(i, &|down, _| down)), "hear, cell {i}");
        assert!(same(heard.values[i], brute(i, &|_, up| up)), "heard, cell {i}");
        assert!(same(both.values[i], brute(i, &|down, up| down.min(up))), "both, cell {i}");
        // Hearing one node and being heard by another is not two-way.
        differs += usize::from(both.values[i] < hear.values[i].min(heard.values[i]) - 1.0);
    }
    assert!(differs > 100, "{differs}");
    let default = map(&nodes);
    assert!(default.values.iter().zip(&hear.values).all(|(a, b)| a.to_bits() == b.to_bits()));
}

#[test]
fn directions_agree_with_the_planner() {
    check_against_planner(dataset(), 1.0);
}

#[test]
fn directions_agree_with_the_planner_with_measured_heights() {
    // ITM itself differs by up to about a dB between the two directions of a rare path.
    check_against_planner(measured(), 1.5);
}

fn check_against_planner(ds: Dataset, most_db: f64) {
    let (lib, mut p) = (AntennaLibrary::load(None).unwrap(), project(300.0, 12.0));
    let area = BBox::new(-87.2, 41.42, -87.0, 41.58);
    let node = [node(1, 41.5, -87.1, 30.0)];
    let map = |d| coverage::network(&p, &ds, &lib, &request(area, &[], &facing(&node, d)), |_| {}).unwrap().0;
    let grids = [Direction::Hear, Direction::Heard, Direction::Both].map(map);
    let cov = &p.coverage;
    let person = Site {
        antenna_height_m: cov.rx_height_m,
        antenna_id: None,
        tx_power_dbm: PERSON_DBM,
        // The receiver's gain, as a negative loss.
        line_loss_db: cov.rx_line_loss_db - cov.rx_gain_dbi,
        other_loss_db: 0.0,
        rx_sensitivity_dbm: -200.0,
        ..p.sites[0].clone()
    };
    let (mut checked, mut apart) = (0, 0);
    for i in (0..grids[0].values.len()).step_by(97).filter(|&i| grids[0].values[i].is_finite()) {
        let g = &grids[0];
        let lat = g.north - ((i / g.width) as f64 + 0.5) * g.dlat;
        let lon = g.west + ((i % g.width) as f64 + 0.5) * g.dlon;
        p.sites = vec![Site { lat, lon, ..person.clone() }];
        let ask = ReachRequest {
            site_id: "a".into(),
            radio: radio(),
            max_distance_km: 20.0,
            site_noise_rise_db: None,
            targets: node.to_vec(),
        };
        let r = reach(&p, &ask, &ds, &lib, |_| {}).unwrap();
        let Some(link) = r.nodes.first().map(|n| &n.pair) else { continue };
        let (up, down) = (link.forward.rx_level_dbm, link.reverse.rx_level_dbm);
        let limit = -114.0206 - 17.5;
        for (grid, want) in grids.iter().zip([down, up, link.margin_db + limit]) {
            let got = f64::from(grid.values[i]);
            assert!((got - want).abs() < most_db, "cell {i}: {got}, planner {want}");
            apart += usize::from((got - want).abs() > 0.5);
        }
        checked += 1;
    }
    assert!(checked > 10 && apart * 20 <= checked * 3, "{apart} of {checked}");
}

#[test]
fn comparison_adds_up_and_ignores_water() {
    let mut ds = dataset();
    for (i, class) in ds.landcover.as_mut().unwrap().data.iter_mut().enumerate() {
        if i % N > 900 {
            *class = 11;
        }
    }
    let lib = AntennaLibrary::load(None).unwrap();
    let mut p = project(300.0, 12.0);
    let radio = radio();
    p.coverage.legend = serde_json::from_value(json!([{"value": -121.5206, "color": "#000000"}])).unwrap();
    let nodes = [node(1, 41.45, -87.24, 22.0)];
    let site = p.sites[0].clone();
    let run = |nodes: &[TargetNode], max: usize| {
        compare(&p, &ds, &lib, (AREA, max), &[&site], nodes, &radio, 10.0, |_| {}).unwrap()
    };
    let (grid, summary, info, c) = run(&nodes, 1_000_000);
    assert_eq!((info.used, info.skipped), (2, 0));
    assert!((c.min_level_dbm + 121.5206).abs() < 1e-3);
    assert!(c.before_pct > 0.0 && c.after_pct > c.before_pct + 1.0, "{c:?}");
    assert_eq!(summary.covered_pct, c.after_pct);

    // Same levels as one map of everything, and the same count done by hand.
    let map = |sites: &[&Site], n: &[TargetNode]| {
        coverage::network(&p, &ds, &lib, &request(AREA, sites, n), |_| {}).unwrap().0
    };
    let (all, known) = (map(&[&site], &nodes), map(&[], &nodes));
    assert!(all.values.iter().zip(&grid.values).all(|(a, b)| a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan()));
    let (mut land, mut before, mut after) = (0, 0, 0);
    for i in 0..all.values.len() {
        let p = LatLon::new(
            all.north - ((i / all.width) as f64 + 0.5) * all.dlat,
            all.west + ((i % all.width) as f64 + 0.5) * all.dlon,
        );
        if ds.landcover_at(p) != 11 {
            land += 1;
            before += i32::from(f64::from(known.values[i]) >= c.min_level_dbm);
            after += i32::from(f64::from(all.values[i]) >= c.min_level_dbm);
        }
    }
    let share = |n: i32| f64::from(n) / f64::from(land) * 100.0;
    assert!((share(before) - c.before_pct).abs() < 1e-9 && (share(after) - c.after_pct).abs() < 1e-9);
    assert!((c.after_km2 / c.counted_km2 * 100.0 - c.after_pct).abs() < 1e-9);
    assert!(c.counted_km2 < AREA.area_km2() * 0.95, "the lake is not land");

    // Without known nodes everything is new; a small grid limit still lines up.
    let (_, _, info, c) = run(&[], 1_000);
    assert_eq!((info.used, c.before_pct), (1, 0.0));
    assert!(c.after_pct > 0.0 && info.resolution_m > 300.0);
}

const AREA: BBox = BBox { min_lon: -87.28, min_lat: 41.40, max_lon: -86.98, max_lat: 41.60 };
const NEW: NewNode = NewNode { antenna_height_m: 10.0, antenna_gain_dbi: 2.0, tx_power_dbm: 22.0 };

fn radio() -> RadioSettings {
    serde_json::from_value(json!({"frequencyMhz": 906.875, "sf": 11, "bwKhz": 250})).unwrap()
}

fn find(ds: &Dataset, nodes: &[TargetNode], change: impl FnOnce(&mut SpotsRequest)) -> anyhow::Result<SpotsResult> {
    let radio = radio();
    let mut request = SpotsRequest {
        area: AREA,
        sites: &[],
        nodes,
        radio: &radio,
        new_node: NEW,
        count: 3,
        margin_db: 10.0,
        built_up_only: false,
        must_connect: true,
    };
    change(&mut request);
    spots::find(&project(100.0, 15.0), ds, &AntennaLibrary::load(None).unwrap(), &request, |_| {})
}

#[test]
fn spots_fill_gaps_and_link_up() {
    let ds = dataset();
    let nodes = [node(1, 41.45, -87.24, 22.0)];
    let r = find(&ds, &nodes, |_| {}).unwrap();
    assert_eq!((r.spots.len(), r.used), (3, 1), "{:?}", r.warnings);
    let gains: Vec<f64> = r.spots.iter().map(|s| s.added_pct).collect();
    assert!(gains.iter().all(|g| *g > 0.0), "{gains:?}");
    assert!((r.covered_before_pct + gains.iter().sum::<f64>() - r.covered_after_pct).abs() < 1e-9);
    for s in &r.spots {
        assert!(s.links > 0 && s.best_links[0].margin_db >= 10.0 && AREA.contains(LatLon::new(s.lat, s.lon)));
    }

    // The gain is what combined coverage shows once the spot is a node.
    let share = |nodes: &[TargetNode]| {
        let mut p = project(r.resolution_m, 15.0);
        p.coverage.legend = serde_json::from_value(json!([{"value": r.min_level_dbm, "color": "#000000"}])).unwrap();
        let lib = AntennaLibrary::load(None).unwrap();
        coverage::network(&p, &ds, &lib, &request(AREA, &[], nodes), |_| {}).unwrap().1.covered_pct
    };
    let placed = |s: &spots::Spot| TargetNode { antenna_height_m: 10.0, ..node(9, s.lat, s.lon, 22.0) };
    assert!((share(&nodes) - r.covered_before_pct).abs() < 1e-9);
    let all: Vec<_> = nodes.iter().cloned().chain(r.spots.iter().map(placed)).collect();
    assert!((share(&all) - r.covered_after_pct).abs() < 0.1, "{} {}", share(&all), r.covered_after_pct);
}

#[test]
fn spots_need_a_link_only_when_asked() {
    let ds = dataset();
    // The only node is a whisper: nothing can link to it.
    let quiet = [node(1, 41.45, -87.24, -60.0)];
    let r = find(&ds, &quiet, |_| {}).unwrap();
    assert!(r.spots.is_empty() && r.warnings[0].contains("No place"), "{:?}", r.warnings);
    let r = find(&ds, &quiet, |q| q.must_connect = false).unwrap();
    assert!(r.spots.len() == 3 && r.spots[0].added_pct > 5.0);
    let r = find(&ds, &[], |q| (q.must_connect, q.count) = (false, 1)).unwrap();
    assert_eq!((r.used, r.covered_before_pct), (0, 0.0));
}

#[test]
fn water_and_open_country_can_be_left_out() {
    let mut ds = dataset();
    let landcover = ds.landcover.as_mut().unwrap();
    for (i, class) in landcover.data.iter_mut().enumerate() {
        let (x, y) = (i % N, i / N);
        *class = if x > 900 {
            11
        } else if (300..500).contains(&x) && (500..800).contains(&y) {
            22
        } else {
            82
        };
    }
    let r = find(&ds, &[], |q| (q.must_connect, q.count) = (false, 1)).unwrap();
    assert!(r.spots[0].lon < -87.3 + 901.0 * PX, "not in the lake");
    let town = find(&ds, &[], |q| (q.must_connect, q.count, q.built_up_only) = (false, 1, true)).unwrap();
    assert!(town.spots[0].added_pct > 60.0, "a small town is covered from one spot: {}", town.spots[0].added_pct);
    assert!(town.spots[0].added_km2 < r.spots[0].added_km2);
    ds.landcover = None;
    assert!(find(&ds, &[], |q| q.built_up_only = true).is_err());
}

#[test]
#[ignore = "prints speed"]
fn show_spot_speed() {
    let ds = dataset();
    for count in [1, 30, 200] {
        let spot = |i: usize, k: f64| (i as f64 * k).fract();
        let nodes: Vec<_> =
            (0..count).map(|i| node(i, 41.31 + 0.38 * spot(i, 0.618), -87.29 + 0.38 * spot(i, 0.7548), 10.0)).collect();
        let r = find(&ds, &nodes, |q| q.count = 5).unwrap();
        let gains: Vec<_> = r.spots.iter().map(|s| s.added_pct.round()).collect();
        println!("{count} nodes: {} ms, {} places, {:.0}% {gains:?}", r.compute_ms, r.candidates, r.covered_before_pct);
    }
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
