// Registered antenna structures on the map (web mode), from the FCC's Antenna
// Structure Registration database. Text fields come from filings: untrusted.

import { esc, fmt } from './html.js';
import { plainText } from './layers.js';

const REGISTRATION_PAGE = 'https://wireless2.fcc.gov/UlsApp/AsrSearch/asrRegistration.jsp?regKey=';
const PREFS_KEY = 'pathless.towers';
const MAX_TOWERS = 50_000;
const MAX_LISTED = 20;
const COLOR = '#ffb020';
const RATIO = 2;

const TYPES = {
  TOWER: 'Tower', LTOWER: 'Lattice tower', GTOWER: 'Guyed tower', MTOWER: 'Monopole', MAST: 'Mast', POLE: 'Pole',
  UPOLE: 'Utility pole', PIPE: 'Pipe', TANK: 'Water or other tank', SILO: 'Silo', STACK: 'Smokestack', SIGN: 'Sign', RIG: 'Rig',
  BRIDG: 'Bridge', TREE: 'Tree', B: 'Building', BANT: 'Building with an antenna', BMAST: 'Building with a mast',
  BPIPE: 'Building with a pipe', BPOLE: 'Building with a pole', BTWR: 'Building with a tower',
};

/** Plain words for an FCC structure code. Arrays look like 3TA2: tower 2 of 3. */
export function typeText(code) {
  if (Object.hasOwn(TYPES, code)) return TYPES[code];
  const array = /^(\d+)[A-Z]?TA(\d+)$/.exec(code ?? '');
  if (array) return `Tower ${array[2]} of ${array[1]} in a broadcast array`;
  return plainText(code, 10) ?? 'not given';
}

/** Usable towers from the server's reply. */
export function cleanTowers(raw) {
  const out = [];
  for (const t of Array.isArray(raw?.towers) ? raw.towers.slice(0, MAX_TOWERS) : []) {
    if (!t || !Number.isInteger(t.id) || !Number.isFinite(t.lat) || !Number.isFinite(t.lon) || Math.abs(t.lat) > 90 || Math.abs(t.lon) > 180
      || !(t.heightM > 0)) continue;
    out.push({
      id: t.id, lat: t.lat, lon: t.lon, heightM: t.heightM,
      registration: plainText(t.registration, 10) ?? '',
      groundM: Number.isFinite(t.groundM) ? t.groundM : null,
      type: typeof t.type === 'string' ? t.type : null,
      city: plainText(t.city, 40),
      state: plainText(t.state, 2),
      changing: t.status === 'changeApproved',
    });
  }
  return out;
}

/** A height to start from: half way up, because the top is usually taken, and no more than 50 m. */
export function suggestedHeight(heightM) {
  return Math.max(1, Math.min(50, Math.floor(heightM / 2)));
}

// The style has no font source, so counts are drawn into icons.
function drawIcon(count = null) {
  const size = count ? 34 + Math.max(0, count.length - 3) * 6 : 22;
  const c = document.createElement('canvas');
  c.width = c.height = size * RATIO;
  const g = c.getContext('2d');
  g.scale(RATIO, RATIO);
  const m = size / 2;
  g.beginPath();
  if (count) g.arc(m, m, m - 2, 0, Math.PI * 2);
  else { g.moveTo(m, 2); g.lineTo(m + 7, size - 2); g.lineTo(m - 7, size - 2); g.closePath(); }
  g.fillStyle = COLOR;
  g.fill();
  g.lineWidth = 2;
  g.strokeStyle = '#0f1722';
  g.stroke();
  if (count) {
    g.fillStyle = '#0f1722';
    g.font = '700 11px sans-serif';
    g.textAlign = 'center';
    g.textBaseline = 'middle';
    g.fillText(count, m, m + 0.5);
  }
  return c;
}

/**
 * Set up the tower layer, off until the user switches it on. `idle()` says whether a map click may
 * open a popup and `addAsSite(tower, heightM)` adds a site there.
 */
