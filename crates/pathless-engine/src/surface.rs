//! Measured trees and buildings on a path, from [`Surface`](crate::dataset::Surface).
//!
//! Method, for ITM at 3 GHz and below with [`ClutterModel::Itu`]:
//!
//! * **Trees or building.** A cell is a building when footprints cover a tenth
//!   of it, otherwise whatever stands there is trees. Without footprints the
//!   developed land cover classes 22 to 24 count as buildings.
//! * **Cells are averages.** A house fills a sixth of a 30 m cell, so its roof is
//!   higher than the cell's average height. [`obstacle`] undoes that, within limits.
//! * **Buildings between the ends** are opaque: they cost the extra P.526
//!   delta-Bullington diffraction of the profile with roofs over the bare one,
//!   which ITM already covers. P.452-18 §3.2.1 (step 4) and P.1812-7 also add
//!   clutter heights to bare terrain; P.452-18 leaves them out within 50 m of
//!   either end, here it is 100 m because the end loss covers that stretch.
//!   They warn that raw surface heights overestimate diffraction, because energy
//!   also passes beside and between objects. So these buildings never cost more
//!   than the median P.2108-1 §3.2 measured for a terminal down among them,
//!   about 25 dB. Using that figure as a limit is a choice made here.
//! * **Trees** let some signal through: P.833-10 §2.1 eq. (1) with the measured
//!   constants of its Table 1, unless going over them costs less. The woods an
//!   antenna stands in share one maximum with its end loss, because P.833 says
//!   that maximum is the loss quoted for a terminal in such cover.
//! * **Ends.** An antenna gets the P.2108-1 §3.1 loss for the building ahead of
//!   it, at its real distance, or for the woodland it stands in. The path then
//!   starts at that height and the buildings around the end are not counted
//!   again. What stands in the antenna's own cell is taken to be its own house.
//!
//! Where no height was measured the land cover class decides, as without a
//! surface. Nothing here has been compared with field measurements.
//!
//! [`ClutterModel::Itu`]: crate::project::ClutterModel::Itu

use std::cell::LazyCell;

use pathless_data::{profile, LatLon};

use crate::clutter::{
    end_by_class, is_woodland_class, statistical_loss_db, terminal_clutter_loss_db, woodland_db_per_m, woodland_max_db,
    ClutterLoss, ProfileScratch, STREET_WIDTH_M,
};
use crate::dataset::Dataset;
use crate::link::TERMINAL_CLEAR_M;
use crate::project::{Environment, Project};
use crate::propagation::PathModel;

/// Added to the model's name when measured heights were used.
pub const MEASURED: &str = " with measured trees and buildings";

/// Footprint share from which a cell is a building. Less is a corner of one.
const BUILDING_MIN_PCT: u8 = 10;
/// Assumed footprint share of a developed cell when no footprints are loaded.
const ASSUMED_SHARE: f64 = 0.3;
/// Trees often stand in the same cell as a house, so spreading the average over
/// a small footprint alone never gives a roof above this (two storeys).
const HOUSE_M: f64 = 8.0;
/// Lower roofs are sheds, cars or noise.
const MIN_ROOF_M: f64 = 2.5;
/// Lower averages are noise, hedges or crops.
const MIN_TREES_M: f64 = 2.0;
/// Fields and grass: anything lower is the crop itself.
const MIN_TREES_ON_FIELDS_M: f64 = 4.0;
/// Crown height assumed for cells that trees fill only in part.
const CROWN_M: f64 = 10.0;
/// Closer than this to an antenna is its own house or yard.
const OWN_M: f64 = 15.0;
/// P.526: no diffraction loss with this share of the first Fresnel zone clear.
const CLEAR_FRESNEL: f64 = 0.6;

/// What stands at one point of a path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Obstacle {
    /// Not measured: the land cover class decides.
    Unknown,
    Open,
    /// `cover` is the share of the cell under the crowns.
    Trees {
        top_m: f64,
        cover: f64,
    },
    Building {
        top_m: f64,
    },
}

