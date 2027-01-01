//! `check-accuracy`: how far predictions are from signal readings of real links.
//!
//! Reads a saved copy of a HopWatch `/api/v1/map` answer. Only `direct` links
//! are compared: a relayed packet carries the signal of its last hop, not of
//! the node that sent it. Even `direct` ones are checked first: real readings
//! get weaker with distance, and when these do not, the levels cannot judge the
//! model. The output holds totals only, never single nodes.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{bail, Context as _};
use pathless_data::{geodesy, BBox, LatLon};
use pathless_engine::antennas::AntennaLibrary;
use pathless_engine::dataset::{self, Dataset};
use pathless_engine::planner::{self, RadioSettings, ReachRequest, TargetNode, MAX_EVALUATED_TARGETS};
use pathless_engine::project::{DemChoice, Project};
use pathless_engine::DataManager;
use pathless_rf::basic::fspl_db;
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::plan;

/// Places tried inside the cells of a pair with blurred positions.
const SAMPLES: usize = 9;
/// Nearer pairs are often on one roof, and say nothing about terrain.
const MIN_KM: f64 = 0.5;
/// A reading this far above free space means a wrong position, power or link.
const OVER_FREE_SPACE_DB: f64 = 6.0;
/// Groups with fewer links are not printed: they say little and could point at
/// single nodes.
const SMALLEST_GROUP: usize = 8;
const TOO_STRONG: &str = "stronger than free space allows";
const DISTANCES_KM: [f64; 6] = [MIN_KM, 3.0, 8.0, 15.0, 30.0, 60.0];
/// Meshtastic LongFast, the default preset. Levels do not depend on it, but
/// what counts as a link does.
const FREQUENCY_MHZ: f64 = 906.875;

/// What to assume about nodes, and where to look.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// West, south, east, north.
    pub area: [f64; 4],
    pub resolution: DemChoice,
    pub antenna_height_m: f64,
    pub antenna_gain_dbi: f64,
    pub tx_power_dbm: f64,
    /// Share of situations the prediction should hold for; the app uses 90.
    pub situation_pct: f64,
}

#[derive(Deserialize)]
struct Feed {
    nodes: Vec<FeedNode>,
    links: Vec<FeedLink>,
}

#[derive(Clone, Deserialize)]
struct FeedNode {
    node_id: u32,
    hw_model: Option<String>,
    role: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
}

