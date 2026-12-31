// Shareable links (web mode): the whole project, compressed, in the URL fragment. Browsers do
// not send the fragment to the server. A link can come from anyone, so opening one is limited
// in size at every step and the result still has to go through cleanProject().

const PARAM = '#project=';
const FORMAT = '1.'; // deflate-raw, base64url
const MAX_LINK_CHARS = 32_000;
const MAX_JSON_BYTES = 1_000_000;
const MAX_ITEMS = 1_000; // sites or links
const MAX_AREA_POINTS = 5_000;

export const LONG_LINK_CHARS = 1_900; // about what one chat message holds

const TOO_LARGE = 'the project in this link is too large to open here';
const DAMAGED = 'the link is damaged or incomplete';

export const hasSharedProject = (hash) => hash.startsWith(PARAM);

/** Everything `stream` yields as one array, or null once it passes `max` bytes. */
async function readAll(stream, max) {
  const reader = stream.getReader();
  const chunks = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.length;
    if (size > max) {
      reader.cancel().catch(() => {});
      return null;
    }
    chunks.push(value);
  }
  const out = new Uint8Array(size);
  let at = 0;
  for (const c of chunks) { out.set(c, at); at += c.length; }
  return out;
}

const pipe = (bytes, transform) => new Blob([bytes]).stream().pipeThrough(transform);

/** A link to `text` (project JSON) on the page at `base`, or null when it is too large for one. */
export async function makeLink(text, base) {
  const json = new TextEncoder().encode(text);
  if (json.length > MAX_JSON_BYTES) return null;
  const packed = await readAll(pipe(json, new CompressionStream('deflate-raw')), MAX_LINK_CHARS);
  if (!packed) return null;
  let raw = '';
  for (const b of packed) raw += String.fromCharCode(b);
  const data = FORMAT + btoa(raw).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  return data.length > MAX_LINK_CHARS ? null : base + PARAM + data;
}

/** The untrusted project object in a fragment. Throws an Error with a plain reason. */
export async function readLink(hash) {
  const data = hash.slice(PARAM.length);
  if (data.length > MAX_LINK_CHARS) throw new Error(TOO_LARGE);
  if (!data.startsWith(FORMAT) || !/^[\w-]+$/.test(data.slice(FORMAT.length))) throw new Error(DAMAGED);
  if (typeof DecompressionStream === 'undefined') throw new Error('this browser is too old to open project links');
  let json;
  let raw;
  try {
    const packed = Uint8Array.from(atob(data.slice(FORMAT.length).replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
    json = await readAll(pipe(packed, new DecompressionStream('deflate-raw')), MAX_JSON_BYTES);
    if (json) raw = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(json));
  } catch { throw new Error(DAMAGED); }
  const count = (k) => (Array.isArray(raw?.[k]) ? raw[k].length : 0);
  if (!json || count('sites') > MAX_ITEMS || count('links') > MAX_ITEMS || count('area') > MAX_AREA_POINTS) throw new Error(TOO_LARGE);
  return raw;
}
