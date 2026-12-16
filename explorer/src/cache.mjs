// What the worker read and verified, kept so it is not read again (docs/explorer-app-plan.md,
// *Caching in IndexedDB*): Freedom Browser gives a site a small read budget, and a block's
// body and receipts are most of it.
//
// The cache sits between the readers and the source (transport.mjs) and holds only what
// checked against the address it was read for: a SOC its owner signed (one of the release's
// owners), a file-tree chunk, a file whose Swarm reference is the one asked for. Every
// dataset record is written once under its identifier, and a content address names one
// content, so a kept answer is never stale. Misses are never kept: a record not there yet
// may be there on the next read. A hit is checked again before it is handed on (one that
// fails is dropped and read from the node), and the readers check every answer as well, so
// a cache that was tampered with costs a read, never a wrong value.
//
// Reads of one address made together share one request.

import { hex32 } from './transport.mjs';

/** What IndexedDB keeps at most, in bytes (the plan's `cache` LRU). */
export const CACHE_BYTES = 100 * 1024 * 1024;
/** What memory keeps at most: in front of IndexedDB, or alone on a shared origin. */
export const MEMORY_BYTES = 24 * 1024 * 1024;
/** A hit moves an entry up the LRU at most this often (a write per read would cost more than it saves). */
const TOUCH_MS = 10 * 60_000;
/** Every this many puts an eviction pass counts the database, other tabs' writes included. */
const RECOUNT_PUTS = 256;
/** A refusal for space makes room at most this often. */
const QUOTA_PASS_MS = 5_000;

/** A cache in memory, least recently used out first. `{get(key), put(key, bytes)}`. */
export function memoryCache(max = MEMORY_BYTES) {
  const m = new Map();
  let total = 0;
  return {
    persistent: false,
    async get(key) {
      const v = m.get(key);
      if (v) {
        m.delete(key);
        m.set(key, v);
      }
      return v;
    },
    async delete(key) {
      const v = m.get(key);
      if (v) {
        m.delete(key);
        total -= v.length;
      }
    },
    async put(key, value) {
      if (m.has(key) || value.length > max) return;
      m.set(key, value);
      total += value.length;
      while (total > max) {
        const [k, v] = m.entries().next().value;
        m.delete(k);
        total -= v.length;
      }
    },
  };
}

const DB = 'eth2swarm-explorer-cache';
const DATA = 'data';
const META = 'meta'; // key -> {size, at}, indexed by `at`: the LRU, read without the data

function request(r) {
  return new Promise((resolve, reject) => {
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}

function done(tx) {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    // A request's error reaches the transaction before its abort sets `tx.error`.
    tx.onerror = (e) => reject(e?.target?.error ?? tx.error ?? new Error('failed'));
    tx.onabort = (e) => reject(tx.error ?? e?.target?.error ?? new Error('aborted'));
  });
}

/**
 * A cache in IndexedDB (a database of its own, so the light client's store never waits on
 * it), at most `max` bytes, least recently used out first. Every failure is a miss: the
 * cache never fails a read.
 */
