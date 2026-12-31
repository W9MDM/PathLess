//! Offline planner tests on synthetic terrain.

use std::sync::atomic::{AtomicUsize, Ordering};

use pathless_data::{DemResolution, GeoTransform, LatLon, Raster};
use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::dataset::Dataset;
use pathless_engine::lora::LinkClass;
use pathless_engine::planner::{
    mesh, reach, MeshRequest, ReachRequest, ReachResult, SkipReason, MAX_EVALUATED_TARGETS, MAX_LISTED_SKIPS,
    MAX_MESH_SITES,
};
use pathless_engine::project::Project;
use pathless_engine::{coverage, link};
use serde_json::{json, Value};

const PX: f64 = 1.0 / 3600.0;
const N: usize = 1080;
const WEST: f64 = -87.30;
const NORTH: f64 = 41.70;
const RIDGE_LON: f64 = -87.15;

/// 0.3 x 0.3 degrees at 200 m, with an optional north-south ridge down the middle.
fn dataset(ridge_m: f32, forest: bool) -> Dataset {
    let geo = GeoTransform { origin_lon: WEST, origin_lat: NORTH, px_lon: PX, px_lat: -PX };
    let mut dem = Raster::filled(N, N, geo, 200.0f32, None);
    for (i, v) in dem.data.iter_mut().enumerate() {
        let lon = WEST + ((i % N) as f64 + 0.5) * PX;
        if (lon - RIDGE_LON).abs() < 0.003 {
            *v += ridge_m;
        }
    }
    let landcover = forest.then(|| Raster::filled(N, N, geo, 41u8, Some(0)));
    Dataset { bbox: dem.bbox(), resolution: DemResolution::ArcSec1, dem, landcover, surface: None }
}

fn site(id: &str, lat: f64, lon: f64, height: f64, antenna: Value) -> Value {
    json!({"id": id, "name": id, "lat": lat, "lon": lon, "antennaHeightM": height, "antennaId": antenna,
           "azimuthDeg": 40, "downtiltDeg": 2, "txPowerDbm": 22, "lineLossDb": 1.5, "otherLossDb": 0.5,
           "rxSensitivityDbm": -131})
}

fn project(sites: Vec<Value>, clutter: bool) -> Project {
    serde_json::from_value(json!({
        "name": "t",
        "data": {"demResolution": "arcSec1", "useClutter": clutter},
        "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                "kFactor": 1.3333, "timePct": 50, "locationPct": 50, "situationPct": 50, "variability": "accidental",
                "model": "auto", "clutterHeights": {"41": 15}, "terminalClutterLoss": true},
        "sites": sites,
        "links": [],
        "coverage": {"siteId": null, "frequencyMhz": 906.875, "polarization": "vertical", "rxHeightM": 2,
                     "rxGainDbi": 0, "rxLineLossDb": 0, "resolutionM": 30, "maxRadiusKm": 10, "output": "rxDbm",
                     "legend": []}
    }))
    .unwrap()
}

fn radio() -> Value {
    json!({"frequencyMhz": 906.875, "sf": 11, "bwKhz": 250})
}

fn target(id: &str, lat: f64, lon: f64) -> Value {
    json!({"id": id, "name": id, "lat": lat, "lon": lon, "antennaHeightM": 10, "antennaGainDbi": 2.15,
           "txPowerDbm": 22, "rxSensitivityDbm": null})
}

fn run_reach(p: &Project, ds: &Dataset, max_km: f64, targets: Vec<Value>) -> ReachResult {
    let req: ReachRequest =
        serde_json::from_value(json!({"siteId": "a", "radio": radio(), "maxDistanceKm": max_km, "targets": targets}))
            .unwrap();
    reach(p, &req, ds, &AntennaLibrary::load(None).unwrap(), |_| {}).unwrap()
}

fn link_json(a: &str, b: &str) -> Value {
    json!({"id": "l", "name": "l", "siteA": a, "siteB": b, "frequencyMhz": 906.875, "polarization": "vertical",
           "rainZone": "K", "customR001": null, "dn1": -200, "targetAvailabilityPct": 99, "alignAntennas": false})
}

