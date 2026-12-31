//! Measured tree and building heights in links and coverage, on synthetic scenes.

use pathless_data::{geodesy, DemResolution, GeoTransform, LatLon, Raster};
use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::coverage;
use pathless_engine::dataset::{Dataset, Surface};
use pathless_engine::link::{self, LinkReport};
use pathless_engine::project::{ClutterModel, Project};
use serde_json::json;

const F: f64 = 906.875;
const A: LatLon = LatLon { lat: 41.50, lon: -87.10 };

/// Average height above ground, footprint share and land cover class of a cell.
type Cell = (f32, u8, u8);

/// Repeatable noise from 0 to 1 for a cell.
fn noise(x: usize, y: usize) -> f32 {
    let v = (x as u32).wrapping_mul(374_761_393).wrapping_add((y as u32).wrapping_mul(668_265_263));
    let v = (v ^ (v >> 13)).wrapping_mul(1_274_126_177);
    ((v ^ (v >> 16)) & 0xffff) as f32 / 65_535.0
}

/// 0.25 degrees of gently rolling ground around `A`; `scene` fills each cell.
fn dataset(resolution: DemResolution, scene: impl Fn(usize, usize) -> Cell) -> Dataset {
    let per_deg = f64::from(resolution.px_per_deg());
    let (n, px) = ((0.25 * per_deg) as usize, 1.0 / per_deg);
    // Half a cell off, so that `A` is in the middle of one.
    let half = 0.125 + px / 2.0;
    let geo = GeoTransform { origin_lon: A.lon - half, origin_lat: A.lat + half, px_lon: px, px_lat: -px };
    let mut dem = Raster::filled(n, n, geo, 0f32, None);
    let mut landcover = Raster::filled(n, n, geo, 0u8, Some(0));
    let mut height_m = Raster::filled(n, n, geo, 0f32, None);
    let mut building_pct = Raster::filled(n, n, geo, 0u8, None);
    for i in 0..n * n {
        let (x, y) = (i % n, i / n);
        let deg = |v: usize| v as f32 * px as f32 * 180.0;
        dem.data[i] = 200.0 + 2.0 * (deg(x).sin() + (0.6 * deg(y)).cos());
        (height_m.data[i], building_pct.data[i], landcover.data[i]) = scene(x, y);
    }
    let surface = Some(Surface { height_m, building_pct: Some(building_pct) });
    Dataset { bbox: dem.bbox(), resolution, dem, landcover: Some(landcover), surface }
}

/// Streets every fourth cell, 6 m houses on 17% of the others, and trees.
fn suburb(x: usize, y: usize) -> Cell {
    let trees = 12.0 * 0.3 * noise(x, y);
    if x % 4 == 0 || y % 6 == 0 {
        (0.5 * trees, 0, 22)
    } else {
        (trees + 6.0 * 0.17, 17, 22)
    }
}

/// Blocks of 8 to 40 m buildings with streets between them.
fn downtown(x: usize, y: usize) -> Cell {
    if x % 4 == 0 || y % 4 == 0 {
        return (0.5, 0, 24);
    }
    let roof = 8.0 + 32.0 * noise(x / 4, y / 4).powi(3);
    (roof * 0.7, 70, 24)
}

fn forest(x: usize, y: usize) -> Cell {
    (14.0 + 5.0 * noise(x, y), 0, 41)
}

fn open(x: usize, y: usize) -> Cell {
    (0.6 * noise(x, y), 0, 82)
}

