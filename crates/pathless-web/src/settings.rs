//! Operator settings, secrets, visitor accounts and the audit log, in SQLite.

use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{bail, Context as _};
use pathless_data::BBox;
use pathless_engine::project::DemChoice;
use rusqlite::{params, Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lock;
use crate::secrets::Keyring;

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

/// What needs a Discord login, once Discord is set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LoginRequired {
    None,
    /// Jobs, link analysis and antenna imports.
    Compute,
    All,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub region: Region,
    /// Origin visitors use, such as `https://plan.example.org`. Redirects to
    /// Discord are built from this, never from the request.
    pub public_base_url: String,
    pub discord_client_id: String,
    pub login_required: LoginRequired,
    pub login_idle_hours: u64,
    pub login_max_hours: u64,
    pub node_layers_enabled: bool,
    /// Measured tree and building heights from the State of Indiana.
    pub surface_enabled: bool,
    /// A HopWatch server's public address. Empty until the operator sets one.
    pub node_feed_url: String,
    pub node_poll_minutes: u64,
    pub node_retention_days: u64,
    /// Grid that node positions are rounded to before anyone sees them; 0 is off.
    pub node_rounding_m: f64,
    /// Show the FCC's registered antenna structures.
    pub towers_enabled: bool,
    /// Work out a ducting forecast. Reads about 1.2 GB four times a day.
    pub ducting_enabled: bool,
    pub max_area_km2: f64,
    pub max_radius_km: f64,
    pub max_planner_km: f64,
    pub min_resolution_m: f64,
    pub max_coverage_cells: u64,
    pub max_mosaic_pixels: u64,
    pub dem_resolutions: Vec<DemChoice>,
    pub max_sites: usize,
    pub max_links: usize,
    pub max_polygon_points: usize,
    pub max_legend_entries: usize,
    pub max_antennas_per_session: usize,
    pub max_plans_per_user: usize,
    pub max_plan_kb: u64,
    pub max_reports_per_user: usize,
    pub max_memory_mb: u64,
    pub max_cache_mb: u64,
    pub max_sessions: usize,
    pub session_idle_minutes: u64,
    pub max_running_fetches: usize,
    pub max_running_coverages: usize,
    pub max_running_planners: usize,
    pub max_queued_jobs: usize,
    pub fetch_timeout_minutes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            region: Region::default(),
            public_base_url: String::new(),
            discord_client_id: String::new(),
            login_required: LoginRequired::Compute,
            login_idle_hours: 7 * 24,
            login_max_hours: 30 * 24,
            node_layers_enabled: true,
            surface_enabled: true,
            node_feed_url: String::new(),
            node_poll_minutes: 5,
            node_retention_days: 30,
            node_rounding_m: 0.0,
            towers_enabled: true,
            ducting_enabled: true,
            max_area_km2: 20_000.0,
            max_radius_km: 60.0,
            // About the largest circle whose 30 m terrain fits max_mosaic_pixels.
            max_planner_km: 80.0,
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
            max_plans_per_user: 50,
            max_plan_kb: 256,
            max_reports_per_user: 500,
            max_memory_mb: 2_048,
            max_cache_mb: 20_480,
            max_sessions: 500,
            session_idle_minutes: 60,
            max_running_fetches: 2,
            max_running_coverages: 1,
            max_running_planners: 1,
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
    field("maxPlannerKm", "Longest link the planners look for (km)", 1.0, 300.0),
    field("minResolutionM", "Finest coverage grid (m)", 1.0, 1_000.0),
    // The engine silently coarsens grids above 4 million cells.
    field("maxCoverageCells", "Largest coverage grid (cells)", 10_000.0, 4_000_000.0),
    field("maxMosaicPixels", "Largest terrain mosaic (pixels, 4 bytes each)", 1_000_000.0, 400_000_000.0),
    field("maxSites", "Sites per project", 2.0, 2_000.0),
    field("maxLinks", "Links per project", 1.0, 5_000.0),
    field("maxPolygonPoints", "Study area corners", 3.0, 5_000.0),
    field("maxLegendEntries", "Legend entries", 1.0, 64.0),
    field("maxAntennasPerSession", "Imported antennas per visitor", 0.0, 100.0),
    field("maxPlansPerUser", "Saved plans per Discord user (0 stops new ones)", 0.0, 1_000.0),
    // A request body is at most 1 MiB, and the plan is only part of it.
    field("maxPlanKb", "Largest saved plan (KB)", 1.0, 900.0),
    field("maxReportsPerUser", "Signal reports per Discord user (0 switches reports off)", 0.0, 10_000.0),
    field("maxMemoryMb", "Memory for all loaded terrain and coverage (MB)", 64.0, 1_000_000.0),
    field("maxCacheMb", "Terrain tile cache on disk (MB)", 100.0, 10_000_000.0),
    field("maxSessions", "Visitor sessions", 1.0, 100_000.0),
    field("sessionIdleMinutes", "Session idle time (minutes)", 1.0, 10_080.0),
    field("loginIdleHours", "Discord login ends after this long unused (hours)", 1.0, 8_760.0),
    field("loginMaxHours", "Discord login ends after this long in any case (hours)", 1.0, 8_760.0),
    field("nodePollMinutes", "Read the node feed every (minutes)", 1.0, 1_440.0),
    field("nodeRetentionDays", "Drop nodes not heard for (days)", 1.0, 3_650.0),
    field("nodeRoundingM", "Round node positions to a grid of (m, 0 for exact)", 0.0, 50_000.0),
    field("maxRunningFetches", "Terrain downloads at once", 1.0, 16.0),
    field("maxRunningCoverages", "Coverage runs at once", 1.0, 16.0),
    field("maxRunningPlanners", "Planner runs at once", 1.0, 16.0),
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
        if !self.public_base_url.is_empty() {
            base_origin(&self.public_base_url)?;
        }
        if !self.node_feed_url.is_empty() {
            crate::nodes::feed_url(&self.node_feed_url)?;
        }
        let id = &self.discord_client_id;
        if !id.is_empty() && !(id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())) {
            return Err("Discord client ID: use the number from the Discord developer portal".into());
        }
        self.region.validate()
    }
}

