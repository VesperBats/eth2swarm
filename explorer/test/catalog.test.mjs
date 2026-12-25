// The catalog's owners in the explorer's config (explorer/src/catalog.mjs), without wasm:
// the feed's reader has its own test (crates/wasm/js/test/catalog.test.mjs).

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { parseConfig } from '../src/config.mjs';
import { withCatalog, differs, due, catalogInfo } from '../src/catalog.mjs';

const o = (n) => '0x' + String(n).repeat(40);
const config = (more = {}) => parseConfig(JSON.stringify({
  chain: 1, anchor: { period: 1943, root: '0x' + 'ab'.repeat(32) },
  owners: { blocks1: o(1), tx1: o(1), addr1: o(1), lc1: o(1), state1: o(2), head: o(1) }, ...more,
}));
const entry = (dataset, n, more = {}) => ({ chain: 1, dataset, owner: o(n), status: 'live', unknownKinds: [], ...more });
const range = (dataset, n, first, last, status) => entry(dataset, n, { first, last, status });
const catalog = (...datasets) => ({ updated: 1_798_000_000, datasets });

test('the config names a catalog or none', () => {
  assert.equal(config().catalog, null);
  assert.equal(config({ catalog: '0x' + 'AB'.repeat(20) }).catalog, '0x' + 'ab'.repeat(20));
  assert.throws(() => config({ catalog: 'ab' }), /catalog/);
});

test('a catalog of the shipped owners changes nothing', () => {
  const c = config();
  assert.equal(withCatalog(c, null), c);
  const same = catalog(
    ...['blocks1', 'tx1', 'addr1'].map((d) => range(d, 1, 26570380, null, 'live')),
    entry('lc1', 1, { firstPeriod: 1053 }), entry('head', 1), entry('state1', 2, { base: 5, last: null }));
  assert.equal(differs(c, withCatalog(c, same)), false);
  // What it does not name, or this version cannot read, or is of another chain: as shipped.
  const less = catalog(
    entry('lc1', 9, { firstPeriod: 1944 }), entry('head', 9, { status: 'retiring' }),
    entry('state1', 9, { base: 5, last: null, unknownKinds: [99] }), { ...range('tx1', 9, 0, null, 'live'), chain: 100 });
  assert.equal(differs(c, withCatalog(c, less)), false);
});

test('a live entry this version cannot read leaves the dataset as shipped', () => {
  const c = config();
  const r = withCatalog(c, catalog(
    range('blocks1', 5, 0, 1000, 'ended'), { ...range('blocks1', 6, 1001, null, 'live'), unknownKinds: [99] },
    range('tx1', 6, 0, null, 'live')));
  assert.deepEqual([r.segments.blocks1, r.owners.blocks1, r.owners.tx1], [c.segments.blocks1, o(1), o(6)]);
});

