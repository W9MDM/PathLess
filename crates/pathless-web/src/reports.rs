//! Signal reports: someone stood at a place and says whether they and a known
//! node heard each other. The prediction for the same path is worked out at once,
//! with and without the measured heights, and kept beside what really happened.
//!
//! A report shows where someone was, so only its author and the admin see it.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use pathless_data::{geodesy, LatLon};
use pathless_engine::planner::{self, RadioSettings, ReachRequest, TargetNode};
use pathless_engine::project::{DemChoice, Project};
use rusqlite::{params, OptionalExtension as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::admin::{internal, require_admin};
use crate::jobs::Kind;
use crate::nodes::{self, Node};
use crate::plan::{self, Defaults};
use crate::routes::{library, short, ApiError, ApiJson, ApiResult};
use crate::saved::user_for;
use crate::settings::{Settings, Store};
use crate::state::AppState;
use crate::{accuracy, discord, validate};

/// `report` is what was said, with the node as it was known then. `prediction`
/// is what PathLess said at that moment; a later version may say something else.
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS reports (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        user_id TEXT NOT NULL,
        at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
        report TEXT NOT NULL,
        prediction TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS reports_by_user ON reports (user_id);";

/// The planner's usual noise, see `TYPICAL_NOISE_RISE_DB` in app/ui/js/lora.js.
const NOISE_RISE_DB: f64 = 5.0;
/// The default of the web app, see `newProject` in app/ui/js/model.js.
const SITUATION_PCT: f64 = 90.0;
const NODE_HEIGHT_M: f64 = 5.0;
const NODE_GAIN_DBI: f64 = 2.0;
const NODE_POWER_DBM: f64 = 22.0;
const MAX_NOTE_CHARS: usize = 300;
const DAY_S: i64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Outcome {
    /// Heard each other with nobody in between.
    Direct,
    /// Got through, but perhaps by way of other nodes.
    Maybe,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Place {
    Outside,
    Vehicle,
    Inside,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Said {
    lat: f64,
    lon: f64,
    network: String,
    node_id: String,
    outcome: Outcome,
    /// What the person's device showed for this node.
    #[serde(default)]
    snr_db: Option<f64>,
    place: Place,
    antenna_height_m: f64,
    #[serde(default)]
    device_id: Option<String>,
    tx_power_dbm: f64,
    antenna_gain_dbi: f64,
    preset_id: String,
    /// Known only to people who know the node.
    #[serde(default)]
    node_height_m: Option<f64>,
    #[serde(default)]
    note: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    id: i64,
    at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    report: Value,
    prediction: Value,
}

impl Said {
    fn check(&self, s: &Settings) -> Result<(), String> {
        validate::coordinates(self.lat, self.lon)?;
        validate::range("Antenna height (m)", self.antenna_height_m, 0.5, 500.0)?;
        validate::range("Transmit power (dBm)", self.tx_power_dbm, -20.0, 50.0)?;
        validate::range("Antenna gain (dBi)", self.antenna_gain_dbi, -20.0, 40.0)?;
        validate::range("SNR (dB)", self.snr_db.unwrap_or(0.0), -30.0, 30.0)?;
        validate::range("Node antenna height (m)", self.node_height_m.unwrap_or(1.0), 0.5, 500.0)?;
        if self.snr_db.is_some() && self.outcome != Outcome::Direct {
            return Err("An SNR only says something about a direct signal. Leave it out".into());
        }
        if self.device_id.as_ref().is_some_and(|id| !plan::known_device(id)) {
            return Err("That device is not in the catalog".into());
        }
        if self.note.chars().count() > MAX_NOTE_CHARS || self.note.chars().any(|c| c.is_control() && c != '\n') {
            return Err(format!("The note can have up to {MAX_NOTE_CHARS} characters"));
        }
        if s.region.enabled && !s.region.outer().contains(self.at()) {
            return Err(format!("This place is outside {}, which is all this server covers", s.region.name));
        }
        Ok(())
    }

    fn at(&self) -> LatLon {
        LatLon::new(self.lat, self.lon)
    }

    /// The standard project with the person's place as its only site. Everyone
    /// gets the same settings, so that reports can be compared.
    fn project(&self, s: &Settings) -> anyhow::Result<Project> {
        let finest = DemChoice::ArcSecThird;
        let dem = if s.dem_resolutions.contains(&finest) { finest } else { DemChoice::ArcSec1 };
        let mut p = accuracy::standard_project(dem, SITUATION_PCT)?;
        p.data.use_surface = true;
        p.sites = vec![serde_json::from_value(json!({
            "id": "me", "name": "me", "lat": self.lat, "lon": self.lon, "antennaHeightM": self.antenna_height_m,
            "antennaId": null, "azimuthDeg": 0, "downtiltDeg": 0, "txPowerDbm": self.tx_power_dbm, "lineLossDb": 0,
            // A site has no field for plain gain, and a loss counts both ways.
            "otherLossDb": -self.antenna_gain_dbi,
            // Far below what the modem can decode, so only the SNR counts.
            "rxSensitivityDbm": -200
        }))?];
        Ok(p)
    }
}

/// Whether this site takes reports now.
pub fn offered(state: &AppState) -> bool {
    let s = state.store.get();
    s.max_reports_per_user > 0 && nodes::enabled(&s) && discord::configured(&state.store)
}

impl Store {
    fn add_report(&self, user: &str, report: &Value, prediction: &Value, max: usize) -> anyhow::Result<(i64, String)> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let have: i64 = tx.query_row("SELECT count(*) FROM reports WHERE user_id = ?1", params![user], |r| r.get(0))?;
        if have as usize >= max {
            anyhow::bail!("{FULL}");
        }
        let added = tx.query_row(
            "INSERT INTO reports (user_id, report, prediction) VALUES (?1, ?2, ?3) RETURNING id, at",
            params![user, report.to_string(), prediction.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        tx.commit()?;
        Ok(added)
    }

    fn report_count(&self, user: &str) -> rusqlite::Result<i64> {
        self.conn().query_row("SELECT count(*) FROM reports WHERE user_id = ?1", params![user], |r| r.get(0))
    }

    /// Newest first. Without `user`, everyone's, with the authors' names.
    fn reports(&self, user: Option<&str>) -> anyhow::Result<Vec<Report>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT reports.id, at, report, prediction, coalesce(name, user_id)
             FROM reports LEFT JOIN users ON users.id = user_id
             WHERE ?1 IS NULL OR user_id = ?1 ORDER BY reports.id DESC",
        )?;
        let rows = q.query_map(params![user], |r| {
            let text = |i| r.get::<_, String>(i);
            Ok((r.get(0)?, text(1)?, text(2)?, text(3)?, text(4)?))
        })?;
        rows.map(|row| {
            let (id, at, report, prediction, name) = row?;
            let (report, prediction) = (serde_json::from_str(&report)?, serde_json::from_str(&prediction)?);
            Ok(Report { id, at, user: user.is_none().then_some(name), report, prediction })
        })
        .collect()
    }

    /// Without `user`, whoever wrote it. Says whose it was.
    fn delete_report(&self, user: Option<&str>, id: i64) -> rusqlite::Result<Option<String>> {
        self.conn()
            .query_row(
                "DELETE FROM reports WHERE id = ?1 AND (?2 IS NULL OR user_id = ?2) RETURNING user_id",
                params![id, user],
                |r| r.get(0),
            )
            .optional()
    }

    fn delete_reports(&self, user: &str) -> rusqlite::Result<usize> {
        self.conn().execute("DELETE FROM reports WHERE user_id = ?1", params![user])
    }
}

const FULL: &str = "You have sent as many reports as this site keeps for one person. Delete some first";

/// The prediction for one path with the heights the project asks for.
fn predict(
    project: &Project,
    request: &ReachRequest,
    ds: &pathless_engine::dataset::Dataset,
    lib: &pathless_engine::antennas::AntennaLibrary,
) -> anyhow::Result<Value> {
    let r = planner::reach(project, request, ds, lib, |_| {})?;
    let Some(n) = r.nodes.first() else {
        let why = r.skipped.first().map(|s| serde_json::to_value(s.reason)).transpose()?;
        return Ok(json!({ "failed": why }));
    };
    let mut v = serde_json::to_value(&n.pair)?;
    // Forward is from the person to the node.
    let keep = |d: &Value| json!({ "rxLevelDbm": d["rxLevelDbm"], "snrDb": d["snrDb"], "snrCapped": d["snrCapped"], "marginDb": d["marginDb"] });
    let (to, from) = (keep(&v["forward"]), keep(&v["reverse"]));
    Ok(json!({
        "marginDb": v["marginDb"].take(), "class": v["class"].take(), "lineOfSight": v["lineOfSight"].take(),
        "pathLossDb": v["pathLossDb"].take(), "toNode": to, "fromNode": from,
    }))
}

#[derive(Deserialize)]
pub struct Submit {
    report: Said,
}

pub async fn submit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(Submit { report: said }): ApiJson<Submit>,
) -> ApiResult<Response> {
    let user = user_for(&state, &headers, "Signal reports")?;
    if !offered(&state) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "This site does not take signal reports"));
    }
    let s = state.store.get();
    said.check(&s).map_err(ApiError::bad)?;
    if state.store.report_count(&user).map_err(internal)? as usize >= s.max_reports_per_user {
        return Err(ApiError::new(StatusCode::CONFLICT, FULL));
    }
    let (preset, ecosystem, mut radio) =
        plan::preset(&said.preset_id).ok_or_else(|| ApiError::bad("Choose a modem preset"))?;
    if ecosystem != said.network {
        return Err(ApiError::bad("That modem preset is for another network than the node"));
    }
    radio.noise_rise_db = NOISE_RISE_DB;
    let node = find_node(&state, &said).await?;
    let km = geodesy::geodesic_distance_m(said.at(), LatLon::new(node.lat, node.lon)) / 1000.0;
    if km > s.max_planner_km {
        return Err(ApiError::bad(format!(
            "That node is {km:.0} km away. This server checks up to {:.0} km",
            s.max_planner_km
        )));
    }

    let (report, target) = describe(&said, node, &preset, &radio, km)?;
    let project = said.project(&s).map_err(internal)?;
    let points = [said.at(), LatLon::new(target.lat, target.lon)];
    let terrain = plan::terrain(project, &points, &s).map_err(ApiError::bad)?;
    let request = ReachRequest {
        site_id: "me".into(),
        radio,
        max_distance_km: s.max_planner_km,
        site_noise_rise_db: None,
        targets: vec![target],
    };
    let antennas = library(&state, &headers);
    let app = state.clone();
    plan::submit(&state, &headers, Kind::Planner, terrain, Vec::new(), move |project, ds, _, _| {
        let measured = ds.surface.is_some().then(|| predict(project, &request, ds, &antennas)).transpose()?;
        let mut plain = project.clone();
        plain.data.use_surface = false;
        let prediction = json!({
            "version": env!("CARGO_PKG_VERSION"),
            "noiseRiseDb": NOISE_RISE_DB,
            "demResolution": project.data.dem_resolution,
            "measured": measured,
            "typical": predict(&plain, &request, ds, &antennas)?,
        });
        let max = app.store.get().max_reports_per_user;
        let (id, at) = app.store.add_report(&user, &report, &prediction, max)?;
        Ok(Report { id, at, user: None, report, prediction })
    })
}

