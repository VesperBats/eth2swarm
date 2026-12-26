// addr1-tip.mjs in Node, on a tip index the Rust test publishes and keeps current
// (crates/wasm/tests/addr1-tip-store.bin, `the_node_fixture_is_current` in src/addr/tip_fixture.rs).
// Run after building the module, as lc1.test.mjs says.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { load, hex, VerifyError } from '../e2s.mjs';
import { Addr1Tip, TooFarBehind } from '../addr1-tip.mjs';
import { Missing } from '../swarm.mjs';

const repo = fileURLToPath(new URL('../../../../', import.meta.url));
const wasmPath = process.env.E2S_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm`;
const e2s = await load(readFileSync(wasmPath));

const fixture = new Uint8Array(readFileSync(`${repo}crates/wasm/tests/addr1-tip-store.bin`));
const view = new DataView(fixture.buffer, fixture.byteOffset);
const chunks = new Map();
let at = 4;
for (let k = view.getUint32(0, true); k > 0; k--) {
  const len = view.getUint32(at + 32, true);
  chunks.set(hex(fixture.slice(at, at + 32)), fixture.slice(at + 36, at + 36 + len));
  at += 36 + len;
}
const meta = JSON.parse(new TextDecoder().decode(fixture.slice(at + 4, at + 4 + view.getUint32(at, true))));
const LAST = 556;

/** A whole file of the store, its leaves in order. */
function file(reference) {
  const wire = chunks.get(hex(reference));
  if (!wire) return null;
  const span = Number(new DataView(wire.buffer, wire.byteOffset).getBigUint64(0, true));
  const body = wire.slice(8);
  if (span <= 4096) return body;
  const parts = [];
  for (let i = 0; i < body.length; i += 32) parts.push(...file(body.slice(i, i + 32)));
  return Uint8Array.from(parts);
}

function reader({ drop = [], seen = [], files = [] } = {}) {
  const src = {
    async chunk(address) {
      const a = hex(address);
      seen.push(a);
      return drop.includes(a) ? null : (chunks.get(a) ?? null);
    },
    async bytes(reference) {
      files.push(reference);
      return file(reference);
    },
  };
  return new Addr1Tip(e2s, src, { chainId: 1, owner: meta.owner });
}

/** The finalized index as `Addr1.head()` gives it, ending at block `n`. */
const finalized = (n) => ({ lastBlock: n, lastBlockHash: meta.hashes[n] });
const above = (list, n) => list.filter((e) => e.block > n);

test('an address\'s entries above the finalized index, newest first', async () => {
  const r = reader();
  for (const who of ['busy', 'quiet', 'once']) {
    const { address, entries } = meta[who];
    const got = await r.entries(address, meta.hashes[LAST], finalized(479));
    assert.deepEqual(got.entries, above(entries, 479), who);
    assert.equal(got.block, LAST);
    assert.equal(got.roles, meta.roles);
    assert.deepEqual(got.pieces.map((p) => p.last), [556, 555, 554, 553, 552, 551, 543, 535, 527, 519, 511, 503, 495, 487]);
    for (const p of got.pieces) assert.equal(p.hash, meta.hashes[p.last]);
  }
  assert.deepEqual((await r.entries(meta.quiet.address, meta.hashes[LAST], finalized(415))).entries, above(meta.quiet.entries, 415));
  assert.deepEqual((await r.entries(`0x${'55'.repeat(20)}`, meta.hashes[LAST], finalized(479))).entries, []);
  // The finalized index reaches as far.
  assert.deepEqual((await r.entries(meta.quiet.address, meta.hashes[LAST], { lastBlock: 607, lastBlockHash: meta.hashes[0] })).entries, []);
});

test('an address in a paged bucket: its pages file is read whole', async () => {
  const files = [];
  const r = reader({ files });
  const { address, entries } = meta.once;
  assert.deepEqual((await r.entries(address, meta.hashes[LAST], finalized(479))).entries, entries);
  assert.equal(files.length, 1);
  assert.ok(file(files[0]).length > 4096, 'more than one page');
  // A bucket that states another number of pages than its file has.
  const s = reader();
  const { _json } = s;
  s._json = function (...a) {
    const got = _json.apply(this, a);
    if (got.pages) got.pages++;
    return got;
  };
  await assert.rejects(s.entries(address, meta.hashes[LAST], finalized(479)), (e) => e instanceof VerifyError && /has 2 pages, its record says 3/.test(e.message));
});

test('a block later only the new piece and its anchor are read', async () => {
  const seen = [];
  const r = reader({ seen });
  await r.entries(meta.quiet.address, meta.hashes[555], finalized(479));
  assert.equal(seen.length, 1 + 13, 'an anchor, and a bucket per piece');
  seen.length = 0;
  await r.entries(meta.quiet.address, meta.hashes[LAST], finalized(479));
  assert.equal(seen.length, 2);
});

test('another branch, no anchor, and an index out of reach', async () => {
  const r = reader();
  const q = meta.quiet.address;
  await assert.rejects(r.entries(q, meta.hashes[LAST], { lastBlock: 479, lastBlockHash: meta.hashes[478] }), VerifyError);
  await assert.rejects(r.entries(q, meta.hashes[551], finalized(479)), Missing, 'no anchor before the groups were there');
  const none = await r.entries(q, meta.hashes[551], finalized(479)).catch((e) => e);
  assert.equal(none.noAnchor, true);
  // The finalized index ends at the anchor's own block: the same one, or not.
  assert.deepEqual((await r.entries(q, meta.hashes[39], finalized(39))).entries, []);
  await assert.rejects(r.entries(q, meta.hashes[39], { lastBlock: 39, lastBlockHash: meta.hashes[0] }), VerifyError);
});

test('below what one anchor covers, on at the next', async () => {
  const r = reader();
  const { address, entries } = meta.quiet;
  assert.equal(entries.at(-1).block, 35);
  const got = await r.entries(address, meta.hashes[LAST], finalized(31));
  assert.deepEqual(got.entries, entries);
  assert.equal(got.pieces.length, 5 + 64 + 1);
  // Not there: no anchor of a head, so its parent's is no help.
  const seen = [];
  await reader({ seen }).entries(address, meta.hashes[LAST], finalized(31));
  const second = await reader({ drop: [seen[1]] }).entries(address, meta.hashes[LAST], finalized(31)).catch((e) => e);
  assert.ok(second instanceof Missing);
  assert.equal(second.noAnchor, undefined);
  // An entry changed by its reader is not changed for the next.
  got.entries[0].roles = 0;
  assert.deepEqual((await r.entries(address, meta.hashes[LAST], finalized(31))).entries, entries);
});

test('a bucket that is not there fails the read, and is read again', async () => {
  const seen = [];
  await reader({ seen }).entries(meta.quiet.address, meta.hashes[LAST], finalized(479));
  const drop = [seen[3]];
  const r = reader({ drop });
  await assert.rejects(r.entries(meta.quiet.address, meta.hashes[LAST], finalized(479)), Missing);
  drop.length = 0;
  assert.equal((await r.entries(meta.quiet.address, meta.hashes[LAST], finalized(479))).entries.length, 4);
});

test('an anchor below that is not of the block next to the first one\'s is refused', async () => {
  const r = reader();
  const { _json } = r;
  r._json = function (...a) {
    const got = _json.apply(this, a);
    if (got.first) got.first += 8;
    return got;
  };
  await assert.rejects(r.entries(meta.quiet.address, meta.hashes[LAST], finalized(31)), (e) => e instanceof VerifyError && /is of block 39, not 47/.test(e.message));
});

test('four anchors are read at most', async () => {
  const seen = [];
  const r = reader({ seen });
  r._json = () => ({ block: LAST, first: 1, roles: meta.roles, pieces: [], below: meta.hashes[LAST] });
  await assert.rejects(r.entries(meta.quiet.address, meta.hashes[LAST], finalized(31)), (e) => e instanceof TooFarBehind && /more than 4 anchors/.test(e.message));
  assert.equal(seen.length, 4);
});
