//! Node layers against a stand-in for HopWatch on this machine.

use std::sync::Mutex;

use axum::extract::State;
use axum::response::{IntoResponse as _, Redirect, Response};
use axum::routing::get;
use axum::Json;
use pathless_web::nodes;
use time::format_description::well_known::Rfc3339;
use time::{Duration as Span, OffsetDateTime};

use super::*;

#[derive(Default)]
pub struct Fake {
    pub meshtastic: Mutex<Option<Value>>,
    pub meshcore: Mutex<Option<Value>>,
}

fn answer(v: &Mutex<Option<Value>>) -> Response {
    match &*v.lock().unwrap() {
        Some(v) if v.is_string() => Redirect::temporary(v.as_str().unwrap()).into_response(),
        Some(v) => Json(v.clone()).into_response(),
        None => (StatusCode::BAD_GATEWAY, "secret-host.internal is down").into_response(),
    }
}

/// The feeds' own time format.
pub fn ago(hours: i64) -> String {
    let t = (OffsetDateTime::now_utc() - Span::hours(hours)).format(&Rfc3339).unwrap();
    format!("{}.000", t[..19].replace('T', " "))
}

pub fn tastic(id: u32, lat: f64, lon: f64, heard: &str) -> Value {
    json!({"node_id": id, "long_name": format!("node {id}"), "short_name": "n", "role": "ROUTER",
           "hw_model": "HELTEC_V3", "latitude": lat, "longitude": lon, "altitude_m": 190, "last_seen_at": heard,
           "battery": 88, "position_source": "gps"})
}

pub fn core(key: char, lat: Value, lon: Value, heard: &str, source_id: &str) -> Value {
    json!({"pubkey": key.to_string().repeat(64), "name": "rpt", "role": "repeater", "lat": lat, "lon": lon,
           "last_heard": heard, "source": "corescope", "source_id": source_id, "battery_mv": 4100})
}

/// A stand-in feed and its address.
pub async fn feed() -> (String, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let app = Router::new()
        .route("/api/v1/map", get(async |State(f): State<Arc<Fake>>| answer(&f.meshtastic)))
        .route("/api/v1/mc/nodes", get(async |State(f): State<Arc<Fake>>| answer(&f.meshcore)))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (at, fake)
}

pub async fn site() -> (Server, Arc<Fake>) {
    let (at, fake) = feed().await;
    let s = Server::with_upstreams(Endpoints::default(), Some(at));
    configure(&s, |_| {});
    (s, fake)
}

fn configure(s: &Server, change: impl FnOnce(&mut Settings)) {
    let mut settings = Settings { node_feed_url: "https://hopwatch.example.org".into(), ..Settings::default() };
    change(&mut settings);
    s.state.store.save(settings).unwrap();
    s.state.nodes.settings_changed();
}

