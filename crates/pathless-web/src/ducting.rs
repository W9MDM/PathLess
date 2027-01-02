//! Ducting forecast: how much further radio reaches than normal, every hour for
//! two days, from NOAA's HRRR weather model.
//!
//! The model runs every hour, but only the runs of 00, 06, 12 and 18 UTC look 48
//! hours ahead, and those are the ones used. One forecast hour is a file of about
//! 780 MB. An index beside it says where each field is, so only temperature and
//! humidity at the lowest levels and the pressure at the ground are read, and of
//! those no more than the rows up to the region's northern edge.
//!
//! The model's levels follow the ground: the pressure at a level is a fixed line
//! of the pressure at the ground. That line is worked out once per run, which
//! saves reading two more fields per level. Heights follow from the pressures.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{bail, ensure, Context as _};
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use axum::Json;
use pathless_data::{BBox, LatLon};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use time::macros::format_description;
use time::OffsetDateTime;
use tokio::task::JoinSet;

use crate::discord::read_capped;
use crate::grib::{self, Grid, Message};
use crate::nodes::{self, Body};
use crate::refraction::{stack, Air, Level};
use crate::routes::{ApiError, ApiJson, ApiResult};
use crate::settings::Settings;
use crate::state::AppState;
use crate::validate;

const SOURCE: &str = "https://noaa-hrrr-bdp-pds.s3.amazonaws.com";
const MODEL: &str = "NOAA HRRR";
const ATTRIBUTION: &str = "Weather model: NOAA HRRR. Forecast worked out by PathLess, not by NOAA";
const LAST_HOUR: u32 = 48;
const RUN_EVERY: i64 = 6 * 3_600;
/// The last hour of a run is published about 1 h 50 min after its start.
const RUN_DELAY: i64 = 100 * 60;
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// The least time spent on each forecast hour, so that a home connection stays usable.
const PACE: Duration = Duration::from_secs(10);
const PARALLEL: usize = 4;
const MAX_INDEX_BYTES: usize = 2_000_000;
const MAX_FIELD_BYTES: u64 = 20_000_000;

/// Levels from the ground up. The twelfth is about 1.9 km above it.
const LEVELS: usize = 12;
/// Numbers kept per place and hour: ground pressure, then temperature and humidity of each level.
const KEPT: usize = 1 + 2 * LEVELS;
/// Indiana and its margin has about 24,000 places.
const MAX_CELLS: usize = 150_000;
const PIXELS_PER_CELL: f64 = 2.0;
/// Ducts this many cells away, 36 km, count as nearby.
const NEARBY: usize = 12;

const DUCT: u8 = 0x80;
const DUCT_COLOR: [u8; 3] = [0xd6, 0x28, 0x6b];
/// From this score on, its color and what it means.
const SCALE: [(u8, [u8; 3], &str); 4] = [
    (2, [0x8f, 0xc9, 0xe8], "6 to 18% further"),
    (5, [0x2b, 0x83, 0xba], "18 to 30% further"),
    (8, [0xf0, 0x9a, 0x2a], "Over 30% further"),
    (11, DUCT_COLOR, "Model shows a duct"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    GroundPressure,
    Pressure(u32),
    Temperature(u32),
    Humidity(u32),
}

impl Field {
    /// How the index file names it.
    fn index_name(self) -> (&'static str, String) {
        let level = |k| format!("{k} hybrid level");
        match self {
            Field::GroundPressure => ("PRES", "surface".into()),
            Field::Pressure(k) => ("PRES", level(k)),
            Field::Temperature(k) => ("TMP", level(k)),
            Field::Humidity(k) => ("SPFH", level(k)),
        }
    }

    fn matches(self, m: &Message) -> bool {
        let (category, number, surface, level) = match self {
            Field::GroundPressure => (3, 0, 1, None),
            Field::Pressure(k) => (3, 0, 105, Some(k)),
            Field::Temperature(k) => (0, 0, 105, Some(k)),
            Field::Humidity(k) => (1, 0, 105, Some(k)),
        };
        (m.category, m.number, m.surface) == (category, number, surface) && level.is_none_or(|k| k == m.level)
    }
}

/// Where a field is in the data file. Lines look like
/// `14:7886621:d=2027010200:TMP:1 hybrid level:12 hour fcst:`.
fn locate(index: &str, field: Field) -> anyhow::Result<Range<u64>> {
    let (name, level) = field.index_name();
    let offset = |line: &str| line.split(':').nth(1).and_then(|o| o.parse::<u64>().ok());
    let mut lines = index.lines();
    while let Some(line) = lines.next() {
        let mut parts = line.split(':').skip(3);
        if parts.next() == Some(name) && parts.next() == Some(&level) {
            let (from, to) = (offset(line), lines.next().and_then(offset));
            if let (Some(from), Some(to)) = (from, to) {
                ensure!(from < to && to - from <= MAX_FIELD_BYTES, "{name} at {level} has an odd size");
                return Ok(from..to);
            }
        }
    }
    bail!("{name} at {level} is not in the index")
}

/// The part of the model's grid that covers the region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Cut {
    grid: Grid,
    col: usize,
    row: usize,
    cols: usize,
    rows: usize,
    /// West, south, east, north of the map.
    bounds: [f64; 4],
}

