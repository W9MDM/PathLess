//! Known mesh nodes, polled from a HopWatch server's public map endpoints and
//! remembered in SQLite. The MeshCore feed only lists what was heard in the last
//! few hours, so nodes stay here until they have been silent for a set time.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{bail, Context as _};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use pathless_data::LatLon;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime};

use crate::discord::read_capped;
use crate::settings::Settings;
use crate::state::AppState;
use crate::validate::M_PER_DEG_LAT;

/// The Meshtastic map was 3.3 MB in December 2026.
const MAX_FEED_BYTES: usize = 32 * 1024 * 1024;
const FEED_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 3;
const MAX_TEXT_CHARS: usize = 64;
/// Newest first beyond this; also what the planner accepts in one request.
const MAX_LISTED: usize = 20_000;
const DAY: i64 = 86_400;

struct Feed {
    id: &'static str,
    label: &'static str,
    path: &'static str,
    parse: fn(Value) -> Option<Sighting>,
}

const FEEDS: [Feed; 2] = [
    Feed { id: "meshtastic", label: "Meshtastic", path: "/api/v1/map", parse: meshtastic },
    Feed { id: "meshcore", label: "MeshCore", path: "/api/v1/mc/nodes", parse: meshcore },
];

/// One feed row, checked and reduced to what the map needs.
#[derive(Debug, Clone, PartialEq)]
struct Sighting {
    id: String,
    name: Option<String>,
    role: Option<String>,
    hw_model: Option<String>,
    altitude_m: Option<f64>,
    position: Option<(f64, f64)>,
    /// The feed itself says the position is an estimate.
    estimated: bool,
    /// Unix seconds.
    heard: i64,
    source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub id: String,
    pub network: String,
    pub name: String,
    pub role: Option<String>,
    pub lat: f64,
    pub lon: f64,
    pub altitude_m: Option<f64>,
    pub hw_model: Option<String>,
    #[serde(serialize_with = "iso_seconds")]
    pub last_heard: i64,
    pub position_approximate: bool,
    pub sources: Vec<String>,
}

pub(crate) fn iso(t: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(t).ok()?.format(&Rfc3339).ok()
}

fn iso_seconds<S: Serializer>(t: &i64, s: S) -> Result<S::Ok, S::Error> {
    iso(*t).serialize(s)
}

pub(crate) fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// Feed times are UTC without saying so: `2026-12-31 18:34:18.000`.
fn utc(text: &str) -> Option<i64> {
    let day_and_time = text.get(..19)?;
    let rest = text[19..].strip_suffix('Z').unwrap_or(&text[19..]);
    let fraction = rest.is_empty() || rest.strip_prefix('.').is_some_and(|f| f.bytes().all(|b| b.is_ascii_digit()));
    if !fraction {
        return None;
    }
    let format = format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let t = PrimitiveDateTime::parse(&day_and_time.replacen('T', " ", 1), &format).ok()?;
    Some(t.assume_utc().unix_timestamp())
}

fn text(s: Option<String>) -> Option<String> {
    let clean: String = s?.chars().filter(|c| !c.is_control()).take(MAX_TEXT_CHARS).collect();
    Some(clean.trim().to_string()).filter(|t| !t.is_empty())
}

fn position(lat: Option<f64>, lon: Option<f64>) -> Option<(f64, f64)> {
    let (lat, lon) = (lat?, lon?);
    let valid = (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) && !(lat == 0.0 && lon == 0.0);
    valid.then_some((lat, lon))
}

/// 0 means "not set" in practice, and the feeds carry values like 11971 m.
fn altitude(m: Option<f64>) -> Option<f64> {
    m.filter(|m| *m != 0.0 && (-100.0..=4_500.0).contains(m))
}

