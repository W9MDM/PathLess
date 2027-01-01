//! Plans that logged-in visitors keep on the server. Every query names the
//! owner, so another user's plan answers exactly like one that does not exist.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use pathless_engine::project::Project;
use rusqlite::{params, OptionalExtension as _, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::routes::{short, ApiError, ApiJson, ApiResult};
use crate::settings::{Settings, Store};
use crate::state::AppState;
use crate::{discord, lock, random_token, validate};

/// `secure_delete` overwrites deleted plans in the file instead of leaving
/// them in its free pages.
pub const SCHEMA: &str = "PRAGMA secure_delete = ON;
    CREATE TABLE IF NOT EXISTS plans (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        name TEXT NOT NULL,
        project TEXT NOT NULL,
        bytes INTEGER NOT NULL,
        revision INTEGER NOT NULL DEFAULT 1,
        updated TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
    );
    CREATE INDEX IF NOT EXISTS plans_by_user ON plans (user_id);";

/// Saved-plan calls in 15 minutes.
pub const CALLS_PER_USER: u32 = 300;
pub const CALLS_TOTAL: u32 = 30_000;

/// Everything about a plan except its contents.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlanInfo {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    /// Goes up with every change, so a tab can tell that its copy is old.
    pub revision: i64,
    /// UTC, RFC 3339.
    pub updated: String,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Totals {
    pub plans: u64,
    pub bytes: u64,
    pub users: u64,
}

#[derive(Debug)]
pub enum Refusal {
    /// No such plan, or not this user's.
    Unknown,
    /// Changed since the caller last saw it; this is how it is now.
    Changed(PlanInfo),
    Full,
    Failed(rusqlite::Error),
}

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        Refusal::Failed(e)
    }
}

const INFO: &str = "id, name, bytes, revision, updated";
const TOUCH: &str = "revision = revision + 1, updated = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";

fn info(r: &Row) -> rusqlite::Result<PlanInfo> {
    Ok(PlanInfo {
        id: r.get(0)?,
        name: r.get(1)?,
        bytes: r.get::<_, i64>(2)? as u64,
        revision: r.get(3)?,
        updated: r.get(4)?,
    })
}

/// The caller's plan, if it is still at `revision`.
fn at_revision(conn: &rusqlite::Connection, user: &str, id: &str, revision: i64) -> Result<PlanInfo, Refusal> {
    let found = conn
        .query_row(&format!("SELECT {INFO} FROM plans WHERE id = ?1 AND user_id = ?2"), params![id, user], info)
        .optional()?
        .ok_or(Refusal::Unknown)?;
    if found.revision == revision {
        Ok(found)
    } else {
        Err(Refusal::Changed(found))
    }
}

impl Store {
    /// Latest change first.
    pub fn plans(&self, user: &str) -> rusqlite::Result<Vec<PlanInfo>> {
        let conn = self.conn();
        let mut q =
            conn.prepare(&format!("SELECT {INFO} FROM plans WHERE user_id = ?1 ORDER BY updated DESC, name, id"))?;
        let rows = q.query_map(params![user], info)?;
        rows.collect()
    }

    pub fn plan(&self, user: &str, id: &str) -> Result<(PlanInfo, String), Refusal> {
        self.conn()
            .query_row(
                &format!("SELECT {INFO}, project FROM plans WHERE id = ?1 AND user_id = ?2"),
                params![id, user],
                |r| Ok((info(r)?, r.get(5)?)),
            )
            .optional()?
            .ok_or(Refusal::Unknown)
    }