#[test]
fn a_pair_matches_the_link_report() {
    let lib = AntennaLibrary::load(None).unwrap();
    let ds = dataset(60.0, true);
    let sites =
        vec![site("a", 41.52, -87.25, 25.0, json!("yagi-900-6el")), site("b", 41.58, -87.05, 12.0, Value::Null)];
    let mut p = project(sites, true);
    p.links = vec![serde_json::from_value(link_json("a", "b")).unwrap()];
    let want = link::analyze(&p, "l", &ds, &lib).unwrap();

    let req: MeshRequest = serde_json::from_value(json!({"radio": radio(), "maxDistanceKm": 50})).unwrap();
    let m = mesh(&p, &req, &ds, &lib, |_| {}).unwrap();
    let got = &m.pairs[0].pair;
    assert_eq!(got.path_loss_db, want.loss.total_db);
    assert_eq!(got.forward.rx_level_dbm, want.budget_ab.rx_level_dbm);
    assert_eq!(got.reverse.rx_level_dbm, want.budget_ba.rx_level_dbm);
    assert_eq!(got.forward.sensitivity_margin_db, Some(want.budget_ab.fade_margin_db));
    assert_eq!(got.worst_clearance_ratio, want.clearance.worst_ratio);
    assert_eq!(got.distance_km, want.distance_km);
    assert_eq!(got.bearing_deg, want.site_a.azimuth_deg);

    // The same far end as a known node: no line losses, 3 dBi of gain, so 1.5 + 0.5 + 3 dB more.
    let mut t = target("b", 41.58, -87.05);
    t["antennaHeightM"] = json!(12);
    t["antennaGainDbi"] = json!(3);
    let r = run_reach(&p, &ds, 50.0, vec![t]);
    let node = &r.nodes[0].pair;
    assert_eq!(node.path_loss_db, want.loss.total_db);
    assert!((node.forward.rx_level_dbm - (want.budget_ab.rx_level_dbm + 5.0)).abs() < 1e-9);
    assert!((node.reverse.rx_level_dbm - (want.budget_ba.rx_level_dbm + 5.0)).abs() < 1e-9);
}

/// The site's line loss, which holds the coax loss, costs the same whichever way the signal goes.
#[test]
fn line_loss_counts_when_sending_and_receiving() {
    const COAX_DB: f64 = 2.17;
    let lib = AntennaLibrary::load(None).unwrap();
    let ds = dataset(0.0, false);
    let run = |line_loss_db: f64| {
        let sites = vec![site("a", 41.55, -87.25, 30.0, Value::Null), site("b", 41.55, -87.20, 10.0, Value::Null)];
        let mut p = project(sites, false);
        p.sites[0].line_loss_db = line_loss_db;
        p.links = vec![serde_json::from_value(link_json("a", "b")).unwrap()];
        p.coverage.site_id = Some("a".into());
        p.coverage.max_radius_km = 1.0;
        let report = link::analyze(&p, "l", &ds, &lib).unwrap();
        let node = run_reach(&p, &ds, 50.0, vec![target("n", 41.55, -87.20)]).nodes.remove(0).pair;
        let (grid, _) = coverage::run(&p, &ds, &lib, |_| {}).unwrap();
        let levels = [
            report.budget_ab.fade_margin_db,
            report.budget_ba.fade_margin_db,
            node.forward.margin_db,
            node.reverse.margin_db,
        ];
        (levels, grid.values)
    };
    let (bare, bare_grid) = run(0.0);
    let (coax, coax_grid) = run(COAX_DB);
    for (b, c) in bare.iter().zip(coax) {
        assert!((b - c - COAX_DB).abs() < 1e-9, "{b} {c}");
    }
    let cells: Vec<_> = bare_grid.iter().zip(&coax_grid).filter(|(b, _)| b.is_finite()).collect();
    assert!(!cells.is_empty());
    assert!(cells.iter().all(|(b, c)| (f64::from(**b - **c) - COAX_DB).abs() < 1e-3));
}

#[test]
fn snr_follows_from_the_received_level() {
    let p = project(vec![site("a", 41.55, -87.25, 30.0, Value::Null)], false);
    let r = run_reach(&p, &dataset(0.0, false), 50.0, vec![target("n", 41.55, -87.20)]);
    let f = &r.nodes[0].pair.forward;
    // Noise floor for 250 kHz with a 6 dB noise figure is -114.0206 dBm; SF11 needs -17.5 dB.
    assert!((f.signal.noise_floor_dbm + 114.0206).abs() < 1e-3);
    assert!((f.signal.snr_margin_db - (f.rx_level_dbm + 114.0206 + 17.5)).abs() < 1e-3);
    assert_eq!(f.sensitivity_margin_db, None);
    assert_eq!(f.margin_db, f.signal.snr_margin_db);
}

