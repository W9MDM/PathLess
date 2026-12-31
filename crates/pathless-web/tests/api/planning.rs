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

fn network(change: impl FnOnce(&mut Value, &mut Value)) -> Value {
    let mut project = project();
    let mut request = json!({
        "bbox": [-87.25, 41.57, -87.12, 41.65],
        "defaults": {"antennaHeightM": 6, "antennaGainDbi": 2, "txPowerDbm": 20},
    });
    change(&mut project, &mut request);
    json!({"project": project, "request": request})
}

#[tokio::test]
async fn combined_coverage_maps_every_node_near_the_area() {
    let s = with_nodes().await;
    let r = s.post("network_coverage", "", network(|_, _| {})).await;
    let me = r.cookie();
    let job = s.finish(&r, &me).await;
    assert_eq!(job["state"], "done", "{job}");
    let nodes_only = &job["result"];
    let info = &nodes_only["network"];
    // The far node is out of reach of the area.
    assert_eq!(info["nodes"], json!({"meshtastic": 2, "meshcore": 1}), "{info}");
    assert_eq!((&info["used"], &info["skipped"], &info["sites"]), (&json!(3), &json!(0), &json!(0)));
    assert!(nodes_only["imageDataUrl"].as_str().unwrap().starts_with("data:image/png"));
    assert!(warned(nodes_only, "about 31 m"));
    let at = json!({"lat": 41.61, "lon": -87.21});
    let level = |v: Value| v.as_f64().unwrap();
    let before = level(s.post("coverage_value_at", &me, at.clone()).await.body);
    let used = s.state.memory.used();
    assert!(used > 0, "the grid is counted");
    assert!(s.post("data_status", &me, json!({})).await.body.is_null(), "no terrain is left loaded");

    let louder = network(|_, r| r["devices"] = json!({"!00000001": "heltec-wifi-lora-32-v3"}));
    let job = s.finish(&s.post("network_coverage", &me, louder).await, &me).await;
    assert_eq!(job["state"], "done", "{job}");
    let after = level(s.post("coverage_value_at", &me, at).await.body);
    assert!((after - before - 1.0).abs() < 0.01, "{before} to {after}");
    assert_eq!(s.state.memory.used(), used, "the new grid replaces the old one");

    let with_sites = network(|_, r| {
        r["networks"] = json!(["meshcore"]);
        r["includeSites"] = json!(true);
    });
    let job = s.finish(&s.post("network_coverage", &me, with_sites).await, &me).await;
    let info = &job["result"]["network"];
    assert_eq!((&info["used"], &info["sites"]), (&json!(3), &json!(2)), "{job}");
    assert_eq!(info["nodes"], json!({"meshtastic": 0, "meshcore": 1}));
}

#[tokio::test]
async fn combined_coverage_faces_both_ways_and_compares() {
    let s = with_nodes().await;
    let me = s.new_session().await;
    let at = json!({"lat": 41.61, "lon": -87.21});
    let level = async |change: fn(&mut Value, &mut Value)| {
        let only_one = |p: &mut Value, r: &mut Value| {
            r["maxAgeDays"] = json!(2);
            r["networks"] = json!(["meshtastic"]);
            change(p, r);
        };
        let job = s.finish(&s.post("network_coverage", &me, network(only_one)).await, &me).await;
        assert_eq!(job["state"], "done", "{job}");
        let value = s.post("coverage_value_at", &me, at.clone()).await.body.as_f64().unwrap();
        (value, job["result"].clone())
    };
    // The only node sends with 20 dBm.
    let (hear, plain) = level(|_, _| {}).await;
    assert!(plain.get("compare").is_none());
    let (same, _) = level(|_, r| r["person"] = json!({"direction": "hear", "txPowerDbm": 14})).await;
    let (heard, _) = level(|_, r| r["person"] = json!({"direction": "heard", "txPowerDbm": 27})).await;
    let (both, _) = level(|_, r| r["person"] = json!({"direction": "both", "txPowerDbm": 27})).await;
    let (weak, _) = level(|_, r| r["person"] = json!({"direction": "both", "txPowerDbm": 14})).await;
    assert_eq!((same, both), (hear, hear));
    assert!((heard - hear - 7.0).abs() < 0.01 && (hear - weak - 6.0).abs() < 0.01, "{hear} {heard} {weak}");

    let (_, r) = level(|_, r| r["compare"] = json!({"radio": radio(906.875), "marginDb": 30})).await;
    let (c, pct) = (&r["compare"], |k: &str| r["compare"][k].as_f64().unwrap());
    assert_eq!((&r["network"]["used"], &r["network"]["sites"]), (&json!(3), &json!(2)), "{r}");
    assert!(pct("beforePct") <= pct("afterPct") && pct("countedKm2") > 50.0, "{c}");
    assert!((pct("minLevelDbm") + 101.5206).abs() < 0.01);
    let one = |_: &mut Value, r: &mut Value| {
        r["compare"] = json!({"radio": radio(906.875), "marginDb": 30, "siteIds": ["b"]});
    };
    assert_eq!(level(one).await.1["network"]["sites"], 1);

    type Change = fn(&mut Value, &mut Value);
    let bad: [(Change, &str); 6] = [
        (|_, r| r["person"] = json!({"direction": "both", "txPowerDbm": 500}), "transmit power"),
        (|_, r| r["person"] = json!({"direction": "sideways", "txPowerDbm": 20}), "sideways"),
        (|_, r| r["compare"] = json!({"radio": radio(906.875), "marginDb": -1}), "margin"),
        (
            |_, r| r["compare"] = json!({"radio": {"frequencyMhz": 906.875, "sf": 20, "bwKhz": 250}, "marginDb": 1}),
            "preading",
        ),
        (|_, r| r["compare"] = json!({"radio": radio(906.875), "marginDb": 1, "siteIds": ["nope"]}), "Unknown site"),
        (
            |_, r| {
                r["compare"] = json!({"radio": radio(906.875), "marginDb": 1});
                r["bbox"] = json!([-86.0, 38.5, -85.9, 38.6]);
            },
            "None of the chosen sites",
        ),
    ];
    for (change, text) in bad {
        let r = s.post("network_coverage", "", network(change)).await;
        assert!(r.status.is_client_error(), "{text}: {}", r.status);
        assert!(r.error().contains(text), "{} / {text}", r.error());
    }
}