/// The origin of a public base URL: https, or http on this machine for testing.
pub fn base_origin(text: &str) -> Result<String, String> {
    let bad = || "Public address: use the site's address only, such as https://plan.example.org".to_string();
    let u = url::Url::parse(text).map_err(|_| bad())?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let plain = u.username().is_empty() && u.password().is_none() && u.query().is_none() && u.fragment().is_none();
    if !(u.scheme() == "https" || (u.scheme() == "http" && local)) || !plain || u.path() != "/" {
        return Err(bad());
    }
    Ok(u.origin().ascii_serialization())
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditEntry {
    /// UTC, `YYYY-MM-DD HH:MM:SS`.
    pub at: String,
    pub action: String,
    pub detail: String,
}

/// Someone who has logged in with Discord.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    pub name: String,
    /// UTC, `YYYY-MM-DD HH:MM:SS`.
    pub first_login: String,
    pub last_login: String,
    pub blocked: bool,
    /// Saved plans: only how many and their size.
    pub plans: u64,
    pub plan_bytes: u64,
}

#[derive(Clone)]
pub enum Secret {
    Missing,
    /// Stored, but the key file has changed since.
    Unreadable,
    Set(String),
}

pub struct Store {
    conn: Mutex<Connection>,
    keyring: Keyring,
    current: RwLock<Arc<Settings>>,
    discord_secret: RwLock<Secret>,
}

