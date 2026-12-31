// Coax loss of a site: cable type, feet and connectors. The result is stored as the site's line
// loss, which links, coverage and the planner use. `site.coax` is null when the user typed the dB.

import DATA from './coax-data.js';
import { esc, fmt } from './html.js';

const LIMITS = DATA.limits;
const FIELDS = ['lengthFt', 'connectors', 'connectorLossDb'];
const cableOf = (coax) => DATA.cables.find((c) => c.id === coax?.cable);
const valid = (key, v) => Number.isFinite(v) && v >= 0 && v <= LIMITS[key] && (key !== 'connectors' || Number.isInteger(v));

/** Loss at the reference frequency. crates/pathless-engine/src/coax.rs does the same sum. */
function dbPer100Ft(cable) {
  const f = DATA.refMhz;
  if (cable.k1 != null) return cable.k1 * Math.sqrt(f) + cable.k2 * f;
  const [[f0, a], [f1, b] = [f0 + 1, a]] = cable.points;
  return a + (b - a) * Math.min(1, Math.max(0, (f - f0) / (f1 - f0)));
}

function coaxLoss(coax) {
  const cableDb = dbPer100Ft(cableOf(coax)) * coax.lengthFt / 100;
  const connectorsDb = coax.connectors * coax.connectorLossDb;
  return { cableDb, connectorsDb, totalDb: Math.round((cableDb + connectorsDb) * 100) / 100 };
}

/** The coax fields of a site from a file, link or older version, or null when they cannot be used. */
export function cleanCoax(raw) {
  if (!cableOf(raw) || !FIELDS.every((k) => valid(k, raw[k]))) return null;
  return { cable: raw.cable, lengthFt: raw.lengthFt, connectors: raw.connectors, connectorLossDb: raw.connectorLossDb };
}

/** `site` with usable coax fields and a line loss that matches them. Without coax its line loss is kept. */
export function withCoax(site) {
  const coax = cleanCoax(site.coax);
  return { ...site, coax, ...(coax && { lineLossDb: coaxLoss(coax).totalDb }) };
}

function lossText(db) {
  return `${fmt((1 - 10 ** (-db / 10)) * 100, db < 0.5 ? 1 : 0)}% of the power is lost in the cable, both when sending and when receiving.`;
}

function summary(s) {
  if (!s.coax) return s.lineLossDb > 0 ? `<p class="note">${lossText(s.lineLossDb)}</p>` : '';
  const { cableDb, connectorsDb, totalDb } = coaxLoss(s.coax);
  return `<p class="note" id="coax-sum">Cable ${fmt(cableDb, 2)} dB + connectors ${fmt(connectorsDb, 2)} dB = <b>${fmt(totalDb, 2)} dB</b>. ${lossText(totalDb)}</p>
    ${s.coax.lengthFt ? '' : '<p class="note unverified">Enter the length of the cable.</p>'}`;
}

/**
 * Draw the cable controls for site `s` into `box`. `onChange` runs after each edit. `offBand` is
 * true when the site is used outside the band the figures are for (desktop app only).
 */
export function renderCoax(box, s, { row, offBand, onChange }) {
  const cable = cableOf(s.coax);
  const groups = [...new Set(DATA.cables.map((c) => c.group))];
  const option = (c) => `<option value="${esc(c.id)}" ${c === cable ? 'selected' : ''}>${esc(c.name)}</option>`;
  const number = (key, step) => `<input type="number" min="0" max="${LIMITS[key]}" step="${step}" data-coax="${key}" value="${esc(s.coax[key])}">`;
  box.innerHTML = `
    ${row('Coax cable', `<select id="coax-cable" aria-label="Coax cable"><option value="">Enter dB myself</option>${groups.map((g) =>
    `<optgroup label="${esc(g)}">${DATA.cables.filter((c) => c.group === g).map(option).join('')}</optgroup>`).join('')}</select>`)}
    ${cable ? `
      ${row('Cable length', number('lengthFt', 'any'), 'ft')}
      ${row('Connectors', number('connectors', '1'))}
      ${row('Loss per connector', number('connectorLossDb', '0.01'), 'dB')}`
    : row('Line loss (cable + connectors)', `<input type="number" step="0.1" id="line-loss" value="${esc(s.lineLossDb)}">`, 'dB')}
    <div id="coax-live" aria-live="polite">${summary(s)}</div>
    ${cable ? `<p class="note">${esc(cable.name)} loses ${fmt(dbPer100Ft(cable), 2)} dB per 100 ft at ${DATA.refMhz} MHz (<a href="${esc(cable.source)}" target="_blank" rel="noopener noreferrer">${esc(cable.maker)} datasheet</a>). Old, wet or cheaper cable loses more. Put a second cable, such as a pigtail, under Other losses.</p>` : ''}
    ${cable && offBand ? `<p class="note unverified">This site is also used outside 902 to 928 MHz. The cable loss is for ${DATA.refMhz} MHz, so choose "Enter dB myself" for other bands.</p>` : ''}`;

  const live = box.querySelector('#coax-live');
  box.querySelector('#coax-cable').addEventListener('change', (e) => {
    s.coax = e.target.value ? { lengthFt: 0, connectors: 2, connectorLossDb: DATA.connectorLossDb, ...s.coax, cable: e.target.value } : null;
    Object.assign(s, withCoax(s));
    renderCoax(box, s, { row, offBand, onChange });
    box.querySelector('#coax-cable').focus();
    onChange();
  });
  box.querySelector('#line-loss')?.addEventListener('change', (e) => {
    s.lineLossDb = Number.isFinite(e.target.valueAsNumber) ? e.target.valueAsNumber : 0;
    e.target.value = s.lineLossDb;
    live.innerHTML = summary(s);
    onChange();
  });
  for (const el of box.querySelectorAll('[data-coax]')) {
    const key = el.dataset.coax;
    el.addEventListener('input', () => {
      if (valid(key, el.valueAsNumber)) live.innerHTML = summary({ ...s, coax: { ...s.coax, [key]: el.valueAsNumber } });
    });
    el.addEventListener('change', () => {
      const v = el.valueAsNumber;
      if (Number.isFinite(v)) {
        const inside = Math.min(LIMITS[key], Math.max(0, v));
        s.coax[key] = key === 'connectors' ? Math.round(inside) : inside;
      }
      el.value = s.coax[key];
      Object.assign(s, withCoax(s));
      live.innerHTML = summary(s);
      onChange();
    });
  }
}
