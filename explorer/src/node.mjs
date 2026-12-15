// Which Bee API the app reads from (docs/explorer-app-plan.md, *Which Bee API the app
// reads from*, *Shared origins*, *Local nodes*). Pure functions over the page's location;
// the main thread does the probing.

import { shownAsData } from './format.mjs';

/** bee-js's `SWARM_GATEWAY_URL`: the default data node. */
export const GATEWAY = 'https://api.gateway.ethswarm.org';

/** A local Bee or `antd`, offered as an opt-in only (Chrome's Local Network Access prompt). */
export const LOCAL_NODE = 'http://localhost:1633';

/**
 * Whether the page shares its origin with every other Swarm site of its node: loaded from
 * `…/bzz/<ref>/`, at the root or below a prefix (Bee serves every route under `/v1` too;
 * a proxy may add its own). The app routes by hash and has no paths of its own, so a
 * `bzz` segment in the path is always the server's. Then the app keeps nothing in the
 * browser and offers no wallet (*Shared origins*).
 */
export function sharedOrigin(location) {
  return /(^|\/)bzz\//.test(routedPath(location));
}

// The page's path as a server routes it: each escape of an ASCII character decoded on its
// own (`/%62zz/<ref>/` and `/bzz%2F<ref>/` are `/bzz/` there), never throwing on one that
// is no UTF-8; the others stay as they are (no `bzz` or `/` hides in them).
function routedPath(location) {
  return String(location?.pathname ?? '').replace(/%([0-7][0-9a-f])/gi, (_, h) => String.fromCharCode(parseInt(h, 16)));
}

/** The Bee API the page itself came from, if it was loaded through `/bzz/` over http(s). */
export function pageNode(location) {
  // At the root or under Bee's own `/v1`: below a proxy's prefix the Bee API is not at
  // the bare origin.
  // The raw path: the decoded one counts for `sharedOrigin`, where taking too much is the
  // safe side, but a node is probed here only where its route is plain.
  if (!/^\/(v1\/)?bzz\//.test(String(location?.pathname ?? ''))) return null;
  if (location.protocol !== 'http:' && location.protocol !== 'https:') return null;
  return location.origin;
}

// What browsers treat as this machine (potentially trustworthy, so readable from an https
// page): localhost and its subdomains, 127.0.0.0/8 and ::1.
function loopbackHost(host) {
  return host === 'localhost' || host.endsWith('.localhost') || host === '[::1]' || /^127(\.\d{1,3}){3}$/.test(host);
}

/** Whether `url` names a node on this machine. */
export function isLoopback(url) {
  return loopbackHost(new URL(url).hostname);
}

/**
 * A data node URL as typed or linked: `{url}` (origin plus path, no trailing slash) or
 * `{error}`. Only http(s), no credentials, no query or fragment.
 */
export function parseNodeUrl(text) {
  let u;
  try {
    u = new URL(String(text ?? '').trim());
  } catch {
    return { error: `not a URL: ${shownAsData(text, 80)}` };
  }
  if (u.protocol !== 'http:' && u.protocol !== 'https:') return { error: `not an http(s) URL: ${shownAsData(text, 80)}` };
  if (u.username || u.password) return { error: 'a node URL must not carry credentials' };
  if (u.search || u.hash) return { error: 'a node URL has no query or fragment' };
  return { url: `${u.origin}${u.pathname.replace(/\/+$/, '')}` };
}

/**
 * Why `nodeUrl` cannot be read from a page at `pageProtocol`, or null: an `https:` page
 * may not fetch from plain `http:` except loopback (mixed content).
 */
export function mixedContent(pageProtocol, nodeUrl) {
  const u = new URL(nodeUrl);
  if (pageProtocol !== 'https:' || u.protocol !== 'http:' || loopbackHost(u.hostname)) return null;
  return `${u.origin} is plain http: an https page cannot read from it (mixed content); open the explorer from that node itself`;
}

/**
 * The data nodes to try, in order: an explicit choice (saved, or a `node=` the user
 * accepted for this session), the build's data node (the config's `node`, test builds
 * only), Freedom's `window.swarm`, the page's own node, the public gateway. Each is `{kind: 'http', url, why, probe}` or `{kind: 'freedom', why}`; `probe`
 * says whether one `GET /health` decides if it is used (only the page's own node, which
 * may be a server that serves `/bzz` but not `/chunks`). An explicit choice is used as
 * given, and in Freedom it may name a remote node or the gateway, not a local one.
 */
export function nodeCandidates({ chosen = null, freedom = false, location, configNode = null }) {
  const out = [];
  if (chosen) {
    const local = isLoopback(chosen);
    if (!(freedom && local)) out.push({ kind: 'http', url: chosen, why: 'chosen for this session', probe: false });
  }
  // A test build's data is on its own node only, so it comes before Freedom's (a release
  // names none).
  if (configNode) out.push({ kind: 'http', url: configNode, why: "this build's data node", probe: false });
  if (freedom) out.push({ kind: 'freedom', why: "Freedom Browser's own node" });
  const own = pageNode(location);
  if (own) out.push({ kind: 'http', url: own, why: 'the node this page was loaded from', probe: true });
  out.push({ kind: 'http', url: GATEWAY, why: 'the public gateway', probe: false });
  return out;
}
