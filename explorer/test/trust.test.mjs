// The light client behind the pages (explorer/src/trust.mjs) on mainnet's lc1 objects,
// published as SOCs by a test key (crates/wasm/tests/lc1-socs.bin, as
// crates/wasm/js/test/lc1.test.mjs reads them). Needs the wasm module built; E2S_WASM
// names another module file.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { load, hex } from '../wasm/e2s.mjs';
import { KIND } from '../wasm/lc1.mjs';
import { Trust, NotPublished, Stale, Replaced, trustKey } from '../src/trust.mjs';
import { memoryStore } from '../src/store.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));
const e2s = await load(readFileSync(process.env.E2S_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm`));
const testdata = (name) => new Uint8Array(readFileSync(`${repo}testdata/lc1/${name}`));

const ROOT_1925 = '0x3a7148994e64106d40403b4639a49f6a8f1da5cec1b26051ec38459c73666839';
const ROOT_1927 = '0x5e82a5a6d5933f32454a3caff6cffa33f60f39c7178d058bda2d61d0cfb43ef2';

const fixture = new Uint8Array(readFileSync(`${repo}crates/wasm/tests/lc1-socs.bin`));
const chunks = new Map();
let at = 0;
while (fixture.length - at > 20) {
  const address = hex(fixture.slice(at, at + 32));
  const len = new DataView(fixture.buffer, fixture.byteOffset + at + 32, 4).getUint32(0, true);
  chunks.set(address, fixture.slice(at + 36, at + 36 + len));
  at += 36 + len;
}
const owner = hex(fixture.slice(at));

function splitUpdates(body) {
  const out = [];
  const view = new DataView(body.buffer, body.byteOffset, body.byteLength);
  for (let i = 0; i < body.length; ) {
    const len = Number(view.getBigUint64(i, true));
    out.push(body.slice(i + 12, i + 8 + len));
    i += 8 + len;
  }
  return out;
}
const files = new Map(
  [testdata('bootstrap-mainnet-0x3a714899.ssz'), ...splitUpdates(testdata('updates-mainnet-1925-1926.bin')), testdata('summaries-mainnet-15788992.bin')]
    .map((f) => [hex(e2s.fileReference(f)), f]),
);

function source(reads, drop = []) {
  return {
    async chunk(address) {
      reads.push(hex(address));
      return drop.includes(hex(address)) ? null : chunks.get(hex(address)) ?? null;
    },
    async bytes(reference, length) {
      reads.push(hex(reference));
      return files.get(hex(reference))?.slice(0, length) ?? null;
    },
  };
}

const spec = e2s.chain(1);
const address = (kind, key) => hex(e2s.socAddress(e2s.lc1Identifier(1, kind, key), owner));
const finalityEpoch = (() => {
  for (let e = 15_788_992 / 32; e < 15_788_992 / 32 + 64; e++) if (chunks.has(address(KIND.finality, e))) return e;
  throw new Error('no finality record in the fixture');
})();
const now = spec.genesisTime + ((finalityEpoch + 1) * 32 + 3) * spec.secondsPerSlot;
const anchor = { period: 1925, root: ROOT_1925 };

test('a first visit syncs from the anchor and stores the state; the same epoch reads nothing', async () => {
  const store = memoryStore();
  const reads = [];
  const told = [];
  const t = new Trust(e2s, source(reads), { chainId: 1, owner, anchor, store, onSync: (x) => told.push(x) });
  const a = await t.refresh(now);
  assert.equal(told.length, 2);
  assert.deepEqual(told.map(({ id, ...x }) => x), [{ from: 'anchor', period: 1925 }, { end: true }]);
  assert.equal(told[0].id, told[1].id, 'a start and its end share an id');
  assert.equal(a.from, 'anchor');
  assert.equal(a.behind, false);
  assert.equal(a.state.finalizedRoot, ROOT_1927);
  assert.equal(a.finality.epoch, finalityEpoch);
  assert.ok((await store.get(trustKey(1, owner))).saved.length > 0);

  const n = reads.length;
  const [b, c] = await Promise.all([t.refresh(now + 60), t.refresh(now + 120)]);
  assert.equal(reads.length, n, 'no read within the epoch');
  assert.deepEqual(b, a);
  assert.deepEqual(c, a);

  // The next epoch carries on from the client in memory and still says where it started.
  const d = await t.refresh(now + 32 * 12);
  assert.deepEqual(told.slice(2).map(({ id, ...x }) => x), [{ from: 'held', period: 1927 }, { end: true }], 'the next epoch is told as carried on');
  assert.ok(told[2].id > told[0].id);
  assert.equal(d.from, 'anchor');
  assert.equal(d.epoch, a.epoch + 1);
  t.dispose();
  await assert.rejects(t.refresh(now + 64 * 12), /replaced/);
});

test('a returning visit resumes from the store without the bootstrap', async () => {
  const store = memoryStore();
  const first = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store });
  await first.refresh(now);
  first.synced.client.drop();
  const drop = [address(KIND.bootstrap, 1925), address(KIND.update, 1925), address(KIND.update, 1926)];
  const t = new Trust(e2s, source([], drop), { chainId: 1, owner, anchor, store });
  const r = await t.refresh(now);
  assert.equal(r.from, 'saved');
  assert.equal(r.state.finalizedRoot, ROOT_1927);
  t.synced.client.drop();
});

test('with `walked`, the state after the period walk is stored and resumed from, not the rotated one', async () => {
  const store = memoryStore();
  const first = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store, walked: true });
  const a = await first.refresh(now);
  const kept = (await store.get(trustKey(1, owner))).saved;
  assert.deepEqual(kept, first.synced.walked);
  assert.notDeepEqual(kept, first.synced.client.save(), 'the finality record moved the client on');
  // The next epoch carries on from the walked state in memory, and reaches the same head.
  const b = await first.refresh(now + 32 * 12);
  assert.equal(b.state.finalizedRoot, a.state.finalizedRoot);
  assert.deepEqual((await store.get(trustKey(1, owner))).saved, kept, 'nothing new to walk: the same state');
  first.dispose();
  // A returning visit resumes from it without the bootstrap or the updates.
  const drop = [address(KIND.bootstrap, 1925), address(KIND.update, 1925), address(KIND.update, 1926)];
  const t = new Trust(e2s, source([], drop), { chainId: 1, owner, anchor, store, walked: true });
  const r = await t.refresh(now);
  assert.equal(r.from, 'saved');
  assert.equal(r.state.finalizedRoot, ROOT_1927);
  t.dispose();
});

test('a bound handed to the Trust reaches the sync', async () => {
  const late = now + 14 * 8192 * 12;
  const strict = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store: memoryStore() });
  await assert.rejects(strict.refresh(late), /weak-subjectivity/);
  strict.dispose();
  const open = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store: memoryStore(), bound: Infinity });
  await assert.rejects(open.refresh(late), (e) => e.name === 'Missing' && /did not return update:1927/.test(e.message));
  open.dispose();
});

test('a walk that fails part way leaves its progress in the store, and the next visit resumes there', async () => {
  const store = memoryStore();
  const broken = source([]);
  const failAt = address(KIND.update, 1926);
  const failing = { ...broken, chunk: async (a) => { if (hex(a) === failAt) throw new Error('node down'); return broken.chunk(a); } };
  const first = new Trust(e2s, failing, { chainId: 1, owner, anchor, store, walked: true, saveEvery: 1 });
  await assert.rejects(first.refresh(now), /node down/);
  first.dispose();
  const kept = await store.get(trustKey(1, owner));
  assert.equal(kept.anchor, `${anchor.period}:${anchor.root}`);
  const c = e2s.restore(1, kept.saved);
  assert.equal(c.state().period, 1925, 'the state after update:1925');
  c.drop();
  const drop = [address(KIND.bootstrap, 1925), address(KIND.update, 1925)];
  const t = new Trust(e2s, source([], drop), { chainId: 1, owner, anchor, store, walked: true });
  const r = await t.refresh(now);
  assert.equal(r.from, 'saved');
  assert.equal(r.state.finalizedRoot, ROOT_1927);
  t.dispose();
  // Without `walked`, or on a session anchor, nothing is stored during the walk.
  for (const o of [{}, { walked: true, sessionAnchor: true }]) {
    const s2 = memoryStore();
    const x = new Trust(e2s, failing, { chainId: 1, owner, anchor, store: s2, saveEvery: 1, ...o });
    await assert.rejects(x.refresh(now), /node down/);
    x.dispose();
    assert.equal(await s2.get(trustKey(1, owner)), undefined);
  }
});

test('a session anchor neither uses nor writes the store', async () => {
  const store = memoryStore();
  const first = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store });
  await first.refresh(now);
  first.dispose();
  const kept = await store.get(trustKey(1, owner));
  const reads = [];
  const t = new Trust(e2s, source(reads), { chainId: 1, owner, anchor, store, sessionAnchor: true });
  const r = await t.refresh(now);
  assert.equal(r.from, 'anchor', 'a usable stored state is passed over');
  assert.ok(reads.includes(address(KIND.bootstrap, 1925)));
  assert.deepEqual(await store.get(trustKey(1, owner)), kept, 'nothing written');
  t.dispose();
});

test('concurrent callers share one sync', async () => {
  const reads = [];
  const t = new Trust(e2s, source(reads), { chainId: 1, owner, anchor, store: memoryStore() });
  const [a, b] = await Promise.all([t.refresh(now), t.refresh(now + 1)]);
  assert.deepEqual(a, b);
  assert.equal(reads.filter((r) => r === address(KIND.bootstrap, 1925)).length, 1);
  t.dispose();
});

// A source whose reads wait until the test lets them go.
function held(reads) {
  const inner = source(reads);
  let open;
  const gate = new Promise((r) => (open = r));
  return {
    open,
    chunk: async (a) => (await gate, inner.chunk(a)),
    bytes: async (a, n) => (await gate, inner.bytes(a, n)),
  };
}

test('a light client replaced, or moved to another node, during a sync', async () => {
  const store = memoryStore();
  const slow = held([]);
  const t = new Trust(e2s, slow, { chainId: 1, owner, anchor, store });
  const p = t.refresh(now);
  t.dispose();
  slow.open();
  await assert.rejects(p, Replaced);
  assert.equal(await store.get(trustKey(1, owner)), undefined, 'the dropped result is not stored');

  // A node change: the waiting caller is answered by a sync on the new node.
  const old = held([]);
  const reads = [];
  const u = new Trust(e2s, old, { chainId: 1, owner, anchor, store });
  const q = u.refresh(now);
  u.setSource(source(reads));
  old.open();
  assert.equal((await q).from, 'anchor');
  assert.ok(reads.includes(address(KIND.bootstrap, 1925)), 'read on the new node');
  u.dispose();
});

test('a failed refresh after a verified epoch answers from that epoch', async () => {
  const store = memoryStore();
  let fail = false;
  const inner = source([]);
  const down = () => { throw new Error('the node is down'); };
  const src = { chunk: async (a) => (fail ? down() : inner.chunk(a)), bytes: async (r, n) => (fail ? down() : inner.bytes(r, n)) };
  const t = new Trust(e2s, src, { chainId: 1, owner, anchor, store });
  const a = await t.refresh(now);
  fail = true;
  const b = await t.refresh(now + 32 * 12); // the next epoch
  assert.equal(b.state.finalizedRoot, a.state.finalizedRoot);
  assert.match(b.refreshError.message, /the node is down/);
  assert.equal(b.epoch, a.epoch, 'the epoch it verified');
  t.dispose();

  // A node that refuses reads is thrown even so, so the page moves to the next node.
  let off = false;
  const unavailable = () => { throw Object.assign(new Error('off'), { name: 'Unavailable' }); };
  const u = new Trust(e2s, { chunk: async (x) => (off ? unavailable() : inner.chunk(x)), bytes: async (r, n) => (off ? unavailable() : inner.bytes(r, n)) },
    { chainId: 1, owner, anchor, store: memoryStore() });
  await u.refresh(now);
  off = true;
  await assert.rejects(u.refresh(now + 32 * 12), (e) => e.name === 'Unavailable');
  u.dispose();
});

test('no owner, and an anchor past the bound', async () => {
  const store = memoryStore();
  await assert.rejects(new Trust(e2s, source([]), { chainId: 1, owner: null, anchor, store }).refresh(now), NotPublished);
  const late = now + 14 * spec.slotsPerPeriod * spec.secondsPerSlot;
  await assert.rejects(new Trust(e2s, source([]), { chainId: 1, owner, anchor, store }).refresh(late), Stale);
});

test('a state from another anchor, or an unreadable store, is passed over', async () => {
  const store = memoryStore();
  const first = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store });
  await first.refresh(now);
  first.dispose();
  // Same owner, another shipped anchor: the stored state is not used.
  const other = { period: 1925, root: '0x' + '00'.repeat(32) };
  const kept = await store.get(trustKey(1, owner));
  await store.put(trustKey(1, owner), { ...kept, anchor: `${other.period}:${other.root}` });
  const t = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store });
  assert.equal((await t.refresh(now)).from, 'anchor');
  t.dispose();

  const broken = { get: async () => { throw new Error('evicted'); }, put: async () => {} };
  const u = new Trust(e2s, source([]), { chainId: 1, owner, anchor, store: broken });
  assert.equal((await u.refresh(now)).from, 'anchor');
  u.dispose();
});

test('a failed sync is not tried again in its epoch, unless the node changes', async () => {
  const store = memoryStore();
  const reads = [];
  const t = new Trust(e2s, source(reads, [address(KIND.bootstrap, 1925)]), { chainId: 1, owner, anchor, store });
  const first = await t.refresh(now).catch((e) => e);
  assert.ok(first instanceof Error);
  const n = reads.length;
  await assert.rejects(t.refresh(now + 30), (e) => e === first);
  assert.equal(reads.length, n, 'no read within RETRY_AFTER_S');
  // A minute later it is tried again.
  await assert.rejects(t.refresh(now + 61));
  assert.ok(reads.length > n, 'tried again after RETRY_AFTER_S');
  t.setSource(source(reads));
  assert.equal((await t.refresh(now + 120)).from, 'anchor');
  t.dispose();
});
