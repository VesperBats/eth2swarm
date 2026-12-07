// The read cache (explorer/src/cache.mjs) over a fake module and source: it keeps only what
// checks against its address, never a miss, and reads made together share one request.
// IndexedDB is not in Node: its cache is tried in a browser (docs/explorer-app.md).

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { cachedSource, memoryCache, tiered } from '../src/cache.mjs';

const hx = (b) => b.toString(16).padStart(2, '0').repeat(32);
const OWNER = '0x' + '0a'.repeat(20);

// A "module" whose checks are: a SOC's first byte names its owner's first byte, a chunk's
// and a file's first byte its address's.
const e2s = {
  verifySoc(raw, address, owner) {
    if (raw[0] !== parseInt(owner.slice(2, 4), 16) || raw[1] !== parseInt(address.slice(0, 2), 16)) throw new Error('VerifyError');
    return raw.slice(2);
  },
  checkedFileChunk(wire, address) {
    if (wire[0] !== parseInt(address.slice(0, 2), 16)) throw new Error('VerifyError');
    return { span: BigInt(wire.length), payload: wire };
  },
  fileReference(data) {
    return new Uint8Array(32).fill(data[0]);
  },
};

function source() {
  const reads = [];
  const held = new Map();
  return {
    reads,
    held,
    kind: 'http',
    name: 'fake',
    async chunk(address, kind) {
      reads.push(['chunk', address, kind ?? null]);
      await null;
      return held.get(address) ?? null;
    },
    async bytes(reference, length) {
      reads.push(['bytes', reference, length]);
      await null;
      return held.get(reference) ?? null;
    },
  };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

test('kept once checked, read once, misses never kept', async () => {
  const src = source();
  const cache = memoryCache();
  const s = cachedSource(src, { e2s, cache, owners: [OWNER, null] });
  const soc = hx(0x11);
  src.held.set(soc, new Uint8Array([0x0a, 0x11, 7, 7]));
  const [a, b] = await Promise.all([s.chunk(soc), s.chunk(soc)]);
  assert.deepEqual(a, b);
  assert.equal(src.reads.length, 1, 'reads made together share one');
  await settle();
  assert.deepEqual(await s.chunk(soc), a);
  assert.equal(src.reads.length, 1, 'then from the cache');

  // A SOC another key signed, a chunk that does not hash to its address, a file that is not
  // its reference: handed on (the reader refuses them), never kept.
  const other = hx(0x22);
  src.held.set(other, new Uint8Array([0x0b, 0x22]));
  const bad = hx(0x33);
  src.held.set(bad, new Uint8Array([0x34]));
  const file = hx(0x44);
  src.held.set(file, new Uint8Array([0x45, 1, 2]));
  assert.ok(await s.chunk(other));
  assert.ok(await s.chunk(bad, 'cac'));
  assert.ok(await s.bytes(file, 3));
  await settle();
  await s.chunk(other);
  await s.chunk(bad, 'cac');
  await s.bytes(file, 3);
  assert.equal(src.reads.length, 7, 'what did not check is read again');

  const miss = hx(0x55);
  assert.equal(await s.chunk(miss), null);
  src.held.set(miss, new Uint8Array([0x0a, 0x55]));
  assert.ok(await s.chunk(miss), 'a miss is not kept: the record is read when it appears');

  // A file and a file-tree chunk that check are kept; a file asked for at another length
  // is read (the reader then refuses whichever is wrong).
  const good = hx(0x66);
  src.held.set(good, new Uint8Array([0x66, 9]));
  await s.bytes(good, 2);
  await s.chunk(good, 'cac');
  await settle();
  const n = src.reads.length;
  await s.bytes(good, 2);
  await s.chunk(good, 'cac');
  assert.equal(src.reads.length, n);
  await s.bytes(good, 5);
  assert.equal(src.reads.length, n + 1);
  // A SOC and a file-tree chunk at one address are kept apart.
  await s.chunk(good);
  assert.equal(src.reads.length, n + 2);
  assert.deepEqual(s.stats.hits > 0, true);
});

test('a source that fails is not kept, and its failure reaches the reader', async () => {
  const src = source();
  src.chunk = async () => {
    throw new Error('timeout');
  };
  const s = cachedSource(src, { e2s, cache: memoryCache(), owners: [OWNER] });
  await assert.rejects(s.chunk(hx(0x11)), /timeout/);
  await assert.rejects(s.chunk(hx(0x11)), /timeout/, 'tried again, not shared with the failed read');
});

test('a cache that fails is a miss', async () => {
  const src = source();
  const soc = hx(0x11);
  src.held.set(soc, new Uint8Array([0x0a, 0x11]));
  const broken = { get: async () => { throw new Error('IndexedDB'); }, put: async () => { throw new Error('IndexedDB'); } };
  const s = cachedSource(src, { e2s, cache: broken, owners: [OWNER] });
  assert.ok(await s.chunk(soc));
  await settle();
  assert.ok(await s.chunk(soc));
  assert.equal(src.reads.length, 2);
});

test('memory cache: least recently used out first, within its bytes', async () => {
  const m = memoryCache(10);
  await m.put('a', new Uint8Array(4));
  await m.put('b', new Uint8Array(4));
  await m.get('a'); // a is used: b goes first
  await m.put('c', new Uint8Array(4));
  assert.ok(await m.get('a'));
  assert.equal(await m.get('b'), undefined);
  assert.ok(await m.get('c'));
  await m.put('big', new Uint8Array(11));
  assert.equal(await m.get('big'), undefined, 'larger than the whole cache: not kept');

  const back = memoryCache();
  await back.put('x', new Uint8Array(2));
  const t = tiered(memoryCache(), back);
  assert.ok(await t.get('x'));
  await t.put('y', new Uint8Array(1));
  assert.ok(await back.get('y'));
});
