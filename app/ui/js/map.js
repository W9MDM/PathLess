// MapLibre map: basemaps, overlays, study-area drawing, site markers, links
// and the coverage image overlay.

import { isDesktop } from './api.js';

const USGS = 'https://basemap.nationalmap.gov/arcgis/rest/services';

export const BASEMAPS = {
  usgsTopo: { name: 'USGS Topo', tiles: [`${USGS}/USGSTopo/MapServer/tile/{z}/{y}/{x}`], maxzoom: 16, attribution: 'USGS The National Map' },
  usgsImageryTopo: { name: 'USGS Imagery + Topo', tiles: [`${USGS}/USGSImageryTopo/MapServer/tile/{z}/{y}/{x}`], maxzoom: 16, attribution: 'USGS The National Map' },
  usgsImagery: { name: 'USGS Imagery', tiles: [`${USGS}/USGSImageryOnly/MapServer/tile/{z}/{y}/{x}`], maxzoom: 16, attribution: 'USGS The National Map' },
  usgsRelief: { name: 'USGS Shaded Relief', tiles: [`${USGS}/USGSShadedReliefOnly/MapServer/tile/{z}/{y}/{x}`], maxzoom: 16, attribution: 'USGS The National Map' },
  osm: { name: 'OpenStreetMap', tiles: ['https://tile.openstreetmap.org/{z}/{x}/{y}.png'], maxzoom: 19, attribution: '© OpenStreetMap contributors' },
};

const NLCD_WMS = 'https://www.mrlc.gov/geoserver/mrlc_display/NLCD_2021_Land_Cover_L48/wms?service=WMS&version=1.1.1&request=GetMap&layers=NLCD_2021_Land_Cover_L48&styles=&format=image/png&transparent=true&srs=EPSG:3857&width=256&height=256&bbox={bbox-epsg-3857}';

// A public web page has to show its map credits openly, with working links.
const WEB_CREDITS = {
  usgs: '<a href="https://www.usgs.gov/programs/national-geospatial-program/national-map" target="_blank" rel="noopener">USGS The National Map</a>',
  osm: '© <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener">OpenStreetMap contributors</a>',
  nlcd: '<a href="https://www.mrlc.gov/" target="_blank" rel="noopener">NLCD / MRLC</a>',
};

export class MapView {
  constructor(container, handlers) {
    this.h = handlers; // { onMapClick, onAreaChanged, onSiteMoved, onSiteClick, onLinkClick, onMouseMove }
    this.siteMarkers = new Map();
    this.vertexMarkers = [];
    this.draft = null; // in-progress polygon [[lon,lat],...]
    this.mode = 'none';

    const web = !isDesktop();
    const style = {
      version: 8,
      sources: {},
      layers: [],
    };
    for (const [id, b] of Object.entries(BASEMAPS)) {
      style.sources[`bm-${id}`] = { type: 'raster', tiles: b.tiles, tileSize: 256, maxzoom: b.maxzoom, attribution: web ? WEB_CREDITS[id === 'osm' ? 'osm' : 'usgs'] : b.attribution };
      style.layers.push({ id: `bm-${id}`, type: 'raster', source: `bm-${id}`, layout: { visibility: id === 'usgsTopo' ? 'visible' : 'none' } });
    }
    style.sources.hillshade = { type: 'raster', tiles: [`${USGS}/USGSShadedReliefOnly/MapServer/tile/{z}/{y}/{x}`], tileSize: 256, maxzoom: 16, ...(web && { attribution: WEB_CREDITS.usgs }) };
    style.layers.push({ id: 'hillshade', type: 'raster', source: 'hillshade', paint: { 'raster-opacity': 0.35 }, layout: { visibility: 'none' } });
    style.sources.nlcd = { type: 'raster', tiles: [NLCD_WMS], tileSize: 256, attribution: web ? WEB_CREDITS.nlcd : 'NLCD / MRLC' };
    style.layers.push({ id: 'nlcd', type: 'raster', source: 'nlcd', paint: { 'raster-opacity': 0.6 }, layout: { visibility: 'none' } });

    this.map = new maplibregl.Map({
      container,
      style,
      center: [-98.5, 39.5],
      zoom: 4,
      doubleClickZoom: false,
      attributionControl: { compact: !web },
    });
    this.map.addControl(new maplibregl.NavigationControl({ visualizePitch: false }), 'top-right');
    this.map.addControl(new maplibregl.ScaleControl({ unit: 'metric' }), 'bottom-left');

    this.ready = new Promise((resolve) => this.map.on('load', () => { this._initLayers(); resolve(); }));
    this.map.on('click', (e) => this._onClick(e));
    this.map.on('dblclick', (e) => { if (this.mode === 'drawArea') { e.preventDefault(); this.finishDraft(); } });
    this.map.on('mousemove', (e) => {
      if (this.draft) this._renderDraft([e.lngLat.lng, e.lngLat.lat]);
      this.h.onMouseMove?.(e.lngLat);
    });
  }