async fn find_node(state: &Arc<AppState>, said: &Said) -> ApiResult<Node> {
    let Some(network) = nodes::networks().find(|n| *n == said.network) else {
        return Err(ApiError::bad("Unknown network"));
    };
    let (app, id) = (state.clone(), said.node_id.clone());
    let found = short(state, move || {
        anyhow::Ok(nodes::list(&app, network, nodes::since_days(None))?.into_iter().find(|n| n.id == id))
    });
    found.await?.map_err(internal)?.ok_or_else(|| ApiError::bad("That node is not on the map any more"))
}

/// What is stored, and the node for the planner.
fn describe(said: &Said, node: Node, preset: &str, radio: &RadioSettings, km: f64) -> ApiResult<(Value, TargetNode)> {
    let mut report = serde_json::to_value(said).map_err(internal)?;
    report["note"] = json!(said.note.trim());
    report["preset"] = json!(preset);
    report["radio"] = json!({ "frequencyMhz": radio.frequency_mhz, "sf": radio.sf, "bwKhz": radio.bw_khz });
    report["distanceKm"] = json!(km);
    let defaults = Defaults {
        antenna_height_m: said.node_height_m.unwrap_or(NODE_HEIGHT_M),
        antenna_gain_dbi: NODE_GAIN_DBI,
        tx_power_dbm: NODE_POWER_DBM,
    };
    report["node"] = serde_json::to_value(&node).map_err(internal)?;
    report["node"]["silentHours"] = json!((nodes::now() - node.last_heard) as f64 / 3600.0);
    let (target, _) = plan::known_target(node, defaults);
    for (key, value) in [
        ("antennaHeightM", target.antenna_height_m),
        ("antennaGainDbi", target.antenna_gain_dbi),
        ("txPowerDbm", target.tx_power_dbm),
    ] {
        report["node"][key] = json!(value);
    }
    Ok((report, target))
}

