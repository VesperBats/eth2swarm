// What the worker read and verified, kept so it is not read again (docs/explorer-app-plan.md,
// *Caching in IndexedDB*): Freedom Browser gives a site a small read budget, and a block's
// body and receipts are most of it.
//
// The cache sits between the readers and the source (transport.mjs) and holds only what
// checked against the address it was read for: a SOC its owner signed (one of the release's
// owners), a file-tree chunk, a file whose Swarm reference is the one asked for. Every
// dataset record is written once under its identifier, and a content address names one
// content, so a kept answer is never stale. Misses are never kept: a record not there yet
// may be there on the next read. The readers check every answer again, from the cache too,
// so a cache that was tampered with (a shared origin) costs a read, never a wrong value.
//
// Reads of one address made together share one request.

import { hex32 } from './transport.mjs';

/** What IndexedDB keeps at most, in bytes (the plan's `files` LRU). */
export const CACHE_BYTES = 100 * 1024 * 1024;
/** What memory keeps at most: in front of IndexedDB, or alone on a shared origin. */
export const MEMORY_BYTES = 24 * 1024 * 1024;
/** A hit moves an entry up the LRU at most this often (a write per read would cost more than it saves). */
const TOUCH_MS = 10 * 60_000;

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

// Calls `each(cursor)` for every entry of a cursor request; resolves at its end.
function walk(r, each) {
  return new Promise((resolve, reject) => {
    r.onsuccess = () => {
      const cur = r.result;
      if (!cur) return resolve();
      if (each(cur) === false) return resolve();
      cur.continue();
    };
    r.onerror = () => reject(r.error);
  });
}

/**
 * A cache in IndexedDB (a database of its own, so the light client's store never waits on
 * it), at most `max` bytes, least recently used out first. Every failure is a miss: the
 * cache never fails a read.
 */
export async function indexedDbCache(idb = globalThis.indexedDB, { max = CACHE_BYTES, now = () => Date.now() } = {}) {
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
  // The size of what is kept, from the LRU's small records: this tab's count (other tabs
  // write too), which decides when to evict.
  let total = 0;
  await walk(db.transaction(META, 'readonly').objectStore(META).openCursor(), (cur) => {
    total += cur.value.size;
  });
  // One eviction pass: deletes the least recently used until the database holds at most
  // `keep(held)` bytes, `held` being this tab's count, or with `recount` what a walk of the
  // LRU finds (after a refusal for space: other tabs' writes are in it). Every request is
  // made from the previous one's callback, so the transaction stays active in any engine.
  // Passes run one after another, each from the count its start finds; a call made while
  // one waits to start joins it (the smallest `keep` wins), so no request is dropped and
  // none frees again what an earlier pass freed.
  let chain = Promise.resolve();
  let waiting = null;
  let warned = false;
  const pass = ({ keep, recount }) => {
    const tx = db.transaction([DATA, META], 'readwrite');
    const data = tx.objectStore(DATA);
    const meta = tx.objectStore(META);
    const start = total;
    let held = total;
    let left = total;
    const evictFrom = (counted) => {
      held = counted;
      const limit = keep(held);
      left = held;
      if (left <= limit) return;
      const c = meta.index('at').openCursor();
      c.onsuccess = () => {
        const cur = c.result;
        if (!cur || left <= limit) return;
        data.delete(cur.primaryKey);
        cur.delete();
        left -= cur.value.size;
        cur.continue();
      };
    };
    if (recount) {
      let n = 0;
      const c = meta.openCursor();
      c.onsuccess = () => {
        const cur = c.result;
        if (!cur) return evictFrom(n);
        n += cur.value.size;
        cur.continue();
      };
    } else {
      evictFrom(total);
    }
    // What this tab put meanwhile stays counted.
    return done(tx).then(() => {
      total = Math.max(0, left + (total - start));
    });
  };
  const evict = (keep, recount = false) => {
    if (waiting) {
      waiting.keeps.push(keep);
      waiting.recount ||= recount;
      return waiting.run;
    }
    const w = { keeps: [keep], recount };
    waiting = w;
    w.run = chain = chain
      .then(() => {
        waiting = null;
        return pass({ keep: (held) => Math.min(...w.keeps.map((k) => k(held))), recount: w.recount });
      })
      .catch((e) => {
        // Said once; the next put over the mark tries again.
        if (!warned) console.warn('explorer cache: eviction failed:', e);
        warned = true;
      });
    return w.run;
  };
  return {
    persistent: true,
    async get(key) {
      try {
        const tx = db.transaction([DATA, META], 'readonly');
        const [value, meta] = await Promise.all([request(tx.objectStore(DATA).get(key)), request(tx.objectStore(META).get(key))]);
        if (!(value instanceof Uint8Array)) return undefined;
        if (meta && now() - meta.at > TOUCH_MS) {
          const w = db.transaction(META, 'readwrite');
          w.objectStore(META).put({ size: meta.size, at: now() }, key);
          done(w).catch(() => {});
        }
        return value;
      } catch {
        return undefined;
      }
    },
    async put(key, value) {
      // One answer that would push out nearly everything else is not kept.
      if (value.length > max * 0.5) return;
      try {
        const tx = db.transaction([DATA, META], 'readwrite');
        const meta = tx.objectStore(META);
        // Written from the lookup's callback: the transaction stays active in any engine.
        let wrote = false;
        const had = meta.get(key);
        had.onsuccess = () => {
          if (had.result) return;
          tx.objectStore(DATA).put(value, key);
          meta.put({ size: value.length, at: now() }, key);
          wrote = true;
        };
        await done(tx);
        if (!wrote) return;
        total += value.length;
        if (total > max) await evict(() => max * 0.9);
      } catch (e) {
        // Refused for space (a quota below `max`, or other tabs' writes this tab did not
        // count): not kept, and a tenth of `max` (at most half of what is held) is freed for
        // the next ones. Any other
        // failure (a closed connection, an abort) only loses this entry.
        if (e?.name === 'QuotaExceededError') await evict((held) => Math.max(held - max / 10, held / 2), true);
      }
    },
  };
}