export async function indexedDbCache(idb = globalThis.indexedDB, { max = CACHE_BYTES, now = () => Date.now(), recountPuts = RECOUNT_PUTS } = {}) {
  const open = idb.open(DB, 1);
  open.onupgradeneeded = () => {
    open.result.createObjectStore(DATA);
    open.result.createObjectStore(META).createIndex('at', 'at');
  };
  const db = await new Promise((resolve, reject) => {
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error);
    // An open held up by another connection that does not close (a delete pending
    // elsewhere): memory then, as store.mjs does, and a connection that opens later is closed.
    open.onblocked = () => {
      open.onsuccess = () => open.result.close();
      reject(new Error('the cache database is held by another tab'));
    };
  });
  db.onversionchange = () => db.close();
  // The size of what is kept: counted from the LRU's small records at open and by every
  // eviction pass, and grown by this tab's puts in between. Other tabs write too, so it
  // only decides when a pass runs: once this count passes `max`, and every `recountPuts`
  // puts, so other tabs' writes are found as well.
  // Every count is one `getAll` of the small records rather than a cursor stepped record
  // by record: one request and one round trip to the worker (this runs there, not on the
  // page's thread), where a cursor holds the transaction, and the writes queued behind it,
  // for a callback per record. Not measured on a full cache: nothing has run in a browser
  // yet (docs/explorer-app.md). The count at open runs alongside the first reads.
  let total = 0;
  const sum = (records) => records.reduce((n, r) => n + (Number(r?.size) || 0), 0);
  request(db.transaction(META, 'readonly').objectStore(META).getAll())
    .then((all) => {
      total += sum(all);
    })
    .catch((e) => console.warn('explorer cache: the count at open failed (the next recount counts again):', e));
  let puts = 0;
  // One eviction pass: a read-only count of the LRU's small records says what the
  // database holds; if that is over `keep(held)`, one read-write transaction counts again
  // and deletes the least recently used down to it. Read-write transactions on a store run
  // one at a time, across tabs too, so two tabs never free the same room twice. Every
  // request of that transaction is made from the previous one's callback, so it stays
  // active in any engine. Passes run one after another; a call made while one waits to
  // start joins it (the smallest `keep` wins), so no request is dropped.
  let chain = Promise.resolve();
  let waiting = null;
  let warnedAt = -Infinity;
  const pass = async (keep) => {
    const start = total;
    let held = sum(await request(db.transaction(META, 'readonly').objectStore(META).getAll()));
    let freed = 0;
    if (held > keep(held)) {
      const tx = db.transaction([DATA, META], 'readwrite');
      const data = tx.objectStore(DATA);
      const meta = tx.objectStore(META);
      // The records and their keys, least recently used first: two requests, then the
      // deletes, all from callbacks.
      const at = meta.index('at');
      const records = at.getAll();
      records.onsuccess = () => {
        const keys = at.getAllKeys();
        keys.onsuccess = () => {
          held = sum(records.result);
          const limit = keep(held);
          for (let i = 0; i < keys.result.length && held - freed > limit; i++) {
            data.delete(keys.result[i]);
            meta.delete(keys.result[i]);
            freed += Number(records.result[i]?.size) || 0;
          }
        };
      };
      await done(tx);
    }
    // This tab's puts that ended meanwhile are added on top: at worst counted twice, which
    // only brings the next pass, and that one counts again.
    total = held - freed + Math.max(0, total - start);
  };
  const evict = (keep) => {
    if (waiting) {
      waiting.keeps.push(keep);
      return waiting.run;
    }
    const w = { keeps: [keep] };
    waiting = w;
    w.run = chain = chain
      .then(() => {
        waiting = null;
        return pass((held) => Math.min(...w.keeps.map((k) => k(held))));
      })
      .catch((e) => {
        // At most once a minute (a closed connection fails every pass): the next put over
        // the mark tries again.
        if (now() - warnedAt > 60_000) {
          console.warn('explorer cache: eviction failed:', e);
          warnedAt = now();
        }
      });
    return w.run;
  };
  // Deletes an entry and takes its size off the count.
  async function remove(key) {
    try {
      const tx = db.transaction([DATA, META], 'readwrite');
      const meta = tx.objectStore(META);
      let size = 0;
      const r = meta.get(key);
      r.onsuccess = () => {
        size = r.result?.size ?? 0;
      };
      tx.objectStore(DATA).delete(key);
      meta.delete(key);
      await done(tx);
      total = Math.max(0, total - size);
    } catch {
      // gone with the database
    }
  }
  let quotaAt = -Infinity;
  // Down to 90% of `max` once over it; nothing while under it.
  const overMax = (held) => (held > max ? max * 0.9 : held);
  return {
    persistent: true,
    async get(key) {
      try {
        const tx = db.transaction([DATA, META], 'readonly');
        const [value, meta] = await Promise.all([request(tx.objectStore(DATA).get(key)), request(tx.objectStore(META).get(key))]);
        if (value === undefined) return undefined;
        // Something that is no answer (damaged, or written by something else on the
        // origin): dropped, so the node's answer is kept in its place on this read.
        if (!(value instanceof Uint8Array)) {
          await remove(key);
          return undefined;
        }
        if (meta && now() - meta.at > TOUCH_MS) {
          // Only an entry still there (an eviction may have run since) is moved up.
          const w = db.transaction(META, 'readwrite');
          const m = w.objectStore(META);
          const r = m.get(key);
          r.onsuccess = () => {
            if (r.result) m.put({ size: r.result.size, at: now() }, key);
          };
          done(w).catch(() => {});
        }
        return value;
      } catch {
        return undefined;
      }
    },
    /** Moves an entry still there up the LRU (a hit served from memory in front). */
    touch(key) {
      // Read-only first: an entry moved up less than `TOUCH_MS` ago is not written again.
      // From a promise, so a closed connection's throw is a miss here too.
      Promise.resolve()
        .then(() => request(db.transaction(META, 'readonly').objectStore(META).get(key)))
        .then((meta) => {
          if (!meta || now() - meta.at <= TOUCH_MS) return;
          const w = db.transaction(META, 'readwrite');
          const m = w.objectStore(META);
          const r = m.get(key);
          r.onsuccess = () => {
            if (r.result) m.put({ size: r.result.size, at: now() }, key);
          };
          return done(w);
        })
        .catch(() => {
          // gone with the database
        });
    },
    delete: (key) => remove(key),
    async put(key, value) {
      // One answer that would push out nearly everything else is not kept.
      if (value.length > max * 0.5) return;
      try {
        const tx = db.transaction([DATA, META], 'readwrite');
        const meta = tx.objectStore(META);
        // Written from the lookup's callback: the transaction stays active in any engine.
        let wrote = false;
        const had = tx.objectStore(DATA).getKey(key);
        had.onsuccess = () => {
          if (had.result !== undefined) return;
          tx.objectStore(DATA).put(value, key);
          meta.put({ size: value.length, at: now() }, key);
          wrote = true;
        };
        await done(tx);
        if (!wrote) return;
        total += value.length;
        puts++;
        if (total > max || puts % recountPuts === 0) await evict(overMax);
      } catch (e) {
        // Refused for space (a quota below `max`, or other tabs' writes): not kept, and room
        // for twice this entry (a hundredth of `max` at least) is made for the next ones, at
        // most every few seconds, so the oldest answers make way for new ones under any
        // quota, and a quota used up by something else on the origin, which freeing cannot
        // cure, wears the cache down over minutes, not at once. Any other failure (a closed
        // connection, an abort) only loses this entry.
        if (e?.name === 'QuotaExceededError' && now() - quotaAt > QUOTA_PASS_MS) {
          quotaAt = now();
          await evict((held) => held - Math.max(2 * value.length, max / 100));
        }
      }
    },
  };
}

