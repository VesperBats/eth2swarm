// The trust configuration in index.html (docs/explorer-app-plan.md, *Trust configuration
// in the HTML*): the chain, the light client's anchor and the dataset owners. It is as
// trusted as the code that reads it; this only checks its shape.

import { parseNodeUrl } from './node.mjs';
import { parseFunding } from './funding.mjs';

const ROOT = /^0x[0-9a-fA-F]{64}$/;
const OWNER = /^0x[0-9a-fA-F]{40}$/;

/** The datasets whose owners the app reads with. */
// `head`: the publisher of the head (docs/explorer-live.md, *Head blocks*): lc1's optimistic
// records and blocks1's tip records, under the live datasets' owner.
export const DATASETS = ['blocks1', 'tx1', 'addr1', 'lc1', 'state1', 'head'];

/**
 * The datasets whose owner may be a list of segments (docs/explorer-live.md, *Datasets as
 * segments*): an ended dataset, then the live one that continues it under another key.
 */
export const SEGMENTED = ['blocks1', 'tx1', 'addr1'];

// `[{owner, first, last?}]`, oldest first: each but the newest ends (`last`), and each starts
// past the one before it. Only the newest may leave `last` out (open).
function parseSegments(k, list) {
  if (!list.length) throw new Error(`config: ${k}: no segments`);
  const out = [];
  list.forEach((g, i) => {
    if (typeof g !== 'object' || g === null || !OWNER.test(g.owner ?? '')) throw new Error(`config: ${k} segment ${i}: an owner address is needed`);
    if (!Number.isSafeInteger(g.first) || g.first < 0) throw new Error(`config: ${k} segment ${i}: first is not a block number`);
    const newest = i === list.length - 1;
    if (g.last !== undefined && g.last !== null && (!Number.isSafeInteger(g.last) || g.last < g.first)) throw new Error(`config: ${k} segment ${i}: last is not a block number at or above first`);
    if (!newest && (g.last === undefined || g.last === null)) throw new Error(`config: ${k} segment ${i}: only the newest segment may be open`);
    if (i > 0 && g.first <= out[i - 1].last) throw new Error(`config: ${k} segment ${i}: starts at or below the end of the one before`);
    out.push({ owner: g.owner.toLowerCase(), first: g.first, last: g.last ?? null });
  });
  return out;
}

/**
 * The config in `text` (the JSON of `<script id="e2s-config">`), checked:
 * `{chain, anchor: {period, root}, owners: {<dataset>: hex | null}, segments, release, node}`.
 * An owner left out or null is a dataset not published yet. blocks1, tx1 and addr1 may name
 * a list of segments instead (`SEGMENTED`): `segments.<dataset>` is that list, oldest first
 * (one open segment for a single owner, none for no owner), and `owners.<dataset>` the newest
 * segment's owner. `node`, optional, is the data
 * node of a test build (a bee-factory's Bee API, `explorer/configs/`): it comes before
 * Freedom's node and the public gateway, which hold none of a test build's data. A `node`
 * that is a path (`/swarm`) is on the page's own origin, resolved against `base` (the
 * page's URL): a demo behind a proxy that serves the app and the node's reads together.
 * `funding`, optional: the release's postage batches whose funding the settings show
 * (`parseFunding` in funding.mjs), or null; a list that does not parse is no throw but
 * `funding` null and `fundingError` its reason (null otherwise), shown in the settings.
 * Throws on anything else.
 */
