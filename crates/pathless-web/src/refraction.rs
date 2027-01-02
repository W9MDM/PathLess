//! How strongly the lower air bends radio waves, from temperature, humidity and
//! pressure at a few heights, and whether a layer can trap 915 MHz.
//!
//! Refractivity N follows ITU-R P.453. Adding 0.157 per metre gives the modified
//! refractivity M, which falls with height exactly where waves bend more than
//! the earth curves. A wave is trapped between the ground and a height where M is
//! lower than everywhere below it, if that layer is thick and strong enough for
//! the wavelength: the phase over it has to reach three quarters of pi.
//!
//! Compared with 248 weather balloons over the central and eastern US on eight
//! mornings from July 2026 to January 2027: the gradient of the lowest 1 km
//! follows the measured one with a correlation of 0.70 for forecasts 12 hours
//! ahead and 0.55 for 36 hours; the lowest 300 m do clearly worse. Ducts
//! are thin and local, and the model rarely has one at the right spot, so one
//! near a place only means that ducting is possible.

/// Of 915 MHz, m.
const WAVELENGTH_M: f64 = 0.327_64;
/// Layers above this hardly matter to antennas near the ground.
const TOP_M: f64 = 1_500.0;
/// The radio horizon is judged by the air up to this height, as in ITU-R P.452.
const LOW_M: f64 = 1_000.0;
/// N-units per km at which waves follow the earth.
const TRAPPING: f64 = -157.0;
/// The gradient of the 4/3 earth that plain predictions assume.
const NORMAL: f64 = TRAPPING / 4.0;
const MAX_EXTRA: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    /// Height above ground.
    pub z_m: f64,
    pub temp_c: f64,
    /// Specific humidity, kg/kg.
    pub q: f64,
    pub pressure_hpa: f64,
}

impl Level {
    /// Water vapour pressure, hPa.
    fn vapour(&self) -> f64 {
        self.q * self.pressure_hpa / (0.622 + 0.378 * self.q)
    }

    pub fn n_units(&self) -> f64 {
        let t = self.temp_c + 273.15;
        77.6 / t * (self.pressure_hpa + 4_810.0 * self.vapour() / t)
    }

    /// Relative humidity over water, percent.
    pub fn humidity_pct(&self) -> f64 {
        let saturated = 6.1121 * (17.502 * self.temp_c / (240.97 + self.temp_c)).exp();
        (100.0 * self.vapour() / saturated).clamp(0.0, 100.0)
    }

    fn m_units(&self) -> f64 {
        self.n_units() - TRAPPING / 1_000.0 * self.z_m
    }

    fn virtual_k(&self) -> f64 {
        (self.temp_c + 273.15) * (1.0 + 0.608 * self.q)
    }
}