    pub fn add_plan(&self, user: &str, name: &str, project: &str, max: usize) -> Result<PlanInfo, Refusal> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let have: i64 = tx.query_row("SELECT count(*) FROM plans WHERE user_id = ?1", params![user], |r| r.get(0))?;
        if have as usize >= max {
            return Err(Refusal::Full);
        }
        let added = tx.query_row(
            &format!(
                "INSERT INTO plans (id, user_id, name, project, bytes) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING {INFO}"
            ),
            params![random_token(), user, name, project, project.len() as i64],
            info,
        )?;
        tx.commit()?;
        Ok(added)
    }

    pub fn update_plan(
        &self,
        user: &str,
        id: &str,
        revision: i64,
        name: &str,
        project: &str,
    ) -> Result<PlanInfo, Refusal> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        at_revision(&tx, user, id, revision)?;
        let now = tx.query_row(
            &format!(
                "UPDATE plans SET name = ?3, project = ?4, bytes = ?5, {TOUCH}
                 WHERE id = ?1 AND user_id = ?2 RETURNING {INFO}"
            ),
            params![id, user, name, project, project.len() as i64],
            info,
        )?;
        tx.commit()?;
        Ok(now)
    }

    /// Changes the name in the stored project too, so that they always agree.
    pub fn rename_plan(&self, user: &str, id: &str, revision: i64, name: &str) -> Result<PlanInfo, Refusal> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        at_revision(&tx, user, id, revision)?;
        let now = tx.query_row(
            &format!(
                "UPDATE plans SET name = ?3, project = json_set(project, '$.name', ?3),
                     bytes = length(CAST(json_set(project, '$.name', ?3) AS BLOB)), {TOUCH}
                 WHERE id = ?1 AND user_id = ?2 RETURNING {INFO}"
            ),
            params![id, user, name],
            info,
        )?;
        tx.commit()?;
        Ok(now)
    }

    pub fn delete_plan(&self, user: &str, id: &str, revision: i64) -> Result<(), Refusal> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        at_revision(&tx, user, id, revision)?;
        tx.execute("DELETE FROM plans WHERE id = ?1 AND user_id = ?2", params![id, user])?;
        Ok(tx.commit()?)
    }

    /// How many there were.
    pub fn delete_plans(&self, user: &str) -> rusqlite::Result<usize> {
        self.conn().execute("DELETE FROM plans WHERE user_id = ?1", params![user])
    }

    pub fn plan_totals(&self) -> rusqlite::Result<Totals> {
        self.conn().query_row("SELECT count(*), coalesce(sum(bytes), 0), count(DISTINCT user_id) FROM plans", [], |r| {
            let n = |i| r.get::<_, i64>(i).map(|v| v as u64);
            Ok(Totals { plans: n(0)?, bytes: n(1)?, users: n(2)? })
        })
    }
}

fn failed(e: impl std::fmt::Display) -> ApiError {
    tracing::error!("saved plans: {e:#}");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "The server could not do that. Try again later")
}

impl From<Refusal> for ApiError {
    fn from(r: Refusal) -> ApiError {
        match r {
            Refusal::Unknown => ApiError::new(StatusCode::NOT_FOUND, "Unknown plan. It may have been deleted"),
            Refusal::Changed(now) => {
                ApiError::new(StatusCode::CONFLICT, "This plan was changed in another tab or browser")
                    .with("conflict", json!(now))
            }
            Refusal::Full => ApiError::new(
                StatusCode::CONFLICT,
                "You have as many saved plans as this site allows. Delete one first, or save to a file",
            ),
            Refusal::Failed(e) => failed(e),
        }
    }
}

/// The Discord user making the call. These calls need a login whatever the
/// site's login policy is, because a plan has to belong to someone.
fn owner(state: &AppState, headers: &HeaderMap) -> ApiResult<String> {
    user_for(state, headers, "Saved plans")
}

/// The Discord user making a call about something that belongs to them.
pub(crate) fn user_for(state: &AppState, headers: &HeaderMap, what: &str) -> ApiResult<String> {
    if !discord::configured(&state.store) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{what} need Discord login, which this site does not have"),
        ));
    }
    let user = discord::login_id(state, headers).ok_or_else(ApiError::login_required)?;
    // Blocking ends logins; this holds even if one slipped past.
    if state.store.is_blocked(&user).map_err(failed)? {
        return Err(ApiError::login_required());
    }
    if !lock(&state.plan_calls).admit(user.clone()) {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "Too many requests. Try again in 15 minutes"));
    }
    Ok(user)
}