/// Read one cell: average height above ground, footprint share if known, and
/// land cover class (0 when there is none).
pub fn obstacle(height_m: f64, building_pct: Option<u8>, class: u8) -> Obstacle {
    let h = height_m;
    if !h.is_finite() {
        return Obstacle::Unknown;
    }
    let share = match building_pct {
        Some(p) => (p >= BUILDING_MIN_PCT).then(|| f64::from(p.min(100)) / 100.0),
        None => matches!(class, 22..=24).then_some(ASSUMED_SHARE),
    };
    if let Some(share) = share {
        let top_m = (h / share.max(0.5)).max((h / share).min(HOUSE_M));
        return if top_m >= MIN_ROOF_M { Obstacle::Building { top_m } } else { Obstacle::Open };
    }
    let fields = matches!(class, 71..=74 | 81 | 82 | 95);
    if h < if fields { MIN_TREES_ON_FIELDS_M } else { MIN_TREES_M } {
        Obstacle::Open
    } else if is_woodland_class(class) {
        Obstacle::Trees { top_m: h, cover: 1.0 }
    } else {
        Obstacle::Trees { top_m: h.max(CROWN_M), cover: (h / CROWN_M).min(1.0) }
    }
}

/// The surface to use with this project, if any is loaded and wanted.
pub fn wanted<'a>(project: &Project, ds: &'a Dataset) -> Option<&'a crate::dataset::Surface> {
    ds.surface.as_ref().filter(|_| project.data.use_clutter && project.data.use_surface)
}

/// Obstacles at the `n` points from `a` to `b`. Empty when nothing on the path
/// was measured, so the caller then uses land cover alone.
pub fn along(project: &Project, ds: &Dataset, a: LatLon, b: LatLon, n: usize, classes: &[u8], out: &mut Vec<Obstacle>) {
    out.clear();
    let Some(surface) = wanted(project, ds) else {
        return;
    };
    let mut any = false;
    profile::for_each_gc_point(a, b, n, |i, p| {
        let h = surface.height_m.sample_nearest(p).map_or(f64::NAN, f64::from);
        any |= h.is_finite();
        let pct = surface.building_pct.as_ref().and_then(|r| r.sample_nearest(p));
        out.push(obstacle(h, pct, classes.get(i).copied().unwrap_or(0)));
    });
    if !any {
        out.clear();
    }
}

/// Put measured heights in place of the typical ones in `clutter_m`, for the
/// profile chart and the clearance. Points near an end stay at zero.
pub fn replace_heights(obstacles: &[Obstacle], step_m: f64, clutter_m: &mut [f64]) {
    let total = step_m * clutter_m.len().saturating_sub(1) as f64;
    for (i, (h, o)) in clutter_m.iter_mut().zip(obstacles).enumerate() {
        let d = step_m * i as f64;
        if d.min(total - d) > TERMINAL_CLEAR_M {
            match *o {
                Obstacle::Unknown => {}
                Obstacle::Open => *h = 0.0,
                Obstacle::Trees { top_m, .. } | Obstacle::Building { top_m } => *h = top_m,
            }
        }
    }
}

/// Share of points with a measured height, 0 to 1.
pub fn measured_share(obstacles: &[Obstacle]) -> f64 {
    let known = obstacles.iter().filter(|o| **o != Obstacle::Unknown).count();
    known as f64 / obstacles.len().max(1) as f64
}

/// Note for a result that measured heights cover only in part.
pub fn gap_note(share: f64, of: &str) -> Option<String> {
    (share < 0.995).then(|| {
        format!(
            "Measured tree and building heights cover {:.0}% of this {of}. Typical heights for the land cover fill the rest",
            share * 100.0
        )
    })
}

/// Where the path starts at one end.
struct End {
    height_m: f64,
    loss_db: f64,
    /// The loss is for the woods the antenna stands in.
    in_woods: bool,
}

