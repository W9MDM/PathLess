const $ = (id) => document.getElementById(id);
const DEM = [['arcSec1', '30 m'], ['arcSecThird', '10 m'], ['arcSecNinth', '3 m'], ['meter1', '1 m']];
let csrf = null;

async function call(command, body = {}) {
  const headers = { 'content-type': 'application/json' };
  if (csrf) headers['x-csrf-token'] = csrf;
  const res = await fetch(`/api/${command}`, { method: 'POST', headers, body: JSON.stringify(body) });
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    if (res.status === 401 && csrf) {
      csrf = null;
      show('login');
    }
    throw new Error(data?.error || `Request failed (${res.status})`);
  }
  return data;
}

function say(text) {
  $('message').textContent = text;
}

function show(view) {
  for (const id of ['disabled', 'login', 'main']) $(id).hidden = id !== view;
}

function on(id, event, action) {
  $(id).addEventListener(event, async (e) => {
    e.preventDefault();
    say('');
    try {
      await action();
    } catch (err) {
      say(err.message);
    }
  });
}

async function load() {
  const [o, cache] = await Promise.all([call('admin/overview'), call('cache_info')]);
  const mb = (b) => `${Math.round(b / 1e6).toLocaleString()} MB`;
  $('usage').textContent =
    `Version ${o.version}. ${o.sessions} sessions, ${mb(o.memoryBytes)} in memory, ${mb(cache.bytes)} of cached tiles.`;
  for (const input of $('region').querySelectorAll('input')) {
    if (input.type === 'checkbox') input.checked = o.settings.region[input.name];
    else input.value = o.settings.region[input.name];
  }
  $('fields').replaceChildren(...o.fields.map((f) => {
    const label = Object.assign(document.createElement('label'), { className: 'field' });
    label.append(f.label, Object.assign(document.createElement('input'), {
      type: 'number', name: f.key, min: f.min, max: f.max, step: 1, required: true, value: o.settings[f.key],
    }));
    return label;
  }));
  $('dem').querySelectorAll('label').forEach((l) => l.remove());
  for (const [key, name] of DEM) {
    const label = document.createElement('label');
    label.append(Object.assign(document.createElement('input'), {
      type: 'checkbox', value: key, checked: o.settings.demResolutions.includes(key),
    }), ` ${name}`);
    $('dem').append(label);
  }
  $('audit').replaceChildren(...o.audit.map((a) => {
    const row = document.createElement('tr');
    for (const text of [a.at, a.action, a.detail]) {
      row.append(Object.assign(document.createElement('td'), { textContent: text }));
    }
    return row;
  }));
  show('main');
}

on('login', 'submit', async () => {
  const password = $('password').value;
  $('password').value = '';
  csrf = (await call('admin/login', { password })).csrf;
  await load();
});

on('settings', 'submit', async () => {
  const settings = { region: {} };
  for (const i of $('region').querySelectorAll('input')) {
    settings.region[i.name] = i.type === 'checkbox' ? i.checked : i.type === 'number' ? Number(i.value) : i.value;
  }
  for (const i of $('fields').querySelectorAll('input')) settings[i.name] = Number(i.value);
  settings.demResolutions = [...$('dem').querySelectorAll('input:checked')].map((i) => i.value);
  await call('admin/settings', { settings });
  await load();
  say('Settings saved.');
});

on('clear', 'click', async () => {
  await call('clear_cache');
  await load();
  say('Terrain cache cleared.');
});

on('logout', 'click', async () => {
  await call('admin/logout');
  csrf = null;
  show('login');
});

try {
  const status = await call('admin/status');
  csrf = status.csrf;
  if (!status.enabled) show('disabled');
  else if (csrf) await load();
  else show('login');
} catch (err) {
  say(err.message);
}
