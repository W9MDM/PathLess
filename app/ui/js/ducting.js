// Ducting forecast (web mode): how much further radio reaches than normal in the
// coming two days. The server works it out from NOAA's HRRR weather model.

import { esc, fmt } from './html.js';

const PREFS_KEY = 'pathless.ducting';
const REFRESH_MS = 10 * 60_000;
const HOUR_MS = 3_600_000;
const STEP_MS = 700;
const OPACITY = 0.6;
const WORDS = [[8, 'Much further than normal'], [5, 'Further than normal'], [2, 'A little further than normal'], [0, 'About normal']];

export const scoreWords = (score) => WORDS.find(([from]) => score >= from)[1];

/** Words for how far the radio horizon is from normal. */
export function reachText(percent) {
  if (Math.abs(percent) < 3) return 'Radio horizon about as far as normal';
  return `Radio horizon about ${Math.abs(percent)}% ${percent > 0 ? 'further' : 'nearer'} than normal`;
}

/** The best hour of a place from `from` on, or null when no hour is better than normal. */
export function bestHour(hours, from) {
  const better = hours.filter((h) => Date.parse(h.time) >= from && h.score >= 2);
  return better.reduce((best, h) => (!best || h.extraPercent > best.extraPercent ? h : best), null);
}

const clock = (ms) => new Date(ms).toLocaleString([], { weekday: 'short', hour: 'numeric' });
const thisHour = () => Math.floor(Date.now() / HOUR_MS) * HOUR_MS;
const validIndex = (v) => Array.isArray(v?.hours) && v.hours.length > 0 && v.hours.every((h) => Number.isFinite(Date.parse(h)))
  && Array.isArray(v.bounds) && v.bounds.length === 4 && v.bounds.every(Number.isFinite) && /^\/api\/ducting\/\d+$/.test(v.images);

/**
 * `ctx`: mapView, call, toast, layerBox and bar (elements to fill), allowPoint(lngLat), pick() to let
 * the person choose a place on the map, and open() to show the tab.
 */
