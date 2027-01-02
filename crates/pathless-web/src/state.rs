//! Shared server state and housekeeping.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::DataManager;
use tokio::sync::{RwLock, Semaphore};

use crate::admin::{AdminAuth, Throttle};
use crate::discord::{Discord, Endpoints};
use crate::ducting::Ducting;
use crate::jobs::Queue;
use crate::nodes::Nodes;
use crate::saved;
use crate::session::{MemoryBudget, Session, Sessions};
use crate::settings::Store;
use crate::towers::Towers;

const HOUSEKEEPING: Duration = Duration::from_secs(60);

pub struct AppState {
    pub store: Store,
    data: DataManager,
    pub antennas: Arc<AntennaLibrary>,
    pub sessions: Sessions,
    pub memory: MemoryBudget,
    pub jobs: Queue,
    /// Downloads hold this shared; deleting tiles needs it exclusively, because
    /// a tile that vanishes before the mosaic is built becomes a silent hole.
    pub cache_gate: RwLock<()>,
    /// Bounds the short computations that run inside a request.
    pub short_work: Semaphore,
    pub admin: AdminAuth,
    pub discord: Discord,
    pub nodes: Nodes,
    /// Saved-plan calls, counted per Discord user.
    pub(crate) plan_calls: Mutex<Throttle<String>>,
    pub towers: Towers,
    pub ducting: Ducting,
    pub ui_dir: PathBuf,
    pub started: Instant,
}

impl AppState {
    pub fn new(store: Store, cache_dir: PathBuf, ui_dir: PathBuf) -> anyhow::Result<Arc<Self>> {
        Self::with_upstreams(store, cache_dir, ui_dir, Endpoints::default(), None)
    }

    /// For tests, with stand-ins for Discord, the node feed, the FCC and NOAA on this machine.
    /// No setting or flag leads here.
    #[doc(hidden)]
    pub fn with_upstreams(
        store: Store,
        cache_dir: PathBuf,
        ui_dir: PathBuf,
        endpoints: Endpoints,
        test_feed: Option<String>,
    ) -> anyhow::Result<Arc<Self>> {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Ok(Arc::new(AppState {
            store,
            ducting: Ducting::new(test_feed.as_deref(), cache_dir.with_file_name("ducting.dat"))?,
            data: DataManager::new(Some(cache_dir))?,
            antennas: Arc::new(AntennaLibrary::load(None)?),
            sessions: Sessions::default(),
            memory: MemoryBudget::default(),
            jobs: Queue::default(),
            cache_gate: RwLock::new(()),
            short_work: Semaphore::new(cores * 2),
            admin: AdminAuth::default(),
            discord: Discord::new(endpoints)?,
            towers: Towers::new(test_feed.as_deref())?,
            nodes: Nodes::new(test_feed)?,
            plan_calls: Mutex::new(Throttle::new(saved::CALLS_PER_USER, saved::CALLS_TOTAL)),
            ui_dir,
            started: Instant::now(),
        }))
    }

    /// The session of a cookie value. A login from before a restart comes back.
    pub fn session(&self, token: &str) -> Option<Arc<Session>> {
        if let Some(s) = self.sessions.get(token) {
            return Some(s);
        }
        if token.len() != 64 {
            return None;
        }
        let kept = || {
            self.store.kept_login(token).unwrap_or_else(|e| {
                tracing::error!("kept logins: {e}");
                None
            })
        };
        let s = self.sessions.restore(token, kept()?, self.store.get().max_sessions)?;
        // It may have been ended between reading it and restoring it.
        if kept().is_none() {
            s.data().login = None;
        }
        Some(s)
    }

    /// The data manager with the current mosaic limit; clones share the
    /// upstream connection limit.
    pub fn data(&self) -> DataManager {
        self.data.clone().with_max_mosaic_pixels(self.store.get().max_mosaic_pixels)
    }

    /// Error text for a client, without the server's own paths.
    pub fn public_error(&self, e: impl std::fmt::Display) -> String {
        format!("{e:#}").replace(&self.data.cache_dir().display().to_string(), "cache")
    }

    /// Bring the tile cache back under its limit, unless a download is running.
    pub fn trim_cache(&self) {
        let limit = self.store.get().max_cache_mb * 1_000_000;
        if self.data.cache_size_bytes() <= limit {
            return;
        }
        if let Ok(_gate) = self.cache_gate.try_write() {
            let removed = remove_oldest_tiles(self.data.cache_dir(), limit / 10 * 9);
            tracing::info!(removed, "tile cache trimmed");
        }
    }

    pub async fn housekeeping(self: Arc<Self>) {
        let mut tick = tokio::time::interval(HOUSEKEEPING);
        loop {
            tick.tick().await;
            self.sessions.expire(Duration::from_secs(self.store.get().session_idle_minutes * 60));
            let used = self.sessions.logins_used(HOUSEKEEPING * 2);
            if let Err(e) = self.store.refresh_logins(&used).and_then(|()| self.store.close_visit_days()) {
                tracing::error!("housekeeping: {e}");
            }
        }
    }
}

fn remove_oldest_tiles(dir: &Path, target: u64) -> usize {
    fn walk(dir: &Path, out: &mut Vec<(SystemTime, u64, PathBuf)>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                walk(&e.path(), out);
            } else if m.is_file() && e.path().extension().is_some_and(|x| x == "bin") {
                out.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), e.path()));
            }
        }
    }
    let mut tiles = Vec::new();
    walk(dir, &mut tiles);
    tiles.sort();
    let mut total: u64 = tiles.iter().map(|t| t.1).sum();
    let mut removed = 0;
    for (_, len, path) in tiles {
        if total <= target {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_tiles_go_first() {
        let dir = std::env::temp_dir().join(format!("pathless-web-trim-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("3dep/1s")).unwrap();
        for (i, name) in ["old", "mid", "new"].iter().enumerate() {
            let f = std::fs::File::create(dir.join("3dep/1s").join(format!("{name}.bin"))).unwrap();
            f.set_len(100).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(i as u64 * 1000)).unwrap();
        }
        assert_eq!(remove_oldest_tiles(&dir, 150), 2);
        assert!(dir.join("3dep/1s/new.bin").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
