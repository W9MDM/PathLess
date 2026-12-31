//! Land cover losses. Ends of the path: ITU-R P.2108-2 §3.1 "height gain
//! terminal correction model" (urban / suburban / forest form, eq. 2a), added to
//! a path calculated from the clutter height. Woodland along the path: ITU-R
//! P.833-10 §3.1, attenuation by depth, limited by diffraction over the canopy.
//! [`crate::surface`] takes over where tree and building heights were measured.
//!
//! Only the diffraction form (2a) is applied. The open/rural/water form (2b)
//! is a height-gain correction relative to a 10 m reference, which ITM already
//! accounts for by using the real antenna height, so applying it would double
//! count.

use pathless_rf::diffraction::knife_edge_loss_db;

use crate::project::{ClutterModel, Environment};
use crate::propagation::{Method, PathModel};
use crate::surface::{self, Obstacle};

/// Default street width of P.2108, m.
pub const STREET_WIDTH_M: f64 = 27.0;

/// NLCD classes that obstruct a terminal sitting inside them:
/// developed low/medium/high, deciduous/evergreen/mixed forest, woody wetland.
pub fn is_obstructing_class(class: u8) -> bool {
    matches!(class, 22 | 23 | 24 | 41 | 42 | 43 | 90)
}

/// Additional loss (dB) for a terminal at height `h_m` above ground standing
/// in clutter of representative height `clutter_m`.
///
/// `f_mhz` is clamped to the recommendation's 30 MHz – 3 GHz range.
/// `street_width_m` defaults to 27 m in the recommendation.
pub fn terminal_clutter_loss_db(f_mhz: f64, h_m: f64, clutter_m: f64, street_width_m: f64) -> f64 {
    if clutter_m <= 0.0 || h_m >= clutter_m {
        return 0.0;
    }
    let f_ghz = (f_mhz / 1000.0).clamp(0.03, 3.0);
    let h_dif = clutter_m - h_m;
    let theta_clut_deg = (h_dif / street_width_m).atan().to_degrees();
    let k_nu = 0.342 * f_ghz.sqrt();
    let nu = k_nu * (h_dif * theta_clut_deg).sqrt();
    (knife_edge_loss_db(nu) - 6.03).max(0.0)
}

/// Median loss of a terminal well below the buildings around it, P.2108-1 §3.2
/// eqs. (3) to (6), at the 2 km where the recommendation caps it.
pub fn statistical_loss_db(f_mhz: f64) -> f64 {
    let log_f = (f_mhz / 1000.0).clamp(0.5, 67.0).log10();
    let long = -2.0 * (10f64.powf(-5.0 * log_f - 12.5) + 10f64.powf(-16.5)).log10();
    let short = 32.98 + 23.9 * 2f64.log10() + 3.0 * log_f;
    -5.0 * (10f64.powf(-0.2 * long) + 10f64.powf(-0.2 * short)).log10()
}

/// Woodland specific attenuation, P.833-10 Table 1: (MHz, dB/m).
const WOODLAND_GAMMA: [(f64, f64); 5] = [(105.9, 0.04), (466.475, 0.12), (949.0, 0.17), (1852.2, 0.30), (2117.5, 0.34)];
/// Most that woodland costs however deep it is, same table: (MHz, dB).
const WOODLAND_MAX: [(f64, f64); 5] = [(105.9, 9.4), (466.475, 18.0), (949.0, 26.5), (1852.2, 29.0), (2117.5, 34.1)];
/// Upper frequency of the P.2108 height gain terminal correction.
const ITU_MAX_MHZ: f64 = 3_000.0;

pub fn is_woodland_class(class: u8) -> bool {
    matches!(class, 41 | 42 | 43 | 90)
}

/// Specific attenuation of woodland (dB/m).
pub fn woodland_db_per_m(f_mhz: f64) -> f64 {
    log_interpolate(&WOODLAND_GAMMA, f_mhz)
}

/// Maximum attenuation of woodland, Am (dB).
pub fn woodland_max_db(f_mhz: f64) -> f64 {
    log_interpolate(&WOODLAND_MAX, f_mhz)
}

fn log_interpolate(t: &[(f64, f64); 5], f_mhz: f64) -> f64 {
    let i = t[1..t.len() - 1].iter().take_while(|p| f_mhz > p.0).count();
    let ((f0, g0), (f1, g1)) = (t[i], t[i + 1]);
    g0 * (g1 / g0).powf((f_mhz / f0).ln() / (f1 / f0).ln())
}

/// Land cover's part of one path loss under [`ClutterModel::Itu`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClutterLoss {
    /// Heights above ground the main path is calculated from (P.2108-2 §3.1).
    pub height_a_m: f64,
    pub height_b_m: f64,
    pub end_a_db: f64,
    pub end_b_db: f64,
    pub woodland_db: f64,
    /// Measured buildings between the ends; always 0 without measured heights.
    pub building_db: f64,
}

/// Buffers reused between paths.
#[derive(Default)]
pub struct ProfileScratch {
    pub(crate) distances: Vec<f64>,
    pub(crate) profile: Vec<f64>,
}