const PASSWORD_KEY: &str = "password_hash";
const DISCORD_SECRET: &str = "discord_client_secret";

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("Opening {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Self::init(conn, Keyring::open(&path.with_extension("key"))?)
    }

    pub fn in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?, Keyring::ephemeral()?)
    }

    fn init(conn: Connection, keyring: Keyring) -> anyhow::Result<Self> {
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
             );
             CREATE TABLE IF NOT EXISTS secrets (key TEXT PRIMARY KEY, value BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS users (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 first_login TEXT NOT NULL DEFAULT (datetime('now')),
                 last_login TEXT NOT NULL DEFAULT (datetime('now')),
                 blocked INTEGER NOT NULL DEFAULT 0
             );",
        )?;
        conn.execute_batch(crate::nodes::SCHEMA)?;
        conn.execute_batch(crate::saved::SCHEMA)?;
        conn.execute_batch(crate::towers::SCHEMA)?;
        conn.execute_batch(crate::logins::SCHEMA)?;
        conn.execute_batch(crate::visits::SCHEMA)?;
        conn.execute_batch(crate::reports::SCHEMA)?;
        let settings = Self::load(&conn)?;
        let sealed: Option<Vec<u8>> = conn
            .query_row("SELECT value FROM secrets WHERE key = ?1", params![DISCORD_SECRET], |r| r.get(0))
            .optional()?;
        let secret = match sealed {
            None => Secret::Missing,
            Some(b) => keyring.open_sealed(DISCORD_SECRET, &b).map_or(Secret::Unreadable, Secret::Set),
        };
        Ok(Store {
            conn: Mutex::new(conn),
            keyring,
            current: RwLock::new(Arc::new(settings)),
            discord_secret: RwLock::new(secret),
        })
    }

    pub(crate) fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        lock(&self.conn)
    }

    pub fn discord_secret(&self) -> Secret {
        self.discord_secret.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Store the Discord client secret encrypted, or remove it.
    pub fn set_discord_secret(&self, secret: Option<&str>) -> anyhow::Result<()> {
        {
            let conn = lock(&self.conn);
            match secret {
                Some(s) => conn.execute(
                    "INSERT INTO secrets (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![DISCORD_SECRET, self.keyring.seal(DISCORD_SECRET, s)?],
                )?,
                None => conn.execute("DELETE FROM secrets WHERE key = ?1", params![DISCORD_SECRET])?,
            };
        }
        *self.discord_secret.write().unwrap_or_else(|e| e.into_inner()) =
            secret.map_or(Secret::Missing, |s| Secret::Set(s.to_string()));
        self.audit("discord secret", if secret.is_some() { "set" } else { "removed" })
    }

    /// Record a login. A blocked user is left as they were; `false` for them.
    pub fn record_login(&self, id: &str, name: &str) -> anyhow::Result<bool> {
        let rows = lock(&self.conn).execute(
            "INSERT INTO users (id, name) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, last_login = datetime('now') WHERE blocked = 0",
            params![id, name],
        )?;
        Ok(rows == 1)
    }

    pub fn is_blocked(&self, id: &str) -> anyhow::Result<bool> {
        let blocked = lock(&self.conn)
            .query_row("SELECT blocked FROM users WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        Ok(blocked.unwrap_or(false))
    }

    /// `false` if there is no such user.
    pub fn set_blocked(&self, id: &str, blocked: bool) -> anyhow::Result<bool> {
        let rows = lock(&self.conn).execute("UPDATE users SET blocked = ?2 WHERE id = ?1", params![id, blocked])?;
        if rows == 0 {
            return Ok(false);
        }
        if blocked {
            self.forget_logins(id)?;
        }
        self.audit(if blocked { "block" } else { "unblock" }, &format!("Discord user {id}"))?;
        Ok(true)
    }

    /// Users whose name contains `search` or whose id is `search`, latest login
    /// first, and how many there are in all.
    pub fn users(&self, search: &str, n: usize) -> anyhow::Result<(Vec<User>, u64)> {
        let conn = lock(&self.conn);
        let mut q = conn.prepare(
            "SELECT id, name, first_login, last_login, blocked,
                 (SELECT count(*) FROM plans WHERE user_id = users.id),
                 (SELECT coalesce(sum(bytes), 0) FROM plans WHERE user_id = users.id)
             FROM users WHERE ?1 = '' OR id = ?1 OR instr(lower(name), lower(?1)) > 0
             ORDER BY last_login DESC, id LIMIT ?2",
        )?;
        let rows = q.query_map(params![search, n as i64], |r| {
            Ok(User {
                id: r.get(0)?,
                name: r.get(1)?,
                first_login: r.get(2)?,
                last_login: r.get(3)?,
                blocked: r.get(4)?,
                plans: r.get::<_, i64>(5)? as u64,
                plan_bytes: r.get::<_, i64>(6)? as u64,
            })
        })?;
        let total = conn.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0))?;
        Ok((rows.collect::<Result<_, _>>()?, total as u64))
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
        store.set_discord_secret(Some("hush-hush")).unwrap();
        drop(store);

        // Encrypted on disk, readable with the key file, reported without it.
        assert!(!std::fs::read(&path).unwrap().windows(9).any(|w| w == b"hush-hush"));
        assert!(matches!(Store::open(&path).unwrap().discord_secret(), Secret::Set(s) if s == "hush-hush"));
        std::fs::remove_file(path.with_extension("key")).unwrap();
        assert!(matches!(Store::open(&path).unwrap().discord_secret(), Secret::Unreadable));
        std::fs::remove_file(path.with_extension("key")).unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn base_url_is_an_https_origin() {
        assert_eq!(base_origin("https://Plan.example.org/").unwrap(), "https://plan.example.org");
        assert_eq!(base_origin("http://127.0.0.1:8080").unwrap(), "http://127.0.0.1:8080");
        for bad in [
            "http://plan.example.org",
            "https://plan.example.org/app",
            "https://a:b@plan.example.org",
            "https://plan.example.org/?x=1",
            "plan.example.org",
            "javascript:alert(1)",
        ] {
            assert!(base_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn users_are_recorded_and_blocked() {
        let store = Store::in_memory().unwrap();
        assert!(store.record_login("1", "Ann").unwrap());
        assert!(store.record_login("1", "Anna").unwrap());
        assert!(store.set_blocked("1", true).unwrap() && !store.set_blocked("2", true).unwrap());
        assert!(store.is_blocked("1").unwrap() && !store.is_blocked("2").unwrap());
        assert!(!store.record_login("1", "Other").unwrap());
        let (users, total) = store.users("ann", 10).unwrap();
        assert_eq!((users.len(), total, users[0].name.as_str(), users[0].blocked), (1, 1, "Anna", true));
        assert!(store.users("zzz", 10).unwrap().0.is_empty());
        assert!(store.set_blocked("1", false).unwrap() && store.record_login("1", "Anna").unwrap());
    }
}