/**
 * Memory in front of a slower cache: a hit there is kept in memory too, and a hit in memory
 * moves the entry up the slower cache's LRU, at most every `TOUCH_MS` per key, so what a
 * session reads again and again is not what the slower cache lets go first.
 */
export function tiered(front, back, { now = () => Date.now() } = {}) {
  const touched = new Map(); // key -> when the back last moved it up, most recent last
  const seen = (key) => {
    touched.delete(key);
    touched.set(key, now());
    if (touched.size > 4096) touched.delete(touched.keys().next().value);
  };
  return {
    persistent: back.persistent,
    async get(key) {
      const m = await front.get(key);
      if (m) {
        const at = touched.get(key);
        if (back.touch && (at === undefined || now() - at > TOUCH_MS)) {
          back.touch(key);
          seen(key);
        }
        return m;
      }
      const v = await back.get(key);
      if (v) {
        await front.put(key, v);
        seen(key); // the back's own get moved it up
      }
      return v;
    },
    async put(key, value) {
      await front.put(key, value);
      await back.put(key, value);
      seen(key);
    },
    async delete(key) {
      await front.delete(key);
      await back.delete(key);
    },
  };
}

/**
 * The cache for the worker: IndexedDB with memory in front on an origin of its own, memory
 * alone on a shared one or where IndexedDB is not available.
 */
export async function openCache({ shared }) {
  if (shared || !globalThis.indexedDB) return memoryCache();
  try {
    return tiered(memoryCache(), await indexedDbCache());
  } catch {
    return memoryCache();
  }
}

/**
 * `src` (transport.mjs) with `cache` in front: `e2s` checks what is kept, `owners` are the
 * release's dataset owners, whose SOCs alone are kept. Counts what it saved in `stats`.
 */
