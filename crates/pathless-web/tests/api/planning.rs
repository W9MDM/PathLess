//! Planner jobs on flat test terrain with nodes from the stand-in feed.

use pathless_web::nodes;

use super::node_layers::{ago, core, site, tastic};
use super::*;

fn radio(frequency_mhz: f64) -> Value {
    json!({"frequencyMhz": frequency_mhz, "sf": 11, "bwKhz": 250})
}

fn reach(change: impl FnOnce(&mut Value)) -> Value {
    let mut request = json!({
        "siteId": "a", "radio": radio(906.875), "maxDistanceKm": 8,
        "defaults": {"antennaHeightM": 6, "antennaGainDbi": 2, "txPowerDbm": 20},
    });
    change(&mut request);
    json!({"project": project(), "request": request})
}

fn warned(result: &Value, text: &str) -> bool {
    result["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(text))
}

async fn with_nodes() -> Server {
    let (s, fake) = site().await;
    fill_cache(&s.dir);
    let mut unknown = tastic(1, 41.6123457, -87.2123457, &ago(1));
    unknown["hw_model"] = json!("NOT_IN_ANY_CATALOG");
    let old = tastic(2, 41.6223457, -87.2223457, &ago(24 * 10));
    let far = tastic(3, 41.7123457, -87.0723457, &ago(1));
    *fake.meshtastic.lock().unwrap() = Some(json!({"nodes": [unknown, old, far]}));
    let near = core('a', json!(41.6000001), json!(-87.1500001), &ago(1), "x");
    *fake.meshcore.lock().unwrap() = Some(json!({"nodes": [near]}));
    nodes::poll(&s.state).await;
    s
}

#[tokio::test]
async fn reach_uses_known_nodes_and_leaves_loaded_terrain_alone() {
    let s = with_nodes().await;
    let me = s.new_session().await;
    let fetch = s.post("fetch_data", &me, args()).await;
    let loaded = s.finish(&fetch, &me).await["result"].clone();
    let held = s.state.memory.used();

    let r = s.post("plan_reach", &me, reach(|_| {})).await;
    let job = s.finish(&r, &me).await;
    assert_eq!(job["state"], "done", "{job}");
    let result = &job["result"];
    assert_eq!((&result["requested"], &result["evaluated"]), (&json!(3), &json!(3)), "{result}");
    let node = result["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "!00000001").unwrap();
    assert_eq!(node["assumed"], json!(["antennaHeightM", "antennaGainDbi", "txPowerDbm"]));
    assert_eq!((&node["hardware"]["txPowerDbm"], &node["hardware"]["device"]), (&json!(20.0), &json!(null)));
    assert!(node["marginDb"].is_f64() && node["forward"]["rxLevelDbm"].is_f64());
    assert!(warned(result, "about 31 m"), "{}", result["warnings"]);
    assert_eq!(job["progress"]["stage"], "planner");

    assert_eq!(s.post("data_status", &me, json!({})).await.body, loaded);
    assert_eq!(s.state.memory.used(), held);

    let recent = reach(|r| {
        r["maxAgeDays"] = json!(2);
        r["networks"] = json!(["meshtastic"]);
    });
    let job = s.finish(&s.post("plan_reach", &me, recent).await, &me).await;
    assert_eq!((&job["result"]["requested"], &job["result"]["nodes"][0]["id"]), (&json!(1), &json!("!00000001")));
    let picked = reach(|r| r["devices"] = json!({"!00000001": "heltec-wifi-lora-32-v3"}));
    let job = s.finish(&s.post("plan_reach", &me, picked).await, &me).await;
    let louder = job["result"]["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "!00000001").unwrap();
    assert_eq!((&louder["hardware"]["txPowerDbm"], &louder["hardware"]["chosen"]), (&json!(21.0), &json!(true)));
    let gain = |n: &Value| n["reverse"]["marginDb"].as_f64().unwrap();
    assert!((gain(louder) - gain(node) - 1.0).abs() < 1e-6, "one dB more power gives one dB more margin");
    let none = reach(|r| r["maxDistanceKm"] = json!(0.5));
    let job = s.finish(&s.post("plan_reach", &me, none).await, &me).await;
    assert_eq!(job["result"]["requested"], 0);
    assert!(warned(&job["result"], "No known nodes"));
}

#[tokio::test]
async fn mesh_links_the_sites_without_loaded_terrain() {
    let s = Server::new();
    fill_cache(&s.dir);
    let request = json!({"radio": radio(906.875), "maxDistanceKm": 10});
    let r = s.post("plan_mesh", "", json!({"project": project(), "request": request})).await;
    let me = r.cookie();
    let job = s.finish(&r, &me).await;
    assert_eq!(job["state"], "done", "{job}");
    let result = &job["result"];
    assert_eq!((&result["siteIds"], &result["complete"]), (&json!(["a", "b"]), &json!(true)));
    assert_eq!(result["pairs"].as_array().unwrap().len(), 1);
    assert!(warned(result, "about 31 m"));
    assert!(s.post("data_status", &me, json!({})).await.body.is_null());
    assert_eq!(s.state.memory.used(), 0);
}

#[tokio::test]
async fn planner_requests_are_checked_before_queueing() {
    let s = with_nodes().await;
    let c = s.post("web_config", "", json!({})).await.body;
    assert_eq!(c["limits"]["maxPlannerKm"], 80.0);
    type Change = fn(&mut Value);
    let bad: [(Change, &str); 8] = [
        (|r| r["radio"] = radio(433.0), "902 to 928 MHz"),
        (|r| r["radio"]["sf"] = json!(20), "preading"),
        (|r| r["maxDistanceKm"] = json!(81), "Maximum distance"),
        (|r| r["siteId"] = json!("nope"), "Choose a site"),
        (|r| r["networks"] = json!(["lorawan"]), "Unknown network"),
        (|r| r["defaults"]["txPowerDbm"] = json!(500), "transmit power"),
        (|r| r["maxAgeDays"] = json!(-1), "Node age"),
        (|r| r["devices"] = json!({"!00000001": "nope"}), "not in the catalog"),
    ];
    for (change, text) in bad {
        let r = s.post("plan_reach", "", reach(change)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{text}");
        assert!(r.error().contains(text), "{} / {text}", r.error());
    }
    let mesh = |project: Value, request: Value| json!({"project": project, "request": request});
    let one = mesh(project(), json!({"radio": radio(906.875), "maxDistanceKm": 10, "siteIds": ["a"]}));
    assert!(s.post("plan_mesh", "", one).await.error().contains("at least two"));
    let off_band = mesh(project(), json!({"radio": radio(869.5), "maxDistanceKm": 10}));
    assert!(s.post("plan_mesh", "", off_band).await.error().contains("902 to 928 MHz"));
    let mut denver = project();
    denver["sites"][1]["lat"] = json!(39.74);
    denver["sites"][1]["lon"] = json!(-104.99);
    let outside = mesh(denver, json!({"radio": radio(906.875), "maxDistanceKm": 10}));
    assert!(s.post("plan_mesh", "", outside).await.error().contains("Indiana"));

    let plain = Server::new();
    assert!(plain.post("plan_reach", "", reach(|_| {})).await.error().contains("no list of known nodes"));
}
