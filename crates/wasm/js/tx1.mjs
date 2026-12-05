// tx1 in the browser (docs/wasm-readers.md, *tx1*): which block holds a transaction, as the
// index claims it, then verified with blocks1. The module checks and decodes every record
// (`ethswarm_verify::tx1`); this file reads what the lookup needs and chooses the order.

import { VerifyError, bytes, hex } from './e2s.mjs';
import { StaleSummaries } from './blocks1.mjs';
import { FileTooLarge, Missing, newestUpdate, readLeaf, readSoc } from './swarm.mjs';

export { Missing };

const KIND = { origin: 0, head: 1, slice: 2, bucket: 3 };
const UNIT_BLOCKS = 64;

export class Tx1 {
  constructor(e2s, src, { chainId, owner }) {
    this.e2s = e2s;
    this.src = src;
    this.chainId = chainId;
    this.owner = owner;
    this._origin = null;
    this._head = null;
    // Slice descriptors by `level:index`: immutable, and the same for every head of the index.
    this._slices = new Map();
  }

  #json(inputs, f) {
    return this.e2s._json(this.e2s._call(inputs, f));
  }

  #soc(kind, { n = 0, level = 0, index = 0, bucket = 0 }, name) {
    const id = this.e2s._call([], () =>
      this.e2s.x.tx1_identifier(BigInt(this.chainId), kind, BigInt(n), level, index, bucket),
    );
    return readSoc(this.e2s, this.src, id, this.owner, `tx1 ${name}`);
  }

  /** The origin, read once: calls made together share the read; a failed one is read again. */
  #originRecord() {
    this._origin ??= (async () => {
      const payload = await this.#soc(KIND.origin, {}, 'origin');
      const o = this.#json([payload], (p, n) => this.e2s.x.tx1_origin(p, n));
      return { payload, head: { ...o, settled: null } };
    })().catch((e) => {
      this._origin = null;
      throw e;
    });
    return this._origin;
  }

  /** `{ firstUnit, firstBlock, n0 }`, read once. */
  async origin() {
    const { head } = await this.#originRecord();
    return { firstUnit: head.firstUnit, firstBlock: head.firstBlock, n0: head.units };
  }

  /** Head update `n` checked against the origin, or `null` when it is not there. */
  async #probe(n) {
    const origin = await this.#originRecord();
    if (n === 0) return origin;
    let payload;
    try {
      payload = await this.#soc(KIND.head, { n }, `head:${n}`);
    } catch (e) {
      if (e instanceof Missing) return null;
      throw e;
    }
    const head = this.#json([origin.payload, payload], (o, ol, p, pl) => this.e2s.x.tx1_head(o, ol, BigInt(n), p, pl));
    return { payload, head };
  }

  /**
   * The newest head at or below the aim for block `n` (docs/wasm-readers.md, *tx1*: the light
   * client's finalized block, or `trusted.number` for an ended dataset): update
   * `⌊(n + 1) / 64⌋ − N0`, searched back as `newest_update` does, never below the last head
   * this object found. `settled` says why it stopped below the aim (`null` at the aim), or,
   * for a block below the origin's last, that the origin reaches past it.
   */
  async head(n) {
    const origin = await this.#originRecord();
    const units = Math.floor((n + 1) / UNIT_BLOCKS);
    if (units < origin.head.units) {
      return { ...origin.head, settled: `the index's first head reaches block ${origin.head.lastBlock}, past block ${n}` };
    }
    const aim = units - origin.head.units;
    const last = this._head && this._head.head.n <= aim ? this._head : null;
    const floor = last ? last.head.n : 0;
    const found = await newestUpdate(aim, floor, (k) => (last && k === last.head.n ? last : this.#probe(k)));
    // Update 0 is the origin, which exists: the search ends there at the latest.
    const { value } = found;
    const settled = found.missed ? `head update ${aim} is not there yet` : null;
    if (!this._head || value.head.n >= this._head.head.n) this._head = value;
    return { ...value.head, settled };
  }

  /** Slice `[level, index]`'s descriptor for an index from `firstUnit`, with `t`'s bucket. */
  async #slice([level, index], firstUnit, t) {
    const key = `${level}:${index}`;
    let payload = this._slices.get(key);
    if (!payload) {
      payload = await this.#soc(KIND.slice, { level, index }, `slice:${level}:${index}`);
    }
    const s = this.#json([t, payload], (h, _, p, n) => this.e2s.x.tx1_slice(level, index, BigInt(firstUnit), h, p, n));
    this._slices.set(key, payload);
    return { ...s, payload };
  }

  /** The candidates of one slice for `t`: its bucket, and for a paged one its pages. */
  async #sliceCandidates(id, firstUnit, t) {
    const s = await this.#slice(id, firstUnit, t);
    const payload = await this.#soc(
      KIND.bucket,
      { level: s.level, index: s.index, bucket: s.bucket },
      `bucket:${s.level}:${s.index}:${s.bucket}`,
    );
    const hit = this.#json([s.payload, t, payload], (sp, sn, h, _, p, n) => this.e2s.x.tx1_candidates(sp, sn, h, p, n));
    if (hit.candidates) return hit.candidates;
    const name = `tx1 pages ${hit.pagesRef} of slice ${s.level}:${s.index}`;
    const root = bytes(hit.pagesRef, 32);
    // The file's size, proven by its root chunk, against the bucket's page count, as the
    // tool's `lookup::find` checks it: a mismatch is the publisher's bug, not "no candidate".
    const wire = await this.src.chunk(root, 'cac');
    if (!wire) throw new Missing(`the root chunk of ${name} is not there`);
    const span = this.e2s.checkedFileChunk(wire, root).span;
    if (span <= BigInt(hit.pages - 1) * 4096n || span > BigInt(hit.pages) * 4096n) {
      throw new VerifyError(`${name} is ${span} bytes, the bucket says ${hit.pages} pages`);
    }
    return searchPages(this.e2s, s.payload, t, hit.pages, (i) => readLeaf(this.e2s, this.src, root, i, name));
  }

  /**
   * Where the index says transaction `hash` is: `[{ block, position }]`, newest first, from
   * every slice `head` reads (in parallel). Index claims, not verified: `find()` verifies them.
   */
  async candidates(hash, head) {
    const t = bytes(hash, 32);
    const per = await Promise.all(head.slices.map((id) => this.#sliceCandidates(id, head.firstUnit, t)));
    return per.flat().sort((a, b) => b.block - a.block || b.position - a.position);
  }

  /**
   * Transaction `hash` verified with blocks1: `{ header, body, tx, position }` for the newest
   * candidate whose block's transaction at its position hashes to `hash`; else `{ unverified,
   * outside, unreadable }` when candidates were skipped (above `trusted.number`, below
   * blocks1's first block, or whose block could not be checked: `Missing`, `StaleSummaries`,
   * `VerifyError`, `FileTooLarge`, each with its `error`), or `null` (not in
   * this window; not a proof of absence). A transaction hash is in one block only, so any
   * candidate that verifies is the answer, whatever happened to the others; none of their
   * errors is lost when nothing verifies.
   */
  async find(hash, head, blocks1, trusted) {
    if (typeof trusted?.number !== 'number') throw new TypeError('find() needs a Trusted');
    const want = hex(bytes(hash, 32));
    const { firstBlock } = await blocks1.origin();
    const unverified = [];
    const outside = [];
    const unreadable = [];
    for (const c of await this.candidates(hash, head)) {
      if (c.block > trusted.number) {
        unverified.push(c);
        continue;
      }
      if (c.block < firstBlock) {
        outside.push(c);
        continue;
      }
      let header;
      let body;
      try {
        header = await blocks1.header(c.block, trusted);
        body = await blocks1.body(header);
      } catch (e) {
        // The readers' own errors about this block; anything else (`src`'s, a trap) ends the
        // lookup. (`OutOfWindow` cannot come: the window is checked above.)
        const kinds = [Missing, StaleSummaries, VerifyError, FileTooLarge];
        if (!kinds.some((k) => e instanceof k)) throw e;
        unreadable.push({ ...c, error: e });
        continue;
      }
      // The module verified the body against the header and hashed each transaction; a
      // candidate whose transaction is another one (a fingerprint collision, a wrong record)
      // is dropped.
      const tx = body.transactions[c.position];
      if (tx && tx.hash === want) return { header, body, tx, position: c.position };
    }
    return unverified.length || outside.length || unreadable.length ? { unverified, outside, unreadable } : null;
  }
}

/**
 * The candidates for `t` in a paged bucket of the slice whose descriptor is `slicePayload`,
 * from its `pages` pages, page `i` read (and checked against the pages file) by `page(i)`:
 * a binary search for the last page whose first fingerprint is below `t`'s (or page 0), then
 * that page and the following ones while their first fingerprint equals `t`'s. The module
 * compares and decodes each page.
 */
export async function searchPages(e2s, slicePayload, t, pages, page) {
  const read = async (i) => {
    const p = await page(i);
    return e2s._json(e2s._call([slicePayload, t, p], (sp, sn, h, _, q, n) => e2s.x.tx1_page(sp, sn, h, q, n)));
  };
  const seen = new Map();
  const at = async (i) => {
    if (!seen.has(i)) seen.set(i, await read(i));
    return seen.get(i);
  };
  // Invariant: every page below `lo` starts below `t`, every page from `hi` on does not.
  let lo = 0;
  let hi = pages;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((await at(mid)).first < 0) lo = mid + 1;
    else hi = mid;
  }
  const out = [];
  for (let i = Math.max(lo - 1, 0); i < pages; i++) {
    const p = await at(i);
    if (i >= lo && p.first !== 0) break;
    out.push(...p.candidates);
  }
  return out;
}