impl Cut {
    fn new(grid: Grid, b: BBox) -> anyhow::Result<Self> {
        let (mut low, mut high) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
        for i in 0..=40 {
            let f = f64::from(i) / 40.0;
            let (lat, lon) = (b.min_lat + f * (b.max_lat - b.min_lat), b.min_lon + f * (b.max_lon - b.min_lon));
            for p in [(lat, b.min_lon), (lat, b.max_lon), (b.min_lat, lon), (b.max_lat, lon)] {
                let (c, r) = grid.index(LatLon::new(p.0, p.1));
                low = (low.0.min(c), low.1.min(r));
                high = (high.0.max(c), high.1.max(r));
            }
        }
        let inside = low.0 >= 0.0 && low.1 >= 0.0 && high.0 < (grid.nx - 1) as f64 && high.1 < (grid.ny - 1) as f64;
        ensure!(inside, "the region reaches outside the weather model, which covers the 48 states");
        let (col, row) = (low.0 as usize, low.1 as usize);
        let (cols, rows) = (high.0.ceil() as usize - col + 1, high.1.ceil() as usize - row + 1);
        ensure!(cols * rows <= MAX_CELLS, "the region is too large for the ducting forecast");
        Ok(Cut { grid, col, row, cols, rows, bounds: [b.min_lon, b.min_lat, b.max_lon, b.max_lat] })
    }

    fn cells(&self) -> usize {
        self.cols * self.rows
    }

    /// Values needed from the start of each field.
    fn points(&self) -> usize {
        (self.row + self.rows) * self.grid.nx
    }

    fn take<'a>(&'a self, values: &'a [f32]) -> impl Iterator<Item = f32> + 'a {
        (self.row..self.row + self.rows).flat_map(move |r| {
            let at = r * self.grid.nx + self.col;
            values[at..at + self.cols].iter().copied()
        })
    }

    /// Nearest column and row inside the cut.
    fn cell(&self, p: LatLon) -> Option<(usize, usize)> {
        let (c, r) = self.grid.index(p);
        let (c, r) = (c.round() - self.col as f64, r.round() - self.row as f64);
        let inside = c >= 0.0 && r >= 0.0 && c < self.cols as f64 && r < self.rows as f64;
        inside.then_some((c as usize, r as usize))
    }
}

/// What is kept of a run, also on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Head {
    /// Start of the model run, Unix seconds.
    run: i64,
    made: i64,
    bytes_read: u64,
    cut: Cut,
    /// Pressure at each level, Pa: first number plus second times the pressure at the ground.
    lines: Vec<(f64, f64)>,
}

struct Forecast {
    head: Head,
    /// Hour by hour, place by place, `KEPT` numbers each.
    data: Vec<u16>,
}

const MAGIC: &[u8; 8] = b"PLDUCT1\n";

impl Forecast {
    fn hours(&self) -> usize {
        self.data.len() / (self.head.cut.cells() * KEPT)
    }

    fn time(&self, hour: usize) -> i64 {
        self.head.run + hour as i64 * 3_600
    }

