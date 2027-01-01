// Known MeshCore and Meshtastic nodes on the map (web mode). Every node field
// was typed in by a stranger and received over the air: treat it as untrusted.

import { esc, fmt } from './html.js';

export const NETWORKS = {
  meshcore: { label: 'MeshCore', letter: 'C', color: '#b38cff' },
  meshtastic: { label: 'Meshtastic', letter: 'M', color: '#4fd1c5' },
};
const NET_IDS = Object.keys(NETWORKS);
export const AGE_CHOICES = [[1, '1 day'], [3, '3 days'], [7, '7 days'], [14, '14 days'], [30, '30 days']];

const REFRESH_MS = 5 * 60_000;
const MAX_NODES = 50_000;
const MAX_LISTED = 20;
const PREFS_KEY = 'pathless.nodeLayers';
const DAY_MS = 86_400_000;

// ------------------------------------------------------------------ data ---
/** Plain text without control characters or the marks that reorder text on screen. */
export function plainText(v, max = 80) {
  if (typeof v !== 'string') return null;
  const s = v.replace(/[\p{Cc}\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff]/gu, ' ').trim();
  return [...s].slice(0, max).join('') || null;
}

/** Usable nodes from a node_layers reply. */
export function cleanNodes(raw) {
  const out = [];
  for (const n of Array.isArray(raw?.nodes) ? raw.nodes.slice(0, MAX_NODES) : []) {
    if (!n || !Object.hasOwn(NETWORKS, n.network) || !Number.isFinite(n.lat) || !Number.isFinite(n.lon) || Math.abs(n.lat) > 90 || Math.abs(n.lon) > 180) continue;
    const heard = Date.parse(n.lastHeard);
    out.push({
      id: plainText(n.id) ?? '',
      network: n.network,
      name: plainText(n.name),
      role: plainText(n.role),
      hwModel: plainText(n.hwModel),
      lat: n.lat,
      lon: n.lon,
      altitudeM: Number.isFinite(n.altitudeM) ? n.altitudeM : null,
      lastHeard: Number.isNaN(heard) ? null : heard,
      approximate: n.positionApproximate === true,
      sources: (Array.isArray(n.sources) ? n.sources : []).slice(0, 10).map((s) => plainText(s)).filter(Boolean),
    });
  }
  return out;
}

export function heardWithin(node, days, now) {
  return node.lastHeard != null && now - node.lastHeard <= days * DAY_MS;
}

export function ago(ms, now) {
  const min = Math.max(0, Math.round((now - ms) / 60_000));
  if (min < 1) return 'just now';
  if (min < 60) return `${min} min ago`;
  const h = Math.round(min / 60);
  if (h < 48) return `${h} h ago`;
  return `${Math.round(h / 24)} days ago`;
}

const normal = (s) => String(s).toLowerCase().replace(/[^a-z0-9]/g, '');

/** Catalog nodes whose hwModels list names this hardware model. */
export function matchHardware(catalog, hwModel) {
  const want = normal(hwModel ?? '');
  if (!want) return [];
  return (catalog?.nodes || []).filter((n) => Array.isArray(n.hwModels) && n.hwModels.some((h) => normal(h) === want));
}

// ----------------------------------------------------------------- icons ---
// The style has no font source, so counts and letters are drawn into icons.
const RATIO = 2;

function drawIcon(net, { count = null, approximate = false }) {
  const { color, letter } = NETWORKS[net];
  const text = count ?? letter;
  const size = count ? 34 + Math.max(0, text.length - 3) * 6 : 22;
  const c = document.createElement('canvas');
  c.width = c.height = size * RATIO;
  const g = c.getContext('2d');
  g.scale(RATIO, RATIO);
  const m = size / 2, r = m - 2;
  g.beginPath();
  if (net === 'meshcore') { g.moveTo(m, m - r); g.lineTo(m + r, m); g.lineTo(m, m + r); g.lineTo(m - r, m); g.closePath(); }
  else g.rect(m - r * 0.8, m - r * 0.8, r * 1.6, r * 1.6);
  g.fillStyle = approximate ? '#0f1722' : color;
  g.fill();
  g.lineWidth = 2;
  g.strokeStyle = approximate ? color : '#0f1722';
  if (approximate) g.setLineDash([3, 2]);
  g.stroke();
  g.fillStyle = approximate ? '#ffffff' : '#0f1722';
  g.font = `700 ${count ? 11 : 10}px sans-serif`;
  g.textAlign = 'center';
  g.textBaseline = 'middle';
  g.fillText(text, m, m + 0.5);
  return c;
}

export function iconUrl(net, options = {}) {
  return drawIcon(net, options).toDataURL();
}

