// What the block and transaction pages read (docs/explorer-app-plan.md, *How each page
// reads Swarm*), over M7b's readers (docs/wasm-readers.md): the light client's finalized
// block, blocks1's trusted head below it, headers, bodies and receipts, and tx1 for a
// hash without a hint. Every value handed to the page comes out of a reader, which has
// verified it, but one: the upload progress of a page that waits (`#progress`), signed by
// the owner but not checked against the chain, and marked so on the page. This file decides
// what to read and shapes the answers for the page.

import { eip55 } from './format.mjs';

/** How many verified blocks (header, body, receipts) the worker keeps for the pages. */
export const BLOCK_CACHE = 16;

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
    this.progress = null; // the last `#progress` check: {reader, number, at, since, stalledSince, target, out}
    this.progressRun = null; // a `#progress` check in flight, shared by the reads that arrive meanwhile: {reader, target, promise}
    this.failed = null; // {reader, epoch, until, error}: blocks1's head was not there, not searched again until then
    this.setSource(src);
  }

  /** Replaces the I/O; the readers start over (their caches hold verified values, but are cheap to rebuild). */
  setSource(src) {
    this.src = src;
    const { chain, owners } = this.config;
    this.blocks1 = owners.blocks1 ? new this.readers.Blocks1(this.e2s, src, { chainId: chain, owner: owners.blocks1 }) : null;
    this.tx1 = owners.tx1 && this.readers.Tx1 ? new this.readers.Tx1(this.e2s, src, { chainId: chain, owner: owners.tx1 }) : null;
    this.#retire(this.head);
    this.head = null;
    // A head still being found belongs to the old reader: it is retired when it ends.
    this.pendingHead = null;
    this.tx1Head = null;
    this.failed = null;
  }

  /** Frees what this chain holds in the module (a new light client replaces it). */
  dispose() {
    this.disposed = true;
    this.#retire(this.head);
    this.head = null;
    this.pendingHead = null;
    this.failed = null;
  }

  // A head's `Trusted` lives in the module until dropped: once it is replaced and no read
  // uses it any more (`uses`, counted by `#use`).
  #retire(head) {
    if (!head) return;
    head.retired = true;
    if (head.uses === 0) head.trusted.drop();
  }

  // Runs `fn({lc, head})` with the head held, so it is not dropped under the read: the use
  // is counted in the same step that picks the head (`#held`).
  async #use(fn) {
    const t = await this.#held();
    try {
      return await fn(t);
    } finally {
      t.head.uses--;
      if (t.head.retired && t.head.uses === 0) t.head.trusted.drop();
    }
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

  // Runs `fn`; on StaleSummaries checks the summaries again, hands them to `head` (the one
  // `fn` reads with) and runs it once more.
  async #withSummaries(head, fn) {
    try {
      return await fn();
    } catch (e) {
      if (e?.name !== 'StaleSummaries') throw e;
      head.trusted.summaries(await this.#refreshSummaries());
      return fn();
    }
  }

  /**
   * The light client's answer and blocks1's trusted block below it, once per clock epoch:
   * `{lc, head: {trusted, reader, behind, ended, …}}`, with one use of `head` counted, which
   * the caller gives back (`#use`). Read with `head.reader`, the `Blocks1` that made
   * `head.trusted`.
   */
  async #held() {
    if (!this.blocks1) throw new NoDataset('blocks1 is not published for this release yet: the config names no owner');
    for (;;) {
      if (this.disposed) throw Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
      const lc = await this.trust.refresh(this.now());
      // An ended window's head cannot change: its end record is final (nothing is written
      // past it, docs/wasm-readers.md, `head(n)`), and its `Trusted` already holds summaries
      // that list its last period (`recent`). Kept for the reader's life.
      if (this.head && (this.head.ended || this.head.epoch === lc.epoch)) {
        this.head.uses++;
        return { lc, head: this.head };
      }
      // blocks1 does not reach the light client in this epoch (#held, below): a read gets
      // the failure again with a fresh progress check, not another search of the head.
      const f = this.failed;
      if (f && f.reader === this.blocks1 && f.epoch === lc.epoch && this.now() < f.until && !this.pendingHead) {
        // Upload progress only for a dataset that has not got there yet (`noEnd`); an end
        // record's wait is fixed, and any other miss is a read that failed, not a lag.
        const F = lc.state.blockNumber;
        const last = () => {
          if (this.progress?.reader === f.reader && this.progress.target === F) return this.progress.out;
          return f.error.progress?.target === F ? f.error.progress : null;
        };
        const progress = f.error.noEnd ? await this.#progress(f.reader, F).catch(last) : f.error.progress;
        // A node change, a disposed chain or a head found by another read meanwhile: the top
        // of the loop decides again (a node change and dispose clear `failed`, a head does too).
        if (this.disposed || this.failed !== f) continue;
        if (f.error.noEnd && progress && progress.published === progress.target) {
          this.failed = null; // caught up since: the head is searched again
          continue;
        }
        throw Object.assign(new Error(f.error.message), { name: f.error.name, end: f.error.end, noEnd: f.error.noEnd, progress });
      }
      if (!this.pendingHead) {
        const reader = this.blocks1;
        const left = () => this.disposed || reader !== this.blocks1;
        const pending = (async () => {
          const opts = () => ({ lc1Owner: this.config.owners.lc1, summaries: this.summaries, now: this.now() });
          let r;
          try {
            try {
              r = await reader.trust(this.trust.synced, opts());
            } catch (e) {
              if (e?.name !== 'StaleSummaries') throw e;
              await this.#refreshSummaries();
              r = await reader.trust(this.trust.synced, opts());
            }
          } catch (e) {
            // The failure of a node since left is not this read's: the loop tries the new one.
            if (left()) return;
            // blocks1 holds nothing the light client reaches yet: how far it has got.
            if (e?.name === 'Missing' && (e.end || e.noEnd)) e.progress = await this.#progress(reader, lc.state.blockNumber, e.end).catch(() => null);
            // Not searched again for a while: a read answers with a fresh progress check
            // only (the page asks every minute). For the rest of the epoch, or until progress
            // shows it caught up, when blocks1 has not got there yet: its end record waits for
            // the light client (`end`), or there is no end record (`noEnd`, the last thing the
            // search reads) and the progress shows blocks1 below the light client, or could not
            // be checked (the next reads check it again). Any other
            // miss (a period record, a proofs chunk, the origin, the summaries) is a read that
            // failed for a dataset that is there: kept for a minute.
            // (55 s: under the page's minute tick, so that tick searches again.)
            if (e?.name === 'Missing') {
              const lags = e.end || (e.noEnd && lc.state.blockNumber !== null && (!e.progress || e.progress.published !== e.progress.target));
              this.failed = { reader, epoch: lc.epoch, until: lags ? Infinity : this.now() + 55, error: e };
            }
            throw e;
          }
          const head = { epoch: lc.epoch, trusted: r.trusted, reader, behind: r.behind, ended: r.ended, uses: 0, retired: false };
          // Found for a reader since replaced (a node change) or a chain disposed: not kept.
          if (left()) return this.#retire(head);
          const old = this.head;
          this.head = head;
          this.failed = null;
          if (old && old.trusted !== head.trusted) this.#retire(old);
        })().finally(() => {
          if (this.pendingHead === pending) this.pendingHead = null;
        });
        this.pendingHead = pending;
      }
      await this.pendingHead;
    }
  }

  /**
   * A guess of when blocks1 reaches the light client's block `F`, for a page that waits:
   * the newest header record published (`Blocks1.published`, signed by the owner but not
   * checked against the chain), and the rate it grew at between this page's checks.
   * `{published, timestamp, target, firstBlock, perMinute, etaSeconds, stalledSince}`;
   * `published` null when nothing is there yet. Not a verified value: the page says so.
   */
  async #progress(reader, F, end) {
    const now = this.now();
    if (end) {
      // The end record is there: the light client verifies it once it has finalized a
      // block of the next period, about two epochs into it.
      const spec = this.e2s.chain(this.config.chain);
      const periodS = spec.slotsPerPeriod * spec.secondsPerSlot;
      const readyAt = spec.genesisTime + (end.lastPeriod + 1) * periodS + 2 * spec.slotsPerEpoch * spec.secondsPerSlot;
      return { end, readyAt };
    }
    if (F === null) return null;
    const prev = this.progress?.reader === reader ? this.progress : null;
    // Reads close together (the minute's tick and a page opened) share one check.
    if (prev && prev.target === F && now - prev.at < 20) return prev.out;
    // So do reads that arrive while a check runs.
    const run = this.progressRun;
    if (run && run.reader === reader && run.target === F) return run.promise;
    const promise = this.#check(reader, F, prev, now);
    this.progressRun = { reader, target: F, promise };
    try {
      return await promise;
    } finally {
      if (this.progressRun?.promise === promise) this.progressRun = null;
    }
  }

  async #check(reader, F, prev, now) {
    const p = await reader.published(F, prev?.number ?? undefined);
    const { firstBlock } = await reader.origin().catch(() => ({ firstBlock: null }));
    const number = p?.number ?? null;
    // The rate is measured from the first answer with a number, kept while it only grows.
    const since = prev?.since?.number != null && number !== null && number >= prev.since.number ? prev.since : { number, at: now };
    const changed = !prev || number !== prev.number;
    const stalledSince = changed ? null : prev.stalledSince ?? prev.at;
    const out = { published: number, timestamp: p?.timestamp ?? null, target: F, firstBlock, perMinute: null, etaSeconds: null, stalledSince };
    this.progress = { reader, number, at: now, since, stalledSince, target: F, out };
    const span = now - since.at;
    // No estimate while it stands still: the rate since the start would promise too much.
    if (stalledSince === null && number !== null && since.number !== null && number > since.number && span >= 30) {
      const perSecond = (number - since.number) / span;
      out.perMinute = perSecond * 60;
      out.etaSeconds = Math.max(0, (F - number) / perSecond);
    }
    return out;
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
    return this.#use(async ({ lc, head }) => {
      const headers = await this.#withSummaries(head, () => head.reader.recent(count, head.trusted));
      return { headers: headers.map((h) => this.#headerOut(h)), behind: head.behind, ended: head.ended, lcBehind: lc.behind };
    });
  }

  // A block's verified header, body and receipts, from the cache or the readers.
  async #block(n) {
    const hit = this.blocks.get(n);
    if (hit) {
      this.blocks.delete(n);
      this.blocks.set(n, hit);
      return hit;
    }
    const b = await this.#use(async ({ head }) => {
      const header = await this.#withSummaries(head, () => head.reader.header(n, head.trusted));
      const body = await head.reader.body(header);
      // `receipts()` answers `{receipts, file}` (docs/wasm-readers.md, `Receipts`).
      const { receipts } = await head.reader.receipts(header, body);
      // The window's first block, for the page's links: read once by the reader (trust()).
      const { firstBlock } = await head.reader.origin();
      return { header, body, receipts, firstBlock };
    });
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

  /**
   * The block page: its header, its transactions with their receipts' outcome, its
   * withdrawals, and the window's bounds for its links: `firstBlock`, and `newest`, the
   * newest verified block now (`null` when no head is held, e.g. after a node change).
   */
  async block(n) {
    const { header, body, receipts, firstBlock } = await this.#block(n);
    return {
      header: this.#headerOut(header),
      firstBlock,
      newest: this.head?.reader === this.blocks1 ? this.head.trusted.number : null,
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
   * The transaction page: `{tx, header, hintWrong}`, `{unverified, outside, window}`
   * (candidates above the trusted block, and below the window's first block) or
   * `{missing, window}` ("not in this explorer's window", not a proof).
   * With a hint (`{block, index}`) the block is read and the transaction at the position
   * must hash to `hash`. A hint shown wrong (another transaction there, no such position,
   * a block below the window, or past an ended window) is noted and the hash is looked up
   * through tx1. A block above the trusted one of a window still open is not verified yet:
   * looked up through tx1, and `NotYet` (to retry) if tx1 does not find it either. Any
   * other failure (`Missing`: the node did not return a record) is thrown, to retry.
   */
  async tx(hash, hint) {
    let hintWrong = false;
    let notYet = null;
    if (hint) {
      try {
        const { header, body, receipts } = await this.#block(hint.block);
        const tx = body.transactions[hint.index];
        if (tx && tx.hash === hash) return { tx: this.#txOut(tx, receipts[hint.index]), header: this.#headerOut(header), hintWrong };
        hintWrong = true;
      } catch (e) {
        if (e?.name !== 'OutOfWindow') throw e;
        const { firstBlock } = await this.blocks1.origin();
        if (hint.block < firstBlock || this.head?.ended) hintWrong = true;
        else notYet = Object.assign(new Error(`Block ${hint.block} is newer than the newest block verified yet: try again in a few minutes`), { name: 'NotYet' });
      }
    }
    if (!this.tx1) {
      if (notYet) throw notYet;
      if (hintWrong) throw new NoDataset('The link named a block and position that do not hold this transaction, and tx1 is not published for this release yet, so it cannot be looked up by its hash');
      throw new NoDataset('tx1 is not published for this release yet, so a transaction is found only from a link that names its block');
    }
    const tx1 = this.tx1;
    return this.#use(async ({ lc, head: b }) => {
      // docs/wasm-readers.md, `head(n)`: the trusted block for an ended window, and after
      // Gloas (no block number in the light client's state); else the finalized block F.
      const F = lc.state.blockNumber;
      const n = b.ended || F === null ? b.trusted.number : F;
      let head = this.tx1Head?.tx1 === tx1 && this.tx1Head.epoch === b.epoch ? this.tx1Head.head : null;
      if (!head) {
        head = await tx1.head(n);
        if (tx1 === this.tx1) this.tx1Head = { tx1, epoch: b.epoch, head };
      }
      const r = await this.#withSummaries(b, () => tx1.find(hash, head, b.reader, b.trusted));
      const window = { firstBlock: head.firstBlock, lastBlock: head.lastBlock };
      if (r === null || (!r.tx && !r.unverified?.length && !r.outside?.length)) {
        if (notYet) throw notYet;
        return { missing: true, window, hintWrong };
      }
      if (r.unverified?.length || r.outside?.length) return { unverified: r.unverified ?? [], outside: r.outside ?? [], window, hintWrong };
      const { receipts } = await b.reader.receipts(r.header, r.body);
      if (hint && r.header.number !== hint.block) hintWrong = true; // found elsewhere
      return { tx: this.#txOut(r.tx, receipts[r.position]), header: this.#headerOut(r.header), hintWrong };
    });
  }
}
