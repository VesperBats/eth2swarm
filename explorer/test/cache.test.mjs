// The read cache (explorer/src/cache.mjs) over a fake module and source: it keeps only what
// checks against its address, never a miss, and reads made together share one request.
// IndexedDB is not in Node: its cache is tested over a small fake below, and has not run
// in a browser yet (docs/explorer-app.md).

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { cachedSource, memoryCache, tiered } from '../src/cache.mjs';

const hx = (b) => b.toString(16).padStart(2, '0').repeat(32);
const OWNER = '0x' + '0a'.repeat(20);

const verifyError = () => Object.assign(new Error('does not check'), { name: 'VerifyError' });

// A "module" whose checks are: a SOC's first byte names its owner's first byte, a chunk's
// and a file's first byte its address's.
const e2s = {
  // An owner's address for any identifier is the owner's first byte, repeated.
  socAddress: (id, owner) => new Uint8Array(32).fill(parseInt(owner.slice(2, 4), 16)),
  verifySoc(raw, address, owner) {
    if (raw[0] !== parseInt(owner.slice(2, 4), 16) || raw[1] !== parseInt(address.slice(0, 2), 16)) throw verifyError();
    return raw.slice(2);
  },
  checkedFileChunk(wire, address) {
    if (wire[0] !== parseInt(address.slice(0, 2), 16)) throw verifyError();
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

test('a kept entry that no longer checks is dropped and read again', async () => {
  const src = source();
  const cache = memoryCache();
  const s = cachedSource(src, { e2s, cache, owners: [OWNER] });
  const soc = hx(0x11);
  src.held.set(soc, new Uint8Array([0x0a, 0x11, 1]));
  await cache.put(`s:${soc}`, new Uint8Array([0x0b, 0x11, 9])); // damaged, or put there by another script
  assert.deepEqual([...(await s.chunk(soc))], [0x0a, 0x11, 1]);
  assert.equal(src.reads.length, 1);
  await settle();
  assert.deepEqual([...(await s.chunk(soc))], [0x0a, 0x11, 1]);
  assert.equal(src.reads.length, 1, 'the node\'s answer replaced it');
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
  const touches = [];
  back.touch = (k) => touches.push(k);
  await back.put('x', new Uint8Array(2));
  let clock = 0;
  const t = tiered(memoryCache(), back, { now: () => clock });
  assert.ok(await t.get('x'));
  await t.put('y', new Uint8Array(1));
  assert.ok(await back.get('y'));
  // Hits in memory move the entry up the slower cache, at most every ten minutes.
  await t.get('x');
  await t.get('x');
  assert.deepEqual(touches, [], 'the back moved it up when it was read from it');
  clock += 11 * 60_000;
  await t.get('x');
  await t.get('x');
  assert.deepEqual(touches, ['x']);
});

// Just enough of IndexedDB for indexedDbCache: one database, object stores with an `at`
// index read whole (getAll, getAllKeys in the same order), transactions that commit after their requests settle, a quota on committed bytes,
// and an open that can be blocked.
function fakeIdb({ quota = Infinity, blocked = false } = {}) {
  const stores = new Map(); // name -> Map(key -> value)
  const fire = (target, name, extra = {}) => queueMicrotask(() => {
    Object.assign(target, extra);
    target[`on${name}`]?.({ target });
  });
  const size = () => [...(stores.get('data') ?? new Map()).values()].reduce((n, v) => n + v.length, 0);
  const db = {
    createObjectStore(name) {
      stores.set(name, new Map());
      return { createIndex() {} };
    },
    close() {},
    transaction(names) {
      const tx = { pending: 0, writes: [], error: null };
      const settle = () => {
        if (tx.pending > 0 || tx.ended) return;
        setTimeout(() => {
          if (tx.pending > 0 || tx.ended) return;
          tx.ended = true; // commits once
          // Commit: the writes apply together, or the quota aborts them all.
          const before = new Map([...stores].map(([n, m]) => [n, new Map(m)]));
          for (const w of tx.writes) w();
          if (size() > quota) {
            for (const [n, m] of before) stores.set(n, m);
            tx.error = Object.assign(new Error('quota'), { name: 'QuotaExceededError' });
            tx.onabort?.();
          } else tx.oncomplete?.();
        }, 0);
      };
      const req = (f) => {
        const r = {};
        tx.pending++;
        queueMicrotask(() => {
          r.result = f();
          r.onsuccess?.();
          tx.pending--;
          settle();
        });
        return r;
      };
      tx.objectStore = (name) => {
        const m = stores.get(name);
        return {
          get: (k) => req(() => m.get(k)),
          getKey: (k) => req(() => (m.has(k) ? k : undefined)),
          put: (v, k) => {
            tx.writes.push(() => m.set(k, v));
            settle();
          },
          delete: (k) => tx.writes.push(() => m.delete(k)),
          getAll: () => req(() => [...m.values()]),
          index: () => {
            const order = () => [...m.keys()].sort((a, b) => m.get(a).at - m.get(b).at);
            return {
              getAll: () => req(() => order().map((k) => m.get(k))),
              getAllKeys: () => req(() => order()),
            };
          },
        };
      };
      settle();
      return tx;
    },
  };
  return {
    stores,
    open() {
      const r = {};
      queueMicrotask(() => {
        if (blocked) return r.onblocked?.();
        r.result = db;
        if (!stores.size) r.onupgradeneeded?.();
        r.onsuccess?.();
      });
      return r;
    },
  };
}

test('IndexedDB cache: kept across opens, least recently used out, room made when full', async () => {
  const { indexedDbCache } = await import('../src/cache.mjs');
  let t = 0;
  const idb = fakeIdb();
  const a = await indexedDbCache(idb, { max: 100, now: () => t++ });
  for (const k of ['a', 'b', 'c', 'd']) await a.put(k, new Uint8Array(30));
  // 120 > 100: freed down to 90 at most, oldest first.
  assert.equal(await a.get('a'), undefined);
  assert.ok(await a.get('d'));
  const b = await indexedDbCache(idb, { max: 100, now: () => t++ });
  assert.ok(await b.get('d'), 'kept for the next visit');
  await b.put('big', new Uint8Array(60));
  assert.equal(await b.get('big'), undefined, 'over half the cache: not kept');

  // A quota below `max`: the refused put makes room for twice itself, oldest first, and
  // the next one is kept; another refusal within a few seconds frees nothing more.
  const q = fakeIdb({ quota: 100 });
  let clock = 0;
  const c = await indexedDbCache(q, { max: 200, now: () => clock++ }); // 1 ms a call
  for (const k of ['a', 'b', 'c']) await c.put(k, new Uint8Array(30));
  await c.put('d', new Uint8Array(30));
  assert.equal(await c.get('d'), undefined);
  assert.equal(await c.get('a'), undefined);
  assert.equal(await c.get('b'), undefined);
  assert.ok(await c.get('c'), 'twice the refused entry is freed, not more');
  await c.put('d', new Uint8Array(30));
  assert.ok(await c.get('d'));
  // Within a few seconds of the last pass a refusal frees nothing.
  await c.put('e', new Uint8Array(50));
  assert.ok(await c.get('c'));
  assert.ok(await c.get('d'));
  // Later, room for twice the entry again: 100 asked of the 60 held, so both go.
  clock += 10_000;
  await c.put('e', new Uint8Array(50));
  assert.equal(await c.get('c'), undefined);
  assert.equal(await c.get('d'), undefined);
  await c.put('e', new Uint8Array(50));
  assert.ok(await c.get('e'));

  await assert.rejects(indexedDbCache(fakeIdb({ blocked: true })), /held by another tab/);
});

test('IndexedDB cache: puts made together are evicted down to the mark, not below it', async () => {
  const { indexedDbCache } = await import('../src/cache.mjs');
  let t = 0;
  const idb = fakeIdb();
  const c = await indexedDbCache(idb, { max: 100, now: () => t++ });
  await Promise.all(Array.from({ length: 10 }, (_, i) => c.put(`k${i}`, new Uint8Array(20))));
  const held = [...idb.stores.get('data').values()].reduce((n, v) => n + v.length, 0);
  assert.ok(held <= 100, `held ${held}`);
  assert.ok(held >= 80, `evicted more than asked: ${held}`);
  assert.ok(await c.get('k9'), 'the newest stays');
});

test('IndexedDB cache: a recount finds other tabs\' writes, and leaves a cache under its size alone', async () => {
  const { indexedDbCache } = await import('../src/cache.mjs');
  let t = 0;
  const idb = fakeIdb();
  const one = await indexedDbCache(idb, { max: 100, now: () => t++, recountPuts: 4 });
  const two = await indexedDbCache(idb, { max: 100, now: () => t++, recountPuts: 4 });
  const held = () => [...idb.stores.get('data').values()].reduce((n, v) => n + v.length, 0);
  for (let i = 0; i < 3; i++) await one.put(`a${i}`, new Uint8Array(20));
  for (let i = 0; i < 3; i++) await two.put(`b${i}`, new Uint8Array(10));
  assert.equal(held(), 90);
  await two.put('b3', new Uint8Array(5)); // the 4th put: counts 95, under 100: nothing goes
  assert.equal(held(), 95);
  await one.put('a3', new Uint8Array(20)); // the 4th put: counts 115, over 100: down to 90
  assert.ok(held() <= 90, `held ${held()}`);
  assert.equal(await one.get('a0'), undefined, 'the oldest went first');
});

test('IndexedDB cache: a bad entry is dropped from memory and the database', async () => {
  const { indexedDbCache } = await import('../src/cache.mjs');
  let t = 0;
  const idb = fakeIdb();
  const back = await indexedDbCache(idb, { max: 1000, now: () => t++ });
  const soc = hx(0x11);
  await back.put(`s:${soc}`, new Uint8Array([0x0b, 0x11]));
  const src = source();
  src.held.set(soc, new Uint8Array([0x0a, 0x11]));
  const s = cachedSource(src, { e2s, cache: tiered(memoryCache(), back), owners: [OWNER] });
  assert.deepEqual([...(await s.chunk(soc))], [0x0a, 0x11]);
  await settle();
  await new Promise((r) => setTimeout(r, 5));
  assert.deepEqual([...idb.stores.get('data').get(`s:${soc}`)], [0x0a, 0x11], 'replaced by the node\'s answer');
  assert.equal(idb.stores.get('meta').size, 1);

  // A module that runs out of memory on the JS side (RangeError) is a miss: the entry stays,
  // and a different answer from the node is not kept over it.
  src.held.set(soc, new Uint8Array([0x0a, 0x11, 5]));
  const oom = { ...e2s, verifySoc: () => { throw new RangeError('memory'); } };
  const n = src.reads.length;
  assert.deepEqual([...(await cachedSource(src, { e2s: oom, cache: back, owners: [OWNER] }).chunk(soc))], [0x0a, 0x11, 5]);
  assert.equal(src.reads.length, n + 1, 'the hit was not taken unchecked');
  await new Promise((r) => setTimeout(r, 5));
  assert.deepEqual([...idb.stores.get('data').get(`s:${soc}`)], [0x0a, 0x11]);

  // A module as E2S is: a trap sets `trapped`, and every later call throws a plain Error.
  const module = () => {
    const m = { ...e2s, trapped: null };
    m.verifySoc = () => {
      if (m.trapped) throw new Error('the module trapped earlier');
      m.trapped = 'unreachable';
      throw new WebAssembly.RuntimeError('unreachable');
    };
    return m;
  };
  // Trapped earlier on something else: nothing is dropped.
  const old = module();
  old.trapped = 'earlier';
  const m = src.reads.length;
  await cachedSource(src, { e2s: old, cache: back, owners: [OWNER] }).chunk(soc);
  await new Promise((r) => setTimeout(r, 5));
  assert.equal(src.reads.length, m + 1);
  assert.deepEqual([...idb.stores.get('data').get(`s:${soc}`)], [0x0a, 0x11], 'kept as it was');
  // The hit traps a sound module: it is dropped, so a reload reads the node's copy.
  await cachedSource(src, { e2s: module(), cache: back, owners: [OWNER] }).chunk(soc);
  await new Promise((r) => setTimeout(r, 5));
  assert.equal(idb.stores.get('data').get(`s:${soc}`), undefined);
});

test('IndexedDB cache: touch moves an entry up the LRU, and leaves a gone one gone', async () => {
  const { indexedDbCache } = await import('../src/cache.mjs');
  let t = 0;
  const idb = fakeIdb();
  const c = await indexedDbCache(idb, { max: 100, now: () => t++ });
  await c.put('a', new Uint8Array(30));
  await c.put('b', new Uint8Array(30));
  await c.put('c', new Uint8Array(30));
  c.touch('b'); // moved up just now (put): not written again
  await new Promise((r) => setTimeout(r, 5));
  t += 11 * 60_000;
  c.touch('a');
  c.touch('gone');
  await new Promise((r) => setTimeout(r, 5));
  assert.equal(idb.stores.get('meta').has('gone'), false);
  assert.equal(idb.stores.get('meta').get('a').size, 30);
  await c.put('d', new Uint8Array(30)); // over 100: the least recently used goes, now b
  assert.ok(await c.get('a'));
  assert.equal(await c.get('b'), undefined);
});

test('a SOC is checked against the one owner its address names', async () => {
  const OTHER = '0x' + '0c'.repeat(20);
  const calls = [];
  const m = {
    ...e2s,
    // An owner's address for an identifier: the identifier's first byte, then the owner's.
    socAddress: (id, owner) => new Uint8Array(32).fill(parseInt(owner.slice(2, 4), 16)).fill(id[0], 0, 1),
    verifySoc: (raw, address, owner) => {
      calls.push(owner);
      if (raw[32] !== parseInt(owner.slice(2, 4), 16)) throw verifyError();
      return raw.slice(33);
    },
  };
  const src = source();
  const id = new Uint8Array(32).fill(7);
  const at = '07' + '0c'.repeat(31); // OTHER's address for `id`
  const raw = new Uint8Array(40);
  raw.set(id);
  raw[32] = 0x0c;
  src.held.set(at, raw);
  const s = cachedSource(src, { e2s: m, cache: memoryCache(), owners: [OWNER, OTHER] });
  await s.chunk(at);
  await settle();
  assert.deepEqual(calls, [OTHER], 'one recovery, for the owner the address names');
  await s.chunk(at);
  assert.equal(src.reads.length, 1, 'kept');
  // At an address no owner gives for it: not kept.
  const nobody = '08' + '0c'.repeat(31);
  src.held.set(nobody, raw);
  await s.chunk(nobody);
  await settle();
  await s.chunk(nobody);
  assert.equal(src.reads.length, 3);
});

test('IndexedDB cache: a later visit\'s hit moves the entry up; something that is no answer is dropped', async () => {
  const { indexedDbCache } = await import('../src/cache.mjs');
  let clock = 0;
  const idb = fakeIdb();
  const c = await indexedDbCache(idb, { max: 100, now: () => clock });
  await c.put('a', new Uint8Array(30));
  clock = 1;
  await c.put('b', new Uint8Array(30));
  clock += 11 * 60_000;
  assert.ok(await c.get('a')); // over ten minutes later: moved up
  await new Promise((r) => setTimeout(r, 5));
  assert.equal(idb.stores.get('meta').get('a').at, clock);
  clock += 1;
  await c.put('c', new Uint8Array(30));
  await c.put('d', new Uint8Array(30)); // over 100: b, now the oldest, goes
  assert.ok(await c.get('a'));
  assert.equal(await c.get('b'), undefined);

  idb.stores.get('data').set('x', 'not bytes');
  idb.stores.get('meta').set('x', { size: 9, at: 0 });
  assert.equal(await c.get('x'), undefined);
  assert.equal(idb.stores.get('data').has('x'), false);
  assert.equal(idb.stores.get('meta').has('x'), false);
});
