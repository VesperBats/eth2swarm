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

export { Stale };

/**
 * `store`: `{get(key), put(key, value)}` (store.mjs); a memory store on a shared origin.
 * `anchor`: the shipped one, unless the user accepted another for this session; a state
 * synced from a session anchor is not stored.
 */
export class Trust {
  constructor(e2s, src, { chainId, owner, anchor, store, sessionAnchor = false }) {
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
    this.disposed = false;
  }

  /** Drops the light client; a sync still running drops its own result. */
  dispose() {
    this.disposed = true;
    if (this.synced) this.synced.client.drop();
    this.synced = null;
  }

  /** Replaces the I/O (the data node changed); the light client is kept. */
  setSource(src) {
    this.src = src;
  }

  /**
   * The light client brought to the newest finality record, at most once per clock epoch
   * (`now`, unix seconds): `{state, from, behind, finality, epoch}` and `synced`, as
   * lc1.mjs's `sync` returns them. Concurrent callers share one sync.
   */
  async refresh(now) {
    if (!this.owner) throw new NotPublished('lc1 is not published for this release yet: the config names no owner');
    const t = clock(this.spec, now);
    // A sync of an earlier epoch still running is waited for, then one for this epoch.
    while (!(this.synced && this.epoch === t.epoch)) {
      if (this.disposed) throw new Error('the light client was replaced');
      if (!this.pending) {
        this.pending = this.#sync(now, t.epoch).finally(() => {
          this.pending = null;
        });
      }
      await this.pending;
    }
    return this.#answer();
  }

  async #sync(now, epoch) {
    const key = trustKey(this.chainId, this.owner);
    // A stored state is the light client's own earlier work; on a session anchor the user
    // asked to start from that checkpoint, so nothing stored is used or written.
    const before = this.synced;
    let saved = before ? before.client.save() : null;
    if (!saved && !this.sessionAnchor) saved = (await this.store.get(key))?.saved ?? null;
    const r = await sync(this.e2s, this.src, { chainId: this.chainId, owner: this.owner, anchor: this.anchor, saved, now });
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
        await this.store.put(key, { saved: r.client.save(), period: r.state.period, finalizedSlot: r.state.finalizedSlot });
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