    fn levels(&self, hour: usize, cell: usize) -> [Level; LEVELS] {
        let at = (hour * self.head.cut.cells() + cell) * KEPT;
        let kept = &self.data[at..at + KEPT];
        let ground = f64::from(kept[0]) * 2.0;
        let mut levels = std::array::from_fn(|k| Level {
            z_m: 0.0,
            temp_c: f64::from(kept[1 + k]) / 100.0 - 273.15,
            q: f64::from(kept[1 + LEVELS + k]) / 1e6,
            pressure_hpa: (self.head.lines[k].0 + self.head.lines[k].1 * ground) / 100.0,
        });
        stack(&mut levels, ground / 100.0);
        levels
    }

    fn air(&self, hour: usize, cell: usize) -> Option<Air> {
        Air::new(&self.levels(hour, cell))
    }

    /// Written beside the old file and then moved, so a crash leaves one whole.
    fn save(&self, path: &Path) -> anyhow::Result<()> {
        let head = serde_json::to_vec(&self.head)?;
        let mut out = Vec::with_capacity(self.data.len() * 2 + head.len() + 12);
        out.extend(MAGIC);
        out.extend((head.len() as u32).to_le_bytes());
        out.extend(head);
        out.extend(self.data.iter().flat_map(|v| v.to_le_bytes()));
        let fresh = path.with_extension("new");
        std::fs::write(&fresh, out).and_then(|()| std::fs::rename(&fresh, path)).context("saving the forecast")
    }

    fn open(path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read(path)?;
        let rest = raw.strip_prefix(MAGIC).context("from another version")?;
        let (len, rest) = rest.split_first_chunk::<4>().context("cut off")?;
        let (head, data) = rest.split_at_checked(u32::from_le_bytes(*len) as usize).context("cut off")?;
        let head: Head = serde_json::from_slice(head)?;
        let data: Vec<u16> = data.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
        ensure!(
            head.lines.len() == LEVELS && data.len() == head.cut.cells() * KEPT * (LAST_HOUR as usize + 1),
            "the size does not fit"
        );
        Ok(Forecast { head, data })
    }
}

/// A forecast with everything visitors ask for worked out.
struct Ready {
    forecast: Forecast,
    /// Score of every place and hour, with `DUCT` set where a duct traps 915 MHz.
    marks: Vec<u8>,
    images: Vec<Bytes>,
}

impl Ready {
    fn new(forecast: Forecast) -> anyhow::Result<Self> {
        let cells = forecast.head.cut.cells();
        let mark = |i: usize| {
            let air = forecast.air(i / cells, i % cells);
            air.map_or(0, |a| a.score() | if a.trapped() { DUCT } else { 0 })
        };
        let marks: Vec<u8> = (0..forecast.hours() * cells).into_par_iter().map(mark).collect();
        let picture = Picture::new(&forecast.head.cut);
        let images = marks.par_chunks(cells).map(|m| picture.draw(m)).collect::<anyhow::Result<_>>()?;
        Ok(Ready { forecast, marks, images })
    }

    fn current(&self) -> bool {
        self.forecast.time(self.forecast.hours() - 1) > nodes::now()
    }

    /// Share of the places around one where the model has a duct.
    fn ducts_nearby(&self, hour: usize, col: usize, row: usize) -> f64 {
        let cut = &self.forecast.head.cut;
        let marks = &self.marks[hour * cut.cells()..];
        let around = |at: usize, len: usize| at.saturating_sub(NEARBY)..(at + NEARBY + 1).min(len);
        let (mut ducts, mut all) = (0, 0);
        for r in around(row, cut.rows) {
            for c in around(col, cut.cols) {
                all += 1;
                ducts += usize::from(marks[r * cut.cols + c] & DUCT != 0);
            }
        }
        ducts as f64 / f64::from(all)
    }

    fn index(&self) -> Value {
        let f = &self.forecast;
        json!({
            "run": nodes::iso(f.head.run),
            "generatedAt": nodes::iso(f.head.made),
            "hours": (0..f.hours()).map(|h| nodes::iso(f.time(h))).collect::<Vec<_>>(),
            "images": format!("/api/ducting/{}", f.head.run),
            "bounds": f.head.cut.bounds,
            "cellKm": f.head.cut.grid.step_m() / 1_000.0,
        })
    }