fn meshtastic(row: Value) -> Option<Sighting> {
    #[derive(Deserialize)]
    struct Row {
        node_id: u32,
        long_name: Option<String>,
        short_name: Option<String>,
        role: Option<String>,
        hw_model: Option<String>,
        latitude: Option<f64>,
        longitude: Option<f64>,
        altitude_m: Option<f64>,
        last_seen_at: String,
        position_source: Option<String>,
    }
    let r: Row = serde_json::from_value(row).ok()?;
    Some(Sighting {
        id: format!("!{:08x}", r.node_id),
        name: text(r.long_name).or_else(|| text(r.short_name)),
        role: text(r.role),
        hw_model: text(r.hw_model),
        altitude_m: altitude(r.altitude_m),
        position: position(r.latitude, r.longitude),
        estimated: r.position_source.is_some_and(|s| s != "gps"),
        heard: utc(&r.last_seen_at)?,
        source: None,
    })
}

fn meshcore(row: Value) -> Option<Sighting> {
    #[derive(Deserialize)]
    struct Row {
        pubkey: String,
        name: Option<String>,
        role: Option<String>,
        lat: Option<f64>,
        lon: Option<f64>,
        last_heard: String,
        source: Option<String>,
        source_id: Option<String>,
    }
    let r: Row = serde_json::from_value(row).ok()?;
    let id = r.pubkey.to_ascii_lowercase();
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Some source ids are addresses of the operator's own machines.
    let word = |s: &String| {
        s.len() <= 32
            && s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let source = r.source.filter(word).map(|s| match r.source_id.filter(word) {
        Some(id) => format!("{s}/{id}"),
        None => s,
    });
    Some(Sighting {
        id,
        name: text(r.name),
        role: text(r.role),
        hw_model: None,
        altitude_m: None,
        position: position(r.lat, r.lon),
        estimated: false,
        heard: utc(&r.last_heard)?,
        source,
    })
}

/// Meshtastic nodes can blur their position by clearing low bits of
/// degrees x 1e7 and setting the next one. Twelve cleared means a cell of 90 m.
fn coarse(lat: f64, lon: f64) -> bool {
    let bits = |v: f64| ((v * 1e7).round() as i64).trailing_zeros() >= 12;
    let decimals = |v: f64| ((v * 1e3).round() / 1e3 - v).abs() < 1e-8;
    (bits(lat) && bits(lon)) || (decimals(lat) && decimals(lon))
}

/// The nearest point of a grid with cells about `m` metres wide.
fn rounded(lat: f64, lon: f64, m: f64) -> (f64, f64) {
    let snap = |v: f64, step: f64| ((v / step).round() * step * 1e6).round() / 1e6;
    let step = m / M_PER_DEG_LAT;
    let lat = snap(lat, step).clamp(-90.0, 90.0);
    (lat, snap(lon, step / lat.to_radians().cos().max(0.01)).clamp(-180.0, 180.0))
}

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS nodes (
        network TEXT NOT NULL,
        id TEXT NOT NULL,
        name TEXT,
        role TEXT,
        hw_model TEXT,
        altitude_m REAL,
        lat REAL NOT NULL,
        lon REAL NOT NULL,
        estimated INTEGER NOT NULL,
        last_heard INTEGER NOT NULL,
        -- {source: last heard}
        sources TEXT NOT NULL,
        PRIMARY KEY (network, id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS feeds (network TEXT PRIMARY KEY, updated_at INTEGER NOT NULL);";

struct Stored {
    s: Sighting,
    sources: BTreeMap<String, i64>,
}

fn stored(conn: &Connection, network: &str, since: i64) -> anyhow::Result<Vec<Stored>> {
    let mut q = conn.prepare_cached(
        "SELECT id, name, role, hw_model, altitude_m, lat, lon, estimated, last_heard, sources FROM nodes
         WHERE network = ?1 AND last_heard >= ?2 ORDER BY last_heard DESC, id",
    )?;
    let rows = q.query_map(params![network, since], |r| {
        let sources: String = r.get(9)?;
        Ok(Stored {
            s: Sighting {
                id: r.get(0)?,
                name: r.get(1)?,
                role: r.get(2)?,
                hw_model: r.get(3)?,
                altitude_m: r.get(4)?,
                position: Some((r.get(5)?, r.get(6)?)),
                estimated: r.get(7)?,
                heard: r.get(8)?,
                source: None,
            },
            sources: serde_json::from_str(&sources).unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Fold a poll into what is remembered. The newest report wins field by field,
/// so a bare one does not erase a name or a position heard earlier.
fn merge(known: &mut HashMap<String, Stored>, mut seen: Vec<Sighting>) {
    seen.sort_by_key(|s| s.heard);
    for mut s in seen {
        let source = s.source.take();
        let heard = s.heard;
        let node = match known.get_mut(&s.id) {
            Some(old) if heard >= old.s.heard => {
                s.name = s.name.or(old.s.name.take());
                s.role = s.role.or(old.s.role.take());
                s.hw_model = s.hw_model.or(old.s.hw_model.take());
                s.altitude_m = s.altitude_m.or(old.s.altitude_m);
                if s.position.is_none() {
                    (s.position, s.estimated) = (old.s.position, old.s.estimated);
                }
                old.s = s;
                old
            }
            Some(old) => old,
            None => {
                let id = s.id.clone();
                known.entry(id).or_insert(Stored { s, sources: BTreeMap::new() })
            }
        };
        if let Some(source) = source {
            let last = node.sources.entry(source).or_insert(heard);
            *last = heard.max(*last);
        }
    }
}

fn save(state: &AppState, feed: &Feed, seen: Vec<Sighting>) -> anyhow::Result<()> {
    let settings = state.store.get();
    let (now, oldest) = (now(), now() - settings.node_retention_days as i64 * DAY);
    let mut conn = state.store.conn();
    let tx = conn.transaction()?;
    let mut known: HashMap<String, Stored> =
        stored(&tx, feed.id, oldest)?.into_iter().map(|n| (n.s.id.clone(), n)).collect();
    // A clock running ahead must not keep a node on the map for years.
    merge(&mut known, seen.into_iter().map(|s| Sighting { heard: s.heard.min(now), ..s }).collect());
    let region = settings.region.enabled.then(|| settings.region.outer());
    tx.execute("DELETE FROM nodes WHERE network = ?1", params![feed.id])?;
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO nodes (network, id, name, role, hw_model, altitude_m, lat, lon, estimated, last_heard, sources)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for Stored { s, mut sources } in known.into_values() {
            let Some((lat, lon)) = s.position else { continue };
            if s.heard < oldest || region.is_some_and(|r| !r.contains(LatLon::new(lat, lon))) {
                continue;
            }
            sources.retain(|_, heard| *heard >= oldest);
            insert.execute(params![
                feed.id,
                s.id,
                s.name,
                s.role,
                s.hw_model,
                s.altitude_m,
                lat,
                lon,
                s.estimated,
                s.heard,
                serde_json::to_string(&sources)?,
            ])?;
        }
    }
    tx.execute(
        "INSERT INTO feeds (network, updated_at) VALUES (?1, ?2)
         ON CONFLICT(network) DO UPDATE SET updated_at = excluded.updated_at",
        params![feed.id, now],
    )?;
    tx.commit()?;
    Ok(())
}

/// Nodes heard since `since`, newest first, as visitors may see them: the
/// operator's rounding is already applied.
pub fn list(state: &AppState, network: &str, since: i64) -> anyhow::Result<Vec<Node>> {
    let settings = state.store.get();
    if !enabled(&settings) {
        return Ok(Vec::new());
    }
    let region = settings.region.enabled.then(|| settings.region.outer());
    let since = since.max(now() - settings.node_retention_days as i64 * DAY);
    let rows = stored(&state.store.conn(), network, since)?;
    let nodes = rows.into_iter().filter_map(|Stored { s, sources }| {
        let (mut lat, mut lon) = s.position?;
        if region.is_some_and(|r| !r.contains(LatLon::new(lat, lon))) {
            return None;
        }
        let round = settings.node_rounding_m;
        let position_approximate = round > 0.0 || s.estimated || coarse(lat, lon);
        if round > 0.0 {
            (lat, lon) = rounded(lat, lon, round);
        }
        Some(Node {
            name: s.name.unwrap_or_else(|| s.id.chars().take(12).collect()),
            id: s.id,
            network: network.to_string(),
            role: s.role,
            lat,
            lon,
            altitude_m: s.altitude_m,
            hw_model: s.hw_model,
            last_heard: s.heard,
            position_approximate,
            sources: sources.into_keys().collect(),
        })
    });
    Ok(nodes.take(MAX_LISTED).collect())
}

/// The time `days` ago, for [`list`]; everything without a limit.
pub fn since_days(days: Option<f64>) -> i64 {
    days.map_or(i64::MIN, |d| now() - (d * DAY as f64) as i64)
}

pub fn networks() -> impl Iterator<Item = &'static str> {
    FEEDS.iter().map(|f| f.id)
}

pub fn enabled(s: &Settings) -> bool {
    s.node_layers_enabled && !s.node_feed_url.is_empty()
}

/// The feed address: an https origin, or a folder under one, with a public host.
pub fn feed_url(text: &str) -> Result<url::Url, String> {
    let bad = || "Node feed address: use an https address without a query, such as https://hopwatch.example.org";
    let u = url::Url::parse(text).map_err(|_| bad())?;
    let public_host = match u.host() {
        Some(url::Host::Domain(d)) => d.contains('.'),
        Some(url::Host::Ipv4(ip)) => public(ip.into()),
        Some(url::Host::Ipv6(ip)) => public(ip.into()),
        None => false,
    };
    let plain = u.username().is_empty() && u.password().is_none() && u.query().is_none() && u.fragment().is_none();
    if u.scheme() != "https" || !public_host || !plain {
        return Err(bad().into());
    }
    Ok(u)
}

/// Whether an address is on the public internet. The feed address is typed in
/// by an admin, and must not become a way to read the operator's own network.
fn public(ip: IpAddr) -> bool {
    fn v4(ip: Ipv4Addr) -> bool {
        let [a, b, c, _] = ip.octets();
        !(ip.is_private()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_documentation()
            || a == 0
            || a >= 224
            || (a == 100 && (64..128).contains(&b))
            || (a == 192 && b == 0 && c == 0)
            || (a == 198 && (18..20).contains(&b)))
    }
    fn v6(ip: Ipv6Addr) -> bool {
        let s = ip.segments();
        // Global unicast, without the documentation, Teredo and 6to4 ranges.
        (s[0] & 0xe000) == 0x2000 && !(s[0] == 0x2001 && (s[1] == 0xdb8 || s[1] == 0)) && s[0] != 0x2002
    }
    match ip {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(|| v6(ip), v4),
    }
}

/// Resolves names to public addresses only. The check is made on the addresses
/// that are then connected to, so a name cannot change its answer in between.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let usable: Vec<SocketAddr> = found.filter(|a| public(a.ip())).collect();
            if usable.is_empty() {
                return Err("the name has no public address".into());
            }
            Ok(Box::new(usable.into_iter()) as Addrs)
        })
    }
}

/// A large JSON answer, ready to send in both forms.
pub(crate) struct Body {
    json: Bytes,
    gzip: Bytes,
}

impl Body {
    pub fn new(body: &Value) -> anyhow::Result<Self> {
        let json = serde_json::to_vec(body)?;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&json)?;
        Ok(Body { json: json.into(), gzip: gz.finish()?.into() })
    }

    pub fn reply(&self, headers: &HeaderMap) -> Response {
        let accepts = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or_default();
        let gzip = accepts.split(',').any(|e| e.split(';').next().is_some_and(|n| n.trim() == "gzip"));
        let common = [(header::CONTENT_TYPE, "application/json"), (header::VARY, "accept-encoding")];
        if gzip {
            (common, [(header::CONTENT_ENCODING, "gzip")], self.gzip.clone()).into_response()
        } else {
            (common, self.json.clone()).into_response()
        }
    }
}

pub struct Nodes {
    http: reqwest::Client,
    /// Set by tests only: a plain address on this machine.
    test_feed: Option<String>,
    errors: RwLock<HashMap<&'static str, String>>,
    cached: RwLock<Option<Arc<Body>>>,
    changed: tokio::sync::Notify,
}

pub(crate) fn client(guarded: bool, time_limit: Duration) -> anyhow::Result<reqwest::Client> {
    let same_host = reqwest::redirect::Policy::custom(|attempt| {
        let from = attempt.previous().last().map(url::Url::origin);
        if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if from.is_some_and(|o| o == attempt.url().origin()) {
            attempt.follow()
        } else {
            attempt.error("redirect to another host")
        }
    });
    let mut b = reqwest::Client::builder()
        .user_agent(concat!("PathLess/", env!("CARGO_PKG_VERSION")))
        .timeout(time_limit)
        .no_proxy()
        .redirect(same_host);
    if guarded {
        b = b.https_only(true).dns_resolver(Arc::new(PublicOnly));
    }
    Ok(b.build()?)
}

impl Nodes {
    pub fn new(test_feed: Option<String>) -> anyhow::Result<Self> {
        Ok(Nodes {
            http: client(test_feed.is_none(), FEED_TIMEOUT)?,
            test_feed,
            errors: RwLock::default(),
            cached: RwLock::default(),
            changed: tokio::sync::Notify::new(),
        })
    }

    /// Poll again now and rebuild the answer, after a settings change.
    pub fn settings_changed(&self) {
        *self.cached.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.changed.notify_one();
    }

    fn error(&self, network: &str) -> Option<String> {
        self.errors.read().unwrap_or_else(|e| e.into_inner()).get(network).cloned()
    }
}

async fn fetch(state: &AppState, path: &str) -> anyhow::Result<Vec<Value>> {
    #[derive(Deserialize)]
    struct Reply {
        nodes: Vec<Value>,
    }
    let base = match &state.nodes.test_feed {
        Some(u) => u.clone(),
        None => feed_url(&state.store.get().node_feed_url).map_err(anyhow::Error::msg)?.to_string(),
    };
    let request = state.nodes.http.get(format!("{}{path}", base.trim_end_matches('/')));
    let reply = request.header(header::ACCEPT_ENCODING, "gzip").send().await?.error_for_status()?;
    let gzip = reply.headers().get(header::CONTENT_ENCODING).is_some_and(|v| v == "gzip");
    let mut body = read_capped(reply, MAX_FEED_BYTES).await?;
    if gzip {
        let mut plain = Vec::new();
        // One byte over the cap tells "too large" from "just fits".
        flate2::read::GzDecoder::new(body.as_slice()).take(MAX_FEED_BYTES as u64 + 1).read_to_end(&mut plain)?;
        if plain.len() > MAX_FEED_BYTES {
            bail!("larger than {MAX_FEED_BYTES} bytes");
        }
        body = plain;
    }
    let reply: Reply = serde_json::from_slice(&body).context("not the expected JSON")?;
    Ok(reply.nodes)
}

async fn poll_feed(state: &Arc<AppState>, feed: &'static Feed) -> anyhow::Result<()> {
    let rows = fetch(state, feed.path).await?;
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        let given = rows.len();
        let seen: Vec<Sighting> = rows.into_iter().filter_map(feed.parse).collect();
        // A few bad rows are normal. All of them bad means the feed changed.
        if seen.is_empty() && given > 0 {
            bail!("none of the {given} rows were understood");
        }
        save(&state, feed, seen)
    })
    .await?
}

