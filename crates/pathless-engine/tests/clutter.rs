//! Land cover in links and coverage, on synthetic terrain.

use pathless_data::{DemResolution, GeoTransform, LatLon, Raster};
use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::clutter::{terminal_clutter_loss_db, woodland_db_per_m, STREET_WIDTH_M};
use pathless_engine::coverage;
use pathless_engine::dataset::Dataset;
use pathless_engine::link::{self, LinkReport};
use pathless_engine::project::{ClutterModel, CoverageOutput, Pol, Project};
use pathless_engine::propagation::{Method, PathModel};
use serde_json::json;

const PX: f64 = 1.0 / 3600.0;
const N: usize = 720;
const WEST: f64 = -87.20;
const NORTH: f64 = 41.60;
const F: f64 = 906.875;
const A: LatLon = LatLon { lat: 41.50, lon: -87.10 };

/// Rolling ground; `class` picks the land cover at a longitude.
fn dataset(class: impl Fn(f64) -> u8) -> Dataset {
    let geo = GeoTransform { origin_lon: WEST, origin_lat: NORTH, px_lon: PX, px_lat: -PX };
    let mut dem = Raster::filled(N, N, geo, 0f32, None);
    let mut lc = Raster::filled(N, N, geo, 0u8, Some(0));
    for i in 0..N * N {
        let (x, y) = (i % N, i / N);
        dem.data[i] = 200.0 + 4.0 * ((x as f32 * 0.05).sin() + (y as f32 * 0.03).cos());
        lc.data[i] = class(WEST + (x as f64 + 0.5) * PX);
    }
    Dataset { bbox: dem.bbox(), resolution: DemResolution::ArcSec1, dem, landcover: Some(lc), surface: None }
}

fn project(b: LatLon, heights: (f64, f64), f_mhz: f64, model: ClutterModel) -> Project {
    let site = |id: &str, p: LatLon, h: f64| {
        json!({"id": id, "name": id, "lat": p.lat, "lon": p.lon, "antennaHeightM": h, "antennaId": null,
               "azimuthDeg": 0, "downtiltDeg": 0, "txPowerDbm": 22, "lineLossDb": 0, "otherLossDb": 0,
               "rxSensitivityDbm": -131})
    };
    serde_json::from_value(json!({
        "name": "t",
        "data": {"demResolution": "arcSec1", "useClutter": true},
        "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                "kFactor": 1.3333, "timePct": 50, "locationPct": 50, "situationPct": 50, "variability": "accidental",
                "model": "auto", "clutterHeights": {"22": 6, "23": 10, "41": 15, "82": 1},
                "terminalClutterLoss": true, "clutterModel": model},
        "sites": [site("a", A, heights.0), site("b", b, heights.1)],
        "links": [{"id": "l", "name": "l", "siteA": "a", "siteB": "b", "frequencyMhz": f_mhz,
                   "polarization": "vertical", "rainZone": "K", "customR001": null, "dn1": -200,
                   "targetAvailabilityPct": 99}],
        "coverage": {"siteId": "a", "frequencyMhz": f_mhz, "polarization": "vertical", "rxHeightM": heights.1,
                     "rxGainDbi": 0, "rxLineLossDb": 0, "resolutionM": 200, "maxRadiusKm": 4,
                     "output": "pathLossDb", "legend": [{"value": 150, "color": "#1a9850"}]}
    }))
    .unwrap()
}

fn report(p: &Project, ds: &Dataset) -> LinkReport {
    link::analyze(p, "l", ds, &AntennaLibrary::load(None).unwrap()).unwrap()
}

fn east(km: f64) -> LatLon {
    LatLon::new(A.lat, A.lon + km / 83.3)
}

fn itm(p: &Project, heights: &[f64], step: f64, h: (f64, f64)) -> f64 {
    PathModel::new(&p.env, Method::Itm, F, Pol::Vertical, h.0, h.1).itm_loss(heights, step).unwrap().loss_db
}

#[test]
fn ends_in_houses_use_the_clutter_height_and_the_p2108_loss() {
    let ds = dataset(|_| 23);
    let p = project(east(2.0), (3.0, 20.0), F, ClutterModel::Itu);
    let r = report(&p, &ds);
    let end = terminal_clutter_loss_db(F, 3.0, 10.0, STREET_WIDTH_M);
    assert!(end > 5.0);
    assert_eq!((r.site_a.terminal_clutter_db, r.site_b.terminal_clutter_db), (end, 0.0));
    assert_eq!(r.loss.woodland_db, 0.0);
    let want = itm(&p, &r.profile.terrain_m, r.profile.distance_m[1], (10.0, 20.0)) + end;
    assert!((r.loss.total_db - want).abs() < 1e-9);
}