    fn point(&self, p: LatLon, with_levels: bool) -> Option<Value> {
        let f = &self.forecast;
        let (col, row) = f.head.cut.cell(p)?;
        let cell = row * f.head.cut.cols + col;
        let round = |v: f64, digits: i32| (v * 10f64.powi(digits)).round() / 10f64.powi(digits);
        let hours: Vec<Value> = (0..f.hours())
            .filter_map(|h| {
                let a = f.air(h, cell)?;
                let mut v = json!({
                    "time": nodes::iso(f.time(h)),
                    "score": a.score(),
                    "extraPercent": round(a.extra() * 100.0, 0),
                    "gradient1km": round(a.low, 1),
                    "steepest": { "gradient": round(a.steepest, 1), "baseM": round(a.base_m, 0), "topM": round(a.top_m, 0) },
                    "inversionC": round(a.inversion_c, 1),
                    "ductTopM": a.duct_top_m.map(|t| round(t, 0)),
                    "ductTraps915": a.trapped(),
                    "ductsNearbyPercent": round(self.ducts_nearby(h, col, row) * 100.0, 0),
                });
                if with_levels {
                    v["levels"] = f.levels(h, cell).iter().map(|l| json!({
                        "m": round(l.z_m, 0),
                        "tempC": round(l.temp_c, 2),
                        "humidityPercent": round(l.humidity_pct(), 1),
                        "n": round(l.n_units(), 2),
                    })).collect();
                }
                Some(v)
            })
            .collect();
        Some(json!({
            "model": MODEL,
            "attribution": ATTRIBUTION,
            "run": nodes::iso(f.head.run),
            "generatedAt": nodes::iso(f.head.made),
            "gradientUnit": "N-units per km",
            "hours": hours,
        }))
    }
}

/// Which cell each pixel of the map shows. Rows are evenly spaced in Web Mercator.
struct Picture {
    width: u32,
    height: u32,
    cells: Vec<Option<usize>>,
}

impl Picture {
    fn new(cut: &Cut) -> Self {
        let [west, south, east, north] = cut.bounds;
        let mercator = |lat: f64| lat.to_radians().tan().asinh();
        let (bottom, top) = (mercator(south), mercator(north));
        let width = (cut.cols as f64 * PIXELS_PER_CELL).max(1.0) as u32;
        let height = (f64::from(width) * (top - bottom) / (east - west).to_radians()).ceil().max(1.0) as u32;
        let cell = |i: u32| {
            let (x, y) = (f64::from(i % width) + 0.5, f64::from(i / width) + 0.5);
            let lat = (top - (top - bottom) * y / f64::from(height)).sinh().atan().to_degrees();
            let (c, r) = cut.cell(LatLon::new(lat, west + (east - west) * x / f64::from(width)))?;
            Some(r * cut.cols + c)
        };
        Picture { width, height, cells: (0..width * height).map(cell).collect() }
    }

    fn draw(&self, marks: &[u8]) -> anyhow::Result<Bytes> {
        // Color 0 is clear, then the scale in its order.
        let pixel = |c: &Option<usize>| match c.map_or(0, |c| marks[c]) {
            m if m & DUCT != 0 => SCALE.len() as u8,
            score => SCALE.iter().filter(|s| score >= s.0).count() as u8,
        };
        let pixels: Vec<u8> = self.cells.iter().map(pixel).collect();
        let mut out = Vec::new();
        let mut png = png::Encoder::new(&mut out, self.width, self.height);
        png.set_color(png::ColorType::Indexed);
        png.set_depth(png::BitDepth::Eight);
        png.set_palette([0; 3].into_iter().chain(SCALE.iter().flat_map(|s| s.1)).collect::<Vec<u8>>());
        png.set_trns([0].into_iter().chain([255; SCALE.len()]).collect::<Vec<u8>>());
        png.write_header()?.write_image_data(&pixels)?;
        Ok(out.into())
    }
}

/// A run whose hours are still being read. It survives a failed download.
struct Building {
    forecast: Forecast,
}

