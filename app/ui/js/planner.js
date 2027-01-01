// Planner tab (web mode): which known nodes a site would reach, how the
// project's own sites link up, what all known nodes cover together, and where a
// new node would help most. The server does the radio work.

import { esc, fmt } from './html.js';
import { nodeListHtml } from './nodes.js';
import { showView } from './phone.js';
import { NETWORKS, AGE_CHOICES, plainText } from './layers.js';
import { NOISE_FIGURE_DB, REPORTED_SNR_CAP_DB, CLEAR_MARGIN_DB, TYPICAL_NOISE_RISE_DB, predictSignal } from './lora.js';

const CLASSES = {
  clear: { label: 'Clear', mark: '✓', color: '#1a9850', width: 3.5, dash: null },
  marginal: { label: 'Marginal', mark: '~', color: '#e08a00', width: 3.5, dash: [2.5, 1.5] },
  noLink: { label: 'No link', mark: '✕', color: '#c62f2f', width: 2, dash: [0.6, 2.6] },
};
export const SKIP_REASONS = {
  tooFar: 'farther than the range',
  tooClose: 'at the same spot',
  outsideTerrain: 'outside the loaded terrain',
  noElevation: 'no elevation data there',
  invalidData: 'unusable position or radio values',
  overLimit: 'over the number checked in one run',
  failed: 'the calculation failed',
};
const FIELD_NAMES = {
  antennaHeightM: 'antenna height', antennaGainDbi: 'antenna gain', txPowerDbm: 'TX power', rxSensitivityDbm: 'RX sensitivity', noiseRiseDb: 'local noise',
};
const DIRECTIONS = { hear: 'I hear a node', heard: 'A node hears me', both: 'Both ways' };
const ENGINE_MAX_KM = 500;
const MAX_MESH_SITES = 40;
const ROWS_SHOWN = 200;

const list = (v) => (Array.isArray(v) ? v : []);

// ------------------------------------------------------------------- map ---
class ResultMap {
  constructor(map, onPick) {
    this.map = map;
    const empty = { type: 'FeatureCollection', features: [] };
    const below = map.getLayer('nodes-meshcore') ? 'nodes-meshcore' : undefined;
    map.addSource('planner', { type: 'geojson', data: empty });
    map.addSource('planner-ends', { type: 'geojson', data: empty });
    map.addLayer({ id: 'planner-selected', type: 'line', source: 'planner', filter: ['==', ['get', 'i'], -1], paint: { 'line-color': '#3fa7ff', 'line-width': 10, 'line-opacity': 0.6 } }, below);
    for (const [id, c] of Object.entries(CLASSES).reverse()) {
      map.addLayer({
        id: `planner-${id}`, type: 'line', source: 'planner', filter: ['==', ['get', 'class'], id],
        paint: { 'line-color': c.color, 'line-width': c.width, ...(c.dash && { 'line-dasharray': c.dash }) },
      }, below);
      map.addImage(`planner-end-${id}`, endIcon(c), { pixelRatio: 2 });
      map.on('click', `planner-${id}`, (e) => { if (!e.originalEvent._placing) onPick(e.features[0].properties.i); });
    }
    map.addLayer({
      id: 'planner-ends', type: 'symbol', source: 'planner-ends',
      layout: { 'icon-image': ['concat', 'planner-end-', ['get', 'class']], 'icon-offset': [12, -12], 'icon-allow-overlap': true, 'icon-ignore-placement': true },
    });
  }

  show(rows, showNoLink) {
    const drawn = rows.filter((r) => r.from && r.to && (showNoLink || r.pair.class !== 'noLink'));
    const features = (geometry) => ({
      type: 'FeatureCollection',
      features: drawn.map((r) => ({ type: 'Feature', properties: { i: r.i, class: r.pair.class }, geometry: geometry(r) })),
    });
    this.map.getSource('planner').setData(features((r) => ({ type: 'LineString', coordinates: [r.from, r.to] })));
    this.map.getSource('planner-ends').setData(features((r) => ({ type: 'Point', coordinates: r.markAt })));
  }

  select(i) {
    this.map.setFilter('planner-selected', ['==', ['get', 'i'], i ?? -1]);
  }
}

function endIcon({ mark, color }) {
  const c = document.createElement('canvas');
  c.width = c.height = 32;
  const g = c.getContext('2d');
  g.beginPath();
  g.arc(16, 16, 14, 0, Math.PI * 2);
  g.fillStyle = '#ffffff';
  g.fill();
  g.lineWidth = 3;
  g.strokeStyle = color;
  g.stroke();
  g.fillStyle = '#0f1722';
  g.font = '700 20px sans-serif';
  g.textAlign = 'center';
  g.textBaseline = 'middle';
  g.fillText(mark, 16, 17);
  return g.getImageData(0, 0, 32, 32);
}

const lineSample = ({ color, width, dash }) => `<svg width="34" height="10" aria-hidden="true"><line x1="0" y1="5" x2="34" y2="5" stroke="${color}" stroke-width="${width}"${dash ? ` stroke-dasharray="${dash.map((d) => d * width).join(' ')}"` : ''}/></svg>`;

// --------------------------------------------------------------- planner ---
/**
 * `ctx` is what the planner needs from the app: cfg, project(), presets(), devices() for the
 * node catalog, pickDevice(siteId, node), deviceNotes(siteId),
 * call, busy, unbusy, toast, blocked(), needsLogin(), failed(), bind, row, num, opts, keepInRange,
 * defaultFrequency, mapView, open() to show the tab, afterRun(), rxLegend(),
 * showCoverage(result), clearCoverage(), coverage() for the result on the map and
 * addSpot(spot, node) to make a site of a found spot.
 */