#[test]
fn a_ridge_blocks_a_node_that_flat_ground_reaches() {
    let p = project(vec![site("a", 41.55, -87.20, 10.0, Value::Null)], false);
    let t = vec![target("n", 41.55, -87.10)];
    let flat = run_reach(&p, &dataset(0.0, false), 50.0, t.clone());
    let ridge = run_reach(&p, &dataset(300.0, false), 50.0, t);
    let (flat, ridge) = (&flat.nodes[0].pair, &ridge.nodes[0].pair);
    assert!(!ridge.line_of_sight && ridge.worst_clearance_ratio < flat.worst_clearance_ratio);
    assert!(ridge.path_loss_db > flat.path_loss_db + 15.0, "{} {}", ridge.path_loss_db, flat.path_loss_db);
    assert_ne!(flat.class, LinkClass::NoLink);
    assert_eq!(ridge.class, LinkClass::NoLink);
}

#[test]
fn the_weaker_direction_and_a_stated_sensitivity_decide() {
    let p = project(vec![site("a", 41.55, -87.25, 30.0, Value::Null)], false);
    let mut t = target("n", 41.55, -87.22);
    t["txPowerDbm"] = json!(10);
    t["rxSensitivityDbm"] = json!(-90);
    t["noiseRiseDb"] = json!(4);
    let r = run_reach(&p, &dataset(0.0, false), 50.0, vec![t]);
    let n = serde_json::to_value(&r.nodes[0]).unwrap();
    assert_eq!(n["forward"]["limitedBy"], "sensitivity");
    let rx = n["forward"]["rxLevelDbm"].as_f64().unwrap();
    assert!((n["forward"]["marginDb"].as_f64().unwrap() - (rx + 90.0 - 4.0)).abs() < 1e-9);
    let (f, v) = (n["forward"]["marginDb"].as_f64().unwrap(), n["reverse"]["marginDb"].as_f64().unwrap());
    assert_eq!(n["marginDb"].as_f64().unwrap(), f.min(v));
    assert_eq!(n["weaker"], if v < f { "reverse" } else { "forward" });
}

#[test]
fn skipped_nodes_are_counted_and_explained() {
    let p = project(vec![site("a", 41.55, -87.25, 30.0, Value::Null)], false);
    let mut approx = target("ok", 41.56, -87.24);
    approx["positionApproximate"] = json!(true);
    approx["assumed"] = json!(["antennaHeightM"]);
    let mut bad = target("bad", 41.56, -87.24);
    bad["antennaHeightM"] = json!(-5);
    let targets = vec![
        approx,
        bad,
        target("same", 41.55, -87.25),
        target("far", 41.42, -87.01),
        target("outside", 41.55, -87.31),
        target("nowhere", 95.0, -87.31),
    ];
    let mut ds = dataset(0.0, false);
    let r = run_reach(&p, &ds, 15.0, targets);
    assert_eq!((r.requested, r.evaluated, r.complete), (6, 1, false));
    assert!(r.nodes[0].position_approximate);
    assert_eq!(r.nodes[0].assumed, ["antennaHeightM"]);
    let reason = |id: &str| r.skipped.iter().find(|s| s.id == id).unwrap().reason;
    assert_eq!(reason("bad"), SkipReason::InvalidData);
    assert_eq!(reason("same"), SkipReason::TooClose);
    assert_eq!(reason("far"), SkipReason::TooFar);
    assert_eq!(reason("outside"), SkipReason::OutsideTerrain);
    assert_eq!(reason("nowhere"), SkipReason::InvalidData);
    assert_eq!(r.warnings.len(), 3);

    // A hole in the elevation data is not the same as low ground.
    let (x, y) = ds.dem.geo.to_pixel(LatLon::new(41.60, -87.20));
    for dy in 0..5 {
        for dx in 0..5 {
            ds.dem.data[(y as usize + dy - 2) * N + x as usize + dx - 2] = f32::NAN;
        }
    }
    let r = run_reach(&p, &ds, 15.0, vec![target("hole", 41.60, -87.20)]);
    assert_eq!(r.skipped[0].reason, SkipReason::NoElevation);
}