#[derive(Deserialize)]
pub struct Nothing {}

#[derive(Deserialize)]
pub struct IdArgs {
    id: i64,
}

fn unknown() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "Unknown report. It may have been deleted")
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(Nothing {}): ApiJson<Nothing>,
) -> ApiResult<Json<Value>> {
    let user = user_for(&state, &headers, "Signal reports")?;
    Ok(Json(json!({ "reports": state.store.reports(Some(&user)).map_err(internal)? })))
}

pub async fn delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(a): ApiJson<IdArgs>,
) -> ApiResult<Json<Value>> {
    let user = user_for(&state, &headers, "Signal reports")?;
    state.store.delete_report(Some(&user), a.id).map_err(internal)?.ok_or_else(unknown)?;
    Ok(Json(json!({})))
}

pub async fn delete_all(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(Nothing {}): ApiJson<Nothing>,
) -> ApiResult<Json<Value>> {
    let user = user_for(&state, &headers, "Signal reports")?;
    Ok(Json(json!({ "deleted": state.store.delete_reports(&user).map_err(internal)? })))
}

/// How often one way of predicting agreed with the reports.
#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Score {
    right: u32,
    /// Predicted no link, but there was one.
    too_low: u32,
    /// Predicted a link, but there was none.
    too_high: u32,
    /// Reports with an SNR to compare, and how far the prediction was from it on
    /// average, above being positive.
    snr_reports: u32,
    snr_error_db: Option<f64>,
}