/// Height the path starts from and the loss below it, for an antenna at `h`
/// among clutter with the typical height of its land cover class.
pub(crate) fn end_by_class(env: &Environment, f_mhz: f64, class: u8, h: f64) -> (f64, f64) {
    if env.terminal_clutter_loss && is_obstructing_class(class) && env.clutter_height(class) > h {
        let r = env.clutter_height(class);
        (r, terminal_clutter_loss_db(f_mhz, h, r, STREET_WIDTH_M))
    } else {
        (h, 0.0)
    }
}

pub fn uses_itu(env: &Environment, method: Method, f_mhz: f64) -> bool {
    env.clutter_model == ClutterModel::Itu && method == Method::Itm && f_mhz <= ITU_MAX_MHZ
}

/// End losses and losses along a bare-earth profile. `classes` holds one
/// land-cover class per point of `terrain`, or nothing without land cover;
/// `obstacles` likewise from [`surface::along`], or nothing without measured
/// heights. Once the losses reach `give_up_db` the rest is left out, for
/// callers that then have no use for the path.
#[allow(clippy::too_many_arguments)]
pub fn itu_clutter_loss(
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
    if obstacles.len() == n {
        return surface::loss(env, model, terrain, classes, obstacles, step_m, heights_agl, give_up_db, scratch);
    }
    let end = |class: Option<&u8>, h: f64| end_by_class(env, model.f_mhz, class.copied().unwrap_or(0), h);
    let (height_a_m, end_a_db) = end(classes.first(), heights_agl.0);
    let (height_b_m, end_b_db) = end(classes.last(), heights_agl.1);
    let mut out = ClutterLoss { height_a_m, height_b_m, end_a_db, end_b_db, ..Default::default() };
    if out.end_a_db + out.end_b_db >= give_up_db
        || n < 3
        || classes.len() != n
        || !classes[1..n - 1].iter().any(|&c| is_woodland_class(c))
    {
        return out;
    }

    let table = env.clutter_table();
    let (a, b) = (terrain[0] + height_a_m, terrain[n - 1] + height_b_m);
    let total = step_m * (n - 1) as f64;
    let re = pathless_rf::basic::effective_earth_radius_m(model.k_factor);
    scratch.profile.clear();
    scratch.profile.extend_from_slice(terrain);
    let mut under = 0usize;
    for i in 1..n - 1 {
        if is_woodland_class(classes[i]) {
            scratch.profile[i] += table[classes[i] as usize] as f64;
            let d = step_m * i as f64;
            let ray = a + (b - a) * d / total - d * (total - d) / (2.0 * re);
            under += (ray < scratch.profile[i]) as usize;
        }
    }
    if under == 0 {
        return out;
    }
    // P.833-10 §3.1: through the trees, unless going over them costs less.
    let through = under as f64 * step_m * woodland_db_per_m(model.f_mhz);
    scratch.distances.clear();
    scratch.distances.extend((0..n).map(|i| i as f64 * step_m));
    let diffraction = |p: &[f64]| model.diffraction_db(&scratch.distances, p, a, b);
    out.woodland_db = match (diffraction(&scratch.profile), diffraction(terrain)) {
        (Some(over), Some(bare)) => through.min((over - bare).max(0.0)),
        _ => through,
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn woodland_attenuation_follows_the_p833_table() {
        for (f, g) in WOODLAND_GAMMA {
            assert!((woodland_db_per_m(f) - g).abs() < 1e-9, "{f}");
        }
        let g = woodland_db_per_m(906.875);
        assert!(g > 0.16 && g < 0.17, "{g}");
        assert!(woodland_db_per_m(3000.0) > 0.34 && woodland_db_per_m(50.0) < 0.04);
    }

    #[test]
    fn limits_follow_the_recommendations() {
        assert!((woodland_max_db(949.0) - 26.5).abs() < 1e-9);
        // P.2108-1 Figure 1: about 25 dB just below 1 GHz.
        assert!((statistical_loss_db(906.875) - 24.5).abs() < 0.3, "{}", statistical_loss_db(906.875));
    }

    #[test]
    fn loss_is_zero_at_clutter_height() {
        // J(0) from P.526 eq. 31 is 6.03 dB, which the model subtracts.
        assert!((knife_edge_loss_db(0.0) - 6.03).abs() < 0.01);
    }

    #[test]
    fn no_loss_above_clutter() {
        assert_eq!(terminal_clutter_loss_db(900.0, 20.0, 15.0, 27.0), 0.0);
        assert!(terminal_clutter_loss_db(900.0, 15.0, 15.0, 27.0).abs() < 0.05);
    }

    #[test]
    fn loss_grows_with_frequency_and_depth() {
        let a = terminal_clutter_loss_db(150.0, 1.5, 15.0, 27.0);
        let b = terminal_clutter_loss_db(2000.0, 1.5, 15.0, 27.0);
        let c = terminal_clutter_loss_db(2000.0, 1.5, 20.0, 27.0);
        assert!(a > 0.0 && b > a && c > b, "{a} {b} {c}");
        // ~ 15–25 dB is typical for a 1.5 m terminal in 15 m clutter at 2 GHz
        assert!(b > 12.0 && b < 30.0, "{b}");
    }
}
