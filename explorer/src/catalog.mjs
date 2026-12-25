// The catalog feed for the explorer (docs/catalog-feed.md, docs/explorer-app.md, *The
// catalog*): the owners it names, in place of those the release ships. Only the owners and
// ranges: the light client's anchor stays the release's.

import { entriesOf, headEntry, lc1Entry, needsNewer } from '../wasm/catalog.mjs';
import { DATASETS, SEGMENTED } from './config.mjs';

/** Read again after a day; earlier, when records are missing, but at most once an hour. */
export const DAILY_S = 24 * 3600;
export const HOURLY_S = 3600;

// The catalog's entries of the shipped config's chain, in order of preference, without the
// retiring ones whose batch has run out (`paidUntil`: the publisher's overlap is over). Where this
// version cannot read a dataset's live entry, the retiring one it replaces takes its place: the
// one that reaches furthest, at least as far as every ended one, while its batch lasts. Without
// one the dataset has no entry: its ended ones alone would show an ended dataset where the
// shipped owner may still be read. blocks1 without any live entry the same, where a retiring
// one reaches further than the ended ones.
function readable(catalog, { chain, anchor }, now) {
  const today = new Date(now * 1000).toISOString().slice(0, 10); // as `paidUntil`
  const paid = (e) => (e.paidUntil ?? today) >= today;
  const end = (e) => e.last ?? Infinity;
  const datasets = [...new Set(catalog.datasets.map((e) => e.dataset))].flatMap((d) => {
    const all = entriesOf(catalog, chain, d);
    const list = all.filter((e) => e.status !== 'retiring' || paid(e));
    const unread = catalog.datasets.some((e) => e.chain === chain && e.dataset === d && e.status === 'live' && e.unknownKinds.length);
    if (list.some((e) => e.status === 'live') || (!unread && d !== 'blocks1')) return list;
    const ended = list.filter((e) => e.status === 'ended');
    const past = all.filter((e) => e.status === 'retiring' && ended.every((o) => end(o) < end(e) || (unread && end(o) === end(e))));
    const old = past
      .filter((e) => paid(e) && (d !== 'lc1' || e.firstPeriod <= anchor.period))
      .reduce((a, e) => (a && (end(a) - end(e) || (a.base ?? 0) - (e.base ?? 0)) >= 0 ? a : e), null);
    if (!old) return unread || past.length ? [] : ended;
    const rest = list.filter((e) => e !== old);
    // An index's ended entries stay before it, blocks1's are older segments below it.
    return d === 'tx1' || d === 'addr1'
      ? [...ended, old, ...rest.filter((e) => e.status !== 'ended')]
      : [{ ...old, status: 'live' }, ...rest];
  });
  return { ...catalog, datasets };
}

// The segments of a dataset (config.mjs, `segments`) from its entries: every block is the
// first entry's that covers it, in their order of preference, so no two overlap.
function segmentsOf(dataset, entries) {
  // An older blocks1 segment is read from its end record, which only an ended one has: the
  // others can only be the newest, the live one (`readable`).
  const live = entries.find((e) => e.status === 'live');
  const list = dataset === 'blocks1' ? [live, ...entries.filter((e) => e.status === 'ended')].filter(Boolean) : entries;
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
export function withCatalog(shipped, catalog, now = Date.now() / 1000) {
  if (!catalog) return shipped;
  const { chain } = shipped;
  const usable = readable(catalog, shipped, now);
  const entries = (d) => usable.datasets.filter((e) => e.dataset === d);
  const owners = { ...shipped.owners };
  const segments = { ...shipped.segments };
  let { state1Sources } = shipped;
  for (const d of SEGMENTED) {
    const list = segmentsOf(d, entries(d));
    if (!list.length) continue;
    segments[d] = list;
    owners[d] = list.at(-1).owner;
  }
  // By the release's anchor, also with another in use: the settings look for checkpoints
  // under one lc1 owner (docs/explorer-app.md, *The catalog*).
  const lc1 = lc1Entry(usable, chain, shipped.anchor.period);
  if (lc1) owners.lc1 = lc1.owner;
  const head = headEntry(usable, chain);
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
