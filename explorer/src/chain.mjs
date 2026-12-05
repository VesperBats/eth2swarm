// What the block and transaction pages read (docs/explorer-app-plan.md, *How each page
// reads Swarm*), over M7b's readers (docs/wasm-readers.md): the light client's finalized
// block, blocks1's trusted head below it, headers, bodies and receipts, and tx1 for a
// hash without a hint. Every value handed to the page comes out of a reader, which has
// verified it; this file decides what to read and shapes the answers for the page.

import { eip55 } from './format.mjs';

/** How many verified blocks (header, body, receipts) the worker keeps for the pages. */
export const BLOCK_CACHE = 16;

// The module holds each Trusted until it is dropped. One that is replaced may still be in
// use by a read that started before (a page being drawn), so it goes a minute later.
const RETIRE_MS = 60_000;
function retire(trusted) {
  if (trusted) setTimeout(() => trusted.drop(), RETIRE_MS).unref?.();
}

/** A dataset has no owner in this release's config. */
export class NoDataset extends Error {
  constructor(message) {
    super(message);
    this.name = 'NoDataset';
  }
}

/**
 * `trust`: the page session's light client (trust.mjs). `readers`: `{Blocks1, Tx1,
 * checkSummaries}` from crates/wasm/js. `now()`: unix seconds.
 */
export class Chain {
  constructor({ e2s, src, config, trust, readers, now = () => Date.now() / 1000 }) {
    this.e2s = e2s;
    this.config = config;
    this.trust = trust;
    this.readers = readers;
    this.now = now;
    this.blocks = new Map(); // number -> {header, body, receipts}, newest use last
    this.head = null; // {epoch, trusted, behind, ended}
    this.pendingHead = null;
    this.summaries = null;
    this.tx1Head = null; // {epoch, head}
    this.setSource(src);
  }

  /** Replaces the I/O; the readers start over (their caches hold verified values, but are cheap to rebuild). */
  setSource(src) {
    this.src = src;
    const { chain, owners } = this.config;
    this.blocks1 = owners.blocks1 ? new this.readers.Blocks1(this.e2s, src, { chainId: chain, owner: owners.blocks1 }) : null;
    this.tx1 = owners.tx1 && this.readers.Tx1 ? new this.readers.Tx1(this.e2s, src, { chainId: chain, owner: owners.tx1 }) : null;
    retire(this.head?.trusted);
    this.head = null;
    this.tx1Head = null;
  }

