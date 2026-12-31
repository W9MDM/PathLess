// Small screens show either the map or the menu, one at a time. The map keeps its
// size underneath the menu, so nothing has to be redrawn when switching. On wide
// screens the classes set here have no effect: styles.css only uses them in a
// media query.

const $ = (s) => document.querySelector(s);

/** 'map' or 'menu'. */
export function showView(view) {
  document.body.classList.toggle('view-menu', view === 'menu');
  for (const b of document.querySelectorAll('#view-switch [data-view]')) {
    b.classList.toggle('active', b.dataset.view === view);
    b.setAttribute('aria-pressed', String(b.dataset.view === view));
  }
}

export const isTouch = () => matchMedia('(pointer: coarse)').matches;

export function initPhone() {
  for (const b of document.querySelectorAll('#view-switch [data-view]')) b.addEventListener('click', () => showView(b.dataset.view));
  const tools = $('#btn-map-tools');
  tools.addEventListener('click', () => {
    const open = $('#map-tools').classList.toggle('open');
    tools.classList.toggle('active', open);
    tools.setAttribute('aria-expanded', String(open));
  });
  showView('map');
}