/** Memory in front of a slower cache: a hit there is kept in memory too. */
export function tiered(front, back) {
  return {
    persistent: back.persistent,
    async get(key) {
      const m = await front.get(key);
      if (m) return m;
      const v = await back.get(key);
      if (v) await front.put(key, v);
      return v;
    },
    async put(key, value) {
      await front.put(key, value);
      await back.put(key, value);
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
  const passes = (check) => {
    try {
      return check() !== false;
    } catch {
      return false;
    }
  };
  // Kept only once it checks; a put that fails costs the next visit a read, not this one.
  const keep = (key, value, check) => {
    if (passes(check)) cache.put(key, value).catch(() => {});
  };
  const fromCache = async (key) => {
    try {
      return await cache.get(key);
    } catch {
      return undefined;
    }
  };
  return {
    kind: src.kind,
    name: src.name,
    stats,
    chunk(address, kind) {
      const a = hex32(address);
      const cac = kind === 'cac';
      const key = `${cac ? 'c' : 's'}:${a}`;
      return once(key, async () => {
        const hit = await fromCache(key);
        if (hit) {
          stats.hits++;
          return hit;
        }
        stats.reads++;
        const raw = await src.chunk(address, kind);
        if (raw) {
          keep(key, raw, () => (cac ? e2s.checkedFileChunk(raw, a) : signers.some((o) => passes(() => e2s.verifySoc(raw, a, o)))));
        }
        return raw;
      });
    },
    bytes(reference, length) {
      const r = hex32(reference);
      const key = `f:${r}`;
      return once(`${key}:${length}`, async () => {
        const hit = await fromCache(key);
        if (hit && hit.length === length) {
          stats.hits++;
          return hit;
        }
        stats.reads++;
        const data = await src.bytes(reference, length);
        if (data) keep(key, data, () => data.length === length && hex32(e2s.fileReference(data)) === r);
        return data;
      });
    },
  };
}