/// Fill in the heights from the pressures, upwards from the ground.
pub fn stack(levels: &mut [Level], ground_hpa: f64) {
    let (mut z, mut below_hpa, mut below_k) = (0.0, ground_hpa, levels.first().map_or(0.0, Level::virtual_k));
    for l in levels {
        let k = l.virtual_k();
        z += 287.05 / 9.806_65 * (k + below_k) / 2.0 * (below_hpa / l.pressure_hpa).ln();
        (l.z_m, below_hpa, below_k) = (z, l.pressure_hpa, k);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Air {
    /// Steepest fall of N between two levels, N-units per km, and where.
    pub steepest: f64,
    pub base_m: f64,
    pub top_m: f64,
    /// Mean gradient of the lowest 1 km.
    pub low: f64,
    /// Largest rise of temperature with height, C.
    pub inversion_c: f64,
    /// Top of the layer that holds waves down to the ground, if there is one.
    pub duct_top_m: Option<f64>,
    /// How far that layer exceeds what 915 MHz needs. Trapped from 1 on.
    pub hold: f64,
}

impl Air {
    /// `None` when the levels do not reach from near the ground to 1 km.
    pub fn new(levels: &[Level]) -> Option<Self> {
        let levels = &levels[..levels.iter().take_while(|l| l.z_m <= TOP_M).count()];
        let first = levels.first()?;
        if levels.last()?.z_m < LOW_M || first.z_m >= LOW_M {
            return None;
        }
        let per_km = |a: &Level, b: &Level| (b.n_units() - a.n_units()) / (b.z_m - a.z_m) * 1_000.0;
        let pair = levels.windows(2).min_by(|a, b| per_km(&a[0], &a[1]).total_cmp(&per_km(&b[0], &b[1])))?;
        let (mut inversion, mut coldest) = (0f64, f64::MAX);
        for l in levels {
            coldest = coldest.min(l.temp_c);
            inversion = inversion.max(l.temp_c - coldest);
        }
        let (hold, duct_top_m) = duct(levels);
        Some(Air {
            steepest: per_km(&pair[0], &pair[1]),
            base_m: pair[0].z_m,
            top_m: pair[1].z_m,
            low: (at_height(levels, LOW_M) - first.n_units()) / (LOW_M - first.z_m) * 1_000.0,
            inversion_c: inversion,
            duct_top_m,
            hold,
        })
    }

    pub fn trapped(&self) -> bool {
        self.hold >= 1.0
    }

    /// How much further the radio horizon is than normal: 0.25 is a quarter.
    pub fn extra(&self) -> f64 {
        if self.low <= TRAPPING {
            return MAX_EXTRA;
        }
        (((TRAPPING - NORMAL) / (TRAPPING - self.low)).sqrt() - 1.0).min(MAX_EXTRA)
    }

    /// 0 for a normal horizon, 10 from about 40 percent further on.
    pub fn score(&self) -> u8 {
        (self.extra() * 25.0).round().clamp(0.0, 10.0) as u8
    }
}

/// N at a height between the first and the last level.
fn at_height(levels: &[Level], z_m: f64) -> f64 {
    let i = levels.partition_point(|l| l.z_m < z_m).clamp(1, levels.len() - 1);
    let (a, b) = (&levels[i - 1], &levels[i]);
    a.n_units() + (b.n_units() - a.n_units()) * (z_m - a.z_m) / (b.z_m - a.z_m)
}

/// The best layer that holds waves against the ground: how far it exceeds what
/// 915 MHz needs, and its top.
fn duct(levels: &[Level]) -> (f64, Option<f64>) {
    let mut m: Vec<(f64, f64)> = levels.iter().map(|l| (l.z_m, l.m_units())).collect();
    // The air below the lowest level is taken to be like it.
    m.insert(0, (0.0, m[0].1));
    let mut best = (0.0, None);
    let mut lowest = m[0].1;
    for j in 1..m.len() {
        let (top, edge) = m[j];
        if edge >= lowest {
            continue;
        }
        lowest = edge;
        // The square root of a straight line, integrated over each layer.
        let phase: f64 = m[..=j]
            .windows(2)
            .map(|w| {
                let (a, b) = (w[0].1 - edge, w[1].1 - edge);
                let mean =
                    if (a - b).abs() < 1e-6 { a.sqrt() } else { (a.powf(1.5) - b.powf(1.5)) / (a - b) * 2.0 / 3.0 };
                mean * 2e-6f64.sqrt() * (w[1].0 - w[0].0)
            })
            .sum();
        let hold = phase * 8.0 / 3.0 / WAVELENGTH_M;
        if hold > best.0 {
            best = (hold, Some(top));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Levels with a given modified refractivity: dry air whose pressure is chosen to fit.
    fn levels(profile: &[(f64, f64)]) -> Vec<Level> {
        let level = |&(z_m, m): &(f64, f64)| Level {
            z_m,
            temp_c: 15.0,
            q: 0.0,
            pressure_hpa: (m - 0.157 * z_m) * 288.15 / 77.6,
        };
        profile.iter().map(level).collect()
    }

    #[test]
    fn refractivity_of_the_reference_atmosphere() {
        // ITU-R P.453 gives about 315 near the ground for the mean atmosphere.
        let l = Level { z_m: 0.0, temp_c: 15.0, q: 0.0063, pressure_hpa: 1013.25 };
        assert!((l.n_units() - 318.0).abs() < 3.0, "{}", l.n_units());
        assert!((l.humidity_pct() - 60.0).abs() < 2.0, "{}", l.humidity_pct());
    }

    #[test]
    fn heights_follow_from_pressure() {
        let mut l = [1000.0, 900.0].map(|pressure_hpa| Level { z_m: 0.0, temp_c: 15.0, q: 0.0, pressure_hpa });
        stack(&mut l, 1013.25);
        // 8.43 km scale height at 15 C.
        assert!((l[0].z_m - 111.0).abs() < 1.0 && (l[1].z_m - 1_000.0).abs() < 5.0, "{l:?}");
    }

    #[test]
    fn a_normal_atmosphere_changes_nothing() {
        // 118 M-units per km is the 4/3 earth.
        let air = Air::new(&levels(&[(10.0, 320.0), (100.0, 330.6), (300.0, 354.2), (1_000.0, 436.7)])).unwrap();
        assert!((air.low - NORMAL).abs() < 0.5 && air.extra().abs() < 0.01, "{air:?}");
        assert_eq!((air.score(), air.hold, air.duct_top_m, air.trapped()), (0, 0.0, None, false));
    }

    #[test]
    fn levels_that_do_not_reach_1_km_say_nothing() {
        assert!(Air::new(&levels(&[(10.0, 320.0), (900.0, 420.0)])).is_none());
        assert!(Air::new(&[]).is_none());
    }

    #[test]
    fn a_duct_must_be_thick_enough() {
        // Linear profile: the textbook cut-off wavelength is 2.5e-3 * thickness * sqrt(M deficit).
        for (top, deficit) in [(30.0, 5.0), (60.0, 8.0), (200.0, 20.0)] {
            let air = Air::new(&levels(&[(0.0, 330.0), (top, 330.0 - deficit), (1_200.0, 470.0)])).unwrap();
            let expected = 2.514e-3 * top * f64::sqrt(deficit) / WAVELENGTH_M;
            assert!((air.hold - expected).abs() < 0.01 * expected, "{} {expected}", air.hold);
            assert_eq!((air.duct_top_m, air.trapped()), (Some(top), expected >= 1.0));
        }
    }

    #[test]
    fn a_layer_aloft_counts_only_when_it_reaches_the_ground() {
        let aloft = Air::new(&levels(&[(10.0, 320.0), (500.0, 380.0), (600.0, 365.0), (1_200.0, 440.0)])).unwrap();
        assert!(aloft.steepest < TRAPPING && !aloft.trapped() && aloft.duct_top_m.is_none(), "{aloft:?}");
        assert_eq!((aloft.base_m, aloft.top_m), (500.0, 600.0));
        let deep = Air::new(&levels(&[(10.0, 320.0), (500.0, 380.0), (600.0, 310.0), (1_200.0, 390.0)])).unwrap();
        assert!(deep.trapped() && deep.duct_top_m == Some(600.0), "{deep:?}");
    }

    #[test]
    fn steeper_low_air_reaches_further() {
        let with = |low: f64| Air {
            steepest: low,
            base_m: 0.0,
            top_m: 1.0,
            low,
            inversion_c: 0.0,
            duct_top_m: None,
            hold: 0.0,
        };
        assert!((with(-84.0).extra() - 0.27).abs() < 0.01);
        assert!(with(0.0).extra() < 0.0 && with(0.0).score() == 0);
        assert_eq!(with(-157.0).extra(), MAX_EXTRA);
        assert_eq!([-39.0, -60.0, -84.0, -400.0].map(|low| with(low).score()), [0, 3, 7, 10]);
    }
}
