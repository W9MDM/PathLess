//! Measured heights from the tile cache into a dataset, and what happens without them.

use std::io::{Read as _, Write as _};

use pathless_data::{cache, BBox, DataManager, DemResolution, TilePlan};
use pathless_engine::dataset::{load_area, plan_area};
use pathless_engine::project::Project;
use serde_json::json;

const AREA: BBox = BBox::new(-86.20, 39.70, -86.10, 39.80);

fn project(use_surface: bool) -> Project {
    serde_json::from_value(json!({
        "name": "t",
        "data": {"demResolution": "arcSec1", "useClutter": false, "useSurface": use_surface},
        "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                "kFactor": 1.3333, "timePct": 50, "locationPct": 50, "situationPct": 50, "variability": "accidental",
                "model": "auto", "clutterHeights": {"41": 15}},
        "sites": [], "links": [],
        "coverage": {"siteId": null, "frequencyMhz": 906.875, "polarization": "vertical", "rxHeightM": 2,
                     "rxGainDbi": 0, "rxLineLossDb": 0, "resolutionM": 30, "maxRadiusKm": 10, "output": "rxDbm",
                     "legend": []}
    }))
    .unwrap()
}

/// A manager whose state servers always answer 429.
fn manager(tag: &str) -> DataManager {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.read(&mut [0u8; 4096]);
            let _ = s.write_all(b"HTTP/1.1 429 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let dir = std::env::temp_dir().join(format!("pathless-surface-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    DataManager::new(Some(dir)).unwrap().with_state_servers(&url, &url)
}

fn fill_f32(plan: TilePlan, value: f32) {
    for t in plan.tiles {
        let h = cache::TileHeader::new("f32", &t.source, DemResolution::ArcSec1.grid(), t.tx, t.ty);
        let data = vec![value; (t.width * t.height) as usize];
        cache::write_atomic(&t.path, &cache::encode_f32(h, &data).unwrap()).unwrap();
    }
}

#[tokio::test]
async fn heights_and_buildings_reach_the_dataset() {
    let dm = manager("full");
    let res = DemResolution::ArcSec1;
    fill_f32(dm.plan_elevation(&AREA, res), 200.0);
    fill_f32(dm.plan_surface(&AREA, res), 212.0);

    // The building servers are busy: heights are used without them, and it says so.
    let (ds, notes) = load_area(&dm, &project(true), AREA, |_| {}).await.unwrap();
    let s = ds.surface.as_ref().unwrap();
    assert!(s.height_m.data.iter().all(|h| *h == 12.0) && s.building_pct.is_none());
    assert_eq!((s.height_m.width, s.height_m.height), (ds.dem.width, ds.dem.height));
    assert!(notes.len() == 1 && notes[0].contains("Building outlines"), "{notes:?}");

    for t in dm.plan_buildings(&AREA, res).tiles {
        let h = cache::TileHeader::new("u8", &t.source, res.grid(), t.tx, t.ty);
        let data = vec![35u8; (t.width * t.height) as usize];
        cache::write_atomic(&t.path, &cache::encode_u8(h, &data, 0).unwrap()).unwrap();
    }
    let (ds, notes) = load_area(&dm, &project(true), AREA, |_| {}).await.unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(ds.surface.as_ref().unwrap().building_pct.as_ref().unwrap().data[0], 35);
    let status = serde_json::to_value(ds.status()).unwrap();
    assert_eq!(status["surface"], json!({"knownPct": 100.0, "tallestM": 12.0, "buildings": true}));

    let plan = plan_area(&dm, &project(true), AREA);
    assert_eq!((plan.surface.unwrap().cached, plan.buildings.unwrap().to_download), (1, 0));
    assert!(plan_area(&dm, &project(false), AREA).surface.is_none());
    let (ds, notes) = load_area(&dm, &project(false), AREA, |_| {}).await.unwrap();
    assert!(ds.surface.is_none() && notes.is_empty());
    let _ = std::fs::remove_dir_all(dm.cache_dir());
}

#[tokio::test]
async fn without_measured_heights_the_rest_still_loads() {
    let dm = manager("none");
    let res = DemResolution::ArcSec1;
    fill_f32(dm.plan_elevation(&AREA, res), 200.0);
    let (ds, notes) = load_area(&dm, &project(true), AREA, |_| {}).await.unwrap();
    assert!(ds.surface.is_none());
    assert!(notes.len() == 1 && notes[0].contains("could not be loaded"), "{notes:?}");

    // Only voids, as beyond the state line.
    fill_f32(dm.plan_surface(&AREA, res), f32::NAN);
    let (ds, notes) = load_area(&dm, &project(true), AREA, |_| {}).await.unwrap();
    assert!(ds.surface.is_none());
    assert!(notes[0].contains("only cover Indiana"), "{notes:?}");

    let ohio = BBox::new(-83.1, 39.9, -83.0, 40.0);
    fill_f32(dm.plan_elevation(&ohio, res), 200.0);
    let (_, notes) = load_area(&dm, &project(true), ohio, |_| {}).await.unwrap();
    assert!(notes[0].contains("only cover Indiana"), "{notes:?}");
    assert!(plan_area(&dm, &project(true), ohio).surface.is_none());
    let _ = std::fs::remove_dir_all(dm.cache_dir());
}