fn project(b: LatLon, heights: (f64, f64), model: ClutterModel) -> Project {
    let site = |id: &str, p: LatLon, h: f64| {
        json!({"id": id, "name": id, "lat": p.lat, "lon": p.lon, "antennaHeightM": h, "antennaId": null,
               "azimuthDeg": 0, "downtiltDeg": 0, "txPowerDbm": 22, "lineLossDb": 0, "otherLossDb": 0,
               "rxSensitivityDbm": -131})
    };
    serde_json::from_value(json!({
        "name": "t",
        "data": {"demResolution": "arcSec1", "useClutter": true, "useSurface": true},
        "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                "kFactor": 1.3333, "timePct": 50, "locationPct": 50, "situationPct": 50, "variability": "accidental",
                "model": "auto", "clutterHeights": {"22": 6, "23": 10, "24": 20, "41": 15, "82": 1},
                "terminalClutterLoss": true, "clutterModel": model},
        "sites": [site("a", A, heights.0), site("b", b, heights.1)],
        "links": [{"id": "l", "name": "l", "siteA": "a", "siteB": "b", "frequencyMhz": F,
                   "polarization": "vertical", "rainZone": "K", "customR001": null, "dn1": -200,
                   "targetAvailabilityPct": 99}],
        "coverage": {"siteId": "a", "frequencyMhz": F, "polarization": "vertical", "rxHeightM": heights.1,
                     "rxGainDbi": 0, "rxLineLossDb": 0, "resolutionM": 200, "maxRadiusKm": 4,
                     "output": "pathLossDb", "legend": [{"value": 150, "color": "#1a9850"}]}
    }))
    .unwrap()
}

fn report(p: &Project, ds: &Dataset) -> LinkReport {
    link::analyze(p, "l", ds, &AntennaLibrary::load(None).unwrap()).unwrap()
}

/// `cargo test --release -p pathless-engine --test surface -- --ignored --nocapture`
#[test]
#[ignore = "prints old and new losses beside published curves"]
fn show_scenes() {
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    // Median loss between low terminals, P.1411-12 eq. (61), suburban.
    let p1411 = |km: f64| 9.5 + 45.0 * F.log10() + 40.0 * km.log10();
    // Okumura-Hata, suburban.
    let hata = |km: f64, hb: f64, hm: f64| {
        let a = (1.1 * F.log10() - 0.7) * hm - (1.56 * F.log10() - 0.8);
        let urban = 69.55 + 26.16 * F.log10() - 13.82 * hb.log10() - a + (44.9 - 6.55 * hb.log10()) * km.log10();
        urban - 2.0 * (F / 28.0).log10().powi(2) - 5.4
    };
    type Scene = fn(usize, usize) -> Cell;
    let scenes: [(&str, Scene); 4] = [("suburb", suburb), ("downtown", downtown), ("forest", forest), ("open", open)];
    for res in [DemResolution::ArcSec1, DemResolution::ArcSecThird] {
        for (name, scene) in scenes {
            let mut ds = dataset(res, scene);
            println!("{name}, {} cells: loss in dB over free space, median of 48 directions", res.id());
            for (ha, hb) in [(2.0, 2.0), (5.0, 5.0), (5.0, 1.5), (10.0, 1.5), (9.0, 9.0), (30.0, 1.5), (30.0, 30.0)] {
                let mut line = format!("  {ha:>2} m to {hb:>3} m");
                for km in [0.5, 1.0, 3.0, 8.0] {
                    let mut run = |surface: Option<Surface>| {
                        let all: Vec<_> = (0..48)
                            .map(|i| {
                                let b = geodesy::destination(A, i as f64 * 7.5, km * 1000.0 + 13.0 * i as f64);
                                report(&project(b, (ha, hb), ClutterModel::Itu), &ds).loss
                            })
                            .collect();
                        let parts = |f: fn(&link::LossReport) -> f64| median(all.iter().map(f).collect());
                        let r = (
                            parts(|l| l.total_db - l.fspl_db),
                            parts(|l| l.clutter_db - l.woodland_db - l.building_db),
                            parts(|l| l.building_db),
                            parts(|l| l.woodland_db),
                        );
                        std::mem::replace(&mut ds.surface, surface).map(|s| (s, r)).ok_or(r)
                    };
                    let (surface, new) = run(None).ok().unwrap();
                    let old = run(Some(surface)).err().unwrap();
                    let free = 32.45 + 20.0 * (F * km).log10();
                    let curve = if ha == 30.0 && hb < 10.0 { hata(km, ha, hb) } else { p1411(km) } - free;
                    line += &format!(
                        " | {km} km old {:.0} new {:.0} ({:.0}+{:.0}+{:.0}) curve {curve:.0}",
                        old.0, new.0, new.1, new.2, new.3
                    );
                }
                println!("{line}");
            }
        }
    }
}

fn links(p: &Project, ds: &Dataset) -> String {
    serde_json::to_string(&report(p, ds)).unwrap()
}

