//! Background jobs. Requests through the proxy are cut off after about 100 s,
//! so terrain downloads and coverage runs are queued and polled.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pathless_engine::Progress;
use serde::Serialize;
use serde_json::Value;

use crate::session::Session;
use crate::settings::Settings;
use crate::state::AppState;
use crate::{lock, random_token};

/// Downloads wait on the network and coverage on the CPU, so each has its own
/// queue. Planner jobs do both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Fetch,
    Coverage,
    Planner,
}

impl Kind {
    fn slots(self, s: &Settings) -> usize {
        match self {
            Kind::Fetch => s.max_running_fetches,
            Kind::Coverage => s.max_running_coverages,
            Kind::Planner => s.max_running_planners,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Queued,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone)]
struct Status {
    state: State,
    progress: Option<Progress>,
    result: Option<Arc<Value>>,
    error: Option<String>,
}

pub struct Job {
    pub id: String,
    kind: Kind,
    status: Mutex<Status>,
}

impl Job {
    pub fn active(&self) -> bool {
        matches!(lock(&self.status).state, State::Queued | State::Running)
    }

    pub fn set_progress(&self, p: Progress) {
        lock(&self.status).progress = Some(p);
    }
}

type Work = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;

#[derive(Default)]
struct Lane {
    waiting: VecDeque<(Arc<Job>, Work)>,
    running: usize,
}

#[derive(Default)]
pub struct Queue {
    fetch: Mutex<Lane>,
    coverage: Mutex<Lane>,
    planner: Mutex<Lane>,
    /// The active job of each logged-in user, whichever session it came from.
    by_user: Mutex<HashMap<String, Arc<Job>>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    AlreadyActive,
    QueueFull,
}

impl Queue {
    fn lane(&self, kind: Kind) -> &Mutex<Lane> {
        match kind {
            Kind::Fetch => &self.fetch,
            Kind::Coverage => &self.coverage,
            Kind::Planner => &self.planner,
        }
    }

    /// The answer to a poll, as JSON.
    pub fn view(&self, job: &Job) -> Value {
        let position = lock(self.lane(job.kind)).waiting.iter().position(|(j, _)| j.id == job.id).map(|i| i + 1);
        let s = lock(&job.status).clone();
        serde_json::json!({
            "state": s.state,
            "position": position,
            "progress": s.progress,
            "result": s.result.as_deref(),
            "error": s.error,
        })
    }
}

/// Queue work for a session, one job at a time for it and for its user.
/// `work` gets the job so it can report progress.
pub fn submit<F>(
    state: &Arc<AppState>,
    session: &Session,
    kind: Kind,
    work: impl FnOnce(Arc<Job>) -> F,
) -> Result<Arc<Job>, Refused>
where
    F: Future<Output = Result<Value, String>> + Send + 'static,
{
    let settings = state.store.get();
    let job = {
        let mut s = session.data();
        if s.busy() {
            return Err(Refused::AlreadyActive);
        }
        let user = s.login.as_ref().map(|l| l.user_id.clone());
        let mut by_user = lock(&state.jobs.by_user);
        by_user.retain(|_, j| j.active());
        if user.as_ref().is_some_and(|u| by_user.contains_key(u)) {
            return Err(Refused::AlreadyActive);
        }
        let mut lane = lock(state.jobs.lane(kind));
        if lane.running >= kind.slots(&settings) && lane.waiting.len() >= settings.max_queued_jobs {
            return Err(Refused::QueueFull);
        }
        let status = Status { state: State::Queued, progress: None, result: None, error: None };
        let job = Arc::new(Job { id: random_token(), kind, status: Mutex::new(status) });
        lane.waiting.push_back((job.clone(), Box::pin(work(job.clone()))));
        s.job = Some(job.clone());
        if let Some(u) = user {
            by_user.insert(u, job.clone());
        }
        job
    };
    pump(state, kind);
    Ok(job)
}

/// Start waiting jobs while there are free slots.
fn pump(state: &Arc<AppState>, kind: Kind) {
    loop {
        let slots = kind.slots(&state.store.get());
        let (job, work) = {
            let mut lane = lock(state.jobs.lane(kind));
            if lane.running >= slots {
                return;
            }
            let Some(next) = lane.waiting.pop_front() else { return };
            lane.running += 1;
            lock(&next.0.status).state = State::Running;
            next
        };
        let state = state.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            // A task of its own, so a panic in the work still frees the slot.
            let outcome = tokio::spawn(work).await.unwrap_or_else(|e| {
                tracing::error!(?kind, "job crashed: {e}");
                Err("The job stopped unexpectedly".into())
            });
            tracing::info!(?kind, ok = outcome.is_ok(), seconds = started.elapsed().as_secs(), "job finished");
            {
                let mut s = lock(&job.status);
                match outcome {
                    Ok(v) => (s.state, s.result) = (State::Done, Some(Arc::new(v))),
                    Err(e) => (s.state, s.error) = (State::Failed, Some(e)),
                }
            }
            lock(state.jobs.lane(kind)).running -= 1;
            pump(&state, kind);
        });
    }
}
