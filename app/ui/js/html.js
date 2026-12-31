// Small helpers for building HTML. Anything that did not come from this code
// has to go through esc().

export const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

export const fmt = (v, d = 1) => (v == null || Number.isNaN(v) ? '\u2014' : Number(v).toFixed(d));
