import {
  call, listen, hasBackend, connect, webConfig, refreshAuth, openFileDialog, saveFileDialog, pickTextFile, downloadText,
} from './api.js';
import { MapView, BASEMAPS } from './map.js';
import { ProfileChart, drawPolar } from './charts.js';
import {
  newProject, newSite, newLink, defaultLegend, NLCD_CLASSES, DEFAULT_CLUTTER_HEIGHTS,
  CLIMATES, GROUNDS, RAIN_ZONES, DEM_RESOLUTIONS,
} from './model.js';
import {
  defaultFrequency, inBand, overlapsBand, dataAreaKm2, serviceRegion, inRegion, regionText, bandText, allowedDem, newWebProject, newWebSite, newWebLink,
  projectProblems, fixProblems, cleanProject, projectToText, projectFileName,
} from './web.js';
import { bandCatalog, nodeListHtml, presetsFor, sensitivityFor, safeSources, closestOmni } from './nodes.js';
import { esc, fmt } from './html.js';
import { renderCoax, withCoax } from './coax.js';
import { NETWORKS, initNodeLayers, matchHardware, plainText } from './layers.js';
import { initTowers } from './towers.js';
import { predictSignal, classify, NOISE_FIGURE_DB, REPORTED_SNR_CAP_DB, TYPICAL_NOISE_RISE_DB } from './lora.js';
import { createPlanner } from './planner.js';
import { initPhone, isTouch, showView } from './phone.js';
import { createLogin } from './login.js';
import { createReports } from './report.js';
import { createDucting } from './ducting.js';
import { createSavedPlans, planLink } from './saved.js';
import { makeLink, readLink, hasSharedProject, LONG_LINK_CHARS } from './share.js';

// ---------------------------------------------------------------- state ----
const AUTOSAVE_KEY = 'pathless.autosave';
const state = {
  project: loadAutosave() || newProject(),
  tab: 'project',
  mode: 'none',
  selectedSite: null,
  selectedLink: null,
  pendingLinkSite: null,
  catalog: [],
  dataStatus: null,
  plan: null,
  linkReports: {},
  linkStatus: {},
  coverageResult: null,
  antennaPreview: { id: null, freq: 900 },
  projectPath: null,
  // web mode
  nodeCatalog: null,
  nodePicker: { open: false, query: '' },
  nodeNotes: {},
  lastPresetId: null,
};

function loadAutosave() {
  try {
    const raw = localStorage.getItem(AUTOSAVE_KEY);
    if (!raw) return null;
    const p = JSON.parse(raw);
    return webConfig() ? cleanStored(p, webConfig()) : migrate(p);
  } catch { return null; }
}
/** A project this browser kept, with the saved plan it belongs to. */
function cleanStored(raw, cfg) {
  const { project } = cleanProject(raw, cfg);
  const plan = planLink(raw);
  if (plan) project._plan = plan;
  return project;
}
function autosave() {
  saved?.edited();
  try { localStorage.setItem(AUTOSAVE_KEY, JSON.stringify(state.project)); return true; } catch { return false; /* storage unavailable */ }
}
function migrate(p) {
  const base = newProject();
  return {
    ...base, ...p,
    data: { ...base.data, ...(p.data || {}) },
    env: { ...base.env, ...(p.env || {}), clutterHeights: { ...DEFAULT_CLUTTER_HEIGHTS, ...(p.env?.clutterHeights || {}) } },
    coverage: { ...base.coverage, ...(p.coverage || {}) },
    sites: (p.sites || []).map(withCoax),
  };
}
function changed({ map = true, panel = false } = {}) {
  autosave();
  renderProblems();
  if (map) renderMap();
  planner?.projectChanged();
  if (panel) renderPanel();
}

let planner = null; // web mode only
let login = null; // web mode only
let saved = null; // web mode only, when this server keeps plans
let reports = null; // web mode only, when this server takes signal reports
let ducting = null; // web mode only, when this server has a ducting forecast

// --------------------------------------------------------------- helpers ---
const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];
const getPath = (o, path) => path.split('.').reduce((a, k) => (a == null ? a : a[k]), o);
function setPath(o, path, v) {
  const ks = path.split('.');
  const last = ks.pop();
  const t = ks.reduce((a, k) => (a[k] ??= {}), o);
  t[last] = v;
}
const site = (id) => state.project.sites.find((s) => s.id === id);
const link = (id) => state.project.links.find((l) => l.id === id);
const dbmToW = (dbm) => 10 ** ((dbm - 30) / 10);

function toast(msg, kind = '') {
  const el = document.createElement('div');
  el.className = `toast ${kind}`;
  el.textContent = msg;
  $('#toasts').appendChild(el);
  setTimeout(() => el.remove(), kind === 'error' ? 9000 : 4500);
}

function busy(title) {
  $('#busy-title').textContent = title;
  $('#busy-bar').style.width = '0%';
  $('#busy-msg').textContent = '';
  $('#busy').classList.remove('hidden');
}
function unbusy() { $('#busy').classList.add('hidden'); }

listen('progress', (p) => {
  if (p.total > 0) $('#busy-bar').style.width = `${Math.min(100, (100 * p.done) / p.total)}%`;
  $('#busy-msg').textContent = p.message || `${p.stage} ${p.done}/${p.total}`;
});

/** Web mode: list the settings this server will refuse, with a way to fix them. */
function renderProblems() {
  const cfg = webConfig();
  if (!cfg) return;
  const el = $('#problems');
  const found = projectProblems(state.project, cfg);
  el.classList.toggle('hidden', !found.length);
  if (!found.length) return;
  const shown = found.slice(0, 8);
  const band = found.some((x) => x.band) ? ` Frequencies must be ${bandText(cfg)}.` : '';
  const region = found.some((x) => x.region) ? ` This site covers ${regionText(cfg)}. Move or delete what is outside.` : '';
  el.innerHTML = `<b>This project cannot run here yet.</b>${esc(band + region)}
    <ul>${shown.map((x) => `<li>${esc(x.text)}</li>`).join('')}${found.length > shown.length ? `<li>and ${found.length - shown.length} more</li>` : ''}</ul>
    ${found.some((x) => x.fix) ? `<button id="fix-problems">Use ${defaultFrequency(cfg)} MHz and the site limits</button>` : ''}`;
  $('#fix-problems', el)?.addEventListener('click', () => {
    fixProblems(state.project, cfg);
    invalidateLinks();
    changed({ panel: true });
  });
}

/** Web mode: false, with a message, for a point outside the service region. */
function allowPoint(ll) {
  const cfg = webConfig();
  if (!cfg || inRegion(ll.lng, ll.lat, cfg)) return true;
  toast(`That point is outside the area this site covers: ${regionText(cfg)}.`, 'error');
  return false;
}

function siteLimitReached() {
  const max = webConfig()?.limits.maxSites;
  if (max == null || state.project.sites.length < max) return false;
  toast(`A project here can have up to ${max} sites.`, 'error');
  return true;
}

function blockedByProblems() {
  const cfg = webConfig();
  if (!cfg || !projectProblems(state.project, cfg).length) return false;
  toast('Fix the settings listed at the top of the sidebar first.', 'error');
  return true;
}

/** Web mode: true, with a prompt, when the server wants a login before `what`. */
const needsLogin = async (what) => !!login && login.needed(what);

/** Report a failed request, as a login prompt when that is what was missing. */
function failed(prefix, e, what) {
  if (!login?.refused(e, what)) toast(`${prefix}: ${e.message}`, 'error');
}

/** Web mode: keep an edited value inside [min, max], and say so when it was changed. */
function keepInRange(obj, key, min, max, fallback, unit) {
  const v = obj[key];
  const ok = Number.isFinite(v) && v >= (min ?? -Infinity) && v <= (max ?? Infinity);
  if (ok) return;
  obj[key] = Number.isFinite(v) ? Math.min(max ?? Infinity, Math.max(min ?? -Infinity, v)) : fallback;
  const range = min == null ? `at most ${max}` : max == null ? `at least ${min}` : `${min} to ${max}`;
  toast(`Allowed here: ${range} ${unit}. The value is now ${obj[key]} ${unit}.`, 'error');
}
function keepFrequencyInBand(obj, root) {
  const cfg = webConfig();
  if (!cfg) return;
  keepInRange(obj, 'frequencyMhz', cfg.freqMinMhz, cfg.freqMaxMhz, defaultFrequency(cfg), 'MHz');
  $('[data-bind="frequencyMhz"]', root).value = obj.frequencyMhz;
}
const freqBounds = () => (webConfig() ? `min="${webConfig().freqMinMhz}" max="${webConfig().freqMaxMhz}"` : '');
const limitNote = (text, over = false) => `<p class="note ${over ? 'over' : ''}">${text}</p>`;
const countNote = (n, max, what) => (max == null ? '' : limitNote(`This project has ${n} of the ${max} ${what} allowed.`, n > max));

/** Two-way bind every [data-bind] control in `root` to properties of `obj`. */
function bind(root, obj, onChange) {
  for (const el of $$('[data-bind]', root)) {
    const key = el.dataset.bind;
    const kind = el.dataset.kind || (el.type === 'number' ? 'num' : el.type === 'checkbox' ? 'bool' : 'str');
    const v = getPath(obj, key);
    if (kind === 'bool') el.checked = !!v; else el.value = v ?? '';
    el.addEventListener('change', () => {
      let nv = el.value;
      if (kind === 'num') nv = el.value === '' ? null : parseFloat(el.value);
      if (kind === 'bool') nv = el.checked;
      setPath(obj, key, nv);
      onChange?.(key, nv);
    });
  }
}

const row = (label, control, unit = '') => `<div class="row"><label>${label}</label>${control}${unit ? `<span class="unit">${unit}</span>` : ''}</div>`;
const num = (bindKey, step = 'any', extra = '') => `<input type="number" step="${step}" data-bind="${bindKey}" ${extra}>`;
const opts = (pairs, cur) => pairs.map(([v, l]) => `<option value="${esc(v)}" ${v === cur ? 'selected' : ''}>${esc(l)}</option>`).join('');

function antennaOptions(selected) {
  const groups = {};
  for (const a of state.catalog) (groups[a.category || 'Other'] ??= []).push(a);
  const missing = webConfig() && selected && !state.catalog.some((a) => a.id === selected)
    ? `<option value="${esc(selected)}" selected>Not available here: ${esc(selected)}</option>` : '';
  return `<option value="">— Isotropic (0 dBi) —</option>${missing}` + Object.entries(groups).map(([g, list]) =>
    `<optgroup label="${esc(g)}">${list.map((a) => `<option value="${esc(a.id)}" ${a.id === selected ? 'selected' : ''}>${esc(a.name)}</option>`).join('')}</optgroup>`).join('');
}

