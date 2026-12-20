// The "Report a problem" link in the colophon of every page: a new GitHub issue on the
// repository, its title and body filled in through the URL's own parameters. Nothing is
// sent by the page: the link opens GitHub, where the visitor reads the text, changes it
// and submits it, or not. Pure functions: main.mjs gathers what it knows when the link
// is used, and nothing here reads the DOM, the network or the browser's storage.
//
// What goes in is what helps reproduce a report and is no one's private data: the
// release, the site and the page (its route, with a `node=` value left out), the kind of
// data node, each host named only where it names no one (`publicSite`, `reportedNode`),
// the light client's state, the browser's user agent and the page's own warnings. Never a wallet, a node URL typed in the settings or a key.
// Where a host is not named (a node chosen in the settings or given by `node=`, or a site
// that may be someone's own, with its own node), no text that came from it or may name it
// goes in: no warning, no error message. Finding each spelling of
// a node in free text (an escape, a subdomain, a bare host that is also a word) is not
// reliable, and leaving the text out is.

import { REPO, releaseText } from './version.mjs';
import { decimal, parseAnchor, parseRoute } from './routes.mjs';

/** GitHub's new-issue form. */
export const ISSUE_URL = `${REPO}/issues/new`;

// GitHub refuses a URL much over 8 KiB (414): the body is cut to fit below that.
const MAX_BODY = 6000;
const MAX_URL = 8000;
const MAX_LINE = 300;

// The route parameters a report shows as given, each where its value is one the explorer
// reads (routes.mjs): `anchor` is a public checkpoint, the others name a position on the
// page. Any other value may be the rest of a node URL given unescaped.
const SHOWN_PARAMS = {
  anchor: (v) => parseAnchor(v) !== null,
  b: (v) => decimal(v) !== null,
  i: (v) => decimal(v) !== null,
  roles: (v) => v === 'all' || v === 'tx',
  before: (v) => {
    const [n, slot, ...more] = v.split('.');
    return !more.length && decimal(n) !== null && decimal(slot ?? '') !== null;
  },
};

/**
 * The page's route as a report names it: the hash with a `node=` value replaced by
 * `(given)`, since it may name someone's own node, and any parameter or value the
 * explorer does not read by `(other)` (a node URL given unescaped, `&` and all, is cut
 * there); `anchor=` stays, a public checkpoint. A path the explorer does not read (an
 * unknown page, or a known one with an argument it refuses) is `(other)` too, as it may
 * be any text a link carried, and so is an ENS name with `hide` (a host not named: a
 * name may be its host). An empty hash is the home page, `#/`.
 */
export function reportedRoute(hash, { hide = false } = {}) {
  let s = typeof hash === 'string' ? hash : '';
  if (s.startsWith('#')) s = s.slice(1);
  if (s === '') return '#/';
  const q = s.indexOf('?');
  const route = parseRoute(`#${s}`);
  const path = route.page === 'notfound' ? '/(other)'
    : route.error || (hide && route.page === 'name') ? `/${route.page}/(other)`
      : q < 0 ? s : s.slice(0, q);
  if (q < 0) return `#${path}`;
  // The pairs shown stay as they were typed or linked.
  const read = (x) => {
    try {
      return decodeURIComponent(x.replace(/\+/g, ' '));
    } catch {
      return null; // not an escape URLSearchParams would read as a name of ours either
    }
  };
  const qs = s.slice(q + 1).split('&').filter((p) => p !== '').map((p) => {
    const eq = p.indexOf('=');
    const key = read(eq < 0 ? p : p.slice(0, eq));
    const value = eq < 0 ? null : read(p.slice(eq + 1));
    if (key === 'node') return 'node=(given)';
    return Object.hasOwn(SHOWN_PARAMS, key) && value !== null && SHOWN_PARAMS[key](value) ? p : '(other)';
  }).join('&');
  return `#${path}${qs ? `?${qs}` : ''}`;
}

// The project's own ENS name, as eth.limo, eth.link and Freedom (`bzz://`, and Android's
// virtual origin) serve it (docs/explorer-app-plan.md).
const OWN_HOSTS = new Set(['eth2swarm.eth', 'eth2swarm.eth.limo', 'eth2swarm.eth.link', 'eth2swarm-eth.ens.freedom.baby']);
// A Swarm CID as a host label: base32 `b`, CIDv1, the manifest (0xfa) or feed (0xfb)
// codec, keccak-256, 32 bytes: 61 characters.
const SWARM_CID = /^bah5[aq]cgza[a-z2-7]{52}$/;

/**
 * Whether the site at `location` names no one, so a report may name it: the project's own
 * ENS name (under eth.limo, eth.link, Freedom's `bzz://` and Android's virtual origin), a
 * host of ethswarm.org (the public gateway), a content address as the host (`bzz://<cid>`
 * or `<cid>.bzz.link`, `<cid>.bzz.freedom.baby`), or this machine (`loopback`, node.mjs
 * `isLoopback`, on the origin). Any other host may be someone's own, and so may any other
 * ENS name under eth.limo or bzz.link.
 */
