// The light client behind every page (docs/explorer-app-plan.md, *The light client*):
// synced from the anchor in the HTML on a first visit, from the stored state on a
// returning one, and brought forward at most once per epoch. Everything the pages show
// ends at the finalized block it holds.

import { sync, clock, Stale } from '../wasm/lc1.mjs';

/** The store key of a light client's state: per chain and lc1 owner, so a release with another owner never restores it. */
export const trustKey = (chainId, owner) => `trust:${chainId}:${owner}`;

/** lc1 has no owner in this release's config. */
export class NotPublished extends Error {
  constructor(message) {
    super(message);
    this.name = 'NotPublished';
  }
}

/** The light client was replaced (a checkpoint accepted) while this call waited. */
export class Replaced extends Error {
  constructor() {
    super('the light client was replaced');
    this.name = 'Replaced';
  }
}

export { Stale };

// A failed sync is not tried again for this long in the same epoch (a timeout or a miss
// may pass); a Stale anchor, which cannot change within the epoch, for the whole epoch.
export const RETRY_AFTER_S = 60;

// Numbers the syncs of every light client in this worker, so a sync's end is told apart
// from a newer one's start (`onSync`).
let syncIds = 0;

// The anchor a stored state descends from: a state synced from another one (an earlier
// release's) is not used, so a release that moves off a checkpoint does move off it.
const anchorId = (a) => `${a.period}:${a.root}`;

/**
 * `store`: `{get(key), put(key, value)}` (store.mjs); a memory store on a shared origin.
 * `anchor`: the shipped one, unless the user accepted another for this session; a state
 * synced from a session anchor is not stored.
 */
export class Trust {
  // `walked`: resume from, and store, the state after the period walk instead of the one
  // after the finality record (the Gnosis client: a postage record carries its own finality
  // update, and the walked store keeps the committees of the period before and this one, so
  // a record signed before the period boundary still verifies on a later sync).
  // `bound`: the weak-subjectivity bound handed to lc1's `sync` (default: the chain's).
  constructor(e2s, src, { chainId, owner, anchor, store, sessionAnchor = false, onSync = null, walked = false, bound = null, saveEvery = undefined }) {
    this.e2s = e2s;
    this.src = src;
    this.chainId = chainId;
    this.owner = owner;
    this.anchor = anchor;
    this.store = store;
    this.sessionAnchor = sessionAnchor;
    this.spec = e2s.chain(chainId);
    this.synced = null; // sync()'s answer: the readers take it (docs/wasm-readers.md)
    this.epoch = null; // the clock epoch it was synced in
    this.from = null; // where the light client started this page session: 'saved' or 'anchor'
    this.pending = null;
    this.failed = null; // {epoch, error, until}: a failed sync, not tried again in its epoch until `until`
    this.disposed = false;
    this.keepWalked = walked;
    this.bound = bound;
    this.saveEvery = saveEvery; // period updates between progress saves (default: lc1's)
    this.onSync = onSync; // told where each sync starts, `{id, from: 'held' | 'saved' | 'anchor', period}`, and `{id, end: true}` when it ends
  }

  /** Drops the light client; a sync still running drops its own result. */
  dispose() {
    this.disposed = true;
    if (this.synced) this.synced.client.drop();
    this.synced = null;
  }

  /** Replaces the I/O (the data node changed); the light client is kept, a failure forgotten. */
  setSource(src) {
    this.src = src;
    this.failed = null;
  }

