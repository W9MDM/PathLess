// Discord login (web mode). web_config.auth says whether this site has it and what needs it.
// The server decides what it accepts; this only asks before a refusal and explains one.

import { esc } from './html.js';
import { plainText } from './layers.js';

const KEEP_KEY = 'pathless.login'; // sessionStorage: work carried through the trip to Discord
const STORED = 'This site stores your Discord ID, display name and login times, and the plans you save and the spots you report here. It does not store your email.';
const MESSAGES = {
  failed: 'Discord sign-in did not finish. Please try again.',
  blocked: 'That Discord account cannot be used on this site.',
};

function readKept() {
  try {
    const k = JSON.parse(sessionStorage.getItem(KEEP_KEY));
    return k && typeof k === 'object' ? k : {};
  } catch { return {}; }
}
function dropKept() {
  try { sessionStorage.removeItem(KEEP_KEY); } catch { /* storage unavailable */ }
}

/**
 * `ctx` is what login needs from the app: auth() for the current web_config.auth, refresh() to
 * read it again, logout(), toast, header (an element), autosaved() to save the project and say
 * whether that worked, work() for { project, tab }, or null before a project is open, and
 * userChanged(), called after someone signed in or out.
 */
export function createLogin(ctx) {
  const auth = () => (ctx.auth()?.discord === true ? ctx.auth() : null);
  const user = () => auth()?.user ?? null;
  const gated = () => ['compute', 'all'].includes(auth()?.loginRequired);

  const box = document.createElement('dialog');
  box.id = 'login-box';
  box.className = 'box';
  box.setAttribute('aria-labelledby', 'login-title');
  document.body.append(box);
  let locked = false; // the sign-in screen has no way past it
  box.addEventListener('close', () => { if (locked) box.showModal(); });
  box.addEventListener('cancel', (e) => { if (locked) e.preventDefault(); });

  // Coming back from Discord: put a share link's fragment back, and clear our own parameter.
  const url = new URL(location.href);
  const outcome = auth() && url.searchParams.get('login');
  if (auth()) {
    url.searchParams.delete('login');
    const { hash } = readKept();
    if (!url.hash && typeof hash === 'string') url.hash = hash;
    if (url.href !== location.href) history.replaceState(history.state, '', url);
  }
  const message = Object.hasOwn(MESSAGES, outcome ?? '') ? MESSAGES[outcome] : '';

  // Going back to a page the browser kept alive: its own project is newer than the kept copy.
  window.addEventListener('pageshow', (e) => { if (e.persisted) dropKept(); });

  function go() {
    const work = ctx.work();
    // The fragment can hold a whole project, so it stays in this browser and out of the login address.
    const kept = { ...readKept(), ...work, hash: location.hash };
    let safe = true;
    try { sessionStorage.setItem(KEEP_KEY, JSON.stringify(kept)); } catch {
      dropKept(); // never bring back an older copy
      safe = !location.hash && (!work || ctx.autosaved());
    }
    if (!safe && !confirm('This browser cannot keep your project while you sign in. Cancel and save it to a file first, or continue without it.')) return;
    const back = new URL(location.href);
    back.searchParams.delete('login');
    location.assign(`/auth/discord/login?return=${encodeURIComponent(back.pathname.replace(/^\/+/, '/') + back.search)}`);
  }

  function show(title, paragraphs, lock = false) {
    locked = lock;
    box.classList.toggle('screen', lock);
    box.innerHTML = `
      ${lock ? '<img src="img/wordmark.svg" alt="PathLess">' : ''}
      <h2 id="login-title">${esc(title)}</h2>
      ${paragraphs.filter(Boolean).map((p) => `<p>${esc(p)}</p>`).join('')}
      <p class="note">${STORED}</p>
      <div class="btnrow">
        <button class="primary" data-go autofocus>Sign in with Discord</button>
        ${lock ? '' : '<button data-cancel>Not now</button>'}
      </div>`;
    box.querySelector('[data-go]').addEventListener('click', go);
    box.querySelector('[data-cancel]')?.addEventListener('click', () => box.close());
    if (!box.open) box.showModal();
  }

  const openParts = () => ({
    all: '', compute: 'The map, the node layers and editing work without signing in.',
  }[auth()?.loginRequired] ?? 'Signing in is optional here.');

  const signIn = () => show('Sign in', [openParts(), 'Your project stays in this browser while you sign in.']);

  function renderHeader() {
    ctx.userChanged();
    ctx.header.classList.toggle('hidden', !auth());
    if (!auth()) return;
    const name = plainText(user()?.name, 60) || 'Signed in';
    ctx.header.innerHTML = user()
      ? `<span class="who" title="Signed in with Discord as ${esc(name)}">${esc(name)}</span><button data-out>Sign out</button>`
      : '<button data-in>Sign in with Discord</button>';
    ctx.header.querySelector('[data-in]')?.addEventListener('click', signIn);
    ctx.header.querySelector('[data-out]')?.addEventListener('click', signOut);
  }

  async function signOut(e) {
    e.target.disabled = true;
    try {
      await ctx.logout();
    } catch (err) {
      if (err.status !== 401) {
        ctx.toast(`Sign out failed: ${err.message}`, 'error');
        renderHeader();
        return;
      }
    }
    auth().user = null;
    renderHeader();
    if (!screen()) ctx.toast('Signed out. Your project is still in this browser.', 'ok');
  }

  /** The sign-in screen, when this site needs a login for everything. True when it is showing. */
  function screen() {
    if (auth()?.loginRequired !== 'all' || user()) return false;
    show('Sign in to use this site', [message, 'This site needs a Discord sign-in before the map opens.'], true);
    return true;
  }

  /** True, with a prompt, when `what` needs a login first. */
  async function needed(what) {
    if (!gated() || user()) return false;
    try { await ctx.refresh(); } catch { /* the request itself will say what is wrong */ }
    renderHeader(); // another tab may have signed in
    if (!gated() || user()) return false;
    show('Sign in to continue', [
      `${what} runs on this site's server, so it needs a Discord sign-in.`,
      openParts(), 'Your project stays in this browser while you sign in.',
    ]);
    return true;
  }

  /** Handle a request refused for want of a login. False for any other error. */
  function refused(e, what) {
    if (!e.loginRequired || !auth()) return false;
    show('Sign in again to continue', [
      `${what} did not run, because you are not signed in or your sign-in has ended.`,
      'Your project is still here and stays in this browser while you sign in.',
    ]);
    return true;
  }

  /** The server refused a request for want of a login, perhaps one the user did not start. */
  function ended() {
    if (!auth()) return;
    const had = user();
    auth().user = null;
    renderHeader();
    if (had) setTimeout(() => { if (!box.open) ctx.toast('Your Discord sign-in has ended. Your project is still here.', 'error'); });
  }

  return {
    renderHeader, screen, needed, refused, ended, signIn,
    /** The work kept from before the login, once. */
    takeKept: () => { const k = readKept(); dropKept(); return k; },
    showOutcome: () => { if (message) ctx.toast(message, 'error'); },
  };
}