#[derive(Deserialize)]
struct FeedLink {
    gateway_id: u32,
    node_id: u32,
    status: String,
    last_rssi: Option<f64>,
    last_snr: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct End {
    at: LatLon,
    /// Half the size of the cell the position was rounded to, degrees.
    blur_deg: f64,
    power_dbm: f64,
    power_known: bool,
    gain_dbi: f64,
}

#[derive(Debug, Clone, Copy)]
struct Pair {
    gateway: u32,
    node: End,
    receiver: End,
    km: f64,
    /// Level measured, dBm. `None` when the gateway only got the node's packets
    /// through a relay, or gives no level.
    heard: Option<f64>,
    /// Level of the last hop, for a pair that needed a relay.
    last_hop_dbm: Option<f64>,
    /// The gateway lists the node as a neighbour, without a level.
    neighbor: bool,
}

#[derive(Debug, Clone, Copy)]
struct Predicted {
    level_dbm: f64,
    /// Difference between the 10th and 90th percentile of the places tried.
    spread_db: f64,
    margin_db: f64,
    line_of_sight: bool,
    landcover: u8,
}

/// Half the cell of a position that Meshtastic rounded, degrees; 0 when exact.
/// Rounding clears low bits of degrees x 1e7 and sets the next one.
fn blur_deg(lat: f64, lon: f64) -> f64 {
    let bits = |v: f64| ((v * 1e7).round() as i64).trailing_zeros();
    let zeros = bits(lat).min(bits(lon));
    if zeros < 8 {
        0.0
    } else {
        f64::from(1u32 << zeros.min(24)) * 1e-7
    }
}

fn moves(n: &FeedNode) -> bool {
    let has = |s: &Option<String>, what: &str| s.as_ref().is_some_and(|s| s.contains(what));
    has(&n.role, "TRACKER")
        || has(&n.role, "TAK")
        || has(&n.role, "LOST_AND_FOUND")
        || has(&n.hw_model, "TRACKER_T1000")
}

fn end(n: &FeedNode, o: &Options) -> Option<End> {
    let at = LatLon::new(n.latitude?, n.longitude?);
    let (power, gain) = n.hw_model.as_deref().map_or((None, None), plan::published);
    Some(End {
        at,
        blur_deg: blur_deg(at.lat, at.lon),
        power_dbm: power.unwrap_or(o.tx_power_dbm),
        power_known: power.is_some(),
        gain_dbi: gain.unwrap_or(o.antenna_gain_dbi),
    })
}

/// Links that can be compared, and why the others cannot.
fn select(feed: Feed, o: &Options) -> (Vec<Pair>, BTreeMap<&'static str, usize>) {
    let nodes: HashMap<u32, FeedNode> = feed.nodes.into_iter().map(|n| (n.node_id, n)).collect();
    let mut left_out = BTreeMap::new();
    let mut pairs: HashMap<(u32, u32), Pair> = HashMap::new();
    let area = BBox::new(o.area[0], o.area[1], o.area[2], o.area[3]);
    for l in feed.links {
        let relayed = l.status == "relayed";
        let neighbor = l.status == "neighbor";
        if l.status != "direct" && !relayed && !neighbor {
            continue;
        }
        let (Some(a), Some(b)) = (nodes.get(&l.node_id), nodes.get(&l.gateway_id)) else { continue };
        let (Some(node), Some(receiver)) = (end(a, o), end(b, o)) else { continue };
        if !area.contains(node.at) || !area.contains(receiver.at) {
            continue;
        }
        let km = geodesy::geodesic_distance_m(node.at, receiver.at) / 1000.0;
        let blur_km = (node.blur_deg + receiver.blur_deg) * 111.32;
        let heard = l.last_rssi.filter(|_| !relayed && !neighbor);
        let reason = if moves(a) || moves(b) {
            Some("a node that moves")
        } else if km < MIN_KM {
            Some("closer than 0.5 km")
        } else if km > DISTANCES_KM[DISTANCES_KM.len() - 1] {
            Some("farther than 60 km")
        } else if blur_km * 3.0 > km {
            Some("position too blurred for the distance")
        } else if l.status == "direct" && heard.is_none() {
            Some("no reading")
        } else if heard.is_some_and(|r| r > strongest(&node, &receiver, km)) {
            Some(TOO_STRONG)
        } else {
            None
        };
        if let Some(reason) = reason {
            if l.status == "direct" {
                *left_out.entry(reason).or_default() += 1;
            }
            continue;
        }
        let pair = Pair {
            gateway: l.gateway_id,
            node,
            receiver,
            km,
            heard,
            last_hop_dbm: l.last_rssi.filter(|_| relayed),
            neighbor,
        };
        // A pair can be listed twice; hearing it directly wins.
        let known = pairs.entry((l.gateway_id, l.node_id)).or_insert(pair);
        if known.heard.is_none() && (heard.is_some() || neighbor) {
            *known = pair;
        }
    }
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_by_key(|(ids, _)| *ids);
    (pairs.into_iter().map(|(_, p)| p).collect(), left_out)
}

/// The `i`th number of an evenly spread sequence in -1 to 1.
fn spread_out(mut i: usize, base: usize) -> f64 {
    let (mut f, mut r) = (1.0, 0.0);
    while i > 0 {
        f /= base as f64;
        r += f * (i % base) as f64;
        i /= base;
    }
    r * 2.0 - 1.0
}

/// The `i`th number of an evenly spread sequence with a normal distribution.
fn bell(i: usize) -> f64 {
    let radius = (-2.0 * f64::midpoint(spread_out(i, 2), 1.0).ln()).sqrt();
    radius * (std::f64::consts::PI * spread_out(i, 3)).cos()
}

/// The `k`th place inside the cell of `e`; the first is its middle.
fn place(e: &End, k: usize, bases: [usize; 2]) -> LatLon {
    if k == 0 {
        return e.at;
    }
    LatLon::new(e.at.lat + spread_out(k, bases[0]) * e.blur_deg, e.at.lon + spread_out(k, bases[1]) * e.blur_deg)
}

/// A project with the defaults of the web app (app/ui/js/model.js) and no sites.
pub(crate) fn standard_project(resolution: DemChoice, situation_pct: f64) -> anyhow::Result<Project> {
    Ok(serde_json::from_value(json!({
        "name": "standard", "area": [], "sites": [], "links": [],
        "data": {"demResolution": resolution, "useClutter": true},
        "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                "kFactor": 4.0 / 3.0, "timePct": 50, "locationPct": 50, "situationPct": situation_pct,
                "variability": "accidental", "model": "auto", "terminalClutterLoss": true,
                "clutterHeights": {"21": 2, "22": 6, "23": 10, "24": 18, "41": 15, "42": 18, "43": 15, "51": 1, "52": 2,
                                   "71": 0.5, "72": 0.5, "81": 0.5, "82": 1, "90": 12, "95": 1}},
        "coverage": {"siteId": null, "frequencyMhz": FREQUENCY_MHZ, "polarization": "vertical", "rxHeightM": 1.5,
                     "rxGainDbi": 0, "rxLineLossDb": 0, "resolutionM": 100, "maxRadiusKm": 25, "output": "rxDbm",
                     "legend": []}
    }))?)
}

fn radio() -> anyhow::Result<RadioSettings> {
    Ok(serde_json::from_value(json!({"frequencyMhz": FREQUENCY_MHZ, "sf": 11, "bwKhz": 250}))?)
}

