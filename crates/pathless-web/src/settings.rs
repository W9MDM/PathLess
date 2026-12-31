//! Operator settings, the admin password hash and the audit log, in SQLite.

use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{bail, Context as _};
use pathless_data::BBox;
use pathless_engine::project::DemChoice;
use rusqlite::{params, Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lock;

/// Where the service may be used: a named box plus a margin around it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Region {
    pub enabled: bool,
    pub name: String,
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
    pub buffer_km: f64,
}

impl Default for Region {
    fn default() -> Self {
        Region {
            enabled: true,
            name: "Indiana".into(),
            west: -88.098,
            south: 37.771,
            east: -84.784,
            north: 41.761,
            buffer_km: 50.0,
        }
    }
}

impl Region {
    pub fn core(&self) -> BBox {
        BBox::new(self.west, self.south, self.east, self.north)
    }

    /// The box with its margin: the edge that is enforced.
    pub fn outer(&self) -> BBox {
        self.core().expand_m(self.buffer_km * 1000.0)
    }

    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.name.chars().count() > 100 {
            return Err("Region name: use 1 to 100 characters".into());
        }
        if !self.core().is_valid() {
            return Err("Region: west must be less than east and south less than north, in degrees".into());
        }
        if !(0.0..=1_000.0).contains(&self.buffer_km) {
            return Err("Region margin: must be from 0 to 1000 km".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub region: Region,
    pub max_area_km2: f64,
    pub max_radius_km: f64,
    pub min_resolution_m: f64,
    pub max_coverage_cells: u64,
    pub max_mosaic_pixels: u64,
    pub dem_resolutions: Vec<DemChoice>,
    pub max_sites: usize,
    pub max_links: usize,
    pub max_polygon_points: usize,
    pub max_legend_entries: usize,
    pub max_antennas_per_session: usize,
    pub max_memory_mb: u64,
    pub max_cache_mb: u64,
    pub max_sessions: usize,
    pub session_idle_minutes: u64,
    pub max_running_fetches: usize,
    pub max_running_coverages: usize,
    pub max_queued_jobs: usize,
    pub fetch_timeout_minutes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            region: Region::default(),
            max_area_km2: 20_000.0,
            max_radius_km: 60.0,
            min_resolution_m: 10.0,
            max_coverage_cells: 3_000_000,
            max_mosaic_pixels: 40_000_000,
            dem_resolutions: vec![
                DemChoice::ArcSec1,
                DemChoice::ArcSecThird,
                DemChoice::ArcSecNinth,
                DemChoice::Meter1,
            ],
            max_sites: 100,
            max_links: 200,
            max_polygon_points: 500,
            max_legend_entries: 16,
            max_antennas_per_session: 10,
            max_memory_mb: 2_048,
            max_cache_mb: 20_480,
            max_sessions: 500,
            session_idle_minutes: 60,
            max_running_fetches: 2,
            max_running_coverages: 1,
            max_queued_jobs: 20,
            fetch_timeout_minutes: 20,
        }
    }
}

/// Label and allowed range of one numeric setting, for validation and the admin page.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub min: f64,
    pub max: f64,
}

const fn field(key: &'static str, label: &'static str, min: f64, max: f64) -> Field {
    Field { key, label, min, max }
}

pub const FIELDS: &[Field] = &[
    field("maxAreaKm2", "Largest study area (km2, bounding box)", 1.0, 200_000.0),
    field("maxRadiusKm", "Largest coverage radius (km)", 1.0, 300.0),
    field("minResolutionM", "Finest coverage grid (m)", 1.0, 1_000.0),
    // The engine silently coarsens grids above 4 million cells.
    field("maxCoverageCells", "Largest coverage grid (cells)", 10_000.0, 4_000_000.0),
    field("maxMosaicPixels", "Largest terrain mosaic (pixels, 4 bytes each)", 1_000_000.0, 400_000_000.0),
    field("maxSites", "Sites per project", 2.0, 2_000.0),
    field("maxLinks", "Links per project", 1.0, 5_000.0),
    field("maxPolygonPoints", "Study area corners", 3.0, 5_000.0),
    field("maxLegendEntries", "Legend entries", 1.0, 64.0),
    field("maxAntennasPerSession", "Imported antennas per visitor", 0.0, 100.0),
    field("maxMemoryMb", "Memory for all loaded terrain and coverage (MB)", 64.0, 1_000_000.0),
    field("maxCacheMb", "Terrain tile cache on disk (MB)", 100.0, 10_000_000.0),
    field("maxSessions", "Visitor sessions", 1.0, 100_000.0),
    field("sessionIdleMinutes", "Session idle time (minutes)", 1.0, 10_080.0),
    field("maxRunningFetches", "Terrain downloads at once", 1.0, 16.0),
    field("maxRunningCoverages", "Coverage runs at once", 1.0, 16.0),
    field("maxQueuedJobs", "Jobs waiting in each queue", 1.0, 1_000.0),
    field("fetchTimeoutMinutes", "Terrain download time limit (minutes)", 1.0, 240.0),
];

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        let v = serde_json::to_value(self).map_err(|e| e.to_string())?;
        for f in FIELDS {
            let x = v[f.key].as_f64().ok_or_else(|| format!("{}: not a number", f.label))?;
            if !(f.min..=f.max).contains(&x) {
                return Err(format!("{}: must be from {} to {}", f.label, f.min, f.max));
            }
        }
        if self.dem_resolutions.is_empty() {
            return Err("Choose at least one terrain resolution".into());
        }
        self.region.validate()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditEntry {
    /// UTC, `YYYY-MM-DD HH:MM:SS`.
    pub at: String,
    pub action: String,
    pub detail: String,
}

