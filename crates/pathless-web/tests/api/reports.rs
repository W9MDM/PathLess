//! Signal reports: what is stored, who sees it, and the prediction beside it.

use pathless_engine::project::DemChoice;
use pathless_web::nodes;

use super::discord_login::{needs_login, Site};
use super::node_layers::{ago, core, feed, tastic};
use super::*;

const COMMANDS: [&str; 4] = ["submit_report", "list_reports", "delete_report", "delete_all_reports"];

async fn with_nodes() -> Site {
    let (at, fake) = feed().await;
    let site = Site::with_feed(Some(at)).await;
    fill_cache(&site.s.dir);
    // Only what fill_cache wrote, so that nothing is downloaded.
    set(&site, |s| {
        s.node_feed_url = "https://hopwatch.example.org".into();
        s.dem_resolutions = vec![DemChoice::ArcSec1];
        s.surface_enabled = false;
    });
    let near = tastic(1, 41.6123457, -87.2123457, &ago(1));
    *fake.meshtastic.lock().unwrap() = Some(json!({"nodes": [near]}));
    let other = core('a', json!(41.6000001), json!(-87.1500001), &ago(1), "x");
    *fake.meshcore.lock().unwrap() = Some(json!({"nodes": [other]}));
    nodes::poll(&site.s.state).await;
    site
}

fn set(site: &Site, change: impl FnOnce(&mut Settings)) {
    let mut s = (*site.s.state.store.get()).clone();
    change(&mut s);
    site.s.state.store.save(s).unwrap();
}

fn said(change: impl FnOnce(&mut Value)) -> Value {
    let mut r = json!({
        "lat": 41.600_000_000_000_01, "lon": -87.2, "network": "meshtastic", "nodeId": "!00000001", "outcome": "direct",
        "snrDb": -7.25, "place": "outside", "antennaHeightM": 1.5, "deviceId": "heltec-wifi-lora-32-v3",
        "txPowerDbm": 21, "antennaGainDbi": 2, "presetId": "meshtastic-long-fast", "nodeHeightM": null, "note": " by the barn "
    });
    change(&mut r);
    json!({"report": r})
}

impl Site {
    async fn report(&self, cookie: &str, change: impl FnOnce(&mut Value)) -> Value {
        let job = self.s.finish(&self.s.post("submit_report", cookie, said(change)).await, cookie).await;
        assert_eq!(job["state"], "done", "{job}");
        job["result"].clone()
    }

