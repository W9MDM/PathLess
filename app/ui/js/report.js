// "Report" tab (web mode): someone says where they stood, which known node they tried and whether
// it worked. The server works out what PathLess would have said and keeps both. A report shows
// where a person was, so the server only gives it to its author and the site's operator.

import { esc, fmt } from './html.js';
import { NETWORKS, ago, cleanNodes, plainText } from './layers.js';
import { nodeListHtml } from './nodes.js';
import { isTouch, showView } from './phone.js';
import { SKIP_REASONS } from './planner.js';

const PREFS_KEY = 'pathless.report'; // localStorage: the radio, never the place
const NODES_MAX_AGE_MS = 5 * 60_000;
const MAX_LISTED = 25;
const RADIO = ['deviceId', 'txPowerDbm', 'antennaGainDbi', 'antennaHeightM', 'place'];
const LIMITS = {
  antennaHeightM: [0.5, 500, 1.5, 'm'], txPowerDbm: [-20, 50, 22, 'dBm'], antennaGainDbi: [-20, 40, 2, 'dBi'],
};
const OPTIONAL = { snrDb: [-30, 30, 'dB'], nodeHeightM: [0.5, 500, 'm'] };
const OUTCOMES = {
  direct: ['Yes, directly', 'Your device showed 0 hops, or an SNR for this node'],
  maybe: ['Yes, but perhaps through other nodes', 'Or you do not know'],
  none: ['No', 'You tried and nothing came through'],
};
const SAID = { direct: 'Heard directly', maybe: 'Got through, perhaps by way of other nodes', none: 'Nothing came through' };
const PLACES = { outside: 'Outside', vehicle: 'In a car', inside: 'Inside a building' };
const CLASSES = { clear: 'a good link', marginal: 'a weak link', noLink: 'no link' };

const keyOf = (n) => `${n.network}:${n.id}`;
const nameOf = (n) => plainText(n?.name) ?? plainText(n?.id) ?? 'Unnamed node';

function distanceKm(a, b) {
  const rad = Math.PI / 180;
  const h = Math.sin(((b.lat - a.lat) * rad) / 2) ** 2
    + Math.cos(a.lat * rad) * Math.cos(b.lat * rad) * Math.sin(((b.lon - a.lon) * rad) / 2) ** 2;
  return 2 * 6371.0088 * Math.asin(Math.min(1, Math.sqrt(h)));
}

/** One line for what a model said, or ''. */
function expected(p) {
  if (!p) return '';
  if (p.failed) return `could not be worked out: ${esc(SKIP_REASONS[p.failed] ?? p.failed)}`;
  const spare = p.marginDb >= 0 ? `${fmt(p.marginDb, 0)} dB to spare` : `${fmt(-p.marginDb, 0)} dB too weak`;
  return `${CLASSES[p.class] ?? esc(p.class)}, ${spare}`;
}

/** What a stored report says next to what PathLess expected. */
function comparison({ report, prediction }) {
  const p = prediction.measured ?? prediction.typical;
  const line = (k, v) => `<tr><td>${k}</td><td>${v}</td></tr>`;
  const from = p?.fromNode;
  let verdict = '';
  if (report.outcome === 'maybe') verdict = 'Other nodes may have helped, so this does not test the prediction.';
  else if (report.place !== 'outside') verdict = 'The prediction is for outside. It does not count a car or the walls of a building.';
  else if (p && !p.failed) {
    const heard = report.outcome === 'direct';
    verdict = heard === (p.class !== 'noLink') ? 'PathLess had this right.'
      : heard ? 'PathLess expected too little here.' : 'PathLess expected too much here, or the node was off.';
  }
  return `<table class="kv">
      ${line('What happened', SAID[report.outcome] ?? esc(report.outcome))}
      ${line('PathLess expected', expected(p))}
      ${prediction.measured && prediction.typical ? line('Without measured heights', expected(prediction.typical)) : ''}
      ${report.snrDb == null || from?.snrDb == null ? '' : line('SNR at your device', `${fmt(report.snrDb, 1)} dB, expected ${from.snrCapped ? 'at least ' : ''}${fmt(from.snrDb, 1)} dB`)}
      ${line('Distance', `${fmt(report.distanceKm, 2)} km`)}
    </table>${verdict ? `<p class="note">${verdict}</p>` : ''}`;
}