// ------------------------------------------------------------------ map ----
const mapView = new MapView($('#map'), {
  allowPoint,
  onMapClick: (ll) => {
    if (state.mode === 'report') {
      if (!allowPoint(ll)) return;
      setMode('none');
      reports.placed(ll.lat, ll.lng);
      return;
    }
    if (state.mode === 'ducting') {
      if (!allowPoint(ll)) return;
      setMode('none');
      ducting.placed(ll.lat, ll.lng);
      return;
    }
    if (state.mode === 'addSite') {
      if (!allowPoint(ll)) return;
      if (siteLimitReached()) { setMode('none'); return; }
      const s = (webConfig() ? newWebSite : newSite)(ll.lat, ll.lng, state.project.sites.length);
      if (state.catalog.length) s.antennaId = state.catalog.find((a) => (webConfig() ? a.id === 'omni-900-2dbi' : a.category === 'Omni'))?.id || null;
      state.project.sites.push(s);
      state.selectedSite = s.id;
      setMode('none');
      switchTab('sites');
      changed();
      refreshGroundElevations();
    }
  },
  onSiteClick: (id) => {
    if (state.mode === 'addLink') {
      if (!state.pendingLinkSite) {
        state.pendingLinkSite = id;
        showHint(`Link from ${site(id).name}: now ${isTouch() ? 'tap' : 'click'} the second site`);
      } else if (state.pendingLinkSite !== id) {
        const { limits } = webConfig() || {};
        if (limits?.maxLinks != null && state.project.links.length >= limits.maxLinks) {
          toast(`A project here can have up to ${limits.maxLinks} links.`, 'error');
          setMode('none');
          return;
        }
        const l = (webConfig() ? newWebLink : newLink)(state.pendingLinkSite, id, state.project.links.length, webConfig());
        l.name = `${site(state.pendingLinkSite).name} ↔ ${site(id).name}`;
        state.project.links.push(l);
        state.selectedLink = l.id;
        setMode('none');
        switchTab('links');
        changed();
      }
      return;
    }
    state.selectedSite = id;
    switchTab('sites');
    renderMap();
  },
  onSiteMoved: (id, lat, lon) => {
    if (!allowPoint({ lat, lng: lon })) { renderMap(); return; }
    const s = site(id);
    s.lat = lat; s.lon = lon;
    if (s.positionApproximate) s.positionApproximate = false;
    invalidateLinks(id);
    changed({ panel: state.tab === 'sites' });
    refreshGroundElevations();
  },
  onLinkClick: (id) => {
    if (state.mode !== 'none') return;
    state.selectedLink = id;
    switchTab('links');
    renderMap();
    if (state.linkReports[id]) openDrawer(state.linkReports[id]);
  },
  onAreaChanged: (pts, fresh) => {
    state.project.area = pts;
    state.plan = null;
    if (fresh) setMode('none');
    changed({ panel: state.tab === 'project' });
    if (fresh) switchTab('project');
  },
  onMouseMove: (ll) => updateReadout(ll),
});

let readoutTimer = null;
let readoutSeq = 0;
function updateReadout(ll) {
  const base = `${ll.lat.toFixed(5)}, ${ll.lng.toFixed(5)}`;
  $('#cursor-readout').textContent = base;
  const seq = ++readoutSeq;
  // Combined coverage works without loaded terrain.
  if (!hasBackend() || !(state.dataStatus || state.coverageResult)) return;
  clearTimeout(readoutTimer);
  readoutTimer = setTimeout(async () => {
    try {
      const [elev, cov] = await Promise.all([
        state.dataStatus ? call('elevation_at', { lat: ll.lat, lon: ll.lng }) : null,
        state.coverageResult && !state.coverageResult.spots ? call('coverage_value_at', { lat: ll.lat, lon: ll.lng }) : null,
      ]);
      if (seq !== readoutSeq) return;
      let txt = base;
      if (elev != null) txt += ` · ${elev.toFixed(1)} m`;
      if (cov != null) txt += ` · ${cov.toFixed(1)} ${state.coverageResult.unit}`;
      $('#cursor-readout').textContent = txt;
    } catch { /* outside data */ }
  }, webConfig() ? 150 : 60);
}

function renderMap() {
  mapView.renderArea(state.project.area);
  mapView.renderSites(state.project.sites, state.selectedSite);
  mapView.renderLinks(state.project.links, state.project.sites, state.selectedLink, state.linkStatus);
}

function showHint(text) {
  $('#mode-hint-text').textContent = text;
  $('#mode-hint').classList.toggle('hidden', !text);
}

function setMode(mode) {
  if (state.mode === mode) mode = 'none';
  state.mode = mode;
  state.pendingLinkSite = null;
  mapView.setMode(mode);
  $$('#toolbar [data-mode]').forEach((b) => b.classList.toggle('active', b.dataset.mode === mode));
  for (const id of ['#hint-undo', '#hint-done']) $(id).classList.toggle('hidden', mode !== 'drawArea');
  if (mode !== 'none') showView('map');
  showHint({
    drawArea: isTouch() ? 'Tap the map to add points' : 'Click to add points · double-click / Enter to finish · Backspace undo · Esc cancel',
    addSite: isTouch() ? 'Tap the map to place a site' : 'Click the map to place a site · Esc to cancel',
    addLink: state.project.sites.length < 2 ? 'Add at least two sites first' : isTouch() ? 'Tap the first site of the link' : 'Click the first site of the link',
    report: isTouch() ? 'Tap the map where you were' : 'Click the map where you were · Esc to cancel',
    ducting: isTouch() ? 'Tap the place to check' : 'Click the place to check · Esc to cancel',
  }[mode] || '');
}

function invalidateLinks(siteId) {
  for (const l of state.project.links) {
    if (!siteId || l.siteA === siteId || l.siteB === siteId) {
      delete state.linkReports[l.id];
      delete state.linkStatus[l.id];
    }
  }
}

async function refreshGroundElevations() {
  if (!hasBackend() || !state.dataStatus) return;
  for (const s of state.project.sites) {
    try { s._groundM = await call('elevation_at', { lat: s.lat, lon: s.lon }); } catch { s._groundM = null; }
  }
  if (state.tab === 'sites') renderPanel();
}

// --------------------------------------------------------------- panels ----
function switchTab(tab) {
  state.tab = tab;
  showView('menu');
  $$('#tabs button').forEach((b) => b.classList.toggle('active', b.dataset.tab === tab));
  renderPanel();
}

function renderPanel() {
  const panel = $('#panel');
  ({
    project: renderProjectPanel,
    sites: renderSitesPanel,
    links: renderLinksPanel,
    coverage: renderCoveragePanel,
    planner: (el) => planner.render(el),
    antennas: renderAntennasPanel,
    environment: renderEnvironmentPanel,
    report: (el) => reports.render(el),
    ducting: (el) => ducting.render(el),
  }[state.tab])(panel);
}

function areaInfo() {
  const a = state.project.area;
  if (a.length < 3) return null;
  const lons = a.map((p) => p[0]), lats = a.map((p) => p[1]);
  const bbox = [Math.min(...lons), Math.min(...lats), Math.max(...lons), Math.max(...lats)];
  // planar shoelace on a local equirectangular projection — good enough for display
  const lat0 = (bbox[1] + bbox[3]) / 2 * Math.PI / 180, R = 6371;
  let s = 0;
  for (let i = 0; i < a.length; i++) {
    const [x1, y1] = a[i], [x2, y2] = a[(i + 1) % a.length];
    s += (x1 * Math.cos(lat0)) * y2 - (x2 * Math.cos(lat0)) * y1;
  }
  const km2 = Math.abs(s / 2) * (Math.PI / 180 * R) ** 2;
  return { bbox, km2 };
}

function fmtBytes(b) {
  if (b == null) return '—';
  const u = ['B', 'KB', 'MB', 'GB'];
  let i = 0;
  while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; }
  return `${b.toFixed(i ? 1 : 0)} ${u[i]}`;
}

function renderProjectPanel(panel) {
  const p = state.project;
  const ai = areaInfo();
  const ds = state.dataStatus;
  const plan = state.plan;
  const cfg = webConfig();
  const maxKm2 = cfg?.limits.maxAreaKm2;
  const loadKm2 = cfg ? dataAreaKm2(p) : 0;
  const dems = cfg ? DEM_RESOLUTIONS.filter(([id]) => allowedDem(cfg).includes(id) || id === p.data.demResolution) : DEM_RESOLUTIONS;
  panel.innerHTML = `
    <h3>Study area</h3>
    <div class="card">
      ${ai ? `
        <table class="kv">
          <tr><td>Vertices</td><td class="num">${p.area.length}</td></tr>
          <tr><td>Area</td><td class="num">${fmt(ai.km2, 1)} km²</td></tr>
          <tr><td>Bounds</td><td class="num">${ai.bbox.map((v) => v.toFixed(4)).join(', ')}</td></tr>
        </table>
        <div class="btnrow">
          <button id="zoom-area">Zoom to area</button>
          <button id="redraw-area">Redraw</button>
          <button id="clear-area" class="danger">Clear</button>
        </div>` : `
        <p class="note">Use <b>▱ Draw area</b> to outline where you want analysis. PathLess works out which
        USGS 3DEP elevation and NLCD land-cover tiles cover it and downloads them for you.
        Sites outside the polygon are included automatically.</p>
        <button id="redraw-area" class="primary">▱ Draw area</button>`}
      ${maxKm2 != null ? limitNote(`Terrain to load: ${fmt(loadKm2, 0)} km² of ${esc(maxKm2)} km² allowed. This is the box around the study area and every site.`, loadKm2 > maxKm2) : ''}
    </div>
    <h3>Terrain &amp; clutter data</h3>
    <div class="card">
      ${row('Elevation resolution', `<select data-bind="data.demResolution">${opts(dems, p.data.demResolution)}</select>`)}
      ${row('Use NLCD clutter', '<input type="checkbox" data-bind="data.useClutter">')}
      ${webConfig()?.surface === false ? '' : `${row('Measured trees and buildings (experimental)', '<input type="checkbox" data-bind="data.useSurface">')}
      <p class="note">Heights measured from the air in summer 2025, in Indiana only. Results show less reach in towns and woods, take longer, and have not been checked against real signals. Fetch data again after changing this.
      Source: <a href="https://www.indianamap.org" target="_blank" rel="noopener noreferrer">Indiana Geographic Information Office</a>, building outlines also by the Polis Center.</p>`}
      <div class="btnrow">
        <button id="plan-data">Check what's needed</button>
        <button id="fetch-data" class="primary">⇩ Fetch data</button>
      </div>
      ${plan ? `
        <h4>Download plan</h4>
        <table class="kv">
          <tr><td>Elevation tiles</td><td class="num">${plan.elevation.tileCount} (${plan.elevation.cached} cached)</td></tr>
          <tr><td>Elevation pixels</td><td class="num">${(plan.elevation.totalPixels / 1e6).toFixed(1)} M</td></tr>
          <tr><td>Est. download</td><td class="num">${fmtBytes(plan.elevation.estimatedBytes + (plan.landcover?.estimatedBytes || 0) + (plan.surface?.estimatedBytes || 0) + (plan.buildings?.estimatedBytes || 0))}</td></tr>
          ${plan.landcover ? `<tr><td>Land-cover tiles</td><td class="num">${plan.landcover.tileCount} (${plan.landcover.cached} cached)</td></tr>` : ''}
          ${plan.surface ? `<tr><td>Measured height tiles</td><td class="num">${plan.surface.tileCount} (${plan.surface.cached} cached)</td></tr>` : ''}
          ${plan.buildings ? `<tr><td>Building tiles</td><td class="num">${plan.buildings.tileCount} (${plan.buildings.cached} cached)</td></tr>` : ''}
        </table>
        ${(plan.warnings || []).map((w) => `<p class="note">⚠ ${esc(w)}</p>`).join('')}` : ''}
      ${ds ? `
        <h4>Loaded</h4>
        <table class="kv">
          <tr><td>Elevation</td><td class="num">${ds.elevation.width} × ${ds.elevation.height} px</td></tr>
          <tr><td>Pixel size</td><td class="num">~${fmt(ds.elevation.pixelM, 1)} m</td></tr>
          <tr><td>Elevation range</td><td class="num">${fmt(ds.elevation.minM, 0)} – ${fmt(ds.elevation.maxM, 0)} m</td></tr>
          ${ds.landcover ? `<tr><td>Land cover</td><td class="num">${ds.landcover.width} × ${ds.landcover.height} px</td></tr>` : ''}
          ${ds.surface ? `<tr><td>Measured heights</td><td class="num">${fmt(ds.surface.knownPct, 0)}% of the area, up to ${fmt(ds.surface.tallestM, 0)} m</td></tr>` : ''}
        </table>` : '<p class="note">No terrain loaded yet.</p>'}
    </div>
    ${saved && cfg.auth?.discord === true ? '<h3>My saved plans</h3><div class="card" id="saved-plans"></div>' : ''}
    ${cfg ? '' : `<h3>Cache</h3>
    <div class="card">
      <div id="cache-info" class="note">…</div>
      <div class="btnrow"><button id="clear-cache" class="danger small">Clear download cache</button></div>
    </div>`}
    <h3>Workflow</h3>
    <p class="note">1. Draw area → 2. Fetch data → 3. Add sites (set antennas &amp; radios) →
    4. Add links and analyze path profiles, or 5. Run coverage for a site. Environment settings
    (climate, ground, reliability, clutter heights) live under <b>Environment</b>.</p>`;
  bind(panel, p, () => { state.plan = null; changed({ map: false }); });
  const plans = $('#saved-plans', panel);
  if (plans) saved.mount(plans);
  $('#redraw-area', panel)?.addEventListener('click', () => setMode('drawArea'));
  $('#zoom-area', panel)?.addEventListener('click', () => mapView.fitTo(p.area));
  $('#clear-area', panel)?.addEventListener('click', () => { p.area = []; state.plan = null; changed({ panel: true }); });
  $('#plan-data', panel).addEventListener('click', planData);
  $('#fetch-data', panel).addEventListener('click', fetchData);
  $('#clear-cache', panel)?.addEventListener('click', async () => {
    try { await call('clear_cache'); toast('Cache cleared', 'ok'); state.plan = null; renderPanel(); } catch (e) { toast(e.message, 'error'); }
  });
  if (hasBackend() && !cfg) {
    call('cache_info').then((c) => { const el = $('#cache-info', panel); if (el) el.textContent = `${fmtBytes(c.bytes)} in ${c.dir}`; })
      .catch(() => {});
  }
}

