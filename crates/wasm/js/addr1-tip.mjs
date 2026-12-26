// addr1's tip index in the browser (docs/address-index.md, *Tip index*): where an address
// appears in the blocks the finalized index does not hold yet, as the publisher claims it. The
// module checks and decodes every record (`ethswarm_verify::addr::tip`); this file reads
// them. Everything is named by block hash, so a record read once is right for good.

import { bytes, hex } from './e2s.mjs';
import { Missing, readFile, readSoc } from './swarm.mjs';

/** "The number is not known", to the module. */
const UNKNOWN = (1n << 64n) - 1n;
/** Anchors read one below another at most: 512 blocks each. */
const ANCHORS = 4;
/** Pieces' answers kept, per piece and address, for the next read a block later. */
const KEPT = 1024;
/**
 * The largest spill or pages file read of a piece. A spill file, one address's transactions in 8
 * blocks, stays far below it. A pages file need not: what falls into one bucket is up to the
 * senders (log topics), who can fill one past this; then its addresses' lookups throw
 * `FileTooLarge` until the finalized index holds those blocks.
 */
const MAX_FILE = 4 << 20;

/** The finalized index ends further below the head than the anchors read reach: no record is missing. */
export class TooFarBehind extends Error {
  constructor(message) {
    super(message);
    this.name = 'TooFarBehind';
  }
}

const newestFirst = (a, b) => b.block - a.block || b.slot - a.slot;

export class Addr1Tip {
  /** `owner`: the head publisher's. */
  constructor(e2s, src, { chainId, owner }) {
    this.e2s = e2s;
    this.src = src;
    this.chainId = chainId;
    this.owner = owner;
    this._kept = new Map();
  }

  _json(inputs, f) {
    return this.e2s._json(this.e2s._call(inputs, f));
  }

  /**
   * The address's appearances above the finalized index `head` (`Addr1.head()`) up to the
   * block `hash`, which the caller verified (`lc1.head()`'s, or one below it by parent hash):
   * `{ entries: [{ block, slot, roles }], block, roles, pieces }`, `entries` newest first,
   * `block` the number the anchor gives that block, `roles` the bits the tip index detects,
   * `pieces` `[{ last, hash }]`, newest first: the blocks where the pieces read end, as hints
   * for reading their headers (parent hashes decide). `Missing` when a record is not there,
   * with `noAnchor` true when it is the anchor of `hash` itself (its parent may have one);
   * `TooFarBehind` when four anchors do not reach down to `head`;
   * `FileTooLarge` when the address's bucket was filled past `MAX_FILE`; a
   * `VerifyError` when the anchor's chain does not hold the finalized index's last block. An
   * index that reaches past `hash` leaves no entries, and nothing to compare.
   */
  async entries(address, hash, head) {
    const a = bytes(address, 20);
    const lastHash = bytes(head.lastBlockHash, 32);
    const pieces = [];
    let top = null;
    let next = UNKNOWN; // the block the next anchor below must be of
    for (let at = hash, i = 0; at !== null; i++) {
      if (i === ANCHORS) throw new TooFarBehind(`the tip index ends above block ${head.lastBlock}, more than ${ANCHORS} anchors below its newest`);
      const h = bytes(at, 32);
      const id = this.e2s._call([h], (hp) => this.e2s.x.addr1_tip_anchor_identifier(BigInt(this.chainId), hp));
      const payload = await readSoc(this.e2s, this.src, id, this.owner, `addr1 tip:${hex(h)}`).catch((e) => {
        throw i === 0 && e instanceof Missing ? Object.assign(e, { noAnchor: true }) : e;
      });
      const got = this._json([h, lastHash, a, payload], (hp, _h, lp, _l, ap, _a, p, n) =>
        this.e2s.x.addr1_tip_anchor(hp, next, BigInt(head.lastBlock), lp, ap, p, n),
      );
      if (got.below !== null) next = BigInt(got.first - 1);
      top ??= got;
      pieces.push(...got.pieces);
      at = got.below;
    }
    const found = await Promise.all(pieces.map((p) => this.#piece(p, a)));
    return {
      // Copies: the kept ones are given again.
      entries: found.flat().map((e) => ({ ...e })).sort(newestFirst),
      block: top.block,
      roles: top.roles,
      pieces: pieces.map(({ last, hash: h }) => ({ last, hash: h })),
    };
  }

  /** The address's entries in a piece (cached). */
  #piece(p, a) {
    const key = `${p.level}:${p.hash}:${hex(a)}`;
    let got = this._kept.get(key);
    if (!got) {
      got = this.#read(p, a);
      while (this._kept.size >= KEPT) this._kept.delete(this._kept.keys().next().value);
      this._kept.set(key, got);
      got.catch(() => {
        if (this._kept.get(key) === got) this._kept.delete(key);
      });
    }
    return got;
  }

  async #read(p, a) {
    const { x } = this.e2s;
    const name = `addr1 tip:${p.level}:${p.hash}`;
    const last = BigInt(p.last);
    const id = this.e2s._call([bytes(p.hash, 32)], (hp) => x.addr1_tip_bucket_identifier(BigInt(this.chainId), p.level, hp, p.bucket));
    const payload = await readSoc(this.e2s, this.src, id, this.owner, `${name}:${p.bucket}`);
    const hit = this._json([a, payload], (ap, _, q, n) => x.addr1_tip_records(p.level, last, p.buckets, ap, q, n));
    let { records } = hit;
    if (!records) {
      const file = await readFile(this.e2s, this.src, bytes(hit.pagesRef, 32), { max: MAX_FILE }, `the pages of ${name}:${p.bucket}`);
      records = this._json([a, file], (ap, _, q, n) => x.addr1_tip_pages(p.level, last, hit.count, hit.pages, ap, q, n));
    }
    // More than one record only on a fingerprint collision.
    const entries = await Promise.all(records.map(async (r) => {
      if (r.entries) return r.entries;
      const file = await readFile(this.e2s, this.src, bytes(r.spill.ref, 32), { max: MAX_FILE }, `a spill file of ${name}`);
      return this._json([file], (q, n) => x.addr1_tip_spilled(p.level, last, BigInt(r.spill.count), q, n));
    }));
    return entries.flat();
  }
}