/**
 * `ctx`: cfg, call, toast, failed(prefix, error, what), busy(title), unbusy(), dialog(html),
 * bind, row, num, opts and keepInRange from the app, catalog() for the device catalog,
 * defaultFrequency, mapView, allowPoint(lngLat), signIn(), pick() to let the person choose a
 * place on the map, and open() to show the tab.
 */
export function createReports(ctx) {
  const { cfg, call, toast, row, num, opts } = ctx;
  const user = () => cfg.auth?.user ?? null;
  const form = {
    at: null, node: null, outcome: null, snrDb: null, place: 'outside', deviceId: null,
    txPowerDbm: LIMITS.txPowerDbm[2], antennaGainDbi: LIMITS.antennaGainDbi[2], antennaHeightM: LIMITS.antennaHeightM[2],
    presets: {}, nodeHeightM: null, note: '',
  };
  let box = null;
  let marker = null;
  let nodes = null;
  let nodesAt = 0;
  let nodesProblem = '';
  let nodesLoading = false;
  let nodeQuery = '';
  let picker = { open: false, query: '' };
  let result = null; // the report just sent
  let mine = null;
  let mineProblem = '';
  let mineLoading = false;
  let working = false;
  let whose = user()?.name;

  try {
    const kept = JSON.parse(localStorage.getItem(PREFS_KEY));
    for (const k of Object.keys(LIMITS)) if (Number.isFinite(kept?.[k])) form[k] = Math.min(LIMITS[k][1], Math.max(LIMITS[k][0], kept[k]));
    if (Object.hasOwn(PLACES, kept?.place ?? '')) form.place = kept.place;
    if (typeof kept?.deviceId === 'string') form.deviceId = kept.deviceId;
    for (const id of Object.keys(NETWORKS)) if (typeof kept?.presets?.[id] === 'string') form.presets[id] = kept.presets[id];
  } catch { /* use the defaults */ }
  function remember() {
    const kept = { presets: form.presets, ...Object.fromEntries(RADIO.map((k) => [k, form[k]])) };
    try { localStorage.setItem(PREFS_KEY, JSON.stringify(kept)); } catch { /* storage unavailable */ }
  }

  const shown = () => !!box?.isConnected && box.querySelector('[data-report]') != null;
  const device = () => ctx.catalog()?.nodes.find((n) => n.id === form.deviceId) ?? null;
  const presets = () => (ctx.catalog()?.presets ?? []).filter((p) => p.ecosystem === form.node?.network);
  const preset = () => {
    const all = presets();
    return all.find((p) => p.id === form.presets[form.node?.network]) ?? all.find((p) => p.defaultFreqMhz === ctx.defaultFrequency) ?? all[0] ?? null;
  };

  // ------------------------------------------------------------- place ---
  function drawMarker() {
    if (!form.at) { marker?.remove(); marker = null; return; }
    if (!marker) {
      const el = document.createElement('div');
      el.className = 'report-marker';
      el.textContent = '?';
      el.title = 'Where you were';
      marker = new maplibregl.Marker({ element: el, draggable: true }).setLngLat([form.at.lon, form.at.lat]).addTo(ctx.mapView.map);
      marker.on('dragend', () => {
        const ll = marker.getLngLat();
        if (ctx.allowPoint(ll)) form.at = { lat: ll.lat, lon: ll.lng };
        drawMarker();
        if (shown()) render();
      });
    }
    marker.setLngLat([form.at.lon, form.at.lat]);
  }

  function setPlace(lat, lon) {
    form.at = { lat, lon };
    result = null;
    drawMarker();
  }

  function locate(button) {
    button.disabled = true;
    navigator.geolocation.getCurrentPosition(({ coords }) => {
      button.disabled = false;
      if (!user() || !ctx.allowPoint({ lat: coords.latitude, lng: coords.longitude })) return;
      setPlace(coords.latitude, coords.longitude);
      ctx.mapView.map.easeTo({ center: [coords.longitude, coords.latitude], zoom: Math.max(13, ctx.mapView.map.getZoom()) });
      if (coords.accuracy > 100) toast(`Your device knows its place only to about ${Math.round(coords.accuracy)} m. Drag the marker on the map to correct it.`, 'error');
      if (shown()) render();
    }, (e) => {
      button.disabled = false;
      toast(e.code === 1 ? 'The browser did not allow the use of your location. Pick the place on the map.' : 'Your location could not be found. Pick the place on the map.', 'error');
    }, { enableHighAccuracy: true, timeout: 15_000, maximumAge: 30_000 });
  }

  // -------------------------------------------------------------- data ---
  async function loadNodes() {
    if (nodesLoading || (nodes && Date.now() - nodesAt < NODES_MAX_AGE_MS)) return;
    nodesLoading = true;
    nodesProblem = '';
    try {
      nodes = cleanNodes(await call('node_layers')).filter((n) => n.id);
      nodesAt = Date.now();
    } catch (e) { nodesProblem = e.message; }
    nodesLoading = false;
    if (shown()) box.querySelector('[data-nodes]')?.replaceChildren(...nodeRows());
  }

  async function loadMine() {
    if (mineLoading || !user()) return;
    mineLoading = true;
    mineProblem = '';
    try {
      const got = (await call('list_reports')).reports;
      if (user()) mine = got;
    } catch (e) { if (!e.loginRequired) mineProblem = e.message; }
    mineLoading = false;
    renderMine();
  }

  function nodeRows() {
    const note = (text, over) => Object.assign(document.createElement('p'), { className: `note ${over ? 'over' : ''}`, textContent: text });
    if (!nodes) return [nodesProblem ? note(`The nodes could not be loaded: ${nodesProblem}`, true) : note('Loading nodes…')];
    const words = nodeQuery.toLowerCase().split(/\s+/).filter(Boolean);
    const max = cfg.limits.maxPlannerKm ?? Infinity;
    const near = nodes
      .filter((n) => words.every((w) => `${n.name ?? ''} ${n.id} ${NETWORKS[n.network].label}`.toLowerCase().includes(w)))
      .map((n) => ({ n, km: distanceKm(form.at, n) }))
      .filter((x) => x.km <= max)
      .sort((a, b) => a.km - b.km);
    if (!near.length) return [note(words.length ? 'No node matches that search.' : 'No known node is near this place.')];
    const now = Date.now();
    const rows = near.slice(0, MAX_LISTED).map(({ n, km }) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = form.node && keyOf(form.node) === keyOf(n) ? 'selected' : '';
      b.innerHTML = `${esc(nameOf(n))}<div class="sub">${NETWORKS[n.network].label}, ${fmt(km, 1)} km${n.lastHeard == null ? '' : `, heard ${ago(n.lastHeard, now)}`}${n.approximate ? ', approximate position' : ''}</div>`;
      b.addEventListener('click', () => { form.node = n; nodeQuery = ''; render(); box.querySelector('[data-change-node]')?.focus({ preventScroll: true }); });
      return b;
    });
    return near.length > MAX_LISTED ? [...rows, note(`and ${near.length - MAX_LISTED} more. Search by name to find them.`)] : rows;
  }

  // -------------------------------------------------------------- send ---
  async function send() {
    if (working) return;
    const missing = !form.at ? 'Choose where you were first.' : !form.node ? 'Choose the node you tried to reach.'
      : !form.outcome ? 'Say whether you and the node heard each other.' : !preset() ? 'The modem presets could not be loaded. Reload the page.' : '';
    if (missing) { toast(missing, 'error'); return; }
    working = true;
    ctx.busy('Comparing with the prediction');
    try {
      result = await call('submit_report', {
        report: {
          lat: form.at.lat, lon: form.at.lon, network: form.node.network, nodeId: form.node.id, outcome: form.outcome,
          snrDb: form.outcome === 'direct' ? form.snrDb : null, place: form.place, antennaHeightM: form.antennaHeightM,
          deviceId: device()?.id ?? null, txPowerDbm: form.txPowerDbm, antennaGainDbi: form.antennaGainDbi,
          presetId: preset().id, nodeHeightM: form.nodeHeightM, note: form.note.trim(),
        },
      });
      if (!user()) { result = null; return; } // signed out meanwhile
      if (mine) mine = [result, ...mine];
      // The place stays: people often try several nodes from one spot.
      Object.assign(form, { node: null, outcome: null, snrDb: null, nodeHeightM: null, note: '' });
      toast('Report saved. Thank you.', 'ok');
    } catch (e) {
      ctx.failed('The report was not saved', e, 'Sending a report');
    } finally {
      working = false;
      ctx.unbusy();
      if (shown()) { render(); if (result) box.scrollTop = 0; }
    }
  }

  function confirmDelete(title, body, label, done) {
    const d = ctx.dialog(`<h2 id="share-title">${title}</h2><p>${body} This cannot be undone.</p>
      <div class="btnrow"><button class="primary" data-close autofocus>Keep</button><button class="danger" data-yes>${label}</button></div>`);
    d.querySelector('[data-yes]').addEventListener('click', async () => {
      d.close();
      try { await done(); } catch (e) {
        if (e.status !== 404) { ctx.failed('Delete failed', e, 'Deleting a report'); return; }
        await loadMine();
      }
      if (shown()) render();
    });
  }
  const remove = (r) => confirmDelete('Delete this report?', `Your report about <b>${esc(nameOf(r.report.node))}</b> will be deleted from this site.`, 'Delete', async () => {
    await call('delete_report', { id: r.id });
    mine = mine?.filter((x) => x.id !== r.id) ?? null;
    if (result?.id === r.id) result = null;
    toast('Report deleted.', 'ok');
  });
  const removeAll = () => confirmDelete('Delete all your reports?', 'Every report you have sent will be deleted from this site.', 'Delete all', async () => {
    const { deleted } = await call('delete_all_reports');
    mine = [];
    result = null;
    toast(`${deleted} ${deleted === 1 ? 'report' : 'reports'} deleted.`, 'ok');
  });

  // ------------------------------------------------------------ render ---
  function renderMine() {
    const el = shown() && box.querySelector('[data-mine]');
    if (!el) return;
    if (!mine) {
      el.innerHTML = mineProblem ? `<p class="note over">Your reports could not be loaded: ${esc(mineProblem)}</p>` : '<p class="note">Loading your reports…</p>';
      return;
    }
    const scroll = el.querySelector('ul')?.scrollTop ?? 0;
    const when = (iso) => { const d = new Date(iso); return Number.isNaN(d.getTime()) ? '' : d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }); };
    el.innerHTML = (mine.length ? `<ul class="saved-list">${mine.map((r, i) => `<li>
        <div class="node-name">${esc(nameOf(r.report.node))}</div>
        <div class="sub">${esc([when(r.at), PLACES[r.report.place]].filter(Boolean).join(', '))}</div>
        <div class="sub">${SAID[r.report.outcome] ?? ''}. Expected: ${expected(r.prediction.measured ?? r.prediction.typical)}</div>
        ${r.report.note ? `<div class="sub">${esc(plainText(r.report.note, 300))}</div>` : ''}
        <div class="btnrow"><button class="small" data-show="${i}">Show on map</button><button class="small danger" data-delete="${i}" aria-label="Delete the report about ${esc(nameOf(r.report.node))}">Delete</button></div></li>`).join('')}</ul>
      <div class="btnrow"><button class="small danger" data-delete-all>Delete all my reports</button></div>` : '<p class="note">You have not sent any reports.</p>')
      + (cfg.limits.maxReportsPerUser ? `<p class="note">${mine.length} of ${cfg.limits.maxReportsPerUser} reports used.</p>` : '');
    if (el.querySelector('ul')) el.querySelector('ul').scrollTop = scroll;
    for (const b of el.querySelectorAll('[data-delete]')) b.addEventListener('click', () => remove(mine[+b.dataset.delete]));
    for (const b of el.querySelectorAll('[data-show]')) {
      b.addEventListener('click', () => {
        const { lat, lon, node } = mine[+b.dataset.show].report;
        setPlace(lat, lon);
        showView('map');
        ctx.mapView.fitTo([[lon, lat], [node.lon, node.lat]]);
        if (shown()) render();
      });
    }
    el.querySelector('[data-delete-all]')?.addEventListener('click', removeAll);
  }

  function radioHtml() {
    const d = device();
    return `
      <h4>Your radio</h4>
      ${ctx.catalog() ? `<div class="plan-device"><span class="node-name">${d ? `<b>${esc(d.name)}</b>` : 'No device chosen'}</span>
        <button type="button" class="small" data-picker aria-expanded="${picker.open}">${picker.open ? 'Close list' : d ? 'Change device' : 'Choose device'}</button>
        ${picker.open ? `<input type="text" class="node-search" data-device-search placeholder="Search name, maker or chip" aria-label="Search mesh devices" value="${esc(picker.query)}">
        <div class="node-list" data-devices>${nodeListHtml(ctx.catalog(), picker.query, form.deviceId)}</div>` : ''}
        ${d && !Number.isFinite(d.txPowerDbm) ? '<p class="note unverified">The power of this device is not verified. Check the TX power below.</p>' : ''}</div>` : ''}
      ${row('Antenna height above ground', num('antennaHeightM', '0.1', 'min="0.5" max="500"'), 'm')}
      ${row('TX power', num('txPowerDbm', 'any', 'min="-20" max="50"'), 'dBm')}
      ${row('Antenna gain', num('antennaGainDbi', 'any', 'min="-20" max="40"'), 'dBi')}
      ${row('Modem preset', `<select data-preset>${opts(presets().map((p) => [p.id, p.name]), preset()?.id)}</select>`)}`;
  }

  function render() {
    if (!user()) {
      box.innerHTML = `<div data-report><h3>Report a spot</h3>
        <p class="note">Did your node get through somewhere, or not? Tell PathLess, and see what it expected there. Your reports show where the predictions are wrong.</p>
        <p class="note">You need to sign in with Discord, because a report shows where you were. Only you and the operator of this site can see it.</p>
        <button class="primary" data-sign-in>Sign in with Discord</button></div>`;
      box.querySelector('[data-sign-in]').addEventListener('click', ctx.signIn);
      return;
    }
    const scroll = box.scrollTop;
    const n = form.node;
    const radios = (name, options, hint) => Object.entries(options).map(([v, l]) => `<label class="chk report-choice"><input type="radio" name="${name}" value="${v}" ${form[name] === v ? 'checked' : ''}>
      <span>${hint ? l[0] : l}${hint ? `<span class="sub">${l[1]}</span>` : ''}</span></label>`).join('');
    box.innerHTML = `<form data-report novalidate><h3>Report a spot</h3>
      ${result ? `<div class="card report-result" role="status"><b class="node-name">${esc(nameOf(result.report.node))}</b>${comparison(result)}</div>` : `<p class="note">Say where you were and which node you tried. PathLess saves what it expected next to what happened.</p>`}
      <div class="card"><h4>1. Where were you?</h4>
        <p class="note">${form.at ? `${fmt(form.at.lat, 5)}, ${fmt(form.at.lon, 5)}. Drag the marker with the question mark to correct it.` : 'The closer to the real spot, the better the comparison.'}</p>
        <div class="btnrow"><button type="button" ${form.at ? '' : 'class="primary"'} data-pick>${form.at ? 'Pick again' : 'Pick on the map'}</button>
        ${window.isSecureContext && navigator.geolocation ? '<button type="button" data-locate>Use my location</button>' : ''}</div></div>
      ${form.at ? `<div class="card"><h4>2. Which node did you try to reach?</h4>
        ${n ? `<div class="plan-device"><span class="node-name"><b>${esc(nameOf(n))}</b>, ${NETWORKS[n.network].label}, ${fmt(distanceKm(form.at, n), 1)} km</span>
          <button type="button" class="small" data-change-node>Change node</button>
          ${n.approximate ? '<p class="note unverified">The position of this node is approximate, so the comparison is too.</p>' : ''}</div>`
    : `<input type="text" class="node-search" data-node-search placeholder="Search name or id" aria-label="Search known nodes" value="${esc(nodeQuery)}">
          <div class="node-list" data-nodes></div>`}</div>` : ''}
      ${form.at && n ? `<div class="card"><h4>3. Did you and this node hear each other?</h4>
        <div role="radiogroup" aria-label="Did you and this node hear each other?">${radios('outcome', OUTCOMES, true)}</div>
        <div data-snr class="${form.outcome === 'direct' ? '' : 'hidden'}">${row('SNR your device showed', num('snrDb', 'any', 'min="-30" max="30" placeholder="optional"'), 'dB')}</div>
        <h4>Where was your antenna?</h4>
        <div role="radiogroup" aria-label="Where was your antenna?">${radios('place', PLACES)}</div>
        ${radioHtml()}
        <details ${form.nodeHeightM != null || form.note ? 'open' : ''}><summary>More, if you know it</summary>
          ${row("Height of the node's antenna", num('nodeHeightM', '0.1', 'min="0.5" max="500" placeholder="assumed 5"'), 'm')}
          <p class="note"><label for="report-note">Note</label></p>
          <textarea id="report-note" data-bind="note" maxlength="300" rows="2"></textarea></details>
        <div class="btnrow"><button class="primary" ${working ? 'disabled' : ''}>Send report</button></div></div>` : ''}
      <p class="note">This site stores the place, your antenna and what you enter here, under your Discord login. Only you and the operator of this site can see it.</p></form>
      <div class="card"><h4>My reports</h4><div data-mine></div></div>`;
    ctx.bind(box, form, (key) => {
      if (LIMITS[key]) { const [min, max, fallback, unit] = LIMITS[key]; ctx.keepInRange(form, key, min, max, fallback, unit); }
      if (OPTIONAL[key] && form[key] != null) { const [min, max, unit] = OPTIONAL[key]; ctx.keepInRange(form, key, min, max, null, unit); }
      if (key !== 'note') box.querySelector(`[data-bind="${key}"]`).value = form[key] ?? '';
      remember();
    });
    const on = (sel, event, f) => box.querySelector(sel)?.addEventListener(event, f);
    on('form', 'submit', (e) => { e.preventDefault(); send(); });
    on('[data-pick]', 'click', ctx.pick);
    on('[data-locate]', 'click', (e) => locate(e.target));
    on('[data-change-node]', 'click', () => { form.node = null; render(); box.querySelector('[data-node-search]')?.focus({ preventScroll: true }); });
    on('[data-node-search]', 'input', (e) => { nodeQuery = e.target.value; box.querySelector('[data-nodes]').replaceChildren(...nodeRows()); });
    // Enter in a search field would send the form.
    for (const el of box.querySelectorAll('.node-search')) el.addEventListener('keydown', (e) => { if (e.key === 'Enter') e.preventDefault(); });
    for (const el of box.querySelectorAll('input[type=radio]')) {
      el.addEventListener('change', () => {
        form[el.name] = el.value;
        box.querySelector('[data-snr]').classList.toggle('hidden', form.outcome !== 'direct');
        remember();
      });
    }
    on('[data-preset]', 'change', (e) => { form.presets[n.network] = e.target.value; remember(); });
    on('[data-picker]', 'click', () => { picker = { open: !picker.open, query: '' }; render(); if (picker.open && !isTouch()) box.querySelector('[data-device-search]').focus({ preventScroll: true }); });
    on('[data-device-search]', 'input', (e) => { picker.query = e.target.value; box.querySelector('[data-devices]').innerHTML = nodeListHtml(ctx.catalog(), picker.query, form.deviceId); });
    on('[data-devices]', 'click', (e) => {
      const id = e.target.closest('button')?.dataset.node;
      const d = ctx.catalog().nodes.find((x) => x.id === id);
      if (!d) return;
      form.deviceId = d.id;
      if (Number.isFinite(d.txPowerDbm)) form.txPowerDbm = d.txPowerDbm;
      if (Number.isFinite(d.stockAntennaGainDbi)) form.antennaGainDbi = d.stockAntennaGainDbi;
      picker = { open: false, query: '' };
      remember();
      render();
    });
    box.querySelector('[data-nodes]')?.replaceChildren(...nodeRows());
    renderMine();
    if (form.at) loadNodes();
    if (!mine && !mineProblem) loadMine();
    box.scrollTop = scroll;
  }

  return {
    render(el) { box = el; render(); },
    /** The toolbar button: straight to the map, or to the sign-in card. */
    start() { if (user()) ctx.pick(); else ctx.open(); },
    /** A place picked on the map. */
    placed(lat, lon) { setPlace(lat, lon); ctx.open(); },
    /** From a node's popup. */
    about(node) {
      form.node = node;
      result = null;
      if (user() && !form.at) ctx.pick(); else ctx.open();
    },
    /** Signed in or out. Nobody else at this browser should see where the last person was. */
    userChanged() {
      if (user()?.name === whose) return;
      whose = user()?.name;
      mine = result = null;
      mineProblem = '';
      if (!user()) { Object.assign(form, { at: null, node: null, outcome: null, snrDb: null, nodeHeightM: null, note: '' }); drawMarker(); }
      if (shown()) render();
    },
  };
}