function requireArea() {
  if (state.project.area.length >= 3 || state.project.sites.length) return true;
  toast('Draw a study area (or add sites) first.', 'error');
  return false;
}

async function planData() {
  if (!requireArea() || blockedByProblems()) return;
  try {
    state.plan = await call('plan_data', { project: state.project });
    renderPanel();
  } catch (e) { if (!login?.refused(e, 'The terrain check')) toast(e.message, 'error'); }
}

/** True when the terrain is ready. */
async function fetchData() {
  if (!requireArea() || blockedByProblems() || await needsLogin('Fetching terrain')) return false;
  busy('Fetching terrain & clutter');
  try {
    state.dataStatus = await call('fetch_data', { project: state.project });
    state.plan = null;
    const notes = state.dataStatus.warnings || [];
    toast(['Terrain data ready', ...notes].join('. '), notes.length ? undefined : 'ok');
    invalidateLinks();
    renderMap();
    await refreshGroundElevations();
    return true;
  } catch (e) {
    failed('Data fetch failed', e, 'Fetching terrain');
    return false;
  } finally {
    unbusy();
    if (state.tab === 'project') renderPanel();
  }
}

function renderSitesPanel(panel) {
  const p = state.project;
  const s = site(state.selectedSite);
  panel.innerHTML = `
    <h3>Sites</h3>
    ${p.sites.length ? p.sites.map((x, i) => `
      <div class="list-item ${x.id === state.selectedSite ? 'selected' : ''}" data-id="${esc(x.id)}">
        <span class="dot" style="background:${esc(x.color)}"></span>
        <div class="grow"><div>${i + 1}. ${esc(x.name)}</div>
        <div class="sub">${x.lat.toFixed(5)}, ${x.lon.toFixed(5)} · ${esc(x.antennaHeightM)} m AGL · ${esc(state.catalog.find((a) => a.id === x.antennaId)?.name || 'Isotropic')}</div></div>
      </div>`).join('') : '<p class="note">No sites yet. Use <b>⊕ Add site</b> and click on the map.</p>'}
    <div class="btnrow"><button id="add-site">⊕ Add site</button></div>
    ${webConfig() ? countNote(p.sites.length, webConfig().limits.maxSites, 'sites') : ''}
    ${s ? `
      <h3 style="margin-top:16px">Edit site</h3>
      <div class="card" id="site-form">
        ${row('Name', '<input type="text" data-bind="name">')}
        ${s.positionApproximate ? `<div class="confirm-spot" id="confirm-spot">
          <p><b class="unverified">This position is approximate.</b> Drag the site to the real spot on the map, or type the coordinates. Results are only as good as the position.</p>
          <button id="spot-ok" class="small">The position is right</button></div>` : ''}
        ${row('Latitude', num('lat', '0.00001'), '°')}
        ${row('Longitude', num('lon', '0.00001'), '°')}
        ${row('Ground elevation', `<input type="text" disabled value="${s._groundM != null ? s._groundM.toFixed(1) : 'fetch data'}">`, 'm')}
        ${webConfig() ? '<h4>Mesh node</h4><div id="node-box"></div>' : ''}
        <h4>Antenna</h4>
        ${row('Antenna', `<select id="site-antenna">${antennaOptions(s.antennaId)}</select>`)}
        ${row('Height above ground', num('antennaHeightM', '0.5'), 'm')}
        ${row('Azimuth', num('azimuthDeg', '1'), '° T')}
        ${row('Mechanical downtilt', num('downtiltDeg', '0.5'), '°')}
        <h4>Radio</h4>
        ${row('Tx power', num('txPowerDbm', '0.5'), 'dBm')}
        <div class="row"><label></label><span class="note" id="tx-watts">${dbmToW(s.txPowerDbm).toPrecision(3)} W</span></div>
        <div id="coax-box"></div>
        ${row('Other losses', num('otherLossDb', '0.1'), 'dB')}
        ${row('Rx sensitivity', num('rxSensitivityDbm', '0.5'), 'dBm')}
        ${row('Color', '<input type="color" data-bind="color">')}
        <div class="btnrow">
          <button id="site-coverage" class="primary">Run coverage from here</button>
          <button id="site-delete" class="danger">Delete</button>
        </div>
      </div>` : ''}`;
  $$('.list-item', panel).forEach((el) => el.addEventListener('click', () => {
    state.selectedSite = el.dataset.id;
    const x = site(el.dataset.id);
    mapView.map.easeTo({ center: [x.lon, x.lat] });
    renderPanel(); renderMap();
  }));
  $('#add-site', panel).addEventListener('click', () => setMode('addSite'));
  if (!s) return;
  const form = $('#site-form', panel);
  if (webConfig()) renderNodeBox($('#node-box', form), s);
  $('#spot-ok', form)?.addEventListener('click', () => { s.positionApproximate = false; changed({ panel: true }); });
  const at = { lat: s.lat, lon: s.lon };
  bind(form, s, (key) => {
    if (webConfig() && (key === 'lat' || key === 'lon')) {
      // A site that is already outside may be typed back in one coordinate at a time.
      if (!Number.isFinite(s[key]) || (inRegion(at.lon, at.lat, webConfig()) && !allowPoint({ lat: s.lat, lng: s.lon }))) {
        s[key] = at[key];
        $(`[data-bind="${key}"]`, form).value = at[key];
        return;
      }
      Object.assign(at, { lat: s.lat, lon: s.lon });
      s.positionApproximate = false;
      $('#confirm-spot', form)?.remove();
    }
    if (key === 'txPowerDbm') $('#tx-watts', panel).textContent = `${dbmToW(s.txPowerDbm).toPrecision(3)} W`;
    if (key === 'lat' || key === 'lon') refreshGroundElevations();
    invalidateLinks(s.id);
    changed({ panel: key === 'name' || key === 'color' });
  });
  const atSite = [...p.links.filter((l) => l.siteA === s.id || l.siteB === s.id), ...(p.coverage.siteId === s.id ? [p.coverage] : [])];
  renderCoax($('#coax-box', form), s, {
    row, offBand: atSite.some((x) => !(x.frequencyMhz >= 902 && x.frequencyMhz <= 928)), onChange: () => { invalidateLinks(s.id); changed(); },
  });
  $('#site-antenna', panel).addEventListener('change', (e) => { s.antennaId = e.target.value || null; invalidateLinks(s.id); changed(); });
  $('#site-delete', panel).addEventListener('click', () => {
    p.links = p.links.filter((l) => l.siteA !== s.id && l.siteB !== s.id);
    p.sites = p.sites.filter((x) => x.id !== s.id);
    state.selectedSite = null;
    changed({ panel: true });
  });
  $('#site-coverage', panel).addEventListener('click', () => { p.coverage.siteId = s.id; switchTab('coverage'); });
}

// ----------------------------------------------- mesh nodes (web mode) ----
function renderNodeBox(box, s) {
  const cat = state.nodeCatalog;
  if (!cat) {
    box.innerHTML = '<p class="note">The mesh node catalog could not be loaded. Enter the radio values below by hand.</p>';
    return;
  }
  const node = cat.nodes.find((n) => n.id === s.nodeId);
  const presets = presetsFor(cat, node);
  const preset = presets.find((x) => x.id === s.modemPresetId);
  const ecosystems = [...new Set(presets.map((x) => x.ecosystem))];
  const presetOption = (x) => `<option value="${esc(x.id)}" ${x === preset ? 'selected' : ''}>${esc(x.name)} (SF${esc(x.sf)}, ${esc(x.bwKhz)} kHz)</option>`;
  const picker = state.nodePicker;
  box.innerHTML = `
    <div class="row">
      <span class="node-name">${node ? `<b>${esc(node.name)}</b><br><span class="note">${esc(node.manufacturer)}</span>`
        : s.nodeId ? `Not in this catalog: ${esc(s.nodeId)}` : 'No node chosen'}</span>
      <button id="node-choose" class="small">${picker.open ? 'Close list' : node ? 'Change' : 'Choose node'}</button>
      ${s.nodeId ? '<button id="node-clear" class="small">Remove</button>' : ''}
    </div>
    ${picker.open ? `<input type="text" id="node-search" class="node-search" placeholder="Search name, maker or chip" aria-label="Search mesh nodes" value="${esc(picker.query)}"><div id="node-list" class="node-list"></div>` : ''}
    <div class="row"><label for="node-preset">Modem preset</label><select id="node-preset"><option value="">Choose a preset</option>${ecosystems.map((e) =>
    `<optgroup label="${esc(e)}">${presets.filter((x) => x.ecosystem === e).map(presetOption).join('')}</optgroup>`).join('')}</select></div>
    ${preset?.defaultFreqMhz != null ? `<p class="note">The usual frequency for this preset is ${esc(preset.defaultFreqMhz)} MHz. Links and coverage keep their own setting.</p>` : ''}
    <div aria-live="polite">${(state.nodeNotes[s.id] || []).map((n) => `<p class="note ${n.ok ? '' : 'unverified'}">${esc(n.text)}</p>`).join('')}</div>
    ${node ? nodeSpecs(cat, node, preset) : ''}`;

  $('#node-choose', box).addEventListener('click', () => {
    picker.open = !picker.open;
    renderNodeBox(box, s);
    $('#node-search', box)?.focus();
  });
  $('#node-clear', box)?.addEventListener('click', () => {
    s.nodeId = null;
    delete state.nodeNotes[s.id];
    changed({ panel: true });
  });
  $('#node-preset', box).addEventListener('change', (e) => {
    s.modemPresetId = e.target.value || null;
    state.lastPresetId = s.modemPresetId;
    if (node) state.nodeNotes[s.id] = [fillSensitivity(s, node)];
    invalidateLinks(s.id);
    changed({ panel: true });
  });
  if (picker.open) {
    $('#node-search', box).addEventListener('input', (e) => { picker.query = e.target.value; renderNodeList(box, s); });
    renderNodeList(box, s);
  }
}