export function createPlanner(ctx) {
  const { cfg, row, num, opts } = ctx;
  const maxKm = Math.min(cfg.limits.maxPlannerKm ?? ENGINE_MAX_KM, ENGINE_MAX_KM);
  const form = {
    mode: 'reach',
    siteId: null,
    presetId: null,
    frequencyMhz: null,
    maxDistanceKm: Math.min(50, maxKm),
    noiseRiseDb: TYPICAL_NOISE_RISE_DB,
    networks: { meshcore: true, meshtastic: true },
    maxAgeDays: '7',
    antennaHeightM: 5,
    antennaGainDbi: 2,
    txPowerDbm: 22,
    leftOut: new Set(),
    typicalId: null, // catalog device behind the assumed values
    includeSites: true,
    radiusKm: Math.min(15, cfg.limits.maxRadiusKm ?? 15),
    resolutionM: 100,
    rxHeightM: 1.5,
    rxGainDbi: 2,
    newDeviceId: null,
    newHeightM: 10,
    newGainDbi: 2,
    newTxPowerDbm: 22,
    newLossDb: 0,
    spotCount: '3',
    marginDb: CLEAR_MARGIN_DB,
    builtUpOnly: false,
    mustConnect: true,
    direction: 'hear',
    myPowerDbm: 22,
    compareSites: false, // show what the project's sites add
    notAdded: new Set(), // sites left out of that
    addMarginDb: 10,
  };
  const chosen = new Map(); // node id to the catalog device the visitor says it is
  const picker = { at: null, query: '' }; // open for 'typical', 'site:<id>' or 'node:<id>'
  const device = (id) => ctx.devices()?.nodes.find((n) => n.id === id);
  const RANGES = {
    maxDistanceKm: [1, maxKm, Math.min(50, maxKm), 'km'],
    noiseRiseDb: [0, 60, TYPICAL_NOISE_RISE_DB, 'dB'],
    antennaHeightM: [0, 500, 5, 'm'],
    antennaGainDbi: [-20, 40, 2, 'dBi'],
    txPowerDbm: [-20, 50, 22, 'dBm'],
    frequencyMhz: [cfg.freqMinMhz, cfg.freqMaxMhz, ctx.defaultFrequency, 'MHz'],
    radiusKm: [0.5, cfg.limits.maxRadiusKm ?? 60, 15, 'km'],
    resolutionM: [cfg.limits.minResolutionM ?? 10, 5000, 100, 'm'],
    rxHeightM: [0.5, 500, 1.5, 'm'],
    rxGainDbi: [-20, 40, 2, 'dBi'],
    newHeightM: [0.5, 500, 10, 'm'],
    newGainDbi: [-20, 40, 2, 'dBi'],
    newTxPowerDbm: [-20, 50, 22, 'dBm'],
    newLossDb: [0, 60, 0, 'dB'],
    marginDb: [0, 60, CLEAR_MARGIN_DB, 'dB'],
    myPowerDbm: [-20, 50, 22, 'dBm'],
    addMarginDb: [0, 60, 10, 'dB'],
  };
  let run = null; // the last result with everything it was based on
  let view = null; // table state for that result
  let network = null; // the last combined coverage: { result, used }
  let spots = null; // the last search for new places: { result, used }
  let spotMarkers = [];
  let resultMap = null;

  const site = (id) => ctx.project().sites.find((s) => s.id === id);
  const preset = () => ctx.presets().find((p) => p.id === form.presetId);
  const ecosystem = (p) => String(p?.ecosystem ?? '').toLowerCase();

  function usePreset(id) {
    const presets = ctx.presets();
    const p = presets.find((x) => x.id === id) || presets.find((x) => x.defaultFreqMhz === ctx.defaultFrequency) || presets[0];
    form.presetId = p?.id ?? null;
    form.frequencyMhz = p?.defaultFreqMhz ?? ctx.defaultFrequency;
    if (Object.hasOwn(NETWORKS, ecosystem(p))) for (const n of Object.keys(NETWORKS)) form.networks[n] = n === ecosystem(p);
  }

  const meshSites = () => ctx.project().sites.filter((s) => !form.leftOut.has(s.id));

  /** Everything in the project that changes the result, to notice stale ones. */
  function fingerprint(kind, ids) {
    const p = ctx.project();
    return JSON.stringify([p.env, p.data.useClutter, p.data.useSurface, ids.map((id) => {
      const s = site(id);
      return s && [s.lat, s.lon, s.antennaHeightM, s.antennaId, s.azimuthDeg, s.downtiltDeg, s.txPowerDbm, s.lineLossDb, s.otherLossDb, s.rxSensitivityDbm];
    })]);
  }
  const isStale = () => run != null && fingerprint(run.kind, run.siteIds) !== run.fingerprint;

  function drawMap() {
    if (!run && !resultMap) return;
    resultMap ??= new ResultMap(ctx.mapView.map, (i) => {
      view.open = i;
      ctx.open();
      document.querySelector('#plan-rows .open')?.scrollIntoView({ block: 'center' });
    });
    resultMap.show(run && !isStale() ? view.rows : [], view?.showNoLink);
    resultMap.select(view?.open);
  }

  // -------------------------------------------------------------- running ---
  const knownNodes = (networks) => ({
    networks, maxAgeDays: Number(form.maxAgeDays),
    defaults: { antennaHeightM: form.antennaHeightM, antennaGainDbi: form.antennaGainDbi, txPowerDbm: form.txPowerDbm },
    devices: Object.fromEntries(chosen),
  });

  const comparing = () => form.compareSites && ctx.project().sites.length > 0;

  const viewBox = () => {
    const b = ctx.mapView.map.getBounds();
    return [b.getWest(), b.getSouth(), b.getEast(), b.getNorth()];
  };
  /** The project with the person's radio as the receiver. */
  function projectForArea() {
    const project = structuredClone(ctx.project());
    Object.assign(project.coverage, {
      frequencyMhz: form.frequencyMhz, rxHeightM: form.rxHeightM, rxGainDbi: form.rxGainDbi, rxLineLossDb: 0,
      maxRadiusKm: form.radiusKm, resolutionM: form.resolutionM, output: 'rxDbm', legend: ctx.rxLegend(),
    });
    return project;
  }

  const radioFor = (p) => ({ frequencyMhz: form.frequencyMhz, sf: p.sf, bwKhz: p.bwKhz, noiseRiseDb: form.noiseRiseDb });

  /** Where new nodes would fill the most gaps in the current view. */
  async function startSpots(p, networks) {
    if (!networks.length) { ctx.toast('Choose at least one network.', 'error'); return; }
    if (await ctx.needsLogin('The planner')) return;
    const used = structuredClone({ ...form, preset: p, networks });
    const project = projectForArea();
    const request = {
      ...knownNodes(networks), bbox: viewBox(), includeSites: form.includeSites,
      radio: radioFor(p),
      newNode: { antennaHeightM: form.newHeightM, antennaGainDbi: form.newGainDbi - form.newLossDb, txPowerDbm: form.newTxPowerDbm },
      count: Number(form.spotCount), marginDb: form.marginDb, builtUpOnly: form.builtUpOnly, mustConnect: form.mustConnect,
    };
    ctx.busy('Looking for the best places');
    try {
      const result = await ctx.call('find_spots', { project, request });
      await ctx.mapView.ready;
      ctx.showCoverage(result);
      spots = { result, used };
      drawSpots();
      ctx.toast(result.spots.length ? 'Search finished' : 'No place adds coverage with these settings', result.spots.length ? 'ok' : 'error');
    } catch (e) {
      ctx.failed('The search failed', e, 'The planner');
    } finally {
      ctx.unbusy();
      ctx.afterRun();
    }
  }

  /** Numbered markers for the found places, while their result is on the map. */
  function drawSpots() {
    for (const m of spotMarkers) m.remove();
    spotMarkers = [];
    if (!spots || ctx.coverage() !== spots.result) return;
    spotMarkers = spots.result.spots.map((s, i) => {
      const el = document.createElement('button');
      el.className = 'spot-marker';
      el.style.background = spots.result.colors[i];
      el.textContent = i + 1;
      el.setAttribute('aria-label', `Spot ${i + 1}`);
      el.addEventListener('click', (e) => {
        e.stopPropagation();
        form.mode = 'spots';
        ctx.open();
        document.querySelector(`#spot-${i}`)?.scrollIntoView({ block: 'center' });
      });
      return new maplibregl.Marker({ element: el }).setLngLat([s.lon, s.lat]).addTo(ctx.mapView.map);
    });
  }

  /** One map of the strongest signal from every known node in view. */
  async function startNetwork(p, networks) {
    if (!networks.length) { ctx.toast('Choose at least one network.', 'error'); return; }
    const adding = comparing() ? ctx.project().sites.filter((s) => !form.notAdded.has(s.id)).map((s) => s.id) : [];
    if (comparing() && !adding.length) { ctx.toast('Choose at least one of your sites.', 'error'); return; }
    if (await ctx.needsLogin('The planner')) return;
    const used = structuredClone({ ...form, preset: p, networks });
    const project = projectForArea();
    const request = { ...knownNodes(networks), bbox: viewBox(), includeSites: form.includeSites };
    if (form.direction !== 'hear') request.person = { direction: form.direction, txPowerDbm: form.myPowerDbm };
    if (comparing()) request.compare = { siteIds: adding, marginDb: form.addMarginDb, radio: radioFor(p) };
    ctx.busy('Mapping all nodes in view');
    try {
      const result = await ctx.call('network_coverage', { project, request });
      network = { result, used };
      await ctx.mapView.ready;
      ctx.showCoverage(result);
      ctx.toast(`Combined coverage done in ${(result.computeMs / 1000).toFixed(1)} s`, 'ok');
    } catch (e) {
      ctx.failed('Combined coverage failed', e, 'The planner');
    } finally {
      ctx.unbusy();
      ctx.afterRun();
    }
  }

  async function start(keepOpen = false) {
    const p = preset();
    if (!p) { ctx.toast('Choose a modem preset first.', 'error'); return; }
    if (ctx.blocked()) return;
    if (form.mode === 'network' || form.mode === 'spots') {
      await (form.mode === 'spots' ? startSpots : startNetwork)(p, Object.keys(NETWORKS).filter((n) => form.networks[n]));
      return;
    }
    const radio = radioFor(p);
    const reach = form.mode === 'reach';
    const networks = Object.keys(NETWORKS).filter((n) => form.networks[n]);
    const from = reach ? [site(form.siteId)].filter(Boolean) : meshSites();
    if (reach && !from.length) { ctx.toast('Choose a site first.', 'error'); return; }
    if (reach && !networks.length) { ctx.toast('Choose at least one network.', 'error'); return; }
    if (!reach && (from.length < 2 || from.length > MAX_MESH_SITES)) { ctx.toast(`Choose from 2 to ${MAX_MESH_SITES} sites.`, 'error'); return; }

    if (await ctx.needsLogin('The planner')) return;

    const siteIds = from.map((s) => s.id);
    const used = structuredClone({ ...form, preset: p, networks });
    const request = reach
      ? {
        siteId: form.siteId, radio, maxDistanceKm: form.maxDistanceKm, ...knownNodes(networks),
      }
      : { siteIds, radio, maxDistanceKm: form.maxDistanceKm };
    const openId = keepOpen && view?.rows.find((x) => x.i === view.open)?.pair.id;
    const order = keepOpen && view ? { sort: view.sort, down: view.down, all: view.all, showNoLink: view.showNoLink } : { sort: 'margin', down: true, all: false, showNoLink: true };
    const project = ctx.project();
    const mark = fingerprint(form.mode, siteIds);
    ctx.busy(reach ? 'Checking which nodes this site reaches' : 'Checking links between sites');
    try {
      const result = await ctx.call(reach ? 'plan_reach' : 'plan_mesh', { project, request });
      const sites = new Map(from.map((s) => [s.id, { name: s.name, at: [s.lon, s.lat], approximate: !!s.positionApproximate }]));
      run = { kind: form.mode, result, used, sites, siteIds, fingerprint: mark };
      const rows = reach ? reachRows(run) : meshRows(run);
      view = { rows, ...order, open: rows.find((x) => openId && x.pair.id === openId)?.i ?? null };
      await ctx.mapView.ready;
      drawMap();
      const points = view.rows.filter((r) => r.to && r.pair.class !== 'noLink').flatMap((r) => [r.from, r.to]);
      if (!keepOpen) ctx.mapView.fitTo([...points, ...from.map((s) => [s.lon, s.lat])]);
      ctx.toast('Planner run finished', 'ok');
    } catch (e) {
      ctx.failed('Planner failed', e, 'The planner');
    } finally {
      ctx.unbusy();
      ctx.afterRun();
    }
  }

  // -------------------------------------------------------------- devices ---
  const power = (n) => (n.txPowerDbm == null ? 'TX power not verified' : `${esc(n.txPowerDbm)} dBm`);

  /** A button that opens the device list at `at`, and the list while it is open. */
  function pickerHtml(at, selectedId, label = 'Choose device') {
    const open = picker.at === at;
    return `<button class="small" data-pick="${esc(at)}" aria-expanded="${open}">${open ? 'Close list' : label}</button>
      ${open ? `<input type="text" class="node-search" placeholder="Search name, maker or chip" aria-label="Search mesh devices" value="${esc(picker.query)}">
      <div class="node-list" data-selected="${esc(selectedId ?? '')}">${nodeListHtml(ctx.devices(), picker.query, selectedId)}</div>` : ''}`;
  }

  function siteDevice(s) {
    if (!ctx.devices()) return '';
    const n = device(s.nodeId);
    return `<div class="plan-device"><span class="node-name">${n ? `<b>${esc(n.name)}</b>` : 'No device chosen'}, ${esc(s.txPowerDbm)} dBm</span>
      ${pickerHtml(`site:${s.id}`, s.nodeId, n ? 'Change device' : 'Choose device')}
      <div aria-live="polite">${ctx.deviceNotes(s.id).filter((x) => !x.ok).map((x) => `<p class="note unverified">${esc(x.text)}</p>`).join('')}</div></div>`;
  }

  function pick(at, id) {
    const n = device(id);
    if (!n) return;
    picker.at = null;
    picker.query = '';
    if (at.startsWith('site:')) { ctx.pickDevice(at.slice(5), n); return; }
    if (at.startsWith('node:')) { chosen.set(at.slice(5), n.id); start(true); return; }
    if (at === 'new') {
      form.newDeviceId = n.id;
      if (n.txPowerDbm != null) form.newTxPowerDbm = n.txPowerDbm;
      if (n.stockAntennaGainDbi != null) form.newGainDbi = n.stockAntennaGainDbi;
      return;
    }
    form.typicalId = n.id;
    if (n.txPowerDbm != null) form.txPowerDbm = n.txPowerDbm;
    if (n.stockAntennaGainDbi != null) form.antennaGainDbi = n.stockAntennaGainDbi;
  }

  // ----------------------------------------------------------------- form ---
  function renderForm() {
    const p = preset();
    const sites = ctx.project().sites;
    const reach = form.mode === 'reach';
    const mesh = form.mode === 'mesh';
    const find = form.mode === 'spots';
    const all = form.mode === 'network' || find;
    const added = device(form.newDeviceId);
    const typical = device(form.typicalId);
    const ecosystems = [...new Set(ctx.presets().map((x) => x.ecosystem))];
    const presetSelect = `<select data-bind="presetId">${ecosystems.map((e) => `<optgroup label="${esc(e)}">${ctx.presets().filter((x) => x.ecosystem === e)
      .map((x) => `<option value="${esc(x.id)}">${esc(x.name)} (SF${esc(x.sf)}, ${esc(x.bwKhz)} kHz)</option>`).join('')}</optgroup>`).join('')}</select>`;
    const others = Object.keys(NETWORKS).filter((n) => form.networks[n] && Object.hasOwn(NETWORKS, ecosystem(p)) && n !== ecosystem(p)).map((n) => NETWORKS[n].label);
    const sitePreset = ctx.presets().find((x) => x.id === site(form.siteId)?.modemPresetId);
    const noiseRow = `${row('Extra noise at every radio', num('noiseRiseDb', '1', 'min="0" max="60"'), 'dB')}
      <p class="note">Gateways in Northwest Indiana report about ${TYPICAL_NOISE_RISE_DB} dB. Use 0 for a quiet place.</p>`;
    return `
      <div class="btnrow plan-modes" role="group" aria-label="What to plan">
        <button data-plan="reach" class="${reach ? 'active' : ''}" aria-pressed="${reach}">Nodes a site reaches</button>
        <button data-plan="mesh" class="${mesh ? 'active' : ''}" aria-pressed="${mesh}">Links between my sites</button>
        <button data-plan="network" class="${all && !find ? 'active' : ''}" aria-pressed="${all && !find}">Coverage of all nodes</button>
        <button data-plan="spots" class="${find ? 'active' : ''}" aria-pressed="${find}">Best spots for new nodes</button>
      </div>
      <div class="card" id="plan-form">
        ${reach ? row('Site', `<select data-bind="siteId">${opts(sites.map((s) => [s.id, s.name]), form.siteId)}</select>`) : ''}
        ${find ? '<p class="note">Looks for places in the current map view where a new node would cover the most of what the known nodes miss. Move and zoom the map to the area you want first.</p>' : ''}
        ${all && !find ? '<p class="note">Maps the strongest signal from every known node in the current map view, so gaps show. Move and zoom the map to the area you want first.</p>' : ''}
        ${mesh ? `
          <h4>Sites</h4>${sites.map((s) => `<label class="chk"><input type="checkbox" data-mesh="${esc(s.id)}" ${form.leftOut.has(s.id) ? '' : 'checked'}> <span class="node-name">${esc(s.name)}</span></label>${siteDevice(s)}`).join('')}` : ''}
        ${reach && site(form.siteId) ? siteDevice(site(form.siteId)) : ''}
        ${reach && site(form.siteId)?.positionApproximate ? '<p class="note unverified">The position of this site is approximate. Confirm it on the Sites tab first.</p>' : ''}
        <h4>Radio</h4>
        ${row('Modem preset', presetSelect)}
        ${reach && sitePreset && sitePreset !== p ? `<p class="note unverified">This site is set to ${esc(sitePreset.name)} on the Sites tab.</p>` : ''}
        ${row('Frequency', num('frequencyMhz', '0.001', `min="${cfg.freqMinMhz}" max="${cfg.freqMaxMhz}"`), 'MHz')}
        ${all ? `
          ${row('Range of each node', num('radiusKm', 'any', `min="0.5" max="${esc(RANGES.radiusKm[1])}"`), 'km')}
          ${find ? `
          <h4>New node</h4>
          ${ctx.devices() ? `<div class="plan-device"><span class="node-name">${added ? `<b>${esc(added.name)}</b>, ${power(added)}` : 'No device chosen'}</span>
          ${pickerHtml('new', form.newDeviceId)}</div>` : ''}
          ${row('Antenna height', num('newHeightM', '0.5'), 'm')}
          ${row('Antenna gain', num('newGainDbi', '0.5'), 'dBi')}
          ${row('TX power', num('newTxPowerDbm', '0.5'), 'dBm')}
          ${row('Cable loss', num('newLossDb', '0.1'), 'dB')}
          <h4>Search</h4>
          ${row('Spots to find', `<select data-bind="spotCount">${opts(['1', '2', '3', '4', '5'].map((n) => [n, n]), form.spotCount)}</select>`)}
          ${row('Safety margin', num('marginDb', '1', 'min="0" max="60"'), 'dB')}
          <p class="note">How much stronger than the weakest usable signal a place must get to count as covered.</p>
          ${noiseRow}
          <label class="chk"><input type="checkbox" data-bind="mustConnect"> Must link to a known node or an earlier spot</label>
          <label class="chk"><input type="checkbox" data-bind="builtUpOnly"> Only count built-up areas</label>` : `
          ${row('Grid cell', num('resolutionM', 'any', `min="${esc(RANGES.resolutionM[0])}"`), 'm')}
          <p class="note">Cells get larger on their own when the area or the number of nodes is large.</p>`}
          <h4>${find ? 'Radio of the people to cover' : 'Your radio'}</h4>
          ${row('Height above ground', num('rxHeightM', '0.5'), 'm')}
          ${row('Antenna gain', num('rxGainDbi', '0.5'), 'dBi')}
          ${find ? '' : row('Show where', `<select data-bind="direction">${opts(Object.entries(DIRECTIONS), form.direction)}</select>`)}
          ${find || form.direction === 'hear' ? '' : row('Your TX power', num('myPowerDbm', '0.5'), 'dBm')}` : `
        ${row('Range to check', num('maxDistanceKm', 'any', `min="1" max="${esc(maxKm)}"`), 'km')}
        <p class="note">Up to ${esc(maxKm)} km on this site.</p>
        ${noiseRow}`}
        ${mesh ? '' : `
          <h4>Known nodes</h4>
          ${Object.entries(NETWORKS).map(([id, n]) => `<label class="chk"><input type="checkbox" data-bind="networks.${id}"> ${n.label}</label>`).join('')}
          ${others.length ? `<p class="note unverified">${others.join(' and ')} nodes cannot decode a ${esc(p.ecosystem)} signal. For them the result only shows radio range.</p>` : ''}
          ${all && sites.length ? `${!find && comparing() ? '' : '<label class="chk"><input type="checkbox" data-bind="includeSites"> My own sites too</label>'}
          ${find ? '' : '<label class="chk"><input type="checkbox" data-bind="compareSites"> Show what my sites add</label>'}` : ''}
          ${all && !find && comparing() ? `<div class="plan-device">${sites.map((s) => `<label class="chk"><input type="checkbox" data-add="${esc(s.id)}" ${form.notAdded.has(s.id) ? '' : 'checked'}> <span class="node-name">${esc(s.name)}</span></label>`).join('')}
          ${row('Safety margin', num('addMarginDb', '1', 'min="0" max="60"'), 'dB')}
          ${noiseRow}
          <p class="note">A place counts as covered when the signal is this much stronger than the weakest one the radio can decode. Sites you untick are left out completely.</p></div>` : ''}
          ${row('Heard within', `<select data-bind="maxAgeDays">${AGE_CHOICES.map(([d, l]) => `<option value="${d}">${l}</option>`).join('')}</select>`)}
          <h4>Assumed for those nodes</h4>
          <p class="note">Meshtastic nodes report their hardware, and its power is used when it is known. MeshCore nodes do not. Pick what most people run, or type the values.</p>
          ${ctx.devices() ? `<div class="plan-device"><span class="node-name">${typical ? `<b>${esc(typical.name)}</b>, ${power(typical)}` : 'No typical device chosen'}</span>
          ${pickerHtml('typical', form.typicalId)}
          ${typical?.txPowerDbm === null ? `<p class="note unverified">Its TX power is not verified, so ${esc(form.txPowerDbm)} dBm is kept.</p>` : ''}</div>` : ''}
          ${row('Antenna height', num('antennaHeightM', '0.5'), 'm')}
          ${row('Antenna gain', num('antennaGainDbi', '0.5'), 'dBi')}
          ${row('TX power, unknown hardware', num('txPowerDbm', '0.5'), 'dBm')}`}
        <div class="btnrow"><button id="plan-run" class="primary" ${(all || sites.length) && p ? '' : 'disabled'}>${find ? 'Find spots in this view' : all ? 'Map this view' : reach ? 'Check nodes' : 'Check links'}</button></div>
        ${all || sites.length ? '' : '<p class="note">Add a site first.</p>'}
        ${p ? '' : '<p class="note unverified">The modem presets could not be loaded, so the planner cannot run.</p>'}
      </div>`;
  }

  // -------------------------------------------------------------- results ---
  function renderNetwork() {
    const { result: r, used } = network;
    const n = r.network;
    const counts = Object.keys(NETWORKS).filter((id) => n.nodes[id]).map((id) => `${n.nodes[id]} ${NETWORKS[id].label}`);
    if (n.sites) counts.push(`${n.sites} of your sites`);
    const s = predictSignal(-100, used.preset, { noiseRiseDb: used.noiseRiseDb });
    const c = r.compare;
    const power = `${esc(used.myPowerDbm)} dBm`;
    const direction = {
      hear: 'This shows where you would hear a node. Being heard also depends on your own power.',
      heard: `This shows where a node would hear you, sending with ${power}. It does not say whether you hear the node.`,
      both: `This shows where you and one and the same node hear each other, with you sending at ${power}. The level is that of the weaker direction.`,
    }[used.direction];
    return `
      <h3>${c ? 'What your sites add' : 'Combined coverage'}</h3>
      ${c ? `<div class="stats">
        <div class="stat"><div class="k">Covered before</div><div class="v" data-stat="before">${fmt(c.beforePct, 1)}%</div></div>
        <div class="stat"><div class="k">Covered after</div><div class="v" data-stat="after">${fmt(c.afterPct, 1)}%</div></div>
        <div class="stat"><div class="k">Added</div><div class="v" data-stat="added">${fmt(c.afterKm2 - c.beforeKm2, 1)} km²</div></div>
        <div class="stat"><div class="k">Grid cell</div><div class="v">${fmt(n.resolutionM, 0)} m</div></div>
      </div>
      <p class="note">${fmt(c.beforeKm2, 0)} km² before and ${fmt(c.afterKm2, 0)} km² after, out of ${fmt(c.countedKm2, 0)} km² of land in view. Covered means ${fmt(c.minLevelDbm, 0)} dBm or more, which leaves ${esc(used.addMarginDb)} dB to spare with ${esc(used.noiseRiseDb)} dB of extra noise.</p>` : `<div class="stats">
        <div class="stat"><div class="k">Nodes used</div><div class="v" data-stat="used">${esc(n.used)}</div></div>
        <div class="stat"><div class="k">View at or above lowest level</div><div class="v" data-stat="covered">${fmt(r.coveredPct, 0)}%</div></div>
        <div class="stat"><div class="k">Grid cell</div><div class="v">${fmt(n.resolutionM, 0)} m</div></div>
      </div>`}
      <ul class="sources">
        <li>${esc(counts.join(', '))}, heard within ${esc(used.maxAgeDays)} ${used.maxAgeDays === '1' ? 'day' : 'days'}, each followed for ${esc(used.radiusKm)} km.</li>
        ${n.skipped ? `<li>${esc(n.skipped)} left out, because there is no terrain data at their position.</li>` : ''}
        ${s ? `<li>With ${esc(used.preset.name)}, about ${fmt(s.noiseFloorDbm + s.minSnrDb, 0)} dBm is the weakest signal a radio can decode with ${esc(used.noiseRiseDb)} dB of extra noise.</li>` : ''}
        <li>${direction}</li>
        <li>Height is assumed to be ${esc(used.antennaHeightM)} m for every node. A node on a tower covers far more than shown, and one indoors far less. Cable loss at those nodes is not known and not counted.</li>
        ${used.networks.length > 1 ? '<li>MeshCore and Meshtastic do not talk to each other. Map one network at a time to see its own gaps.</li>' : ''}
      </ul>
      ${list(r.warnings).map((w) => `<p class="note">${esc(w)}</p>`).join('')}
      <div class="btnrow"><button id="net-clear">Clear map</button></div>`;
  }

  function renderResults() {
    const { result: r, used, kind } = run;
    const reach = kind === 'reach';
    const { rows } = view;
    const count = (c) => rows.filter((x) => x.pair.class === c).length;
    const counts = r.skippedCounts && typeof r.skippedCounts === 'object' ? r.skippedCounts : {};
    const reasons = Object.entries(SKIP_REASONS).filter(([k]) => counts[k] > 0);
    const skipped = reasons.reduce((n, [k]) => n + counts[k], 0);
    const what = reach ? 'nodes' : 'site pairs';
    const approximate = rows.filter((x) => x.approximate).length;
    return `
      <h3>${reach ? `From ${esc(run.sites.get(run.siteIds[0]).name)}` : 'Links between sites'}</h3>
      ${isStale() ? '<p class="note unverified">The project changed after this run, so these results are out of date and are not on the map. Run it again.</p>' : ''}
      <div class="stats">
        ${Object.entries(CLASSES).map(([id, c]) => `<div class="stat"><div class="k">${lineSample(c)} ${c.mark} ${c.label}</div><div class="v" data-stat="${id}">${count(id)}</div></div>`).join('')}
        <div class="stat"><div class="k">Not checked</div><div class="v" data-stat="skipped">${skipped}</div></div>
      </div>
      <p class="note">Clear means ${CLEAR_MARGIN_DB} dB or more of margin in the weaker direction. That is a planning choice that leaves room for fading and foliage, not a radio limit. Marginal is 0 to ${CLEAR_MARGIN_DB} dB.</p>
      ${r.complete === false ? `<p class="note unverified">Some ${what} in range could not be checked, so this picture is incomplete.</p>` : ''}
      ${reach ? '' : renderGroups()}
      <label class="chk"><input type="checkbox" id="plan-nolink" ${view.showNoLink ? 'checked' : ''}> Show lines with no link on the map</label>
      <div id="plan-table">${renderTable()}</div>
      ${approximate ? `<p class="note unverified">${approximate} of these ${what} use an approximate position (marked "approx."), so their results are rough.</p>` : ''}
      <h4>Not checked: ${skipped}</h4>
      ${skipped ? `<table class="kv">${reasons.map(([k, label]) => `<tr><td>${label}</td><td class="num">${counts[k]}</td></tr>`).join('')}</table>${renderSkipped()}` : `<p class="note">All ${reach ? 'nodes that matched' : what} were checked.</p>`}
      <h4>Assumptions</h4>
      <ul class="sources">
        <li>${esc(used.preset.name)}: SF${esc(used.preset.sf)}, ${esc(used.preset.bwKhz)} kHz at ${esc(used.frequencyMhz)} MHz, up to ${esc(used.maxDistanceKm)} km.</li>
        <li>Receiver noise figure of ${NOISE_FIGURE_DB} dB, plus ${esc(used.noiseRiseDb)} dB of extra noise at every ${reach ? 'node and your site' : 'site'}.</li>
        ${reach ? `<li>${used.networks.map((n) => NETWORKS[n].label).join(' and ')} nodes heard within ${esc(used.maxAgeDays)} ${used.maxAgeDays === '1' ? 'day' : 'days'}.</li>
        <li>Antenna height ${esc(used.antennaHeightM)} m and gain ${esc(used.antennaGainDbi)} dBi for each node. TX power comes from the device when it is known, otherwise ${esc(used.txPowerDbm)} dBm.</li>
        ${assumedCounts(rows)}` : '<li>Height, antenna, power and sensitivity come from the Sites tab.</li>'}
      </ul>
      ${list(r.warnings).map((w) => `<p class="note">${esc(w)}</p>`).join('')}
      <div class="btnrow"><button id="plan-clear">Clear results</button></div>`;
  }

  function renderSpots() {
    const { result: r, used } = spots;
    const what = used.builtUpOnly ? 'Built-up area' : 'Land';
    return `
      <h3>Best spots</h3>
      <div class="stats">
        <div class="stat"><div class="k">${what} covered now</div><div class="v" data-stat="before">${fmt(r.coveredBeforePct, 0)}%</div></div>
        <div class="stat"><div class="k">With all spots</div><div class="v" data-stat="after">${fmt(r.coveredAfterPct, 0)}%</div></div>
      </div>
      ${r.spots.map((s, i) => `<div class="card spot" id="spot-${i}">
        <b><span class="spot-num" style="background:${esc(r.colors[i])}">${i + 1}</span> Adds ${fmt(s.addedPct, 1)}%, ${fmt(s.addedKm2, 0)} km²</b>
        <p class="note">${fmt(s.lat, 5)}, ${fmt(s.lon, 5)}, ground at ${fmt(s.groundM, 0)} m. ${s.links
    ? `Links to ${s.links} nearby: ${s.bestLinks.map((l) => `${esc(plainText(l.name) ?? 'Unnamed node')} (${fmt(l.distanceKm, 1)} km)`).join(', ')}${s.links > s.bestLinks.length ? ' and others' : ''}.`
    : '<span class="unverified">No link to a known node.</span>'}</p>
        <div class="btnrow"><button class="small" data-spot-add="${i}">Add as site</button><button class="small" data-spot-show="${i}">Show on map</button></div>
      </div>`).join('')}
      <ul class="sources">
        <li>Each spot counts what the ones before it leave open, so the order matters.</li>
        <li>Covered means at least ${fmt(r.minLevelDbm, 0)} dBm: ${esc(used.preset.name)} with ${esc(used.noiseRiseDb)} dB of extra noise and ${esc(used.marginDb)} dB to spare. Open water is not counted.</li>
        <li>${esc(r.used)} known nodes were counted, each assumed to be ${esc(used.antennaHeightM)} m high unless it is your own site.</li>
        <li>The search tries high ground. It does not know who owns a place, or if there is power or a mast.</li>
      </ul>
      ${list(r.warnings).map((w) => `<p class="note">${esc(w)}</p>`).join('')}
      <div class="btnrow"><button id="spots-clear">Clear map</button></div>`;
  }

  function assumedCounts(rows) {
    const n = {};
    for (const x of rows) for (const f of x.assumed) n[f] = (n[f] || 0) + 1;
    return Object.entries(n).map(([f, c]) => `<li>${esc(fieldName(f))} is assumed for ${c} of ${rows.length} nodes.</li>`).join('');
  }

  function renderGroups() {
    const name = (id) => esc(run.sites.get(id)?.name ?? id);
    const groups = list(run.result.components);
    const weak = list(run.result.singlePointsOfFailure);
    return `
      <h4>${run.result.connected ? 'All sites are connected' : `${groups.length} separate groups`}</h4>
      <ul class="sources" id="plan-groups">${groups.map((g) => `<li>${list(g).map(name).join(', ')}${list(g).length === 1 ? ' (on its own)' : ''}</li>`).join('')}</ul>
      <h4>Single points of failure</h4>
      ${weak.length ? `<p class="note unverified">Losing any one of these would split its group:</p><ul class="sources" id="plan-weak">${weak.map((id) => `<li>${name(id)}</li>`).join('')}</ul>`
        : '<p class="note">None. No single site would split a group.</p>'}
      <p class="note">Clear and marginal links both count as connected.</p>`;
  }

  function renderSkipped() {
    const items = list(run.result.skipped);
    const shown = items.slice(0, ROWS_SHOWN);
    const label = (s) => (run.kind === 'reach' ? plainText(s.name) ?? plainText(s.id) ?? 'Unnamed node'
      : `${run.sites.get(s.siteA)?.name ?? s.siteA} ↔ ${run.sites.get(s.siteB)?.name ?? s.siteB}`);
    return `<details><summary>List them</summary><ul class="sources">${shown.map((s) =>
      `<li>${esc(label(s))}${s.distanceKm == null ? '' : `, ${fmt(s.distanceKm, 1)} km`}: ${SKIP_REASONS[s.reason] ?? esc(s.reason)}${s.detail ? ` (${esc(plainText(s.detail, 200))})` : ''}</li>`).join('')}</ul>
      ${items.length > shown.length || run.result.skippedTruncated ? '<p class="note">Only the nearest are listed.</p>' : ''}</details>`;
  }

  const SORTS = {
    name: (x) => x.label.toLowerCase(), distance: (x) => x.pair.distanceKm, margin: (x) => x.pair.marginDb,
  };
  function renderTable() {
    const { rows, sort, down, open, all } = view;
    if (!rows.length) return `<p class="note">No ${run.kind === 'reach' ? 'nodes' : 'site pairs'} were checked.</p>`;
    const key = SORTS[sort];
    const sorted = [...rows].sort((a, b) => (key(a) < key(b) ? -1 : key(a) > key(b) ? 1 : 0) * (down ? -1 : 1));
    const at = sorted.findIndex((x) => x.i === open);
    const shown = all ? sorted : sorted.slice(0, Math.max(ROWS_SHOWN, at + 1));
    const head = (id, label) => `<th aria-sort="${sort === id ? (down ? 'descending' : 'ascending') : 'none'}"><button data-sort="${id}">${label}${sort === id ? (down ? ' ▾' : ' ▴') : ''}</button></th>`;
    return `<table class="plan"><thead><tr>${head('name', run.kind === 'reach' ? 'Node' : 'Sites')}${head('distance', 'km')}${head('margin', 'Margin')}<th>Result</th></tr></thead>
      <tbody id="plan-rows">${shown.map((x) => {
    const c = CLASSES[x.pair.class];
    return `<tr class="${x.i === open ? 'open' : ''}"><td><button data-row="${x.i}" aria-expanded="${x.i === open}">${esc(x.label)}</button>${x.approximate ? ' <span class="badge warn">approx.</span>' : ''}${x.hardware ? `<div class="sub">${hardwareText(x)}</div>` : ''}</td>
        <td class="num">${fmt(x.pair.distanceKm, 1)}</td><td class="num">${fmt(x.pair.marginDb, 1)}</td><td class="res">${c.mark} ${c.label}</td></tr>
        ${x.i === open ? `<tr class="detail"><td colspan="4">${renderDetail(x)}</td></tr>` : ''}`;
  }).join('')}</tbody></table>
      ${shown.length < sorted.length ? `<button id="plan-all">Show all ${sorted.length}</button>` : ''}`;
  }

  function hardwareText({ hardware: h, assumed }) {
    const name = plainText(h.device, 80) ?? plainText(h.reported, 40) ?? 'Unknown device';
    return `${esc(name)}, ${fmt(h.txPowerDbm, 0)} dBm${assumed.includes('txPowerDbm') ? ' assumed' : ''}`;
  }

  function nodeDevice(x) {
    if (!x.hardware || !ctx.devices()) return '';
    const h = x.hardware, id = x.pair.id;
    return `<div class="plan-device"><span class="node-name">Device: ${hardwareText(x)}${h.chosen ? ' (your choice)' : h.reported ? ` (reports ${esc(plainText(h.reported, 40))})` : ''}</span>
      ${pickerHtml(`node:${id}`, h.deviceId, 'Correct the device')}
      ${chosen.has(id) ? `<button class="small" data-unpick="${esc(id)}">Undo my choice</button>` : ''}</div>`;
  }

  function renderDetail(x) {
    const p = x.pair;
    const line = (label, f) => `<tr><td>${label}</td><td class="num">${f(p.forward)}</td><td class="num">${f(p.reverse)}</td></tr>`;
    const limit = (d) => (d.limitedBy === 'sensitivity' ? 'sensitivity' : 'SNR');
    return `<table class="kv">
        <tr><td></td><td class="num">${run.kind === 'reach' ? 'To node' : 'First to second'}</td><td class="num">${run.kind === 'reach' ? 'From node' : 'Second to first'}</td></tr>
        ${line('Received level', (d) => `${fmt(d.rxLevelDbm)} dBm`)}
        ${line('Predicted SNR', (d) => (d.snrCapped ? `over ${REPORTED_SNR_CAP_DB} dB` : `${fmt(d.snrDb)} dB`))}
        ${line('Minimum SNR', (d) => `${fmt(d.minSnrDb)} dB`)}
        ${line('Margin', (d) => `${fmt(d.marginDb)} dB`)}
        ${line('Limited by', limit)}
      </table>
      <p class="note">Weaker direction: ${p.weaker === 'reverse' ? 'second column' : 'first column'}. Bearing ${fmt(p.bearingDeg, 0)}°, path loss ${fmt(p.pathLossDb)} dB.
      ${p.lineOfSight ? (p.fresnel60Clear ? 'Line of sight is clear.' : 'Line of sight, but terrain or trees reach into the Fresnel zone.') : 'No line of sight.'}</p>
      ${nodeDevice(x)}
      ${x.assumed.length ? `<p class="note">Assumed: ${esc(x.assumed.map(fieldName).join(', '))}.</p>` : ''}
      ${list(p.warnings).map((w) => `<p class="note">${esc(w)}</p>`).join('')}`;
  }

  // --------------------------------------------------------------- render ---
  function render(panel) {
    const sites = ctx.project().sites;
    if (!site(form.siteId)) form.siteId = sites[0]?.id ?? null;
    if (!preset()) usePreset(site(form.siteId)?.modemPresetId);
    panel.innerHTML = `<h3>Planner</h3>${renderForm()}${form.mode === 'spots' ? (spots && ctx.coverage() === spots.result ? renderSpots() : '') : form.mode === 'network' ? (network && ctx.coverage() === network.result ? renderNetwork() : '') : run ? renderResults() : ''}`;

    const again = () => render(panel);
    ctx.bind(panel.querySelector('#plan-form'), form, (key, value) => {
      if (key === 'presetId') usePreset(value);
      if (key === 'siteId' && site(value)?.modemPresetId && site(value).modemPresetId !== form.presetId) usePreset(site(value).modemPresetId);
      if (key === 'txPowerDbm') form.typicalId = null;
      if (key === 'newTxPowerDbm') form.newDeviceId = null;
      if (RANGES[key]) {
        ctx.keepInRange(form, key, ...RANGES[key]);
        panel.querySelector(`[data-bind="${key}"]`).value = form[key];
      } else if (key !== 'maxAgeDays') again();
    });
    for (const b of panel.querySelectorAll('[data-plan]')) b.addEventListener('click', () => { form.mode = b.dataset.plan; again(); });
    for (const c of panel.querySelectorAll('[data-mesh]')) c.addEventListener('change', () => { if (c.checked) form.leftOut.delete(c.dataset.mesh); else form.leftOut.add(c.dataset.mesh); });
    for (const c of panel.querySelectorAll('[data-add]')) c.addEventListener('change', () => { if (c.checked) form.notAdded.delete(c.dataset.add); else form.notAdded.add(c.dataset.add); });
    const formBox = panel.querySelector('#plan-form');
    formBox.addEventListener('click', (e) => { if (pickerClick(e)) { again(); panel.querySelector('#plan-form .node-search')?.focus(); } });
    formBox.addEventListener('input', filterList);
    panel.querySelector('#plan-run').addEventListener('click', () => start());
    panel.querySelector('#net-clear')?.addEventListener('click', () => { network = null; ctx.clearCoverage(); again(); });
    panel.querySelector('#spots-clear')?.addEventListener('click', () => { spots = null; ctx.clearCoverage(); again(); });
    for (const b of panel.querySelectorAll('[data-spot-show]')) {
      b.addEventListener('click', () => { const s = spots.result.spots[+b.dataset.spotShow]; showView('map'); ctx.mapView.map.flyTo({ center: [s.lon, s.lat], zoom: 14 }); });
    }
    for (const b of panel.querySelectorAll('[data-spot-add]')) {
      b.addEventListener('click', () => {
        const u = spots.used;
        ctx.addSpot(spots.result.spots[+b.dataset.spotAdd], {
          device: device(u.newDeviceId), presetId: u.presetId, heightM: u.newHeightM, gainDbi: u.newGainDbi, txPowerDbm: u.newTxPowerDbm, lossDb: u.newLossDb,
        });
      });
    }
    if (!run || form.mode === 'network' || form.mode === 'spots') return;
    panel.querySelector('#plan-nolink').addEventListener('change', (e) => { view.showNoLink = e.target.checked; drawMap(); });
    panel.querySelector('#plan-clear').addEventListener('click', () => { reset(); again(); });
    panel.querySelector('#plan-table').addEventListener('input', filterList);
    panel.querySelector('#plan-table').addEventListener('click', (e) => {
      const b = e.target.closest('button');
      if (!b) return;
      const table = panel.querySelector('#plan-table');
      if (b.dataset.pick || b.dataset.node || b.dataset.unpick) {
        if (pickerClick(e)) table.innerHTML = renderTable();
        table.querySelector('.node-search')?.focus();
        return;
      }
      let focus = null;
      if (b.dataset.sort) {
        view.down = view.sort === b.dataset.sort ? !view.down : b.dataset.sort === 'margin';
        view.sort = b.dataset.sort;
        focus = `[data-sort="${view.sort}"]`;
      } else if (b.dataset.row) {
        view.open = view.open === +b.dataset.row ? null : +b.dataset.row;
        resultMap?.select(view.open);
        focus = `[data-row="${b.dataset.row}"]`;
      } else view.all = true;
      panel.querySelector('#plan-table').innerHTML = renderTable();
      if (focus) panel.querySelector(focus).focus({ preventScroll: true });
    });
  }

  /** Handle a click on a device picker. True when what is on screen must be drawn again. */
  function pickerClick(e) {
    const b = e.target.closest('button');
    if (b?.dataset.pick) {
      picker.at = picker.at === b.dataset.pick ? null : b.dataset.pick;
      picker.query = '';
      return true;
    }
    if (b?.dataset.node) { pick(picker.at, b.dataset.node); return true; }
    if (b?.dataset.unpick) { chosen.delete(b.dataset.unpick); start(true); }
    return false;
  }

  function filterList(e) {
    if (!e.target.classList.contains('node-search')) return;
    picker.query = e.target.value;
    const el = e.target.parentElement.querySelector('.node-list');
    el.innerHTML = nodeListHtml(ctx.devices(), picker.query, el.dataset.selected);
  }

  function reset() {
    run = view = network = spots = null;
    drawSpots();
    drawMap();
  }

  function openNetwork() {
    form.mode = 'network';
    ctx.open();
  }

  return { render, reset, openNetwork, coverageChanged: drawSpots, projectChanged: drawMap };
}

