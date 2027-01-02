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

function cells(...items) {
  const row = document.createElement('tr');
  for (const item of items) {
    const cell = document.createElement('td');
    cell.append(item);
    row.append(cell);
  }
  return row;
}

function showDiscord(d) {
  const secret = {
    missing: 'No client secret is saved.',
    unreadable: 'The saved client secret cannot be read because the key file changed. Enter it again.',
    set: 'A client secret is saved.',
  }[d.secret];
  $('discord-state').textContent = [
    d.configured ? 'Discord login is on.'
      : 'Discord login is not set up, so nothing on this site needs a login, whatever is chosen below. '
        + 'It needs the public address, the client ID and the client secret.',
    secret,
    d.redirectUri ? `Add this redirect address in the Discord developer portal: ${d.redirectUri}` : '',
  ].join(' ');
}

const kb = (b) => `${Math.ceil(b / 1024).toLocaleString()} KB`;

function showFeeds(feeds) {
  $('node-state').textContent = feeds.map((f) => {
    const when = f.updatedAt ? `last read ${f.updatedAt}` : 'not read yet';
    return `${f.label}: ${f.stored} nodes, ${when}${f.error ? `. Last try failed: ${f.error}` : ''}.`;
  }).join(' ');
}

async function loadUsers() {
  const { users, total } = await call('admin/users', { search: $('search').value });
  $('user-count').textContent = `Showing ${users.length} of ${total} users, latest login first.`;
  $('users').replaceChildren(...users.map((u) => {
    const button = Object.assign(document.createElement('button'), {
      type: 'button', textContent: u.blocked ? 'Unblock' : 'Block',
    });
    button.addEventListener('click', async () => {
      try {
        await call('admin/block_user', { id: u.id, blocked: !u.blocked });
        await loadUsers();
        say(u.blocked ? `${u.name} can log in again.` : `${u.name} is blocked and logged out.`);
      } catch (err) {
        say(err.message);
      }
    });
    const plans = u.plans ? `${u.plans} (${kb(u.planBytes)})` : '0';
    return cells(u.name, u.id, u.firstLogin, u.lastLogin, plans, button);
  }));
}

const SAID = { direct: 'Heard directly', maybe: 'Got through, perhaps by other nodes', none: 'Nothing' };
const db = (v) => `${v > 0 ? '+' : ''}${v.toFixed(1)} dB`;

async function loadReports() {
  const { reports, total, counted, scores } = await call('admin/reports');
  $('report-count').textContent = !total ? 'No reports yet.'
    : `${total} reports. ${counted} of them test the prediction: outside, not by way of other nodes, and about a node with `
      + `an exact position that was heard in the 24 hours before.${total > reports.length ? ` The newest ${reports.length} are listed.` : ''}`;
  const score = (name, s) => cells(name, String(s.right), String(s.tooLow), String(s.tooHigh),
    s.snrErrorDb == null ? 'no readings' : `${db(s.snrErrorDb)} on average, ${s.snrReports} readings`);
  $('scores').hidden = !counted;
  $('scores').tBodies[0].replaceChildren(score('With measured heights', scores.measured), score('Typical heights', scores.typical));
  $('reports').hidden = !total;
  const expected = (p) => (!p ? '' : p.failed ? `no result (${p.failed})` : db(p.marginDb));
  $('reports').tBodies[0].replaceChildren(...reports.map((r) => {
    const s = r.report, p = r.prediction;
    const button = Object.assign(document.createElement('button'), { type: 'button', textContent: 'Delete' });
    button.addEventListener('click', async () => {
      if (!confirm(`Delete the report of ${r.user} about ${s.node.name ?? s.nodeId}? This cannot be undone.`)) return;
      try {
        await call('admin/delete_report', { id: r.id });
        await loadReports();
        say('Report deleted.');
      } catch (err) {
        say(err.message);
      }
    });
    return cells(
      `${r.at} ${r.user}`,
      `${s.node.name ?? s.nodeId} (${s.network}), ${s.distanceKm.toFixed(2)} km. From ${s.lat.toFixed(5)}, ${s.lon.toFixed(5)}`,
      `${SAID[s.outcome] ?? s.outcome}${s.snrDb == null ? '' : `, SNR ${s.snrDb} dB`}. ${s.place}, ${s.antennaHeightM} m, ${s.txPowerDbm} dBm, ${s.antennaGainDbi} dBi.${s.note ? ` "${s.note}"` : ''}`,
      `Margin ${[p.measured && `${expected(p.measured)} measured`, `${expected(p.typical)} typical`].filter(Boolean).join(', ')}. Version ${p.version}`,
      button,
    );
  }));
}

