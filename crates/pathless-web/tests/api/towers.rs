//! Registered towers against a stand-in for the FCC on this machine. All
//! records are made up.

use std::io::{Cursor, Write as _};
use std::sync::Mutex;

use axum::extract::State;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use pathless_web::towers;
use zip::write::SimpleFileOptions;

use super::*;

const PUBLISHED: &str = "Sun, 27 Dec 2026 10:00:00 GMT";
const CONTACT: &str = "Pat Example";

struct Fake {
    archive: Mutex<Option<Vec<u8>>>,
    published: Mutex<&'static str>,
    /// Status of every reply given.
    replies: Mutex<Vec<u16>>,
}

async fn file(State(f): State<Arc<Fake>>, headers: HeaderMap) -> Response {
    let published = *f.published.lock().unwrap();
    let r = match &*f.archive.lock().unwrap() {
        None => (StatusCode::BAD_GATEWAY, "secret-host.internal is down").into_response(),
        Some(_) if headers.get(header::IF_MODIFIED_SINCE).is_some_and(|v| v == published) => {
            StatusCode::NOT_MODIFIED.into_response()
        }
        Some(a) => ([(header::LAST_MODIFIED, published)], a.clone()).into_response(),
    };
    f.replies.lock().unwrap().push(r.status().as_u16());
    r
}

async fn site() -> (Server, Arc<Fake>) {
    let fake =
        Arc::new(Fake { archive: Mutex::default(), published: Mutex::new(PUBLISHED), replies: Mutex::default() });
    let app = Router::new().route("/r_tower.zip", get(file)).with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (Server::with_upstreams(Endpoints::default(), Some(at)), fake)
}

struct Record {
    id: u32,
    status: &'static str,
    built: &'static str,
    lat: u32,
    lon: u32,
    height: &'static str,
}

fn record(id: u32) -> Record {
    Record { id, status: "C", built: "05/12/1997", lat: 41, lon: 87, height: "91.4" }
}

