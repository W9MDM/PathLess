//! Registered antenna structures from the FCC's Antenna Structure Registration
//! database, as possible places for a node. The FCC publishes the whole country
//! as one archive a week; only standing structures in the region are kept, and
//! nothing about owners or contacts is read.
//!
//! Layout of the two files used, `|` between fields, checked against the file of
//! 2026-12-27 (heights are metres, positions NAD 83, which is within about a
//! metre of what maps use):
//! - `RA.dat`: 3 registration number, 4 system id, 5 purpose of the last filing,
//!   8 status, 12 constructed, 13 dismantled, 24 city, 25 state, 28 height
//!   without antennas, 29 ground above sea level, 30 height with everything on it,
//!   31 the sum of 29 and 30, 32 structure type
//! - `CO.dat`: 4 system id, 5 `T` for the structure or `A` for the array it is
//!   in, 6 to 9 latitude (degrees, minutes, seconds, N or S), 11 to 14 longitude

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Cursor, Read as _};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{bail, Context as _};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use pathless_data::{BBox, LatLon};
use rusqlite::{params, Connection, OptionalExtension as _};
use serde::Serialize;
use serde_json::{json, Value};

use crate::discord::read_capped;
use crate::nodes::{self, Body};
use crate::settings::Settings;
use crate::state::AppState;

const SOURCE: &str = "https://data.fcc.gov/download/pub/uls/complete/r_tower.zip";
const TEST_PATH: &str = "/r_tower.zip";
/// The archive was 38 MB, and its largest file read here 56 MB, in December 2026.
const MAX_ARCHIVE_BYTES: usize = 150_000_000;
const MAX_FILE_BYTES: u64 = 400_000_000;
const MAX_LINE_BYTES: u64 = 16_384;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const REFRESH: i64 = 7 * 86_400;
const RETRY: i64 = 6 * 3_600;
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);
/// Tallest first beyond this. Indiana and its margin has about 8,700.
const MAX_LISTED: usize = 20_000;
/// The tallest structure in the country is 629 m.
const MAX_HEIGHT_M: f64 = 700.0;

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS towers (
        id INTEGER PRIMARY KEY,
        registration TEXT NOT NULL,
        lat REAL NOT NULL,
        lon REAL NOT NULL,
        height_m REAL NOT NULL,
        ground_m REAL,
        type TEXT,
        city TEXT,
        state TEXT,
        status TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS tower_source (
        one INTEGER PRIMARY KEY CHECK (one = 1),
        checked_at INTEGER NOT NULL,
        -- Last-Modified of the archive, as sent
        published TEXT,
        region TEXT NOT NULL
    );";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tower {
    /// The FCC's system id, which its registration pages are addressed by.
    pub id: i64,
    pub registration: String,
    pub lat: f64,
    pub lon: f64,
    /// Overall height above ground, with everything on top.
    pub height_m: f64,
    pub ground_m: Option<f64>,
    /// The FCC's code, such as `LTOWER`.
    pub r#type: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    /// `constructed`, or `changeApproved` when a change to a standing structure
    /// was granted and not yet reported as done.
    pub status: String,
}

fn word(field: Option<&str>, max: usize) -> Option<String> {
    let clean: String = field?.chars().filter(|c| !c.is_control()).take(max).collect();
    Some(clean.trim().to_string()).filter(|t| !t.is_empty())
}

/// Degrees, minutes, seconds and hemisphere from field `i` on.
fn degrees(f: &[&str], i: usize, negative: &str, positive: &str) -> Option<f64> {
    let part = |k: usize, max: f64| -> Option<f64> {
        let v: f64 = f.get(i + k)?.parse().ok()?;
        (0.0..=max).contains(&v).then_some(v)
    };
    let v = part(0, 180.0)? + part(1, 59.0)? / 60.0 + part(2, 60.0)? / 3_600.0;
    match *f.get(i + 3)? {
        h if h == positive => Some(v),
        h if h == negative => Some(-v),
        _ => None,
    }
}

