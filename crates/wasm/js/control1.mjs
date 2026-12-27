// control1 in the browser (docs/wasm-readers.md, *control1*): which contracts an address
// controls (the Safes it is an owner of, the proxies it is the admin of, the contracts whose
// `owner()` it is), as the index claims it, and each claim proved with state1. The module checks and decodes every record (`ethswarm_verify::control1`); this
// file reads what a lookup needs and chooses the order.

import { VerifyError, bytes, hex } from './e2s.mjs';
import { SlicedIndex, searchSorted } from './sliced.mjs';
import { Missing, readLeaf } from './swarm.mjs';
import { NoStorage } from './state1.mjs';

export { Missing };

/** The kinds of control this file can check, as `ethswarm_verify::control1` has them. */
export const KINDS = Object.freeze({ SAFE_OWNER: 1, PROXY_ADMIN: 2, OWNER: 3 });

const BASE_LEVEL = 255;
const KIND = { origin: 0, head: 1, slice: 2, bucket: 3 };
/** Entries in a full page of a spill file (`PAGE_ENTRIES`). */
const PAGE_ENTRIES = 194;
/**
 * The most accounts, slots and codes one `owner()` may read: anyone can have a contract listed
 * for anyone, and its code decides what a check of it costs.
 */
export const READ_BUDGET = 32;
/**
 * Whether `e` says that a claim could not be proved, not that something else is wrong. evm.mjs
 * is not imported for its `EvmError`: a build may leave it out.
 */