fn archive(records: &[Record]) -> Vec<u8> {
    let (mut ra, mut co) = (String::new(), String::new());
    for r in records {
        let mut f = vec![String::new(); 49];
        for (i, v) in [
            (0, "RA"),
            (3, &format!("1{:06}", r.id)),
            (4, &r.id.to_string()),
            (8, r.status),
            (12, r.built),
            (18, CONTACT),
            (24, "Portage"),
            (25, "IN"),
            (29, "190.5"),
            (30, r.height),
            (32, "GTOWER"),
        ] {
            f[i] = v.to_string();
        }
        ra += &format!("{}\r\n", f.join("|"));
        co += &format!("CO|REG|A1|1|{}|T|{}|30|36.0|N|0|{}|7|30.0|W|0||\r\n", r.id, r.lat, r.lon);
    }
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [("CO.dat", co), ("RA.dat", ra), ("EN.dat", format!("EN|{CONTACT}\r\n"))] {
        z.start_file(name, SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
        z.write_all(data.as_bytes()).unwrap();
    }
    z.finish().unwrap().into_inner()
}

async fn listed(s: &Server) -> Value {
    let r = s.post("towers", "", json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    r.body
}

fn ids(v: &Value) -> Vec<u64> {
    v["towers"].as_array().unwrap().iter().map(|t| t["id"].as_u64().unwrap()).collect()
}

#[tokio::test]
async fn standing_towers_of_the_region_without_contacts() {
    let (s, fake) = site().await;
    assert_eq!(listed(&s).await, json!({"towers": [], "checkedAt": null, "published": null, "error": null}));
    *fake.archive.lock().unwrap() = Some(archive(&[
        record(1),
        Record { status: "G", height: "120", ..record(2) },
        Record { status: "G", built: "", ..record(3) },
        Record { status: "I", ..record(4) },
        Record { lat: 39, lon: 104, ..record(5) }, // Denver
        Record { height: "", ..record(6) },
        Record { height: "9999", ..record(7) },
    ]));
    towers::refresh(&s.state).await;
    let v = listed(&s).await;
    assert_eq!(ids(&v), [2, 1], "tallest first");
    let mut t = v["towers"][1].clone();
    let (lat, lon) = (t["lat"].take().as_f64().unwrap(), t["lon"].take().as_f64().unwrap());
    assert!((lat - 41.51).abs() < 1e-9 && (lon + 87.125).abs() < 1e-9);
    assert_eq!(
        t,
        json!({"id": 1, "registration": "1000001", "lat": null, "lon": null, "heightM": 91.4, "groundM": 190.5,
               "type": "GTOWER", "city": "Portage", "state": "IN", "status": "constructed"})
    );
    assert_eq!(v["towers"][0]["status"], "changeApproved");
    assert_eq!((&v["published"], &v["error"]), (&json!(PUBLISHED), &Value::Null));
    assert!(!v.to_string().contains(CONTACT));

    // Without the region limit the far one counts too.
    let mut settings = (*s.state.store.get()).clone();
    settings.region.enabled = false;
    s.state.store.save(settings).unwrap();
    s.state.towers.settings_changed();
    towers::refresh(&s.state).await;
    assert_eq!(ids(&listed(&s).await).len(), 3);
    assert_eq!(*fake.replies.lock().unwrap(), [200, 200], "another region needs the whole file");
}

#[tokio::test]
async fn a_failed_or_shrunken_update_keeps_the_list() {
    let (s, fake) = site().await;
    towers::refresh(&s.state).await;
    let v = listed(&s).await;
    assert_eq!((ids(&v).len(), v["error"].is_string()), (0, true));

    let set = |a| *fake.archive.lock().unwrap() = a;
    set(Some(archive(&(1..=10).map(record).collect::<Vec<_>>())));
    towers::refresh(&s.state).await;
    towers::refresh(&s.state).await;
    assert_eq!(*fake.replies.lock().unwrap(), [502, 200, 304]);
    let v = listed(&s).await;
    assert_eq!((ids(&v).len(), v["error"].is_null()), (10, true));

    *fake.published.lock().unwrap() = "Sun, 03 Jan 2027 10:00:00 GMT";
    let (cookie, csrf) = s.login().await;
    for (bad, why) in [
        (None, "502"),
        (Some(b"<html>Access denied</html>".to_vec()), "not a zip archive"),
        (Some(archive(&[record(1)])), "only 1 structures"),
    ] {
        set(bad);
        towers::refresh(&s.state).await;
        let v = listed(&s).await;
        assert_eq!(ids(&v).len(), 10, "{why}");
        assert_eq!(v["error"], "The last update failed. This is an earlier list");
        assert!(!v.to_string().contains("127.0.0.1"));
        let o = s.post_with("admin/overview", &cookie, &[("x-csrf-token", &csrf)], json!({})).await.body;
        assert_eq!(o["towers"]["stored"], 10);
        assert!(o["towers"]["error"].as_str().unwrap().contains(why), "{}", o["towers"]);
    }
}

#[tokio::test]
async fn off_switch_and_compression() {
    let (s, fake) = site().await;
    *fake.archive.lock().unwrap() = Some(archive(&[record(1), record(2)]));
    towers::refresh(&s.state).await;
    let r = s.post_with("towers", "", &[("accept-encoding", "gzip")], json!({})).await;
    assert_eq!(r.headers[header::CONTENT_ENCODING], "gzip");
    assert_eq!(s.post("web_config", "", json!({})).await.body["towers"], true);

    let (cookie, csrf) = s.login().await;
    let settings = Settings { towers_enabled: false, ..(*s.state.store.get()).clone() };
    let token = [("x-csrf-token", csrf.as_str())];
    let saved = s.post_with("admin/settings", &cookie, &token, json!({"settings": settings})).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert!(ids(&listed(&s).await).is_empty());
    assert_eq!(s.post("web_config", "", json!({})).await.body["towers"], false);
}