async function load() {
  const [o, cache] = await Promise.all([call('admin/overview'), call('cache_info'), loadUsers(), loadReports()]);
  $('visitors').textContent = `Visitors per day, by address: ${o.visitors.map((v) => `${v.day}: ${v.visitors}`).join(', ') || 'none yet'}.`;
  showDiscord(o.discord);
  showFeeds(o.nodeFeeds);
  $('tower-settings').querySelector('[name=towersEnabled]').checked = o.settings.towersEnabled;
  const t = o.towers, day = (d) => new Date(d).toLocaleString();
  $('tower-state').textContent = `${t.stored.toLocaleString()} structures. ${t.checkedAt ? `Checked ${day(t.checkedAt)}` : 'Not downloaded yet'}${
    t.published ? `, FCC file of ${day(t.published)}` : ''}.${t.error ? ` Last try failed: ${t.error}.` : ''} The file, about 40 MB, is read once a week.`;
  $('ducting-settings').querySelector('[name=ductingEnabled]').checked = o.settings.ductingEnabled;
  const d = o.ducting;
  $('ducting-state').textContent = `${d.run ? `Model run of ${day(d.run)}, ready ${day(d.generatedAt)}, ${d.megabytes.toLocaleString()} MB read.` : 'Nothing read yet.'}${
    d.error ? ` Last try failed: ${d.error}.` : ''} Four runs a day add up to about 5 GB.`;
  $('node-settings').querySelector('[name=nodeLayersEnabled]').checked = o.settings.nodeLayersEnabled;
  $('node-settings').querySelector('[name=nodeFeedUrl]').value = o.settings.nodeFeedUrl;
  for (const i of $('login-settings').querySelectorAll('input, select')) i.value = o.settings[i.name];
  const mb = (b) => `${Math.round(b / 1e6).toLocaleString()} MB`;
  $('usage').textContent =
    `Version ${o.version}. ${o.sessions} sessions, ${mb(o.memoryBytes)} in memory, ${mb(cache.bytes)} of cached tiles. `
    + `${o.savedPlans.plans} saved plans of ${o.savedPlans.users} users, ${kb(o.savedPlans.bytes)}.`;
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
  $('surface').checked = o.settings.surfaceEnabled;
  $('dem').querySelectorAll('label').forEach((l) => l.remove());
  for (const [key, name] of DEM) {
    const label = document.createElement('label');
    label.append(Object.assign(document.createElement('input'), {
      type: 'checkbox', value: key, checked: o.settings.demResolutions.includes(key),
    }), ` ${name}`);
    $('dem').append(label);
  }
  $('audit').replaceChildren(...o.audit.map((a) => cells(a.at, a.action, a.detail)));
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
  for (const i of $('login-settings').querySelectorAll('input, select')) settings[i.name] = i.value.trim();
  settings.towersEnabled = $('tower-settings').querySelector('[name=towersEnabled]').checked;
  settings.ductingEnabled = $('ducting-settings').querySelector('[name=ductingEnabled]').checked;
  settings.nodeLayersEnabled = $('node-settings').querySelector('[name=nodeLayersEnabled]').checked;
  settings.nodeFeedUrl = $('node-settings').querySelector('[name=nodeFeedUrl]').value.trim();
  for (const i of $('fields').querySelectorAll('input')) settings[i.name] = Number(i.value);
  settings.surfaceEnabled = $('surface').checked;
  settings.demResolutions = [...$('dem').querySelectorAll('input:checked')].map((i) => i.value);
  await call('admin/settings', { settings });
  await load();
  say('Settings saved.');
});

on('discord-secret', 'submit', async () => {
  const secret = $('secret').value;
  $('secret').value = '';
  await call('admin/discord_secret', { secret });
  await load();
  say('Client secret saved.');
});

on('remove-secret', 'click', async () => {
  await call('admin/discord_secret', { secret: null });
  await load();
  say('Client secret removed. Discord login is off.');
});

on('find-users', 'submit', loadUsers);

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
