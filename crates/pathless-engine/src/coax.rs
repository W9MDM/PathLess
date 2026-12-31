//! Coax loss from cable type, length and connectors. The catalog is shared with
//! the UI, which stores the result as the site's line loss; the engine only
//! uses that. This module lets the server check that the two agree.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

const SOURCE: &str = include_str!("../../../app/ui/js/coax-data.js");
/// The UI rounds to 0.01 dB.
const TOLERANCE_DB: f64 = 0.011;

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let (_, json) = SOURCE.split_once("\nexport default").expect("coax-data.js has a default export");
    serde_json::from_str(json.trim().trim_end_matches(';')).expect("coax-data.js holds plain JSON")
});

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    ref_mhz: f64,
    limits: Limits,
    cables: Vec<Cable>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limits {
    length_ft: f64,
    connectors: u32,
    connector_loss_db: f64,
}

#[derive(Debug, Deserialize)]
struct Cable {
    id: String,
    #[serde(flatten)]
    loss: Loss,
}

/// Loss in dB per 100 ft over MHz, as the maker publishes it.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Loss {
    Formula { k1: f64, k2: f64 },
    Points { points: Vec<[f64; 2]> },
}

impl Loss {
    fn db_per_100ft(&self, f_mhz: f64) -> f64 {
        match self {
            Loss::Formula { k1, k2 } => k1 * f_mhz.sqrt() + k2 * f_mhz,
            Loss::Points { points } => match points[..] {
                [[f0, a], [f1, b], ..] => a + (b - a) * ((f_mhz - f0) / (f1 - f0)).clamp(0.0, 1.0),
                [[_, a]] => a,
                [] => f64::NAN,
            },
        }
    }
}

/// The feed line of a site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoaxRun {
    /// Id in the catalog.
    pub cable: String,
    pub length_ft: f64,
    pub connectors: u32,
    pub connector_loss_db: f64,
}

impl CoaxRun {
    /// Total loss at the catalog's reference frequency, or why it has none.
    pub fn loss_db(&self) -> Result<f64, String> {
        let Catalog { ref_mhz, limits, cables } = &*CATALOG;
        let cable = cables.iter().find(|c| c.id == self.cable).ok_or("Unknown coax cable type")?;
        if !(0.0..=limits.length_ft).contains(&self.length_ft) {
            return Err(format!("Cable length must be from 0 to {} ft", limits.length_ft));
        }
        if self.connectors > limits.connectors {
            return Err(format!("There can be at most {} connectors", limits.connectors));
        }
        if !(0.0..=limits.connector_loss_db).contains(&self.connector_loss_db) {
            return Err(format!("Loss per connector must be from 0 to {} dB", limits.connector_loss_db));
        }
        let cable_db = cable.loss.db_per_100ft(*ref_mhz) * self.length_ft / 100.0;
        Ok(cable_db + f64::from(self.connectors) * self.connector_loss_db)
    }

    /// Whether `line_loss_db` is the loss of this run.
    pub fn check(&self, line_loss_db: f64) -> Result<(), String> {
        let expected = self.loss_db()?;
        if (expected - line_loss_db).abs() <= TOLERANCE_DB {
            Ok(())
        } else {
            Err(format!("Line loss does not match the cable, which gives {expected:.2} dB. Reload the page"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cable(id: &str) -> &'static Cable {
        CATALOG.cables.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("{id}"))
    }

    /// Formulas reproduce the tables printed in the same datasheets (one decimal).
    #[test]
    fn formulas_match_the_published_tables() {
        for (id, at_450, at_900, at_1500) in [
            ("lmr-100a", 15.8, 22.8, 30.1),
            ("lmr-195", 7.8, 11.1, 14.5),
            ("lmr-200", 7.0, 9.9, 12.9),
            ("lmr-240", 5.3, 7.6, 9.9),
            ("lmr-400", 2.7, 3.9, 5.1),
            ("lmr-600", 1.7, 2.5, 3.3),
            ("lmr-900", 1.2, 1.7, 2.2),
        ] {
            for (f, want) in [(450.0, at_450), (900.0, at_900), (1_500.0, at_1500)] {
                let got = cable(id).loss.db_per_100ft(f);
                assert!((got - want).abs() <= 0.051, "{id} at {f} MHz: {got}, datasheet {want}");
            }
        }
    }

    #[test]
    fn points_are_joined_and_not_extended() {
        let rg58 = &cable("rg-58").loss;
        assert_eq!(rg58.db_per_100ft(900.0), 13.7);
        assert!((rg58.db_per_100ft(915.0) - 13.82).abs() < 1e-9);
        assert_eq!(rg58.db_per_100ft(1_000.0), 14.5);
        assert_eq!(rg58.db_per_100ft(2_000.0), 14.5);
        // Published at 1000 MHz only, in dB per metre.
        for (id, db_per_m) in [("micro-1.13", 2.2), ("micro-1.37", 1.6)] {
            assert!((cable(id).loss.db_per_100ft(915.0) - db_per_m * 30.48).abs() < 0.01, "{id}");
        }
    }

    #[test]
    fn every_cable_is_usable_and_barely_moves_across_the_band() {
        for c in &CATALOG.cables {
            assert_eq!(CATALOG.cables.iter().filter(|o| o.id == c.id).count(), 1, "{}", c.id);
            let [low, mid, high] = [902.0, 915.0, 928.0].map(|f| c.loss.db_per_100ft(f));
            assert!(mid > 0.5 && mid < 100.0, "{}: {mid}", c.id);
            assert!((high - mid) / mid < 0.02 && (mid - low) / mid < 0.02, "{}: {low} {mid} {high}", c.id);
        }
    }

    #[test]
    fn adds_connectors_and_refuses_nonsense() {
        let good = CoaxRun { cable: "lmr-400".into(), length_ft: 50.0, connectors: 2, connector_loss_db: 0.1 };
        let loss = good.loss_db().unwrap();
        assert!((loss - 2.1685).abs() < 0.001, "{loss}");
        good.check(2.17).unwrap();
        assert!(good.check(0.0).is_err());
        assert!(good.check(f64::NAN).is_err());
        for bad in [
            CoaxRun { cable: "garden hose".into(), ..good.clone() },
            CoaxRun { length_ft: -1.0, ..good.clone() },
            CoaxRun { length_ft: f64::NAN, ..good.clone() },
            CoaxRun { length_ft: 2_001.0, ..good.clone() },
            CoaxRun { connectors: 21, ..good.clone() },
            CoaxRun { connector_loss_db: -0.1, ..good.clone() },
            CoaxRun { connector_loss_db: 3.1, ..good.clone() },
        ] {
            assert!(bad.loss_db().is_err(), "{bad:?}");
        }
    }
}