const fieldName = (f) => FIELD_NAMES[f] ?? plainText(f) ?? 'other';

const okPair = (x) => x && Object.hasOwn(CLASSES, x.class) && x.forward && x.reverse;
const point = (lon, lat) => (Number.isFinite(lon) && Number.isFinite(lat) ? [lon, lat] : null);

function reachRows(run) {
  const from = run.sites.get(run.siteIds[0]).at;
  return list(run.result.nodes).filter(okPair).map((n, i) => {
    const to = point(n.lon, n.lat);
    return { i, label: plainText(n.name) ?? plainText(n.id) ?? 'Unnamed node', approximate: n.positionApproximate === true, assumed: list(n.assumed).map(String), hardware: n.hardware ?? null, pair: n, from, to, markAt: to };
  });
}

function meshRows(run) {
  return list(run.result.pairs).filter(okPair).map((p, i) => {
    const a = run.sites.get(p.siteA), b = run.sites.get(p.siteB);
    const from = a?.at, to = b?.at;
    return {
      i, label: `${a?.name ?? p.siteA} ↔ ${b?.name ?? p.siteB}`, approximate: !!(a?.approximate || b?.approximate), assumed: [], pair: p, from, to,
      markAt: from && to && [(from[0] + to[0]) / 2, (from[1] + to[1]) / 2],
    };
  });
}