export function createDucting(ctx) {
  const { mapView, call, toast } = ctx;
  let on = false;
  try { on = localStorage.getItem(PREFS_KEY) === 'on'; } catch { /* storage unavailable */ }
  let info = null;
  let loadedAt = 0;
  let loading = false;
  let problem = '';
  let hour = 0; // position in info.hours
  let timer = null;
  let images = new Map(); // hour -> promise of a blob address
  let drawn = 0;
  let box = null;
  let at = null;
  let marker = null;
  let spot = null;
  let spotProblem = '';
  let asked = 0;

  const first = () => Math.max(0, Math.min(info.hours.length - 1, info.hours.findIndex((h) => Date.parse(h) >= thisHour())));
  const timeOf = (h) => Date.parse(info.hours[h]);
  const shown = () => !!box?.isConnected && box.querySelector('[data-ducting]') != null;

  // -------------------------------------------------------------- data ---
  async function load() {
    if (loading) return;
    loading = true;
    try {
      const got = await call('ducting');
      if (!validIndex(got)) throw new Error('the server sent an unexpected reply.');
      const before = info && timeOf(hour);
      if (got.images !== info?.images) forgetImages();
      info = got;
      const same = info.hours.findIndex((h) => Date.parse(h) === before);
      hour = Math.max(first(), same);
      problem = '';
      if (at && spot?.run !== info.run) loadSpot();
    } catch (e) {
      problem = e.message;
      if (info && Date.parse(info.hours.at(-1)) < Date.now()) { info = null; forgetImages(); }
    }
    loadedAt = Date.now();
    loading = false;
    renderAll();
  }

  function refresh() {
    if (document.hidden || !(on || shown())) return;
    if (Date.now() - loadedAt >= REFRESH_MS) load();
    else if (info && hour < first()) { hour = first(); renderAll(); }
  }

  function forgetImages() {
    for (const p of images.values()) p.then((u) => URL.revokeObjectURL(u), () => {});
    images = new Map();
  }

  function imageOf(h) {
    if (!images.has(h)) {
      const p = fetch(`${info.images}/${h}.png`, { credentials: 'same-origin' }).then(async (r) => {
        if (!r.ok) throw Object.assign(new Error('The map of this hour could not be loaded'), { status: r.status });
        return URL.createObjectURL(await r.blob());
      });
      p.catch(() => images.delete(h));
      images.set(h, p);
    }
    return images.get(h);
  }

  // --------------------------------------------------------------- map ---
  async function draw() {
    const { map } = mapView;
    const mine = ++drawn;
    await mapView.ready;
    if (!on || !info) {
      if (map.getLayer('ducting')) map.setLayoutProperty('ducting', 'visibility', 'none');
      return;
    }
    let url;
    try { url = await imageOf(hour); } catch (e) {
      if (mine !== drawn) return;
      stop();
      if (e.status === 404) load(); else toast(e.message, 'error');
      return;
    }
    if (mine !== drawn) return;
    const [west, south, east, north] = info.bounds;
    const coordinates = [[west, north], [east, north], [east, south], [west, south]];
    const src = map.getSource('ducting');
    if (src) src.updateImage({ url, coordinates });
    else {
      map.addSource('ducting', { type: 'image', url, coordinates });
      map.addLayer({ id: 'ducting', type: 'raster', source: 'ducting', paint: { 'raster-opacity': OPACITY, 'raster-fade-duration': 0, 'raster-resampling': 'nearest' } },
        map.getLayer('coverage') ? 'coverage' : 'area-fill');
    }
    map.setLayoutProperty('ducting', 'visibility', 'visible');
  }

  function stop() {
    clearTimeout(timer);
    timer = null;
    renderBar();
  }

  function play() {
    if (hour >= info.hours.length - 1) hour = first();
    const step = async () => {
      if (hour >= info.hours.length - 1) { stop(); return; }
      // A slow connection slows the steps down instead of skipping hours.
      try { await imageOf(hour + 1); } catch { /* draw() reports it */ }
      if (timer === null) return;
      setHour(hour + 1);
      timer = setTimeout(step, STEP_MS);
    };
    timer = setTimeout(step, STEP_MS);
    renderAll();
  }

  function setHour(h) {
    hour = h;
    renderBar();
    renderSpot();
    draw();
  }

  function turn(value) {
    on = value;
    try { localStorage.setItem(PREFS_KEY, on ? 'on' : 'off'); } catch { /* storage unavailable */ }
    if (!on) stop();
    if (on && !info) load();
    renderAll();
  }

  ctx.layerBox.innerHTML = `<label class="chk"><input type="checkbox" id="ducting-on"> Ducting forecast</label>
    <div class="note" data-state role="status"></div>`;
  ctx.layerBox.classList.remove('hidden');
  ctx.layerBox.querySelector('input').addEventListener('change', (e) => turn(e.target.checked));

  ctx.bar.innerHTML = `<div class="duct-controls"><button data-play></button>
      <input type="range" step="1" aria-label="Hour of the forecast"><output></output></div>
    <div class="duct-legend"></div>`;
  const slider = ctx.bar.querySelector('input');
  slider.addEventListener('input', () => { clearTimeout(timer); timer = null; setHour(+slider.value); });
  ctx.bar.querySelector('[data-play]').addEventListener('click', () => (timer === null ? play() : stop()));

  function renderBar() {
    const visible = on && !!info;
    ctx.bar.classList.toggle('hidden', !visible);
    if (!visible) return;
    Object.assign(slider, { min: first(), max: info.hours.length - 1, value: hour });
    slider.setAttribute('aria-valuetext', clock(timeOf(hour)));
    ctx.bar.querySelector('output').textContent = clock(timeOf(hour));
    const button = ctx.bar.querySelector('[data-play]');
    button.textContent = timer === null ? '▶' : '❚❚';
    button.setAttribute('aria-label', timer === null ? 'Play the forecast' : 'Pause');
    ctx.bar.querySelector('.duct-legend').innerHTML = (Array.isArray(info.legend) ? info.legend : [])
      .filter((l) => /^#[0-9a-f]{6}$/.test(l?.color)).map((l) => `<span><i style="background:${l.color}"></i>${esc(l.label)}</span>`).join('');
  }

  // -------------------------------------------------------------- spot ---
  async function loadSpot() {
    const mine = ++asked;
    spotProblem = '';
    try {
      const got = await call('ducting_point', { lat: at.lat, lon: at.lon });
      if (mine !== asked) return;
      spot = got;
    } catch (e) {
      if (mine !== asked) return;
      spot = null;
      spotProblem = e.message;
    }
    renderSpot();
  }

  function setPlace(lat, lon) {
    at = { lat, lon };
    spot = null;
    if (!marker) {
      const el = document.createElement('div');
      el.className = 'duct-marker';
      el.title = 'Place of the ducting forecast';
      marker = new maplibregl.Marker({ element: el, draggable: true });
      marker.on('dragend', () => {
        const ll = marker.getLngLat();
        if (ctx.allowPoint(ll)) setPlace(ll.lat, ll.lng); else marker.setLngLat([at.lon, at.lat]);
      });
    }
    marker.setLngLat([lon, lat]).addTo(mapView.map);
    ctx.open();
    // On a phone the answer would be below the fold.
    loadSpot().then(() => { if (shown()) box.querySelector('[data-spot]').scrollIntoView({ block: 'nearest' }); });
  }

  function forgetPlace() {
    at = spot = null;
    spotProblem = '';
    asked++;
    marker?.remove();
    renderPanel();
  }

  function locate(button) {
    button.disabled = true;
    navigator.geolocation.getCurrentPosition(({ coords }) => {
      button.disabled = false;
      if (ctx.allowPoint({ lat: coords.latitude, lng: coords.longitude })) setPlace(coords.latitude, coords.longitude);
    }, () => {
      button.disabled = false;
      toast('Your location could not be used. Pick the place on the map.', 'error');
    }, { timeout: 15_000, maximumAge: 10 * 60_000 });
  }

  function spotHtml() {
    if (!at) return '';
    if (spotProblem) return `<p class="note over">${esc(spotProblem)}</p>`;
    if (!spot || !info) return '<p class="note">Loading…</p>';
    const from = timeOf(first());
    const hours = spot.hours.filter((h) => Date.parse(h.time) >= from);
    const now = hours.find((h) => Date.parse(h.time) === timeOf(hour)) ?? hours[0];
    if (!now) return '<p class="note">There is no forecast for this hour.</p>';
    const best = bestHour(hours, from);
    const s = now.steepest;
    const line = (k, v) => `<tr><td>${k}</td><td>${v}</td></tr>`;
    return `<div class="card duct-now"><div class="sub">${esc(clock(Date.parse(now.time)))}</div>
        <div class="duct-head"><b>${scoreWords(now.score)}</b><span>${now.score}<small>/10</small></span></div>
        <div>${reachText(now.extraPercent)}.</div>
        ${now.ductsNearbyPercent > 0 || now.ductTraps915 ? '<p class="duct-flag">Ducting possible. The model has a layer within about 36 km that can trap 915 MHz.</p>' : ''}</div>
      <div class="duct-bars" role="group" aria-label="Score by hour">${hours.map((h) => {
        const t = Date.parse(h.time), i = info.hours.findIndex((x) => Date.parse(x) === t);
        const label = `${clock(t)}: ${h.score} of 10${h.ductsNearbyPercent > 0 ? ', ducting possible' : ''}`;
        return `<button data-hour="${i}" class="${i === hour ? 'selected' : ''} ${h.ductsNearbyPercent > 0 ? 'duct' : ''}" title="${esc(label)}" aria-label="${esc(label)}"><i style="height:${6 + h.score * 9.4}%"></i></button>`;
      }).join('')}</div>
      <p class="note">${best ? `Best hour: ${esc(clock(Date.parse(best.time)))}, ${best.score} of 10.` : 'No hour looks better than normal.'} Pink bars: ducting possible.</p>
      <table class="kv">
        ${line('Bending, lowest 1 km', `${fmt(now.gradient1km, 0)} N/km (normal is -39)`)}
        ${line('Steepest layer', `${fmt(s.gradient, 0)} N/km, ${fmt(s.baseM, 0)} to ${fmt(s.topM, 0)} m up`)}
        ${line('Temperature inversion', now.inversionC >= 0.5 ? `${fmt(now.inversionC, 1)} °C warmer above` : 'none')}
      </table>`;
  }

  function renderSpot() {
    if (!shown()) return;
    const el = box.querySelector('[data-spot]');
    const focused = el.contains(document.activeElement) ? document.activeElement.dataset.hour : null;
    el.innerHTML = spotHtml();
    for (const b of el.querySelectorAll('[data-hour]')) b.addEventListener('click', () => { clearTimeout(timer); timer = null; setHour(+b.dataset.hour); });
    if (focused != null) el.querySelector('.duct-bars .selected')?.focus({ preventScroll: true });
  }

  function stateText() {
    if (!info) return loading || !loadedAt ? 'Loading' : problem;
    return `Weather model run of ${new Date(info.run).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' })}.${problem ? ` Could not refresh: ${problem}` : ''}`;
  }

  function renderPanel() {
    if (!shown()) return;
    box.innerHTML = `<div data-ducting><h3>Ducting forecast</h3>
      <p class="note">On some nights the air bends radio waves back down and they carry much further than usual. This shows when, for the coming two days.</p>
      <label class="chk"><input type="checkbox" data-on ${on ? 'checked' : ''}> Show on the map</label>
      <p class="note" data-state></p>
      <h4>Check a place</h4>
      <div class="btnrow">${navigator.geolocation && isSecureContext ? '<button data-locate>Use my location</button>' : ''}<button data-pick>Pick on the map</button>${at ? '<button data-forget>Remove</button>' : ''}</div>
      <div data-spot></div>
      <h4>What to expect</h4>
      <p class="note">A forecast, not a promise. Against 248 weather balloons it gave a fair idea of how much the air bends waves, better 12 hours ahead than 36. It is poor at saying exactly where a duct forms. It has not been checked against real mesh links.</p>
      <p class="note">Results on the other tabs assume normal air and do not include this. Do not plan a node around one good night.</p>
      <p class="note">Weather model: <a href="https://rapidrefresh.noaa.gov/hrrr/" target="_blank" rel="noopener noreferrer">NOAA HRRR</a>, 3 km grid. The forecast is worked out by PathLess, not by NOAA. The place you check is not stored.</p></div>`;
    const q = (s) => box.querySelector(s);
    q('[data-state]').textContent = stateText();
    q('[data-on]').addEventListener('change', (e) => turn(e.target.checked));
    q('[data-locate]')?.addEventListener('click', (e) => locate(e.target));
    q('[data-pick]').addEventListener('click', ctx.pick);
    q('[data-forget]')?.addEventListener('click', forgetPlace);
    renderSpot();
  }

  function renderAll() {
    ctx.layerBox.querySelector('input').checked = on;
    ctx.layerBox.querySelector('[data-state]').textContent = on ? stateText() : '';
    renderBar();
    renderPanel();
    draw();
  }

  setInterval(refresh, 60_000);
  document.addEventListener('visibilitychange', refresh);
  renderAll();
  if (on) load();

  return {
    render(el) {
      box = el;
      box.innerHTML = '<div data-ducting></div>';
      renderPanel();
      if (!info || Date.now() - loadedAt >= REFRESH_MS) load();
    },
    placed: setPlace,
  };
}