/// Read both feeds. One failing leaves the other, and its own earlier data, alone.
pub async fn poll(state: &Arc<AppState>) {
    for feed in &FEEDS {
        let outcome = poll_feed(state, feed).await;
        let mut errors = state.nodes.errors.write().unwrap_or_else(|e| e.into_inner());
        match outcome {
            Ok(()) => {
                errors.remove(feed.id);
            }
            Err(e) => {
                tracing::warn!(network = feed.id, "node feed: {e:#}");
                errors.insert(feed.id, format!("{e:#}"));
            }
        }
    }
    *state.nodes.cached.write().unwrap_or_else(|e| e.into_inner()) = None;
}

pub async fn poll_forever(state: Arc<AppState>) {
    loop {
        if enabled(&state.store.get()) {
            poll(&state).await;
        }
        let wait = Duration::from_secs(state.store.get().node_poll_minutes * 60);
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = state.nodes.changed.notified() => {}
        }
    }
}

fn updated_at(state: &AppState, network: &str) -> anyhow::Result<Option<i64>> {
    use rusqlite::OptionalExtension as _;
    let conn = state.store.conn();
    let q = "SELECT updated_at FROM feeds WHERE network = ?1";
    Ok(conn.query_row(q, params![network], |r| r.get(0)).optional()?)
}