/// What the planner says a gateway receives, for each pair.
fn predict(pairs: &[Pair], ds: &Dataset, o: &Options) -> anyhow::Result<Vec<Option<Predicted>>> {
    let lib = AntennaLibrary::load(None)?;
    let (base, radio) = (standard_project(o.resolution, o.situation_pct)?, radio()?);
    let mut by_gateway: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, p) in pairs.iter().enumerate() {
        by_gateway.entry(p.gateway).or_default().push(i);
    }
    let jobs: Vec<(&[usize], usize)> = by_gateway
        .values()
        .flat_map(|all| all.chunks(MAX_EVALUATED_TARGETS))
        .flat_map(|few| (0..SAMPLES).map(move |k| (few, k)))
        .collect();
    let results: Vec<_> = jobs
        .par_iter()
        .map(|(few, k)| {
            let receiver = pairs[few[0]].receiver;
            let at = place(&receiver, *k, [5, 7]);
            let mut project = base.clone();
            project.sites = vec![serde_json::from_value(json!({
                "id": "g", "name": "g", "lat": at.lat, "lon": at.lon, "antennaHeightM": o.antenna_height_m,
                "antennaId": null, "azimuthDeg": 0, "downtiltDeg": 0, "txPowerDbm": receiver.power_dbm,
                "lineLossDb": 0, "otherLossDb": 0, "rxSensitivityDbm": -140
            }))?];
            let targets = few.iter().map(|i| {
                let node = &pairs[*i].node;
                let p = place(node, *k, [2, 3]);
                TargetNode {
                    id: i.to_string(),
                    name: String::new(),
                    lat: p.lat,
                    lon: p.lon,
                    antenna_height_m: o.antenna_height_m,
                    // The gateway's antenna counts too, and a site here has none.
                    antenna_gain_dbi: node.gain_dbi + receiver.gain_dbi,
                    tx_power_dbm: node.power_dbm,
                    rx_sensitivity_dbm: None,
                    noise_rise_db: None,
                    position_approximate: false,
                    assumed: Vec::new(),
                }
            });
            let request = ReachRequest {
                site_id: "g".into(),
                radio: radio.clone(),
                max_distance_km: DISTANCES_KM[DISTANCES_KM.len() - 1] * 1.5,
                site_noise_rise_db: None,
                targets: targets.collect(),
            };
            let reached = planner::reach(&project, &request, ds, &lib, |_| {})?;
            Ok(reached
                .nodes
                .into_iter()
                .filter_map(|n| {
                    let r = &n.pair.reverse;
                    Some((n.id.parse::<usize>().ok()?, r.rx_level_dbm, r.margin_db, n.pair.line_of_sight))
                })
                .collect::<Vec<_>>())
        })
        .collect::<anyhow::Result<_>>()?;
    let mut tried: Vec<Vec<(f64, f64, bool)>> = vec![Vec::new(); pairs.len()];
    for (i, level, margin, sight) in results.into_iter().flatten() {
        tried[i].push((level, margin, sight));
    }
    let predicted = tried.iter().zip(pairs).map(|(all, pair)| {
        let levels: Vec<f64> = all.iter().map(|x| x.0).collect();
        let margins: Vec<f64> = all.iter().map(|x| x.1).collect();
        Some(Predicted {
            level_dbm: percentile(&levels, 50.0)?,
            spread_db: percentile(&levels, 90.0)? - percentile(&levels, 10.0)?,
            margin_db: percentile(&margins, 50.0)?,
            line_of_sight: all.iter().filter(|x| x.2).count() * 2 > all.len(),
            landcover: ds.landcover_at(pair.node.at),
        })
    });
    Ok(predicted.collect())
}