fn position(f: &[&str]) -> Option<(i64, LatLon)> {
    if f.first() != Some(&"CO") || f.get(5) != Some(&"T") {
        return None;
    }
    let (lat, lon) = (degrees(f, 6, "S", "N")?, degrees(f, 11, "W", "E")?);
    ((-90.0..=90.0).contains(&lat) && lat != 0.0).then_some((f[4].parse().ok()?, LatLon::new(lat, lon)))
}

/// Whether a structure stands, as far as the registration tells. `C` is
/// constructed. `G` is granted: with a construction date that is an approved
/// change to a standing structure, without one it was only ever planned. The
/// others are dismantled, cancelled or terminated.
fn standing(f: &[&str]) -> Option<&'static str> {
    let (built, gone) = (!f.get(12)?.is_empty(), !f.get(13)?.is_empty());
    match *f.get(8)? {
        "C" if !gone => Some("constructed"),
        "G" if built && !gone => Some("changeApproved"),
        _ => None,
    }
}

fn tower(f: &[&str], at: LatLon) -> Option<Tower> {
    let metres =
        |i: usize, min: f64, max: f64| f.get(i).and_then(|v| v.parse::<f64>().ok()).filter(|v| (min..=max).contains(v));
    let code = |s: &String| s.bytes().all(|b| b.is_ascii_alphanumeric());
    Some(Tower {
        id: f.get(4)?.parse().ok()?,
        registration: word(f.get(3).copied(), 10).filter(code)?,
        lat: at.lat,
        lon: at.lon,
        height_m: metres(30, 0.1, MAX_HEIGHT_M)?,
        ground_m: metres(29, -100.0, 4_500.0),
        r#type: word(f.get(32).copied(), 10).filter(code),
        city: word(f.get(24).copied(), 40),
        state: word(f.get(25).copied(), 2).filter(code),
        status: standing(f)?.to_string(),
    })
}

/// Run `each` on the fields of every line of one file in the archive. The size
/// written in the archive is not trusted: reading stops at a limit.
fn read_file(archive: &[u8], name: &str, max: u64, mut each: impl FnMut(&[&str])) -> anyhow::Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).context("not a zip archive")?;
    let file = zip.by_name(name).with_context(|| format!("{name} is missing"))?;
    let mut reader = BufReader::new(file.take(max + 1));
    let (mut line, mut total) = (Vec::new(), 0);
    loop {
        line.clear();
        let n = (&mut reader).take(MAX_LINE_BYTES).read_until(b'\n', &mut line).context("damaged archive")? as u64;
        if n == 0 {
            return Ok(());
        }
        total += n;
        if total > max {
            bail!("{name} is larger than {max} bytes");
        }
        if n == MAX_LINE_BYTES {
            bail!("{name} has a line longer than {MAX_LINE_BYTES} bytes");
        }
        let text = String::from_utf8_lossy(&line);
        let fields: Vec<&str> = text.trim_end().split('|').map(str::trim).collect();
        each(&fields);
    }
}

/// Standing structures inside `region`, or anywhere without one.
fn parse(archive: &[u8], region: Option<BBox>, max: u64) -> anyhow::Result<Vec<Tower>> {
    let mut at = HashMap::new();
    let mut positions = 0usize;
    read_file(archive, "CO.dat", max, |f| {
        if let Some((id, p)) = position(f) {
            positions += 1;
            if region.is_none_or(|r| r.contains(p)) {
                at.insert(id, p);
            }
        }
    })?;
    let (mut understood, mut towers) = (0usize, Vec::new());
    read_file(archive, "RA.dat", max, |f| {
        if f.first() != Some(&"RA") || f.len() < 33 {
            return;
        }
        understood += 1;
        let p = f[4].parse().ok().and_then(|id: i64| at.get(&id));
        towers.extend(p.and_then(|p| tower(f, *p)));
    })?;
    if positions == 0 || understood == 0 {
        bail!("none of the rows were understood");
    }
    Ok(towers)
}