export function publicSite(location, loopback = () => false) {
  const host = String(location?.hostname ?? '').toLowerCase();
  if (OWN_HOSTS.has(host) || /(^|\.)ethswarm\.org$/.test(host)) return true;
  const [label, ...rest] = host.split('.');
  const parent = rest.join('.');
  if ((parent === 'bzz.link' || parent === 'bzz.freedom.baby') && SWARM_CID.test(label)) return true;
  if (location?.protocol === 'bzz:' && (SWARM_CID.test(host) || /^[0-9a-f]{64}$/.test(host))) return true;
  try {
    return location.origin !== 'null' && loopback(location.origin);
  } catch {
    return false;
  }
}

/**
 * The site as a report names it: its origin where it names no one (`publicSite`), else
 * only that it is another host; its path only where it is the root, a content address
 * under `/bzz/` (never an encrypted one, whose second half is its key), or either with
 * `index.html` (`/bzz/<name>/` may be someone's ENS name, and
 * a path after the address any text a link carried).
 */
export function reportedSite(location, loopback = () => false) {
  const path = String(location?.pathname ?? '');
  const shown = /^(\/(v1\/)?bzz\/([0-9a-f]{64}|bah5[aq]cgza[a-z2-7]{52}))?(\/(index\.html)?)?$/i.test(path);
  if (!publicSite(location, loopback)) return `another host, not named here${shown ? `; path ${path || '/'}` : ''}`;
  const origin = location.origin === 'null' ? `${location.protocol}//${location.hostname}` : location.origin;
  return shown ? `${origin}${path}` : `${origin} (path not shown)`;
}

/**
 * Whether a node URL someone picked (`node=`, the settings) may name them: not where it is
 * the public gateway or this machine, nor where it is empty (it names nothing, and the
 * explorer does not offer it); yes where it is no node URL (`parseNodeUrl` refuses it).
 */
export function pickedPrivate(url, { gateway, loopback = () => false, parse }) {
  if (!url) return false;
  const u = parse(url).url;
  return !u || (u !== gateway && !loopback(u));
}

/**
 * Whether a report leaves out text that may name a host (warnings, error messages): where
 * the site is not named (`siteShown` false: one warning names its origin), the data node
 * is not (`nodeShown`, `nodeNamed`), or a node was picked that may name someone
 * (`picked`, `pickedPrivate`, for `node=`, the settings' choice, and any node tried in
 * this visit: text written while it was in use outlives a switch away from it).
 */
export function hideHostText({ siteShown, nodeShown, picked = [] }) {
  return !siteShown || !nodeShown || picked.some(Boolean);
}

/** A node (`{kind, url?}`) as a key that a switch to the same node keeps, or null. */
export function nodeKey(node) {
  return node ? `${node.kind} ${node.url ?? ''}` : null;
}

/**
 * The data node as a report names it: its kind and why it was used, and its URL only for
 * the public gateway or this machine's (a loopback address), and for the page's own node
 * or the build's where the site names no one (`siteShown`, `publicSite`): they are the
 * site's, or come from it. A node someone chose in the settings or by link is named only
 * as such.
 */
export function reportedNode(node, opts = {}) {
  if (!node) return 'not chosen yet';
  if (node.kind === 'freedom') return `Freedom Browser's own node (${node.why})`;
  const why = node.why ?? 'unknown';
  return nodeNamed(node, opts) ? `${node.url} (${why})` : `an http node, not named here (${why})`;
}

/**
 * Whether a report may name `node` (`reportedNode`'s rule, as a boolean for
 * `hideHostText`): none yet and Freedom's own name no host; an http node only as the
 * public gateway, this machine, or the page's own or the build's node beside a site that
 * names no one.
 */
export function nodeNamed(node, { gateway, loopback = () => false, siteShown = false } = {}) {
  if (!node || node.kind === 'freedom') return true;
  const why = String(node.why ?? '');
  const url = String(node.url ?? '');
  // `why` may carry a later note (a fallback off Freedom's node): its start says the kind.
  const own = siteShown && (why.startsWith('the node this page was loaded from') || why.startsWith("this build's data node"));
  let local = false;
  try {
    local = url !== '' && loopback(url);
  } catch {
    local = false;
  }
  return (url !== '' && url === gateway) || own || local;
}