  _initLayers() {
    const m = this.map;
    const empty = { type: 'FeatureCollection', features: [] };
    m.addSource('region', { type: 'geojson', data: empty });
    m.addLayer({ id: 'region-line', type: 'line', source: 'region', paint: { 'line-color': '#1b2a3d', 'line-width': 1.5, 'line-opacity': 0.6, 'line-dasharray': [2, 3] } });
    m.addSource('area', { type: 'geojson', data: empty });
    m.addLayer({ id: 'area-fill', type: 'fill', source: 'area', paint: { 'fill-color': '#f5a524', 'fill-opacity': 0.08 } });
    m.addLayer({ id: 'area-line', type: 'line', source: 'area', paint: { 'line-color': '#f5a524', 'line-width': 2, 'line-dasharray': [3, 2] } });
    m.addSource('draft', { type: 'geojson', data: empty });
    m.addLayer({ id: 'draft-fill', type: 'fill', source: 'draft', filter: ['==', '$type', 'Polygon'], paint: { 'fill-color': '#3fa7ff', 'fill-opacity': 0.12 } });
    m.addLayer({ id: 'draft-line', type: 'line', source: 'draft', paint: { 'line-color': '#3fa7ff', 'line-width': 2 } });
    m.addLayer({ id: 'draft-pts', type: 'circle', source: 'draft', filter: ['==', '$type', 'Point'], paint: { 'circle-radius': 4, 'circle-color': '#fff', 'circle-stroke-color': '#3fa7ff', 'circle-stroke-width': 2 } });
    m.addSource('links', { type: 'geojson', data: empty });
    m.addLayer({ id: 'links-casing', type: 'line', source: 'links', paint: { 'line-color': '#000', 'line-width': 6, 'line-opacity': 0.45 } });
    m.addLayer({
      id: 'links', type: 'line', source: 'links',
      paint: { 'line-color': ['get', 'color'], 'line-width': ['case', ['get', 'selected'], 4.5, 3] },
    });
    m.on('click', 'links', (e) => { e.originalEvent._handled = true; this.h.onLinkClick?.(e.features[0].properties.id); });
    m.on('mouseenter', 'links', () => { if (this.mode === 'none') m.getCanvas().style.cursor = 'pointer'; });
    m.on('mouseleave', 'links', () => { if (this.mode === 'none') m.getCanvas().style.cursor = ''; });
  }

  /** Show the service region, outline its limit and keep the view near it. */
  async setRegion({ bbox, coreBbox }) {
    const [west, south, east, north] = bbox;
    const limitView = () => {
      // Wide enough that the full height of the region still fits on a wide screen.
      const { clientWidth, clientHeight } = this.map.getContainer();
      const top = Math.min(85, north + 0.5), bottom = Math.max(-85, south - 0.5);
      const fitWidth = ((top - bottom) / Math.cos((Math.max(Math.abs(top), Math.abs(bottom)) * Math.PI) / 180)) * (clientWidth / Math.max(1, clientHeight));
      const half = Math.max((east - west) / 2 + 0.5, fitWidth / 2);
      const mid = (west + east) / 2;
      this.map.setMaxBounds([[mid - half, bottom], [mid + half, top]]);
    };
    limitView();
    this.map.on('resize', limitView);
    this.map.fitBounds([[coreBbox[0], coreBbox[1]], [coreBbox[2], coreBbox[3]]], { padding: 20, duration: 0 });
    await this.ready;
    const ring = [[west, south], [east, south], [east, north], [west, north], [west, south]];
    this.map.getSource('region').setData({ type: 'Feature', properties: {}, geometry: { type: 'LineString', coordinates: ring } });
  }