/// Whether a report says something about the model: the prediction knows nothing
/// of walls and cars, a node that is off hears nobody, and a relay hides the path.
fn counts(report: &Value) -> bool {
    let node = &report["node"];
    report["place"] == "outside"
        && report["outcome"] != "maybe"
        && node["positionApproximate"] == false
        && node["silentHours"].as_f64().is_some_and(|h| h * 3600.0 <= DAY_S as f64)
}

fn score(all: &[Report], model: &str) -> Score {
    let mut s = Score::default();
    let mut errors = Vec::new();
    for r in all.iter().filter(|r| counts(&r.report)) {
        let p = &r.prediction[model];
        let Some(class) = p["class"].as_str() else { continue };
        match (r.report["outcome"] == "direct", class != "noLink") {
            (true, false) => s.too_low += 1,
            (false, true) => s.too_high += 1,
            _ => s.right += 1,
        }
        // A radio's reading stops rising above about 12 dB, so a capped one says nothing.
        let from = &p["fromNode"];
        if let (Some(said), Some(predicted), Some(false)) =
            (r.report["snrDb"].as_f64(), from["snrDb"].as_f64(), from["snrCapped"].as_bool())
        {
            errors.push(predicted - said);
        }
    }
    s.snr_reports = errors.len() as u32;
    s.snr_error_db = (!errors.is_empty()).then(|| errors.iter().sum::<f64>() / errors.len() as f64);
    s
}

/// Most reports listed on the admin page; the scores cover all of them.
const MAX_LISTED: usize = 300;

pub async fn admin_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_admin(&state, &headers)?;
    let app = state.clone();
    let view = short(&state, move || {
        let mut all = app.store.reports(None)?;
        let scores = json!({ "measured": score(&all, "measured"), "typical": score(&all, "typical") });
        let (total, counted) = (all.len(), all.iter().filter(|r| counts(&r.report)).count());
        all.truncate(MAX_LISTED);
        anyhow::Ok(json!({ "reports": all, "total": total, "counted": counted, "scores": scores }))
    });
    Ok(Json(view.await?.map_err(internal)?))
}

pub async fn admin_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(a): ApiJson<IdArgs>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &headers)?;
    let user = state.store.delete_report(None, a.id).map_err(internal)?.ok_or_else(unknown)?;
    state.store.audit("report deleted", &format!("{} of Discord user {user}", a.id)).map_err(internal)?;
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_count_only_reports_that_test_the_model() {
        let report = |outcome: &str, class: &str, change: fn(&mut Value)| {
            let mut report = json!({"outcome": outcome, "place": "outside", "snrDb": null,
                "node": {"positionApproximate": false, "silentHours": 1.0}});
            change(&mut report);
            let prediction = json!({"measured": {"class": class, "fromNode": {"snrDb": -4.0, "snrCapped": false}},
                "typical": {"failed": "tooClose"}});
            Report { id: 1, at: String::new(), user: None, report, prediction }
        };
        let all = [
            report("direct", "clear", |r| r["snrDb"] = json!(-9.0)),
            report("direct", "noLink", |r| r["snrDb"] = json!(-3.0)),
            report("none", "marginal", |_| {}),
            report("none", "noLink", |_| {}),
            report("maybe", "noLink", |_| {}),
            report("none", "clear", |r| r["place"] = json!("inside")),
            report("none", "clear", |r| r["node"]["silentHours"] = json!(30.0)),
            report("none", "clear", |r| r["node"]["positionApproximate"] = json!(true)),
        ];
        let want = Score { right: 2, too_low: 1, too_high: 1, snr_reports: 2, snr_error_db: Some(2.0) };
        assert_eq!(score(&all, "measured"), want);
        assert_eq!(score(&all, "typical"), Score::default());
        assert_eq!(all.iter().filter(|r| counts(&r.report)).count(), 4);
    }
}