fn percentile(values: &[f64], p: f64) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let at = p / 100.0 * v.len().checked_sub(1)? as f64;
    let (low, high) = (v[at.floor() as usize], v[at.ceil() as usize]);
    Some(low + (high - low) * at.fract())
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn deviation(v: &[f64]) -> f64 {
    let m = mean(v);
    (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
}

/// What is left of `y` after the best straight line through `x`.
fn residuals(x: &[f64], y: &[f64]) -> Vec<f64> {
    let (mx, my) = (mean(x), mean(y));
    let slope = x.iter().zip(y).map(|(a, b)| (a - mx) * (b - my)).sum::<f64>()
        / x.iter().map(|a| (a - mx).powi(2)).sum::<f64>().max(f64::MIN_POSITIVE);
    x.iter().zip(y).map(|(a, b)| b - my - slope * (a - mx)).collect()
}

fn correlation(x: &[f64], y: &[f64]) -> f64 {
    let (mx, my) = (mean(x), mean(y));
    let both = x.iter().zip(y).map(|(a, b)| (a - mx) * (b - my)).sum::<f64>() / x.len() as f64;
    both / (deviation(x) * deviation(y))
}

/// Chance that a random member of `yes` scores above a random member of `no`:
/// 0.5 is guessing, 1 is perfect.
fn separation(yes: &[f64], no: &[f64]) -> f64 {
    let wins: f64 = yes
        .iter()
        .map(|y| {
            no.iter()
                .map(|n| {
                    if y > n {
                        1.0
                    } else if y == n {
                        0.5
                    } else {
                        0.0
                    }
                })
                .sum::<f64>()
        })
        .sum();
    wins / (yes.len() * no.len()) as f64
}

/// Logarithm of the chance that a normal value is below `x`.
fn log_below(x: f64) -> f64 {
    if x < -6.0 {
        return -x * x / 2.0 - (-x).ln() - 0.918_938_5;
    }
    // Abramowitz and Stegun 26.2.17.
    let t = 1.0 / (1.0 + 0.231_641_9 * x.abs());
    let sum = [1.330_274_429, -1.821_255_978, 1.781_477_937, -0.356_563_782, 0.319_381_530];
    let tail = (-x * x / 2.0).exp() * 0.398_942_28 * t * sum.iter().fold(0.0, |acc, c| acc * t + c);
    if x < 0.0 {
        tail.ln()
    } else {
        (1.0 - tail).ln()
    }
}

/// The shift and spread that best explain both the levels of the links that
/// were heard and the silence of the others, which only says that they were
/// below `floor`. This removes the bias of looking at working links only.
/// `heard` holds predicted and measured levels, `silent` predicted ones.
fn shift_and_spread(heard: &[(f64, f64)], silent: &[f64], floor: f64) -> (f64, f64) {
    let fit = |shift: f64, sd: f64| {
        let h: f64 = heard.iter().map(|(p, m)| -((m - p - shift) / sd).powi(2) / 2.0 - sd.ln()).sum();
        h + silent.iter().map(|p| log_below((floor - p - shift) / sd)).sum::<f64>()
    };
    let tries = (-40..=80).flat_map(|shift| (4..=60).map(move |sd| (f64::from(shift), f64::from(sd))));
    let scored = tries.map(|(shift, sd)| (fit(shift, sd), (shift, sd)));
    scored.max_by(|a, b| a.0.total_cmp(&b.0)).map_or((0.0, 0.0), |x| x.1)
}

fn cover_name(class: u8) -> &'static str {
    match class {
        21..=24 => "built-up",
        41..=43 | 90 => "trees",
        _ => "open",
    }
}

fn distance_name(km: f64) -> String {
    let i = DISTANCES_KM.windows(2).position(|w| km < w[1]).unwrap_or(DISTANCES_KM.len() - 2);
    format!("{} to {} km", DISTANCES_KM[i], DISTANCES_KM[i + 1])
}

fn share(v: &[f64], accept: impl Fn(f64) -> bool) -> f64 {
    v.iter().filter(|x| accept(**x)).count() as f64 / v.len() as f64 * 100.0
}

/// The strongest level the pair could have, with room for error, dBm.
fn strongest(node: &End, receiver: &End, km: f64) -> f64 {
    let blur_km = (node.blur_deg + receiver.blur_deg) * 111.32;
    node.power_dbm + node.gain_dbi + receiver.gain_dbi - fspl_db((km - blur_km).max(0.01), FREQUENCY_MHZ)
        + OVER_FREE_SPACE_DB
}

/// Share of direct readings that are not what they seem. Readings above free
/// space are certainly wrong; wrong ones that happen to be weak pass unseen. If
/// wrong ones are as strong as relayed packets, their number follows.
fn suspect_share(heard: &[(&Pair, &Predicted, f64)], too_strong: usize, last_hops: &[f64]) -> Option<f64> {
    if last_hops.len() < SMALLEST_GROUP {
        return None;
    }
    let noticed = |x: &(&Pair, &Predicted, f64)| {
        let limit = strongest(&x.0.node, &x.0.receiver, x.0.km);
        last_hops.iter().filter(|r| **r > limit).count() as f64 / last_hops.len() as f64
    };
    let chance = mean(&heard.iter().map(noticed).collect::<Vec<_>>());
    let share = too_strong as f64 / (heard.len() + too_strong) as f64;
    (chance > 0.0).then(|| (share / chance).min(1.0))
}

/// How strongly levels should fall with distance if predictions were right on
/// average, with 10 dB of scatter, and only the strongest `count` were heard.
fn expected_correlation(all: &[(&Pair, &Predicted)], count: usize) -> f64 {
    let mut seen: Vec<(f64, f64)> =
        all.iter().enumerate().map(|(i, (a, b))| (b.level_dbm + 10.0 * bell(i + 1), a.km.log10())).collect();
    seen.sort_by(|a, b| b.0.total_cmp(&a.0));
    seen.truncate(count);
    let (levels, far): (Vec<f64>, Vec<f64>) = seen.into_iter().unzip();
    correlation(&far, &levels)
}

