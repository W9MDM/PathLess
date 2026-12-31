// LoRa signal prediction for the link report. Same formulas, limits and
// constants as crates/pathless-engine/src/lora.rs: change them together.

export const NOISE_FIGURE_DB = 6;
export const REPORTED_SNR_CAP_DB = 12;
export const CLEAR_MARGIN_DB = 10;
/**
 * Suggested noise above a quiet receiver, dB. Gateways in Northwest Indiana hear
 * about -109 dBm in 250 kHz, 5 dB more than the formula gives. The engine's own
 * default stays 0, so this is always sent along.
 */
export const TYPICAL_NOISE_RISE_DB = 5;

/** SNR and margin for a received level, or null for values LoRa cannot use. */
export function predictSignal(rxLevelDbm, { sf, bwKhz }, { noiseFigureDb = NOISE_FIGURE_DB, noiseRiseDb = 0 } = {}) {
  const within = (v, min, max) => Number.isFinite(v) && v >= min && v <= max;
  if (!Number.isFinite(rxLevelDbm) || !Number.isInteger(sf) || !within(sf, 5, 12) || !within(bwKhz, 7, 500)
    || !within(noiseFigureDb, 0, 30) || !within(noiseRiseDb, 0, 60)) return null;
  const noiseFloorDbm = -174 + 10 * Math.log10(bwKhz * 1000) + noiseFigureDb + noiseRiseDb;
  const minSnrDb = -2.5 * (sf - 4);
  const snr = rxLevelDbm - noiseFloorDbm;
  return { noiseFloorDbm, snrDb: Math.min(snr, REPORTED_SNR_CAP_DB), snrCapped: snr > REPORTED_SNR_CAP_DB, minSnrDb, snrMarginDb: snr - minSnrDb };
}

export function classify(marginDb) {
  return marginDb >= CLEAR_MARGIN_DB ? 'clear' : marginDb >= 0 ? 'marginal' : 'noLink';
}