  setBasemap(id) {
    for (const k of Object.keys(BASEMAPS)) this.map.setLayoutProperty(`bm-${k}`, 'visibility', k === id ? 'visible' : 'none');
  }

  setOverlay(id, on) {
    if (this.map.getLayer(id)) this.map.setLayoutProperty(id, 'visibility', on ? 'visible' : 'none');
  }

  setMode(mode) {
    this.mode = mode;
    this.map.getCanvas().style.cursor = mode === 'none' ? '' : 'crosshair';
    if (mode === 'drawArea') {
      this.draft = [];
      this._renderDraft();
    } else if (this.draft) {
      this.draft = null;
      this._renderDraft();
    }
  }

  _onClick(e) {
    if (e.originalEvent._handled) return;
    // A click that draws or places something must not also open what is under it.
    if (this.mode !== 'none') e.originalEvent._placing = true;
    if (this.mode === 'drawArea') {
      if (this.h.allowPoint?.(e.lngLat) === false) return;
      // Clicking near the first vertex closes the polygon.
      if (this.draft.length >= 3) {
        const first = this.map.project(this.draft[0]);
        if (Math.hypot(first.x - e.point.x, first.y - e.point.y) < 10) { this.finishDraft(); return; }
      }
      this.draft.push([e.lngLat.lng, e.lngLat.lat]);
      this._renderDraft();
      return;
    }
    this.h.onMapClick?.(e.lngLat);
  }

  undoDraftPoint() {
    if (this.draft && this.draft.length) { this.draft.pop(); this._renderDraft(); }
  }

  /** Close the polygon. False, and drawing goes on, with fewer than three points. */
  finishDraft() {
    if (!this.draft) return false;
    // A dblclick also fires two clicks; drop the duplicated trailing vertex.
    const pts = this.draft.filter((p, i, a) => i === 0 || Math.abs(p[0] - a[i - 1][0]) + Math.abs(p[1] - a[i - 1][1]) > 1e-9);
    if (pts.length < 3) { this.draft = pts; this._renderDraft(); return false; }
    this.draft = null;
    this._renderDraft();
    this.h.onAreaChanged?.(pts, true);
    return true;
  }

  _renderDraft(cursor) {
    const src = this.map.getSource('draft');
    if (!src) return;
    const feats = [];
    if (this.draft && this.draft.length) {
      const ring = cursor ? [...this.draft, cursor] : [...this.draft];
      for (const p of this.draft) feats.push({ type: 'Feature', geometry: { type: 'Point', coordinates: p } });
      if (ring.length >= 3) feats.push({ type: 'Feature', geometry: { type: 'Polygon', coordinates: [[...ring, ring[0]]] } });
      else if (ring.length === 2) feats.push({ type: 'Feature', geometry: { type: 'LineString', coordinates: ring } });
    }
    src.setData({ type: 'FeatureCollection', features: feats });
  }

  renderArea(area) {
    const src = this.map.getSource('area');
    if (!src) return;
    src.setData(area.length >= 3
      ? { type: 'Feature', geometry: { type: 'Polygon', coordinates: [[...area, area[0]]] } }
      : { type: 'FeatureCollection', features: [] });
    for (const mk of this.vertexMarkers) mk.remove();
    this.vertexMarkers = area.map((p, i) => {
      const el = document.createElement('div');
      el.className = 'vertex-marker';
      el.title = 'Drag to move · right-click to delete';
      const mk = new maplibregl.Marker({ element: el, draggable: true }).setLngLat(p).addTo(this.map);
      mk.on('drag', () => {
        const ll = mk.getLngLat();
        area[i] = [ll.lng, ll.lat];
        src.setData({ type: 'Feature', geometry: { type: 'Polygon', coordinates: [[...area, area[0]]] } });
      });
      mk.on('dragend', () => {
        const ll = mk.getLngLat();
        if (this.h.allowPoint?.(ll) === false) { area[i] = p; this.renderArea(area); return; }
        this.h.onAreaChanged?.(area, false);
      });
      el.addEventListener('contextmenu', (ev) => {
        ev.preventDefault();
        if (area.length > 3) { area.splice(i, 1); this.h.onAreaChanged?.(area, false); }
      });
      return mk;
    });
  }