/// How well predictions tell `linked` pairs from `relayed` ones.
fn link_table(
    out: &mut String,
    name: &str,
    linked: &[&(&Pair, &Predicted)],
    relayed: &[&(&Pair, &Predicted)],
) -> anyhow::Result<()> {
    writeln!(
        out,
        "{name:<18}{:>7}{:>12}{:>8}{:>13}{:>8}{:>8}{:>10}",
        "links", "predicted", "clear", "relay only", "pred.", "model", "distance"
    )?;
    let bins = std::iter::once((0.0, f64::MAX)).chain(DISTANCES_KM.windows(2).map(|w| (w[0], w[1])));
    for (low, high) in bins {
        let within = |all: &[&(&Pair, &Predicted)]| -> (Vec<f64>, Vec<f64>) {
            let some = all.iter().filter(|x| (low..high).contains(&x.0.km));
            some.map(|x| (x.1.margin_db, -x.0.km)).unzip()
        };
        let ((yes, yes_near), (no, no_near)) = (within(linked), within(relayed));
        if yes.len() < SMALLEST_GROUP || no.len() < SMALLEST_GROUP {
            continue;
        }
        let bin = if high == f64::MAX { "  all".into() } else { format!("  {}", distance_name(low)) };
        writeln!(
            out,
            "{bin:<18}{:>7}{:>11.0}%{:>7.0}%{:>13}{:>7.0}%{:>8.2}{:>10.2}",
            yes.len(),
            share(&yes, |m| m >= 0.0),
            share(&yes, |m| m >= 10.0),
            no.len(),
            share(&no, |m| m >= 0.0),
            separation(&yes, &no),
            separation(&yes_near, &no_near),
        )?;
    }
    Ok(())
}

fn report(pairs: &[Pair], predicted: &[Option<Predicted>], left_out: &BTreeMap<&str, usize>) -> anyhow::Result<String> {
    let all: Vec<(&Pair, &Predicted)> =
        pairs.iter().zip(predicted).filter_map(|(a, b)| Some((a, b.as_ref()?))).collect();
    let heard: Vec<(&Pair, &Predicted, f64)> = all.iter().filter_map(|(a, b)| Some((*a, *b, a.heard?))).collect();
    let relayed: Vec<_> = all.iter().filter(|(a, _)| a.heard.is_none() && !a.neighbor).collect();
    if heard.len() < SMALLEST_GROUP {
        bail!("Only {} links can be compared, which is too few", heard.len());
    }
    let error = |x: &(&Pair, &Predicted, f64)| x.1.level_dbm - x.2;
    let mut out = String::new();
    let gateways: std::collections::BTreeSet<_> = heard.iter().map(|x| x.0.gateway).collect();
    writeln!(out, "Direct links compared: {}, at {} gateways", heard.len(), gateways.len())?;
    writeln!(out, "Direct links left out:")?;
    for (reason, n) in left_out {
        writeln!(out, "  {n:5}  {reason}")?;
    }

    let measured: Vec<f64> = heard.iter().map(|x| x.2).collect();
    let far: Vec<f64> = heard.iter().map(|x| x.0.km.log10()).collect();
    let actual = correlation(&far, &measured);
    let expected = expected_correlation(&all, heard.len());
    let usable = actual < expected / 2.0;
    writeln!(out, "\nAre the readings usable?")?;
    writeln!(out, "  Level against distance: correlation {actual:+.2}; about {expected:+.2} is expected.")?;
    let last_hops: Vec<f64> = pairs.iter().filter_map(|p| p.last_hop_dbm).collect();
    let too_strong = left_out.get(TOO_STRONG).copied().unwrap_or(0);
    if let Some(r) = suspect_share(&heard, too_strong, &last_hops) {
        writeln!(out, "  About {:.0}% of the direct readings may belong to another node or place.", r * 100.0)?;
    }
    writeln!(out, "  {}", if usable { "Yes." } else { "NO. Do not judge or adjust the model with the levels below." })?;

    writeln!(out, "\nError in dB, predicted minus measured level. Above 0 is too optimistic.")?;
    writeln!(out, "{:<26}{:>6}{:>8}{:>8}{:>8}{:>8}{:>10}", "", "links", "median", "10%", "90%", "sd", "in 10 dB")?;
    let mut row = |name: &str, of: Vec<f64>| -> anyhow::Result<()> {
        if of.len() >= SMALLEST_GROUP {
            let p = |q| percentile(&of, q).unwrap_or(f64::NAN);
            let near = share(&of, |e| e.abs() <= 10.0);
            let (low, mid, high, sd) = (p(10.0), p(50.0), p(90.0), deviation(&of));
            writeln!(out, "{name:<26}{:>6}{mid:>8.1}{low:>8.1}{high:>8.1}{sd:>8.1}{near:>9.0}%", of.len())?;
        }
        Ok(())
    };
    row("all", heard.iter().map(error).collect())?;
    for w in DISTANCES_KM.windows(2) {
        row(&distance_name(w[0]), heard.iter().filter(|x| (w[0]..w[1]).contains(&x.0.km)).map(error).collect())?;
    }
    for cover in ["built-up", "trees", "open"] {
        row(
            &format!("node in {cover}"),
            heard.iter().filter(|x| cover_name(x.1.landcover) == cover).map(error).collect(),
        )?;
    }
    for (name, sight) in [("line of sight", true), ("no line of sight", false)] {
        row(name, heard.iter().filter(|x| x.1.line_of_sight == sight).map(error).collect())?;
    }
    for (name, known) in [("power from catalog", true), ("power assumed", false)] {
        row(name, heard.iter().filter(|x| x.0.node.power_known == known).map(error).collect())?;
    }
    for (name, low, high) in
        [("position within 400 m", 0.0, 0.4), ("400 m to 1 km", 0.4, 1.0), ("over 1 km", 1.0, 99.0)]
    {
        let blur = |x: &(&Pair, &Predicted, f64)| x.0.node.blur_deg.max(x.0.receiver.blur_deg) * 111.32;
        row(name, heard.iter().filter(|x| (low..high).contains(&blur(x))).map(error).collect())?;
    }

    let model: Vec<f64> = heard.iter().map(|x| x.1.level_dbm).collect();
    let budget: Vec<f64> = heard
        .iter()
        .map(|x| x.0.node.power_dbm + x.0.node.gain_dbi + x.0.receiver.gain_dbi - fspl_db(x.0.km, FREQUENCY_MHZ))
        .collect();
    let distance_only = residuals(&far, &measured);
    writeln!(out, "\nDoes the terrain model know more than distance?")?;
    writeln!(out, "  sd of measured levels                       {:>6.1} dB", deviation(&measured))?;
    writeln!(out, "  sd left with the best fit on distance alone {:>6.1} dB", deviation(&distance_only))?;
    writeln!(
        out,
        "  sd left with the best fit on the model      {:>6.1} dB",
        deviation(&residuals(&model, &measured))
    )?;
    writeln!(
        out,
        "  correlation with measured: model {:.2}, free space {:.2}",
        correlation(&model, &measured),
        correlation(&budget, &measured)
    )?;
    writeln!(
        out,
        "  same after taking distance out of both: {:.2}",
        correlation(&residuals(&far, &model), &distance_only)
    )?;
    let spreads: Vec<f64> = heard.iter().map(|x| x.1.spread_db).collect();
    writeln!(
        out,
        "  prediction changes inside a blurred cell by {:.0} dB (median, 10% to 90%)",
        percentile(&spreads, 50.0).unwrap_or(0.0)
    )?;

    writeln!(out, "\nLink or no link, for LongFast at the default noise. \"Relay only\" pairs are ones where")?;
    writeln!(out, "the gateway got the node's packets, but not straight from the node.")?;
    let direct: Vec<_> = all.iter().filter(|(a, _)| a.heard.is_some()).collect();
    let neighbors: Vec<_> = all.iter().filter(|(a, _)| a.neighbor).collect();
    for (name, linked) in [("direct", &direct), ("neighbours", &neighbors)] {
        link_table(&mut out, name, linked, &relayed)?;
    }
    writeln!(out, "Last two columns: chance that a linked pair ranks above a relay-only one. 0.50 is guessing.")?;
    if usable {
        let levels: Vec<(f64, f64)> = heard.iter().map(|x| (x.1.level_dbm, x.2)).collect();
        let silent: Vec<f64> = relayed.iter().map(|x| x.1.level_dbm).collect();
        let floor = percentile(&measured, 5.0).unwrap_or(-128.0);
        let (shift, sd) = shift_and_spread(&levels, &silent, floor);
        writeln!(
            out,
            "\nCounting relay-only pairs as weaker than {floor:.0} dBm, real levels are {shift:+.0} dB from"
        )?;
        writeln!(out, "the predicted ones, with a spread of {sd:.0} dB.")?;
    }
    Ok(out)
}

