// The "Report a problem" link in the colophon of every page: a new GitHub issue on the
// repository, its title and body filled in through the URL's own parameters. Nothing is
// sent by the page: the link opens GitHub, where the visitor reads the text, changes it
// and submits it, or not. Pure functions: main.mjs gathers what it knows when the link
// is used, and nothing here reads the DOM, the network or the browser's storage.
//
// What goes in is what helps reproduce a report and is no one's private data: the
// release, the page (its route, with a `node=` value left out), the kind of data node and
// its name where it is a public one, the light client's state, the browser's user agent
// and the page's own warnings. Never a wallet, a node URL typed in the settings or a key.

import { REPO, releaseText } from './version.mjs';
import { decimal, parseAnchor } from './routes.mjs';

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
  before: (v) => /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/.test(v),
};

/**
 * The page's route as a report names it: the hash with a `node=` value replaced by
 * `(given)`, since it may name someone's own node, and any parameter or value the
 * explorer does not read by `(other)` (a node URL given unescaped, `&` and all, is cut
 * there); `anchor=` stays, a public checkpoint. An empty hash is the home page, `#/`.
 */
export function reportedRoute(hash) {
  let s = typeof hash === 'string' ? hash : '';
  if (s.startsWith('#')) s = s.slice(1);
  if (s === '') return '#/';
  const q = s.indexOf('?');
  if (q < 0) return `#${s}`;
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
  return `#${s.slice(0, q)}${qs ? `?${qs}` : ''}`;
}

/**
 * The data node as a report names it: its kind and why it was used, and its URL only for
 * the public gateway, the page's own node or this machine's (a loopback address); a node
 * someone chose in the settings or by link is named only as such.
 */
export function reportedNode(node, { gateway, loopback = () => false } = {}) {
  if (!node) return 'not chosen yet';
  if (node.kind === 'freedom') return `Freedom Browser's own node (${node.why})`;
  const why = node.why ?? 'unknown';
  const url = String(node.url ?? '');
  const own = why === 'the node this page was loaded from' || why === "this build's data node";
  let local = false;
  try {
    local = url !== '' && loopback(url);
  } catch {
    local = false;
  }
  return url === gateway || own || local ? `${url} (${why})` : `an http node, not named here (${why})`;
}

// One line, at most MAX_LINE characters, with no backtick that could end the code block it
// stands in, and each of `redact` (a node's URL or host not to name) replaced wherever it
// stands, in any case.
function line(v, redact = []) {
  let s = String(v ?? '');
  for (const r of redact) s = s.replace(new RegExp(r.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'gi'), '(node)');
  s = s.replace(/\s+/g, ' ').trim().replace(/`/g, "'");
  return s.length > MAX_LINE ? `${s.slice(0, MAX_LINE - 1)}…` : s;
}

/**
 * The issue's title and body for `info`:
 * `{release, route, page, notFound, origin, node, chain, configRelease, anchor,
 * lightClient, persistent, freedom, userAgent, viewport, warnings, redact}`, every field
 * optional. `page` is the route's page name, `notFound` whether the page shown was the
 * not-found page (a bad argument, or no such page), `anchor` `{period, from}` or null (the shipped one),
 * `lightClient` a line or null, `warnings` the page's own warning lines, `redact` strings
 * (a node URL or host `reportedNode` did not name) left out of every line. Where there is
 * one, the warnings are left out whole: they come from the node and the page, and may
 * name it in a form no list foresees (an escape, a subdomain). What the page
 * filled in stands in a code block: text from the chain or a link (an ENS name, an error)
 * renders as written, never as a mention, a link, an image or HTML.
 */
export function issueText(info = {}) {
  const { title, open } = issueParts(info);
  return { title, body: closed(open, MAX_BODY) };
}

// The title, and the body up to its code block's closing fence.
function issueParts(info) {
  // Longest first, so a URL is replaced before its host.
  const redact = [...new Set((info.redact ?? []).filter((r) => typeof r === 'string' && r !== ''))]
    .sort((a, b) => b.length - a.length);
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
  const warnings = redact.length ? [] : given.map((w) => line(w)).slice(0, 5);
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
    ...env.map(([k, v]) => `${k}: ${line(v, redact)}`),
  ];
  if (warnings.length) parts.push('', 'Warnings on the page:', ...warnings.map((w) => `- ${w}`));
  else if (given.length) parts.push('', 'Warnings on the page: left out, as they may name the data node, which this report does not.');
  return { title, open: parts.join('\n') };
}

// `open` (a body whose code block is not closed yet) cut to `max` characters, the block
// closed after it.
function closed(open, max) {
  const end = '\n```';
  const room = Math.max(0, max - end.length);
  return `${open.length > room ? `${open.slice(0, Math.max(0, room - 1))}…` : open}${end}`;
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