// ------------------------------------------------------------- map layers ---
class NodeMap {
  constructor(map, onNodes) {
    this.map = map;
    this.shown = {};
    this.layerIds = [];
    map.on('styleimagemissing', ({ id }) => {
      const [kind, net, value] = id.split(':');
      if (!Object.hasOwn(NETWORKS, net) || map.hasImage(id)) return;
      const c = drawIcon(net, kind === 'cluster' ? { count: value } : { approximate: value === 'true' });
      map.addImage(id, c.getContext('2d').getImageData(0, 0, c.width, c.height), { pixelRatio: RATIO });
    });
    for (const net of NET_IDS) {
      const source = `nodes-${net}`;
      map.addSource(source, { type: 'geojson', data: { type: 'FeatureCollection', features: [] }, cluster: true, clusterRadius: 45, clusterMaxZoom: 12 });
      map.addLayer({
        id: source, type: 'symbol', source,
        layout: {
          'icon-image': ['case', ['has', 'point_count'],
            ['concat', `cluster:${net}:`, ['to-string', ['get', 'point_count_abbreviated']]],
            ['concat', `node:${net}:`, ['to-string', ['get', 'approximate']]]],
          'icon-allow-overlap': true,
          'icon-ignore-placement': true,
        },
      });
      map.on('mouseenter', source, () => { if (!map.getCanvas().style.cursor) map.getCanvas().style.cursor = 'pointer'; });
      map.on('mouseleave', source, () => { if (map.getCanvas().style.cursor === 'pointer') map.getCanvas().style.cursor = ''; });
      this.layerIds.push(source);
    }
    this.onNodes = onNodes;
  }

  setNodes(net, nodes) {
    this.shown[net] = nodes;
    this.map.getSource(`nodes-${net}`).setData({
      type: 'FeatureCollection',
      features: nodes.map((n, i) => ({ type: 'Feature', properties: { i, approximate: n.approximate }, geometry: { type: 'Point', coordinates: [n.lon, n.lat] } })),
    });
  }

  async click(e) {
    const hits = this.map.queryRenderedFeatures(e.point, { layers: this.layerIds });
    if (!hits.length) return;
    const cluster = hits.find((h) => h.properties.cluster);
    if (cluster) {
      const zoom = await this.map.getSource(cluster.source).getClusterExpansionZoom(cluster.properties.cluster_id);
      this.map.easeTo({ center: cluster.geometry.coordinates, zoom });
      return;
    }
    const nodes = hits.map((h) => this.shown[h.source.slice('nodes-'.length)]?.[h.properties.i]).filter(Boolean);
    this.onNodes([...new Set(nodes)]);
  }
}

// ------------------------------------------------------------------ panel ---
function loadPrefs() {
  let p = null;
  try { p = JSON.parse(localStorage.getItem(PREFS_KEY)); } catch { /* use the defaults */ }
  return {
    on: Object.fromEntries(NET_IDS.map((id) => [id, p?.on?.[id] !== false])),
    maxAgeDays: AGE_CHOICES.some(([d]) => d === p?.maxAgeDays) ? p.maxAgeDays : p?.maxAgeDays === 0 ? 0 : 7,
  };
}

/**
 * Set up the node layers. `idle()` says whether a map click may open a popup,
 * `addAsSite(node)` turns a node into a project site and `cover(node)` also runs its coverage.
 * `report(node)`, when given, starts a signal report about it.
 */
