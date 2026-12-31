// Backend access. In the desktop app every call goes over the Tauri IPC bridge
// (window.__TAURI__ is injected because tauri.conf.json sets
// app.withGlobalTauri = true). In a plain browser the same commands are sent to
// the PathLess web server as POST /api/<command>.

const T = window.__TAURI__;
const desktop = !!(T && T.core);

let config = null; // web_config result, set by connect() in web mode only
const listeners = new Map(); // event name -> Set of handlers (web mode)

const POLL_MIN_MS = 400;
const POLL_MAX_MS = 2000;
const POLL_GIVE_UP_MS = 60_000;

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export function isDesktop() {
  return desktop;
}

/** The server's web_config in web mode, otherwise null. */
export function webConfig() {
  return config;
}

export function hasBackend() {
  return desktop || !!config;
}

/** Read web_config.auth again, for a login made or lost since the page opened. */
export async function refreshAuth() {
  config.auth = (await post('web_config', {})).auth;
}

/** Look for a PathLess web server on this origin. Does nothing in the desktop app. */
export async function connect() {
  if (desktop || !/^https?:$/.test(location.protocol)) return;
  for (let attempt = 0; attempt < 4; attempt++) {
    if (attempt) await sleep(500 * 2 ** attempt);
    try {
      const c = await post('web_config', {});
      if (c?.web === true && Number.isFinite(c.freqMinMhz) && Number.isFinite(c.freqMaxMhz)) {
        config = { ...c, limits: c.limits || {} };
      }
      return;
    } catch (e) {
      if (!e.retryable) return;
    }
  }
}

export async function call(cmd, args = {}) {
  if (config) return post(cmd, args);
  if (!desktop) throw new Error(`Backend unavailable (${cmd}) — run inside the PathLess app`);
  try {
    return await T.core.invoke(cmd, args);
  } catch (e) {
    throw new Error(typeof e === 'string' ? e : (e && e.message) || JSON.stringify(e));
  }
}

export async function listen(event, handler) {
  if (desktop) return T.event.listen(event, (e) => handler(e.payload));
  if (!listeners.has(event)) listeners.set(event, new Set());
  listeners.get(event).add(handler);
  return () => listeners.get(event).delete(handler);
}

export async function openFileDialog(opts) {
  if (!desktop) return null;
  return T.dialog.open(opts);
}

export async function saveFileDialog(opts) {
  if (!desktop) return null;
  return T.dialog.save(opts);
}

// ------------------------------------------------------------ web server ---
async function request(url, init) {
  let res;
  try {
    res = await fetch(url, { credentials: 'same-origin', cache: 'no-store', ...init });
  } catch {
    throw Object.assign(new Error('The PathLess server could not be reached'), { retryable: true });
  }
  if (res.status === 204) return { status: 204, body: null };
  let body;
  try {
    body = await res.json();
  } catch {
    // A proxy error page, or a connection that dropped partway through the body.
    if (res.ok) throw Object.assign(new Error('The server sent an unreadable reply'), { retryable: true });
  }
  if (!res.ok) {
    const msg = typeof body?.error === 'string' && body.error ? body.error : `The server returned an error (${res.status})`;
    const loginRequired = res.status === 401 && body?.loginRequired === true;
    if (loginRequired) emit('login-required');
    throw Object.assign(new Error(msg), { status: res.status, loginRequired, conflict: body?.conflict, retryable: res.status === 429 || (res.status >= 500 && res.status !== 501) });
  }
  return { status: res.status, body };
}

async function post(cmd, args) {
  const { status, body } = await request(`/api/${cmd}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(args),
  });
  return status === 202 ? waitForJob(body.jobId) : body;
}

function emit(event, payload) {
  for (const h of listeners.get(event) || []) h(payload);
}
const emitProgress = (p) => emit('progress', p);

async function waitForJob(id) {
  let delay = POLL_MIN_MS;
  let failingSince = null;
  for (;;) {
    await sleep(delay);
    delay = Math.min(POLL_MAX_MS, delay * 1.25);
    let job;
    try {
      job = (await request(`/api/jobs/${encodeURIComponent(id)}`)).body;
      failingSince = null;
    } catch (e) {
      if (!e.retryable) throw e;
      failingSince ??= Date.now();
      if (Date.now() - failingSince > POLL_GIVE_UP_MS) throw e;
      emitProgress({ stage: 'waiting', done: 0, total: 0, bytes: 0, message: 'Connection interrupted, retrying' });
      continue;
    }
    if (job.state === 'done') return job.result;
    if (job.state === 'failed') throw new Error(job.error || 'The job failed');
    if (job.state === 'queued') {
      const where = job.position > 0 ? `, position ${job.position}` : '';
      emitProgress({ stage: 'queued', done: 0, total: 0, bytes: 0, message: `Waiting in the queue${where}` });
    } else if (job.progress) {
      emitProgress(job.progress);
    }
  }
}

// --------------------------------------------------------- browser files ---
/** Ask for one local text file. Resolves to { name, text }, or null if cancelled. */
export function pickTextFile(accept, maxBytes) {
  return new Promise((resolve, reject) => {
    const input = document.createElement('input');
    input.type = 'file';
    input.accept = accept;
    input.addEventListener('cancel', () => resolve(null));
    input.addEventListener('change', () => {
      const f = input.files[0];
      if (!f) { resolve(null); return; }
      if (f.size > maxBytes) { reject(new Error(`the file is larger than ${Math.round(maxBytes / 1e6)} MB`)); return; }
      f.text().then((text) => resolve({ name: f.name, text }), reject);
    });
    input.click();
  });
}

export function downloadText(fileName, text) {
  const url = URL.createObjectURL(new Blob([text], { type: 'application/json' }));
  const a = document.createElement('a');
  a.href = url;
  a.download = fileName;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
