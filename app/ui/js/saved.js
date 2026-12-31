// "My saved plans" on the Project tab (web mode): plans kept on the server for the person who is
// logged in with Discord. The server checks who owns what; this only shows it.
//
// Which saved plan the open project belongs to travels with the project itself, as project._plan
// ({ id, revision, saved }). Fields starting with _ never reach files, links or the server, and
// one browser's tabs share the autosave, so keeping it anywhere else could pair it with the wrong
// project and save over another plan.

import { esc } from './html.js';
import { plainText } from './layers.js';
import { cleanProject, newWebProject, projectToText } from './web.js';

const REFRESH_MS = 60_000; // coming back to the tab after this long reads the list again

/** Short stand-in for a project's text, to tell whether it changed since it was saved. */
function fingerprint(text) {
  let a = 0xdeadbeef;
  let b = 0x41c6ce57;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    a = Math.imul(a ^ c, 2654435761);
    b = Math.imul(b ^ c, 1597334677);
  }
  return `${text.length}.${(a >>> 0).toString(36)}.${(b >>> 0).toString(36)}`;
}

/** The project._plan of a stored project, checked, or null. */
export function planLink(raw) {
  const p = raw?._plan;
  const ok = p && typeof p === 'object' && typeof p.id === 'string' && Number.isInteger(p.revision) && typeof p.saved === 'string';
  return ok ? { id: p.id, revision: p.revision, saved: p.saved } : null;
}

/** What the card says about antennas that do not travel with a project, or ''. */
function antennaNote({ imported, missing }) {
  const names = (sites) => sites.slice(0, 5).map((s) => `<b>${esc(plainText(s.name) ?? 'Unnamed site')}</b>`).join(', ') + (sites.length > 5 ? ` and ${sites.length - 5} more` : '');
  return [
    imported.length && `<p class="note unverified">The imported antenna on ${names(imported)} is not saved with the plan. Keep its file. You have to import it again when you come back.</p>`,
    missing.length && `<p class="note unverified">The antenna on ${names(missing)} is not loaded. Import its file again on the Antennas tab, or choose another antenna for the site.</p>`,
  ].filter(Boolean).join('');
}

const size = (bytes) => `${Math.max(1, Math.round(bytes / 1024))} KB`;
const when = (iso) => {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? '' : d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
};
const nameOf = (v) => plainText(v, 200) ?? 'Untitled project';

/**
 * `ctx`: cfg, call, toast, failed(prefix, error, what), dialog(html) for a page dialog, project(),
 * showOpened(opened), askReplace({ title, from, opened, replace }), rename(name) for the open project,
 * keep() to write the autosave, signIn(), and antennas() for { imported, missing } sites.
 */