async fn layers(s: &Server) -> Value {
    let r = s.post("node_layers", "", json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    r.body
}

fn ids(v: &Value) -> Vec<&str> {
    v["nodes"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn nodes_are_merged_filtered_and_remembered() {
    let (s, fake) = site().await;
    *fake.meshtastic.lock().unwrap() = Some(json!({"links": [], "nodes": [
        tastic(0xab, 41.6123457, -87.2123457, &ago(2)),
        tastic(2, 39.7392358, -104.990251, &ago(1)),  // Denver
        tastic(3, 0.0, 0.0, &ago(1)),
        tastic(4, 41.6, -87.2, &ago(24 * 40)),        // too long ago
        {"node_id": "junk"},
    ]}));
    *fake.meshcore.lock().unwrap() = Some(json!({"network": "meshcore", "nodes": [
        core('a', json!(41.7000001), json!(-87.1000001), &ago(3), "northside"),
        core('a', json!(null), json!(null), &ago(1), "lakeside"),
        core('b', json!(41.71), json!(-87.11), &ago(1), "local"),
        core('c', json!(null), json!(null), &ago(1), "local"),
    ]}));
    nodes::poll(&s.state).await;
    let v = layers(&s).await;
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let mut got = ids(&v);
    got.sort_unstable();
    assert_eq!(got, ["!000000ab", &a, &b]);
    let find = |id: &str| v["nodes"].as_array().unwrap().iter().find(|n| n["id"] == id).unwrap().clone();

    let t = find("!000000ab");
    let heard = format!("{}Z", ago(2)[..19].replace(' ', "T"));
    assert_eq!(
        t,
        json!({"id": "!000000ab", "network": "meshtastic", "name": "node 171", "role": "ROUTER", "lat": 41.6123457,
               "lon": -87.2123457, "altitudeM": 190.0, "hwModel": "HELTEC_V3", "lastHeard": heard,
               "positionApproximate": false, "sources": []})
    );
    let m = find(&a);
    assert_eq!((&m["lat"], &m["sources"]), (&json!(41.7000001), &json!(["corescope/lakeside", "corescope/northside"])));
    assert_eq!(m["lastHeard"], format!("{}Z", ago(1)[..19].replace(' ', "T")));
    assert_eq!(find(&b)["positionApproximate"], true);
    let networks = &v["networks"];
    assert_eq!((&networks[0]["id"], &networks[0]["count"]), (&json!("meshtastic"), &json!(1)));
    assert_eq!((&networks[1]["label"], &networks[1]["count"]), (&json!("MeshCore"), &json!(2)));
    assert!(networks[0]["error"].is_null() && v["updatedAt"].as_str().unwrap().ends_with('Z'));

    // The next poll no longer lists node a; one feed fails outright.
    *fake.meshcore.lock().unwrap() = Some(json!({"nodes": [core('d', json!(41.72), json!(-87.12), &ago(0), "x")]}));
    *fake.meshtastic.lock().unwrap() = None;
    nodes::poll(&s.state).await;
    let v = layers(&s).await;
    assert_eq!(v["nodes"].as_array().unwrap().len(), 4);
    assert!(ids(&v).contains(&a.as_str()));
    assert_eq!(v["networks"][0]["count"], 1);
    assert!(v["networks"][0]["error"].is_string() && v["networks"][1]["error"].is_null());
    assert!(!v.to_string().contains("127.0.0.1") && !v.to_string().contains("secret-host"));
    // The admin sees the cause.
    let (cookie, csrf) = s.login().await;
    let o = s.post_with("admin/overview", &cookie, &[("x-csrf-token", &csrf)], json!({})).await.body;
    assert!(o["nodeFeeds"][0]["error"].as_str().unwrap().contains("502"), "{}", o["nodeFeeds"]);
}

#[tokio::test]
async fn rounding_off_switch_and_compression() {
    let (s, fake) = site().await;
    *fake.meshtastic.lock().unwrap() = Some(json!({"nodes": [tastic(1, 41.6123457, -87.2123457, &ago(1))]}));
    *fake.meshcore.lock().unwrap() = Some(json!({"nodes": []}));
    nodes::poll(&s.state).await;
    assert_eq!(layers(&s).await["nodes"][0]["lat"], 41.6123457);

    configure(&s, |c| c.node_rounding_m = 1_000.0);
    let v = layers(&s).await;
    assert_eq!(v["nodes"][0]["positionApproximate"], true);
    assert_ne!(v["nodes"][0]["lat"], 41.6123457);

    let req = Request::post("/api/node_layers").header(header::ACCEPT_ENCODING, "br, gzip;q=0.8");
    let res = s.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.headers()[header::CONTENT_ENCODING], "gzip");
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let plain: Value = serde_json::from_reader(flate2::read::GzDecoder::new(&bytes[..])).unwrap();
    assert_eq!(plain, v);

    configure(&s, |c| c.node_layers_enabled = false);
    assert_eq!(layers(&s).await, json!({"updatedAt": null, "nodes": [], "networks": []}));
    let http = Settings { node_feed_url: "http://hopwatch.example.org".into(), ..Settings::default() };
    assert!(s.state.store.save(http).is_err());
}

#[tokio::test]
async fn redirects_elsewhere_and_changed_feeds_are_refused() {
    let (s, fake) = site().await;
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *fake.meshtastic.lock().unwrap() = Some(json!(format!("http://{}/", other.local_addr().unwrap())));
    *fake.meshcore.lock().unwrap() = Some(json!({"nodes": [{"key": "renamed"}]}));
    nodes::poll(&s.state).await;
    let v = layers(&s).await;
    assert!(v["networks"][0]["error"].is_string() && v["networks"][1]["error"].is_string(), "{v}");
    assert!(v["networks"][0]["updatedAt"].is_null() && ids(&v).is_empty());
}