export async function initTowers({ mapView, box, call, idle, addAsSite }) {
  let on = false;
  try { on = localStorage.getItem(PREFS_KEY) === 'on'; } catch { /* storage unavailable */ }
  let towers = null;
  let info = {};
  let loading = false;
  let failure = '';
  let popup = null;

  box.innerHTML = `<label class="chk"><input type="checkbox" id="towers-on" ${on ? 'checked' : ''}>
      <img src="${drawIcon().toDataURL()}" width="18" height="18" alt=""> Registered towers <span class="nl-count" id="towers-count"></span></label>
    <div id="towers-status" class="note" role="status"></div>`;
  const q = (sel) => box.querySelector(sel);
  box.classList.remove('hidden');

  await mapView.ready;
  const { map } = mapView;
  map.on('styleimagemissing', ({ id }) => {
    if (!id.startsWith('tower:') || map.hasImage(id)) return;
    const c = drawIcon(id.slice('tower:'.length) || null);
    map.addImage(id, c.getContext('2d').getImageData(0, 0, c.width, c.height), { pixelRatio: RATIO });
  });
  map.addSource('towers', { type: 'geojson', data: { type: 'FeatureCollection', features: [] }, cluster: true, clusterRadius: 50, clusterMaxZoom: 11 });
  // Under the mesh nodes, which matter more.
  map.addLayer({
    id: 'towers', type: 'symbol', source: 'towers',
    layout: {
      'icon-image': ['concat', 'tower:', ['case', ['has', 'point_count'], ['to-string', ['get', 'point_count_abbreviated']], '']],
      'icon-allow-overlap': true,
      'icon-ignore-placement': true,
    },
  }, map.getLayer('nodes-meshcore') ? 'nodes-meshcore' : undefined);
  map.on('mouseenter', 'towers', () => { if (!map.getCanvas().style.cursor) map.getCanvas().style.cursor = 'pointer'; });
  map.on('mouseleave', 'towers', () => { if (map.getCanvas().style.cursor === 'pointer') map.getCanvas().style.cursor = ''; });

  const showPopup = (picked) => {
    popup?.remove();
    const el = document.createElement('div');
    popup = new maplibregl.Popup({ maxWidth: '320px', className: 'node-popup tower-popup' }).setLngLat([picked[0].lon, picked[0].lat]).setDOMContent(el);
    // Which side the popup opens to depends on its size, so place it after filling it.
    const place = () => (popup.isOpen() ? popup.setLngLat(popup.getLngLat()) : popup.addTo(map));
    const one = (t) => {
      el.innerHTML = towerCard(t) + (picked.length > 1 ? '<button class="small" data-back>Back to list</button>' : '');
      const height = el.querySelector('input');
      el.querySelector('form').addEventListener('submit', (e) => {
        e.preventDefault();
        popup.remove();
        addAsSite(t, height.valueAsNumber);
      });
      el.querySelector('[data-back]')?.addEventListener('click', many);
      place();
    };
    const many = () => {
      el.innerHTML = `<b>${picked.length} towers here</b><div class="nl-list">${picked.slice(0, MAX_LISTED).map((t, i) =>
        `<button data-i="${i}">${esc(typeText(t.type))} <span class="sub">${fmt(t.heightM, 0)} m, ${esc(t.registration)}</span></button>`).join('')}</div>
        ${picked.length > MAX_LISTED ? `<p class="note">and ${picked.length - MAX_LISTED} more. Zoom in to separate them.</p>` : ''}`;
      for (const b of el.querySelectorAll('[data-i]')) b.addEventListener('click', () => one(picked[+b.dataset.i]));
      place();
    };
    if (picked.length > 1) many(); else one(picked[0]);
  };

  map.on('click', async (e) => {
    if (!on || !idle() || e.originalEvent._placing) return;
    const nodeLayers = ['nodes-meshcore', 'nodes-meshtastic'].filter((id) => map.getLayer(id));
    if (nodeLayers.length && map.queryRenderedFeatures(e.point, { layers: nodeLayers }).length) return;
    const hits = map.queryRenderedFeatures(e.point, { layers: ['towers'] });
    if (!hits.length) return;
    const cluster = hits.find((h) => h.properties.cluster);
    if (cluster) {
      const zoom = await map.getSource('towers').getClusterExpansionZoom(cluster.properties.cluster_id);
      map.easeTo({ center: cluster.geometry.coordinates, zoom });
      return;
    }
    const picked = [...new Set(hits.map((h) => towers?.[h.properties.i]).filter(Boolean))];
    if (picked.length) showPopup(picked);
  });

  const render = () => {
    const shown = on ? towers ?? [] : [];
    map.getSource('towers').setData({
      type: 'FeatureCollection',
      features: shown.map((t, i) => ({ type: 'Feature', properties: { i }, geometry: { type: 'Point', coordinates: [t.lon, t.lat] } })),
    });
    q('#towers-count').textContent = on && towers ? String(towers.length) : '';
    const published = Date.parse(info.published);
    q('#towers-status').textContent = !on ? '' : [
      loading && 'Loading',
      failure && `Could not load: ${failure}`,
      info.error && `${plainText(info.error, 200)}.`,
      towers && !towers.length && !info.error && 'The server has no list yet. Switch this off and on again in a few minutes.',
      towers?.length && `FCC registrations${Number.isNaN(published) ? '' : ` of ${new Date(published).toLocaleDateString()}`}. Being listed does not mean the owner allows a node.`,
    ].filter(Boolean).join(' ');
  };

  const load = async () => {
    if (!on || loading || towers?.length) return;
    loading = true;
    failure = '';
    render();
    try {
      const raw = await call('towers');
      if (!Array.isArray(raw?.towers)) throw new Error('the server sent an unexpected reply.');
      towers = cleanTowers(raw);
      info = raw;
    } catch (e) { failure = e.message; }
    loading = false;
    render();
  };

  q('#towers-on').addEventListener('change', (e) => {
    on = e.target.checked;
    try { localStorage.setItem(PREFS_KEY, on ? 'on' : 'off'); } catch { /* storage unavailable */ }
    if (!on) popup?.remove();
    render();
    load();
  });
  load();
}