pub struct Ducting {
    http: reqwest::Client,
    source: String,
    pace: Duration,
    file: PathBuf,
    ready: RwLock<Option<Arc<Ready>>>,
    building: Mutex<Option<Building>>,
    error: RwLock<Option<String>>,
    changed: tokio::sync::Notify,
}

fn url(source: &str, run: i64, hour: u32) -> anyhow::Result<String> {
    let at = OffsetDateTime::from_unix_timestamp(run)?;
    let day = at.format(format_description!("[year][month][day]"))?;
    Ok(format!("{source}/hrrr.{day}/conus/hrrr.t{:02}z.wrfnatf{hour:02}.grib2", at.hour()))
}

/// The pressure lines of all levels, by least squares over all places read.
fn pressure_line(ground: &[f32], level: &[f32]) -> anyhow::Result<(f64, f64)> {
    let n = ground.len().min(level.len()) as f64;
    let (mut x, mut y, mut xx, mut xy) = (0.0, 0.0, 0.0, 0.0);
    for (g, l) in ground.iter().zip(level) {
        let (g, l) = (f64::from(*g), f64::from(*l));
        (x, y, xx, xy) = (x + g, y + l, xx + g * g, xy + g * l);
    }
    let slope = (n * xy - x * y) / (n * xx - x * x);
    ensure!(slope > 0.0 && slope <= 1.01, "the pressure levels make no sense");
    Ok(((y - slope * x) / n, slope))
}

/// Reads fields of one forecast hour.
#[derive(Clone)]
struct Reader {
    http: reqwest::Client,
    url: String,
    index: Arc<str>,
    run: i64,
    hour: u32,
}

impl Reader {
    /// `None` when the file is not published yet.
    async fn open(d: &Ducting, run: i64, hour: u32) -> anyhow::Result<Option<Self>> {
        let url = url(&d.source, run, hour)?;
        let reply = d.http.get(format!("{url}.idx")).send().await?;
        if reply.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let index = read_capped(reply.error_for_status()?, MAX_INDEX_BYTES).await?;
        let index = String::from_utf8_lossy(&index).into();
        Ok(Some(Reader { http: d.http.clone(), url, index, run, hour }))
    }

    async fn bytes(&self, range: Range<u64>) -> anyhow::Result<Vec<u8>> {
        let asked = format!("bytes={}-{}", range.start, range.end - 1);
        let reply = self.http.get(&self.url).header(header::RANGE, asked).send().await?.error_for_status()?;
        // Anything else would be the whole file.
        ensure!(reply.status() == StatusCode::PARTIAL_CONTENT, "the server ignored the range");
        let wanted = (range.end - range.start) as usize;
        let got = read_capped(reply, wanted).await?;
        ensure!(got.len() == wanted, "the download was cut off");
        Ok(got.to_vec())
    }

    /// One field, at least its first `points` values, and how many bytes that took.
    /// How much of the message that is depends on the weather, so it starts with
    /// a guess and asks for more as needed.
    async fn field(self, field: Field, points: Option<usize>) -> anyhow::Result<(Message, u64)> {
        let whole = locate(&self.index, field)?;
        let size = whole.end - whole.start;
        let mut raw: Vec<u8> = Vec::new();
        let mut want = if points.is_some() { size * 7 / 10 } else { size };
        loop {
            let from = whole.start + raw.len() as u64;
            raw.extend(self.bytes(from..whole.start + want).await?);
            let (message, back) = tokio::task::spawn_blocking(move || (grib::read(&raw), raw)).await?;
            raw = back;
            let complete = want == size;
            match message {
                Ok(m) if complete || points.is_some_and(|p| m.values.len() >= p) => {
                    let at = OffsetDateTime::from_unix_timestamp(self.run)?;
                    let run = (at.year(), u8::from(at.month()), at.day(), at.hour());
                    ensure!(field.matches(&m) && m.run == run && m.hour == self.hour, "{field:?} is another field");
                    ensure!(m.values.len() >= points.unwrap_or(m.grid.nx * m.grid.ny), "{field:?} is too short");
                    return Ok((m, raw.len() as u64));
                }
                Err(e) if complete => return Err(e.context(format!("{field:?}"))),
                _ => want = (want + size / 12 + 1).min(size),
            }
        }
    }

