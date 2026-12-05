// addr1 in the browser (docs/wasm-readers.md, *addr1*): where an address appears, as the
// index claims it, newest first, page by page. The module checks and decodes every record
// (`ethswarm_verify::addr::read`); this file reads what a page of entries needs and chooses
// the order. Verifying an entry against its block is `verify()`, part 4b.

import { VerifyError, bytes, hex } from './e2s.mjs';
import { SlicedIndex, searchSorted } from './sliced.mjs';
import { Missing, readLeaf } from './swarm.mjs';

export { Missing };

/** The role bits, as `src/addr/detect.rs` has them. */
export const ROLES = Object.freeze({
  FROM: 0x01,
  TO: 0x02,
  EMITTER: 0x04,
  TOPIC: 0x08,
  WORD: 0x10,
  TRACE: 0x20,
  BLOCK: 0x40,
  AUTH: 0x80,
});

const UNIT_BLOCKS = 64;
/** Address records kept, per slice and address, for the next page of the same lookup. */
const RECORDS_KEPT = 256;

/** `a` is older than `b` (`{ block, slot }`). */
const older = (a, b) => a.block < b.block || (a.block === b.block && a.slot < b.slot);
const newestFirst = (a, b) => b.block - a.block || b.slot - a.slot;

export class Addr1 extends SlicedIndex {
  constructor(e2s, src, { chainId, owner }) {
    super(e2s, src, { chainId, owner }, 'addr1');
    this._records = new Map();
  }