function towerCard(t) {
  const line = (k, v) => `<tr><td>${k}</td><td>${v}</td></tr>`;
  const place = [t.city, t.state].filter(Boolean).join(', ');
  const feet = (m) => `${fmt(m, 0)} m (${fmt(m / 0.3048, 0)} ft)`;
  return `<b class="node-name">${esc(typeText(t.type))}</b>
    <table class="kv">
      ${line('Height above ground', feet(t.heightM))}
      ${t.groundM == null ? '' : line('Ground above sea level', feet(t.groundM))}
      ${line('Near', esc(place) || 'not given')}
      ${line('Position', `${fmt(t.lat, 5)}, ${fmt(t.lon, 5)}`)}
      ${line('Registration', `<a href="${REGISTRATION_PAGE}${t.id}" target="_blank" rel="noopener noreferrer">${esc(t.registration)} at the FCC</a>`)}
    </table>
    ${t.changing ? '<p class="unverified">A change to this structure was approved, so the height may be the planned one.</p>' : ''}
    <p class="unverified">Being listed does not mean the owner allows a node. Ask the owner first.</p>
    <form><label class="tower-height">Antenna height <input type="number" required min="0.5" max="${esc(t.heightM)}" step="any" value="${suggestedHeight(t.heightM)}"> m</label>
      <p class="note">This is only a starting point, at most half way up. Enter the height you could really use.</p>
      <button class="primary" data-add>Add as site at this height</button></form>`;
}