/// Noise at the gateways, which holds for relayed packets too: it is about the
/// receiver, not about who sent. Only where SNR is below 0, because stronger
/// signals hit the limits of what the radio reports.
fn noise_report(feed: &Feed, o: &Options) -> anyhow::Result<String> {
    let nodes: HashMap<u32, &FeedNode> = feed.nodes.iter().map(|n| (n.node_id, n)).collect();
    let area = BBox::new(o.area[0], o.area[1], o.area[2], o.area[3]);
    let mut gateways: BTreeMap<u32, Vec<f64>> = BTreeMap::new();
    for l in &feed.links {
        let at = nodes.get(&l.gateway_id).and_then(|n| Some(LatLon::new(n.latitude?, n.longitude?)));
        if let (Some(rssi), Some(snr), true) = (l.last_rssi, l.last_snr, at.is_some_and(|p| area.contains(p))) {
            if snr < 0.0 {
                gateways.entry(l.gateway_id).or_default().push(rssi - snr);
            }
        }
    }
    // Power above what the radio chip gives means an amplifier, which usually
    // comes with one for receiving, and that raises both noise and level.
    let amplified = |id: &u32| {
        let power = nodes[id].hw_model.as_deref().and_then(|m| plan::published(m).0);
        power.is_some_and(|p| p > 23.0)
    };
    let mut out = String::new();
    writeln!(out, "Noise at gateways, dBm. The app assumes -114 for 250 kHz.")?;
    for (name, amplifier) in [("without amplifier", false), ("with amplifier", true)] {
        let some = gateways.iter().filter(|(id, v)| v.len() >= 5 && amplified(id) == amplifier);
        let typical: Vec<f64> = some.filter_map(|(_, v)| percentile(v, 50.0)).collect();
        if typical.len() >= SMALLEST_GROUP {
            let p = |q| percentile(&typical, q).unwrap_or(f64::NAN);
            let (low, mid, high) = (p(10.0), p(50.0), p(90.0));
            writeln!(out, "  {name}: {} gateways, 10% {low:.0}, median {mid:.0}, 90% {high:.0}", typical.len())?;
        }
    }
    Ok(out)
}

