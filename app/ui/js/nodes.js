// Mesh node catalog lookups (web mode). Any spec may be null, which means it
// was not verified: callers must say so and never treat it as zero.

import { esc } from './html.js';
import { inBand, overlapsBand } from './web.js';

const list = (v) => (Array.isArray(v) ? v : []);

/** Keep only what can be used in the band. */
export function bandCatalog(raw, cfg) {
  return {
    version: raw?.version,
    updated: raw?.updated,
    chips: list(raw?.chips),
    presets: list(raw?.presets).filter((p) => p.defaultFreqMhz == null || inBand(p.defaultFreqMhz, cfg)),
    nodes: list(raw?.nodes).filter((n) => overlapsBand(n.freqMinMhz, n.freqMaxMhz, cfg)),
  };
}

/** Nodes matching every word of `query`, as [[manufacturer, nodes], ...]. */
export function searchNodes(catalog, query) {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const groups = new Map();
  for (const n of catalog.nodes) {
    const text = [n.name, n.manufacturer, n.chip, n.mcu, n.formFactor, ...list(n.ecosystems)].join(' ').toLowerCase();
    if (!words.every((w) => text.includes(w))) continue;
    const maker = n.manufacturer || 'Other';
    if (!groups.has(maker)) groups.set(maker, []);
    groups.get(maker).push(n);
  }
  const byName = (a, b) => String(a).localeCompare(String(b));
  for (const nodes of groups.values()) nodes.sort((a, b) => byName(a.name, b.name));
  return [...groups].sort((a, b) => byName(a[0], b[0]));
}

/** The picker's list: matching nodes by maker, each a button with data-node. */
export function nodeListHtml(catalog, query, selectedId) {
  return searchNodes(catalog, query).map(([maker, nodes]) => `<h5>${esc(maker)}</h5>${nodes.map((n) => `
    <button data-node="${esc(n.id)}" class="${n.id === selectedId ? 'selected' : ''}">${esc(n.name)}${n.discontinued ? ' <span class="badge">discontinued</span>' : ''}
    <div class="sub">${esc(n.chip ?? 'chip not verified')} · ${n.txPowerDbm == null ? 'TX power not verified' : `${esc(n.txPowerDbm)} dBm`}</div></button>`).join('')}`).join('')
    || '<p class="note">No node matches that search.</p>';
}

/** Presets for the node's ecosystems, or all of them when that is unknown. */
export function presetsFor(catalog, node) {
  const eco = list(node?.ecosystems);
  const own = catalog.presets.filter((p) => eco.includes(p.ecosystem));
  return own.length ? own : catalog.presets;
}

/** Catalog sensitivity entry for a node with a preset, or null when not verified. */
export function sensitivityFor(catalog, node, preset) {
  if (!node || !preset) return null;
  const chip = catalog.chips.find((c) => c.id === node.chip);
  const hit = list(chip?.sensitivity).find((s) => s.sf === preset.sf && Math.abs(s.bwKhz - preset.bwKhz) < 0.5);
  return Number.isFinite(hit?.dbm) ? hit : null;
}

/** Source links from the catalog, http(s) only. */
export function safeSources(node) {
  const out = [];
  for (const s of list(node.sources)) {
    try {
      const u = new URL(s.url);
      if (u.protocol === 'https:' || u.protocol === 'http:') out.push({ href: u.href, host: u.hostname, covers: list(s.covers).join(', ') });
    } catch { /* not a usable link */ }
  }
  return out;
}

/**
 * Closest omnidirectional builtin antenna by gain, or null if none is within
 * 0.5 dB. `gains` is [{ antenna, gainDbi }]. On a tie the narrowest band wins.
 */
export function closestOmni(gains, targetDbi) {
  const width = (a) => a.maxMhz - a.minMhz;
  const near = gains
    .map((g) => ({ ...g, off: Math.abs(g.gainDbi - targetDbi) }))
    .filter((g) => g.off <= 0.5 + 1e-9)
    .sort((a, b) => (Math.abs(a.off - b.off) > 0.01 ? a.off - b.off : width(a.antenna) - width(b.antenna)));
  return near[0] || null;
}