  #addr(a) {
    return a ? eip55((b) => this.e2s.keccak256(b), a) : a;
  }

  // The newest summaries for the light client's finalized header (lc1.mjs step 4).
  async #refreshSummaries() {
    const s = await this.readers.checkSummaries(this.e2s, this.src, this.trust.synced, {
      chainId: this.config.chain,
      owner: this.config.owners.lc1,
    });
    this.summaries = s.blockSummaryRoots;
    return this.summaries;
  }

  // Runs `fn`; on StaleSummaries checks the summaries again, hands them over and runs it once more.
  async #withSummaries(fn) {
    try {
      return await fn();
    } catch (e) {
      if (e?.name !== 'StaleSummaries') throw e;
      const roots = await this.#refreshSummaries();
      this.head?.trusted.summaries(roots);
      return fn();
    }
  }

  /** The light client's answer and blocks1's trusted block below it, once per clock epoch. */
  async trusted() {
    if (!this.blocks1) throw new NoDataset('blocks1 is not published for this release yet: the config names no owner');
    const lc = await this.trust.refresh(this.now());
    if (this.head?.epoch === lc.epoch) return { lc, ...this.head };
    if (!this.pendingHead) {
      this.pendingHead = (async () => {
        const opts = () => ({ lc1Owner: this.config.owners.lc1, summaries: this.summaries, now: this.now() });
        let r;
        try {
          r = await this.blocks1.trust(this.trust.synced, opts());
        } catch (e) {
          if (e?.name !== 'StaleSummaries') throw e;
          await this.#refreshSummaries();
          r = await this.blocks1.trust(this.trust.synced, opts());
        }
        const old = this.head?.trusted;
        this.head = { epoch: lc.epoch, trusted: r.trusted, behind: r.behind, ended: r.ended };
        if (old !== r.trusted) retire(old);
      })().finally(() => {
        this.pendingHead = null;
      });
    }
    await this.pendingHead;
    return { lc, ...this.head };
  }

  #headerOut(h) {
    return {
      number: h.number,
      hash: h.hash,
      parentHash: h.parentHash,
      timestamp: h.timestamp,
      beneficiary: this.#addr(h.beneficiary),
      gasUsed: h.gasUsed,
      gasLimit: h.gasLimit,
      baseFeePerGas: h.baseFeePerGas,
      blobGasUsed: h.blobGasUsed,
      stateRoot: h.stateRoot,
      transactionsRoot: h.transactionsRoot,
      receiptsRoot: h.receiptsRoot,
      withdrawalsRoot: h.withdrawalsRoot,
      extraData: h.extraData,
      by: h.by,
    };
  }

  /** The home page: up to `count` newest headers, newest first. */
  async recent(count = 10) {
    const t = await this.trusted();
    const headers = await this.#withSummaries(() => this.blocks1.recent(count, t.trusted));
    return { headers: headers.map((h) => this.#headerOut(h)), behind: t.behind, ended: t.ended, lcBehind: t.lc.behind };
  }

  // A block's verified header, body and receipts, from the cache or the readers.
  async #block(n) {
    const hit = this.blocks.get(n);
    if (hit) {
      this.blocks.delete(n);
      this.blocks.set(n, hit);
      return hit;
    }
    const t = await this.trusted();
    const header = await this.#withSummaries(() => this.blocks1.header(n, t.trusted));
    const body = await this.blocks1.body(header);
    // `receipts()` answers `{receipts, file}` (docs/wasm-readers.md, `Receipts`).
    const { receipts } = await this.blocks1.receipts(header, body);
    const b = { header, body, receipts };
    this.blocks.set(n, b);
    while (this.blocks.size > BLOCK_CACHE) this.blocks.delete(this.blocks.keys().next().value);
    return b;
  }

  #txOut(tx, receipt) {
    return {
      hash: tx.hash,
      index: tx.index,
      type: tx.type,
      from: this.#addr(tx.from),
      to: this.#addr(tx.to),
      nonce: tx.nonce,
      value: tx.value,
      gasLimit: tx.gasLimit,
      gasPrice: tx.gasPrice,
      maxFeePerGas: tx.maxFeePerGas,
      maxPriorityFeePerGas: tx.maxPriorityFeePerGas,
      input: tx.input,
      status: receipt.status,
      gasUsed: receipt.gasUsed,
      effectiveGasPrice: receipt.effectiveGasPrice,
      contractAddress: this.#addr(receipt.contractAddress),
      logs: receipt.logs.map((l) => ({ index: l.index, address: this.#addr(l.address), topics: l.topics, data: l.data })),
      authorizations: tx.authorizations?.map((a) => ({ ...a, address: this.#addr(a.address), authority: this.#addr(a.authority) })) ?? null,
    };
  }

  /** The block page: its header, its transactions with their receipts' outcome, its withdrawals. */
  async block(n) {
    const { header, body, receipts } = await this.#block(n);
    return {
      header: this.#headerOut(header),
      transactions: body.transactions.map((tx, i) => {
        const r = receipts[i];
        return {
          index: tx.index,
          hash: tx.hash,
          from: this.#addr(tx.from),
          to: this.#addr(tx.to),
          value: tx.value,
          type: tx.type,
          status: r.status,
          gasUsed: r.gasUsed,
          contractAddress: this.#addr(r.contractAddress),
        };
      }),
      withdrawals: body.withdrawals.map((w) => ({ ...w, address: this.#addr(w.address) })),
      ommers: body.ommers,
    };
  }

  /**
   * The transaction page: `{tx, header, hintWrong}`, `{unverified}` (candidates above the
   * trusted block) or `{missing, window}` ("not in this explorer's window", not a proof).
   * With a hint (`{block, index}`) the block is read and the transaction at the position
   * must hash to `hash`; a wrong hint is noted and the hash is looked up through tx1.
   */
  async tx(hash, hint) {
    let hintWrong = false;
    if (hint) {
      try {
        const { header, body, receipts } = await this.#block(hint.block);
        const tx = body.transactions[hint.index];
        if (tx && tx.hash === hash) return { tx: this.#txOut(tx, receipts[hint.index]), header: this.#headerOut(header), hintWrong };
        hintWrong = true;
      } catch (e) {
        if (e?.name !== 'OutOfWindow') throw e;
        hintWrong = true;
      }
    }
    if (!this.tx1) throw new NoDataset('tx1 is not published for this release yet, so a transaction is found only from a link that names its block');
    const t = await this.trusted();
    if (this.tx1Head?.epoch !== t.epoch) {
      const F = t.lc.state.blockNumber;
      this.tx1Head = { epoch: t.epoch, head: await this.tx1.head(F) };
    }
    const head = this.tx1Head.head;
    const r = await this.#withSummaries(() => this.tx1.find(hash, head, this.blocks1, t.trusted));
    const window = { firstBlock: head.firstBlock, lastBlock: head.lastBlock };
    if (r === null) return { missing: true, window, hintWrong };
    if (r.unverified) return { unverified: r.unverified, window, hintWrong };
    const { receipts } = await this.blocks1.receipts(r.header, r.body);
    return { tx: this.#txOut(r.tx, receipts[r.position]), header: this.#headerOut(r.header), hintWrong };
  }
}