/** Turn a node from the map layers into a project site. Resolves to the site, or null. */
async function addNodeAsSite(node) {
  if (!allowPoint({ lat: node.lat, lng: node.lon }) || siteLimitReached()) return null;
  const cat = state.nodeCatalog;
  const net = NETWORKS[node.network].label;
  const s = newWebSite(node.lat, node.lon, state.project.sites.length);
  s.name = node.name ?? (node.id || s.name);
  s.positionApproximate = node.approximate;
  s.antennaId = state.catalog.find((a) => a.id === 'omni-900-2dbi')?.id || null;
  const presets = (cat?.presets || []).filter((p) => String(p.ecosystem).toLowerCase() === node.network);
  const preset = presets.find((p) => p.id === state.lastPresetId) || presets.find((p) => p.defaultFreqMhz === defaultFrequency(webConfig())) || presets[0];
  s.modemPresetId = preset?.id ?? null;
  state.project.sites.push(s);
  state.selectedSite = s.id;
  switchTab('sites');

  const assumed = [`Antenna height of ${s.antennaHeightM} m is assumed. Enter the real height.`];
  if (preset) assumed.push(`The modem preset ${preset.name} is assumed for ${net}.`);
  const matches = matchHardware(cat, node.hwModel);
  let ready = null;
  if (matches.length === 1) {
    ready = pickNode(s, matches[0]);
    assumed.push(`Matched to ${matches[0].name} from the reported model ${node.hwModel}. The values below are for stock hardware.`);
  } else {
    assumed.push(`${node.hwModel ? `The reported model ${node.hwModel} ${matches.length ? 'fits more than one catalog node' : 'is not in the catalog'}` : 'No hardware model was reported'}. TX power of ${s.txPowerDbm} dBm, RX sensitivity of ${s.rxSensitivityDbm} dBm and the antenna are assumed.`);
  }
  (state.nodeNotes[s.id] ??= []).unshift(...assumed.map((text) => ({ ok: false, text })));
  changed({ panel: true });
  refreshGroundElevations();
  if (node.approximate) toast(`${s.name}: this position is approximate. Confirm the real spot before you rely on results.`, 'error');
  await ready; // the stock antenna
  return s;
}

/** Coverage from a node on the map: add it as a site if needed, load terrain and run. */
async function coverFromNode(node) {
  if (await needsLogin('Coverage')) return;
  const name = node.name ?? node.id;
  const s = state.project.sites.find((x) => x.lat === node.lat && x.lon === node.lon && x.name === name) ?? await addNodeAsSite(node);
  if (!s) return;
  const c = state.project.coverage;
  c.siteId = s.id;
  c.frequencyMhz = state.nodeCatalog?.presets.find((x) => x.id === s.modemPresetId)?.defaultFreqMhz ?? c.frequencyMhz;
  switchTab('coverage');
  changed({ panel: true });
  if (await fetchData()) await runCoverage();
}

/** A site on a registered tower, at the height the user confirmed in the popup. */
function addTowerAsSite(tower, heightM) {
  if (!allowPoint({ lat: tower.lat, lng: tower.lon }) || siteLimitReached()) return;
  const s = newWebSite(tower.lat, tower.lon, state.project.sites.length);
  s.name = `Tower ${tower.registration}`;
  s.antennaHeightM = heightM;
  s.antennaId = state.catalog.find((a) => a.id === 'omni-900-2dbi')?.id || null;
  state.project.sites.push(s);
  state.selectedSite = s.id;
  state.nodeNotes[s.id] = [
    { ok: false, text: 'Being registered with the FCC does not mean the owner allows a node here. Ask the owner first.' },
    { ok: false, text: `You confirmed an antenna height of ${heightM} m. A long run up a tower loses signal, so set the coax type and length.` },
  ];
  switchTab('sites');
  changed({ panel: true });
  refreshGroundElevations();
}

function renderNodeList(box, s) {
  const el = $('#node-list', box);
  el.innerHTML = nodeListHtml(state.nodeCatalog, state.nodePicker.query, s.nodeId);
  $$('[data-node]', el).forEach((b) => b.addEventListener('click', () => pickNode(s, state.nodeCatalog.nodes.find((n) => n.id === b.dataset.node))));
}

function nodeSpecs(cat, node, preset) {
  const unverified = '<span class="unverified">not verified</span>';
  const val = (v, unit = '') => (v == null || v === '' ? unverified : `${esc(v)}${unit}`);
  const yesNo = (v) => (v == null ? unverified : v ? 'yes' : 'no');
  const line = (k, v) => `<tr><td>${k}</td><td class="num">${v}</td></tr>`;
  const sens = sensitivityFor(cat, node, preset);
  const sources = safeSources(node);
  return `
    <table class="kv">
      ${line('Radio chip', val(node.chip))}
      ${line('Processor', val(node.mcu))}
      ${line('Max TX power', val(node.txPowerDbm, ' dBm'))}
      ${preset ? line(`Sensitivity, ${esc(preset.name)}`, sens ? `${esc(sens.dbm)} dBm${sens.basis ? ` (${esc(sens.basis)})` : ''}` : unverified) : ''}
      ${line('Frequency range', node.freqMinMhz == null || node.freqMaxMhz == null ? unverified : `${esc(node.freqMinMhz)} to ${esc(node.freqMaxMhz)} MHz`)}
      ${line('Power amplifier', yesNo(node.hasPa))}
      ${line('Low noise amplifier', yesNo(node.hasLna))}
      ${line('Antenna connector', val(node.antennaConnector))}
      ${line('Stock antenna gain', val(node.stockAntennaGainDbi, ' dBi'))}
      ${line('Form factor', val(node.formFactor))}
      ${line('Discontinued', yesNo(node.discontinued))}
    </table>
    ${[node.txPowerNote, node.rxSensitivityNote, node.notes].filter(Boolean).map((t) => `<p class="note">${esc(t)}</p>`).join('')}
    ${sources.length ? `<p class="note">Sources</p><ul class="sources">${sources.map((x) =>
    `<li><a href="${esc(x.href)}" target="_blank" rel="noopener noreferrer">${esc(x.host)}</a>${x.covers ? `: ${esc(x.covers)}` : ''}</li>`).join('')}</ul>` : '<p class="note unverified">No sources listed.</p>'}`;
}

function fillSensitivity(s, node) {
  const cat = state.nodeCatalog;
  const preset = presetsFor(cat, node).find((x) => x.id === s.modemPresetId);
  if (!preset) return { ok: false, text: `Choose a modem preset to fill RX sensitivity. It stays at ${s.rxSensitivityDbm} dBm.` };
  const sens = sensitivityFor(cat, node, preset);
  if (!sens) return { ok: false, text: `RX sensitivity for ${preset.name} is unverified. It stays at ${s.rxSensitivityDbm} dBm.` };
  s.rxSensitivityDbm = sens.dbm;
  return { ok: true, text: `RX sensitivity set to ${sens.dbm} dBm for ${preset.name}.` };
}

async function pickNode(s, node) {
  s.nodeId = node.id;
  state.nodePicker.open = false;
  const presets = presetsFor(state.nodeCatalog, node);
  s.modemPresetId = (presets.find((x) => x.id === s.modemPresetId) || presets.find((x) => x.id === state.lastPresetId)
    || presets.find((x) => x.defaultFreqMhz === defaultFrequency(webConfig())) || presets[0])?.id ?? null;
  const notes = [];
  if (Number.isFinite(node.txPowerDbm)) {
    s.txPowerDbm = node.txPowerDbm;
    notes.push({ ok: true, text: `TX power set to ${node.txPowerDbm} dBm.` });
  } else {
    notes.push({ ok: false, text: `TX power is unverified for this node. It stays at ${s.txPowerDbm} dBm.` });
  }
  notes.push(fillSensitivity(s, node));
  state.nodeNotes[s.id] = notes;
  invalidateLinks(s.id);
  changed({ panel: true });

  const antennaBefore = s.antennaId;
  const note = await stockAntenna(node);
  if (site(s.id) !== s || s.nodeId !== node.id || s.antennaId !== antennaBefore) return;
  if (note.antennaId) s.antennaId = note.antennaId;
  notes.push(note);
  invalidateLinks(s.id);
  changed({ panel: ['sites', 'planner'].includes(state.tab) });
}

/** Make a site of a place the planner found, with the node that was assumed there. */
async function addSpot(spot, { device, presetId, heightM, gainDbi, txPowerDbm, lossDb }) {
  if (!allowPoint({ lat: spot.lat, lng: spot.lon }) || siteLimitReached()) return;
  const s = newWebSite(spot.lat, spot.lon, state.project.sites.length);
  s.modemPresetId = presetId;
  state.project.sites.push(s);
  state.selectedSite = s.id;
  if (device) await pickNode(s, device);
  Object.assign(s, { antennaHeightM: heightM, txPowerDbm, lineLossDb: lossDb, coax: null });
  const note = await stockAntenna({ stockAntennaGainDbi: gainDbi });
  if (note.antennaId) s.antennaId = note.antennaId;
  switchTab('sites');
  changed({ panel: true });
  refreshGroundElevations();
  if (!note.antennaId) toast(`Choose an antenna with about ${gainDbi} dBi for ${s.name}.`, 'error');
}

let omniGains = null;
async function stockAntenna(node) {
  const gain = node.stockAntennaGainDbi;
  if (!Number.isFinite(gain)) return { ok: false, text: 'Stock antenna gain is unverified. The antenna is unchanged.' };
  try {
    omniGains ??= await Promise.all(state.catalog
      .filter((a) => a.source === 'builtin' && (a.category === 'Omni' || a.category === 'Dipole'))
      .map(async (antenna) => {
        const pat = await call('antenna_pattern', { id: antenna.id, frequencyMhz: defaultFrequency(webConfig()) });
        return { antenna, gainDbi: pat.gain_dbi };
      }));
  } catch (e) {
    return { ok: false, text: `The antenna is unchanged: ${e.message}` };
  }
  const hit = closestOmni(omniGains, gain);
  if (!hit) return { ok: false, text: `No library antenna is within 0.5 dB of the ${gain} dBi stock antenna. The antenna is unchanged.` };
  return { ok: true, antennaId: hit.antenna.id, text: `Antenna set to ${hit.antenna.name}, the closest match to the ${gain} dBi stock antenna.` };
}

function linkBadge(id) {
  const st = state.linkStatus[id];
  if (!st) return '<span class="badge">not analyzed</span>';
  const r = state.linkReports[id];
  const m = Math.min(r.budgetAB.fadeMarginDb, r.budgetBA.fadeMarginDb);
  return `<span class="badge ${st}">${fmt(m, 1)} dB margin</span>`;
}