const unproven = (e) =>
  [Missing, VerifyError, NoStorage].some((k) => e instanceof k) || ['EvmError', 'OverBudget'].includes(e?.name);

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
    const covered = new Set(head.kinds.map((k) => k.kind));
    const entries = new Map();
    const end = from + limit;
    let at = 0;
    for (const r of parts.flatMap((p) => p.records)) {
      if (at < end && at + r.count > from) {
        for (const e of await this.#entries(r, Math.max(from - at, 0), end - at)) {
          if (!covered.has(e.kind)) throw new VerifyError(`an entry of kind ${e.kind}, which the control1 head does not cover`);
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
   * verified: the reads at the base's block, or at a version's for any other. An `OWNER` entry
   * needs `evm`, a loaded `Evm` (evm.mjs), to run the contract's `owner()` over proved state,
   * from the zero address; `check()` without it is a `TypeError`. One of
   *
   * - `{ result: 'controls', block, blockHash, codeHash, … }`. For a Safe with `threshold`,
   *   `owners` (how many, `bigint`), `singleton`, `version`, `l2`: it is on the owner list of a
   *   Safe on a listed singleton. For a proxy: it is in the admin slot of EIP-1967. The storage
   *   says so in both; `codeHash` is the contract's, for a caller that also wants to know the
   *   code which reads that storage. For an owner: the contract's own `owner()` answers it;
   * - `{ result: 'refuted', reason, block, blockHash }`: proved not to be, but for
   *   an owner within the limits of docs/control-index.md (*Client lookup*). `reason` for a Safe
   *   `'notOnList'` (with `singleton`, `version`, `l2`) or `'notListed'` (no Safe on a listed
   *   singleton), for a proxy `'noAdmin'` or `'otherAdmin'` (with `admin`), for an owner
   *   `'otherOwner'` (with `owner`), `'noOwner'` (it answers zero) or `'noAnswer'` (it reverts,
   *   halts by its own fault, see `EvmError`, or returns no address, and no other contract's code
   *   had a part in it), for any `'noAccount'`;
   * - `{ result: 'unproven', error }`: a record is missing or wrong, the version has no
   *   storage, or `owner()` could not be run (an opcode the
   *   module does not know, out of gas, no address after calls to other contracts
   *   or with a coinbase of the contract's own code) or reads more than `READ_BUDGET`. This says
   *   nothing about the claim. A record may be there later or at another source; the others need another
   *   block or a newer module, if anything helps.
   */
  async check(controller, { contract, kind }, state1, header, { evm } = {}) {
    const a = bytes(controller, 20);
    const checks = {
      [KINDS.SAFE_OWNER]: (read) => this.#safe(a, contract, read),
      [KINDS.PROXY_ADMIN]: (read) => this.#admin(a, contract, read),
      [KINDS.OWNER]: (read) => this.#owner(a, contract, read, header, evm),
    };
    if (!Object.hasOwn(checks, kind)) throw new TypeError(`check(): kind ${kind} is not one this file checks`);
    if (kind === KINDS.OWNER && !evm) throw new TypeError('check(): an owner is proved by running owner(): give evm');
    try {
      const { block } = await state1.base();
      const at = header?.number === block ? '' : 'At';
      const got = {};
      const read = async (what, address, ...args) => {
        const r = await state1[`${what}${at}`](address, ...args, header);
        if (r.outside) throw new Missing(`the state1 part read does not hold ${address}`);
        return Object.assign(got, { block: r.block, blockHash: r.blockHash }) && r;
      };
      const { account, ...said } = await checks[kind](read);
      if (!account) return { result: 'refuted', reason: 'noAccount', ...got };
      return said.result === 'controls' ? { ...said, ...got, codeHash: account.codeHash } : { ...said, ...got };
    } catch (error) {
      if (unproven(error)) return { result: 'unproven', error };
      throw error;
    }
  }

  async #safe(a, contract, read) {
    const raw = this.e2s._call([a], (p) => this.e2s.x.control1_safe_slots(p));
    const slots = [0, 1, 2, 3].map((i) => hex(raw.slice(32 * i, 32 * i + 32)));
    const r = await read('storage', contract, slots);
    if (!r.account) return r;
    const values = new Uint8Array(128);
    slots.forEach((s, i) => values.set(word(r.slots.get(s)), 32 * i));
    const c = this._json([a, values], (p, _, v) => this.e2s.x.control1_safe_check(p, v));
    if (c.result === 'controls') Object.assign(c, { threshold: BigInt(c.threshold), owners: BigInt(c.owners) });
    return { ...c, account: r.account };
  }

  async #admin(a, contract, read) {
    const slot = hex(this.e2s._call([], () => this.e2s.x.control1_admin_slot()));
    const r = await read('storage', contract, [slot]);
    if (!r.account) return r;
    const c = this._json([a, word(r.slots.get(slot))], (p, _, v) => this.e2s.x.control1_admin_check(p, v));
    return { ...c, account: r.account };
  }

  async #owner(a, contract, read, header, evm) {
    // The account first: one that is not there answers a call with nothing.
    const { account } = await read('account', contract);
    if (!account) return { account };
    const hasCode = account.codeHash !== hex(this.e2s.keccak256(new Uint8Array(0)));
    let left = READ_BUDGET;
    // Whether the call reached another contract's code, after the accounts every call reads.
    let rounds = 0;
    let others = false;
    const state = async ({ accounts, slots, code }) => {
      const first = rounds++ === 0;
      left -= accounts.length + slots.length + code.length;
      if (left < 0) {
        const e = new Error(`owner() of ${contract} reads more than ${READ_BUDGET} items of state`);
        throw Object.assign(e, { name: 'OverBudget' });
      }
      const slotsOf = new Map();
      for (const { address, slot } of slots) slotsOf.set(address, [...(slotsOf.get(address) ?? []), slot]);
      const byHash = new Set(code.map((c) => c.from[0]).filter((x) => !accounts.includes(x)));
      const [codes, values] = await Promise.all([
        Promise.all([
          // At first only the contract's: a call into the coinbase then asks for its code.
          ...accounts.map(async (address) => ({
            address,
            ...(await (first && !sameAddress(address, contract) ? read('account', address) : withCode(address))),
          })),
          // Code a run asked for: without it there is no answer (`Missing`).
          ...[...byHash].map(async (address) => ({ address, ...(await read('code', address)) })),
        ]),
        Promise.all([...slotsOf].map(async ([address, list]) => {
          const r = await read('storage', address, list);
          return list.map((slot) => ({ address, slot, value: r.slots?.get(slot) ?? 0n }));
        })),
      ]);
      // An account with the contract's own code: the module has that code and never asks for it,
      // so it counts whether the call reached it or not.
      others ||= codes.some(
        (c) => !sameAddress(c.address, contract) && (c.code?.length || (hasCode && c.account?.codeHash === account.codeHash)),
      );
      return {
        stateRoot: header.stateRoot,
        accounts: codes.filter((c) => accounts.includes(c.address)).map((c) => ({ address: c.address, account: c.account })),
        slots: values.flat(),
        code: codes.filter((c) => c.code?.length).map((c) => c.code),
      };
    };
    // Code that is not there fails only a run that asks for it.
    const withCode = (address) => read('code', address).catch((e) => {
      if (!(e instanceof Missing)) throw e;
      return read('account', address);
    });
    const world = evm.world(header, this.chainId);
    try {
      const data = this.e2s._call([], () => this.e2s.x.control1_owner_call());
      // Code that ends itself has no answer, over state that is proved: as a revert.
      const { status, output } = await world.call(contract, hex(data), state).catch((e) => {
        if (e?.name === 'EvmError' && e.halted) return { status: 'halted' };
        throw e;
      });
      const answer = status === 'done' ? bytes(output) : new Uint8Array(0);
      const c = this._json([a, answer], (p, _, o, n) => this.e2s.x.control1_owner_check(p, o, n));
      if (c.reason === 'noAnswer' && others) {
        // Another contract's failure comes back to its caller as a failed call, whether it was
        // that code's own or this module's: an opcode it does not know, its gas limit.
        const e = new Error(`owner() of ${contract} gives no address, after calls the module may have failed itself`);
        throw Object.assign(e, { name: 'EvmError' });
      }
      return { ...c, account };
    } finally {
      world.close();
    }
  }
}

const sameAddress = (a, b) => hex(bytes(a, 20)) === hex(bytes(b, 20));

/** A slot's value as 32 bytes. */
const word = (v) => bytes(`0x${v.toString(16).padStart(64, '0')}`, 32);
