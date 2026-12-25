// The catalog feed for the explorer (docs/catalog-feed.md, docs/explorer-app.md, *The
// catalog*): the owners it names, in place of those the release ships. Only the owners and
// ranges: the light client's anchor stays the release's.

import { entriesOf, headEntry, lc1Entry, needsNewer } from '../wasm/catalog.mjs';
import { DATASETS, SEGMENTED } from './config.mjs';

/** Read again after a day; earlier, when records are missing, but at most once an hour. */
export const DAILY_S = 24 * 3600;
export const HOURLY_S = 3600;

// An older blocks1 segment is read from its end record, which only an ended one has. So of the
// others only the newest segment is taken: the live one or, without one, a retiring one that
// reaches past every ended one.
function blocks1List(entries) {
  const ended = entries.filter((e) => e.status === 'ended');
  const end = (e) => e.last ?? Infinity;
  const newest = entries.find((e) => e.status === 'live')
    ?? entries.find((e) => e.status === 'retiring' && ended.every((o) => end(o) <= end(e)));
  return newest ? [newest, ...ended] : ended;
}

// The segments of a dataset (config.mjs, `segments`) from its entries: every block is the
// first entry's that covers it, in their order of preference, so no two overlap.
function segmentsOf(dataset, entries) {
  const list = dataset === 'blocks1' ? blocks1List(entries) : entries;
  const out = [];
  for (const e of list) {
    let from = e.first;
    const end = e.last ?? Infinity;
    for (const g of [...out].sort((a, b) => a.first - b.first)) {
      if (g.last < from || g.first > end) continue;
      if (g.first > from) out.push({ owner: e.owner, first: from, last: g.first - 1 });
      from = g.last + 1;
    }
    if (from <= end && from < Infinity) out.push({ owner: e.owner, first: from, last: end });
  }
  out.sort((a, b) => a.first - b.first);
  // One open segment is a plain owner: its own origin record says where it starts.
  if (out.length === 1 && out[0].last === Infinity) return [{ owner: out[0].owner, first: null, last: null }];
  return out.map((g) => ({ ...g, last: g.last === Infinity ? null : g.last }));
}

/**
 * `shipped` (config.mjs's config) with the owners the `catalog` names for its chain. A
 * dataset the catalog has no readable entry for keeps the shipped one: the catalog may be
 * older than the release, or need a newer one. So does one whose live entry is not readable,
 * unless a readable retiring one still stands in for it. No catalog: `shipped` itself.
 */
export function withCatalog(shipped, catalog) {
  if (!catalog) return shipped;
  // A live entry this version cannot read: its other entries alone would show an ended
  // dataset where the shipped owner may still be read.
  const unread = (d) => catalog.datasets.some((e) => e.chain === shipped.chain && e.dataset === d && e.status === 'live' && e.unknownKinds.length)
    && entriesOf(catalog, shipped.chain, d).every((e) => e.status === 'ended');
  const entries = (d) => (unread(d) ? [] : entriesOf(catalog, shipped.chain, d));
  const owners = { ...shipped.owners };
  const segments = { ...shipped.segments };
  let { state1Sources } = shipped;
  for (const d of SEGMENTED) {
    const list = segmentsOf(d, entries(d));
    if (!list.length) continue;
    segments[d] = list;
    owners[d] = list.at(-1).owner;
  }
  const lc1 = unread('lc1') ? null : lc1Entry(catalog, shipped.chain, shipped.anchor.period);
  if (lc1) owners.lc1 = lc1.owner;
  // The head being replaced, while the new one needs a newer version.
  const head = headEntry(catalog, shipped.chain)
    ?? (needsNewer(catalog, shipped.chain).includes('head') ? entries('head').find((e) => e.status === 'retiring') : null);
  if (head) owners.head = head.owner;
  // The newest state first, then older bases where a node lacks it: live, ended, retiring.
  const rank = ['live', 'ended', 'retiring'];
  const bases = entries('state1').sort((a, b) => rank.indexOf(a.status) - rank.indexOf(b.status) || b.base - a.base);
  if (bases.length) {
    state1Sources = [...new Set(bases.map((e) => e.owner))].map((owner) => ({ owner, nibble: null }));
    owners.state1 = state1Sources[0].owner;
  }
  return { ...shipped, owners, segments, state1Sources };
}

/** Whether two configs read other owners or ranges. */
export function differs(a, b) {
  const of = (c) => JSON.stringify([DATASETS.map((d) => c.owners[d]), SEGMENTED.map((d) => c.segments[d]), c.state1Sources]);
  return of(a) !== of(b);
}

/**
 * Whether to read the feed again at `now` (unix seconds): never read, a day after the last
 * successful read (`at`), or, with records `missing`, an hour after the last try. A failed
 * try is not repeated within the hour either.
 */
export function due({ at = null, tried = null }, now, missing = false) {
  if (tried !== null && now - tried < HOURLY_S) return false;
  return missing || at === null || now - at >= DAILY_S;
}

/** What the page says of the catalog, from the worker's state. */
export function catalogInfo(c, chain) {
  return {
    owner: c.owner,
    index: c.catalog ? c.index : null,
    updated: c.catalog?.updated ?? null,
    at: c.at ?? null,
    error: c.error ? String(c.error.message ?? c.error) : null,
    newer: c.catalog ? needsNewer(c.catalog, chain) : [],
  };
}
