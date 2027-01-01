//! Visitor sessions. The id is a random cookie minted here; clients never choose one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::coverage::CoverageGrid;
use pathless_engine::dataset::Dataset;

use crate::jobs::Job;
use crate::{lock, random_token};

/// Terrain of a visitor idle this long may be dropped to make room for others.
const RECLAIM_AFTER: Duration = Duration::from_secs(120);

/// Bytes held by loaded terrain and coverage grids across all sessions.
#[derive(Clone, Default)]
pub struct MemoryBudget(Arc<Mutex<u64>>);

/// Part of the budget; returned when the data it covers is dropped.
pub struct Lease {
    budget: MemoryBudget,
    bytes: u64,
}

impl MemoryBudget {
    pub fn used(&self) -> u64 {
        *lock(&self.0)
    }

    fn reserve(&self, bytes: u64, limit: u64) -> Option<Lease> {
        let mut used = lock(&self.0);
        *used = used.checked_add(bytes).filter(|total| *total <= limit)?;
        Some(Lease { budget: self.clone(), bytes })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        *lock(&self.budget.0) -= self.bytes;
    }
}

pub struct Held<T> {
    pub value: T,
    pub lease: Lease,
}

/// Who a session belongs to, from Discord.
#[derive(Clone)]
pub struct Login {
    pub user_id: String,
    pub name: String,
    /// The login ends then, however active it is.
    pub until: Instant,
    /// And after this long without a request.
    pub idle: Duration,
}

/// A login that was sent to Discord and has not come back yet.
pub struct PendingLogin {
    pub state: String,
    pub verifier: String,
    pub return_to: String,
    pub started: Instant,
}

pub struct SessionData {
    pub dataset: Option<Arc<Held<Dataset>>>,
    pub coverage: Option<Arc<Held<CoverageGrid>>>,
    /// Built-in catalog plus this visitor's imports; `None` until one is imported.
    pub antennas: Option<Arc<AntennaLibrary>>,
    /// The latest job; an older one is forgotten when the next is submitted.
    pub job: Option<Arc<Job>>,
    pub login: Option<Login>,
    pub pending_login: Option<PendingLogin>,
    last_active: Instant,
}

impl SessionData {
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.active())
    }

    fn drop_stale_login(&mut self) {
        let idle = self.last_active.elapsed();
        if self.login.as_ref().is_some_and(|l| idle >= l.idle || Instant::now() >= l.until) {
            self.login = None;
        }
    }

    fn empty(&self) -> bool {
        self.dataset.is_none() && self.coverage.is_none() && self.antennas.is_none() && !self.busy()
    }
}

pub struct Session(Mutex<SessionData>);

impl Session {
    fn new() -> Self {
        Session(Mutex::new(SessionData {
            dataset: None,
            coverage: None,
            antennas: None,
            job: None,
            login: None,
            pending_login: None,
            last_active: Instant::now(),
        }))
    }

    pub fn data(&self) -> std::sync::MutexGuard<'_, SessionData> {
        lock(&self.0)
    }
}

fn make_room(map: &mut HashMap<String, Arc<Session>>, max: usize) -> Option<()> {
    while map.len() >= max.max(1) {
        let victim = map
            .iter()
            .filter_map(|(token, s)| {
                let d = s.data();
                let idle = d.last_active.elapsed();
                let unused = d.empty() && d.login.is_none();
                (unused || (!d.busy() && idle >= RECLAIM_AFTER))
                    .then(|| ((d.login.is_some(), !unused, std::cmp::Reverse(idle)), token.clone()))
            })
            .min()?
            .1;
        map.remove(&victim);
    }
    Some(())
}

#[derive(Default)]
pub struct Sessions(Mutex<HashMap<String, Arc<Session>>>);

