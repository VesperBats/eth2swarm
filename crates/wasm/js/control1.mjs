// control1 in the browser (docs/wasm-readers.md, *control1*): which contracts an address
// controls (so far: the Safes it is an owner of), as the index claims it, and each claim proved
// with state1. The module checks and decodes every record (`ethswarm_verify::control1`); this
// file reads what a lookup needs and chooses the order.

import { VerifyError, bytes, hex } from './e2s.mjs';
import { SlicedIndex, searchSorted } from './sliced.mjs';
import { Missing, readLeaf } from './swarm.mjs';
import { NoStorage } from './state1.mjs';

export { Missing };

/** The kinds of control this file can check, as `ethswarm_verify::control1` has them. */
export const KINDS = Object.freeze({ SAFE_OWNER: 1 });

const BASE_LEVEL = 255;
const KIND = { origin: 0, head: 1, slice: 2, bucket: 3 };
/** Entries in a full page of a spill file (`PAGE_ENTRIES`). */
const PAGE_ENTRIES = 194;

/** `head(n)` is `SlicedIndex`'s; its `firstUnit` is the base's, its `slices` end with the base. */
export class Control1 extends SlicedIndex {
  constructor(e2s, src, { chainId, owner }) {
    super(e2s, src, { chainId, owner }, 'control1');
  }

  _identifier(kind, { n = 0, firstUnit = 0, level = 0, index = 0, bucket = 0 }) {
    return [BigInt(this.chainId), KIND[kind], BigInt(n), firstUnit, level, index, bucket];
  }