pub struct Towers {
    http: reqwest::Client,
    url: String,
    state: RwLock<Progress>,
    cached: RwLock<Option<Arc<Body>>>,
    changed: tokio::sync::Notify,
}

#[derive(Default)]
struct Progress {
    error: Option<String>,
    /// Unix seconds of the last failure.
    failed_at: Option<i64>,
}

impl Towers {
    /// `test_origin` is set by tests only: a plain address on this machine.
    pub fn new(test_origin: Option<&str>) -> anyhow::Result<Self> {
        Ok(Towers {
            http: nodes::client(test_origin.is_none(), DOWNLOAD_TIMEOUT)?,
            url: test_origin.map_or(SOURCE.to_string(), |o| format!("{o}{TEST_PATH}")),
            state: RwLock::default(),
            cached: RwLock::default(),
            changed: tokio::sync::Notify::new(),
        })
    }

    /// Rebuild the answer and see whether a download is due.
    pub fn settings_changed(&self) {
        self.forget();
        self.progress(|p| p.failed_at = None);
        self.changed.notify_one();
    }

    fn forget(&self) {
        *self.cached.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn progress<T>(&self, f: impl FnOnce(&mut Progress) -> T) -> T {
        f(&mut self.state.write().unwrap_or_else(|e| e.into_inner()))
    }
}

struct Source {
    checked_at: i64,
    published: Option<String>,
    region: String,
}

fn source(conn: &Connection) -> anyhow::Result<Option<Source>> {
    let row = |r: &rusqlite::Row| Ok(Source { checked_at: r.get(0)?, published: r.get(1)?, region: r.get(2)? });
    Ok(conn.query_row("SELECT checked_at, published, region FROM tower_source", [], row).optional()?)
}

fn region(s: &Settings) -> Option<BBox> {
    s.region.enabled.then(|| s.region.outer())
}

/// The region as text, to notice that what is stored was filtered by another.
fn region_key(s: &Settings) -> String {
    region(s).map_or(String::new(), |b| format!("{:.4},{:.4},{:.4},{:.4}", b.min_lon, b.min_lat, b.max_lon, b.max_lat))
}

fn save(state: &AppState, towers: &[Tower], published: Option<&str>, region: &str) -> anyhow::Result<()> {
    let mut conn = state.store.conn();
    let tx = conn.transaction()?;
    let known: i64 = tx.query_row("SELECT count(*) FROM towers", [], |r| r.get(0))?;
    let same_region = source(&tx)?.is_some_and(|s| s.region == region);
    // Registrations come and go by a handful a week.
    if same_region && towers.len() < known as usize / 2 {
        bail!("only {} structures instead of about {known}, so the earlier list was kept", towers.len());
    }
    tx.execute("DELETE FROM towers", [])?;
    {
        let mut insert = tx.prepare(
            "INSERT OR REPLACE INTO towers (id, registration, lat, lon, height_m, ground_m, type, city, state, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for t in towers {
            insert.execute(params![
                t.id,
                t.registration,
                t.lat,
                t.lon,
                t.height_m,
                t.ground_m,
                t.r#type,
                t.city,
                t.state,
                t.status
            ])?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO tower_source (one, checked_at, published, region) VALUES (1, ?1, ?2, ?3)",
        params![nodes::now(), published, region],
    )?;
    tx.commit()?;
    Ok(())
}

async fn download(state: &Arc<AppState>) -> anyhow::Result<()> {
    let settings = state.store.get();
    let key = region_key(&settings);
    let known = source(&state.store.conn())?.filter(|s| s.region == key).and_then(|s| s.published);
    let mut request = state.towers.http.get(&state.towers.url);
    if let Some(at) = &known {
        request = request.header(header::IF_MODIFIED_SINCE, at);
    }
    let reply = request.send().await?.error_for_status()?;
    if reply.status() == StatusCode::NOT_MODIFIED {
        state.store.conn().execute("UPDATE tower_source SET checked_at = ?1", params![nodes::now()])?;
        return Ok(());
    }
    let published = reply.headers().get(header::LAST_MODIFIED).and_then(|v| v.to_str().ok()).map(str::to_string);
    let archive = read_capped(reply, MAX_ARCHIVE_BYTES).await?;
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        let towers = parse(&archive, region(&settings), MAX_FILE_BYTES)?;
        save(&state, &towers, published.as_deref(), &key)?;
        tracing::info!(towers = towers.len(), "tower registrations read");
        Ok(())
    })
    .await?
}