function renderLinksPanel(panel) {
  const p = state.project;
  const l = link(state.selectedLink);
  const siteOpts = (cur) => p.sites.map((s) => `<option value="${esc(s.id)}" ${s.id === cur ? 'selected' : ''}>${esc(s.name)}</option>`).join('');
  panel.innerHTML = `
    <h3>Links</h3>
    ${p.links.length ? p.links.map((x) => `
      <div class="list-item ${x.id === state.selectedLink ? 'selected' : ''}" data-id="${esc(x.id)}">
        <div class="grow"><div>${esc(x.name)}</div>
        <div class="sub">${fmt(x.frequencyMhz, webConfig() ? 3 : 0)} MHz · ${esc(site(x.siteA)?.name)} ↔ ${esc(site(x.siteB)?.name)}</div></div>
        ${linkBadge(x.id)}
      </div>`).join('') : '<p class="note">No links yet. Use <b>⟷ Add link</b> and click two sites.</p>'}
    <div class="btnrow">
      <button id="add-link">⟷ Add link</button>
      ${p.links.length ? '<button id="analyze-all">Analyze all</button>' : ''}
    </div>
    ${webConfig() ? countNote(p.links.length, webConfig().limits.maxLinks, 'links') : ''}
    ${l ? `
      <h3 style="margin-top:16px">Edit link</h3>
      <div class="card" id="link-form">
        ${row('Name', '<input type="text" data-bind="name">')}
        ${row('Site A', `<select data-bind="siteA">${siteOpts(l.siteA)}</select>`)}
        ${row('Site B', `<select data-bind="siteB">${siteOpts(l.siteB)}</select>`)}
        ${row('Frequency', num('frequencyMhz', '0.001', freqBounds()), 'MHz')}
        ${webConfig() ? limitNote(`Allowed: ${bandText(webConfig())}.`) : ''}
        ${row('Polarization', `<select data-bind="polarization">${opts([['vertical', 'Vertical'], ['horizontal', 'Horizontal']], l.polarization)}</select>`)}
        ${row('Antennas aimed at each other', '<input type="checkbox" data-bind="alignAntennas">')}
        ${webConfig() ? '' : `<h4>Microwave availability (used ≥ 3 GHz)</h4>
        ${row('ITU rain zone', `<select data-bind="rainZone">${opts(RAIN_ZONES.map((z) => [z, `Zone ${z}`]), l.rainZone)}</select>`)}
        ${row('Custom R<sub>0.01</sub> (blank = zone)', num('customR001', '1'), 'mm/h')}
        ${row('Refractivity gradient dN1', num('dn1', '1'), 'N/km')}
        ${row('Target availability', num('targetAvailabilityPct', '0.001'), '%')}`}
        <div class="btnrow">
          <button id="link-analyze" class="primary">Analyze path</button>
          <button id="link-delete" class="danger">Delete</button>
        </div>
      </div>` : ''}`;
  $$('.list-item', panel).forEach((el) => el.addEventListener('click', () => {
    state.selectedLink = el.dataset.id;
    renderPanel(); renderMap();
    if (state.linkReports[el.dataset.id]) openDrawer(state.linkReports[el.dataset.id]);
  }));
  $('#add-link', panel).addEventListener('click', () => setMode('addLink'));
  $('#analyze-all', panel)?.addEventListener('click', async () => {
    if (blockedByProblems()) return;
    for (const x of p.links) if (await analyzeLink(x.id, false) === false) break;
    renderPanel();
  });
  if (!l) return;
  bind($('#link-form', panel), l, (key) => {
    if (key === 'frequencyMhz') keepFrequencyInBand(l, panel);
    delete state.linkReports[l.id]; delete state.linkStatus[l.id];
    changed({ panel: key === 'name' || key === 'siteA' || key === 'siteB' });
  });
  $('#link-analyze', panel).addEventListener('click', () => analyzeLink(l.id, true));
  $('#link-delete', panel).addEventListener('click', () => {
    p.links = p.links.filter((x) => x.id !== l.id);
    state.selectedLink = null;
    closeDrawer();
    changed({ panel: true });
  });
}

/** Returns false when a login is needed first. */
async function analyzeLink(id, open) {
  if (blockedByProblems()) return;
  if (await needsLogin('Link analysis')) return false;
  if (!state.dataStatus) { toast('Fetch terrain data first (Project tab).', 'error'); return; }
  try {
    const r = await call('analyze_link', { project: state.project, linkId: id });
    state.linkReports[id] = r;
    const m = Math.min(r.budgetAB.fadeMarginDb, r.budgetBA.fadeMarginDb);
    const avail = r.microwave ? r.microwave.meetsTarget : true;
    state.linkStatus[id] = m >= 10 && avail ? 'good' : m >= 0 ? 'warn' : 'bad';
    renderMap();
    if (state.tab === 'links') renderPanel();
    if (open) openDrawer(r);
  } catch (e) {
    failed(link(id)?.name, e, 'Link analysis');
    if (e.loginRequired) return false;
  }
}

// --------------------------------------------------------------- drawer ----
const chart = new ProfileChart($('#profile-canvas'), $('#profile-tip'));
$('#drawer-close').addEventListener('click', closeDrawer);
function closeDrawer() { $('#drawer').classList.add('hidden'); }

/** LoRa SNR and margin for a link whose sites have a modem preset. */
function loraReport(r) {
  const l = link(r.linkId);
  const preset = (id) => state.nodeCatalog?.presets.find((p) => p.id === site(id)?.modemPresetId);
  const a = l && preset(l.siteA), b = l && preset(l.siteB);
  const p = a || b;
  if (!p) return '';
  if (a && b && (a.sf !== b.sf || a.bwKhz !== b.bwKhz)) {
    return `<h4>LoRa signal</h4><p class="note unverified">These sites use different modem presets (${esc(a.name)} and ${esc(b.name)}), so they cannot hear each other.</p>`;
  }
  const noise = { noiseRiseDb: TYPICAL_NOISE_RISE_DB };
  const ab = predictSignal(r.budgetAB.rxLevelDbm, p, noise), ba = predictSignal(r.budgetBA.rxLevelDbm, p, noise);
  if (!ab || !ba) return '';
  const words = { clear: '✓ Clear', marginal: '~ Marginal', noLink: '✕ No link' };
  const line = (k, f) => `<tr><td>${k}</td><td class="num">${f(ab)}</td><td class="num">${f(ba)}</td></tr>`;
  return `<h4>LoRa signal, ${esc(p.name)} (SF${esc(p.sf)}, ${esc(p.bwKhz)} kHz)</h4>
    <table class="kv" id="lora-report">
      <tr><td></td><td class="num">A → B</td><td class="num">B → A</td></tr>
      ${line('Predicted SNR', (s) => (s.snrCapped ? `over ${REPORTED_SNR_CAP_DB} dB` : `${fmt(s.snrDb)} dB`))}
      ${line('Minimum SNR', (s) => `${fmt(s.minSnrDb)} dB`)}
      ${line('SNR margin', (s) => `${fmt(s.snrMarginDb)} dB`)}
      ${line('Result', (s) => words[classify(s.snrMarginDb)])}
    </table>
    <p class="note">Assumes a ${NOISE_FIGURE_DB} dB noise figure and ${TYPICAL_NOISE_RISE_DB} dB of extra noise at both sites, about what gateways in Northwest Indiana report. Clear means 10 dB or more, a planning choice.${a && b ? '' : ' Only one site has a preset, so the other is assumed to match.'}</p>`;
}

function openDrawer(r) {
  showView('map');
  $('#drawer').classList.remove('hidden');
  $('#drawer-title').textContent = `Path profile — ${r.siteA.name} ↔ ${r.siteB.name} · ${fmt(r.distanceKm, 2)} km · ${fmt(r.frequencyMhz, 1)} MHz`;
  chart.setData(r);
  const L = r.loss;
  const b = (x) => `
    <tr><td>EIRP</td><td class="num">${fmt(x.eirpDbm)} dBm</td></tr>
    <tr><td>Rx antenna gain</td><td class="num">${fmt(x.rxGainDbi)} dBi</td></tr>
    <tr><td>Rx level</td><td class="num">${fmt(x.rxLevelDbm)} dBm</td></tr>
    <tr><td>Field strength</td><td class="num">${fmt(x.fieldDbuvm)} dBµV/m</td></tr>
    <tr class="total"><td>Fade margin</td><td class="num" style="color:${x.fadeMarginDb >= 10 ? 'var(--good)' : x.fadeMarginDb >= 0 ? 'var(--warn)' : 'var(--bad)'}">${fmt(x.fadeMarginDb)} dB</td></tr>`;
  const mw = r.microwave;
  $('#link-results').innerHTML = `
    <div class="stats">
      <div class="stat"><div class="k">Path loss (${esc(r.model)})</div><div class="v">${fmt(L.totalDb)} dB</div></div>
      <div class="stat"><div class="k">Worst F1 clearance</div><div class="v">${fmt(r.clearance.worstRatio * 100, 0)}%</div></div>
      <div class="stat"><div class="k">Margin A→B</div><div class="v">${fmt(r.budgetAB.fadeMarginDb)} dB</div></div>
      <div class="stat"><div class="k">Margin B→A</div><div class="v">${fmt(r.budgetBA.fadeMarginDb)} dB</div></div>
    </div>
    <h4>Geometry</h4>
    <table class="kv">
      <tr><td></td><td class="num">${esc(r.siteA.name)}</td><td class="num">${esc(r.siteB.name)}</td></tr>
      <tr><td>Ground</td><td class="num">${fmt(r.siteA.groundM)} m</td><td class="num">${fmt(r.siteB.groundM)} m</td></tr>
      <tr><td>Antenna AMSL</td><td class="num">${fmt(r.siteA.antennaAmslM)} m</td><td class="num">${fmt(r.siteB.antennaAmslM)} m</td></tr>
      <tr><td>Azimuth</td><td class="num">${fmt(r.siteA.azimuthDeg, 2)}°</td><td class="num">${fmt(r.siteB.azimuthDeg, 2)}°</td></tr>
      <tr><td>Elevation angle</td><td class="num">${fmt(r.siteA.elevationDeg, 2)}°</td><td class="num">${fmt(r.siteB.elevationDeg, 2)}°</td></tr>
      <tr><td>Antenna gain to path</td><td class="num">${fmt(r.siteA.antennaGainDbi)} dBi</td><td class="num">${fmt(r.siteB.antennaGainDbi)} dBi</td></tr>
    </table>
    <h4>Path loss</h4>
    <table class="kv">
      <tr><td>Free space</td><td class="num">${fmt(L.fsplDb)} dB</td></tr>
      ${L.itmDb != null ? `<tr><td>Longley-Rice (ITM)${L.itmMode ? ` · ${esc(L.itmMode)}` : ''}</td><td class="num">${fmt(L.itmDb)} dB</td></tr>` : ''}
      ${L.diffractionDb != null ? `<tr><td>Diffraction (P.526 Δ-Bullington)</td><td class="num">${fmt(L.diffractionDb)} dB</td></tr>` : ''}
      <tr><td>Atmospheric gases (P.676)</td><td class="num">${fmt(L.gasDb, 2)} dB</td></tr>
      ${L.clutterDb ? `<tr><td>Tree and building loss (P.2108, P.833)</td><td class="num">${fmt(L.clutterDb)} dB</td></tr>` : ''}
      <tr class="total"><td>Total used</td><td class="num">${fmt(L.totalDb)} dB</td></tr>
    </table>
    <h4>Link budget A → B</h4><table class="kv">${b(r.budgetAB)}</table>
    <h4>Link budget B → A</h4><table class="kv">${b(r.budgetBA)}</table>
    ${webConfig() ? loraReport(r) : ''}
    ${mw ? `
      <h4>Microwave availability (ITU-R P.530)</h4>
      <table class="kv">
        <tr><td>Rain rate R<sub>0.01</sub></td><td class="num">${fmt(mw.r001, 0)} mm/h</td></tr>
        <tr><td>Rain fade exceeded 0.01%</td><td class="num">${fmt(mw.rainAtten001Db)} dB</td></tr>
        <tr><td>Multipath unavailability</td><td class="num">${mw.multipathUnavailPct.toExponential(2)} %</td></tr>
        <tr><td>Rain unavailability</td><td class="num">${mw.rainUnavailPct.toExponential(2)} %</td></tr>
        <tr class="total"><td>Availability</td><td class="num" style="color:${mw.meetsTarget ? 'var(--good)' : 'var(--bad)'}">${mw.availabilityPct.toFixed(5)} %</td></tr>
        <tr><td>Outage</td><td class="num">${fmt(mw.outageMinPerYear, 1)} min/yr</td></tr>
      </table>` : ''}
    ${(r.warnings || []).length ? `<h4>Notes</h4>${r.warnings.map((w) => `<p class="note">⚠ ${esc(w)}</p>`).join('')}` : ''}`;
}