fn spots(change: impl FnOnce(&mut Value)) -> Value {
    network(|_, r| {
        r["radio"] = radio(906.875);
        r["newNode"] = json!({"antennaHeightM": 10, "antennaGainDbi": 2, "txPowerDbm": 22});
        r["count"] = json!(2);
        r["marginDb"] = json!(10);
        r["mustConnect"] = json!(true);
        change(r);
    })
}

#[tokio::test]
async fn spots_are_found_for_the_known_network() {
    let s = with_nodes().await;
    let r = s.post("find_spots", "", spots(|r| r["marginDb"] = json!(30))).await;
    let me = r.cookie();
    let job = s.finish(&r, &me).await;
    assert_eq!(job["state"], "done", "{job}");
    let result = &job["result"];
    assert_eq!((&result["used"], &result["nodes"]["meshtastic"]), (&json!(3), &json!(2)), "{result}");
    assert!(result["coveredBeforePct"].as_f64() <= result["coveredAfterPct"].as_f64());
    assert!(result["imageDataUrl"].as_str().unwrap().starts_with("data:image/png"));
    assert!(warned(result, "about 31 m"));
    assert_eq!(s.state.memory.used(), 0);

    type Change = fn(&mut Value);
    let bad: [(Change, &str); 6] = [
        (|r| r["radio"] = radio(433.0), "902 to 928 MHz"),
        (|r| r["count"] = json!(6), "1 to 5"),
        (|r| r["marginDb"] = json!(-1), "margin"),
        (|r| r["newNode"]["txPowerDbm"] = json!(500), "transmit power"),
        (|r| r["bbox"] = json!([-88.0, 38.0, -85.0, 41.7]), "Zoom in"),
        (|r| r["bbox"] = json!([-86.0, 38.5, -85.9, 38.6]), "Allow spots without a link"),
    ];
    for (change, text) in bad {
        let r = s.post("find_spots", "", spots(change)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{text}");
        assert!(r.error().contains(text), "{} / {text}", r.error());
    }
}

#[tokio::test]
async fn combined_coverage_requests_are_checked() {
    let s = with_nodes().await;
    type Change = fn(&mut Value, &mut Value);
    let bad: [(Change, &str); 7] = [
        (|p, _| p["coverage"]["frequencyMhz"] = json!(433), "902 to 928 MHz"),
        (|p, _| p["coverage"]["output"] = json!("pathLossDb"), "received level"),
        (|_, r| r["bbox"] = json!([-87.1, 41.6, -87.2, 41.7]), "not valid"),
        (|_, r| r["bbox"] = json!([-105.1, 39.6, -105.0, 39.7]), "outside Indiana"),
        (|_, r| r["bbox"] = json!([-88.0, 38.0, -85.0, 41.7]), "Zoom in"),
        (|_, r| r["bbox"] = json!([-86.0, 38.5, -85.9, 38.6]), "No nodes"),
        (|_, r| r["networks"] = json!(["lorawan"]), "Unknown network"),
    ];
    for (change, text) in bad {
        let r = s.post("network_coverage", "", network(change)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{text}");
        assert!(r.error().contains(text), "{} / {text}", r.error());
    }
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