impl Sessions {
    pub fn len(&self) -> usize {
        lock(&self.0).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The session for a cookie value, marked as active.
    pub fn get(&self, token: &str) -> Option<Arc<Session>> {
        let s = lock(&self.0).get(token).cloned()?;
        let mut d = s.data();
        d.drop_stale_login();
        d.last_active = Instant::now();
        drop(d);
        Some(s)
    }

    /// Give a session a new cookie value; the old one stops working at once.
    pub fn rotate(&self, token: &str) -> Option<(String, Arc<Session>)> {
        let mut map = lock(&self.0);
        let s = map.remove(token)?;
        let token = random_token();
        map.insert(token.clone(), s.clone());
        Some((token, s))
    }

    /// End every login of one user.
    pub fn end_logins(&self, user_id: &str) {
        for s in lock(&self.0).values() {
            let mut d = s.data();
            if d.login.as_ref().is_some_and(|l| l.user_id == user_id) {
                d.login = None;
            }
        }
    }

    /// Mint a session. At the cap the oldest session with nothing in it makes
    /// way, then the oldest idle one, logged-in ones last; `None` if every
    /// session is in use.
    pub fn create(&self, max: usize) -> Option<(String, Arc<Session>)> {
        let mut map = lock(&self.0);
        make_room(&mut map, max)?;
        let token = random_token();
        let s = Arc::new(Session::new());
        map.insert(token.clone(), s.clone());
        Some((token, s))
    }

    /// Bring back a session from before a restart, under the same cookie value.
    /// A page sends several calls at once, so another one may have done it.
    pub fn restore(&self, token: &str, login: Login, max: usize) -> Option<Arc<Session>> {
        let mut map = lock(&self.0);
        if let Some(s) = map.get(token) {
            return Some(s.clone());
        }
        make_room(&mut map, max)?;
        let s = Arc::new(Session::new());
        s.data().login = Some(login);
        map.insert(token.to_string(), s.clone());
        Some(s)
    }

    /// Cookie values of logged-in sessions used within `recent`, and how long ago.
    pub fn logins_used(&self, recent: Duration) -> Vec<(String, Duration)> {
        let map = lock(&self.0);
        let used = map.iter().filter_map(|(token, s)| {
            let d = s.data();
            let idle = d.last_active.elapsed();
            (d.login.is_some() && idle < recent).then(|| (token.clone(), idle))
        });
        used.collect()
    }

    /// Forget idle sessions. A logged-in one only loses its data, so coming
    /// back after lunch does not mean logging in again.
    pub fn expire(&self, idle: Duration) {
        lock(&self.0).retain(|_, s| {
            let mut d = s.data();
            d.drop_stale_login();
            if d.busy() || d.last_active.elapsed() < idle {
                return true;
            }
            (d.dataset, d.coverage, d.antennas, d.job) = (None, None, None, None);
            d.login.is_some()
        });
    }

    /// Reserve memory for `owner`, dropping its own coverage (and terrain, when
    /// that is being replaced) first and then data of visitors who went idle.
    pub fn reserve(
        &self,
        budget: &MemoryBudget,
        owner: &Arc<Session>,
        replaces_dataset: bool,
        bytes: u64,
        limit: u64,
    ) -> Result<Lease, String> {
        if bytes > limit {
            return Err(
                "This needs more memory than the server allows. Use a smaller area or a coarser resolution".into()
            );
        }
        if let Some(l) = budget.reserve(bytes, limit) {
            return Ok(l);
        }
        {
            let mut d = owner.data();
            d.coverage = None;
            if replaces_dataset {
                d.dataset = None;
            }
        }
        loop {
            if let Some(l) = budget.reserve(bytes, limit) {
                return Ok(l);
            }
            let victim = lock(&self.0)
                .values()
                .filter(|s| !Arc::ptr_eq(s, owner))
                .filter_map(|s| {
                    let d = s.data();
                    let idle = d.last_active.elapsed();
                    let holds = d.dataset.is_some() || d.coverage.is_some();
                    (holds && !d.busy() && idle >= RECLAIM_AFTER).then(|| (idle, s.clone()))
                })
                .max_by_key(|(idle, _)| *idle);
            let Some((_, s)) = victim else {
                return Err("The server is full right now. Try again in a few minutes, or use a smaller area".into());
            };
            let mut d = s.data();
            d.dataset = None;
            d.coverage = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_evicts_empty_sessions_and_keeps_used_ones() {
        let all = Sessions::default();
        let (used, s) = all.create(2).unwrap();
        s.data().antennas = Some(Arc::new(AntennaLibrary::load(None).unwrap()));
        let (empty, _) = all.create(2).unwrap();
        let (third, t) = all.create(2).unwrap();
        assert!(all.get(&used).is_some() && all.get(&third).is_some() && all.get(&empty).is_none());
        let lib = s.data().antennas.clone();
        t.data().antennas = lib;
        assert!(all.create(2).is_none());
        all.expire(Duration::ZERO);
        assert!(all.is_empty());
    }

    #[test]
    fn logins_end_on_time_and_outlive_idle_data() {
        let all = Sessions::default();
        let (token, s) = all.create(2).unwrap();
        let login = |until: Duration, idle: Duration| {
            let until = Instant::now() + until;
            Some(Login { user_id: "1".into(), name: "Ann".into(), until, idle })
        };
        let hour = Duration::from_secs(3600);
        s.data().login = login(hour, hour);
        s.data().antennas = Some(Arc::new(AntennaLibrary::load(None).unwrap()));
        all.expire(Duration::ZERO);
        assert!(all.get(&token).unwrap().data().login.is_some() && s.data().antennas.is_none());
        for (until, idle) in [(Duration::ZERO, hour), (hour, Duration::ZERO)] {
            s.data().login = login(until, idle);
            assert!(all.get(&token).unwrap().data().login.is_none());
        }
        s.data().login = login(hour, hour);
        let (new, _) = all.rotate(&token).unwrap();
        assert!(all.get(&token).is_none() && all.get(&new).unwrap().data().login.is_some());
        all.end_logins("2");
        assert!(s.data().login.is_some());
        all.end_logins("1");
        assert!(s.data().login.is_none());
    }

    #[test]
    fn leases_return_their_bytes() {
        let all = Sessions::default();
        let budget = MemoryBudget::default();
        let (_, s) = all.create(2).unwrap();
        let lease = all.reserve(&budget, &s, true, 60, 100).unwrap();
        assert!(all.reserve(&budget, &s, true, 60, 100).is_err());
        assert_eq!(budget.used(), 60);
        drop(lease);
        assert_eq!(budget.used(), 0);
        assert!(all.reserve(&budget, &s, true, 101, 100).is_err());
    }
}