    /// Several fields at once, in the order asked for.
    async fn fields(&self, fields: Vec<Field>, points: Option<usize>) -> anyhow::Result<(Vec<Message>, u64)> {
        let gate = Arc::new(tokio::sync::Semaphore::new(PARALLEL));
        let mut tasks = JoinSet::new();
        let count = fields.len();
        for (i, field) in fields.into_iter().enumerate() {
            let (reader, gate) = (self.clone(), gate.clone());
            tasks.spawn(async move {
                let _permit = gate.acquire().await?;
                reader.field(field, points).await.map(|r| (i, r))
            });
        }
        let mut out: Vec<Option<Message>> = (0..count).map(|_| None).collect();
        let mut bytes = 0;
        while let Some(done) = tasks.join_next().await {
            let (i, (message, size)) = done??;
            out[i] = Some(message);
            bytes += size;
        }
        Ok((out.into_iter().flatten().collect(), bytes))
    }
}

fn per_level(f: impl Fn(u32) -> Field) -> impl Iterator<Item = Field> {
    (1..=LEVELS as u32).map(f)
}

impl Building {
    /// Read what the whole run shares from its first hour.
    async fn start(reader: &Reader, region: BBox) -> anyhow::Result<Self> {
        let fields = [Field::GroundPressure].into_iter().chain(per_level(Field::Pressure)).collect();
        // The grid is only known after reading a field, and the lines are best
        // with high and low ground, so these are read whole.
        let (messages, bytes_read) = reader.fields(fields, None).await?;
        let (ground, levels) = messages.split_first().context("no fields")?;
        let cut = Cut::new(ground.grid.clone(), region)?;
        let lines = levels.iter().map(|l| pressure_line(&ground.values, &l.values)).collect::<anyhow::Result<_>>()?;
        let head = Head { run: reader.run, made: 0, bytes_read, cut, lines };
        Ok(Building { forecast: Forecast { head, data: Vec::new() } })
    }

    async fn add(&mut self, reader: &Reader) -> anyhow::Result<()> {
        let cut = self.forecast.head.cut.clone();
        let fields = [Field::GroundPressure]
            .into_iter()
            .chain(per_level(Field::Temperature))
            .chain(per_level(Field::Humidity))
            .collect();
        let (messages, bytes) = reader.fields(fields, Some(cut.points())).await?;
        ensure!(messages.iter().all(|m| m.grid == cut.grid), "the grid changed within a run");
        let mut hour = vec![0u16; cut.cells() * KEPT];
        for (k, m) in messages.iter().enumerate() {
            let scale = match k {
                0 => 0.5,
                k if k <= LEVELS => 100.0,
                _ => 1e6,
            };
            for (cell, v) in cut.take(&m.values).enumerate() {
                hour[cell * KEPT + k] = (v * scale).round() as u16;
            }
        }
        ensure!(
            hour.as_chunks::<KEPT>()
                .0
                .iter()
                .all(|c| c[0] > 25_000 && c[1..=LEVELS].iter().all(|t| (18_000..35_000).contains(t))),
            "the temperatures or pressures make no sense"
        );
        self.forecast.data.extend(hour);
        self.forecast.head.bytes_read += bytes;
        Ok(())
    }
}

/// Whether the map would be the same for two boxes.
fn same(a: [f64; 4], b: BBox) -> bool {
    a == [b.min_lon, b.min_lat, b.max_lon, b.max_lat]
}

fn region(s: &Settings) -> BBox {
    s.region.outer()
}

impl Ducting {
    /// `test_origin` is set by tests only: a plain address on this machine.
    pub fn new(test_origin: Option<&str>, file: PathBuf) -> anyhow::Result<Self> {
        Ok(Ducting {
            http: nodes::client(test_origin.is_none(), REQUEST_TIMEOUT)?,
            source: test_origin.unwrap_or(SOURCE).to_string(),
            pace: if test_origin.is_some() { Duration::ZERO } else { PACE },
            file,
            ready: RwLock::default(),
            building: Mutex::default(),
            error: RwLock::default(),
            changed: tokio::sync::Notify::new(),
        })
    }

    pub fn settings_changed(&self) {
        self.changed.notify_one();
    }