// ------------------------------------------------------------- coverage ----
function renderCoveragePanel(panel) {
  const p = state.project;
  const c = p.coverage;
  if (!c.siteId && p.sites.length) c.siteId = p.sites[0].id;
  const units = { rxDbm: 'dBm', fieldDbuvm: 'dBµV/m', pathLossDb: 'dB' };
  const res = state.coverageResult;
  const cfg = webConfig();
  const lim = cfg?.limits || {};
  panel.innerHTML = `
    <h3>Area coverage</h3>
    ${networkPlanner() ? '<div class="btnrow"><button id="cov-network">Map all known nodes together</button></div>' : ''}
    ${p.sites.length ? '' : '<p class="note">Add a site first.</p>'}
    <div class="card" id="cov-form">
      ${row('Transmitting site', `<select data-bind="siteId">${p.sites.map((s) => `<option value="${esc(s.id)}">${esc(s.name)}</option>`).join('')}</select>`)}
      ${row('Frequency', num('frequencyMhz', '0.001', freqBounds()), 'MHz')}
      ${cfg ? limitNote(`Allowed: ${bandText(cfg)}.`) : ''}
      ${row('Polarization', `<select data-bind="polarization">${opts([['vertical', 'Vertical'], ['horizontal', 'Horizontal']], c.polarization)}</select>`)}
      <h4>Receiver</h4>
      ${row('Height above ground', num('rxHeightM', '0.5'), 'm')}
      ${row('Antenna gain', num('rxGainDbi', '0.5'), 'dBi')}
      ${row('Line loss', num('rxLineLossDb', '0.1'), 'dB')}
      <h4>Calculation</h4>
      ${row('Grid resolution', num('resolutionM', cfg ? 'any' : '1', lim.minResolutionM != null ? `min="${esc(lim.minResolutionM)}"` : ''), 'm')}
      ${row('Max radius', num('maxRadiusKm', cfg ? 'any' : '0.5', lim.maxRadiusKm != null ? `max="${esc(lim.maxRadiusKm)}"` : ''), 'km')}
      ${lim.minResolutionM != null || lim.maxRadiusKm != null ? limitNote([
        lim.minResolutionM != null ? `Finest grid on this site: ${esc(lim.minResolutionM)} m.` : '',
        lim.maxRadiusKm != null ? `Largest radius: ${esc(lim.maxRadiusKm)} km.` : ''].join(' ')) : ''}
      ${row('Display', `<select data-bind="output">${opts([['rxDbm', 'Received level (dBm)'], ['fieldDbuvm', 'Field strength (dBµV/m)'], ['pathLossDb', 'Path loss (dB)']], c.output)}</select>`)}
      <h4>Legend (${units[c.output]})</h4>
      <div id="legend-edit">${c.legend.map((e, i) => `
        <div class="row"><input type="color" value="${esc(e.color)}" data-li="${i}" data-f="color" style="flex:0 0 40px">
        <input type="number" step="1" value="${esc(e.value)}" data-li="${i}" data-f="value">
        <button class="small" data-del="${i}">✕</button></div>`).join('')}</div>
      <div class="btnrow">
        <button class="small" id="legend-add">+ Level</button>
        <button class="small" id="legend-reset">Reset</button>
      </div>
      <div class="btnrow">
        <button id="run-coverage" class="primary" ${p.sites.length ? '' : 'disabled'}>▶ Run coverage</button>
        ${res ? '<button id="clear-coverage">Clear</button>' : ''}
      </div>
    </div>
    ${res ? `
      <h3>Result</h3>
      <div class="stats">
        <div class="stat"><div class="k">Grid</div><div class="v">${res.width} × ${res.height}</div></div>
        <div class="stat"><div class="k">Compute time</div><div class="v">${fmt(res.computeMs / 1000, 1)} s</div></div>
        <div class="stat"><div class="k">Area above lowest level</div><div class="v">${fmt(res.coveredPct, 1)}%</div></div>
        <div class="stat"><div class="k">Model</div><div class="v" style="font-size:12px">${esc(res.model)}</div></div>
      </div>` : ''}
    <p class="note">Coverage is computed point-to-point (terrain profile from the site to every grid cell), within
    the study polygon when one is drawn, otherwise within the max radius. Hover the map to read values.</p>`;
  const form = $('#cov-form', panel);
  bind(form, c, (key) => {
    if (key === 'frequencyMhz') keepFrequencyInBand(c, form);
    if (key === 'maxRadiusKm' && lim.maxRadiusKm != null) {
      keepInRange(c, key, null, lim.maxRadiusKm, lim.maxRadiusKm, 'km');
      $('[data-bind="maxRadiusKm"]', form).value = c.maxRadiusKm;
    }
    if (key === 'resolutionM' && lim.minResolutionM != null) {
      keepInRange(c, key, lim.minResolutionM, null, lim.minResolutionM, 'm');
      $('[data-bind="resolutionM"]', form).value = c.resolutionM;
    }
    if (key === 'output') { c.legend = legendFor(c.output); changed({ map: false, panel: true }); return; }
    changed({ map: false });
  });
  $$('#legend-edit [data-li]', panel).forEach((el) => el.addEventListener('change', () => {
    const e = c.legend[+el.dataset.li];
    e[el.dataset.f] = el.dataset.f === 'value' ? parseFloat(el.value) : el.value;
    changed({ map: false });
  }));
  $$('#legend-edit [data-del]', panel).forEach((el) => el.addEventListener('click', () => {
    c.legend.splice(+el.dataset.del, 1); changed({ map: false, panel: true });
  }));
  $('#legend-add', panel).addEventListener('click', () => {
    const last = c.legend[c.legend.length - 1];
    c.legend.push({ value: last ? last.value + (c.output === 'pathLossDb' ? 10 : -10) : -100, color: '#888888' });
    changed({ map: false, panel: true });
  });
  $('#legend-reset', panel).addEventListener('click', () => { c.legend = legendFor(c.output); changed({ map: false, panel: true }); });
  $('#run-coverage', panel).addEventListener('click', runCoverage);
  $('#cov-network', panel)?.addEventListener('click', () => planner.openNetwork());
  $('#clear-coverage', panel)?.addEventListener('click', () => { clearCoverage(); renderPanel(); });
}

const networkPlanner = () => planner != null && webConfig()?.limits?.maxPlannerKm != null;

function clearCoverage() {
  state.coverageResult = null;
  mapView.clearCoverage();
  renderLegend();
  planner?.coverageChanged();
}

function showCoverage(r) {
  state.coverageResult = r;
  showView('map');
  mapView.showCoverage(r.imageDataUrl, r.bounds, $('#ov-opacity').value / 100);
  $('#ov-coverage').checked = true;
  renderLegend();
  planner?.coverageChanged();
}

function legendFor(output) {
  return webConfig() && output === 'rxDbm' ? newWebProject(webConfig()).coverage.legend : defaultLegend(output);
}

async function runCoverage() {
  if (blockedByProblems() || await needsLogin('Coverage')) return;
  if (!state.dataStatus) { toast('Fetch terrain data first (Project tab).', 'error'); return; }
  busy('Computing coverage');
  try {
    const r = await call('run_coverage', { project: state.project });
    showCoverage(r);
    toast(`Coverage done in ${(r.computeMs / 1000).toFixed(1)} s`, 'ok');
  } catch (e) {
    failed('Coverage failed', e, 'Coverage');
  } finally {
    unbusy();
    if (state.tab === 'coverage') renderPanel();
  }
}

const compareLegend = (c) => [[c.addedColor, 'Added by your sites'], [c.coveredColor, 'Covered already'], [c.uncoveredColor, 'Not covered']]
  .map(([color, label]) => `<div class="lg-row"><span class="sw" style="background:${esc(color)}"></span>${label}</div>`).join('');

function renderLegend() {
  const el = $('#legend');
  const r = state.coverageResult;
  if (!r) { el.classList.add('hidden'); return; }
  el.classList.remove('hidden');
  if (r.spots) {
    const line = (color, text) => `<div class="lg-row"><span class="sw" style="background:${esc(color)}"></span>${text}</div>`;
    el.innerHTML = '<b>Best spots</b>' + line(r.coveredColor, 'Covered now') + r.spots.map((s, i) => line(r.colors[i], `Added by spot ${i + 1}`)).join('');
    return;
  }
  const higherIsBetter = r.output !== 'pathLossDb';
  el.innerHTML = `<b>${r.network ? `${esc(r.network.used)} nodes combined` : esc(site(r.siteId)?.name || '')}</b> · ${fmt(r.frequencyMhz, 1)} MHz<br>` +
    (r.compare ? compareLegend(r.compare) : r.legend.map((e) => `<div class="lg-row"><span class="sw" style="background:${esc(e.color)}"></span>${higherIsBetter ? '≥' : '≤'} ${esc(e.value)} ${esc(r.unit)}</div>`).join(''));
}

