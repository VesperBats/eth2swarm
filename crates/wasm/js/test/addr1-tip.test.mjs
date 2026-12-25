// addr1-tip.mjs in Node, on a tip index the Rust test publishes and keeps current
// (crates/wasm/tests/addr1-tip-store.bin, `the_node_fixture_is_current` in src/addr/tip_fixture.rs).
// Run after building the module, as lc1.test.mjs says.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { load, bytes, hex, VerifyError } from '../e2s.mjs';
import { Addr1Tip } from '../addr1-tip.mjs';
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
const LAST = 1100;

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

function reader({ drop = [], seen = [] } = {}) {
  const src = {
    async chunk(address) {
      const a = hex(address);
      seen.push(a);
      return drop.includes(a) ? null : (chunks.get(a) ?? null);
    },
    async bytes(reference) {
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
    const got = await r.entries(address, meta.hashes[LAST], finalized(1023));
    assert.deepEqual(got.entries, above(entries, 1023), who);
    assert.equal(got.block, LAST);
    assert.equal(got.roles, meta.roles);
    assert.deepEqual(got.pieces.map((p) => p.last), [1100, 1099, 1098, 1097, 1096, 1095, 1087, 1079, 1071, 1063, 1055, 1047, 1039, 1031]);
    for (const p of got.pieces) assert.equal(p.hash, meta.hashes[p.last]);
  }
  assert.deepEqual((await r.entries(meta.quiet.address, meta.hashes[LAST], finalized(959))).entries, above(meta.quiet.entries, 959));
  assert.deepEqual((await r.entries(`0x${'55'.repeat(20)}`, meta.hashes[LAST], finalized(1023))).entries, []);
  // The finalized index reaches as far.
  assert.deepEqual((await r.entries(meta.quiet.address, meta.hashes[LAST], { lastBlock: 1151, lastBlockHash: meta.hashes[0] })).entries, []);
});

test('a block later only the new piece and its anchor are read', async () => {
  const seen = [];
  const r = reader({ seen });
  await r.entries(meta.quiet.address, meta.hashes[1099], finalized(1023));
  assert.equal(seen.length, 1 + 13, 'an anchor, and a bucket per piece');
  seen.length = 0;
  await r.entries(meta.quiet.address, meta.hashes[LAST], finalized(1023));
  assert.equal(seen.length, 2);
});

test('another branch, no anchor, and an index out of reach', async () => {
  const r = reader();
  const q = meta.quiet.address;
  await assert.rejects(r.entries(q, meta.hashes[LAST], { lastBlock: 1023, lastBlockHash: meta.hashes[1022] }), VerifyError);
  await assert.rejects(r.entries(q, meta.hashes[1095], finalized(1023)), Missing, 'no anchor before the groups were there');
  // Below what the anchor covers (584 on): on to the anchor of block 583, which is not there.
  await assert.rejects(r.entries(q, meta.hashes[LAST], finalized(511)), Missing);
});

test('a bucket that is not there fails the read, and is read again', async () => {
  const seen = [];
  await reader({ seen }).entries(meta.quiet.address, meta.hashes[LAST], finalized(1023));
  const drop = [seen[3]];
  const r = reader({ drop });
  await assert.rejects(r.entries(meta.quiet.address, meta.hashes[LAST], finalized(1023)), Missing);
  drop.length = 0;
  assert.equal((await r.entries(meta.quiet.address, meta.hashes[LAST], finalized(1023))).entries.length, 4);
  assert.ok(bytes(meta.quiet.address, 20));
});
