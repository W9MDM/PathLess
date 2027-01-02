//! The ducting forecast against a stand-in for NOAA's file server on this
//! machine, with made-up weather in the format NOAA uses.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use pathless_web::ducting;

use super::*;

const SIDE: usize = 70;
const LEVELS: usize = 12;
const SIX_HOURS: i64 = 6 * 3_600;
/// From this hour on the south has a duct.
const DUCT_FROM: u32 = 10;
const SOUTH: (f64, f64) = (38.0, -87.5);
const NORTH: (f64, f64) = (41.6, -87.2);
/// Pressure at each level as a line of the pressure at the ground, and a normal sky.
const PRESSURE: [(f64, f64); LEVELS] = [
    (3.0, 0.999),
    (14.0, 0.996),
    (45.0, 0.990),
    (131.0, 0.980),
    (322.0, 0.964),
    (680.0, 0.943),
    (1_260.0, 0.916),
    (2_065.0, 0.884),
    (3_127.0, 0.849),
    (4_512.0, 0.807),
    (6_246.0, 0.758),
    (8_342.0, 0.703),
];
const TEMP_C: [f64; LEVELS] = [15.0, 14.8, 14.5, 14.0, 13.3, 12.3, 11.2, 9.9, 8.4, 6.7, 4.8, 2.6];
const HUMIDITY: [f64; LEVELS] =
    [0.0075, 0.0074, 0.0073, 0.0071, 0.0068, 0.0064, 0.0060, 0.0055, 0.0050, 0.0044, 0.0038, 0.0031];

struct BitWriter {
    out: Vec<u8>,
    free: u32,
}

impl BitWriter {
    fn put(&mut self, v: u64, bits: u32) {
        for i in (0..bits).rev() {
            if self.free == 0 {
                self.out.push(0);
                self.free = 8;
            }
            self.free -= 1;
            *self.out.last_mut().unwrap() |= ((v >> i & 1) as u8) << self.free;
        }
    }

    fn align(&mut self) {
        self.free = 0;
    }
}

fn section(number: u8, body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32 + 5).to_be_bytes()[..], &[number], body].concat()
}

fn signed(v: i64, bytes: usize) -> Vec<u8> {
    let raw = v.unsigned_abs() | if v < 0 { 1 << (bytes * 8 - 1) } else { 0 };
    raw.to_be_bytes()[8 - bytes..].to_vec()
}

/// Template 5.3 with second order differences and groups of 25 values.
fn pack(values: &[f64], decimal: i64) -> (Vec<u8>, Vec<u8>) {
    const GROUP: usize = 25;
    let x: Vec<i64> = values.iter().map(|v| (v * 10f64.powi(decimal as i32)).round() as i64).collect();
    let mut d: Vec<i64> = (0..x.len()).map(|i| if i < 2 { 0 } else { x[i] - 2 * x[i - 1] + x[i - 2] }).collect();
    let lowest = *d[2..].iter().min().unwrap();
    d[2..].iter_mut().for_each(|v| *v -= lowest);
    let groups: Vec<&[i64]> = d.chunks(GROUP).collect();
    let low = |g: &[i64]| *g.iter().min().unwrap() as u64;
    let width = |g: &[i64]| 64 - (*g.iter().max().unwrap() as u64 - low(g)).leading_zeros();

    let mut w = BitWriter { out: [signed(x[0], 4), signed(x[1], 4), signed(lowest, 4)].concat(), free: 0 };
    groups.iter().for_each(|g| w.put(low(g), 30));
    w.align();
    groups.iter().for_each(|g| w.put(width(g).into(), 6));
    w.align();
    // All lengths are the reference length, so they need no bits.
    for g in &groups {
        g.iter().for_each(|v| w.put(*v as u64 - low(g), width(g)));
    }

    let be = |v: usize| (v as u32).to_be_bytes().to_vec();
    let head = [
        be(values.len()),
        vec![0, 3],
        0f32.to_be_bytes().to_vec(),
        signed(0, 2),
        signed(decimal, 2),
        vec![30, 0, 1, 0],
        vec![0; 8],
        be(groups.len()),
        vec![0, 6],
        be(GROUP),
        vec![1],
        be(groups.last().unwrap().len()),
        vec![0, 2, 4],
    ];
    (head.concat(), w.out)
}

#[derive(Clone, Copy)]
struct Kind {
    name: &'static str,
    category: u8,
    decimal: i64,
}

const TEMPERATURE: Kind = Kind { name: "TMP", category: 0, decimal: 2 };
const MOISTURE: Kind = Kind { name: "SPFH", category: 1, decimal: 6 };
const PRES: Kind = Kind { name: "PRES", category: 3, decimal: 0 };