  /**
   * The light client brought to the newest finality record, at most once per clock epoch
   * (`now`, unix seconds): `{state, from, behind, finality, epoch}` and `synced`, as
   * lc1.mjs's `sync` returns them. Concurrent callers share one sync. A sync that failed
   * is not tried again in its epoch for `RETRY_AFTER_S` (a `Stale` anchor: the whole
   * epoch), unless the data node changes. Meanwhile a light client that verified an
   * earlier epoch answers from that, with `refreshError` (`{name, message}`) saying why
   * it is not newer; one that never synced, or a node that refuses reads, throws it.
   */
  async refresh(now) {
    if (!this.owner) throw new NotPublished('lc1 is not published for this release yet: the config names no owner');
    const t = clock(this.spec, now);
    // A sync of an earlier epoch, or for an earlier node, still running is waited for,
    // then the loop decides afresh: its failure is that sync's, not this caller's.
    while (!(this.synced && this.epoch === t.epoch)) {
      if (this.disposed) throw new Replaced();
      const f = this.failed;
      if (f?.epoch === t.epoch && (f.error instanceof Stale || now < f.until)) {
        // A node that refuses reads (`Unavailable`) is thrown even so: the page then moves
        // to the next node, which an answer would keep it from doing.
        if (this.synced && f.error?.name !== 'Unavailable') {
          return { ...this.#answer(), refreshError: { name: f.error?.name ?? 'Error', message: String(f.error?.message ?? f.error) } };
        }
        throw f.error;
      }
      if (!this.pending) {
        const src = this.src;
        this.pending = this.#sync(now, t.epoch, src)
          .catch((error) => {
            // Kept only if the data node is still the one that failed.
            if (this.src === src && !this.disposed) this.failed = { epoch: t.epoch, error, until: now + RETRY_AFTER_S };
          })
          .finally(() => {
            this.pending = null;
          });
      }
      await this.pending;
    }
    return this.#answer();
  }

  // The source a sync reads through: it stops at its next read once this light client is
  // replaced or its node changed, so a superseded sync does not spend the new one's reads.
  #guarded(src) {
    const live = () => {
      if (this.disposed || this.src !== src) throw new Replaced();
    };
    return {
      ...src,
      chunk: async (...a) => (live(), src.chunk(...a)),
      bytes: async (...a) => (live(), src.bytes(...a)),
    };
  }

  // `src`: the node this sync was started for; it reads through no other.
  async #sync(now, epoch, src) {
    const key = trustKey(this.chainId, this.owner);
    // A stored state is the light client's own earlier work; on a session anchor the user
    // asked to start from that checkpoint, so nothing stored is used or written.
    const before = this.synced;
    let saved = before ? (this.keepWalked ? before.walked : before.client.save()) : null;
    if (!saved && !this.sessionAnchor) {
      try {
        const kept = await this.store.get(key);
        if (kept?.anchor === anchorId(this.anchor)) saved = kept.saved ?? null;
      } catch {
        // An unreadable store costs the head start: the sync starts from the anchor.
      }
    }
    if (this.disposed) return;
    // Where the sync starts, as lc1's `sync` picks it (a stored state past the bound starts
    // from the anchor): only a loading line, so a listener's failure is not the sync's.
    const id = ++syncIds;
    const tell = (x) => {
      try {
        this.onSync?.({ id, ...x });
      } catch {
        // only a loading line
      }
    };
    // A walked client's progress, stored as it goes (only where the walked state is what is
    // kept): a long walk that fails part way resumes there next time.
    const onWalked = this.keepWalked && !this.sessionAnchor
      ? (bytes) => void this.store.put(key, { anchor: anchorId(this.anchor), saved: bytes }).catch(() => {})
      : null;
    const onStart = (from, period) => tell({ from: from === 'saved' && before ? 'held' : from, period });
    let r;
    try {
      r = await sync(this.e2s, this.#guarded(src), { chainId: this.chainId, owner: this.owner, anchor: this.anchor, saved, now, onStart, onWalked, saveEvery: this.saveEvery, bound: this.bound ?? undefined });
    } finally {
      tell({ end: true });
    }
    if (this.disposed) {
      r.client.drop();
      return;
    }
    if (before && this.synced === before) before.client.drop();
    this.synced = r;
    this.epoch = epoch;
    // Carried on from this page session's own client: it started where that one did.
    this.from = before && r.from === 'saved' ? this.from : r.from;
    if (!this.sessionAnchor) {
      try {
        await this.store.put(key, { anchor: anchorId(this.anchor), saved: this.keepWalked ? r.walked : r.client.save(), period: r.state.period, finalizedSlot: r.state.finalizedSlot });
      } catch {
        // A full or evicted store loses the next visit's head start, not this answer.
      }
    }
  }

  #answer() {
    const { state, behind, finality } = this.synced;
    return { state, from: this.from, behind, finality: finality ? { epoch: finality.epoch } : null, epoch: this.epoch };
  }
}