// ------------------------------------------------------------- antennas ----
function renderAntennasPanel(panel) {
  const prev = state.antennaPreview;
  if (!prev.id && state.catalog.length) prev.id = state.catalog[0].id;
  const cats = [...new Set(state.catalog.map((a) => a.category))];
  const filter = prev.filter || '';
  const list = state.catalog.filter((a) => !filter || a.category === filter);
  const sel = state.catalog.find((a) => a.id === prev.id);
  panel.innerHTML = `
    <h3>Antenna library</h3>
    <div class="row"><label>Category</label><select id="ant-filter"><option value="">All (${state.catalog.length})</option>${cats.map((c) => `<option ${c === filter ? 'selected' : ''}>${esc(c)}</option>`).join('')}</select></div>
    <div style="max-height:260px; overflow-y:auto; margin-bottom:10px">
      ${list.map((a) => `<div class="list-item ${a.id === prev.id ? 'selected' : ''}" data-id="${esc(a.id)}">
        <div class="grow"><div>${esc(a.name)}</div><div class="sub">${esc(a.category)} · ${fmt(a.minMhz, 0)}–${fmt(a.maxMhz, 0)} MHz${a.source === 'user' ? ' · imported' : ''}</div></div></div>`).join('')}
    </div>
    <div class="btnrow"><button id="ant-import">Import MSI / Planet file…</button></div>
    ${sel ? `
      <h3 style="margin-top:14px">${esc(sel.name)}</h3>
      <div class="card">
        ${row('Preview frequency', `<input type="number" id="ant-freq" value="${prev.freq}" step="${webConfig() ? 'any' : '1'}" ${freqBounds()}>`, 'MHz')}
        <canvas class="polar" id="ant-polar"></canvas>
        <table class="kv" id="ant-info" style="margin-top:8px"></table>
        ${sel.notes ? `<p class="note">${esc(sel.notes)}</p>` : ''}
        ${state.selectedSite ? `<div class="btnrow"><button id="ant-assign">Use on ${esc(site(state.selectedSite)?.name)}</button></div>` : ''}
      </div>` : ''}`;
  $('#ant-filter', panel).addEventListener('change', (e) => { prev.filter = e.target.value; renderPanel(); });
  $$('.list-item', panel).forEach((el) => el.addEventListener('click', () => {
    prev.id = el.dataset.id;
    const a = state.catalog.find((x) => x.id === prev.id);
    if (a && (prev.freq < a.minMhz || prev.freq > a.maxMhz) && !webConfig()) prev.freq = Math.round(Math.sqrt(a.minMhz * a.maxMhz));
    renderPanel();
  }));
  $('#ant-import', panel).addEventListener('click', importAntenna);
  $('#ant-assign', panel)?.addEventListener('click', () => {
    const s = site(state.selectedSite); s.antennaId = prev.id; invalidateLinks(s.id); changed(); toast(`Antenna assigned to ${s.name}`, 'ok');
  });
  if (!sel) return;
  $('#ant-freq', panel).addEventListener('change', (e) => {
    const f = parseFloat(e.target.value) || prev.freq;
    if (webConfig() && !inBand(f, webConfig())) {
      toast(`This site covers ${bandText(webConfig())} only.`, 'error');
      e.target.value = prev.freq;
      return;
    }
    prev.freq = f;
    loadPattern();
  });
  loadPattern();
}

async function loadPattern() {
  const prev = state.antennaPreview;
  if (!hasBackend()) return;
  try {
    const pat = await call('antenna_pattern', { id: prev.id, frequencyMhz: prev.freq });
    const canvas = $('#ant-polar');
    if (!canvas) return;
    drawPolar(canvas, pat);
    $('#ant-info').innerHTML = `
      <tr><td>Gain</td><td class="num">${fmt(pat.gain_dbi, 1)} dBi</td></tr>
      <tr><td>H beamwidth</td><td class="num">${fmt(pat.h_beamwidth_deg, 1)}°</td></tr>
      <tr><td>V beamwidth</td><td class="num">${fmt(pat.v_beamwidth_deg, 1)}°</td></tr>
      <tr><td>Front-to-back</td><td class="num">${fmt(pat.front_to_back_db, 1)} dB</td></tr>
      ${pat.electrical_tilt_deg ? `<tr><td>Electrical tilt</td><td class="num">${fmt(pat.electrical_tilt_deg, 1)}°</td></tr>` : ''}`;
  } catch (e) { toast(e.message, 'error'); }
}

async function importAntenna() {
  try {
    let args;
    if (webConfig()) {
      if (await needsLogin('Importing an antenna')) return;
      const file = await pickTextFile('.msi,.pln,.txt,.ant', 1_000_000);
      if (!file) return;
      args = { fileName: file.name, text: file.text };
    } else {
      const path = await openFileDialog({ multiple: false, filters: [{ name: 'Antenna patterns', extensions: ['msi', 'pln', 'txt', 'ant'] }] });
      if (!path) return;
      args = { path };
    }
    const spec = await call('import_antenna', args);
    await loadCatalog();
    state.antennaPreview.id = spec.id;
    toast(`Imported ${spec.name}`, 'ok');
    renderPanel();
  } catch (e) { failed('Import failed', e, 'Importing an antenna'); }
}

async function loadCatalog() {
  if (!hasBackend()) return;
  try { state.catalog = await call('antenna_catalog'); } catch (e) { toast(e.message, 'error'); }
  const cfg = webConfig();
  if (cfg) state.catalog = state.catalog.filter((a) => overlapsBand(a.minMhz, a.maxMhz, cfg));
}

// ---------------------------------------------------------- environment ----
function renderEnvironmentPanel(panel) {
  const env = state.project.env;
  panel.innerHTML = `
    <h3>Propagation model</h3>
    <div class="card" id="env-form">
      ${row('Model', `<select data-bind="model">${opts([
        ['auto', webConfig() ? 'Auto (Longley-Rice ITM)' : 'Auto (ITM; microwave method for links ≥ 3 GHz)'],
        ['itm', 'Longley-Rice ITM'],
        ['microwave', 'Free space + P.526 diffraction'],
      ], env.model)}</select>`)}
      ${row('Climate', `<select data-bind="climate">${opts(CLIMATES, env.climate)}</select>`)}
      ${row('Surface refractivity N₀', num('n0', '1'), 'N')}
      ${row('k-factor (profile display, diffraction)', num('kFactor', '0.01'))}
      ${row('Ground', `<select data-bind="ground">${opts(Object.entries(GROUNDS).map(([k, v]) => [k, v[0]]), env.ground)}</select>`)}
      ${row('Permittivity ε', num('epsilon', '0.1', env.ground !== 'custom' ? 'disabled' : ''))}
      ${row('Conductivity σ', num('sigma', '0.001', env.ground !== 'custom' ? 'disabled' : ''), 'S/m')}
      <h4>Reliability (ITM)</h4>
      ${row('Variability mode', `<select data-bind="variability">${opts([['singleMessage', 'Single message'], ['accidental', 'Accidental'], ['mobile', 'Mobile'], ['broadcast', 'Broadcast']], env.variability)}</select>`)}
      ${row('Time', num('timePct', '1'), '%')}
      ${row('Location', num('locationPct', '1'), '%')}
      ${row('Situation (confidence)', num('situationPct', '1'), '%')}
      <h4>Clutter</h4>
      ${row('Terminal clutter loss (ITU-R P.2108)', '<input type="checkbox" data-bind="terminalClutterLoss">')}
      <p class="note">Heights (m) added on top of bare-earth terrain along the path, by NLCD class. Defaults are representative; tune for your region.</p>
      <div class="clutter-grid">${NLCD_CLASSES.map(([code, name, color]) => `
        <span class="dot" style="background:${color}"></span><span>${code} ${esc(name)}</span>
        <input type="number" step="0.5" data-bind="clutterHeights.${code}">`).join('')}</div>
      <div class="btnrow"><button class="small" id="clutter-reset">Reset clutter heights</button></div>
    </div>`;
  bind($('#env-form', panel), env, (key, v) => {
    if (key === 'ground' && v !== 'custom') { env.epsilon = GROUNDS[v][1]; env.sigma = GROUNDS[v][2]; }
    invalidateLinks();
    changed({ map: false, panel: key === 'ground' });
  });
  $('#clutter-reset', panel).addEventListener('click', () => { env.clutterHeights = { ...DEFAULT_CLUTTER_HEIGHTS }; changed({ map: false, panel: true }); });
}

// ------------------------------------------------------- file handling ----
async function saveProject() {
  if (webConfig()) {
    downloadText(projectFileName(state.project), projectToText(state.project));
    return;
  }
  try {
    let path = state.projectPath;
    if (!path) path = await saveFileDialog({ defaultPath: `${state.project.name}.pathless.json`, filters: [{ name: 'PathLess project', extensions: ['json'] }] });
    if (!path) return;
    await call('save_project', { path, project: state.project });
    state.projectPath = path;
    toast('Project saved', 'ok');
  } catch (e) { toast(`Save failed: ${e.message}`, 'error'); }
}

async function openProject() {
  try {
    if (webConfig()) { await openProjectFile(); return; }
    const path = await openFileDialog({ multiple: false, filters: [{ name: 'PathLess project', extensions: ['json'] }] });
    if (!path) return;
    const p = await call('load_project', { path });
    resetProject(migrate(p));
    state.projectPath = path;
    const pts = [...state.project.area, ...state.project.sites.map((s) => [s.lon, s.lat])];
    mapView.fitTo(pts);
    toast('Project opened — fetch data to analyze', 'ok');
  } catch (e) { toast(`Open failed: ${e.message}`, 'error'); }
}

async function openProjectFile() {
  const file = await pickTextFile('.json,application/json', 5_000_000);
  if (!file) return;
  let raw;
  try { raw = JSON.parse(file.text); } catch { throw new Error('this file is not valid JSON'); }
  showOpened(cleanProject(raw, webConfig()));
}

function showOpened({ project, dropped }) {
  resetProject(project);
  mapView.fitTo([...project.area, ...project.sites.map((s) => [s.lon, s.lat])]);
  if (dropped) toast(`${dropped} site or link entries were unusable and were left out.`, 'error');
  if (projectProblems(project, webConfig()).length) toast('Project opened, but some settings are not allowed here. See the top of the sidebar.', 'error');
  else toast('Project opened. Fetch data to analyze it.', 'ok');
}

// --------------------------------------------------------- share links ----
let shareBox = null;
function shareDialog(html) {
  if (!shareBox) {
    shareBox = document.createElement('dialog');
    shareBox.id = 'share-box';
    shareBox.className = 'box';
    shareBox.setAttribute('aria-labelledby', 'share-title');
    document.body.append(shareBox);
  }
  shareBox.innerHTML = html;
  $('[data-close]', shareBox)?.addEventListener('click', () => shareBox.close());
  if (!shareBox.open) shareBox.showModal();
  return shareBox;
}

async function shareProject() {
  let url = null;
  let problem = 'This project is too large for a link.';
  try { url = await makeLink(projectToText(state.project, 0), location.origin + location.pathname); } catch { problem = 'This browser cannot make project links.'; }
  const imported = state.project.sites.some((s) => state.catalog.some((a) => a.id === s.antennaId && a.source === 'user'));
  const box = shareDialog(`
    <h2 id="share-title">Share this project</h2>
    ${url ? '' : `<p>${problem} Download it as a file and send that instead.</p>`}
    <p class="unverified"><b>Anyone with the ${url ? 'link' : 'file'} sees the exact site locations</b>, along with every name and setting in the project.</p>
    ${url ? `<p>The project is inside the link itself. It is not stored on or sent to this site's server, so a link cannot be taken back, and later changes need a new link.</p>
      <input type="text" id="share-url" readonly aria-label="Project link">
      ${url.length > LONG_LINK_CHARS ? `<p class="note">This link is ${url.length} characters long. Some chat apps cut or refuse messages that long. If so, send the file.</p>` : ''}` : ''}
    ${imported ? '<p class="note">An imported antenna pattern is not included. The other person has to import it too.</p>' : ''}
    <div class="btnrow">
      ${url ? '<button class="primary" id="share-copy">Copy link</button>' : ''}
      <button id="share-file" ${url ? '' : 'class="primary"'}>Download file</button>
      <button data-close>Close</button>
    </div>`);
  $('#share-file', box).addEventListener('click', saveProject);
  if (!url) return;
  const field = $('#share-url', box);
  field.value = url;
  field.addEventListener('focus', () => field.select());
  $('#share-copy', box).addEventListener('click', async (e) => {
    try {
      await navigator.clipboard.writeText(url);
      e.target.textContent = 'Copied';
    } catch {
      field.focus();
      e.target.textContent = 'Press Ctrl+C or Cmd+C';
    }
  });
}