pub struct Store {
    conn: Mutex<Connection>,
    current: RwLock<Arc<Settings>>,
}

const PASSWORD_KEY: &str = "password_hash";

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("Opening {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Self::init(conn)
    }

    pub fn in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        // The password subcommand writes while the server has the file open.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS admin (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS audit (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 at TEXT NOT NULL DEFAULT (datetime('now')),
                 action TEXT NOT NULL,
                 detail TEXT NOT NULL
             );",
        )?;
        let settings = Self::load(&conn)?;
        Ok(Store { conn: Mutex::new(conn), current: RwLock::new(Arc::new(settings)) })
    }

    /// Stored values over the defaults. A stored set that no longer validates
    /// stops startup: running without the operator's limits would be worse.
    fn load(conn: &Connection) -> anyhow::Result<Settings> {
        let mut merged = serde_json::to_value(Settings::default())?;
        let mut q = conn.prepare("SELECT key, value FROM settings")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (key, value) = row?;
            if merged.get(&key).is_some() {
                merged[&key] = serde_json::from_str(&value).with_context(|| format!("Stored setting {key}"))?;
            }
        }
        let s: Settings = serde_json::from_value(merged).context("Stored settings")?;
        if let Err(e) = s.validate() {
            bail!("Stored settings: {e}");
        }
        Ok(s)
    }

    pub fn get(&self) -> Arc<Settings> {
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Validate, save and apply. Changed values go in the audit log.
    pub fn save(&self, new: Settings) -> anyhow::Result<()> {
        new.validate().map_err(anyhow::Error::msg)?;
        let (before, after) = (serde_json::to_value(&*self.get())?, serde_json::to_value(&new)?);
        let Value::Object(after) = after else { bail!("Settings are not an object") };
        let mut conn = lock(&self.conn);
        let tx = conn.transaction()?;
        for (key, value) in &after {
            if &before[key] != value {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, value.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO audit (action, detail) VALUES ('setting', ?1)",
                    params![format!("{key}: {} to {value}", before[key])],
                )?;
            }
        }
        tx.commit()?;
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(new);
        Ok(())
    }

    pub fn password_hash(&self) -> anyhow::Result<Option<String>> {
        Ok(lock(&self.conn)
            .query_row("SELECT value FROM admin WHERE key = ?1", params![PASSWORD_KEY], |r| r.get(0))
            .optional()?)
    }

    pub fn set_password_hash(&self, hash: &str) -> anyhow::Result<()> {
        lock(&self.conn).execute(
            "INSERT INTO admin (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![PASSWORD_KEY, hash],
        )?;
        self.audit("password", "set")
    }

    pub fn audit(&self, action: &str, detail: &str) -> anyhow::Result<()> {
        lock(&self.conn).execute("INSERT INTO audit (action, detail) VALUES (?1, ?2)", params![action, detail])?;
        Ok(())
    }

    pub fn recent_audit(&self, n: usize) -> anyhow::Result<Vec<AuditEntry>> {
        let conn = lock(&self.conn);
        let mut q = conn.prepare("SELECT at, action, detail FROM audit ORDER BY id DESC LIMIT ?1")?;
        let rows =
            q.query_map(params![n as i64], |r| Ok(AuditEntry { at: r.get(0)?, action: r.get(1)?, detail: r.get(2)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn healthy(&self) -> bool {
        lock(&self.conn).query_row("SELECT 1", [], |r| r.get::<_, i64>(0)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_numeric_setting_has_a_field_and_defaults_validate() {
        let s = Settings::default();
        s.validate().unwrap();
        let Value::Object(m) = serde_json::to_value(&s).unwrap() else { panic!() };
        for (k, v) in m {
            assert_eq!(v.is_number(), FIELDS.iter().any(|f| f.key == k), "{k}");
        }
    }

    #[test]
    fn settings_persist_and_bad_ones_are_refused() {
        let path = std::env::temp_dir().join(format!("pathless-web-settings-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let store = Store::open(&path).unwrap();
        store.save(Settings { max_radius_km: 12.0, ..Settings::default() }).unwrap();
        assert!(store.save(Settings { max_radius_km: 0.0, ..Settings::default() }).is_err());
        assert!(store.save(Settings { max_radius_km: f64::NAN, ..Settings::default() }).is_err());
        let backwards = Region { west: -80.0, ..Region::default() };
        assert!(store.save(Settings { region: backwards, ..Settings::default() }).is_err());
        assert_eq!(store.get().max_radius_km, 12.0);
        assert_eq!(store.recent_audit(10).unwrap().len(), 1);
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(*store.get(), Settings { max_radius_km: 12.0, ..Settings::default() });
        assert_eq!(store.password_hash().unwrap(), None);
        drop(store);
        std::fs::remove_file(&path).unwrap();
    }
}