/// Read the FCC's file now. A failure leaves the earlier list alone.
pub async fn refresh(state: &Arc<AppState>) {
    let outcome = download(state).await;
    if let Err(e) = &outcome {
        tracing::warn!("tower registrations: {e:#}");
    }
    state.towers.progress(|p| {
        p.failed_at = outcome.is_err().then(nodes::now);
        p.error = outcome.err().map(|e| format!("{e:#}"));
    });
    state.towers.forget();
}

/// Whether the list is a week old, or was made for another region.
fn due(state: &AppState) -> anyhow::Result<bool> {
    let settings = state.store.get();
    if !settings.towers_enabled {
        return Ok(false);
    }
    if state.towers.progress(|p| p.failed_at).is_some_and(|t| nodes::now() - t < RETRY) {
        return Ok(false);
    }
    let known = source(&state.store.conn())?;
    Ok(known.is_none_or(|s| nodes::now() - s.checked_at >= REFRESH || s.region != region_key(&settings)))
}

pub async fn refresh_forever(state: Arc<AppState>) {
    loop {
        match due(&state) {
            Ok(true) => refresh(&state).await,
            Ok(false) => {}
            Err(e) => tracing::warn!("tower registrations: {e:#}"),
        }
        tokio::select! {
            () = tokio::time::sleep(CHECK_EVERY) => {}
            () = state.towers.changed.notified() => {}
        }
    }
}

fn list(state: &AppState) -> anyhow::Result<Vec<Tower>> {
    let region = region(&state.store.get());
    let conn = state.store.conn();
    let mut q = conn.prepare(
        "SELECT id, registration, lat, lon, height_m, ground_m, type, city, state, status FROM towers
         ORDER BY height_m DESC, id",
    )?;
    let rows = q.query_map([], |r| {
        Ok(Tower {
            id: r.get(0)?,
            registration: r.get(1)?,
            lat: r.get(2)?,
            lon: r.get(3)?,
            height_m: r.get(4)?,
            ground_m: r.get(5)?,
            r#type: r.get(6)?,
            city: r.get(7)?,
            state: r.get(8)?,
            status: r.get(9)?,
        })
    })?;
    let inside = |t: &Tower| region.is_none_or(|r| r.contains(LatLon::new(t.lat, t.lon)));
    Ok(rows.collect::<Result<Vec<_>, _>>()?.into_iter().filter(inside).take(MAX_LISTED).collect())
}

/// What the admin page shows, with the cause of a failure spelled out.
pub fn admin_view(state: &AppState) -> anyhow::Result<Value> {
    let conn = state.store.conn();
    let stored: i64 = conn.query_row("SELECT count(*) FROM towers", [], |r| r.get(0))?;
    let s = source(&conn)?;
    Ok(json!({
        "stored": stored,
        "checkedAt": s.as_ref().and_then(|s| nodes::iso(s.checked_at)),
        "published": s.and_then(|s| s.published),
        "error": state.towers.progress(|p| p.error.clone()),
    }))
}