const contents = (p) => `${p.sites.length} site${p.sites.length === 1 ? '' : 's'}, ${p.links.length} link${p.links.length === 1 ? '' : 's'}`;

/** Open the project in the address, if there is one, asking first when it would replace work. */
async function openSharedProject() {
  const { hash } = location;
  if (!hasSharedProject(hash)) return;
  if (!$('#busy').classList.contains('hidden')) {
    toast('Wait for the current run to finish, then open the link again.', 'error');
    return;
  }
  // Clearing the address stops a reload from opening the link over later edits.
  const finish = () => { if (location.hash === hash) history.replaceState(history.state, '', location.pathname + location.search); };
  let opened;
  try { opened = cleanProject(await readLink(hash), webConfig()); } catch (e) {
    finish();
    toast(`The shared project was not opened: ${e.message}.`, 'error');
    return;
  }
  if (location.hash !== hash) return; // a newer link came in meanwhile
  const text = (p) => projectToText(cleanProject(p, webConfig()).project);
  const mine = text(state.project);
  if (mine === text(opened.project)) { finish(); return; }
  if (mine === text(newWebProject(webConfig()))) {
    finish();
    showOpened(opened);
    return;
  }
  askReplace({ title: 'Open the shared project?', from: 'This link holds', opened, replace: () => showOpened(opened) })
    .addEventListener('close', finish, { once: true });
}

/** Ask before an opened project replaces the one that is open. Returns the dialog. */
function askReplace({ title, from, opened, replace }) {
  const name = (p) => esc(plainText(p.name) ?? 'Untitled project');
  const box = shareDialog(`
    <h2 id="share-title">${esc(title)}</h2>
    <p>${esc(from)} <b>${name(opened.project)}</b> (${contents(opened.project)}).</p>
    <p>Opening it replaces the project you have open now, <b>${name(state.project)}</b> (${contents(state.project)}).</p>
    <div class="btnrow">
      <button class="primary" id="shared-keep" autofocus>Keep mine</button>
      <button id="shared-save">Download mine</button>
      <button id="shared-open" class="danger">Replace mine</button>
    </div>`);
  $('#shared-keep', box).addEventListener('click', () => box.close());
  $('#shared-save', box).addEventListener('click', saveProject);
  $('#shared-open', box).addEventListener('click', () => { box.close(); replace(); });
  return box;
}

function renameProject(name) {
  state.project.name = name;
  $('#project-name').value = name;
  autosave();
}

/** Sites whose antenna was imported here, and sites whose antenna is not loaded at all. */
function untravelledAntennas() {
  const source = (s) => state.catalog.find((a) => a.id === s.antennaId)?.source;
  const own = state.catalog.length ? state.project.sites.filter((s) => s.antennaId) : [];
  return { imported: own.filter((s) => source(s) === 'user'), missing: own.filter((s) => !source(s)) };
}

function resetProject(p) {
  state.project = p;
  state.projectPath = null;
  state.selectedSite = state.selectedLink = null;
  state.linkReports = {}; state.linkStatus = {};
  state.plan = null;
  state.coverageResult = null;
  state.nodeNotes = {};
  planner?.reset();
  mapView.clearCoverage();
  renderLegend();
  closeDrawer();
  $('#project-name').value = p.name;
  changed({ panel: true });
}

// ----------------------------------------------------------------- init ----
function initChrome() {
  const bm = $('#basemap');
  bm.innerHTML = Object.entries(BASEMAPS).map(([k, b]) => `<option value="${k}">${b.name}</option>`).join('');
  bm.addEventListener('change', () => mapView.setBasemap(bm.value));
  $('#ov-hillshade').addEventListener('change', (e) => mapView.setOverlay('hillshade', e.target.checked));
  $('#ov-nlcd').addEventListener('change', (e) => mapView.setOverlay('nlcd', e.target.checked));
  $('#ov-coverage').addEventListener('change', (e) => mapView.setOverlay('coverage', e.target.checked));
  $('#ov-opacity').addEventListener('input', (e) => mapView.setCoverageOpacity(e.target.value / 100));
  $$('#toolbar [data-mode]').forEach((b) => b.addEventListener('click', () => setMode(b.dataset.mode)));
  $$('#tabs button').forEach((b) => b.addEventListener('click', () => switchTab(b.dataset.tab)));
  $('#hint-undo').addEventListener('click', () => mapView.undoDraftPoint());
  $('#hint-done').addEventListener('click', () => { if (!mapView.finishDraft()) toast('An area needs at least three points.', 'error'); });
  $('#hint-cancel').addEventListener('click', () => setMode('none'));
  $('#btn-fetch').addEventListener('click', fetchData);
  $('#btn-save').addEventListener('click', saveProject);
  $('#btn-open').addEventListener('click', openProject);
  $('#btn-new').addEventListener('click', () => { if (confirm('Start a new project? Unsaved changes will be lost.')) resetProject(webConfig() ? newWebProject(webConfig()) : newProject()); });
  $('#project-name').value = state.project.name;
  $('#project-name').addEventListener('change', (e) => { state.project.name = e.target.value; autosave(); });
  window.addEventListener('keydown', (e) => {
    if (e.target.matches('input, select, textarea')) return;
    if (e.key === 'Escape') setMode('none');
    if (state.mode === 'drawArea' && e.key === 'Enter') mapView.finishDraft();
    if (state.mode === 'drawArea' && e.key === 'Backspace') { e.preventDefault(); mapView.undoDraftPoint(); }
  });
}

/** Set up login. False when the sign-in screen is up and nothing else should start. */
function initLogin(cfg) {
  let started = false;
  login = createLogin({
    auth: () => cfg.auth,
    refresh: refreshAuth,
    logout: () => call('logout'),
    toast,
    header: $('#account'),
    autosaved: autosave,
    work: () => (started ? { project: state.project, tab: state.tab } : null),
    userChanged: () => { saved?.userChanged(); reports?.userChanged(); },
  });
  listen('login-required', login.ended);
  login.renderHeader();
  started = !login.screen();
  return started;
}

/** The project carried through a login, or null. */
function keptProject(kept, cfg) {
  try { return cleanStored(kept.project, cfg); } catch { return null; }
}

async function initWeb(cfg) {
  document.body.classList.add('web');
  const kept = login.takeKept();
  state.project = keptProject(kept, cfg) || loadAutosave() || newWebProject(cfg);
  if (cfg.reports !== true) for (const el of ['#btn-report', '#tabs [data-tab=report]']) $(el).remove();
  if (cfg.ducting !== true) $('#tabs [data-tab=ducting]').remove();
  if ($(`#tabs [data-tab="${CSS.escape(String(kept.tab))}"]`)) state.tab = kept.tab;
  login.showOutcome();
  state.antennaPreview.freq = defaultFrequency(cfg);
  const note = $('#web-note');
  const region = serviceRegion(cfg);
  note.innerHTML = `This site is for <b>900 MHz ISM</b> mesh planning${region ? ` in <b>${esc(region.name)}</b>` : ''}. Frequencies are limited to ${esc(bandText(cfg))}.`;
  if (region) mapView.setRegion(region);
  note.classList.remove('hidden');
  renderProblems();
  try {
    const raw = await call('node_catalog');
    if (Array.isArray(raw?.nodes)) state.nodeCatalog = bandCatalog(raw, cfg);
  } catch { /* the site panel says the catalog is missing */ }
  planner = createPlanner({
    cfg, call, busy, unbusy, toast, bind, row, num, opts, keepInRange, mapView,
    defaultFrequency: defaultFrequency(cfg),
    project: () => state.project,
    presets: () => state.nodeCatalog?.presets || [],
    devices: () => state.nodeCatalog,
    pickDevice: (id, node) => pickNode(site(id), node),
    deviceNotes: (id) => state.nodeNotes[id] || [],
    blocked: blockedByProblems,
    needsLogin,
    failed,
    open: () => switchTab('planner'),
    rxLegend: () => (state.project.coverage.output === 'rxDbm' ? state.project.coverage.legend : legendFor('rxDbm')),
    showCoverage,
    clearCoverage,
    coverage: () => state.coverageResult,
    addSpot,
    afterRun: async () => {
      if (state.tab === 'planner') renderPanel();
      try { state.dataStatus = await call('data_status'); } catch { /* keep what is known */ }
    },
  });
  // Servers without saved plans do not send this limit.
  if (cfg.limits.maxPlanKb != null) {
    saved = createSavedPlans({
      cfg, call, toast, failed, showOpened, askReplace,
      dialog: shareDialog,
      project: () => state.project,
      rename: renameProject,
      keep: autosave,
      signIn: login.signIn,
      antennas: untravelledAntennas,
    });
  }
  if (cfg.reports === true) {
    reports = createReports({
      cfg, call, toast, failed, busy, unbusy, bind, row, num, opts, keepInRange, mapView, allowPoint,
      dialog: shareDialog,
      catalog: () => state.nodeCatalog,
      defaultFrequency: defaultFrequency(cfg),
      signIn: login.signIn,
      pick: () => { if (state.mode !== 'report') setMode('report'); else showView('map'); },
      open: () => switchTab('report'),
    });
    for (const el of ['#btn-report', '#tabs [data-tab=report]']) $(el).classList.remove('hidden');
    $('#btn-report').addEventListener('click', reports.start);
  }
  if (cfg.ducting === true) {
    ducting = createDucting({
      mapView, call, toast, allowPoint, layerBox: $('#ducting-layer'), bar: $('#duct-bar'),
      pick: () => { if (state.mode !== 'ducting') setMode('ducting'); else showView('map'); },
      open: () => switchTab('ducting'),
    });
    $('#tabs [data-tab=ducting]').classList.remove('hidden');
  }
  // Servers without the planner commands do not send this limit.
  if (cfg.limits.maxPlannerKm != null) $('#tabs [data-tab=planner]').classList.remove('hidden');
  $('#btn-share').classList.remove('hidden');
  $('#btn-share').addEventListener('click', shareProject);
}

async function init() {
  await connect();
  if (webConfig()) {
    if (!initLogin(webConfig())) return;
    await initWeb(webConfig());
  }
  initChrome();
  await loadCatalog();
  if (hasBackend()) {
    try { state.dataStatus = await call('data_status'); } catch { state.dataStatus = null; }
  } else {
    toast('Running without the PathLess backend — UI preview only.', 'error');
  }
  if (webConfig()) switchTab(state.tab); else renderPanel();
  initPhone();
  refreshGroundElevations();
  await mapView.ready;
  renderMap();
  const pts = [...state.project.area, ...state.project.sites.map((s) => [s.lon, s.lat])];
  if (pts.length) mapView.fitTo(pts);
  if (webConfig()) {
    initNodeLayers({ mapView, box: $('#node-layers'), call, idle: () => state.mode === 'none', addAsSite: addNodeAsSite, cover: coverFromNode, report: reports?.about })
      .finally(() => { if (webConfig().towers) initTowers({ mapView, box: $('#tower-layer'), call, idle: () => state.mode === 'none', addAsSite: addTowerAsSite }); });
    window.addEventListener('hashchange', openSharedProject);
    openSharedProject();
  }
}

init();