/// What the admin page shows, with the cause of a failure spelled out.
pub fn admin_view(state: &AppState) -> anyhow::Result<Value> {
    let mut out = Vec::new();
    for f in &FEEDS {
        let known: i64 =
            state
                .store
                .conn()
                .query_row("SELECT count(*) FROM nodes WHERE network = ?1", params![f.id], |r| r.get(0))?;
        out.push(json!({
            "id": f.id,
            "label": f.label,
            "stored": known,
            "updatedAt": updated_at(state, f.id)?.and_then(iso),
            "error": state.nodes.error(f.id),
        }));
    }
    Ok(Value::Array(out))
}

fn build(state: &AppState) -> anyhow::Result<Body> {
    let (mut nodes, mut networks, mut latest) = (Vec::new(), Vec::new(), None);
    if enabled(&state.store.get()) {
        for f in &FEEDS {
            let (list, at) = (list(state, f.id, i64::MIN)?, updated_at(state, f.id)?);
            // The cause may name the operator's servers, so visitors get this.
            let error = state.nodes.error(f.id).map(|_| match at {
                Some(_) => "The last update failed. These are earlier nodes",
                None => "No nodes could be loaded yet",
            });
            networks.push(json!({
                "id": f.id, "label": f.label, "count": list.len(), "updatedAt": at.and_then(iso), "error": error,
            }));
            nodes.extend(list);
            latest = latest.max(at);
        }
    }
    Body::new(&json!({ "updatedAt": latest.and_then(iso), "nodes": nodes, "networks": networks }))
}