/// Height the path starts from and the loss below it, for one end.
/// `ahead` holds distance and obstacle of the points after the antenna's own.
fn end(
    env: &Environment,
    f_mhz: f64,
    h: f64,
    own: Obstacle,
    class: u8,
    ahead: impl Iterator<Item = (f64, Obstacle)>,
) -> End {
    if own == Obstacle::Unknown {
        let (height_m, loss_db) = end_by_class(env, f_mhz, class, h);
        return End { height_m, loss_db, in_woods: false };
    }
    let mut worst = End { height_m: h, loss_db: 0.0, in_woods: false };
    if !env.terminal_clutter_loss {
        return worst;
    }
    let mut consider = |top_m: f64, street_m: f64, in_woods: bool| {
        let loss_db = terminal_clutter_loss_db(f_mhz, h, top_m, street_m);
        if loss_db > worst.loss_db {
            worst = End { height_m: top_m, loss_db, in_woods };
        }
    };
    if let Obstacle::Trees { top_m, .. } = own {
        if is_woodland_class(class) {
            consider(top_m, STREET_WIDTH_M, true);
        }
    }
    for (d, o) in ahead.take_while(|(d, _)| *d <= TERMINAL_CLEAR_M) {
        if let (true, Obstacle::Building { top_m }) = (d > OWN_M, o) {
            consider(top_m, d.max(STREET_WIDTH_M), false);
        }
    }
    worst
}