    async fn reports(&self, cookie: &str) -> Vec<Value> {
        let r = self.s.post("list_reports", cookie, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body["reports"].as_array().unwrap().clone()
    }
}

#[tokio::test]
async fn a_report_is_stored_exactly_with_its_prediction() {
    let site = with_nodes().await;
    let ann = site.log_in("").await;
    let made = site.report(&ann, |_| {}).await;
    let (r, p) = (&made["report"], &made["prediction"]);
    assert_eq!(
        (&r["lat"], &r["note"], &r["preset"]),
        (&json!(41.600_000_000_000_01), &json!("by the barn"), &json!("LongFast"))
    );
    assert_eq!(
        (&r["node"]["id"], &r["node"]["antennaHeightM"], &r["node"]["txPowerDbm"]),
        (&json!("!00000001"), &json!(5.0), &json!(21.0))
    );
    assert!((r["distanceKm"].as_f64().unwrap() - 1.71).abs() < 0.02, "{r}");
    assert!(r["node"]["silentHours"].as_f64().unwrap() < 1.1);
    let t = &p["typical"];
    assert!(t["marginDb"].is_f64() && t["class"].is_string() && t["fromNode"]["snrDb"].is_f64(), "{p}");
    // There are no measured heights in this cache, so nothing claims to have used them.
    assert!(p["measured"].is_null(), "{p}");
    assert_eq!((&p["noiseRiseDb"], &p["version"]), (&json!(5.0), &json!(env!("CARGO_PKG_VERSION"))));
    assert_eq!(site.reports(&ann).await, std::slice::from_ref(&made));
    assert_eq!(site.s.state.memory.used(), 0);

    // Power counts one way, gain both ways, and a higher node is heard better.
    let level = |v: &Value, k: &str| v["prediction"]["typical"][k]["rxLevelDbm"].as_f64().unwrap();
    let louder = site.report(&ann, |r| r["txPowerDbm"] = json!(27)).await;
    let gain = site.report(&ann, |r| r["antennaGainDbi"] = json!(5)).await;
    let high = site.report(&ann, |r| r["nodeHeightM"] = json!(40)).await;
    let diff = |v: &Value, k: &str| (level(v, k) - level(&made, k)).round();
    assert_eq!((diff(&louder, "toNode"), diff(&louder, "fromNode")), (6.0, 0.0));
    assert_eq!((diff(&gain, "toNode"), diff(&gain, "fromNode")), (3.0, 3.0));
    assert!(level(&high, "fromNode") > level(&made, "fromNode"));
}

#[tokio::test]
async fn only_the_author_and_the_admin_see_a_report() {
    let site = with_nodes().await;
    let ann = site.log_in_as("111", "Ann").await;
    let bob = site.log_in_as("222", "Bob").await;
    let hers = site.report(&ann, |_| {}).await;
    let his = site.report(&bob, |r| {
        r["outcome"] = json!("none");
        r["snrDb"] = json!(null);
    });
    let his = his.await;
    assert_eq!((site.reports(&ann).await, site.reports(&bob).await), (vec![hers.clone()], vec![his.clone()]));
    assert!(hers.get("user").is_none());
    let taken = site.s.post("delete_report", &bob, json!({"id": hers["id"]})).await;
    let unknown = site.s.post("delete_report", &bob, json!({"id": 999})).await;
    assert_eq!((taken.status, &taken.body), (StatusCode::NOT_FOUND, &unknown.body));

    let stranger = site.s.new_session().await;
    for command in COMMANDS {
        for cookie in ["", &stranger] {
            let mut body = said(|_| {});
            body["id"] = hers["id"].clone();
            assert!(needs_login(&site.s.post(command, cookie, body).await), "{command}");
        }
    }
    let (admin, csrf) = site.s.login().await;
    let token = [("x-csrf-token", csrf.as_str())];
    for command in ["admin/reports", "admin/delete_report"] {
        let body = json!({"id": hers["id"]});
        assert_eq!(site.s.post(command, &ann, body.clone()).await.status, StatusCode::UNAUTHORIZED);
        assert_eq!(site.s.post(command, &admin, body).await.status, StatusCode::FORBIDDEN);
    }
    let all = site.s.post_with("admin/reports", &admin, &token, json!({})).await.body;
    assert_eq!((&all["total"], &all["counted"], &all["reports"][0]["user"]), (&json!(2), &json!(2), &json!("Bob")));
    let s = &all["scores"]["typical"];
    assert_eq!(s["right"].as_u64().unwrap() + s["tooLow"].as_u64().unwrap() + s["tooHigh"].as_u64().unwrap(), 2, "{s}");
    assert_eq!(all["scores"]["measured"]["right"], 0);
    let gone = site.s.post_with("admin/delete_report", &admin, &token, json!({"id": his["id"]})).await;
    assert_eq!(gone.status, StatusCode::OK);
    assert!(site.reports(&bob).await.is_empty());
    assert_eq!(site.s.post("delete_all_reports", &ann, json!({})).await.body["deleted"], 1);
    assert!(site.reports(&ann).await.is_empty());
}

#[tokio::test]
async fn bad_reports_and_limits_are_refused() {
    let site = with_nodes().await;
    let ann = site.log_in("").await;
    type Change = fn(&mut Value);
    let bad: [(Change, &str); 12] = [
        (|r| r["nodeId"] = json!("!deadbeef"), "not on the map"),
        (|r| r["network"] = json!("aprs"), "another network"),
        (|r| r["presetId"] = json!("meshcore-usa"), "another network"),
        (|r| r["presetId"] = json!("nope"), "modem preset"),
        (|r| r["deviceId"] = json!("nope"), "catalog"),
        (|r| r["lat"] = json!(30.0), "outside Indiana"),
        (|r| r["lat"] = json!(39.0), "km away"),
        (|r| r["antennaHeightM"] = json!(0), "Antenna height"),
        (|r| r["outcome"] = json!("none"), "SNR"),
        (|r| r["outcome"] = json!("great"), "great"),
        (|r| r["note"] = json!("x".repeat(301)), "note"),
        (|r| r["email"] = json!("x"), "email"),
    ];
    for (change, text) in bad {
        let r = site.s.post("submit_report", &ann, said(change)).await;
        assert!(r.status.is_client_error() && r.error().contains(text), "{text}: {} {}", r.status, r.body);
    }
    assert!(site.reports(&ann).await.is_empty());

    let config = async || site.s.post("web_config", &ann, json!({})).await.body["reports"].clone();
    assert_eq!(config().await, true);
    set(&site, |s| s.max_reports_per_user = 1);
    site.report(&ann, |_| {}).await;
    assert_eq!(site.s.post("submit_report", &ann, said(|_| {})).await.status, StatusCode::CONFLICT);
    set(&site, |s| s.max_reports_per_user = 0);
    assert_eq!(config().await, false);
    assert_eq!(site.s.post("submit_report", &ann, said(|_| {})).await.status, StatusCode::FORBIDDEN);
    // What is there can still be seen and deleted.
    assert_eq!(site.reports(&ann).await.len(), 1);
    assert_eq!(site.s.post("delete_all_reports", &ann, json!({})).await.body["deleted"], 1);
}

#[tokio::test]
async fn measured_heights_give_a_second_prediction() {
    let site = with_nodes().await;
    set(&site, |s| s.surface_enabled = true);
    let dm = DataManager::new(Some(site.s.dir.join("cache"))).unwrap();
    let area = BBox::new(-87.35, 41.5, -87.05, 41.75);
    let grid = DemResolution::ArcSec1.grid();
    for t in dm.plan_surface(&area, DemResolution::ArcSec1).tiles {
        let h = cache::TileHeader::new("f32", &t.source, grid, t.tx, t.ty);
        let data = vec![200.0f32; (t.width * t.height) as usize];
        cache::write_atomic(&t.path, &cache::encode_f32(h, &data).unwrap()).unwrap();
    }
    for t in dm.plan_buildings(&area, DemResolution::ArcSec1).tiles {
        let h = cache::TileHeader::new("u8", &t.source, grid, t.tx, t.ty);
        cache::write_atomic(&t.path, &cache::encode_u8(h, &vec![0u8; (t.width * t.height) as usize], 0).unwrap())
            .unwrap();
    }
    let ann = site.log_in("").await;
    let made = site.report(&ann, |_| {}).await;
    let margin = |k: &str| made["prediction"][k]["marginDb"].as_f64().unwrap();
    // The land cover says forest, and the measurement says that nothing stands there.
    assert!(margin("measured") > margin("typical") + 3.0, "{}", made["prediction"]);
    set(&site, |s| s.surface_enabled = false);
    assert!(site.report(&ann, |_| {}).await["prediction"]["measured"].is_null());
}

#[tokio::test]
async fn opening_the_page_counts_one_visitor_per_address() {
    let site = Site::new().await;
    for ip in ["203.0.113.5", "203.0.113.5", "203.0.113.6"] {
        site.s.post_with("web_config", "", &[("cf-connecting-ip", ip)], json!({})).await;
    }
    let (admin, csrf) = site.s.login().await;
    let all = site.s.post_with("admin/overview", &admin, &[("x-csrf-token", csrf.as_str())], json!({})).await.body;
    assert_eq!(all["visitors"][0]["visitors"], 2, "{}", all["visitors"]);
    assert!(!std::fs::read(site.s.dir.join("pathless.db")).unwrap().windows(11).any(|w| w == b"203.0.113.5"));
}
