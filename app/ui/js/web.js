// Web mode only: 900 MHz ISM band lock, service region, server limits, and cleaning of project
// files, which come from strangers and are treated as untrusted.

import {
  newProject, newSite, newLink, uid, NLCD_CLASSES, CLIMATES, GROUNDS, RAIN_ZONES, DEM_RESOLUTIONS, SITE_COLORS,
} from './model.js';
import { withCoax } from './coax.js';

const PREFERRED_MHZ = 906.875;
const DEM_IDS = DEM_RESOLUTIONS.map(([id]) => id); // coarsest to finest

export function defaultFrequency(cfg) {
  return inBand(PREFERRED_MHZ, cfg) ? PREFERRED_MHZ : (cfg.freqMinMhz + cfg.freqMaxMhz) / 2;
}

export function inBand(mhz, cfg) {
  return Number.isFinite(mhz) && mhz >= cfg.freqMinMhz && mhz <= cfg.freqMaxMhz;
}

/** True when a min/max range reaches the band; unknown (null) ends are not held against it. */
export function overlapsBand(minMhz, maxMhz, cfg) {
  return (minMhz ?? -Infinity) <= cfg.freqMaxMhz && (maxMhz ?? Infinity) >= cfg.freqMinMhz;
}

export function bandText(cfg) {
  return `${cfg.freqMinMhz} to ${cfg.freqMaxMhz} MHz`;
}

export function allowedDem(cfg) {
  const allowed = cfg.limits.demResolutions;
  return Array.isArray(allowed) ? DEM_IDS.filter((id) => allowed.includes(id)) : DEM_IDS;
}

export function newWebProject(cfg) {
  const p = newProject();
  p.coverage.frequencyMhz = defaultFrequency(cfg);
  p.data.useSurface = cfg.surface === true;
  // LoRa receivers work far below the levels the desktop legend covers.
  p.coverage.legend = p.coverage.legend.map((e, i) => ({ ...e, value: -80 - 10 * i }));
  fixProblems(p, cfg);
  return p;
}

export function newWebSite(lat, lon, index) {
  return { ...newSite(lat, lon, index), antennaHeightM: 10, txPowerDbm: 22, lineLossDb: 0, rxSensitivityDbm: -125, nodeId: null, modemPresetId: null, positionApproximate: false };
}

export function newWebLink(a, b, index, cfg) {
  return { ...newLink(a, b, index), frequencyMhz: defaultFrequency(cfg) };
}

/** Size of the terrain box the engine will load (dataset::data_area), or 0 with nothing to load. */
export function dataAreaKm2(p) {
  const R = 6371.0088, DEG = Math.PI / 180;
  const pts = [...p.area, ...p.sites.map((s) => [s.lon, s.lat])];
  const cov = p.area.length < 3 && p.sites.find((s) => s.id === p.coverage.siteId);
  if (cov) {
    const dLat = p.coverage.maxRadiusKm / R / DEG, dLon = dLat / Math.cos(cov.lat * DEG);
    pts.push([cov.lon - dLon, cov.lat - dLat], [cov.lon + dLon, cov.lat + dLat]);
  }
  if (!pts.length) return 0;
  const lons = pts.map((q) => q[0]), lats = pts.map((q) => q[1]);
  const pad = 1 / R / DEG;
  const south = Math.min(...lats) - pad, north = Math.max(...lats) + pad;
  const padLon = pad / Math.cos(Math.min(89, Math.max(Math.abs(south), Math.abs(north))) * DEG);
  const width = Math.max(...lons) - Math.min(...lons) + 2 * padLon;
  return R * R * width * DEG * (Math.sin(north * DEG) - Math.sin(south * DEG));
}

/** The service region { name, bbox, coreBbox, bufferKm }, or null when there is none. */
export function serviceRegion(cfg) {
  const isBox = (b) => Array.isArray(b) && b.length === 4 && b.every(Number.isFinite);
  const r = cfg?.region;
  if (!isBox(r?.bbox)) return null;
  return { ...r, name: r.name || 'the service area', coreBbox: isBox(r.coreBbox) ? r.coreBbox : r.bbox };
}

export function inRegion(lon, lat, cfg) {
  const r = serviceRegion(cfg);
  if (!r) return true;
  const [west, south, east, north] = r.bbox;
  return lon >= west && lon <= east && lat >= south && lat <= north;
}