pub async fn node_layers(State(state): State<Arc<AppState>>, headers: HeaderMap) -> crate::routes::ApiResult<Response> {
    let ready = state.nodes.cached.read().unwrap_or_else(|e| e.into_inner()).clone();
    let body = match ready {
        Some(b) => b,
        None => {
            let s = state.clone();
            let built = crate::routes::short(&state, move || {
                // Whoever comes second finds the first one's work.
                let mut cached = s.nodes.cached.write().unwrap_or_else(|e| e.into_inner());
                match &*cached {
                    Some(b) => Ok(b.clone()),
                    None => build(&s).map(|b| cached.insert(Arc::new(b)).clone()),
                }
            });
            built.await?.map_err(crate::admin::internal)?
        }
    };
    Ok(body.reply(&headers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_times_are_read_as_utc() {
        assert_eq!(utc("1970-01-02 00:00:01.500"), Some(86_401));
        assert_eq!(utc("2026-12-31T18:34:18Z").and_then(iso).as_deref(), Some("2026-12-31T18:34:18Z"));
        for bad in ["", "2026-12-31", "2026-13-31 00:00:00", "2026-12-31 18:34:18+01:00", "2026-12-31 18:34:18.x"] {
            assert_eq!(utc(bad), None, "{bad}");
        }
    }

    #[test]
    fn positions_and_altitudes() {
        assert_eq!(position(Some(0.0), Some(0.0)), None);
        assert_eq!(position(Some(91.0), Some(1.0)), None);
        assert_eq!(position(Some(f64::NAN), Some(1.0)), None);
        assert_eq!(position(Some(41.6), None), None);
        assert_eq!(position(Some(41.6), Some(-87.2)), Some((41.6, -87.2)));
        assert_eq!((altitude(Some(11_971.0)), altitude(Some(0.0)), altitude(Some(190.0))), (None, None, Some(190.0)));

        // 13 bit precision clears 18 bits; a GPS fix has none cleared.
        let blur = |v: f64| (((v * 1e7) as i64 >> 19 << 19) + (1 << 18)) as f64 / 1e7;
        assert!(coarse(blur(41.6123457), blur(-87.2123457)));
        assert!(coarse(41.61, -87.212));
        assert!(!coarse(41.6123457, -87.2123457) && !coarse(41.61, -87.2123457));

        let (lat, lon) = rounded(41.6123457, -87.2123457, 1_000.0);
        let off = pathless_data::geodesy::haversine_m(LatLon::new(lat, lon), LatLon::new(41.6123457, -87.2123457));
        assert!(off > 1.0 && off < 710.0, "{off}");
        assert_eq!(rounded(lat, lon, 1_000.0), (lat, lon));
    }

    #[test]
    fn source_names_never_carry_addresses() {
        let row = |source: &str, id: &str| {
            meshcore(json!({"pubkey": "AB".repeat(32), "last_heard": "2026-12-31 18:00:00.000",
                            "source": source, "source_id": id}))
            .unwrap()
        };
        assert_eq!(row("corescope", "northside").source.as_deref(), Some("corescope/northside"));
        assert_eq!(row("mqtt", "127.0.0.1").source.as_deref(), Some("mqtt"));
        assert_eq!(row("10.0.0.4:1883", "x").source, None);
        assert_eq!(row("mqtt", "x").id, "ab".repeat(32));
    }

    #[test]
    fn only_public_https_feeds() {
        for good in ["https://hopwatch.example.org", "https://example.org/hopwatch/", "https://8.8.8.8"] {
            assert!(feed_url(good).is_ok(), "{good}");
        }
        for bad in [
            "http://hopwatch.example.org",
            "https://localhost",
            "https://127.0.0.1",
            "https://0x7f000001",
            "https://192.168.1.4",
            "https://[::1]",
            "https://[::ffff:10.0.0.1]",
            "https://user:pw@example.org",
            "https://example.org/?a=1",
            "nonsense",
        ] {
            assert!(feed_url(bad).is_err(), "{bad}");
        }
        for bad in ["10.1.2.3", "172.16.0.1", "169.254.1.1", "100.64.0.1", "0.0.0.0", "224.0.0.1", "fe80::1", "fd00::1"]
        {
            assert!(!public(bad.parse().unwrap()), "{bad}");
        }
        assert!(public("1.1.1.1".parse().unwrap()) && public("2606:4700::1111".parse().unwrap()));
    }

    #[tokio::test]
    async fn names_with_private_addresses_are_refused() {
        let e = client(true, FEED_TIMEOUT).unwrap().get("https://localhost:9/").send().await.unwrap_err();
        assert!(format!("{:#}", anyhow::Error::from(e)).contains("no public address"));
        assert!(client(true, FEED_TIMEOUT).unwrap().get("http://example.org/").send().await.is_err());
    }
}