// One line, at most MAX_LINE characters, with no backtick that could end the code block it
// stands in.
function line(v) {
  const s = String(v ?? '').replace(/\s+/g, ' ').trim().replace(/`/g, "'");
  return s.length > MAX_LINE ? cut(s, MAX_LINE) : s;
}

// `s` cut to at most `n` characters, ending in one ellipsis: not after an ellipsis of its
// own, nor inside a surrogate pair.
function cut(s, n) {
  return `${s.slice(0, Math.max(0, n - 1)).replace(/[\uD800-\uDBFF]$/, '').replace(/…+$/, '')}…`;
}

// An error's own words, or a placeholder for an error without any (a plain object says
// nothing as a string).
function message(e) {
  const m = typeof e?.message === 'string' && e.message.trim() !== '' ? e.message
    : e !== null && e !== undefined && Object.getPrototypeOf(e) !== Object.prototype ? String(e)
      : '';
  return m.trim() || 'no message';
}

/**
 * The light client's state as a report names it, from `{syncing, slot, epoch,
 * refreshError, failed}` (every field optional; the errors as thrown), or null if there is
 * nothing to say. With `hide` (a host not named: `hideHostText`) the errors are named without their words.
 */
export function lightClientText({ syncing = false, slot = null, epoch = null, refreshError = null, failed = null } = {}, hide = false) {
  const why = (e) => (hide ? '' : `: ${message(e)}`);
  return [syncing ? 'syncing' : null,
    slot !== null ? `finalized slot ${slot}, epoch ${epoch ?? 'unknown'}` : null,
    refreshError ? `last refresh failed${why(refreshError)}` : null,
    failed ? `newest answer failed${why(failed)}` : null].filter(Boolean).join('; ') || null;
}

/**
 * The issue's title and body for `info`:
 * `{release, route, page, notFound, origin, node, chain, configRelease, anchor,
 * lightClient, persistent, freedom, userAgent, viewport, warnings, hideNodeText}`, every field
 * optional. `page` is the route's page name, `notFound` whether the page shown was the
 * not-found page (a bad argument, or no such page), `anchor` `{period, from}` or null (the shipped one),
 * `lightClient` a line (`lightClientText`) or null, `warnings` the page's own warning
 * lines, left out whole with `hideNodeText` (a host not named: `hideHostText`). What the page
 * filled in stands in a code block: text from the chain or a link (an ENS name, an error)
 * renders as written, never as a mention, a link, an image or HTML.
 */
export function issueText(info = {}) {
  const { title, open } = issueParts(info);
  return { title, body: closed(open, MAX_BODY) };
}

// The title, and the body up to its code block's closing fence.
function issueParts(info) {
  const title = !info.page ? 'Explorer: problem report'
    : info.page === 'notfound' ? 'Explorer: problem on a page not found'
      : `Explorer: problem on the ${info.page} page${info.notFound ? ' (not found)' : ''}`;
  const env = [
    ['Release', releaseText(info.release ?? {}) + (info.release?.commit ? ` (${info.release.commit})` : '')],
    ['Trust config', info.configRelease ?? 'unknown'],
    ['Chain', info.chain ?? 'unknown'],
    ['Site', info.origin ?? 'unknown'],
    ['Page', info.route ?? 'unknown'],
    ['Data node', info.node ?? 'unknown'],
    ['Anchor', info.anchor ? `period ${info.anchor.period} (${info.anchor.from ?? 'unknown source'})` : 'the shipped one'],
    ['Light client', info.lightClient ?? 'no answer yet'],
    ['Kept in this browser', info.persistent === true ? 'yes' : info.persistent === false ? 'no' : 'unknown'],
  ];
  if (info.freedom) env.push(['Freedom Browser', info.freedom]);
  env.push(['Browser', info.userAgent ?? 'unknown']);
  if (info.viewport) env.push(['Window', info.viewport]);
  const given = (info.warnings ?? []).filter((w) => String(w ?? '').trim() !== '');
  const warnings = info.hideNodeText ? [] : given.map((w) => line(w)).slice(0, 5);
  const parts = [
    '### Expected behaviour',
    '',
    '<!-- What you expected to see or happen. -->',
    '',
    '### Observed behaviour',
    '',
    '<!-- What you saw instead. Steps to get there, if the page alone does not show it. -->',
    '',
    '### Where',
    '',
    '<!-- Filled in by the explorer. Remove anything you would rather not share. -->',
    '',
    '```text',
    ...env.map(([k, v]) => `${k}: ${line(v)}`),
  ];
  if (warnings.length) parts.push('', 'Warnings on the page:', ...warnings.map((w) => `- ${w}`));
  else if (given.length) parts.push('', 'Warnings on the page: left out, as they may name a host this report does not name.');
  return { title, open: parts.join('\n') };
}

// `open` (a body whose code block is not closed yet) cut to `max` characters, the block
// closed after it.
function closed(open, max) {
  const end = '\n```';
  const room = Math.max(0, max - end.length);
  return `${open.length <= room ? open : cut(open, room)}${end}`;
}

/**
 * The new-issue URL for `info` (`issueText`), at most MAX_URL characters: a body whose
 * escapes make it longer (text outside ASCII takes up to 9 characters a letter) is cut
 * from its end, where the page's warnings are.
 */
export function feedbackUrl(info = {}) {
  const { title, open } = issueParts(info);
  const u = new URL(ISSUE_URL);
  u.searchParams.set('title', title);
  let max = MAX_BODY;
  for (;;) {
    const b = closed(open, max);
    u.searchParams.set('body', b);
    if (u.href.length <= MAX_URL || max <= 4) return u.href;
    max = Math.floor(max * 0.9);
  }
}