export function regionText(cfg) {
  const r = serviceRegion(cfg);
  return r.bufferKm > 0 ? `${r.name} and about ${r.bufferKm} km around it` : r.name;
}

/** Settings this server will refuse: [{ text, fix, band, region }], where fix is null if only the user can decide. */
export function projectProblems(p, cfg) {
  const out = [];
  const lim = cfg.limits;
  const f = defaultFrequency(cfg);
  const mhz = (v) => (Number.isFinite(v) ? `${v} MHz` : 'no frequency');
  for (const s of p.sites) {
    if (!inRegion(s.lon, s.lat, cfg)) out.push({ text: `Site "${s.name}" is outside ${serviceRegion(cfg).name}`, fix: null, region: true });
  }
  if (p.area.some(([lon, lat]) => !inRegion(lon, lat, cfg))) {
    out.push({ text: `The study area reaches outside ${serviceRegion(cfg).name}`, fix: null, region: true });
  }
  for (const l of p.links) {
    if (!inBand(l.frequencyMhz, cfg)) out.push({ text: `Link "${l.name}" uses ${mhz(l.frequencyMhz)}`, fix: () => { l.frequencyMhz = f; }, band: true });
  }
  const c = p.coverage;
  if (!inBand(c.frequencyMhz, cfg)) out.push({ text: `Coverage uses ${mhz(c.frequencyMhz)}`, fix: () => { c.frequencyMhz = f; }, band: true });
  if (lim.maxRadiusKm != null && !(c.maxRadiusKm <= lim.maxRadiusKm)) {
    out.push({ text: `Coverage radius is over the ${lim.maxRadiusKm} km limit`, fix: () => { c.maxRadiusKm = lim.maxRadiusKm; } });
  }
  if (lim.minResolutionM != null && !(c.resolutionM >= lim.minResolutionM)) {
    out.push({ text: `Coverage grid is finer than the ${lim.minResolutionM} m limit`, fix: () => { c.resolutionM = lim.minResolutionM; } });
  }
  const dem = allowedDem(cfg);
  if (dem.length && !dem.includes(p.data.demResolution)) {
    out.push({ text: 'The elevation resolution is not available on this site', fix: () => { p.data.demResolution = dem[dem.length - 1]; } });
  }
  if (lim.maxSites != null && p.sites.length > lim.maxSites) out.push({ text: `${p.sites.length} sites, the limit is ${lim.maxSites}`, fix: null });
  if (lim.maxLinks != null && p.links.length > lim.maxLinks) out.push({ text: `${p.links.length} links, the limit is ${lim.maxLinks}`, fix: null });
  return out;
}

export function fixProblems(p, cfg) {
  for (const x of projectProblems(p, cfg)) x.fix?.();
}

/**
 * Rebuild a project from untrusted JSON, keeping only known fields with the
 * right types. Out-of-band frequencies are kept so the user can be told.
 * Returns { project, dropped } with the number of unusable sites and links.
 */
