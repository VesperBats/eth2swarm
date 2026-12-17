// Hash routes (docs/explorer-app-plan.md, *Routes*): everything after `#` is the route,
// so the same build works under eth.limo, under `/bzz/<ref>/` on a Bee node, and on a dev
// server. Pure functions: nothing here reads the DOM or the network.

import { shownAsData } from './format.mjs';
import { normalizeName } from './ens.mjs';

const DECIMAL = /^(0|[1-9][0-9]*)$/;
const HASH = /^0x[0-9a-fA-F]{64}$/;
const ADDRESS = /^0x[0-9a-fA-F]{40}$/;
const ROOT = HASH;

/** A non-negative decimal integer no larger than `Number.MAX_SAFE_INTEGER`, or null. */
export function decimal(s) {
  if (typeof s !== 'string' || !DECIMAL.test(s)) return null;
  const n = Number(s);
  return Number.isSafeInteger(n) ? n : null;
}

/** A 32-byte hash as lowercase `0x` hex, or null. */
export function hash32(s) {
  return typeof s === 'string' && HASH.test(s) ? s.toLowerCase() : null;
}

/** A 20-byte address as lowercase `0x` hex, or null (the page shows it in EIP-55 form). */
export function address20(s) {
  return typeof s === 'string' && ADDRESS.test(s) ? s.toLowerCase() : null;
}

/** `anchor=<period>:<root>`, the checkpoint a user trusts, or null. */
export function parseAnchor(s) {
  if (typeof s !== 'string') return null;
  const [p, root, ...rest] = s.split(':');
  const period = decimal(p);
  if (rest.length || period === null || !ROOT.test(root ?? '')) return null;
  return { period, root: root.toLowerCase() };
}

/**
 * The route in `hash` (`location.hash`, with or without its `#`):
 * `{page, …, node, anchor, error}`. `page` is one of `home`, `block`, `tx`, `address`,
 * `name` (an ENS name, normalized: `ens.mjs`), `settings`, `verification` and `notfound`; `error` says what was wrong with a route that names a page
 * but not a valid object. `node` and `anchor` are the global parameters, as given: the
 * app shows them and asks before it uses either (*Routes*).
 */
export function parseRoute(hash) {
  let s = typeof hash === 'string' ? hash : '';
  if (s.startsWith('#')) s = s.slice(1);
  if (s === '') s = '/';
  const q = s.indexOf('?');
  const path = q < 0 ? s : s.slice(0, q);
  const params = new URLSearchParams(q < 0 ? '' : s.slice(q + 1));
  const parts = path.split('/').filter((x) => x !== '');
  const route = { page: 'notfound', node: params.get('node'), anchor: null };
  const anchor = params.get('anchor');
  if (anchor !== null) {
    route.anchor = parseAnchor(anchor);
    if (!route.anchor) route.anchorError = `not an anchor (<period>:<root>): ${shownAsData(anchor, 80)}`;
  }

  const [page, arg, ...extra] = parts;
  if (extra.length) return { ...route, error: `unknown route: #${shownAsData(path, 80)}` };
  if (page === undefined) return { ...route, page: 'home' };
  if (page === 'settings' && arg === undefined) return { ...route, page: 'settings' };
  if (page === 'verification' && arg === undefined) return { ...route, page: 'verification' };
  if (page === 'block' && arg !== undefined) {
    const number = decimal(arg);
    return number === null
      ? { ...route, page: 'block', error: `not a block number: ${shownAsData(arg, 80)}` }
      : { ...route, page: 'block', number };
  }
  if (page === 'tx' && arg !== undefined) {
    const h = hash32(arg);
    if (!h) return { ...route, page: 'tx', error: `not a transaction hash: ${shownAsData(arg, 80)}` };
    const b = params.get('b');
    const i = params.get('i');
    // The hint is both numbers or neither; a half or malformed hint is dropped, and the
    // hash resolved through tx1 as if there had been none.
    const hint = b !== null && i !== null && decimal(b) !== null && decimal(i) !== null
      ? { block: decimal(b), index: decimal(i) }
      : null;
    return { ...route, page: 'tx', hash: h, hint };
  }
  if (page === 'address' && arg !== undefined) {
    const a = address20(arg);
    if (!a) return { ...route, page: 'address', error: `not an address: ${shownAsData(arg, 80)}` };
    const roles = params.get('roles') === 'all' ? 'all' : 'tx';
    let before = null;
    const bp = params.get('before');
    if (bp !== null) {
      const [n, slot, ...more] = bp.split('.');
      if (!more.length && decimal(n) !== null && decimal(slot ?? '') !== null) {
        before = { block: decimal(n), slot: decimal(slot) };
      }
    }
    return { ...route, page: 'address', address: a, roles, before };
  }
  if (page === 'name' && arg !== undefined) {
    let raw;
    try {
      raw = decodeURIComponent(arg);
    } catch {
      return { ...route, page: 'name', error: `not a name: ${shownAsData(arg, 80)}` };
    }
    const n = normalizeName(raw);
    return n.error ? { ...route, page: 'name', error: `${shownAsData(n.error, 300)}` } : { ...route, page: 'name', name: n.name };
  }
  return { ...route, error: `unknown route: #${shownAsData(path, 80)}` };
}

/** The hash of a route (`{page, …}` as `parseRoute` returns it), for a link. Global parameters are never carried. */
export function href(route) {
  switch (route.page) {
    case 'home':
      return '#/';
    case 'settings':
      return '#/settings';
    case 'verification':
      return '#/verification';
    case 'block':
      return `#/block/${route.number}`;
    case 'tx': {
      const h = route.hint ? `?b=${route.hint.block}&i=${route.hint.index}` : '';
      return `#/tx/${route.hash}${h}`;
    }
    case 'address': {
      const p = new URLSearchParams();
      if (route.before) p.set('before', `${route.before.block}.${route.before.slot}`);
      if (route.roles === 'all') p.set('roles', 'all');
      const qs = p.toString();
      return `#/address/${route.address}${qs ? '?' + qs : ''}`;
    }
    case 'name':
      return `#/name/${encodeURIComponent(route.name)}`;
    default:
      throw new Error(`no link for page ${route.page}`);
  }
}

/**
 * What the search box's `text` names (*Routes*, input in the search box): a route, or
 * `{error}` saying why it is not one.
 */
export function classifySearch(text) {
  const s = String(text ?? '').trim();
  if (s === '') return { error: 'type a block number, a transaction hash, an address or an ENS name' };
  // Leading zeros are fine in the box ("0123" is block 123); the route itself is strict.
  if (/^[0-9]+$/.test(s)) {
    const n = decimal(s.replace(/^0+(?=.)/, ''));
    return n === null ? { error: `block number too large: ${s}` } : { page: 'block', number: n };
  }
  const h = hash32(s);
  if (h) return { page: 'tx', hash: h, hint: null };
  const a = address20(s);
  if (a) return { page: 'address', address: a, roles: 'tx', before: null };
  // A name has a dot and no numeric top-level label ("foo.123" is none), and text of only
  // digits and dots ("17.000.000", "1.5", "17.") is a mistyped number. A name with a
  // trailing dot ("vitalik.eth.") reaches the name's own error, its empty label.
  if (s.includes('.') && !/^[0-9]+$/.test(s.slice(s.lastIndexOf('.') + 1)) && !/^[0-9.]+$/.test(s)) {
    const n = normalizeName(s);
    return n.error ? { error: n.error } : { page: 'name', name: n.name };
  }
  return { error: `not a block number, a transaction hash, an address or an ENS name: ${s}` };
}