  /** The records of part `id` with the fingerprint of `a`, and the part's descriptor. */
  async #records(id, head, a) {
    const s = await this._slice(id, head.firstUnit, a);
    // A kind missing from a part would be missing from the answer unseen.
    if (JSON.stringify(s.kinds) !== JSON.stringify(head.kinds)) {
      throw new VerifyError(`control1 part ${id.join(':')} covers other kinds than its head`);
    }
    const payload = await this._bucket(s);
    const hit = this._json([s.payload, a, payload], (sp, sn, x, _, p, n) => this.e2s.x.control1_records(sp, sn, x, p, n));
    if (hit.records) return { s, records: hit.records };
    const name = `control1 pages of part ${id.join(':')}`;
    const { root } = await this._pagesFile(hit.pagesRef, hit.pages, name);
    const records = await searchSorted(hit.pages, async (i) => {
      const page = await readLeaf(this.e2s, this.src, root, i, name);
      const { first, records: found } = this._json([a, page], (x, _, p, n) => this.e2s.x.control1_page(x, p, n));
      return { first, found };
    });
    return { s, records };
  }

  /** Entries `from` up to `to` of record `r`, reading only the spill pages that hold them. */
  async #entries(r, from, to) {
    if (r.entries) return r.entries.slice(from, to);
    const name = 'a control1 spill file';
    const { root } = await this._pagesFile(r.spill.ref, r.spill.pages, name);
    const first = Math.floor(from / PAGE_ENTRIES);
    const out = [];
    for (let i = first; i * PAGE_ENTRIES < Math.min(to, r.count); i++) {
      const page = await readLeaf(this.e2s, this.src, root, i, name);
      out.push(...this._json([page], (p, n) => this.e2s.x.control1_spill_page(BigInt(i), BigInt(r.count), p, n)));
    }
    return out.slice(from - first * PAGE_ENTRIES, to - first * PAGE_ENTRIES);
  }

  /**
   * What the index says `controller` controls as of `head`: `{ block, blockHash, kinds,
   * unresolved, entries, next }`. `entries` is `[{ contract, kind }]`, each once, those of
   * kinds this module knows. **Claims, and not all there may be**: `check()` proves or refutes
   * one; an entry the publisher left out, a contract of a kind not in `kinds`, and the
   * `unresolved` contracts the base says it leaves out do not show. No entry is so never "it
   * controls nothing". At most `limit` stored entries are read, from the `from`-th on; `next`
   * is the `from` that goes on with the same head, or `null` at the end (an entry can come
   * again in a later part of the answer).
   */
  async candidates(controller, head, { from = 0, limit = 1000 } = {}) {
    if (!Number.isInteger(from) || from < 0 || !Number.isInteger(limit) || limit < 1) {
      throw new TypeError('candidates(): from is a count, limit at least 1');
    }
    const a = bytes(controller, 20);
    const parts = await Promise.all(head.slices.map((id) => this.#records(id, head, a)));
    const known = new Set(head.kinds.filter((k) => k.known).map((k) => k.kind));
    const entries = new Map();
    const end = from + limit;
    let at = 0;
    for (const r of parts.flatMap((p) => p.records)) {
      if (at < end && at + r.count > from) {
        for (const e of await this.#entries(r, Math.max(from - at, 0), end - at)) {
          if (known.has(e.kind)) entries.set(`${e.contract}:${e.kind}`, e);
        }
      }
      at += r.count;
    }
    return {
      block: head.lastBlock,
      blockHash: head.lastBlockHash,
      kinds: head.kinds,
      unresolved: parts.find((p) => p.s.level === BASE_LEVEL).s.unresolved,
      entries: [...entries.values()],
      next: at > end ? end : null,
    };
  }

  /**
   * One entry of `controller` proved with state1 at the block of `header`, a header the caller
   * verified: `state1.storage()` at the base's block, `storageAt()` at any other. One of
   *
   * - `{ result: 'owner', block, blockHash, threshold, owners, singleton, version, l2,
   *   codeHash }`: it is on the owner list of a Safe on a listed singleton (`threshold` and
   *   `owners`, how many there are, `bigint`). The storage says so; `codeHash` is the
   *   contract's, for a caller that also wants to know the code which reads that storage;
   * - `{ result: 'notOwner', reason, block, blockHash }`: proved not to be. `reason`
   *   `'notOnList'` (with `singleton`, `version`, `l2`), `'notListed'` (no Safe on a listed
   *   singleton) or `'noAccount'`;
   * - `{ result: 'unproven', error }`: a record is missing or wrong, or the version has no
   *   storage. This says nothing about the owner; read again, or from another source.
   */
  async check(controller, { contract, kind }, state1, header) {
    if (kind !== KINDS.SAFE_OWNER) throw new TypeError(`check(): kind ${kind} is not one this file checks`);
    const a = bytes(controller, 20);
    const raw = this.e2s._call([a], (p) => this.e2s.x.control1_safe_slots(p));
    const slots = [0, 1, 2, 3].map((i) => hex(raw.slice(32 * i, 32 * i + 32)));
    let read;
    try {
      const { block } = await state1.base();
      read = header?.number === block
        ? await state1.storage(contract, slots, header)
        : await state1.storageAt(contract, slots, header);
    } catch (error) {
      if ([Missing, VerifyError, NoStorage].some((k) => error instanceof k)) return { result: 'unproven', error };
      throw error;
    }
    const { block, blockHash, account, outside } = read;
    if (outside) {
      return { result: 'unproven', error: new Missing(`the state1 part read does not hold ${contract}`) };
    }
    if (!account) return { result: 'notOwner', reason: 'noAccount', block, blockHash };
    const values = new Uint8Array(128);
    slots.forEach((s, i) => {
      values.set(bytes(`0x${read.slots.get(s).toString(16).padStart(64, '0')}`, 32), 32 * i);
    });
    const c = this._json([a, values], (p, _, v) => this.e2s.x.control1_safe_check(p, v));
    if (c.result !== 'owner') return { ...c, block, blockHash };
    return {
      ...c,
      threshold: BigInt(c.threshold),
      owners: BigInt(c.owners),
      block,
      blockHash,
      codeHash: account.codeHash,
    };
  }
}