export function parseConfig(text, base = globalThis.location?.href) {
  let c;
  try {
    c = JSON.parse(text);
  } catch (e) {
    throw new Error(`the config is not JSON: ${e.message}`);
  }
  if (typeof c !== 'object' || c === null) throw new Error('the config is not an object');
  if (!Number.isSafeInteger(c.chain) || c.chain <= 0) throw new Error(`config: not a chain ID: ${c.chain}`);
  const a = c.anchor;
  if (!a || !Number.isSafeInteger(a.period) || a.period < 0 || !ROOT.test(a.root ?? '')) {
    throw new Error('config: the anchor needs a period and a 32-byte root');
  }
  const owners = {};
  const segments = {};
  for (const [k, v] of Object.entries(c.owners ?? {})) {
    if (!DATASETS.includes(k)) throw new Error(`config: unknown dataset ${k}`);
    if (k === 'state1' && v !== null && v !== undefined) {
      // An owner, `{owner, nibble}` (a base that is a part, holding the keys whose first nibble
      // is `nibble`), or a list of those: several sets the release trusts, of which a node may
      // hold any (Chain reads the most complete one the node answers for).
      const named = (Array.isArray(v) ? v : [v]).map(state1Source);
      if (!named.length) throw new Error('config: state1 names no source');
      // A part's origin, head and crown are its whole base's (state1.md, *A part of the
      // base*): two sources under one owner cannot be told apart on a node.
      const seen = new Set();
      for (const g of named) {
        if (seen.has(g.owner)) throw new Error(`config: state1 names owner ${g.owner} twice`);
        seen.add(g.owner);
      }
    } else if (Array.isArray(v)) {
      if (!SEGMENTED.includes(k)) throw new Error(`config: ${k} takes one owner, not segments`);
      segments[k] = parseSegments(k, v);
    } else if (v !== null && v !== undefined) {
      if (!OWNER.test(v)) throw new Error(`config: the ${k} owner is not an address: ${v}`);
      if (SEGMENTED.includes(k)) segments[k] = [{ owner: v.toLowerCase(), first: null, last: null }];
    }
  }
  // `owners`: the newest segment's owner, the one the head is read from.
  for (const d of DATASETS) {
    const v = c.owners?.[d];
    owners[d] = d === 'state1' ? (v ? state1Sources(v)[0].owner : null)
      : Array.isArray(v) ? (segments[d].at(-1)?.owner ?? null) : v ? v.toLowerCase() : null;
    if (SEGMENTED.includes(d) && !segments[d]) segments[d] = [];
  }
  if (c.release !== undefined && typeof c.release !== 'string') throw new Error('config: release is not a string');
  let node = null;
  if (c.node !== undefined && c.node !== null) {
    const path = typeof c.node === 'string' && c.node.startsWith('/') && !c.node.startsWith('//');
    if (path && !base) throw new Error('config: node: a path needs the page\'s URL');
    const p = parseNodeUrl(path ? new URL(c.node, base).href : c.node);
    if (p.error) throw new Error(`config: node: ${p.error}`);
    node = p.url;
  }
  return {
    chain: c.chain,
    anchor: { period: a.period, root: a.root.toLowerCase() },
    owners,
    segments,
    // state1's sources, whole bases first (`[{owner, nibble}]`, nibble null for a whole base),
    // and the first one's part (0 to 15) or null, as before there were several.
    state1Sources: c.owners?.state1 ? state1Sources(c.owners.state1) : [],
    state1Nibble: c.owners?.state1 ? state1Sources(c.owners.state1)[0].nibble : null,
    release: c.release ?? null,
    node,
    ...funding(c.funding),
  };
}

// One state1 source of the config, checked: `{owner, nibble}` (nibble null for a whole base).
function state1Source(s) {
  const o = typeof s === 'string' ? { owner: s } : s;
  if (!o || typeof o !== 'object' || Array.isArray(o)) throw new Error('config: a state1 source is an owner or {owner, nibble}');
  if (!OWNER.test(o.owner ?? '')) throw new Error(`config: the state1 owner is not an address: ${o.owner}`);
  if (o.nibble !== undefined && o.nibble !== null && !(Number.isInteger(o.nibble) && o.nibble >= 0 && o.nibble < 16)) throw new Error(`config: state1 nibble ${o.nibble}: 0 to 15`);
  return { owner: o.owner.toLowerCase(), nibble: o.nibble ?? null };
}

// The config's state1 sources, most complete first: whole bases, then parts, each in the
// config's order.
function state1Sources(v) {
  const all = (Array.isArray(v) ? v : [v]).map(state1Source);
  return [...all.filter((s) => s.nibble === null), ...all.filter((s) => s.nibble !== null)];
}

// The optional, unverified batch funding (funding.mjs): `{funding, fundingError}`. A list
// that does not parse costs its own section, which says so, never the verified pages.
function funding(f) {
  try {
    return { funding: parseFunding(f), fundingError: null };
  } catch (e) {
    return { funding: null, fundingError: String(e?.message ?? e) };
  }
}