fn message(kind: Kind, level: Option<usize>, run: i64, hour: u32, (packing, data): &(Vec<u8>, Vec<u8>)) -> Vec<u8> {
    let at = time::OffsetDateTime::from_unix_timestamp(run).unwrap();
    let be = |v: u32| v.to_be_bytes().to_vec();
    let micro = |v: f64| signed((v * 1e6).round() as i64, 4);
    let identity = [
        vec![0, 7, 0, 0, 2, 1, 1],
        (at.year() as u16).to_be_bytes().to_vec(),
        vec![u8::from(at.month()), at.day(), at.hour(), 0, 0, 0, 1],
    ];
    let grid = [
        vec![0],
        be((SIDE * SIDE) as u32),
        vec![0, 0, 0, 30, 6],
        vec![0; 15],
        be(SIDE as u32),
        be(SIDE as u32),
        micro(36.0),
        micro(267.5),
        vec![8],
        micro(38.5),
        micro(262.5),
        be(12_000_000),
        be(12_000_000),
        vec![0, 0x40],
        micro(38.5),
        micro(38.5),
        vec![0; 8],
    ];
    let product = [
        vec![0, 0, 0, 0, kind.category, 0, 2, 0, 83, 0, 0, 0, 1],
        be(hour),
        vec![level.map_or(1, |_| 105), 0],
        be(level.unwrap_or(0) as u32),
        vec![255, 0, 0, 0, 0, 0],
    ];
    let sections = [
        section(1, &identity.concat()),
        section(3, &grid.concat()),
        section(4, &product.concat()),
        section(5, packing),
        section(6, &[255]),
        section(7, data),
        b"7777".to_vec(),
    ]
    .concat();
    [&b"GRIB\0\0\0\x02"[..], &(sections.len() as u64 + 16).to_be_bytes(), &sections].concat()
}

type Packed = (Kind, Option<usize>, (Vec<u8>, Vec<u8>));

/// All fields of a normal hour, or of one with a duct in the south.
fn sky(with_duct: bool) -> Vec<Packed> {
    let ground = |i: usize| 99_000.0 + 30.0 * (i % SIDE) as f64;
    let duct = |i: usize| with_duct && i / SIDE < SIDE / 2;
    let mut all = Vec::new();
    let mut add = |kind: Kind, level: Option<usize>, f: &dyn Fn(usize) -> f64| {
        all.push((kind, level, pack(&(0..SIDE * SIDE).map(f).collect::<Vec<_>>(), kind.decimal)));
    };
    for k in 0..LEVELS {
        // Warm dry air over cool moist air.
        let (warmer, drier) = if k >= 3 { (8.0, 0.35) } else { (0.0, 1.0) };
        add(PRES, Some(k + 1), &|i| PRESSURE[k].0 + PRESSURE[k].1 * ground(i));
        add(TEMPERATURE, Some(k + 1), &|i| TEMP_C[k] + 273.15 + if duct(i) { warmer } else { 0.0 });
        add(MOISTURE, Some(k + 1), &|i| HUMIDITY[k] * if duct(i) { drier } else { 1.0 });
    }
    add(PRES, None, &ground);
    all
}

/// One forecast hour: the data file and its index.
fn weather(run: i64, hour: u32) -> (Vec<u8>, String) {
    static SKIES: LazyLock<[Vec<Packed>; 2]> = LazyLock::new(|| [sky(false), sky(true)]);
    let (mut file, mut index) = (Vec::new(), String::new());
    for (kind, level, packed) in &SKIES[usize::from(hour >= DUCT_FROM)] {
        let place = level.map_or("surface".into(), |k| format!("{k} hybrid level"));
        index += &format!("1:{}:d=2027010200:{}:{place}:{hour} hour fcst:\n", file.len(), kind.name);
        file.extend(message(*kind, *level, run, hour, packed));
    }
    index += &format!("1:{}:d=2027010200:HGT:surface:{hour} hour fcst:\n", file.len());
    (file, index)
}

#[derive(Default)]
struct Fake {
    /// Start of the newest run that is out.
    newest: Mutex<i64>,
    /// Name of a file that cannot be read.
    broken: Mutex<Option<String>>,
    ignores_ranges: Mutex<bool>,
    /// Times each file was asked for, and all bytes sent.
    asked: Mutex<HashMap<String, usize>>,
    sent: Mutex<usize>,
}

fn run_of(day: &str, file: &str) -> i64 {
    let part = |s: &str, r: std::ops::Range<usize>| s[r].parse::<u8>().unwrap();
    let month = time::Month::try_from(part(day, 9..11)).unwrap();
    let date = time::Date::from_calendar_date(day[5..9].parse().unwrap(), month, part(day, 11..13)).unwrap();
    date.with_hms(part(file, 6..8), 0, 0).unwrap().assume_utc().unix_timestamp()
}