  renderSites(sites, selectedId) {
    const seen = new Set();
    sites.forEach((s, idx) => {
      seen.add(s.id);
      let mk = this.siteMarkers.get(s.id);
      if (!mk) {
        const el = document.createElement('div');
        el.className = 'site-marker';
        el.innerHTML = '<span class="num"></span><span class="site-label"></span>';
        mk = new maplibregl.Marker({ element: el, draggable: true }).setLngLat([s.lon, s.lat]).addTo(this.map);
        mk.on('dragend', () => { const ll = mk.getLngLat(); this.h.onSiteMoved?.(s.id, ll.lat, ll.lng); });
        el.addEventListener('click', (ev) => { ev.stopPropagation(); this.h.onSiteClick?.(s.id); });
        this.siteMarkers.set(s.id, mk);
      }
      mk.setLngLat([s.lon, s.lat]);
      const el = mk.getElement();
      el.style.background = s.color;
      el.style.outline = s.id === selectedId ? '3px solid rgba(255,255,255,.55)' : 'none';
      el.querySelector('.num').textContent = idx + 1;
      el.querySelector('.site-label').textContent = s.name;
    });
    for (const [id, mk] of this.siteMarkers) {
      if (!seen.has(id)) { mk.remove(); this.siteMarkers.delete(id); }
    }
  }

  renderLinks(links, sites, selectedId, statusById = {}) {
    const byId = Object.fromEntries(sites.map((s) => [s.id, s]));
    const feats = [];
    for (const l of links) {
      const a = byId[l.siteA], b = byId[l.siteB];
      if (!a || !b) continue;
      const st = statusById[l.id];
      const color = st === 'good' ? '#3ccf7a' : st === 'warn' ? '#f5c542' : st === 'bad' ? '#ff5d5d' : '#e8eef5';
      feats.push({
        type: 'Feature',
        properties: { id: l.id, color, selected: l.id === selectedId },
        geometry: { type: 'LineString', coordinates: [[a.lon, a.lat], [b.lon, b.lat]] },
      });
    }
    this.map.getSource('links')?.setData({ type: 'FeatureCollection', features: feats });
  }

  showCoverage(imageUrl, bounds, opacity) {
    // bounds: [west, south, east, north]
    const coords = [[bounds[0], bounds[3]], [bounds[2], bounds[3]], [bounds[2], bounds[1]], [bounds[0], bounds[1]]];
    const src = this.map.getSource('coverage');
    if (src) {
      src.updateImage({ url: imageUrl, coordinates: coords });
    } else {
      this.map.addSource('coverage', { type: 'image', url: imageUrl, coordinates: coords });
      this.map.addLayer({ id: 'coverage', type: 'raster', source: 'coverage', paint: { 'raster-opacity': opacity, 'raster-resampling': 'nearest' } }, 'area-fill');
    }
  }

  clearCoverage() {
    if (this.map.getLayer('coverage')) this.map.removeLayer('coverage');
    if (this.map.getSource('coverage')) this.map.removeSource('coverage');
  }

  setCoverageOpacity(o) {
    if (this.map.getLayer('coverage')) this.map.setPaintProperty('coverage', 'raster-opacity', o);
  }

  fitTo(points) {
    if (!points.length) return;
    const b = new maplibregl.LngLatBounds(points[0], points[0]);
    for (const p of points) b.extend(p);
    this.map.fitBounds(b, { padding: 80, maxZoom: 14, duration: 600 });
  }
}