/// Suburb, forest, downtown and fields side by side.
fn patchwork(x: usize, y: usize) -> Cell {
    [suburb, forest, downtown, open][(x / 25 + y / 40) % 4](x, y)
}

#[test]
fn without_a_height_the_land_cover_decides_as_before() {
    let mut ds = dataset(DemResolution::ArcSec1, patchwork);
    // Heights only far from every path below.
    let s = ds.surface.as_mut().unwrap();
    let width = s.height_m.width;
    for (i, h) in s.height_m.data.iter_mut().enumerate() {
        if i / width > 60 {
            *h = f32::NAN;
        }
    }
    let lib = AntennaLibrary::load(None).unwrap();
    let ends: Vec<LatLon> = (0..12).map(|i| geodesy::destination(A, 30.0 * i as f64, 3_300.0)).collect();
    let p = project(ends[3], (4.0, 2.0), ClutterModel::Itu);
    let results = |ds: &Dataset| {
        let all: Vec<_> = ends.iter().map(|b| links(&project(*b, (4.0, 2.0), ClutterModel::Itu), ds)).collect();
        let (grid, summary) = coverage::run(&p, ds, &lib, |_| {}).unwrap();
        (all, grid.values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), summary.model, summary.warnings)
    };
    let unknown = results(&ds);
    ds.surface = None;
    assert!(unknown == results(&ds));
    assert_eq!(unknown.2, "Longley-Rice ITM");
}

#[test]
fn the_solid_model_ignores_measured_heights() {
    let mut ds = dataset(DemResolution::ArcSec1, patchwork);
    let p = project(geodesy::destination(A, 70.0, 5_000.0), (4.0, 2.0), ClutterModel::Solid);
    let with = links(&p, &ds);
    ds.surface = None;
    assert_eq!(with, links(&p, &ds));
}

#[test]
fn both_directions_lose_the_same_and_coverage_agrees() {
    let lib = AntennaLibrary::load(None).unwrap();
    for res in [DemResolution::ArcSec1, DemResolution::ArcSecThird] {
        let ds = dataset(res, patchwork);
        for i in 0..24 {
            let p = project(geodesy::destination(A, 15.0 * i as f64, 4_000.0), (5.0, 2.0), ClutterModel::Itu);
            let mut q = p.clone();
            (q.links[0].site_a, q.links[0].site_b) = ("b".into(), "a".into());
            let (r, s) = (report(&p, &ds).loss, report(&q, &ds).loss);
            assert!((r.clutter_db - s.clutter_db).abs() < 0.2, "{i}: {r:?} {s:?}");
        }
        let p = project(A, (5.0, 2.0), ClutterModel::Itu);
        let (g, summary) = coverage::run(&p, &ds, &lib, |_| {}).unwrap();
        assert!(summary.model.ends_with("measured trees and buildings"), "{}", summary.model);
        assert!(summary.warnings.is_empty(), "{:?}", summary.warnings);
        let mut off = Vec::new();
        for i in (0..g.values.len()).step_by(19).filter(|&i| g.values[i].is_finite()) {
            let b = LatLon::new(
                g.north - ((i / g.width) as f64 + 0.5) * g.dlat,
                g.west + ((i % g.width) as f64 + 0.5) * g.dlon,
            );
            let want = report(&project(b, (5.0, 2.0), ClutterModel::Itu), &ds).loss.total_db;
            off.push((g.values[i] as f64 - want).abs());
        }
        // The two count points along a path from slightly different distances,
        // which can move one point into the next cell.
        off.sort_by(f64::total_cmp);
        assert!(off.len() > 40);
        println!("{} median {} worst {}", res.id(), off[off.len() / 2], off[off.len() - 1]);
        assert!(off[off.len() * 9 / 10] < 0.5, "{off:?}");
    }
}

/// Cell of `A` in a dataset at `resolution`.
fn home(resolution: DemResolution) -> usize {
    (0.125 * f64::from(resolution.px_per_deg())) as usize
}