async fn file(
    State(f): State<Arc<Fake>>,
    UrlPath((day, name)): UrlPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let run = run_of(&day, &name);
    *f.asked.lock().unwrap().entry(name.clone()).or_default() += 1;
    if run > *f.newest.lock().unwrap() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if f.broken.lock().unwrap().as_deref() == Some(&name) {
        return (StatusCode::SERVICE_UNAVAILABLE, "slow down").into_response();
    }
    let (data, index) = weather(run, name[17..19].parse().unwrap());
    if name.ends_with(".idx") {
        return index.into_response();
    }
    if *f.ignores_ranges.lock().unwrap() {
        return data.into_response();
    }
    let range = headers[header::RANGE].to_str().unwrap().strip_prefix("bytes=").unwrap();
    let (from, to) = range.split_once('-').unwrap();
    let part = data[from.parse().unwrap()..=to.parse().unwrap()].to_vec();
    *f.sent.lock().unwrap() += part.len();
    (StatusCode::PARTIAL_CONTENT, part).into_response()
}

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// A run that must be out by now.
fn newest_run() -> i64 {
    (now() - 6_000).div_euclid(SIX_HOURS) * SIX_HOURS
}

async fn site(newest: i64) -> (Server, Arc<Fake>) {
    let fake = Arc::new(Fake { newest: Mutex::new(newest), ..Fake::default() });
    let app = Router::new().route("/{day}/conus/{file}", get(file)).with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (Server::with_upstreams(Endpoints::default(), Some(at)), fake)
}

async fn refresh(s: &Server) -> Value {
    ducting::refresh(&s.state, now()).await;
    ducting::admin_view(&s.state)
}

async fn at(s: &Server, place: (f64, f64)) -> Reply {
    s.post("ducting_point", "", json!({"lat": place.0, "lon": place.1})).await
}

/// Colors of an image by their place in its palette.
async fn colors(s: &Server, index: &Value, hour: u32) -> Vec<usize> {
    let path = format!("{}/{hour}.png", index["images"].as_str().unwrap());
    let r = s.app.clone().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!((r.status(), &r.headers()[header::CONTENT_TYPE]), (StatusCode::OK, &"image/png".parse().unwrap()));
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    let mut reader = png::Decoder::new(&bytes[..]).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size()];
    reader.next_frame(&mut pixels).unwrap();
    let mut count = vec![0; 5];
    pixels.iter().for_each(|p| count[usize::from(*p)] += 1);
    count
}