fn clean_name(name: &str) -> ApiResult<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > validate::MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(ApiError::bad(format!("Give the plan a name of 1 to {} characters", validate::MAX_NAME_CHARS)));
    }
    Ok(name)
}

/// The name and the JSON to store. The page keeps fields in a project that the
/// engine does not know, so what was sent is kept, not the engine's reading of it.
fn checked(mut project: Value, s: &Settings) -> ApiResult<(String, String)> {
    if !project.is_object() {
        return Err(ApiError::bad("Invalid project"));
    }
    let read = Project::deserialize(&project).map_err(|e| ApiError::bad(format!("Invalid project: {e}")))?;
    validate::project(&read, s).map_err(ApiError::bad)?;
    let name = clean_name(&read.name)?.to_string();
    project["name"] = json!(name);
    let text = project.to_string();
    if text.len() as u64 > s.max_plan_kb * 1024 {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("This plan is larger than the {} KB this site keeps. Save it to a file instead", s.max_plan_kb),
        ));
    }
    Ok((name, text))
}

type Shared = State<Arc<AppState>>;

/// Taking JSON on every call, also without arguments, keeps other sites' forms out.
#[derive(Deserialize)]
pub struct Nothing {}

#[derive(Deserialize)]
pub struct SaveArgs {
    /// With `revision`, the plan to replace; without both, a new plan.
    id: Option<String>,
    revision: Option<i64>,
    project: Value,
}

#[derive(Deserialize)]
pub struct IdArgs {
    id: String,
}

#[derive(Deserialize)]
pub struct RenameArgs {
    id: String,
    revision: i64,
    name: String,
}

#[derive(Deserialize)]
pub struct DeleteArgs {
    id: String,
    revision: i64,
}

pub async fn list(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(Nothing {}): ApiJson<Nothing>,
) -> ApiResult<Json<Value>> {
    let user = owner(&state, &headers)?;
    let plans = state.store.plans(&user).map_err(failed)?;
    Ok(Json(json!({ "plans": plans })))
}

pub async fn save(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<SaveArgs>,
) -> ApiResult<Json<PlanInfo>> {
    let user = owner(&state, &headers)?;
    let work = state.clone();
    let saved = short(&state, move || -> ApiResult<PlanInfo> {
        let s = work.store.get();
        let (name, text) = checked(a.project, &s)?;
        Ok(match (a.id, a.revision) {
            (None, None) => work.store.add_plan(&user, &name, &text, s.max_plans_per_user)?,
            (Some(id), Some(revision)) => work.store.update_plan(&user, &id, revision, &name, &text)?,
            _ => return Err(ApiError::bad("Send both id and revision, or neither")),
        })
    });
    saved.await?.map(Json)
}

pub async fn open(State(state): Shared, headers: HeaderMap, ApiJson(a): ApiJson<IdArgs>) -> ApiResult<Json<Value>> {
    let user = owner(&state, &headers)?;
    let (info, text) = state.store.plan(&user, &a.id)?;
    let mut body = json!(info);
    body["project"] = serde_json::from_str(&text).map_err(failed)?;
    Ok(Json(body))
}

pub async fn rename(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<RenameArgs>,
) -> ApiResult<Json<PlanInfo>> {
    let user = owner(&state, &headers)?;
    Ok(Json(state.store.rename_plan(&user, &a.id, a.revision, clean_name(&a.name)?)?))
}

pub async fn delete(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(a): ApiJson<DeleteArgs>,
) -> ApiResult<Json<Value>> {
    let user = owner(&state, &headers)?;
    state.store.delete_plan(&user, &a.id, a.revision)?;
    Ok(Json(json!({})))
}

pub async fn delete_all(
    State(state): Shared,
    headers: HeaderMap,
    ApiJson(Nothing {}): ApiJson<Nothing>,
) -> ApiResult<Json<Value>> {
    let user = owner(&state, &headers)?;
    let deleted = state.store.delete_plans(&user).map_err(failed)?;
    Ok(Json(json!({ "deleted": deleted })))
}
