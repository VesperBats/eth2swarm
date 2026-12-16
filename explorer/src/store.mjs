// What the app keeps in the browser (docs/explorer-app-plan.md, *Caching in IndexedDB*):
// only on an origin of its own. Under `/bzz/<ref>/` every other Swarm site of the node
// shares the origin and could rewrite it, so there the app keeps everything in memory
// (*Shared origins*). Only verified values are put here.

/** A store in memory: for a shared origin, and for tests. */
export function memoryStore() {
  const m = new Map();
  return {
    persistent: false,
    async get(key) {
      return m.get(key);
    },
    async put(key, value) {
      m.set(key, structuredClone(value));
    },
    async delete(key) {
      m.delete(key);
    },
  };
}

const DB = 'eth2swarm-explorer';
const KV = 'kv';

function request(r) {
  return new Promise((resolve, reject) => {
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
    // An open held up by another connection that does not close (an upgrade or a delete
    // pending elsewhere): memory then, and the connection, if it opens later, is closed.
    r.onblocked = () => {
      r.onsuccess = () => r.result.close();
      reject(new Error('IndexedDB is held by another tab'));
    };
  });
}

/** A key-value store in IndexedDB (`indexedDB` of the worker or the window). */
export async function indexedDbStore(idb = globalThis.indexedDB) {
  const open = idb.open(DB, 1);
  open.onupgradeneeded = () => open.result.createObjectStore(KV);
  const db = await request(open);
  // A later version of the app opening the database closes it here: this tab then loses
  // its store (get and put fail, which the light client takes as no head start), and
  // the newer tab's open is not blocked.
  db.onversionchange = () => db.close();
  const tx = (mode) => db.transaction(KV, mode).objectStore(KV);
  return {
    persistent: true,
    get: (key) => request(tx('readonly').get(key)),
    put: async (key, value) => {
      await request(tx('readwrite').put(value, key));
    },
    delete: async (key) => {
      await request(tx('readwrite').delete(key));
    },
  };
}

/**
 * The store for a page: IndexedDB on an origin of its own, memory on a shared one or
 * where IndexedDB is not available (a private window may refuse it).
 */
export async function openStore({ shared }) {
  if (shared || !globalThis.indexedDB) return memoryStore();
  try {
    return await indexedDbStore();
  } catch {
    return memoryStore();
  }
}