#[test]
fn an_antenna_on_its_own_house_is_not_buried_but_the_neighbour_sees_the_house() {
    for res in [DemResolution::ArcSec1, DemResolution::ArcSecThird] {
        let at = home(res);
        // One 8 m house around A in open fields.
        let ds = dataset(res, |x, y| if (x, y) == (at, at) { (6.4, 80, 82) } else { (0.0, 0, 82) });
        for h in [3.0, 5.0, 9.0] {
            let r = report(&project(geodesy::destination(A, 80.0, 3_000.0), (h, 9.0), ClutterModel::Itu), &ds);
            assert_eq!(r.loss.clutter_db, 0.0, "{h} m on its own house");
        }
        // Someone 60 m east with the house in the way, and with it behind them.
        let street = geodesy::destination(A, 90.0, 60.0);
        let mut p = project(geodesy::destination(A, 270.0, 3_000.0), (1.5, 9.0), ClutterModel::Itu);
        (p.sites[0].lat, p.sites[0].lon) = (street.lat, street.lon);
        let behind = report(&p, &ds);
        assert!((5.0..20.0).contains(&behind.site_a.terminal_clutter_db), "{:?}", behind.loss);
        let away = geodesy::destination(A, 90.0, 3_000.0);
        (p.sites[1].lat, p.sites[1].lon) = (away.lat, away.lon);
        assert_eq!(report(&p, &ds).loss.clutter_db, 0.0);
    }
}

#[test]
fn buildings_between_the_ends_cost_up_to_a_limit_and_trees_cost_less() {
    let row = |height: f32, pct: u8| {
        let at = home(DemResolution::ArcSec1);
        let ds = dataset(DemResolution::ArcSec1, move |x, _| {
            if (at + 40..at + 42).contains(&x) {
                (height, pct, 82)
            } else {
                (0.0, 0, 82)
            }
        });
        report(&project(geodesy::destination(A, 90.0, 2_500.0), (6.0, 6.0), ClutterModel::Itu), &ds).loss
    };
    let (none, low, high, tower) = (row(0.0, 0), row(8.0, 100), row(15.0, 100), row(80.0, 100));
    assert_eq!(none.clutter_db, 0.0);
    assert!(low.building_db > 3.0 && high.building_db > low.building_db, "{low:?} {high:?}");
    assert!((tower.building_db - 24.5).abs() < 0.5, "{tower:?}");
    assert!((high.total_db - none.total_db - high.building_db).abs() < 1e-9);
    let trees = row(15.0, 0);
    assert_eq!(trees.building_db, 0.0);
    assert!(trees.woodland_db > 3.0 && trees.woodland_db < 11.0 && trees.woodland_db < high.building_db, "{trees:?}");
}

#[test]
fn a_clearing_in_the_woods_has_no_trees_over_it() {
    let at = home(DemResolution::ArcSec1);
    let ds = dataset(DemResolution::ArcSec1, |x, y| {
        let clear = x.abs_diff(at) < 6 && y.abs_diff(at) < 6;
        if clear {
            (0.0, 0, 41)
        } else {
            forest(x, y)
        }
    });
    let r = report(&project(geodesy::destination(A, 90.0, 3_000.0), (2.0, 2.0), ClutterModel::Itu), &ds);
    assert_eq!(r.site_a.terminal_clutter_db, 0.0);
    assert!(r.site_b.terminal_clutter_db > 15.0 && r.loss.woodland_db > 5.0, "{:?}", r.loss);
}

#[test]
fn partly_measured_results_say_so() {
    let mut ds = dataset(DemResolution::ArcSec1, suburb);
    let height = &mut ds.surface.as_mut().unwrap().height_m;
    let half = height.width / 2 + 30;
    for (i, h) in height.data.iter_mut().enumerate() {
        if i % height.width > half {
            *h = f32::NAN;
        }
    }
    let p = project(geodesy::destination(A, 90.0, 3_000.0), (5.0, 2.0), ClutterModel::Itu);
    let r = report(&p, &ds);
    let says = |w: &[String]| w.iter().any(|w| w.starts_with("Measured tree and building heights cover"));
    assert!(r.model.ends_with("measured trees and buildings") && says(&r.warnings), "{} {:?}", r.model, r.warnings);
    let (_, c) = coverage::run(&p, &ds, &AntennaLibrary::load(None).unwrap(), |_| {}).unwrap();
    assert!(says(&c.warnings), "{:?}", c.warnings);
}