    fn ready(&self) -> Option<Arc<Ready>> {
        self.ready.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn publish(&self, ready: Ready) {
        *self.ready.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(ready));
    }

    fn set_error(&self, error: Option<String>) {
        *self.error.write().unwrap_or_else(|e| e.into_inner()) = error;
    }

    fn error(&self) -> Option<String> {
        self.error.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Use the forecast of before a restart.
pub async fn restore(state: &Arc<AppState>) -> anyhow::Result<()> {
    let s = state.clone();
    tokio::task::spawn_blocking(move || {
        if s.ducting.file.exists() {
            s.ducting.publish(Ready::new(Forecast::open(&s.ducting.file)?)?);
        }
        Ok(())
    })
    .await?
}

async fn update(state: &Arc<AppState>, now: i64) -> anyhow::Result<()> {
    let d = &state.ducting;
    let region = region(&state.store.get());
    let have = d.ready().filter(|r| same(r.forecast.head.cut.bounds, region)).map_or(0, |r| r.forecast.head.run);
    let latest = (now - RUN_DELAY).div_euclid(RUN_EVERY) * RUN_EVERY;
    for run in [latest, latest - RUN_EVERY] {
        if run <= have {
            return Ok(());
        }
        // The last hour is published last.
        if Reader::open(d, run, LAST_HOUR).await?.is_some() {
            return build(state, run, region).await;
        }
    }
    bail!("the last two runs of the weather model are not published yet")
}

async fn build(state: &Arc<AppState>, run: i64, region: BBox) -> anyhow::Result<()> {
    let d = &state.ducting;
    let open = |hour| async move { Reader::open(d, run, hour).await?.context("an hour of the run is missing") };
    let earlier = crate::lock(&d.building).take();
    let usable = |b: &Building| b.forecast.head.run == run && same(b.forecast.head.cut.bounds, region);
    let mut b = match earlier.filter(usable) {
        Some(b) => b,
        None => Building::start(&open(0).await?, region).await?,
    };
    while b.forecast.hours() <= LAST_HOUR as usize {
        let pause = tokio::time::sleep(d.pace);
        let hour = b.forecast.hours() as u32;
        let added = match open(hour).await {
            Ok(reader) => b.add(&reader).await,
            Err(e) => Err(e),
        };
        if let Err(e) = added {
            *crate::lock(&d.building) = Some(b);
            return Err(e.context(format!("hour {hour}")));
        }
        if !state.store.get().ducting_enabled {
            return Ok(());
        }
        pause.await;
    }
    b.forecast.head.made = nodes::now();
    let s = state.clone();
    tokio::task::spawn_blocking(move || {
        b.forecast.save(&s.ducting.file)?;
        tracing::info!(megabytes = b.forecast.head.bytes_read / 1_000_000, "ducting forecast updated");
        s.ducting.publish(Ready::new(b.forecast)?);
        Ok(())
    })
    .await?
}

/// Look for a newer run. A failure leaves the earlier forecast alone.
pub async fn refresh(state: &Arc<AppState>, now: i64) {
    let outcome = update(state, now).await;
    if let Err(e) = &outcome {
        tracing::warn!("ducting forecast: {e:#}");
    }
    state.ducting.set_error(outcome.err().map(|e| format!("{e:#}")));
}

pub async fn refresh_forever(state: Arc<AppState>) {
    if let Err(e) = restore(&state).await {
        tracing::warn!("earlier ducting forecast: {e:#}");
    }
    loop {
        if state.store.get().ducting_enabled {
            refresh(&state, nodes::now()).await;
        }
        tokio::select! {
            () = tokio::time::sleep(CHECK_EVERY) => {}
            () = state.ducting.changed.notified() => {}
        }
    }
}

/// What the admin page shows, with the cause of a failure spelled out.
pub fn admin_view(state: &AppState) -> Value {
    let ready = state.ducting.ready();
    let head = ready.as_ref().map(|r| &r.forecast.head);
    json!({
        "run": head.and_then(|h| nodes::iso(h.run)),
        "generatedAt": head.and_then(|h| nodes::iso(h.made)),
        "megabytes": head.map(|h| h.bytes_read / 1_000_000),
        "error": state.ducting.error(),
    })
}

fn usable(state: &AppState) -> ApiResult<Arc<Ready>> {
    let off = || ApiError::new(StatusCode::NOT_FOUND, "The ducting forecast is switched off on this site");
    let none =
        || ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "There is no current ducting forecast. Try again later");
    if !state.store.get().ducting_enabled {
        return Err(off());
    }
    state.ducting.ready().filter(|r| r.current()).ok_or_else(none)
}

/// The hours there are, and how to draw them.
pub async fn index(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Response> {
    let mut v = usable(&state)?.index();
    v["model"] = json!(MODEL);
    v["attribution"] = json!(ATTRIBUTION);
    let hex = |c: [u8; 3]| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
    v["legend"] = SCALE.iter().map(|(_, color, label)| json!({ "color": hex(*color), "label": label })).collect();
    Ok(Body::new(&v).map_err(crate::admin::internal)?.reply(&headers))
}

/// `/ducting/<run>/<hour>.png`, with the run in the address so that an image never changes.
pub async fn image(
    State(state): State<Arc<AppState>>,
    UrlPath((run, name)): UrlPath<(i64, String)>,
) -> ApiResult<Response> {
    let ready = usable(&state)?;
    let hour = name.strip_suffix(".png").and_then(|h| h.parse::<usize>().ok());
    let image = hour.filter(|_| run == ready.forecast.head.run).and_then(|h| ready.images.get(h));
    let image = image.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "There is a newer forecast"))?;
    Ok(([(header::CONTENT_TYPE, "image/png")], image.clone()).into_response())
}