fn compare(feed: Feed, ds: &Dataset, o: &Options) -> anyhow::Result<String> {
    let noise = noise_report(&feed, o)?;
    let (pairs, left_out) = select(feed, o);
    Ok(format!("{}\n{noise}", report(&pairs, &predict(&pairs, ds, o)?, &left_out)?))
}

/// Compare the links in the file at `links` with predictions. Terrain comes
/// from the cache in `cache_dir` and is downloaded when missing.
pub async fn run(links: &Path, cache_dir: &Path, o: Options, dry_run: bool) -> anyhow::Result<()> {
    let text = std::fs::read(links).with_context(|| format!("Reading {}", links.display()))?;
    let feed: Feed = serde_json::from_slice(&text).context("This is not a saved /api/v1/map answer")?;
    let area = BBox::new(o.area[0], o.area[1], o.area[2], o.area[3]);
    if !area.is_valid() {
        bail!("Area: give west, south, east and north in degrees");
    }
    let dm = DataManager::new(Some(cache_dir.to_path_buf()))?;
    let project = standard_project(o.resolution, o.situation_pct)?;
    let bbox = area.expand_m(5_000.0);
    let need = dataset::plan_area(&dm, &project, bbox);
    let tiles = |p: &dataset::PlanSummary| {
        format!("{} of {} tiles to download, about {} MB", p.to_download, p.tile_count, p.estimated_bytes / 1_000_000)
    };
    println!("Terrain: {}", tiles(&need.elevation));
    println!("Land cover: {}", need.landcover.as_ref().map_or("none".into(), tiles));
    if dry_run {
        return Ok(());
    }
    let ds = dataset::fetch_area(&dm, &project, bbox, |_| {}).await?;
    println!("\n{}", compare(feed, &ds, &o)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathless_data::{DemResolution, GeoTransform, Raster};

    const OPTIONS: Options = Options {
        area: [-87.3, 41.4, -87.0, 41.7],
        resolution: DemChoice::ArcSec1,
        antenna_height_m: 5.0,
        antenna_gain_dbi: 2.0,
        tx_power_dbm: 22.0,
        situation_pct: 90.0,
    };

    fn node(id: u32, lat: f64, lon: f64) -> serde_json::Value {
        json!({"node_id": id, "hw_model": null, "role": "CLIENT", "latitude": lat, "longitude": lon})
    }

    fn link(node: u32, status: &str, rssi: Option<f64>) -> serde_json::Value {
        json!({"gateway_id": 1, "node_id": node, "status": status, "last_rssi": rssi, "last_snr": -5})
    }

    fn feed(nodes: Vec<serde_json::Value>, links: Vec<serde_json::Value>) -> Feed {
        serde_json::from_value(json!({"nodes": nodes, "links": links})).unwrap()
    }

    fn flat() -> Dataset {
        let px = 1.0 / 1200.0;
        let geo = GeoTransform { origin_lon: -87.35, origin_lat: 41.75, px_lon: px, px_lat: -px };
        let dem = Raster::filled(480, 480, geo, 200.0f32, None);
        Dataset { bbox: dem.bbox(), resolution: DemResolution::ArcSec1, dem, landcover: None, surface: None }
    }

    #[test]
    fn rounded_positions_are_recognised() {
        assert_eq!(blur_deg(41.6123457, -87.2123457), 0.0);
        // 14 bits: the low 17 cleared, the next set.
        let cell = |v: f64| (((v * 1e7) as i64 >> 18 << 18) + (1 << 17)) as f64 / 1e7;
        assert!((blur_deg(cell(41.6), cell(87.2)) - 0.0131072).abs() < 1e-9);
    }

    #[test]
    fn only_direct_and_possible_readings_are_kept() {
        let mut tracker = node(6, 41.55, -87.1);
        tracker["role"] = json!("TRACKER");
        let nodes = vec![
            node(1, 41.5123457, -87.1523457),
            node(2, 41.5623457, -87.1523457),
            node(3, 41.5123467, -87.1523467),
            node(4, 41.5723457, -87.1523457),
            node(5, 41.5823457, -87.1523457),
            tracker,
        ];
        let links = vec![
            link(2, "relayed", Some(-60.0)),
            link(2, "direct", Some(-110.0)),
            link(3, "direct", Some(-20.0)),
            link(4, "direct", Some(-30.0)),
            link(5, "relayed", Some(-90.0)),
            link(6, "direct", Some(-110.0)),
            link(4, "neighbor", None),
        ];
        let (pairs, left_out) = select(feed(nodes, links), &OPTIONS);
        assert_eq!(pairs.len(), 3);
        assert_eq!(pairs[0].heard.unwrap(), -110.0);
        assert!(pairs[1].neighbor && pairs[1].heard.is_none());
        assert!(!pairs[2].neighbor && pairs[2].heard.is_none(), "a relayed reading is not used");
        let reasons: Vec<_> = left_out.into_iter().collect();
        let expected = [("a node that moves", 1), ("closer than 0.5 km", 1), ("stronger than free space allows", 1)];
        assert_eq!(reasons, expected);
    }

    #[test]
    fn a_known_offset_comes_back_as_bias() {
        let ds = flat();
        let mut nodes = vec![node(1, 41.5123457, -87.1523457)];
        let spot = |i: u32| (41.5123457 + 0.009 * f64::from(i) + 0.01, -87.1523457 + 0.004 * f64::from(i % 5));
        nodes.extend((2..18).map(|i| node(i, spot(i - 2).0, spot(i - 2).1)));
        let silent: Vec<_> = (2..18).map(|i| link(i, "direct", Some(-130.0))).collect();
        let (pairs, _) = select(feed(nodes.clone(), silent), &OPTIONS);
        let predicted = predict(&pairs, &ds, &OPTIONS).unwrap();
        // Read 6 dB less than predicted everywhere.
        let shifted: Vec<Pair> = pairs
            .iter()
            .zip(&predicted)
            .map(|(p, q)| {
                let rssi_dbm = q.unwrap().level_dbm - 6.0;
                Pair { heard: Some(rssi_dbm), ..*p }
            })
            .collect();
        let text = report(&shifted, &predicted, &BTreeMap::new()).unwrap();
        let all = text.lines().find(|l| l.starts_with("all")).unwrap();
        assert_eq!(all.split_whitespace().collect::<Vec<_>>()[1..5], ["16", "6.0", "6.0", "6.0"], "{text}");
        assert!(text.contains("model 1.00"), "{text}");
        assert!(report(&shifted[..3], &predicted[..3], &BTreeMap::new()).is_err(), "too few to publish");
    }

    #[test]
    fn noise_counts_relayed_packets_and_sets_amplifiers_apart() {
        let mut nodes: Vec<_> = (1..=9).map(|i| node(i, 41.5, -87.1)).collect();
        nodes.push(node(10, 41.6, -87.1));
        nodes.push(node(11, 50.0, -87.1));
        nodes[8]["hw_model"] = json!("STATION_G2");
        let gateways = (1..=9).chain([11]);
        let reading = |g: u32, snr: f64| {
            let level = if g > 8 { -60.0 } else { -108.0 } + snr;
            json!({"gateway_id": g, "node_id": 10, "status": "relayed", "last_rssi": level, "last_snr": snr})
        };
        let mut links: Vec<_> = gateways.flat_map(|g| (1..=5).map(move |i| reading(g, -f64::from(i)))).collect();
        links.push(reading(1, 6.0));
        let text = noise_report(&feed(nodes, links), &OPTIONS).unwrap();
        assert!(text.contains("without amplifier: 8 gateways, 10% -108, median -108, 90% -108"), "{text}");
        assert!(!text.contains("with amplifier"), "one gateway is too few to print: {text}");
    }

    #[test]
    fn statistics() {
        assert_eq!(percentile(&[3.0, 1.0, 2.0], 50.0), Some(2.0));
        assert_eq!(percentile(&[], 50.0), None);
        assert_eq!(separation(&[3.0, 4.0], &[1.0, 2.0]), 1.0);
        assert_eq!(separation(&[1.0, 2.0], &[1.0, 2.0]), 0.5);
        assert!(deviation(&residuals(&[1.0, 2.0, 3.0], &[5.0, 7.0, 9.0])) < 1e-9);
        assert_eq!(distance_name(4.0), "3 to 8 km");
        for (x, below) in [(-7.0, 1.28e-12), (-1.0, 0.158_655), (0.0, 0.5), (2.0, 0.977_25)] {
            assert!((log_below(x).exp() / below - 1.0).abs() < 0.03, "{x}: {}", log_below(x).exp());
        }
    }

    #[test]
    fn silence_removes_the_bias_of_working_links() {
        // Real levels are 5 dB above predicted with a spread of 10 dB, and only
        // those above -120 dBm are heard.
        let all: Vec<(f64, f64)> = (1..2_000)
            .map(|i| {
                let predicted = -140.0 + 20.0 * spread_out(i, 5);
                (predicted, predicted + 5.0 + 10.0 * bell(i))
            })
            .collect();
        let (heard, silent): (Vec<_>, Vec<_>) = all.into_iter().partition(|x| x.1 > -120.0);
        let working_only = mean(&heard.iter().map(|x| x.1 - x.0).collect::<Vec<_>>());
        let silent: Vec<f64> = silent.iter().map(|x| x.0).collect();
        let (shift, sd) = shift_and_spread(&heard, &silent, -120.0);
        assert!((shift - 5.0).abs() <= 1.0 && (sd - 10.0).abs() <= 1.0, "{shift} {sd}");
        assert!(working_only > 10.0, "{working_only}");
    }
}