  /** The verified descriptor of slice `id` and the address's records in it (cached). */
  async #slice(id, firstUnit, a) {
    const key = `${id[0]}:${id[1]}:${firstUnit}:${hex(a)}`;
    let got = this._records.get(key);
    if (!got) {
      got = this.#read(id, firstUnit, a);
      if (this._records.size >= RECORDS_KEPT) this._records.clear();
      this._records.set(key, got);
      got.catch(() => {
        if (this._records.get(key) === got) this._records.delete(key);
      });
    }
    return got;
  }

  async #read(id, firstUnit, a) {
    const s = await this._slice(id, firstUnit, a);
    const payload = await this._bucket(s);
    const hit = this._json([s.payload, a, payload], (sp, sn, x, _, p, n) => this.e2s.x.addr1_records(sp, sn, x, p, n));
    if (hit.records) return { s, records: hit.records };
    const name = `addr1 pages of slice ${s.level}:${s.index}`;
    const { root } = await this._pagesFile(hit.pagesRef, hit.pages, name);
    const records = await searchSorted(hit.pages, async (i) => {
      const page = await readLeaf(this.e2s, this.src, root, i, name);
      const { first, records: found } = this._json([s.payload, a, page], (sp, sn, x, _, p, n) =>
        this.e2s.x.addr1_page(sp, sn, x, p, n),
      );
      return { first, found };
    });
    return { s, records };
  }

  /** Page `i` of a spill file of slice `s`, `pages` long: its entries, ascending. */
  async #spillPage(s, root, pages, i) {
    const page = await readLeaf(this.e2s, this.src, root, i, `addr1 spill file of slice ${s.level}:${s.index}`);
    const last = i === pages - 1 ? 1 : 0;
    return this._json([s.payload, page], (sp, sn, p, n) => this.e2s.x.addr1_spill_page(sp, sn, last, p, n));
  }

  /**
   * A spilled record's entries older than `before` (or all), newest first, page by page from
   * the newest page that holds one: the last page, or the one a binary search over the pages'
   * first entries finds. The module checks each page alone. Of the checks across pages that
   * reading them all makes (`SpillPageCheck`), these are made on the pages read: no more
   * pages than entries, the entries ascending from one page read to the next, never more
   * entries than the record's count, and that count once every page is read. Not made: that
   * each full page was filled greedily (a canonical encoding, which changes no entry).
   */
  async *#spilled(s, spill, before) {
    const what = `addr1 spill file of slice ${s.level}:${s.index}`;
    const { root, pages } = await this._pagesFile(spill.ref, null, what);
    if (pages > spill.count) {
      throw new VerifyError(`${what} (${spill.ref}) has ${pages} pages for ${spill.count} entries`);
    }
    // Every page read, by index: the search's are not read again by the walk.
    const read = new Map();
    const page = async (i) => {
      if (!read.has(i)) {
        const entries = await this.#spillPage(s, root, pages, i);
        const below = [...read.keys()].filter((k) => k < i);
        const above = [...read.keys()].filter((k) => k > i);
        const lo = below.length ? read.get(Math.max(...below)) : null;
        const hi = above.length ? read.get(Math.min(...above)) : null;
        if ((lo && !older(lo.at(-1), entries[0])) || (hi && !older(entries.at(-1), hi[0]))) {
          throw new VerifyError(`${what} (${spill.ref}): its entries do not ascend across pages`);
        }
        read.set(i, entries);
        const count = [...read.values()].reduce((n, e) => n + e.length, 0);
        if (count > spill.count || (read.size === pages && count !== spill.count)) {
          const held = read.size === pages ? 'holds' : 'holds at least';
          throw new VerifyError(`${what} (${spill.ref}) ${held} ${count} entries, its record says ${spill.count}`);
        }
      }
      return read.get(i);
    };
    let start = pages - 1;
    if (before) {
      // The last page whose first entry is older than `before`; none: nothing older.
      let lo = 0;
      let hi = pages;
      while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (older((await page(mid))[0], before)) lo = mid + 1;
        else hi = mid;
      }
      start = lo - 1;
    }
    for (let i = start; i >= 0; i--) {
      const entries = await page(i);
      for (let k = entries.length - 1; k >= 0; k--) {
        if (!before || older(entries[k], before)) yield entries[k];
      }
    }
  }

  /** One slice's entries for the address older than `before`, newest first. */
  async *#inSlice(got, before) {
    const { s, records } = got;
    // One record, but for a fingerprint collision: then their entries are merged.
    const streams = records.map((r) =>
      r.entries
        ? (async function* () {
            for (const e of [...r.entries].sort(newestFirst)) if (!before || older(e, before)) yield e;
          })()
        : this.#spilled(s, r.spill, before),
    );
    yield* merge(streams);
  }

  /**
   * The address's appearances as of `head`, newest first, as index claims (docs/wasm-readers.md,
   * *addr1*): `{ entries: [{ block, slot, roles }], firstBlock, roles, more }`. `before` (`{
   * block, slot }`, exclusive) pages back from an entry already shown; `limit` entries at most
   * (25). `more`: the page is full and older slices or entries remain (an older slice may
   * hold none). `firstBlock`: where the index starts. `roles`: the bits the index detects in
   * every slice read. Slices are read newest first; their descriptors and buckets all at once.
   */
  async entries(address, head, { before = null, limit = 25 } = {}) {
    const a = bytes(address, 20);
    if (!Array.isArray(head?.slices)) throw new TypeError('a head that Addr1.head() did not return');
    if (!Number.isInteger(limit) || limit < 1) throw new TypeError(`limit ${limit}: at least 1`);
    // The slices that can hold an entry older than `before`.
    const ids = head.slices.filter((id) => !before || sliceFirstBlock(id, head.firstUnit) <= before.block);
    const reads = ids.map((id) => this.#slice(id, head.firstUnit, a));
    // A failed read the loop does not reach is not this page's: keep it from going unhandled.
    reads.forEach((r) => r.catch(() => {}));
    const entries = [];
    // No slice read (`before` below the index's first block): no claim, `null`.
    let roles = ids.length ? 0xff : null;
    for (let i = 0; i < ids.length; i++) {
      const got = await reads[i];
      roles &= got.s.roles;
      const stream = this.#inSlice(got, before);
      for await (const e of stream) {
        if (entries.length === limit) {
          await stream.return();
          return { entries, firstBlock: head.firstBlock, roles, more: true };
        }
        entries.push(e);
      }
      if (entries.length === limit && i + 1 < ids.length) {
        return { entries, firstBlock: head.firstBlock, roles, more: true };
      }
    }
    return { entries, firstBlock: head.firstBlock, roles, more: false };
  }
}

/**
 * The first block slice `[level, index]` holds in an index from unit `firstUnit` (no 32-bit
 * shifts: `index · 2^level` can pass 2^31).
 */
function sliceFirstBlock([level, index], firstUnit) {
  return Math.max(index * 2 ** level * UNIT_BLOCKS, firstUnit * UNIT_BLOCKS);
}

/** Async streams of entries, each newest first, merged newest first. */
async function* merge(streams) {
  if (streams.length === 1) {
    yield* streams[0];
    return;
  }
  const heads = await Promise.all(streams.map((s) => s.next()));
  for (;;) {
    let best = -1;
    heads.forEach((h, i) => {
      if (!h.done && (best < 0 || newestFirst(h.value, heads[best].value) < 0)) best = i;
    });
    if (best < 0) return;
    yield heads[best].value;
    heads[best] = await streams[best].next();
  }
}