export function createSavedPlans(ctx) {
  const { cfg, call, toast } = ctx;
  const user = () => (cfg.auth?.discord === true ? cfg.auth.user : null);
  let box = null; // the card, while the Project tab shows it
  let plans = null; // null until loaded
  let problem = ''; // why the list did not load
  let loading = false;
  let working = false;
  let redraw = 0;
  let loadedAt = 0;
  let whose = null;

  const text = (p) => projectToText(cleanProject(p, cfg).project, 0);
  const link = () => ctx.project()._plan ?? null;
  const unchanged = (p = ctx.project()) => !!p._plan && p._plan.saved === fingerprint(text(p));

  /** Tie a project to a saved plan. `stored` is its text as the server has it. */
  function tie(p, info, stored) {
    p._plan = { id: info.id, revision: info.revision, saved: fingerprint(stored) };
    if (p === ctx.project()) ctx.keep();
  }
  function untie() {
    delete ctx.project()._plan;
    ctx.keep();
  }
  function remember(info) {
    const { id, name, bytes, revision, updated } = info;
    if (!plans) return; // the list is still on its way
    plans = [{ id, name, bytes, revision, updated }, ...plans.filter((p) => p.id !== id)]
      .sort((a, b) => (a.updated < b.updated) - (a.updated > b.updated));
  }

  async function load() {
    if (loading || !user()) return;
    loading = true;
    try {
      const list = (await call('list_plans')).plans;
      if (!user()) return; // signed out meanwhile
      plans = list;
      loadedAt = Date.now();
      problem = '';
      if (link() && !plans.some((p) => p.id === link().id)) untie(); // deleted, or someone else's
    } catch (e) {
      if (!e.loginRequired) problem = e.message;
    } finally {
      loading = false;
      render();
    }
  }

  /** Run one action at a time, with the card's buttons off. */
  async function act(prefix, what, f) {
    if (working) return;
    working = true;
    render();
    try {
      await f();
    } catch (e) {
      if (e.status === 404) toast('That plan is no longer among your saved plans.', 'error');
      else ctx.failed(prefix, e, what);
      if (e.conflict || e.status === 404) await load();
    } finally {
      working = false;
      render();
    }
  }

  async function save(asNew) {
    const p = ctx.project();
    if (p.name !== p.name.trim()) ctx.rename(p.name.trim()); // as the server stores it
    const sent = projectToText(p, 0);
    const clean = text(p);
    const limit = cfg.limits.maxPlanKb;
    if (limit != null && new TextEncoder().encode(sent).length > limit * 1024) {
      throw new Error(`it is larger than the ${limit} KB this site keeps. Save it to a file instead`);
    }
    const at = asNew ? {} : { id: p._plan.id, revision: p._plan.revision };
    let info;
    try {
      info = await call('save_plan', { ...at, project: JSON.parse(sent) });
    } catch (e) {
      if (!e.conflict || asNew) throw e;
      await load();
      changedElsewhere(e.conflict);
      return;
    }
    remember(info);
    tie(p, info, clean); // edits made while it was being sent still count as unsaved
    toast(`Saved "${nameOf(info.name)}" to your plans.`, 'ok');
  }

  function changedElsewhere(now) {
    const at = when(now.updated);
    const d = ctx.dialog(`
      <h2 id="share-title">This plan changed somewhere else</h2>
      <p><b>${esc(nameOf(now.name))}</b> was changed in another tab or browser${at ? ` (${esc(at)})` : ''} after you opened it here. Nothing was overwritten, and your version is still open.</p>
      <div class="btnrow">
        <button class="primary" id="plan-fork" autofocus>Save mine as a new plan</button>
        <button id="plan-newer">Open the other version</button>
        <button data-close>Not now</button>
      </div>`);
    d.querySelector('#plan-fork').addEventListener('click', () => { d.close(); askName(); });
    d.querySelector('#plan-newer').addEventListener('click', () => { d.close(); act('Open failed', 'Opening a plan', () => open(now.id)); });
  }

  async function open(id) {
    const got = await call('open_plan', { id });
    let opened;
    try { opened = cleanProject(got.project, cfg); } catch (e) { throw new Error(`the plan cannot be read: ${e.message}`); }
    remember(got);
    const show = () => {
      tie(opened.project, got, text(opened.project));
      ctx.showOpened(opened);
      const { missing } = ctx.antennas();
      if (missing.length) toast(`${missing.length === 1 ? 'One site uses an antenna' : `${missing.length} sites use antennas`} that is not loaded here. See My saved plans on the Project tab.`, 'error');
    };
    const mine = text(ctx.project());
    const safe = unchanged() || mine === text(opened.project) || mine === text(newWebProject(cfg));
    if (safe) show();
    else ctx.askReplace({ title: 'Open this saved plan?', from: 'You are opening', opened, replace: show });
  }

  /** Ask for a name, then `done(name)`. */
  function promptName(title, label, value, done) {
    const d = ctx.dialog(`
      <h2 id="share-title">${esc(title)}</h2>
      <form id="plan-name-form">
        <p><label for="plan-name">Name</label></p>
        <input type="text" id="plan-name" maxlength="200" required autofocus>
        <div class="btnrow"><button class="primary">${esc(label)}</button><button type="button" data-close>Cancel</button></div>
      </form>`);
    const field = d.querySelector('#plan-name');
    field.value = value;
    field.select();
    d.querySelector('form').addEventListener('submit', (e) => {
      e.preventDefault();
      const name = field.value.trim();
      if (!name) { field.value = ''; field.reportValidity(); return; }
      d.close();
      done(name);
    });
  }

  function askName() {
    const { name } = ctx.project();
    promptName('Save as a new plan', 'Save', link() ? `${nameOf(name).slice(0, 190)} (copy)` : nameOf(name), (chosen) => {
      act('Save failed', 'Saving a plan', async () => {
        const before = ctx.project().name;
        ctx.rename(chosen);
        try { await save(true); } catch (e) { ctx.rename(before); throw e; }
      });
    });
  }

  function rename(plan) {
    promptName('Rename this plan', 'Rename', nameOf(plan.name), (name) => act('Rename failed', 'Renaming a plan', async () => {
      const info = await call('rename_plan', { id: plan.id, revision: plan.revision, name });
      remember(info);
      const p = ctx.project();
      if (p._plan?.id !== info.id || p._plan.revision !== plan.revision) return;
      const clean = unchanged(p);
      const old = p._plan.saved;
      ctx.rename(info.name);
      p._plan = { id: info.id, revision: info.revision, saved: clean ? fingerprint(text(p)) : old };
      ctx.keep();
    }));
  }

  function confirmDelete(title, body, label, done) {
    const d = ctx.dialog(`
      <h2 id="share-title">${esc(title)}</h2>
      <p>${body}</p>
      <p>This cannot be undone. The project you have open stays in this browser.</p>
      <div class="btnrow"><button class="primary" data-close autofocus>Keep</button><button class="danger" id="plan-delete">${esc(label)}</button></div>`);
    d.querySelector('#plan-delete').addEventListener('click', () => { d.close(); act('Delete failed', 'Deleting a plan', done); });
  }

  const remove = (plan) => confirmDelete('Delete this plan?', `<b>${esc(nameOf(plan.name))}</b> will be deleted from this site.`, 'Delete', async () => {
    await call('delete_plan', { id: plan.id, revision: plan.revision });
    plans = plans.filter((p) => p.id !== plan.id);
    if (link()?.id === plan.id) untie();
    toast('Plan deleted.', 'ok');
  });

  const removeAll = () => confirmDelete('Delete all your plans?', 'Every plan you have saved on this site will be deleted, including any saved from another browser.', 'Delete all', async () => {
    const { deleted } = await call('delete_all_plans');
    plans = [];
    if (link()) untie();
    toast(`${deleted} ${deleted === 1 ? 'plan' : 'plans'} deleted.`, 'ok');
  });

  function openNow() {
    if (!link()) return 'The open project is not in your saved plans yet.';
    const listed = plans?.find((p) => p.id === link().id);
    if (listed && listed.revision !== link().revision) return 'The open plan has changed in another tab or browser.';
    return unchanged() ? 'The open project is saved.' : 'The open project has changes that are not saved here yet.';
  }

  function render() {
    if (!box?.isConnected) return;
    if (!user()) {
      plans = null;
      box.innerHTML = `
        <p class="note">Sign in with Discord to keep plans on this site and open them in any browser. Without it, your project stays in this browser and you can save it to a file.</p>
        <button data-do="sign-in">Sign in with Discord</button>`;
      box.querySelector('button').addEventListener('click', ctx.signIn);
      return;
    }
    const off = working ? 'disabled' : '';
    const max = cfg.limits.maxPlansPerUser;
    const row = (p, i) => {
      const name = esc(nameOf(p.name));
      return `<li class="${p.id === link()?.id ? 'selected' : ''}">
        <div class="node-name">${name}${p.id === link()?.id ? ' <span class="badge">open</span>' : ''}</div>
        <div class="sub">${esc([when(p.updated), size(p.bytes)].filter(Boolean).join(', '))}</div>
        <div class="btnrow">
          <button class="small" data-do="open" data-i="${i}" aria-label="Open ${name}" ${off}>Open</button>
          <button class="small" data-do="rename" data-i="${i}" aria-label="Rename ${name}" ${off}>Rename</button>
          <button class="small danger" data-do="delete" data-i="${i}" aria-label="Delete ${name}" ${off}>Delete</button>
        </div></li>`;
    };
    let list = '<p class="note">Loading your plans…</p>';
    if (plans) list = plans.length ? `<ul class="saved-list">${plans.map(row).join('')}</ul>` : '<p class="note">You have no saved plans.</p>';
    else if (problem) list = `<p class="note over">Your plans could not be loaded: ${esc(problem)}</p><button data-do="retry">Try again</button>`;
    const scroll = box.querySelector('.saved-list')?.scrollTop ?? 0;
    box.innerHTML = `
      <p class="note" data-state role="status">${openNow()}</p>
      <div class="btnrow">
        ${link() ? `<button class="primary" data-do="save" ${off}>Save</button>` : ''}
        <button ${link() ? '' : 'class="primary"'} data-do="save-new" ${off}>Save as new…</button>
      </div>
      ${antennaNote(ctx.antennas())}
      ${list}
      ${plans?.length ? `<div class="btnrow"><button class="small danger" data-do="delete-all" ${off}>Delete all my plans</button></div>` : ''}
      <p class="note">${plans && max != null ? `${plans.length} of ${max} plans used. ` : ''}Other visitors cannot see your plans. They are stored on this site's server, which its operator runs.</p>`;
    const ul = box.querySelector('.saved-list');
    if (ul) ul.scrollTop = scroll;
    const actions = {
      save: () => act('Save failed', 'Saving a plan', () => save(false)),
      'save-new': askName,
      open: (p) => act('Open failed', 'Opening a plan', () => open(p.id)),
      rename,
      delete: remove,
      'delete-all': removeAll,
      retry: () => { problem = ''; render(); load(); },
    };
    for (const b of box.querySelectorAll('[data-do]')) {
      const plan = plans?.[Number(b.dataset.i)];
      b.addEventListener('click', () => actions[b.dataset.do](plan));
    }
  }

  return {
    /** Put the card in `el`, on every render of the Project tab. */
    mount(el) {
      box = el;
      render();
      if (plans ? Date.now() - loadedAt > REFRESH_MS : !problem) load();
    },
    /** The project was edited: update the line about unsaved changes, not on every keystroke. */
    edited() {
      clearTimeout(redraw);
      redraw = setTimeout(() => {
        const line = box?.isConnected && user() && box.querySelector('[data-state]');
        if (line) line.textContent = openNow();
      }, 200);
    },
    /** Signed in or out. */
    userChanged() {
      if (user()?.name !== whose) { plans = null; problem = ''; }
      whose = user()?.name;
      render();
      if (user() && box?.isConnected && !plans) load();
    },
  };
}