fn build(state: &AppState) -> anyhow::Result<Body> {
    let enabled = state.store.get().towers_enabled;
    let towers = if enabled { list(state)? } else { Vec::new() };
    let source = source(&state.store.conn())?.filter(|_| enabled);
    // The cause of a failure is for the admin.
    let error = (enabled && state.towers.progress(|p| p.error.is_some())).then_some(match source {
        Some(_) => "The last update failed. This is an earlier list",
        None => "The list could not be loaded yet",
    });
    Body::new(&json!({
        "towers": towers,
        "checkedAt": source.as_ref().and_then(|s| nodes::iso(s.checked_at)),
        "published": source.and_then(|s| s.published),
        "error": error,
    }))
}

pub async fn towers(State(state): State<Arc<AppState>>, headers: HeaderMap) -> crate::routes::ApiResult<Response> {
    let ready = state.towers.cached.read().unwrap_or_else(|e| e.into_inner()).clone();
    let body = match ready {
        Some(b) => b,
        None => {
            let s = state.clone();
            let built = crate::routes::short(&state, move || {
                // Whoever comes second finds the first one's work.
                let mut cached = s.towers.cached.write().unwrap_or_else(|e| e.into_inner());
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

    fn fields(line: &str) -> Vec<&str> {
        line.split('|').collect()
    }

    #[test]
    fn positions_are_read_or_refused() {
        let (id, p) =
            position(&fields("CO|REG|A1|1000649|97084|T|41|30|36.0|N|149436.0|87|7|30.0|W|313650.0||")).unwrap();
        assert_eq!(id, 97_084);
        assert!((p.lat - 41.51).abs() < 1e-9 && (p.lon + 87.125).abs() < 1e-9);
        for bad in [
            "CO|REG|A1|1|2|A|41|30|36.0|N|0|87|7|30.0|W|0||", // the array, not the structure
            "CO|REG|A1|1|2|T||||N||87|7|30.0|W|0||",
            "CO|REG|A1|1|2|T|41|75|36.0|N|0|87|7|30.0|W|0||",
            "CO|REG|A1|1|2|T|41|30|36.0||0|87|7|30.0|W|0||",
            "CO|REG|A1|1|2|T|91|30|36.0|N|0|87|7|30.0|W|0||",
            "CO|REG",
            "",
        ] {
            assert!(position(&fields(bad)).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_standing_structures() {
        let of = |status, built, gone| {
            let mut f = vec![""; 33];
            (f[8], f[12], f[13]) = (status, built, gone);
            standing(&f)
        };
        assert_eq!(of("C", "05/12/1997", ""), Some("constructed"));
        assert_eq!(of("G", "05/12/1997", ""), Some("changeApproved"));
        assert_eq!(of("G", "", ""), None, "only planned");
        for status in ["I", "A", "T", ""] {
            assert_eq!(of(status, "05/12/1997", ""), None, "{status}");
        }
        assert_eq!(of("C", "05/12/1997", "01/01/2020"), None);
    }

    #[test]
    fn oversized_and_odd_archives_are_refused() {
        use std::io::Write as _;
        let zip = |files: &[(&str, Vec<u8>)]| {
            let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for (name, data) in files {
                let how = zip::write::SimpleFileOptions::default();
                z.start_file(*name, how.compression_method(zip::CompressionMethod::Deflated)).unwrap();
                z.write_all(data).unwrap();
            }
            z.finish().unwrap().into_inner()
        };
        let why = |archive: &[u8], max| parse(archive, None, max).unwrap_err().to_string();
        assert!(why(b"<html>Access denied</html>", 1_000).contains("not a zip"));
        assert!(why(&zip(&[("x", vec![])]), 1_000).contains("CO.dat is missing"));
        let bomb = zip(&[("CO.dat", b"CO|x\n".repeat(200_000))]);
        assert!(bomb.len() < 10_000 && why(&bomb, 100_000).contains("larger than"));
        assert!(why(&zip(&[("CO.dat", vec![b'a'; 50_000])]), 100_000).contains("longer than"));
        let junk = zip(&[("CO.dat", b"a|b\n".to_vec()), ("RA.dat", b"c\n".to_vec())]);
        assert!(why(&junk, 1_000).contains("understood"));
    }
}