export async function initNodeLayers({ mapView, box, call, idle, addAsSite, cover, report }) {
  const prefs = loadPrefs();
  let nodes = [];
  let networks = [];
  let loadedAt = 0;
  let loading = false;
  let failure = '';
  let popup = null;

  box.innerHTML = `<details open><summary>Known mesh nodes</summary>
    <div id="nl-networks"></div>
    <label class="nl-age">Heard within <select id="nl-age">${AGE_CHOICES.map(([d, l]) => `<option value="${d}">${l}</option>`).join('')}<option value="0">Any time</option></select></label>
    <div id="nl-status" class="note" role="status"></div></details>`;
  const q = (sel) => box.querySelector(sel);
  q('#nl-networks').innerHTML = NET_IDS.map((id) => `
    <label class="chk"><input type="checkbox" data-net="${id}" ${prefs.on[id] ? 'checked' : ''}>
      <img src="${iconUrl(id)}" width="18" height="18" alt=""> ${NETWORKS[id].label} <span class="nl-count" data-count="${id}"></span></label>
    <div class="note over" data-error="${id}"></div>`).join('')
    + `<div class="note nl-key"><img src="${iconUrl('meshcore', { approximate: true })}" width="18" height="18" alt=""> Dashed outline: approximate position</div>`;
  q('#nl-age').value = String(prefs.maxAgeDays);
  box.classList.remove('hidden');

  const showPopup = (picked) => {
    popup?.remove();
    const el = document.createElement('div');
    popup = new maplibregl.Popup({ maxWidth: '320px', className: 'node-popup' }).setLngLat([picked[0].lon, picked[0].lat]).setDOMContent(el).addTo(mapView.map);
    const one = (n) => {
      el.innerHTML = nodeCard(n, Date.now(), !!report) + (picked.length > 1 ? '<button class="small" data-back>Back to list</button>' : '');
      el.querySelector('[data-add]').addEventListener('click', () => { popup.remove(); addAsSite(n); });
      el.querySelector('[data-cover]').addEventListener('click', () => { popup.remove(); cover(n); });
      el.querySelector('[data-report-node]')?.addEventListener('click', () => { popup.remove(); report(n); });
      el.querySelector('[data-back]')?.addEventListener('click', many);
    };
    const many = () => {
      el.innerHTML = `<b>${picked.length} nodes here</b><div class="nl-list">${picked.slice(0, MAX_LISTED).map((n, i) =>
        `<button data-i="${i}">${esc(n.name ?? n.id)} <span class="sub">${NETWORKS[n.network].label}</span></button>`).join('')}</div>
        ${picked.length > MAX_LISTED ? `<p class="note">and ${picked.length - MAX_LISTED} more. Zoom in to separate them.</p>` : ''}`;
      for (const b of el.querySelectorAll('[data-i]')) b.addEventListener('click', () => one(picked[+b.dataset.i]));
    };
    if (picked.length > 1) many(); else one(picked[0]);
  };

  await mapView.ready;
  const layer = new NodeMap(mapView.map, showPopup);
  mapView.map.on('click', (e) => { if (idle() && !e.originalEvent._placing) layer.click(e); });

  const render = () => {
    const now = Date.now();
    let untimed = 0;
    for (const id of NET_IDS) {
      const all = nodes.filter((n) => n.network === id);
      const shown = !prefs.on[id] ? [] : prefs.maxAgeDays ? all.filter((n) => heardWithin(n, prefs.maxAgeDays, now)) : all;
      if (prefs.on[id] && prefs.maxAgeDays) untimed += all.filter((n) => n.lastHeard == null).length;
      layer.setNodes(id, shown);
      q(`[data-count="${id}"]`).textContent = loadedAt ? (prefs.on[id] ? `${shown.length} of ${all.length}` : String(all.length)) : '';
      const err = plainText(networks.find((x) => x?.id === id)?.error, 200);
      q(`[data-error="${id}"]`).textContent = err ? `${NETWORKS[id].label} problem: ${err}` : '';
    }
    // A server without a node feed lists no networks, so there is nothing to choose.
    box.classList.toggle('hidden', loadedAt > 0 && !networks.length && !nodes.length);
    const updated = Math.max(...networks.map((x) => Date.parse(x?.updatedAt)).filter(Number.isFinite));
    q('#nl-status').textContent = [
      failure && `Could not refresh: ${failure}${loadedAt ? ' Showing the last list.' : ''}`,
      loading && !loadedAt && 'Loading',
      Number.isFinite(updated) && `Updated ${ago(updated, now)}.`,
      untimed && `${untimed} with no last heard time are hidden.`,
    ].filter(Boolean).join(' ');
  };

  const load = async () => {
    if (loading) return;
    loading = true;
    render();
    try {
      const raw = await call('node_layers');
      if (!Array.isArray(raw?.nodes)) throw new Error('the server sent an unexpected reply.');
      nodes = cleanNodes(raw);
      networks = Array.isArray(raw.networks) ? raw.networks : [];
      loadedAt = Date.now();
      failure = '';
    } catch (e) { failure = e.message; }
    loading = false;
    render();
  };
  const wanted = () => !document.hidden && NET_IDS.some((id) => prefs.on[id]);
  const loadIfOld = () => { if (wanted() && Date.now() - loadedAt >= REFRESH_MS) load(); };

  const save = () => { try { localStorage.setItem(PREFS_KEY, JSON.stringify(prefs)); } catch { /* storage unavailable */ } };
  for (const c of box.querySelectorAll('[data-net]')) c.addEventListener('change', () => { prefs.on[c.dataset.net] = c.checked; save(); render(); loadIfOld(); });
  q('#nl-age').addEventListener('change', (e) => { prefs.maxAgeDays = Number(e.target.value); save(); render(); });
  document.addEventListener('visibilitychange', loadIfOld);
  setInterval(() => { render(); loadIfOld(); }, 60_000);
  loadIfOld();
}

function nodeCard(n, now, canReport) {
  const line = (k, v) => `<tr><td>${k}</td><td>${v}</td></tr>`;
  const unknown = 'not reported';
  return `<b class="node-name">${esc(n.name ?? 'Unnamed node')}</b>
    ${n.approximate ? '<p class="unverified">Approximate position. The real node may be some distance away.</p>' : ''}
    <table class="kv">
      ${line('Network', NETWORKS[n.network].label)}
      ${line('Id', esc(n.id) || unknown)}
      ${line('Role', esc(n.role ?? unknown))}
      ${line('Model', esc(n.hwModel ?? unknown))}
      ${line('Last heard', n.lastHeard == null ? unknown : `<span title="${esc(new Date(n.lastHeard).toLocaleString())}">${ago(n.lastHeard, now)}</span>`)}
      ${line('Position', `${fmt(n.lat, 5)}, ${fmt(n.lon, 5)}`)}
      ${n.altitudeM == null ? '' : line('Reported altitude', `${fmt(n.altitudeM, 0)} m`)}
      ${line('Source', esc(n.sources.join(', ')) || unknown)}
    </table>
    <div class="btnrow"><button class="primary" data-cover>Coverage from here</button><button data-add>Add as site</button>${canReport && n.id ? '<button data-report-node title="Say whether you and this node heard each other">Report</button>' : ''}</div>`;
}