export function cleanProject(raw, cfg) {
  const isObj = (v) => v != null && typeof v === 'object' && !Array.isArray(v);
  if (!isObj(raw) || !['sites', 'area', 'env', 'coverage'].some((k) => k in raw)) throw new Error('this is not a PathLess project file');
  const obj = (v) => (isObj(v) ? v : {});
  const arr = (v) => (Array.isArray(v) ? v : []);
  const num = (v, d) => (Number.isFinite(v) ? v : d);
  const str = (v, d) => (typeof v === 'string' ? v.slice(0, 200) : d);
  const bool = (v, d) => (typeof v === 'boolean' ? v : d);
  const oneOf = (v, list, d) => (list.includes(v) ? v : d);
  const color = (v, d) => (typeof v === 'string' && /^#[0-9a-f]{6}$/i.test(v) ? v : d);
  const lonLat = (lon, lat) => Number.isFinite(lon) && Number.isFinite(lat) && Math.abs(lon) <= 180 && Math.abs(lat) <= 90;
  const numbers = (src, base, keys) => Object.fromEntries(keys.map((k) => [k, num(src[k], base[k])]));
  const POL = ['vertical', 'horizontal'];

  const base = newWebProject(cfg);
  let dropped = 0;

  const seen = new Set();
  const uniqueId = (v, prefix) => {
    const id = str(v, '') && !seen.has(v) ? str(v, '') : uid(prefix);
    seen.add(id);
    return id;
  };

  const sites = [];
  for (const s of arr(raw.sites)) {
    if (!isObj(s) || !lonLat(s.lon, s.lat)) { dropped++; continue; }
    const d = newWebSite(s.lat, s.lon, sites.length);
    sites.push(withCoax({
      ...d,
      id: uniqueId(s.id, 'site'),
      name: str(s.name, d.name),
      color: color(s.color, SITE_COLORS[sites.length % SITE_COLORS.length]),
      ...numbers(s, d, ['antennaHeightM', 'azimuthDeg', 'downtiltDeg', 'txPowerDbm', 'lineLossDb', 'otherLossDb', 'rxSensitivityDbm']),
      coax: s.coax,
      antennaId: str(s.antennaId, null),
      nodeId: str(s.nodeId, null),
      modemPresetId: str(s.modemPresetId, null),
      positionApproximate: bool(s.positionApproximate, false),
    }));
  }
  const siteIds = new Set(sites.map((s) => s.id));

  const links = [];
  for (const l of arr(raw.links)) {
    if (!isObj(l) || !siteIds.has(l.siteA) || !siteIds.has(l.siteB)) { dropped++; continue; }
    const d = newWebLink(l.siteA, l.siteB, links.length, cfg);
    links.push({
      ...d,
      id: uniqueId(l.id, 'link'),
      name: str(l.name, d.name),
      ...numbers(l, { ...d, frequencyMhz: null }, ['frequencyMhz', 'dn1', 'targetAvailabilityPct']),
      polarization: oneOf(l.polarization, POL, d.polarization),
      rainZone: oneOf(l.rainZone, RAIN_ZONES, d.rainZone),
      customR001: num(l.customR001, null),
      alignAntennas: bool(l.alignAntennas, true),
    });
  }

  const env = obj(raw.env);
  const cov = obj(raw.coverage);
  const heights = obj(env.clutterHeights);
  const legend = arr(cov.legend).slice(0, 16).filter((e) => isObj(e) && Number.isFinite(e.value))
    .map((e) => ({ value: e.value, color: color(e.color, '#888888') }));

  const project = {
    version: 1,
    name: str(raw.name, base.name),
    area: arr(raw.area).filter((p) => Array.isArray(p) && lonLat(p[0], p[1])).map((p) => [p[0], p[1]]),
    data: {
      demResolution: oneOf(raw.data?.demResolution, DEM_IDS, base.data.demResolution),
      useClutter: bool(raw.data?.useClutter, base.data.useClutter),
      useSurface: bool(raw.data?.useSurface, base.data.useSurface),
    },
    env: {
      climate: oneOf(env.climate, CLIMATES.map(([id]) => id), base.env.climate),
      ground: oneOf(env.ground, Object.keys(GROUNDS), base.env.ground),
      variability: oneOf(env.variability, ['singleMessage', 'accidental', 'mobile', 'broadcast'], base.env.variability),
      model: oneOf(env.model, ['auto', 'itm', 'microwave'], base.env.model),
      ...numbers(env, base.env, ['n0', 'epsilon', 'sigma', 'kFactor', 'timePct', 'locationPct', 'situationPct']),
      clutterHeights: Object.fromEntries(NLCD_CLASSES.map(([code]) => [code, num(heights[code], base.env.clutterHeights[code])])),
      terminalClutterLoss: bool(env.terminalClutterLoss, base.env.terminalClutterLoss),
    },
    sites,
    links,
    coverage: {
      siteId: siteIds.has(cov.siteId) ? cov.siteId : null,
      polarization: oneOf(cov.polarization, POL, base.coverage.polarization),
      output: oneOf(cov.output, ['rxDbm', 'fieldDbuvm', 'pathLossDb'], base.coverage.output),
      ...numbers(cov, base.coverage, ['rxHeightM', 'rxGainDbi', 'rxLineLossDb', 'resolutionM', 'maxRadiusKm']),
      frequencyMhz: num(cov.frequencyMhz, base.coverage.frequencyMhz),
      legend: legend.length ? legend : base.coverage.legend,
    },
  };
  return { project, dropped };
}

/** JSON for a project file or link, without runtime-only fields such as _groundM. */
export function projectToText(p, indent = 2) {
  return JSON.stringify(p, (k, v) => (k.startsWith('_') ? undefined : v), indent);
}

export function projectFileName(p) {
  const stem = p.name.replace(/[^\p{L}\p{N} ._-]+/gu, '_').replace(/^[. ]+/, '').trim().slice(0, 80) || 'project';
  return `${stem}.pathless.json`;
}