#[tokio::test]
async fn a_forecast_for_every_hour_and_place() {
    let run = newest_run();
    let (s, fake) = site(run).await;
    assert_eq!(s.post("web_config", "", json!({})).await.body["ducting"], true);
    let r = s.post("ducting", "", json!({})).await;
    assert_eq!((r.status, r.error().contains("no current")), (StatusCode::SERVICE_UNAVAILABLE, true));
    assert_eq!(at(&s, SOUTH).await.status, StatusCode::SERVICE_UNAVAILABLE);

    assert_eq!(refresh(&s).await["error"], Value::Null);
    let index = s.post("ducting", "", json!({})).await.body;
    assert_eq!(index["hours"].as_array().unwrap().len(), 49);
    assert_eq!((&index["hours"][0], &index["cellKm"]), (&index["run"], &json!(12.0)));
    assert_eq!(index["legend"].as_array().unwrap().len(), 4);

    let (calm, later) = (colors(&s, &index, 0).await, colors(&s, &index, DUCT_FROM).await);
    assert_eq!(calm[1..], [0; 4], "nothing to show on a normal day");
    let share = later[4] as f64 / later.iter().sum::<usize>() as f64;
    assert!((0.3..0.8).contains(&share), "the duct covers the south: {later:?}");

    let (south, north) = (at(&s, SOUTH).await.body, at(&s, NORTH).await.body);
    for (place, duct) in [(&south, true), (&north, false)] {
        let hours = place["hours"].as_array().unwrap();
        assert_eq!(hours.len(), 49);
        let (before, after) = (&hours[DUCT_FROM as usize - 1], &hours[DUCT_FROM as usize]);
        assert_eq!((&before["ductTraps915"], &before["ductTopM"]), (&json!(false), &Value::Null));
        assert!((-50.0..-30.0).contains(&before["gradient1km"].as_f64().unwrap()), "{before}");
        assert_eq!(after["ductTraps915"], duct, "{after}");
        assert_eq!(after["ductsNearbyPercent"].as_f64().unwrap() > 50.0, duct, "{after}");
        assert_eq!(after["score"].as_u64().unwrap() > before["score"].as_u64().unwrap(), duct);
    }
    let after = &south["hours"][DUCT_FROM as usize];
    assert!(after["steepest"]["gradient"].as_f64().unwrap() < -157.0 && after["inversionC"].as_f64().unwrap() > 7.0);

    // Another server asks with an address and can have the levels too.
    let r = s.get(&format!("/api/ducting/point?lat={}&lon={}&levels=true", SOUTH.0, SOUTH.1), "").await;
    let levels = r.body["hours"][0]["levels"].as_array().unwrap().clone();
    assert_eq!(levels.len(), LEVELS);
    assert!(levels.windows(2).all(|l| l[0]["m"].as_f64() < l[1]["m"].as_f64()));
    assert!((levels[0]["tempC"].as_f64().unwrap() - 15.0).abs() < 0.02, "{}", levels[0]);
    assert_eq!(r.body["hours"][0]["gradient1km"], south["hours"][0]["gradient1km"]);

    for (path, why) in [("lat=39.7&lon=-105", "outside"), ("lat=95&lon=-87", "Latitude"), ("lat=x", "")] {
        let r = s.get(&format!("/api/ducting/point?{path}"), "").await;
        assert_eq!((r.status, r.error().contains(why)), (StatusCode::BAD_REQUEST, true), "{path}");
    }
    for path in [format!("{run}/49.png"), format!("{}/3.png", run - 1), format!("{run}/x")] {
        assert_eq!(s.get(&format!("/api/ducting/{path}"), "").await.status, StatusCode::NOT_FOUND, "{path}");
    }

    // The north of the grid lies beyond the region and is not read.
    let whole = weather(run, 0).0.len() * 2 / 3 * 49;
    assert!(*fake.sent.lock().unwrap() < whole * 95 / 100);

    let mut settings = (*s.state.store.get()).clone();
    settings.ducting_enabled = false;
    s.state.store.save(settings).unwrap();
    assert_eq!(s.post("web_config", "", json!({})).await.body["ducting"], false);
    assert_eq!(s.post("ducting", "", json!({})).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_failed_run_keeps_the_last_one_and_goes_on_later() {
    let run = newest_run();
    let (mut s, fake) = site(run - SIX_HOURS).await;
    let v = refresh(&s).await;
    let kept = v["run"].clone();
    assert_eq!((kept.is_string(), &v["error"]), (true, &Value::Null), "the run before is used");
    let asked = |hour: u32| {
        let of = |(name, n): (&String, &usize)| name.ends_with(&format!("wrfnatf{hour:02}.grib2")).then_some(*n);
        fake.asked.lock().unwrap().iter().filter_map(of).sum::<usize>()
    };
    let before = asked(3);
    refresh(&s).await;
    assert_eq!(asked(3), before, "nothing new to read");

    *fake.newest.lock().unwrap() = run;
    let hour = time::OffsetDateTime::from_unix_timestamp(run).unwrap().hour();
    *fake.broken.lock().unwrap() = Some(format!("hrrr.t{hour:02}z.wrfnatf20.grib2"));
    let v = refresh(&s).await;
    assert!(v["run"] == kept && v["error"].as_str().unwrap().contains("hour 20"), "{v}");
    assert_eq!(s.post("ducting", "", json!({})).await.status, StatusCode::OK);
    let once = asked(3);
    assert!(once > before);
    *fake.broken.lock().unwrap() = None;
    let v = refresh(&s).await;
    assert!(v["run"] != kept && v["error"].is_null(), "{v}");
    assert_eq!(asked(3), once, "finished hours are not read again");

    let index = s.post("ducting", "", json!({})).await.body;
    let south = at(&s, SOUTH).await.body;
    s.restart();
    ducting::restore(&s.state).await.unwrap();
    assert_eq!(s.post("ducting", "", json!({})).await.body, index, "kept over a restart");
    assert_eq!(at(&s, SOUTH).await.body, south);

    let path = s.dir.join("ducting.dat");
    let raw = std::fs::read(&path).unwrap();
    for bad in [&raw[..raw.len() / 2], &raw[..20], b"", b"something else"] {
        std::fs::write(&path, bad).unwrap();
        s.restart();
        assert!(ducting::restore(&s.state).await.is_err());
        assert_eq!(s.post("ducting", "", json!({})).await.status, StatusCode::SERVICE_UNAVAILABLE);
    }
}

#[tokio::test]
async fn odd_answers_and_regions_are_refused() {
    let (s, fake) = site(newest_run()).await;
    *fake.ignores_ranges.lock().unwrap() = true;
    assert!(refresh(&s).await["error"].as_str().unwrap().contains("range"));
    *fake.ignores_ranges.lock().unwrap() = false;
    let mut settings = (*s.state.store.get()).clone();
    (settings.region.west, settings.region.east) = (-110.0, -105.0);
    s.state.store.save(settings).unwrap();
    assert!(refresh(&s).await["error"].as_str().unwrap().contains("outside the weather model"));
    *fake.newest.lock().unwrap() = 0;
    assert!(refresh(&s).await["error"].as_str().unwrap().contains("not published"));
}
