//! LoRa signal prediction: noise floor, SNR, demodulation limit and margin.
//!
//! `noise floor = -174 dBm/Hz + 10 log10(bandwidth) + noise figure + noise rise`,
//! `SNR = received level - noise floor`, `margin = SNR - minimum SNR for the SF`.

use anyhow::bail;
use serde::{Deserialize, Serialize};

/// Thermal noise density at 290 K, dBm/Hz.
pub const THERMAL_NOISE_DBM_HZ: f64 = -174.0;
/// Receiver noise figure assumed when none is given, dB. Reproduces the Semtech
/// SX126x sensitivity figures to within about 1 dB.
pub const DEFAULT_NOISE_FIGURE_DB: f64 = 6.0;
/// Radios stop reporting higher SNR somewhere above 10 dB. The exact point varies
/// by chip, so this is an approximation used only for the displayed SNR.
pub const REPORTED_SNR_CAP_DB: f64 = 12.0;
/// Planning choice, not a radio limit: at or above this margin a link is called
/// clear, which leaves room for fading, foliage and seasonal change.
pub const CLEAR_MARGIN_DB: f64 = 10.0;

/// LoRa modem settings. Preset names are left to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Modem {
    pub sf: u8,
    pub bw_khz: f64,
}

impl Modem {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !(5..=12).contains(&self.sf) {
            bail!("Spreading factor must be 5 to 12");
        }
        if !(7.0..=500.0).contains(&self.bw_khz) {
            bail!("LoRa bandwidth must be 7 to 500 kHz");
        }
        Ok(())
    }

    /// Lowest SNR the demodulator can decode, dB (Semtech SX126x datasheet).
    pub fn min_snr_db(&self) -> anyhow::Result<f64> {
        self.validate()?;
        Ok(-2.5 * (f64::from(self.sf) - 4.0))
    }
}

/// Noise seen by one receiver.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Noise {
    pub noise_figure_db: f64,
    /// Extra noise at the site above the thermal floor (nearby transmitters, electronics), dB.
    pub noise_rise_db: f64,
}

impl Default for Noise {
    fn default() -> Self {
        Noise { noise_figure_db: DEFAULT_NOISE_FIGURE_DB, noise_rise_db: 0.0 }
    }
}

impl Noise {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !(0.0..=30.0).contains(&self.noise_figure_db) {
            bail!("Noise figure must be 0 to 30 dB");
        }
        if !(0.0..=60.0).contains(&self.noise_rise_db) {
            bail!("Site noise rise must be 0 to 60 dB");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkClass {
    Clear,
    Marginal,
    NoLink,
}

/// Class for a margin above the demodulation limit; see [`CLEAR_MARGIN_DB`].
pub fn classify(margin_db: f64) -> LinkClass {
    if margin_db >= CLEAR_MARGIN_DB {
        LinkClass::Clear
    } else if margin_db >= 0.0 {
        LinkClass::Marginal
    } else {
        LinkClass::NoLink
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Signal {
    pub noise_floor_dbm: f64,
    /// SNR a radio would report, capped at [`REPORTED_SNR_CAP_DB`].
    pub snr_db: f64,
    pub snr_capped: bool,
    pub min_snr_db: f64,
    /// Uncapped SNR minus the demodulation limit, dB.
    pub snr_margin_db: f64,
}

pub fn noise_floor_dbm(modem: &Modem, noise: &Noise) -> anyhow::Result<f64> {
    modem.validate()?;
    noise.validate()?;
    Ok(THERMAL_NOISE_DBM_HZ + 10.0 * (modem.bw_khz * 1000.0).log10() + noise.noise_figure_db + noise.noise_rise_db)
}

/// SNR and margin for a received level at the receiver input.
pub fn predict(rx_level_dbm: f64, modem: &Modem, noise: &Noise) -> anyhow::Result<Signal> {
    if !rx_level_dbm.is_finite() {
        bail!("Received level is not a finite number");
    }
    let noise_floor_dbm = noise_floor_dbm(modem, noise)?;
    let min_snr_db = modem.min_snr_db()?;
    let snr = rx_level_dbm - noise_floor_dbm;
    Ok(Signal {
        noise_floor_dbm,
        snr_db: snr.min(REPORTED_SNR_CAP_DB),
        snr_capped: snr > REPORTED_SNR_CAP_DB,
        min_snr_db,
        snr_margin_db: snr - min_snr_db,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SF11_250: Modem = Modem { sf: 11, bw_khz: 250.0 };

    #[test]
    fn hand_calculated_values() {
        // -174 + 10 log10(250000) + 6 = -174 + 53.979 + 6 = -114.021
        let s = predict(-120.0, &SF11_250, &Noise::default()).unwrap();
        assert!((s.noise_floor_dbm + 114.0206).abs() < 1e-3);
        assert!((s.snr_db + 5.9794).abs() < 1e-3);
        assert_eq!(s.min_snr_db, -17.5);
        assert!((s.snr_margin_db - 11.5206).abs() < 1e-3);

        // -174 + 10 log10(62500) + 6 + 5 = -115.041; SNR = 0.041; margin = 7.541
        let noisy = Noise { noise_rise_db: 5.0, ..Default::default() };
        let s = predict(-115.0, &Modem { sf: 7, bw_khz: 62.5 }, &noisy).unwrap();
        assert!((s.snr_db - 0.0412).abs() < 1e-3);
        assert!((s.snr_margin_db - 7.5412).abs() < 1e-3);
    }

    #[test]
    fn demodulation_limits() {
        let want = [-2.5, -5.0, -7.5, -10.0, -12.5, -15.0, -17.5, -20.0];
        for (sf, w) in (5..=12).zip(want) {
            assert_eq!(Modem { sf, bw_khz: 125.0 }.min_snr_db().unwrap(), w);
        }
    }

    #[test]
    fn strong_signal_caps_snr_but_not_margin() {
        let s = predict(-60.0, &SF11_250, &Noise::default()).unwrap();
        assert!(s.snr_capped);
        assert_eq!(s.snr_db, REPORTED_SNR_CAP_DB);
        assert!((s.snr_margin_db - 71.5206).abs() < 1e-3);
    }

    #[test]
    fn classes() {
        assert_eq!(classify(10.0), LinkClass::Clear);
        assert_eq!(classify(9.99), LinkClass::Marginal);
        assert_eq!(classify(0.0), LinkClass::Marginal);
        assert_eq!(classify(-0.01), LinkClass::NoLink);
        assert_eq!(classify(f64::NAN), LinkClass::NoLink);
    }

    #[test]
    fn bad_inputs_are_rejected() {
        let n = Noise::default();
        for m in [
            Modem { sf: 4, bw_khz: 125.0 },
            Modem { sf: 13, bw_khz: 125.0 },
            Modem { sf: 7, bw_khz: 0.0 },
            Modem { sf: 7, bw_khz: f64::NAN },
        ] {
            assert!(predict(-100.0, &m, &n).is_err());
        }
        assert!(predict(f64::INFINITY, &SF11_250, &n).is_err());
        assert!(predict(-100.0, &SF11_250, &Noise { noise_figure_db: f64::NAN, ..n }).is_err());
        assert!(predict(-100.0, &SF11_250, &Noise { noise_rise_db: -1.0, ..n }).is_err());
    }
}