/// End, building and tree losses over a bare-earth profile with measured
/// obstacles. `obstacles` holds one entry per point of `terrain`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn loss(
    env: &Environment,
    model: &PathModel,
    terrain: &[f64],
    classes: &[u8],
    obstacles: &[Obstacle],
    step_m: f64,
    heights_agl: (f64, f64),
    give_up_db: f64,
    scratch: &mut ProfileScratch,
) -> ClutterLoss {
    let n = terrain.len();
    let class = |i: usize| classes.get(i).copied().unwrap_or(0);
    let f = model.f_mhz;
    let from_a = (1..n).map(|i| (step_m * i as f64, obstacles[i]));
    let from_b = (1..n).map(|i| (step_m * i as f64, obstacles[n - 1 - i]));
    let end_a = end(env, f, heights_agl.0, obstacles[0], class(0), from_a);
    let end_b = end(env, f, heights_agl.1, obstacles[n - 1], class(n - 1), from_b);
    let mut out = ClutterLoss {
        height_a_m: end_a.height_m,
        height_b_m: end_b.height_m,
        end_a_db: end_a.loss_db,
        end_b_db: end_b.loss_db,
        ..Default::default()
    };
    let ends_db = out.end_a_db + out.end_b_db;
    if n < 3 || ends_db >= give_up_db {
        return out;
    }

    let (a, b) = (terrain[0] + end_a.height_m, terrain[n - 1] + end_b.height_m);
    let total = step_m * (n - 1) as f64;
    let re = pathless_rf::basic::effective_earth_radius_m(model.k_factor);
    let ray = |d: f64| a + (b - a) * d / total - d * (total - d) / (2.0 * re);
    let wavelength = pathless_rf::basic::wavelength_m(f);
    let points = || (1..n - 1).map(|i| (i, step_m * i as f64)).map(|(i, d)| (i, d, d.min(total - d)));

    // Buildings. The ones around an end are part of its end loss.
    scratch.profile.clear();
    scratch.profile.extend_from_slice(terrain);
    let mut blocked = false;
    for (i, d, to_end) in points() {
        if let (true, Obstacle::Building { top_m }) = (to_end > TERMINAL_CLEAR_M, obstacles[i]) {
            scratch.profile[i] += top_m;
            blocked = blocked || {
                let fresnel = (wavelength * d * (total - d) / total).sqrt();
                ray(d) - CLEAR_FRESNEL * fresnel < scratch.profile[i]
            };
        }
    }
    scratch.distances.clear();
    scratch.distances.extend((0..n).map(|i| i as f64 * step_m));
    let diffraction = |profile: &[f64]| model.diffraction_db(&scratch.distances, profile, a, b);
    let mut without_trees = None;
    if blocked {
        without_trees = diffraction(&scratch.profile);
        out.building_db = without_trees
            .zip(diffraction(terrain))
            .map_or(0.0, |(roofs, bare)| (roofs - bare).clamp(0.0, statistical_loss_db(f)));
    } else {
        scratch.profile.copy_from_slice(terrain);
    }

    if ends_db + out.building_db >= give_up_db {
        return out;
    }

    // Trees, on top of whatever the buildings left.
    let table = LazyCell::new(|| env.clutter_table());
    // The woods each end stands in, up to the middle of the path.
    let woods = |i: usize| matches!(obstacles[i], Obstacle::Trees { .. }) && is_woodland_class(class(i));
    let own_a = if end_a.in_woods { (1..n / 2).find(|&i| !woods(i)).unwrap_or(n / 2) } else { 0 };
    let own_b = if end_b.in_woods { (n / 2..n).rev().find(|&i| !woods(i)).unwrap_or(n / 2 - 1) } else { n };
    let (mut own_a_m, mut own_b_m, mut measured_m, mut typical_m) = (0.0, 0.0, 0.0, 0.0);
    for (i, d, to_end) in points() {
        let (top_m, cover, depth) = match obstacles[i] {
            Obstacle::Trees { top_m, cover } if to_end > OWN_M => {
                let depth = if i < own_a {
                    &mut own_a_m
                } else if i > own_b {
                    &mut own_b_m
                } else {
                    &mut measured_m
                };
                (top_m, cover, depth)
            }
            Obstacle::Unknown if is_woodland_class(class(i)) => {
                (f64::from(table[class(i) as usize]), 1.0, &mut typical_m)
            }
            _ => continue,
        };
        if top_m > 0.0 {
            let top = terrain[i] + top_m;
            scratch.profile[i] = scratch.profile[i].max(top);
            if ray(d) < top {
                *depth += cover * step_m;
            }
        }
    }
    if own_a_m + own_b_m + measured_m + typical_m == 0.0 {
        return out;
    }
    let (per_m, most) = (woodland_db_per_m(f), woodland_max_db(f));
    let trees = |depth_m: f64, already_db: f64| (most - already_db).max(0.0) * (1.0 - (-depth_m * per_m / most).exp());
    let through =
        typical_m * per_m + trees(measured_m, 0.0) + trees(own_a_m, end_a.loss_db) + trees(own_b_m, end_b.loss_db);
    if !blocked {
        without_trees = diffraction(terrain);
    }
    out.woodland_db = match (diffraction(&scratch.profile), without_trees) {
        (Some(over), Some(without)) => through.min((over - without).max(0.0)),
        _ => through,
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_read_as_roofs_trees_or_open_ground() {
        let roof = |top_m| Obstacle::Building { top_m };
        assert_eq!(obstacle(f64::NAN, Some(50), 22), Obstacle::Unknown);
        // A 6 m house on a sixth of the cell, alone and with trees around it.
        assert_eq!(obstacle(1.0, Some(16), 22), roof(6.25));
        assert_eq!(obstacle(3.0, Some(16), 22), roof(HOUSE_M));
        // Mostly roof: the average is nearly the roof.
        assert_eq!(obstacle(18.0, Some(90), 24), roof(20.0));
        // No footprints loaded: developed classes count as buildings.
        assert_eq!(obstacle(1.5, None, 23), roof(5.0));
        assert_eq!(obstacle(1.5, None, 82), Obstacle::Open);
        assert_eq!(obstacle(0.4, Some(15), 22), roof(0.4 / 0.15));
        assert_eq!(obstacle(0.2, Some(15), 22), Obstacle::Open);
        // Trees: a few crowns, a wood, and corn that is no tree.
        assert_eq!(obstacle(4.0, Some(5), 21), Obstacle::Trees { top_m: CROWN_M, cover: 0.4 });
        assert_eq!(obstacle(7.0, Some(0), 41), Obstacle::Trees { top_m: 7.0, cover: 1.0 });
        assert_eq!(obstacle(3.0, Some(0), 82), Obstacle::Open);
    }
}