test('a readable retiring entry stands in for a live one this version cannot read', () => {
  const next = (dataset, fields = {}) => ({ ...entry(dataset, 9, fields), unknownKinds: [99] });
  const r = withCatalog(config(), catalog(
    range('blocks1', 5, 0, 1000, 'ended'), range('blocks1', 6, 500, 2000, 'retiring'), next('blocks1', { first: 1500, last: null }),
    entry('state1', 4, { base: 10, last: 19, status: 'ended' }),
    entry('state1', 7, { base: 20, last: null, status: 'retiring' }), next('state1', { base: 30, last: null }),
    entry('head', 8, { status: 'retiring' }), next('head')));
  assert.deepEqual(r.segments.blocks1, [{ owner: o(5), first: 0, last: 499 }, { owner: o(6), first: 500, last: 2000 }]);
  assert.deepEqual([r.owners.state1, r.owners.head], [o(7), o(8)]);
  // The furthest of several, the others kept; lc1's only from the anchor's period on.
  const two = catalog(
    entry('lc1', 5, { firstPeriod: 1950, status: 'retiring' }), entry('lc1', 6, { firstPeriod: 1053, status: 'retiring', paidUntil: '2027-01-09' }),
    next('lc1', { firstPeriod: 1960 }),
    range('tx1', 5, 0, 1000, 'retiring'), range('tx1', 6, 1001, 2000, 'retiring'), next('tx1', { first: 1500, last: null }));
  const at = (day) => withCatalog(config(), two, Date.parse(day) / 1000);
  assert.deepEqual(at('2027-01-09').segments.tx1, [{ owner: o(5), first: 0, last: 1000 }, { owner: o(6), first: 1001, last: 2000 }]);
  assert.equal(at('2027-01-09').owners.lc1, o(6));
  assert.equal(at('2027-01-10').owners.lc1, o(1), 'its batch has run out');
  // Of two that reach as far, the newer base; tx1's ended ones stay before it.
  const tie = withCatalog(config(), catalog(
    entry('state1', 5, { base: 10, last: null, status: 'retiring' }), entry('state1', 6, { base: 20, last: null, status: 'retiring' }), next('state1', { base: 30, last: null }),
    range('tx1', 5, 0, 1000, 'ended'), range('tx1', 6, 0, 2000, 'retiring'), next('tx1', { first: 1500, last: null })));
  assert.deepEqual(tie.state1Sources.map((e) => e.owner), [o(6), o(5)]);
  assert.deepEqual(tie.segments.tx1, [{ owner: o(5), first: 0, last: 1000 }, { owner: o(6), first: 1001, last: 2000 }]);
  // A retiring one whose batch has run out takes no range from a paid one.
  const late = withCatalog(config(), catalog(
    { ...range('tx1', 5, 0, 2000, 'retiring'), paidUntil: '2027-01-01' }, { ...range('tx1', 6, 0, 3000, 'retiring'), paidUntil: '2027-02-01' },
    next('tx1', { first: 1500, last: null })), Date.parse('2027-01-10') / 1000);
  assert.deepEqual(late.segments.tx1, [{ owner: o(6), first: 0, last: 3000 }]);
  // The same beside a readable live one; alone it is no entry: the shipped owner stays.
  const tx10 = (...list) => withCatalog(config(), catalog(...list), Date.parse('2027-01-10') / 1000).segments.tx1;
  const live = range('tx1', 4, 1500, null, 'live');
  const out = { ...range('tx1', 5, 0, 2000, 'retiring'), paidUntil: '2027-01-01' };
  assert.deepEqual(tx10(live, out, range('tx1', 6, 0, 3000, 'retiring')), [{ owner: o(6), first: 0, last: 1499 }, { owner: o(4), first: 1500, last: null }]);
  assert.deepEqual(tx10(out), config().segments.tx1);
  // lc1: the entry that reaches back to the release's anchor (period 1943), not the live one.
  assert.equal(withCatalog(config(), catalog(entry('lc1', 5, { firstPeriod: 1950 }), entry('lc1', 6, { firstPeriod: 1053, status: 'ended' }))).owners.lc1, o(6));
  // blocks1: a live entry past its day stays the newest, an ended one an older segment.
  const b10 = (...list) => withCatalog(config(), catalog(...list), Date.parse('2027-01-10') / 1000).segments.blocks1;
  const gone = (e) => ({ ...e, paidUntil: '2027-01-01' });
  const two10 = [{ owner: o(5), first: 0, last: 1000 }, { owner: o(6), first: 1001, last: null }];
  assert.deepEqual(b10(gone(range('blocks1', 6, 1001, null, 'live')), range('blocks1', 5, 0, 1000, 'ended')), two10);
  assert.deepEqual(b10(gone(range('blocks1', 5, 0, 1000, 'ended')), range('blocks1', 7, 0, 500, 'retiring')), [{ owner: o(5), first: 0, last: 1000 }]);
  const parts = [range('blocks1', 5, 0, 500, 'ended'), range('blocks1', 6, 501, 1000, 'ended')];
  assert.deepEqual(b10(...parts, range('blocks1', 7, 0, 1000, 'retiring')), [{ owner: o(5), first: 0, last: 500 }, { owner: o(6), first: 501, last: 1000 }]);
  // A finished blocks1 stays, whatever else retires.
  assert.deepEqual(withCatalog(config(), catalog(range('blocks1', 5, 0, 1000, 'ended'), range('blocks1', 6, 0, 500, 'retiring'))).segments.blocks1,
    [{ owner: o(5), first: 0, last: 1000 }]);
  // A finished blocks1 stays beside its old copy.
  for (const paidUntil of ['2027-01-01', '2028-01-01']) {
    assert.deepEqual(withCatalog(config(), catalog({ ...range('blocks1', 6, 0, 1000, 'retiring'), paidUntil }, range('blocks1', 5, 0, 1000, 'ended')),
      Date.parse('2027-01-10') / 1000).segments.blocks1, [{ owner: o(5), first: 0, last: 1000 }]);
  }
  // blocks1 with a live entry of a status not known, which the reader skips.
  assert.deepEqual(withCatalog(config(), catalog(range('blocks1', 5, 0, 1000, 'ended'), range('blocks1', 6, 500, 2000, 'retiring'))).segments.blocks1,
    [{ owner: o(5), first: 0, last: 499 }, { owner: o(6), first: 500, last: 2000 }]);
  // One that does not reach past the ended ones does not.
  const c = config();
  assert.deepEqual(withCatalog(c, catalog(
    range('blocks1', 5, 0, 1000, 'ended'), range('blocks1', 6, 0, 500, 'retiring'), next('blocks1', { first: 1001, last: null }),
  )).segments.blocks1, c.segments.blocks1);
});