#[test]
fn only_the_nearest_nodes_are_kept_and_the_rest_reported() {
    let p = project(vec![site("a", 41.55, -87.25, 30.0, Value::Null)], false);
    let extra = MAX_LISTED_SKIPS + 5;
    let targets: Vec<Value> = (0..MAX_EVALUATED_TARGETS + extra)
        .rev()
        .map(|i| target(&i.to_string(), 41.55, -87.249 + i as f64 * 1e-6))
        .collect();
    let r = run_reach(&p, &dataset(0.0, false), 50.0, targets);
    assert_eq!(r.evaluated, MAX_EVALUATED_TARGETS);
    assert_eq!(r.skipped_counts.over_limit, extra);
    assert!(r.skipped_truncated && !r.complete);
    assert_eq!(r.skipped.len(), MAX_LISTED_SKIPS);
    assert_eq!(r.skipped[0].id, MAX_EVALUATED_TARGETS.to_string());
}

#[test]
fn mesh_finds_groups_and_single_points_of_failure() {
    // West and east sit low on either side of the ridge; only the site on top sees both.
    let sites = vec![
        site("west", 41.55, -87.20, 6.0, Value::Null),
        site("top", 41.55, RIDGE_LON, 10.0, Value::Null),
        site("east", 41.55, -87.10, 6.0, Value::Null),
        site("outside", 41.55, -86.90, 6.0, Value::Null),
    ];
    let p = project(sites, false);
    let ds = dataset(300.0, false);
    let lib = AntennaLibrary::load(None).unwrap();
    let seen = AtomicUsize::new(0);
    let run = |v: Value| {
        let req: MeshRequest = serde_json::from_value(v).unwrap();
        mesh(&p, &req, &ds, &lib, |x| {
            seen.fetch_max(x.done, Ordering::Relaxed);
        })
    };
    let m = run(json!({"siteIds": ["west", "top", "east"], "radio": radio(), "maxDistanceKm": 50})).unwrap();
    assert_eq!(m.pairs.len(), 3);
    assert!(m.connected && m.complete);
    assert_eq!(m.single_points_of_failure, ["top"]);
    assert_eq!(seen.load(Ordering::Relaxed), 3);

    let m = run(json!({"radio": radio(), "maxDistanceKm": 50})).unwrap();
    assert!(!m.connected && !m.complete);
    assert_eq!(m.components[1], ["outside"]);
    assert_eq!(m.skipped_counts.outside_terrain, 3);

    assert!(run(json!({"siteIds": ["west", "west"], "radio": radio(), "maxDistanceKm": 50})).is_err());
    assert!(run(json!({"siteIds": ["west"], "radio": radio(), "maxDistanceKm": 50})).is_err());
    assert!(run(json!({"radio": radio(), "maxDistanceKm": 0})).is_err());
    let mut r = radio();
    r["sf"] = json!(13);
    assert!(run(json!({"radio": r, "maxDistanceKm": 50})).is_err());
}

#[test]
fn too_many_mesh_sites_are_refused() {
    let sites = (0..=MAX_MESH_SITES)
        .map(|i| site(&i.to_string(), 41.55, -87.25 + i as f64 * 1e-3, 10.0, Value::Null))
        .collect();
    let p = project(sites, false);
    let req: MeshRequest = serde_json::from_value(json!({"radio": radio(), "maxDistanceKm": 50})).unwrap();
    let e = mesh(&p, &req, &dataset(0.0, false), &AntennaLibrary::load(None).unwrap(), |_| {}).unwrap_err();
    assert!(e.to_string().contains("Too many sites"));
}

#[test]
#[ignore = "timing and JSON shape, run with --nocapture"]
fn show_shape_and_speed() {
    let p = project(vec![site("a", 41.41, -87.29, 30.0, Value::Null)], true);
    let ds = dataset(60.0, true);
    let targets = (0..1000).map(|i| target("n", 41.60 + (i % 90) as f64 * 1e-3, -87.05 + (i / 90) as f64 * 1e-3));
    let t = std::time::Instant::now();
    let mut r = run_reach(&p, &ds, 50.0, targets.collect());
    println!("1000 nodes at about 30 km: {:?}", t.elapsed());
    r.nodes.truncate(1);
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
}