#[derive(Deserialize)]
pub struct Point {
    lat: f64,
    lon: f64,
    #[serde(default)]
    levels: bool,
}

fn answer(state: &AppState, p: &Point) -> ApiResult<Json<Value>> {
    validate::coordinates(p.lat, p.lon).map_err(ApiError::bad)?;
    let found = usable(state)?.point(LatLon::new(p.lat, p.lon), p.levels);
    found.map(Json).ok_or_else(|| ApiError::bad("That place is outside the forecast"))
}

/// For the page: the place stays out of addresses, which servers log.
pub async fn point(State(state): State<Arc<AppState>>, ApiJson(p): ApiJson<Point>) -> ApiResult<Json<Value>> {
    answer(&state, &p)
}

/// For other servers.
pub async fn point_query(
    State(state): State<Arc<AppState>>,
    p: Result<Query<Point>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    answer(&state, &p.map_err(|e| ApiError::bad(e.body_text()))?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "1:0:d=2027010200:PRES:1 hybrid level:12 hour fcst:\n\
        2:500:d=2027010200:TMP:1 hybrid level:12 hour fcst:\n\
        3:900:d=2027010200:TMP:11 hybrid level:12 hour fcst:\n\
        4:950:d=2027010200:PRES:surface:12 hour fcst:";

    #[test]
    fn fields_are_found_in_the_index() {
        assert_eq!(locate(INDEX, Field::Temperature(1)).unwrap(), 500..900);
        assert_eq!(locate(INDEX, Field::Pressure(1)).unwrap(), 0..500);
        for missing in [Field::GroundPressure, Field::Temperature(2), Field::Humidity(1)] {
            assert!(locate(INDEX, missing).is_err(), "{missing:?}");
        }
        assert!(locate("1:90:d:TMP:1 hybrid level:\n2:10:d:X:y:", Field::Temperature(1)).is_err());
    }

    #[test]
    fn files_are_named_by_run_and_hour() {
        // 2027-01-02 06:00 UTC
        assert_eq!(url("x", 1_798_869_600, 7).unwrap(), "x/hrrr.20270102/conus/hrrr.t06z.wrfnatf07.grib2");
    }

    #[test]
    fn pressure_lines() {
        let ground = [100_000f32, 90_000.0, 80_000.0];
        let (a, b) = pressure_line(&ground, &ground.map(|g| 300.0 + 0.96 * g)).unwrap();
        assert!((a - 300.0).abs() < 1.0 && (b - 0.96).abs() < 1e-5);
        assert!(pressure_line(&[1.0; 3], &[2.0; 3]).is_err());
    }
}