test('new owners replace the shipped ones', () => {
  const c = config();
  const r = withCatalog(c, catalog(
    entry('lc1', 3, { firstPeriod: 1053 }), entry('head', 4), entry('state1', 5, { base: 10, last: null }),
    entry('state1', 6, { base: 20, last: null }), entry('state1', 2, { base: 30, last: 40, status: 'retiring' })));
  assert.equal(differs(c, r), true);
  assert.deepEqual([r.owners.lc1, r.owners.head, r.owners.state1, r.owners.tx1], [o(3), o(4), o(6), o(1)]);
  assert.deepEqual(r.state1Sources, [o(6), o(5), o(2)].map((owner) => ({ owner, nibble: null })));
  assert.deepEqual(r.anchor, c.anchor);
  assert.equal(c.owners.lc1, o(1), 'the shipped config is left as it was');
});

test('segments do not overlap, and the preferred entry has its whole range', () => {
  const segs = (d, ...list) => withCatalog(config(), catalog(...list.map((a) => range(d, ...a)))).segments[d];
  assert.deepEqual(segs('tx1', [3, 200, null, 'live'], [2, 0, 250, 'ended']), [
    { owner: o(2), first: 0, last: 199 }, { owner: o(3), first: 200, last: null }]);
  // An ended one inside a retiring one, which fills what is left on both sides.
  assert.deepEqual(segs('addr1', [2, 100, 199, 'ended'], [3, 0, 500, 'retiring']), [
    { owner: o(3), first: 0, last: 99 }, { owner: o(2), first: 100, last: 199 }, { owner: o(3), first: 200, last: 500 }]);
  // Two live ones: the first listed goes first.
  assert.deepEqual(segs('tx1', [2, 100, null, 'live'], [3, 0, null, 'live']), [
    { owner: o(3), first: 0, last: 99 }, { owner: o(2), first: 100, last: null }]);
  assert.deepEqual(segs('tx1', [2, 100, null, 'live'], [3, 100, 300, 'retiring']), [{ owner: o(2), first: null, last: null }]);
  // An older blocks1 segment needs an end record: not a retiring one.
  assert.deepEqual(segs('blocks1', [2, 100, null, 'live'], [3, 0, 150, 'retiring']), [{ owner: o(2), first: null, last: null }]);
  // Nor a second live one.
  assert.deepEqual(segs('blocks1', [2, 100, null, 'live'], [3, 0, null, 'live'], [4, 0, 50, 'ended']), [
    { owner: o(4), first: 0, last: 50 }, { owner: o(2), first: 100, last: null }]);
  assert.deepEqual(segs('blocks1', [3, 0, 150, 'retiring']), [{ owner: o(3), first: 0, last: 150 }]);
});

test('when the feed is read again', () => {
  const day = 86_400;
  assert.equal(due({}, 0), true);
  assert.equal(due({ at: 0, tried: 0 }, day - 1), false);
  assert.equal(due({ at: 0, tried: 0 }, day), true);
  assert.equal(due({ at: 0, tried: 0 }, 3599, true), false);
  assert.equal(due({ at: 0, tried: 0 }, 3600, true), true);
  assert.equal(due({ at: null, tried: 100 }, 200), false, 'a failed try waits an hour');
  assert.equal(due({ at: 0, tried: null }, 60, true), true, 'kept from an earlier visit');
});

test('what the page says of it', () => {
  const c = catalog(entry('tx1', 1, { unknownKinds: [99] }));
  assert.deepEqual(catalogInfo({ owner: o(7), index: 3, catalog: c, at: 5, error: new Error('no') }, 1),
    { owner: o(7), index: 3, updated: c.updated, at: 5, error: 'no', newer: ['tx1'] });
  assert.equal(catalogInfo({ owner: o(7), catalog: null, error: null }, 1).index, null);
});