export function cachedSource(src, { e2s, cache, owners }) {
  const signers = [...new Set(owners.filter(Boolean).map((o) => o.toLowerCase()))];
  const inFlight = new Map();
  const stats = { hits: 0, shared: 0, reads: 0 };
  const once = (key, read) => {
    const p = inFlight.get(key);
    if (p) {
      stats.shared++;
      return p;
    }
    const q = read().finally(() => {
      if (inFlight.get(key) === q) inFlight.delete(key);
    });
    inFlight.set(key, q);
    return q;
  };
  // 'ok', 'bad' or 'unknown', for a hit and an answer alike. 'bad': the check failed
  // (`VerifyError`), or anything else went wrong in a module that was sound before it, a
  // trap included: an entry was kept only once it checked, so one that now traps the
  // module has changed since, and is dropped so that a reload recovers (a trap for want
  // of memory costs a valid entry one more read). 'unknown': a module that had trapped
  // earlier, on something else, fails every call, and a JS `RangeError` (memory, the
  // stack): a miss, the entry stays.
  const judge = (check) => {
    const before = e2s.trapped;
    try {
      return check() !== false ? 'ok' : 'bad';
    } catch (e) {
      return before || e instanceof RangeError ? 'unknown' : 'bad';
    }
  };
  // Kept only once it checks; a put that fails costs the next visit a read, not this one.
  const keep = (key, value, check) => {
    if (judge(check) === 'ok') cache.put(key, value).catch(() => {});
  };
  // A hit is checked as an answer is before it is kept: one that fails (an entry damaged,
  // or written by something else on the origin) is dropped and read from the node, so a
  // bad entry costs one read, never a page that cannot load.
  const fromCache = async (key, check) => {
    let hit;
    try {
      hit = await cache.get(key);
    } catch {
      return undefined;
    }
    if (!hit) return undefined;
    const v = judge(() => check(hit));
    // A module that could not run the check is a miss, and the entry stays (`judge`).
    if (v === 'unknown') return undefined;
    if (v === 'bad') {
      try {
        await cache.delete?.(key);
      } catch {
        // a put of the node's answer then finds it there, and the next read tries again
      }
      return undefined;
    }
    return hit;
  };
  // Signed by one of the owners. The owner whose address for the SOC's identifier is `a`
  // is tried (one signature recovery); the module failing (other than a failed check) is
  // thrown only if none verified it.
  const socCheck = (a) => (raw) => {
    let failure = null;
    const id = raw.length >= 32 ? raw.subarray(0, 32) : null;
    const mine = id ? signers.filter((o) => {
      try {
        return hex32(e2s.socAddress(id, o)) === a;
      } catch {
        return true;
      }
    }) : signers;
    for (const o of mine) {
      try {
        e2s.verifySoc(raw, a, o);
        return true;
      } catch (e) {
        if (e?.name !== 'VerifyError') failure ??= e;
      }
    }
    if (failure) throw failure;
    return false;
  };
  return {
    kind: src.kind,
    name: src.name,
    stats,
    // The node itself, for a read that asks what the node has (chain.mjs, `#hasBase`): the
    // cache answers for any node it was filled from.
    uncached: src,
    chunk(address, kind) {
      const a = hex32(address);
      const cac = kind === 'cac';
      const key = `${cac ? 'c' : 's'}:${a}`;
      const check = cac ? (raw) => e2s.checkedFileChunk(raw, a) : socCheck(a);
      return once(key, async () => {
        const hit = await fromCache(key, check);
        if (hit) {
          stats.hits++;
          return hit;
        }
        stats.reads++;
        const raw = await src.chunk(address, kind);
        if (raw) keep(key, raw, () => check(raw));
        return raw;
      });
    },
    bytes(reference, length) {
      const r = hex32(reference);
      const key = `f:${r}`;
      const check = (data) => hex32(e2s.fileReference(data)) === r;
      return once(`${key}:${length}`, async () => {
        const hit = await fromCache(key, check);
        if (hit && hit.length === length) {
          stats.hits++;
          return hit;
        }
        stats.reads++;
        const data = await src.bytes(reference, length);
        if (data) keep(key, data, () => data.length === length && check(data));
        return data;
      });
    },
  };
}