#[test]
fn solid_model_keeps_the_old_calculation() {
    let ds = dataset(|_| 41);
    let p = project(east(2.0), (3.0, 10.0), F, ClutterModel::Solid);
    let r = report(&p, &ds);
    let solid: Vec<f64> = r.profile.terrain_m.iter().zip(&r.profile.clutter_m).map(|(t, c)| t + c).collect();
    let ends: f64 = [3.0, 10.0].iter().map(|&h| terminal_clutter_loss_db(F, h, 15.0, 27.0)).sum();
    let want = itm(&p, &solid, r.profile.distance_m[1], (3.0, 10.0)) + ends;
    assert!((r.loss.total_db - want).abs() < 1e-9);
    let itu = report(&project(east(2.0), (3.0, 10.0), F, ClutterModel::Itu), &ds);
    assert!(r.loss.total_db > itu.loss.total_db + 10.0, "{} {}", r.loss.total_db, itu.loss.total_db);
}

#[test]
fn woodland_costs_its_depth_up_to_the_loss_over_the_canopy() {
    let belt = |width_m: f64| {
        let ds = dataset(move |lon| if (lon - east(2.0).lon).abs() * 83_300.0 < width_m / 2.0 { 41 } else { 82 });
        report(&project(east(4.0), (5.0, 5.0), F, ClutterModel::Itu), &ds).loss
    };
    let (none, thin, wide) = (belt(0.0), belt(50.0), belt(1500.0));
    assert_eq!(none.clutter_db, 0.0);
    let per_m = woodland_db_per_m(F);
    assert!(thin.woodland_db > 20.0 * per_m && thin.woodland_db < 100.0 * per_m, "{}", thin.woodland_db);
    assert!(wide.woodland_db > thin.woodland_db && wide.woodland_db < 40.0, "{}", wide.woodland_db);
    assert!((wide.total_db - none.total_db - wide.woodland_db).abs() < 1e-9);
}

#[test]
fn both_directions_lose_the_same() {
    let ds = dataset(|lon| if lon > east(1.2).lon { 41 } else { 22 });
    let p = project(east(3.0), (4.0, 8.0), F, ClutterModel::Itu);
    let mut q = p.clone();
    q.links[0].site_a = "b".into();
    q.links[0].site_b = "a".into();
    let (r, s) = (report(&p, &ds), report(&q, &ds));
    assert!(r.loss.woodland_db > 0.0);
    assert!((r.loss.clutter_db - s.loss.clutter_db).abs() < 0.2, "{} {}", r.loss.clutter_db, s.loss.clutter_db);
}

#[test]
fn coverage_matches_the_link_for_both_models() {
    let ds = dataset(|lon| [41, 82, 23, 22][((lon - WEST) * 300.0) as usize % 4]);
    let lib = AntennaLibrary::load(None).unwrap();
    for model in [ClutterModel::Itu, ClutterModel::Solid] {
        let p = project(east(2.0), (4.0, 2.0), F, model);
        assert_eq!(p.coverage.output, CoverageOutput::PathLossDb);
        let (g, _) = coverage::run(&p, &ds, &lib, |_| {}).unwrap();
        let mut checked = 0;
        for i in (0..g.values.len()).step_by(37).filter(|&i| g.values[i].is_finite()) {
            let b = LatLon::new(
                g.north - ((i / g.width) as f64 + 0.5) * g.dlat,
                g.west + ((i % g.width) as f64 + 0.5) * g.dlon,
            );
            let want = report(&project(b, (4.0, 2.0), F, model), &ds).loss.total_db;
            assert!((g.values[i] as f64 - want).abs() < 1.0, "{model:?} cell {i}: {} {want}", g.values[i]);
            checked += 1;
        }
        assert!(checked > 20, "{checked}");
    }
}

#[test]
fn microwave_links_do_not_depend_on_the_clutter_model() {
    let ds = dataset(|_| 41);
    let loss = |m| report(&project(east(3.0), (30.0, 30.0), 5800.0, m), &ds).loss.total_db;
    assert_eq!(loss(ClutterModel::Itu), loss(ClutterModel::Solid));
}
