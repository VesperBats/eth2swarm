// What the block and transaction pages read (docs/explorer-app-plan.md, *How each page
// reads Swarm*), over M7b's readers (docs/wasm-readers.md): the light client's finalized
// block, blocks1's trusted head below it, headers, bodies and receipts, and tx1 for a
// hash without a hint. Every value handed to the page comes out of a reader, which has
// verified it, but one: the upload progress of a page that waits (`#progress`), signed by
// the owner but not checked against the chain, and marked so on the page. This file decides
// what to read and shapes the answers for the page.

import { eip55 } from './format.mjs';
import { atVersion, balances, notTheToken, stateReader } from './tokens.mjs';

/** The token-balance reads one EVM world serves before a new one is made. */
const WORLD_READS = 50;
// How far behind the head a follower's newest version may be, in slots (a day): past it an
// account is read at the base, as without a follower. Counted from the newest finalized
// block where there is no head, so by the clock it can be more then.
const MAX_BEHIND = 7200;

// Accounts, codes and slots of the version an app reads that are kept (`#kept`), of each.
const STATE_KEPT = 5000;
/**
 * The most accounts, slots and code one ENS lookup may read, over all its rounds: a reverse
 * lookup with its forward check read 18 accounts, 56 slots and 15 contracts' code for the
 * names of crates/evm/tests/ens-mainnet.json together (at block 26,649,182; the fixture's
 * later recording, with four more lookups, reads 62 slots).
 */
const ENS_READ_BUDGET = 256;
/**
 * The most accounts, slots and code one call of the RPC subset (rpc.mjs) may read, over all
 * its rounds, and the most rounds: a Safe's owners are a linked list, one round each.
 */
const CALL_READ_BUDGET = 1024;
const CALL_ROUNDS = 256;
/** The most addr1 entries and blocks one `logs` may read. */
const LOG_ENTRIES_MAX = 2000;
const LOG_BLOCKS_MAX = 128;
/** The text records (ENSIP-5's global and service keys) the name page reads. */
export const ENS_TEXT_KEYS = ['url', 'description', 'avatar', 'email', 'com.twitter', 'com.github', 'org.telegram', 'com.discord'];
/** Failures of an ENS record's read that are the node's, the chain's or the reader's, not the record's. */
const NOT_A_RECORDS = new Set(['Stopped', 'Replaced', 'Swapped', 'NodeError', 'Unavailable', 'ReleaseGone', 'TimeoutError', 'AbortError']);

// Failures of an ENS record's read that are the node's (not a chain replaced, a reader
// swapped or a module that trapped): the name page keeps its verified address then.
const NODE_FAILURES = new Set(['NodeError', 'Unavailable', 'TimeoutError', 'AbortError']);

function nodeFailure(e) {
  return NODE_FAILURES.has(e?.name) || (e instanceof TypeError && /^(Failed to fetch|fetch failed|NetworkError|Load failed)/.test(String(e?.message ?? '')));
}

// Whether `e`, from an ENS record's read, is not the record's: a named failure of the node,
// the chain or the reader, a module that trapped, or a fetch that failed (a TypeError whose
// message is a browser's or Node's for it; any other TypeError stays the record's).
export function notARecords(e) {
  if (NOT_A_RECORDS.has(e?.name) || e instanceof WebAssembly.RuntimeError) return true;
  const m = String(e?.message ?? '');
  return /trapped earlier/.test(m) || (e instanceof TypeError && /^(Failed to fetch|fetch failed|NetworkError|Load failed)/.test(m));
}

/** How many verified blocks (header, body, receipts) the worker keeps for the pages. */
export const BLOCK_CACHE = 16;
/** The most head blocks a block page walks down from the head for (`#headBlock`). */
export const TIP_WALK_MAX = 256;
/**
 * Blocks from the head down whose tip index anchor is asked for (`addressHead`): after a read
 * that failed, the publisher leaves its node alone for a minute, five blocks.
 */
const ANCHOR_TRIES = 8;
/** Entries of `addressHead` whose headers are read ahead at once: the rows a page draws at once. */
const READ_AHEAD = 25;
/** Answers of `addressHead` whose headers can still be read ahead: the last pages looked at. */
const AHEAD_KEPT = 4;
/** Head blocks whose body and receipts are kept (`#tipBlock`). */
const TIP_FILES = 16;

/** A dataset has no owner in this release's config. */
export class NoDataset extends Error {
  constructor(message) {
    super(message);
    this.name = 'NoDataset';
  }
}

// A blocks1 that lags the light client: no end record (`noEnd`), and the upload check shows
// it below the light client's block (or nothing published). It has not ended: the search
// reads finality records of the light client's current sync committee period only, so a
// blocks1 that stopped in an earlier period verifies nothing until it gets into this one.
// Marked `lags` (the head is shown all the same, `headBlocks`) and said as that, not as the
// missing end record (kept as `endMessage`). An unknown upload state (no check could be
// made, nor an earlier one of the same reader and block used) keeps `before`, the same held
// failure's verdict; with none, it is no lag.
function lagError(e, before = false) {
  const p = e.progress;
  const lags = Boolean(e.noEnd && (p ? p.published === null || p.published < p.target : before));
  e.endMessage ??= e.message;
  e.lags = lags;
  e.message = lags
    ? 'blocks1 holds no block the light client can verify yet: none of the light client\'s current sync committee period, and no end record'
    : e.endMessage;
  return e;
}

/** `gaps`, `{first, last}` each, newest first, with those that touch as one. */
function joinGaps(gaps) {
  const out = [];
  for (const g of [...gaps].sort((a, b) => b.last - a.last)) {
    const newer = out.at(-1);
    if (newer && g.last >= newer.first - 1) newer.first = Math.min(newer.first, g.first);
    else out.push({ ...g });
  }
  return out;
}

/**
 * `trust`: the page session's light client (trust.mjs). `readers`: `{Blocks1, Tx1,
 * checkSummaries}` from crates/wasm/js. `now()`: unix seconds.
 */
export class Chain {
  constructor({ e2s, src, config, trust, readers, now = () => Date.now() / 1000 }) {
    // The EVM's open worlds (`#inWorld`): `{base, version}`, each once it is read.
    this.evmWorlds = {};
    this.calls = { count: 0, done: 0 }; // of `settleState`, over all chains of a page (worker.mjs)
    this.stateAt = null; // the version all of an app's state is read at (`#atState`), or null: the base
    this.e2s = e2s;
    this.config = config;
    this.trust = trust;
    this.readers = readers;
    this.now = now;
    this.blocks = new Map(); // number -> {header, body, receipts (once read)}, newest use last
    this.blockReads = new Map(); // number -> the read of it in flight, shared
    this.head = null; // {epoch, trusted, behind, ended}
    this.pendingHead = null;
    this.summaries = null;
    this.progress = null; // the last `#progress` check: {reader, number, at, since, stalledSince, target, out}
    this.progressRun = null; // a `#progress` check in flight, shared by the reads that arrive meanwhile: {reader, target, promise}
    this.failed = null; // {reader, epoch, until, error}: blocks1's head was not there, not searched again until then
    this.setSource(src);
  }

  /** Replaces the I/O; the readers start over (their caches hold verified values, but are cheap to rebuild). */
  setSource(src) {
    this.src = src;
    const { chain, owners } = this.config;
    // Each dataset as its segments, oldest first (config.mjs, `segments`); the newest one is
    // the head's. A config without `segments` names one open segment per owner.
    const segs = (d, Reader) => {
      const list = this.config.segments?.[d] ?? (owners[d] ? [{ owner: owners[d], first: null, last: null }] : []);
      return Reader ? list.map((g) => ({ ...g, reader: new Reader(this.e2s, src, { chainId: chain, owner: g.owner }), head: null, index: null })) : [];
    };
    this.#retireSegments();
    this.segs = { blocks1: segs('blocks1', this.readers.Blocks1), tx1: segs('tx1', this.readers.Tx1), addr1: segs('addr1', this.readers.Addr1) };
    this.blocks1 = this.segs.blocks1.at(-1)?.reader ?? null;
    this.tx1 = this.segs.tx1.at(-1)?.reader ?? null;
    this.addr1 = this.segs.addr1.at(-1)?.reader ?? null;
    this.#closeState1();
    // state1's bases in the config's order (config.mjs, `state1Sources`).
    const bases = this.config.state1Sources ?? [];
    this.state1 = this.readers.State1
      ? bases.map(({ owner, nibble }) => ({ owner, nibble, reader: new this.readers.State1(this.e2s, src, { chainId: chain, owner, nibble }), there: null, notUntil: 0, noVersionsUntil: 0, noStorageUntil: 0 }))
      : [];
    // Followers whose versions are read too (config.mjs, `state1Versions`): not read as
    // bases.
    this.versions = this.readers.State1
      ? (this.config.state1Versions ?? []).map((owner) => ({ owner, nibble: null, reader: new this.readers.State1(this.e2s, src, { chainId: chain, owner }), there: null, notUntil: 0, noVersionsUntil: 0 }))
      : [];
    // Whether the node has a base is asked of the node itself, past the cache, which keeps
    // what any node served (worker.mjs, cache.mjs `uncached`).
    this.probeSource = src?.uncached ?? src;
    this.reach = null; // the last `historyReach`: {until, found}
    // Whether this node has a base that is not the last is asked at once, off the page's
    // path: a node that has none (mainnet Swarm, for a base only one node holds) then costs
    // the address page no wait. The last base is read without asking.
    for (const b of this.state1.slice(0, -1)) this.#hasBase(b).catch(() => {});
    this.headReader = owners.head && this.readers.head ? keepTips(new this.readers.Blocks1(this.e2s, src, { chainId: chain, owner: owners.head })) : null;
    // addr1's tip index: the blocks not final yet, by the head's publisher.
    this.addrTip = this.headReader && this.addr1 && this.config.addrTip && this.readers.Addr1Tip
      ? new this.readers.Addr1Tip(this.e2s, src, { chainId: chain, owner: owners.head }) : null;
    this.ahead = new Map(); // address and head → reads the headers the rows near a block need (`addressHead`)
    this.tipFiles = new Map(); // block hash → its body and receipts being read, or read
    this.#retire(this.head);
    this.head = null;
    // A head still being found belongs to the old reader: it is retired when it ends.
    this.pendingHead = null;
    this.failed = null;
  }

  #closeState1() {
    this.keptStates = []; // of the readers closed here (`#kept`)
    for (const b of [...(this.state1 ?? []), ...(this.versions ?? []), ...(this.settled ? [this.settled] : [])]) b.reader.close?.();
    this.settled = null; // the follower of `stateAt` that the config no longer names (`#atState`)
  }

  /** Frees what this chain holds in the module (a new light client replaces it). */
  dispose() {
    this.disposed = true;
    for (const w of Object.values(this.evmWorlds)) this.#retireWorld(w);
    this.evmWorlds = {};
    this.#closeState1();
    this.state1 = [];
    this.versions = [];
    this.#retireSegments();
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

  // The older segments' heads (`#useSegment`) go with their readers.
  #retireSegments() {
    for (const seg of this.segs?.blocks1 ?? []) seg.head?.then((h) => this.#retire(h), () => {});
  }

  // blocks1's segment for block `n` when it is an older, ended one (blocks below the oldest
  // segment go to it, which says they are outside); null for the newest, read through the head.
  #segmentFor(n) {
    const list = this.segs.blocks1;
    if (list.length < 2) return null;
    const seg = list.findLast((g) => g.first === null || g.first <= n) ?? list[0];
    return seg === list.at(-1) ? null : seg;
  }

  // The first block of the oldest blocks1 segment: the explorer's first block.
  async #firstBlock() {
    const s0 = this.segs.blocks1[0];
    return s0.first ?? (await s0.reader.origin()).firstBlock;
  }

  // Runs `fn(head)` with an older segment's head held: its end record's last block, verified
  // through its period record and the summaries (blocks1.mjs, `_ended`), found once for the
  // reader's life, as an ended head can never change; or, while it has no end record, the
  // newest segment's trusted block (`_under`), which only says which periods are closed and
  // so is taken again once another may be (`#outdated`).
  // The use is counted in the step that gets the head, so no retirement comes in between.
  async #useSegment(seg, fn) {
    if (this.disposed) throw Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
    const held = seg.head ?? this.#findHead(seg);
    let head = await held;
    head.uses++;
    try {
      if (!head.ended) {
        const lc = await this.trust.refresh(this.now());
        // Its segment is gone meanwhile (a new source, or disposed): this read ends with the
        // head it holds, as nothing would retire another.
        const gone = this.disposed || !this.segs.blocks1.includes(seg);
        const replaced = seg.head !== held;
        if (!gone && (replaced || (this.#outdated(head, lc) && !(head.until > this.now())))) {
          const next = await (replaced ? seg.head ?? this.#findHead(seg) : this.#findHead(seg, head));
          next.uses++;
          this.#release(head);
          head = next;
        }
      }
      return await fn(head);
    } finally {
      this.#release(head);
    }
  }

  #release(head) {
    head.uses--;
    if (head.retired && head.uses === 0) head.trusted.drop();
  }

  // Finds an older segment's head and keeps it as `seg.head`, in the place of `old`.
  #findHead(seg, old = null) {
    const p = !old ? this.#endedHead(seg) : this.#endedHead(seg).then(
      (next) => {
        this.#retire(old);
        return next;
      },
      (e) => {
        if (e?.name === 'VerifyError') {
          this.#retire(old);
          throw e;
        }
        // Not to be had now: what the old one verifies still holds. Asked again after that.
        old.until = this.now() + 60;
        return old;
      },
    );
    seg.head = p;
    p.catch(() => {
      if (seg.head === p) seg.head = null;
    });
    return p;
  }

  // Whether the light client may have closed a period since `head`, an older segment's with
  // no end record, was made. `closed` null: made under a trusted block behind the light
  // client, whose period is not known here, so asked each epoch.
  #outdated(head, lc) {
    return head.closed === null ? head.epoch !== lc.epoch : head.closed < this.#period(lc);
  }

  #period(lc) {
    return Math.floor(lc.state.finalizedSlot / this.e2s.chain(this.config.chain).slotsPerPeriod);
  }

  async #endedHead(seg) {
    const lc = await this.trust.refresh(this.now());
    const q = this.#period(lc);
    let ended = true;
    let { epoch } = lc;
    let closed = null;
    const trustedBy = async (summaries) => {
      try {
        return await seg.reader._ended(summaries, q);
      } catch (e) {
        if (!e?.noEnd || seg.first === null) throw e;
        // Still being uploaded: its closed periods verify without the end record.
        return this.#use(async ({ lc: now, head }) => {
          if (head.reader === seg.reader) throw e;
          ended = false;
          epoch = now.epoch;
          // An ended newest segment's trusted block stays, and every older period is closed.
          closed = head.ended ? Infinity : head.behind ? null : this.#period(now);
          return seg.reader._under(head.reader, head.trusted, summaries, seg.first);
        });
      }
    };
    let trusted;
    try {
      trusted = await trustedBy(this.summaries ?? (await this.#refreshSummaries()));
    } catch (e) {
      if (e?.name !== 'StaleSummaries') throw e;
      trusted = await trustedBy(await this.#refreshSummaries());
    }
    return { epoch, closed, until: 0, trusted, reader: seg.reader, behind: true, ended, uses: 0, retired: false };
  }

  // Runs `fn({lc, head})` with the head held, so it is not dropped under the read: the use
  // is counted in the same step that picks the head (`#held`).
  async #use(fn) {
    const t = await this.#held();
    try {
      return await fn(t);
    } finally {
      this.#release(t.head);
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
        if (f.error.noEnd && progress && progress.published !== null && progress.published >= progress.target) {
          this.failed = null; // caught up since: the head is searched again
          continue;
        }
        // Lags or not by this check's progress (`lagError`; a check that failed falls back
        // to the last one of this reader and block, `last`, and with none keeps this
        // failure's verdict: the page and the head's shortcut agree on it).
        const again = Object.assign(new Error(f.error.endMessage ?? f.error.message), { name: f.error.name, end: f.error.end, noEnd: f.error.noEnd, progress });
        throw lagError(again, f.error.lags);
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
            // A check that fails falls back to the last one of this reader and block, if any.
            const F = lc.state.blockNumber;
            const last = () => (this.progress?.reader === reader && this.progress.target === F ? this.progress.out : null);
            if (e?.name === 'Missing' && (e.end || e.noEnd)) e.progress = await this.#progress(reader, F, e.end).catch(e.end ? () => null : last);
            // Not searched again for a while: a read answers with a fresh progress check
            // only (the page asks every minute). For the rest of the epoch, or until progress
            // shows it caught up, when blocks1 has not got there yet: its end record waits for
            // the light client (`end`), or there is no end record (`noEnd`, the last thing the
            // search reads) and the progress shows blocks1 below the light client (`lags`,
            // `lagError`) or could not be checked (the next reads check it again; no lag until
            // one shows it). Any other miss (a period record, a proofs chunk, the origin, the
            // summaries) is a read that failed for a dataset that is there: kept for a minute.
            // (55 s: under the page's minute tick, so that tick searches again.)
            if (e?.name === 'Missing') {
              lagError(e);
              const wait = e.end || e.lags || (e.noEnd && lc.state.blockNumber !== null && !e.progress);
              this.failed = { reader, epoch: lc.epoch, until: wait ? Infinity : this.now() + 55, error: e };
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

  // The time of the block of beacon slot `slot`: consensus sets a block's timestamp to it.
  #slotTime(slot) {
    const spec = this.e2s.chain(this.config.chain);
    return spec.genesisTime + slot * spec.secondsPerSlot;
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

  /**
   * The home page's head (docs/explorer-live.md, *Head blocks*): the newest optimistic
   * update the light client verifies (signed by the sync committee, not final), and up to
   * `count` blocks from it down by parent hash, stopping above the newest finalized block
   * shown. `{top: {slot, blockNumber, participants}, headers, reaches, finalized}`; `top`
   * null when no head is within reach; null when the release names no head publisher.
   * `finalized` is that finalized block's number, or null while blocks1 lags the light
   * client (no finalized block of it to stop at: the walk takes `count` blocks).
   */
  async headBlocks(count = 10) {
    const reader = this.headReader;
    if (!reader) return null;
    // A lag held for this epoch (`failed`): the head needs no fresh upload check (the page's
    // minute tick, `recent`, makes those and clears the failure once blocks1 is there).
    const held = this.failed;
    if (held && held.reader === this.blocks1 && held.error.lags && held.epoch === this.trust.epoch && this.now() < held.until && !this.pendingHead) {
      return this.#headOnly(reader, count);
    }
    try {
      return await this.#use(async ({ head: b }) => {
        const top = await this.#optimistic();
        if (!top) return { top: null, headers: [], reaches: false, finalized: b.trusted.number };
        const { headers, reaches } = await reader.tips(top, count, { number: b.trusted.number, hash: b.trusted.hash });
        this.tipWalk = { reader, top, at: this.now(), headers };
        return {
          top: this.#topOut(top),
          headers: headers.map((h) => this.#headerOut(h)),
          reaches,
          finalized: b.trusted.number,
        };
      });
    } catch (e) {
      // blocks1 lags the light client (`#held` finds no finalized block of it to stop at,
      // `lags`): the head is shown all the same, walked down by parent hash from the
      // optimistic update, with `finalized` null. Any other failure stays one.
      if (e?.name !== 'Missing' || !e.lags) throw e;
      return this.#headOnly(reader, count);
    }
  }

  // The head with no finalized block of blocks1 to stop at (blocks1 lags): walked down by
  // parent hash from the optimistic update, `finalized` null.
  async #headOnly(reader, count) {
    const top = await this.#optimistic();
    if (!top) return { top: null, headers: [], reaches: false, finalized: null };
    const { headers } = await reader.tips(top, count, null);
    this.tipWalk = { reader, top, at: this.now(), headers };
    return { top: this.#topOut(top), headers: headers.map((h) => this.#headerOut(h)), reaches: false, finalized: null };
  }

  // The newest optimistic update the synced light client verifies, or null (none within
  // reach: the head publisher is behind or stopped).
  async #optimistic() {
    for (let i = 0; ; i++) {
      const client = this.trust.synced?.client;
      if (!client) return null;
      const top = await this.readers.head(this.e2s, this.src, client, { chainId: this.config.chain, owner: this.config.owners.head, now: this.now() });
      if (this.disposed) throw Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
      // A light client replaced during the read (a new epoch's sync) fails its checks as
      // if no record verified: read once more with the new one.
      if (top || i > 0 || this.trust.synced?.client === client) return top;
    }
  }

  // The window's first block while blocks1 lags (`e`): its origin may not be there either
  // (nothing published) or not be read: then the upload check's, else null. It only sets the
  // page's "previous" link and judges a link's block, so the page is not lost over it; a
  // chain disposed meanwhile is.
  async #lagFirst(e) {
    const first = await this.#firstBlock().catch(() => e.progress?.firstBlock ?? null);
    if (this.disposed) throw Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
    return first;
  }

  // `e` is blocks1's lag behind the light client (`lags`) and block `n` lies above what it
  // has published: a block only the head can show yet.
  #lagsBelow(e, n) {
    if (e?.name !== 'Missing' || !e.lags) return false;
    // No progress (a lag kept from an earlier verdict while the check fails): any block may
    // be one only the head shows, as on the home page, whose rows link here. The head is
    // tried; where it does not reach, the lag stays the reason.
    if (!e.progress) return true;
    const published = e.progress.published;
    return published === null || (typeof published === 'number' && n > published);
  }

  // The newest head block of a walk of the last few minutes, or null. Looser than the 15 s
  // `#headBlock` reuses a walk for: this only says a block page has a `next`, and following
  // it reads the head again (a reorg since then: the page says what it finds).
  #recentTip() {
    const w = this.tipWalk;
    if (!w || !this.headReader || w.reader !== this.headReader || this.now() - w.at >= 180) return null;
    return w.top.blockNumber;
  }

  #topOut(top) {
    return { slot: top.signatureSlot, attestedSlot: top.attestedSlot, blockNumber: top.blockNumber, participants: top.participants };
  }

  /**
   * A block above the newest finalized one, from the head (`headBlocks`): its tip header,
   * reached by parent hash from the newest optimistic update, and its body and receipts
   * checked against it. Not final: `{header, body, receipts, receiptsAnswer, top}`. Only its
   * files are kept, by its hash (`#tipBlock`), never the block for its number. Null when there is no head, or the walk does not reach `n` (a reorg, a record
   * not there).
   */
  async #headBlock(n) {
    const reader = this.headReader;
    if (!reader) return null;
    let walk = this.tipWalk;
    // A walk of the last slot or so that holds `n` is taken; else the head is read again.
    if (!(walk && walk.reader === reader && this.now() - walk.at < 15 && walk.headers.some((x) => x.number === n))) {
      const top = await this.#optimistic();
      if (!top || top.blockNumber === null || n > top.blockNumber) return null;
      // More than TIP_WALK_MAX below the head: blocks1 (or the light client) is that far
      // behind; the page waits for it to be published as finalized.
      if (top.blockNumber - n + 1 > TIP_WALK_MAX) {
        throw Object.assign(new Error(`block ${n} is above the newest finalized block shown and more than ${TIP_WALK_MAX} blocks below the head; it is shown once it is finalized and published`), { name: 'BelowHead' });
      }
      const { headers } = await reader.tips(top, top.blockNumber - n + 1, null);
      walk = { reader, top, at: this.now(), headers };
      this.tipWalk = walk;
    }
    const header = walk.headers.find((x) => x.number === n);
    if (!header) return null;
    const { body, receipts, receiptsAnswer } = await this.#tipBlock(reader, header);
    return { header, body, receipts, receiptsAnswer, top: this.#topOut(walk.top) };
  }

  // A head block's body and receipts, checked against its verified `header`, as `#block`
  // gives them (no receipts with `receipts` false). Kept by hash, as an address page's rows
  // ask for one block more than once.
  async #tipBlock(reader, header, { receipts = true } = {}) {
    const kept = this.tipFiles;
    let read = kept.get(header.hash);
    if (!read) {
      read = reader.body(header).then((body) => ({ header, body, receipts: null, receiptsAnswer: null, receiptsRead: null }));
      kept.set(header.hash, read);
      read.catch(() => kept.get(header.hash) === read && kept.delete(header.hash));
      while (kept.size > TIP_FILES) kept.delete(kept.keys().next().value);
    }
    const b = await read;
    return receipts ? this.#withReceipts(b, reader) : b;
  }

  /**
   * The address's appearances in the blocks past the finalized index (docs/address-index.md,
   * *Tip index*), all of them, newest first, as the head publisher claims them. `above`: the
   * index's last block, `addressEntries`' `indexTop`. `{entries, from, slot, participants,
   * roles}`: `entries` as there, but `state` `head` for a block not final yet, with `from` in
   * each past the one blocks1 verifies; `from` `{block, hash}` the newest block they reach, from which `verifyEntry` and
   * `movement` find an entry's block by parent hash, so that a reorg since does not make a
   * claim wrong; `signed` the newest signed head's block (null where its header names none), `slot`
   * and `participants` its signature's. `listed`: the role bits of the entries that will be
   * shown (their headers are read ahead, 25 rows' at a time, once one of them is checked). Null when the
   * release names no tip index or no head is within reach; `Missing` when the node returns no
   * index for the newest blocks; `TooFarBehind` when the finalized index ends too far below
   * them; `NoDataset` when the release names one that cannot be read.
   */
  async addressHead(address, above, listed = 0xff) {
    if (!this.config.addrTip || !above) return null;
    const { addrTip, headReader } = this;
    if (!addrTip) throw new NoDataset('this page has no reader or no publisher for their index');
    return this.#use(async ({ lc, head: b }) => {
      const top = await this.#optimistic();
      if (!top) return null;
      let hash = top.blockHash;
      let number = top.blockNumber; // null where the signed header names none
      let got;
      // A block whose index could not be built has no anchor: its parent's then.
      for (let i = 1; !got; i++) {
        try {
          got = await addrTip.entries(address, hash, { lastBlock: above.block, lastBlockHash: above.hash });
        } catch (e) {
          if (!e?.noAnchor || i === ANCHOR_TRIES) throw e;
          const { parentHash, number: n } = await headReader.tip(hash);
          hash = parentHash;
          number = n - 1;
        }
      }
      // The anchor states its number; `hash` is verified, so its header's holds.
      number ??= (await headReader.tip(hash)).number;
      if (got.block !== number) throw Object.assign(new Error(`the index of block ${number} says it is of block ${got.block}`), { name: 'VerifyError' });
      const from = { block: got.block, hash };
      // blocks1 can lag the light client: a block between the two is final, but reached from here.
      const trusted = b.trusted.number;
      const final = Math.max(trusted, lc.state.blockNumber ?? trusted);
      const entries = got.entries.map(({ block, slot, roles }) => ({ block, slot, roles, state: block > final ? 'head' : 'claim', ...(block > trusted ? { from } : {}) }));
      const rows = entries.filter((e) => e.roles & listed && e.from && got.block - e.block < TIP_WALK_MAX);
      if (rows.length && this.headReader === headReader) {
        const begun = new Set();
        const key = `${address}:${hash}`;
        this.ahead.delete(key); // renewed: the last to be let go
        this.ahead.set(key, (n) => {
          const i = Math.floor(rows.findIndex((e) => e.block === n) / READ_AHEAD);
          if (i < 0 || begun.has(i)) return;
          begun.add(i);
          this.#readAhead(headReader, got.pieces, rows[Math.min((i + 1) * READ_AHEAD, rows.length) - 1].block);
        });
        while (this.ahead.size > AHEAD_KEPT) this.ahead.delete(this.ahead.keys().next().value);
      }
      return { entries, from, roles: got.roles, signed: top.blockNumber, slot: top.signatureSlot, participants: top.participants };
    });
  }

  // Reads the tip headers down to block `n` ahead, each piece's from its last block on, at
  // once: the walk by parent hash then finds them kept (`keepTips`). A hint only.
  #readAhead(reader, pieces, n) {
    pieces.forEach(async ({ last, hash }, i) => {
      const stop = Math.max(n, (pieces[i + 1]?.last ?? n - 1) + 1);
      try {
        for (let at = last; at >= stop; at--) ({ parentHash: hash } = await reader.tip(hash));
      } catch {
        // The walk says what is wrong with it.
      }
    });
  }

  // The block of an entry of `addressHead`, as `#block` gives one: reached from the block its
  // index was read at, which that call verified.
  async #entryBlock(address, entry, options) {
    if (!entry.from) return this.#block(entry.block, options);
    const { block, hash } = entry.from;
    const reader = this.headReader;
    const count = block - entry.block + 1;
    if (!reader || count > TIP_WALK_MAX) throw Object.assign(new Error(`block ${entry.block} is too far below the head to be checked before it is in the archive of final blocks`), { name: 'BelowHead' });
    const key = `${address}:${hash}`;
    const ahead = this.ahead.get(key);
    if (ahead) {
      this.ahead.delete(key); // renewed: the last to be let go
      this.ahead.set(key, ahead);
      ahead(entry.block);
    }
    const { headers } = await reader.tips({ blockNumber: block, blockHash: hash }, count, null);
    const header = headers.find((x) => x.number === entry.block);
    if (!header) throw Object.assign(new Error(`block ${entry.block} is not in the archive of final blocks yet, and this node did not return the headers from the head down to it`), { name: 'Missing' });
    return this.#tipBlock(reader, header, options);
  }

  // A block's verified header and body, and its receipts unless `receipts` is false, from
  // the cache or the readers. Receipts are often the larger file, and an address page's row
  // needs them only for some roles (`verifyEntry`): they are read when first asked for.
  async #block(n, { receipts = true } = {}) {
    let b = this.blocks.get(n);
    if (b) {
      this.blocks.delete(n);
      this.blocks.set(n, b);
    } else {
      // Rows of one block on the address page ask for it at once: one read.
      let pending = this.blockReads.get(n);
      if (!pending) {
        pending = this.#readBlock(n);
        this.blockReads.set(n, pending);
        pending.then(
          () => this.blockReads.get(n) === pending && this.blockReads.delete(n),
          () => this.blockReads.get(n) === pending && this.blockReads.delete(n),
        );
      }
      b = await pending;
    }
    return receipts ? this.#withReceipts(b, this.blocks1 ?? b.reader) : b;
  }

  // `b` (`{header, body, receipts, receiptsAnswer, receiptsRead}`) with its receipts, read
  // once.
  async #withReceipts(b, reader) {
    if (!b.receiptsAnswer) {
      b.receiptsRead ??= reader.receipts(b.header, b.body).then(
        (r) => {
          b.receiptsAnswer = r;
          b.receipts = r.receipts;
        },
        (e) => {
          b.receiptsRead = null;
          throw e;
        },
      );
      await b.receiptsRead;
    }
    return b;
  }

  async #readBlock(n) {
    const read = async (head) => {
      const header = await this.#withSummaries(head, () => head.reader.header(n, head.trusted));
      const body = await head.reader.body(header);
      // The explorer's first block, for the page's links: the oldest segment's.
      const firstBlock = await this.#firstBlock();
      // `receipts`, `receiptsAnswer`: read by `#block` when asked for. `receipts()` answers
      // `{receipts, file}` (docs/wasm-readers.md, `Receipts`); addr1's `verify` takes the
      // whole answer. Any blocks1 reader reads them (the newest, on the source in use):
      // they are checked against the header.
      return { header, body, receipts: null, receiptsAnswer: null, receiptsRead: null, firstBlock, reader: head.reader };
    };
    const seg = this.#segmentFor(n);
    const b = seg ? await this.#useSegment(seg, read) : await this.#use(({ head }) => read(head));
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
      maxFeePerBlobGas: tx.maxFeePerBlobGas ?? null,
      blobVersionedHashes: tx.blobVersionedHashes ?? null,
      input: tx.input,
      status: receipt.status,
      gasUsed: receipt.gasUsed,
      cumulativeGasUsed: receipt.cumulativeGasUsed,
      accessList: tx.accessList ?? null,
      effectiveGasPrice: receipt.effectiveGasPrice,
      contractAddress: this.#addr(receipt.contractAddress),
      chainId: tx.chainId ?? null, // null: a legacy one signed for no chain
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
    let b;
    try {
      b = await this.#block(n);
    } catch (e) {
      // Above the newest finalized block: from the head, if one is within reach. So too while
      // blocks1 lags the light client (`lags`, no finalized block of it): the home page
      // links the head blocks it shows then.
      const above = e?.name === 'OutOfWindow' && this.head?.trusted.number < n;
      const lagging = this.#lagsBelow(e, n);
      if (!this.headReader || !(above || lagging)) throw e;
      // While blocks1 lags, a head that does not reach `n`, or cannot be read, leaves the lag
      // as the reason.
      const t = await this.#headBlock(n).catch((err) => (lagging && err?.name !== 'Replaced' ? null : Promise.reject(err)));
      // A chain disposed meanwhile fails the head's reads in any way: said as `Replaced`.
      if (this.disposed) throw Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
      if (!t) throw e;
      // While blocks1 lags, its origin may not be there either (nothing published): the
      // upload check's first block, else none (the page then offers "previous").
      const firstBlock = lagging ? await this.#lagFirst(e) : await this.#firstBlock();
      b = { ...t, firstBlock };
    }
    const { header, body, receipts, firstBlock } = b;
    return {
      header: this.#headerOut(header),
      firstBlock,
      // A head block: signed by the sync committee, not final (its page says so).
      unfinal: b.top ?? null,
      newest: b.top ? b.top.blockNumber : this.head?.reader === this.blocks1 ? Math.max(this.head.trusted.number, this.#recentTip() ?? 0) : null,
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
   * looked up through tx1, and `NotYet` (to retry) if tx1 does not find it either; while
   * blocks1 lags the light client (`Missing` with `lags`), that lag is thrown instead. Any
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
        const lagging = this.#lagsBelow(e, hint.block);
        if (e?.name !== 'OutOfWindow' && !lagging) throw e;
        // A head block (not final): the transaction at the position, checked against it.
        // While blocks1 lags, a head that cannot show the block leaves the lag as the reason.
        const t = this.headReader && (lagging || this.head?.trusted.number < hint.block) ? await this.#headBlock(hint.block).catch((err) => ((lagging && err?.name !== 'Replaced') || err?.name === 'BelowHead' ? null : Promise.reject(err))) : null;
        if (this.disposed) throw Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
        const tx = t?.body.transactions[hint.index];
        if (tx && tx.hash === hash) return { tx: this.#txOut(tx, t.receipts[hint.index]), header: this.#headerOut(t.header), hintWrong, unfinal: t.top };
        const firstBlock = lagging ? await this.#lagFirst(e) : await this.#firstBlock();
        if ((firstBlock !== null && hint.block < firstBlock) || this.head?.ended) hintWrong = true;
        // While blocks1 lags the hint is not called newer than what is verified: the lag is
        // the reason (without tx1 at once; with it, if its lookup does not find the hash).
        else if (lagging) {
          if (!this.tx1) throw e;
          notYet = e;
        } else notYet = Object.assign(new Error(`Block ${hint.block} is newer than the newest block verified yet: try again in a few minutes`), { name: 'NotYet' });
      }
    }
    if (!this.tx1) {
      if (notYet) throw notYet;
      if (hintWrong) throw new NoDataset('The link named a block and position that do not hold this transaction, and tx1 is not published for this release yet, so it cannot be looked up by its hash');
      throw new NoDataset('tx1 is not published for this release yet, so a transaction is found only from a link that names its block');
    }
    const segs = [...this.segs.tx1].reverse(); // newest first
    return this.#use(async ({ lc, head: b }) => {
      const unverified = [];
      const outside = [];
      const asked = []; // the older indexes being asked how far they go by now
      let window = null;
      const first = await this.#firstBlock();
      const add = (list, c) => list.some((x) => x.block === c.block && x.position === c.position) || list.push(c);
      const look = async (seg) => {
        const head = await this.#indexHead(seg, lc, b);
        // Or have just answered: `head` is the one from before.
        if (seg.index?.reading || seg.index?.head !== head) asked.push({ seg, read: seg.index?.reading, covered: head.lastBlock });
        window = { firstBlock: Math.min(window?.firstBlock ?? Infinity, head.firstBlock), lastBlock: window?.lastBlock ?? head.lastBlock };
        // Its last block's time where it is the light client's block (null: not known here).
        window.lastTimestamp = window.lastBlock === lc.state.blockNumber ? this.#slotTime(lc.state.finalizedSlot) : null;
        const r = await this.#withSummaries(b, () => seg.reader.find(hash, head, b.reader, b.trusted));
        if (r?.tx) {
          const { receipts } = await b.reader.receipts(r.header, r.body);
          if (hint && r.header.number !== hint.block) hintWrong = true; // found elsewhere
          return { tx: this.#txOut(r.tx, receipts[r.position]), header: this.#headerOut(r.header), hintWrong };
        }
        for (const c of r?.unverified ?? []) add(unverified, c);
        // Below the newest blocks1 segment: an older segment verifies it (`#block`).
        for (const c of r?.outside ?? []) {
          if (c.block < first) {
            add(outside, c);
            continue;
          }
          const blk = await this.#block(c.block);
          const t = blk.body.transactions[c.position];
          if (t?.hash !== hash) continue;
          if (hint && c.block !== hint.block) hintWrong = true;
          return { tx: this.#txOut(t, blk.receipts[c.position]), header: this.#headerOut(blk.header), hintWrong };
        }
        return null;
      };
      for (const seg of segs) {
        const found = await look(seg);
        if (found) return found;
      }
      // In nothing they covered before: once more in those that cover more by now.
      for (const { seg, read, covered } of asked.splice(0)) {
        await read;
        const found = seg.index?.head.lastBlock === covered ? null : await look(seg);
        if (found) return found;
      }
      if (unverified.length || outside.length) return { unverified, outside, window, hintWrong };
      if (notYet) throw notYet;
      return { missing: true, window, hintWrong };
    });
  }

  // A tx1 or addr1 segment's head (docs/wasm-readers.md, `head(n)`): for the newest, the
  // trusted block of an ended window and after Gloas, else the light client's finalized
  // block, once per epoch; for an older segment, its last block, once for the reader's life if
  // its index covers it all, else (one still being uploaded) once per epoch too, or a
  // minute after a read that failed, but off the reads' path: that search is long while
  // nothing new is there, and the head held meanwhile still holds.
  async #indexHead(seg, lc, b) {
    const list = this.segs.tx1.includes(seg) ? this.segs.tx1 : this.segs.addr1;
    const newest = seg === list.at(-1);
    // The light client's epoch for an older one: an ended window's head keeps its own.
    const { epoch } = newest ? b : lc;
    if (seg.index && ((!newest && !(seg.index.head.lastBlock < seg.last)) || seg.index.epoch === epoch)) return seg.index.head;
    const F = lc.state.blockNumber;
    const n = !newest && seg.last !== null ? seg.last : b.ended || F === null ? b.trusted.number : F;
    const { reader } = seg;
    if (!newest && seg.index) {
      const held = seg.index;
      if (!held.reading && !(held.until > this.now())) {
        held.reading = reader.head(n).then(
          (head) => this.#keepIndex(seg, epoch, head),
          (e) => {
            held.reading = null;
            held.until = this.now() + 60; // asked again after that
            // A bad record: the next read asks itself, and says so.
            if (e?.name === 'VerifyError' && seg.index === held) seg.index = null;
          },
        );
      }
      return held.head;
    }
    const head = await reader.head(n);
    if (newest) seg.index = { epoch, head };
    else this.#keepIndex(seg, epoch, head);
    return head;
  }

  // Before a read that a gap would fail (`logs`): waits for how far the older address indexes
  // go by now, but only those whose blocks not covered yet are among `from` to `to`, and none
  // for a range that starts before addr1. An epoch that turns after this can still refuse
  // blocks covered since: the next try has them.
  async #askIndexes(from, to) {
    if (from < (this.segs.addr1[0]?.first ?? 0)) return;
    const partly = () => this.segs.addr1.filter((seg) => seg.last !== null && seg.index && seg.index.head.lastBlock < Math.min(seg.last, to) && seg.last >= from);
    if (!partly().length) return;
    // Picked again once the head is there: the node may have changed meanwhile.
    await this.#use(({ lc, head }) => Promise.all(partly().map(async (seg) => {
      await this.#indexHead(seg, lc, head);
      await seg.index?.reading;
    })));
  }

  // Keeps an older segment's index head, unless one that covers more was kept meanwhile.
  #keepIndex(seg, epoch, head) {
    if (!(seg.index?.head.lastBlock > head.lastBlock)) seg.index = { epoch, head };
    else seg.index = { epoch, head: seg.index.head };
  }

  /**
   * The address page, step 1 (docs/explorer-app-plan.md, *Address*): the address's
   * appearances, newest first, as addr1's claims, at once. Each is marked against what
   * blocks1 can verify: `claim` (`verifyEntry` checks it), `above` (newer than the trusted
   * block: a later visit verifies it) or `outside` (before blocks1's first block: never
   * verified here). `{entries, more, indexFirst, indexRoles, indexLast, gaps, unread,
   * blocksFirst, trustedNumber, finalNumber, indexEnd, lcStale}`; `indexRoles` the role bits the index detects, `indexLast` the newest
   * block it covers for this page, each null when no segment was read; `gaps` the blocks,
   * `{first, last}`, on this page that no index covers: at an end of a segment
   * whose index does not hold all of it, or between two segments. `unread` the blocks,
   * `{first, last}`, of the older segments whose index the node did not return, or null: the
   * history goes on there, but not in this answer, and another try or node may have it.
   * `finalNumber`: the light client's finalized block, which blocks1 can lag behind
   * (`trustedNumber` where its header names no number). `indexEnd`: the block the index
   * ends at for good: the last whole unit of 64 blocks up to the end its segment names, or
   * the ended window's (the rest is in no index), else null. `lcStale`: a newer finalized block could
   * not be verified.
   * `since`: segments that end before that block are not read.
   */
  async addressEntries(address, { before = null, since = null, limit = 25 } = {}) {
    if (!this.addr1) throw new NoDataset('addr1 is not published for this release yet, so addresses cannot be looked up');
    const segs = [...this.segs.addr1].reverse(); // newest first: the history runs back through them
    return this.#use(async ({ lc, head: b }) => {
      const found = [];
      let more = false;
      let indexFirst = null;
      let indexRoles = null; // the roles every segment read detects
      let indexLast = null; // the newest block of the newest segment read
      let indexTop = null; // the newest index's last block, while it grows: `addressHead` goes on there
      let indexEnd = null; // the last block the newest segment's index can reach, once it ended
      const gaps = [];
      let unread = null; // from the older segment on that this node did not return
      for (let i = 0; i < segs.length && found.length < limit; i++) {
        const seg = segs[i];
        // A page that starts below this segment: none of its entries.
        if (before && seg.first !== null && (before.block < seg.first || (before.block === seg.first && before.slot === 0))) continue;
        const newer = segs[i - 1];
        if (newer && newer.first !== null && seg.last !== null && seg.last + 1 < newer.first) gaps.push({ first: seg.last + 1, last: newer.first - 1 });
        if (since !== null && seg.last !== null && seg.last < since) break;
        let head;
        try {
          head = await this.#indexHead(seg, lc, b);
        } catch (e) {
          // An older segment another node may have: the history ends above it here.
          if (i === 0 || e?.name !== 'Missing') throw e;
          // On this page: none of it newer than the page.
          unread = { first: this.segs.addr1[0].first, last: before ? Math.min(seg.last, before.slot ? before.block : before.block - 1) : seg.last };
          indexFirst ??= segs[i - 1].first;
          break;
        }
        indexLast ??= seg.last === null ? head.lastBlock : Math.min(head.lastBlock, seg.last);
        // An ended window holds no block after its last one, whatever end the segment names.
        const end = i === 0 && b.ended ? Math.min(seg.last ?? b.trusted.number, b.trusted.number) : seg.last;
        if (i === 0 && end === null && head.lastBlockHash) indexTop = { block: head.lastBlock, hash: head.lastBlockHash };
        if (i === 0) indexEnd = end === null ? null : end - ((end + 1) % 64);
        if (end !== null && head.lastBlock < end) gaps.push({ first: head.lastBlock + 1, last: end });
        if (seg.first !== null && head.firstBlock > seg.first) gaps.push({ first: seg.first, last: head.firstBlock - 1 });
        // `before` in a newer segment: this one from its newest entry.
        // An index may reach above its segment too, where a newer one is preferred: from there.
        const from = before && (seg.last === null || before.block <= seg.last) ? before
          : seg.last !== null && head.lastBlock > seg.last ? { block: seg.last + 1, slot: 0 } : null;
        // Below what this segment's index covers: nothing of it on this page.
        if (from && from.block < head.firstBlock) {
          indexFirst = head.firstBlock;
          continue;
        }
        let r;
        try {
          r = await seg.reader.entries(address, head, { before: from, limit: limit - found.length });
        } catch (e) {
          // What the newer segments gave first: the next page starts in this one, and fails there.
          if (!found.length || e?.name !== 'Missing') throw e;
          more = true;
          break;
        }
        // An index may reach below its segment (config.mjs, catalog.mjs): from there on the
        // next segment answers.
        const own = r.entries.filter((e) => seg.first === null || e.block >= seg.first);
        const rest = r.more && own.length === r.entries.length;
        found.push(...own);
        if (Number.isInteger(r.roles)) indexRoles = (indexRoles ?? 0xff) & r.roles;
        indexFirst = r.firstBlock;
        if (rest || (found.length >= limit && i < segs.length - 1)) more = true;
        if (rest) break;
      }
      if (!unread) indexFirst = this.segs.addr1[0].first ?? indexFirst;
      else more = false;
      const firstBlock = await this.#firstBlock();
      const top = b.trusted.number;
      const r = { entries: found, more };
      return {
        entries: r.entries.map((e) => ({
          block: e.block,
          slot: e.slot,
          roles: e.roles,
          state: e.block > top ? 'above' : e.block < firstBlock ? 'outside' : 'claim',
        })),
        more: r.more,
        indexFirst,
        indexRoles,
        indexLast,
        gaps: joinGaps(gaps).filter((g) => (!before || g.first < before.block) && !(more && found.length && g.last < found.at(-1).block)),
        unread,
        blocksFirst: firstBlock,
        trustedNumber: top,
        finalNumber: lc.state.blockNumber ?? top,
        indexTop,
        indexEnd,
        lcStale: Boolean(lc.behind || lc.refreshError),
      };
    });
  }

  /**
   * The address page's account from state1 (docs/wasm-readers.md, *state1*): at the newest
   * block whose version is stored by the base's follower or one of `state1Versions`: near the
   * head (a ready record within 8 slots of it), else up to a day behind (`#versionSources`),
   * proved against that block's verified header, finalized or reached from the head by
   * parent hash; else at the base's block S, proved against S's verified header.
   * `{block, blockHash, timestamp, behind, account, head}` (`timestamp` the block's; `behind`
   * how far the block is behind the head, in seconds, only for a version; `account` `{nonce, balance}` as bigints, or null:
   * proved absent; `head` true for a block above the newest finalized one), `{block,
   * outside: true}` for an address the base does not hold (a part, at S), or null when the
   * release names no state1. Each answer names the `owner` of the base or
   * the version it was read from (`#readBases`).
   */
  async balance(address, retried = 0) {
    const bases = this.state1;
    if (!bases.length) return null;
    // A replaced chain hands the read on (the worker reads again on the new one); a new
    // source of this chain meanwhile (its readers closed): read again with its bases, at
    // most three times.
    const replaced = () => Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
    const swapped = () => retried < 3 && bases !== this.state1;
    // Still another source after three reads: no answer of the old one is shown, an error
    // of it neither.
    const stale = () => Object.assign(new Error('the node changed during the read: try again'), { name: 'Swapped' });
    let r;
    try {
      r = await this.#readBases(bases, address);
    } catch (e) {
      if (this.disposed) throw replaced();
      if (swapped()) return this.balance(address, retried + 1);
      if (bases !== this.state1) throw stale();
      throw e;
    }
    if (this.disposed) throw replaced();
    if (swapped()) return this.balance(address, retried + 1);
    if (bases !== this.state1) throw stale();
    return r;
  }

  // Reads the address from the first base, in the config's order, that holds its key and
  // that this node has (`#hasBase`); else from the last, which answers (`outside` for a key
  // it does not hold, `Missing` for a base not there). A base before the last whose read
  // fails, a record that does not verify or a wrong config (`NoParts`) included, hands the
  // read on to the next (and says so in the console). When the
  // last base does not hold the address, that first failure is thrown: an error to retry,
  // never "not in the state data" for an address a base this node has holds, and a wrong
  // record of a base is shown only for the addresses it alone holds. A base whose probe is
  // still under way (`pending`, the one asked at the start) is passed over when a later base
  // holds the address; it is asked after all before the read ends in "outside" or in an
  // error (the last base not holding the address, or the last base's read failing). A base whose probe
  // failed once (`unsure`) counts as such a failure; one whose probe failed twice in a row
  // counts as not there (`#askBase`), so a node that never answers for it does not turn
  // every address outside the last base into an error.
  async #readBases(bases, address) {
    const gone = () => bases !== this.state1 || this.disposed;
    let failed = null;
    const skipped = [];
    for (const b of bases.slice(0, -1)) {
      if (!b.reader.covers(address)) continue;
      // A new source or light client meanwhile: `balance` reads again with its bases.
      if (gone()) throw Object.assign(new Error('the source was replaced'), { name: 'Swapped' });
      try {
        // A probe still under way (the one asked at the start) is not waited for when a later
        // base holds the address: that base answers now, and the next read knows.
        if (b.pending && !b.unsure && bases.slice(bases.indexOf(b) + 1).some((n) => n.reader.covers(address))) {
          skipped.push(b);
          continue;
        }
        if (!(await this.#hasBase(b))) {
          // Not known, rather than not there: an answer of `outside` is no answer for it.
          if (b.unsure) failed ??= Object.assign(new Error(`the node did not answer whether it has state1 base ${b.owner}: try again shortly`), { name: 'NodeError' });
          continue;
        }
        if (gone()) throw Object.assign(new Error('the source was replaced'), { name: 'Swapped' });
        return await this.#balance(b, address);
      } catch (e) {
        if (e?.name === 'Replaced' || e?.name === 'Swapped' || this.disposed) throw e;
        console.warn(`state1 base ${b.owner}${b.nibble === null ? '' : ` nibble ${b.nibble}`}: ${e?.message ?? e}; the next base answers`);
        failed ??= e;
      }
    }
    const last = bases.at(-1);
    // A base passed over while its probe ran answers before an error or "outside".
    const passedOver = async () => {
      for (const b of skipped) {
        try {
          if (!(await this.#hasBase(b))) {
            if (b.unsure) failed ??= Object.assign(new Error(`the node did not answer whether it has state1 base ${b.owner}: try again shortly`), { name: 'NodeError' });
            continue;
          }
          if (gone()) throw Object.assign(new Error('the source was replaced'), { name: 'Swapped' });
          return await this.#balance(b, address);
        } catch (e) {
          if (e?.name === 'Replaced' || e?.name === 'Swapped' || this.disposed) throw e;
          console.warn(`state1 base ${b.owner}${b.nibble === null ? '' : ` nibble ${b.nibble}`}: ${e?.message ?? e}`);
          failed ??= e;
        }
      }
      return null;
    };
    if (!last.reader.covers(address)) {
      const r = await passedOver();
      if (r) return r;
      if (failed) throw failed;
      return this.#balance(last, address);
    }
    try {
      return await this.#balance(last, address);
    } catch (e) {
      if (!skipped.length || e?.name === 'Replaced' || e?.name === 'Swapped' || this.disposed) throw e;
      const r = await passedOver();
      if (r) return r;
      throw e;
    }
  }

  /**
   * The first whole base (no nibble), in the config's order, that this node has: its reader
   * and owner, `{reader, owner, base}` (`base` its entry in `state1`), or null. For reads that need every account of a base.
   */
  async wholeBase() {
    const bases = this.state1;
    for (const b of bases) {
      if (b.nibble !== null) continue;
      if (b === bases.at(-1) || (await this.#hasBase(b))) return bases === this.state1 && !this.disposed ? { reader: b.reader, owner: b.owner, base: b } : null;
    }
    return null;
  }

  // Whether this node has base `b`, as a promise that never rejects: its origin record read
  // from the node, past the cache (`probeSource`), once. Not there (`Missing`) is remembered
  // for 10 minutes; a probe that failed otherwise (a timeout, a gateway's 502) for a minute,
  // the base left out meanwhile (unsure after the first such failure, not there after the
  // second in a row). Once that time is up the node is asked again in the background, and
  // the page goes on without the base.
  #hasBase(b) {
    if (b.there === false) {
      if (b.notUntil <= this.now()) {
        b.notUntil = this.now() + 60;
        this.#askBase(b);
      }
      return Promise.resolve(false);
    }
    return b.there ?? this.#askBase(b);
  }

  #askBase(b) {
    const background = b.there === false;
    const probes = this.probeSource;
    const asked = (async () => {
      let probe = null;
      let there;
      let wait = 0;
      try {
        probe = new this.readers.State1(this.e2s, probes, { chainId: this.config.chain, owner: b.owner, nibble: b.nibble });
        await (probe.origin ? probe.origin() : probe.base());
        there = true;
      } catch (e) {
        there = false;
        wait = e?.name === 'Missing' ? 600 : 60;
      } finally {
        probe?.close?.();
      }
      // An answer for a source no longer in use, or overtaken by a newer ask, is dropped.
      if (probes === this.probeSource && (b.there === asked || (background && b.there === false))) {
        // Unsure (not known whether the node has it) only after a first failed probe: a
        // node that keeps failing so (a retrieval that times out for a chunk it does not
        // have) counts as not having the base, and its addresses as outside.
        b.fails = there || wait === 600 ? 0 : (b.fails ?? 0) + 1;
        b.unsure = b.fails === 1;
        if (there) b.there = Promise.resolve(true);
        else {
          b.there = false;
          b.notUntil = this.now() + wait;
        }
      }
      return there;
    })();
    if (!background) b.there = asked;
    if (background) return asked;
    b.pending = asked;
    asked.finally(() => {
      if (b.pending === asked) b.pending = null;
    });
    return asked;
  }

  /**
   * ERC-20 balances of `holder` (tokens.mjs, `balances`) at the newest block with a stored
   * version, as `balance` reads the account, when that version publishes storage; else at
   * state1's base block. From local eth_calls in the browser's EVM over state proved against
   * that block's verified header, from the first whole base this
   * node has (`wholeBase`: a part cannot run a call). `{block, blockHash, timestamp, head,
   * atBase, owner, tokens}`: `head` for a block not final yet, `atBase` null, or why
   * the base's block: `Asked` (`current` false), `NoVersion` (none within reach),
   * `NoStorage` (the version publishes accounts only), `Missing` or `VerifyError` (the first
   * token's state). A token whose state that version does not give is read at the base,
   * `older` its `{block, timestamp, why}`; when the first one's is not given, the whole list is.
   * `{noWholeBase: true}` when the node has none of the release's whole bases, or null when
   * the release names no state1 or this build reads none; a build without the
   * EVM throws `NoEvm`. The EVM module loads on the first call; a second token at the same
   * block reuses what the first read (`#inWorld`).
   */
  async tokenBalances(holder, tokens, { current = true } = {}) {
    const list = (some) => async (world, read, stop) => ({ tokens: await balances(world, read, holder, some, stop, (e) => nodeFailure(e) && e.name !== 'TimeoutError') });
    return this.#onWholeBase(async (state, bases, b) => {
      const atBase = async (some, why) => ({ ...(await this.#inWorld(state, bases, list(some))), head: false, atBase: why });
      if (!current) return atBase(tokens, 'Asked');
      if (b.noStorageUntil > this.now()) return atBase(tokens, 'NoStorage');
      const v = tokens.length ? await this.#versionHeader(b) : null;
      if (!v) return atBase(tokens, 'NoVersion');
      // A record that does not verify is never dropped unsaid (docs/wasm-readers.md, *Errors*).
      const said = (t, block = v.header.number) => {
        if (t.unread === 'VerifyError') console.warn(`token ${t.address} at block ${block}: ${t.error}`);
      };
      let r;
      try {
        // The first token alone: a version whose state this node does not have, or that
        // does not verify, costs one token's reads, not the list's.
        r = await this.#inWorld(state, bases, list(tokens.slice(0, 1)), v.header);
        if (r.tokens[0].unread) {
          said(r.tokens[0]);
          return atBase(tokens, r.tokens[0].unread);
        }
        if (tokens.length > 1) r.tokens.push(...(await this.#inWorld(state, bases, list(tokens.slice(1)), v.header)).tokens);
      } catch (e) {
        // The follower publishes accounts only: not tried again for a minute.
        if (e?.name !== 'NoStorage') throw e;
        b.noStorageUntil = this.now() + 60;
        return atBase(tokens, 'NoStorage');
      }
      const unread = r.tokens.flatMap((t, i) => (t.unread ? [i] : []));
      if (unread.length) {
        for (const i of unread) said(r.tokens[i]);
        // Those from the base, each with its block; a base not read leaves them as they are.
        try {
          const old = await atBase(unread.map((i) => tokens[i]), 'Unread');
          old.tokens.forEach((t, k) => {
            said(t, old.block);
            if (!t.error) r.tokens[unread[k]] = { ...t, older: { block: old.block, timestamp: old.timestamp, why: r.tokens[unread[k]].unread } };
          });
        } catch (e) {
          if (this.disposed || bases !== this.state1 || notTheToken(e)) throw e;
          console.warn(`the base's token balances: ${e.message}`);
        }
      }
      return { ...r, head: v.head, atBase: null };
    });
  }

  /**
   * An ENS lookup at state1's base block (docs/explorer-app.md, *ENS names*), run in the
   * browser's EVM as the token balances are (`tokenBalances`): `{name}`, a normalized
   * name (ens.mjs), for its address record, or `{address}` for its primary name, with the
   * forward check. `{block, blockHash, owner, status, …}`, `status` and the rest as
   * evm.mjs's `World.ensAddress` and `World.ensName` give them; `{noWholeBase: true}` and
   * null as `tokenBalances`. Every account, slot and code the lookup reads is proved
   * against the base block's state root. `stateAt` and `atBase` as for `call`.
   */
  async ens(lookup, { atBase = false } = {}) {
    if (typeof lookup?.name !== 'string' && typeof lookup?.address !== 'string') throw new TypeError('an ENS lookup is {name} or {address}');
    const at = atBase ? (...a) => this.#inWorld(...a) : (...a) => this.#inState(...a);
    return this.#onWholeBase((state, bases) => at(state, bases, async (world, read, stop) => {
      const one = this.#ensReader(read, stop);
      const r = typeof lookup.name === 'string' ? await world.ensAddress(lookup.name, one()) : await world.ensName(lookup.address, one());
      one.check();
      // An address in the form the page shows (EIP-55), as every other address it gets.
      return r.address ? { ...r, address: this.#addr(r.address) } : r;
    }));
  }

  /**
   * The name page's ENS records of `name` (normalized), at state1's base block, as `ens`
   * reads them: `{block, blockHash, owner, address, contenthash, texts}`, `address` the
   * address lookup's answer (as `ens` gives it), `contenthash` that record's (`{status,
   * contenthash}`), `texts` `[{key, status, text}]` for `ENS_TEXT_KEYS`. When the address
   * is off-chain or invalid, the name's other records are too: they are not read
   * (`contenthash` null, `texts` empty). One record that fails leaves the rest: it is
   * `{status: 'error', message, missing, outside}` (`missing`: state not on this node yet;
   * `outside`: outside the state data this explorer reads). A node's failure in one stops the others and keeps the
   * address: each record not read is `{status: 'error', node: true, message}`. A chain
   * replaced, a reader swapped or a module that trapped is thrown. `{noWholeBase: true}`
   * and null as `ens`.
   */
  async ensProfile(name) {
    if (typeof name !== 'string' || name === '') throw new TypeError('a name is a non-empty string');
    return this.#onWholeBase((state, bases) => this.#inState(state, bases, async (world, read, stop) => {
      const one = this.#ensReader(read, stop);
      const a = await world.ensAddress(name, one());
      one.check();
      const address = a.address ? { ...a, address: this.#addr(a.address) } : a;
      if (a.status !== 'done') return { address, contenthash: null, texts: [] };
      // Set by the first failure that is not a record's: the other reads stop at their next
      // round, rather than spend their budgets on a node that fails.
      let halted = false;
      let cause = null;
      const stopToo = () => stop() || halted;
      const each = this.#ensReader(read, stopToo);
      // A record's own failure (past its budget, a call that halts) is its own.
      const record = async (spec) => {
        try {
          const r = await world.ensRecord(name, spec, each());
          // A record that finished is kept, though another halted the rest meanwhile.
          one.check();
          return r;
        } catch (e) {
          // Not the record's: the node's, the chain's or the module's (`notARecords`).
          if (notARecords(e)) {
            if (!halted) cause = e;
            halted = true;
            throw e;
          }
          // State this node does not hold (yet), or outside the data read: that record's,
          // as a token's is in the token list (`missing`).
          return { status: 'error', message: e?.message ?? String(e), missing: e?.name === 'Missing', outside: e?.name === 'Outside' };
        }
      };
      // Side by side: they share the name's resolver, which the address lookup has read.
      // All of them end before this returns, so nothing runs in the world once it may be
      // closed (`#inWorld`).
      const settled = await Promise.allSettled([
        record({ kind: 'contenthash' }),
        ...ENS_TEXT_KEYS.map(async (key) => ({ key, ...(await record({ kind: 'text', key })) })),
      ]);
      // Every rejection came through `record`'s catch, which set `cause`. A node's failure
      // (`nodeFailure`) keeps the verified address: each record not read says so (`node:
      // true`). Anything else (a chain replaced, a reader swapped, a module that trapped)
      // is thrown, for `#onWholeBase` and the worker to read again.
      const rejected = settled.some((x) => x.status === 'rejected');
      if (rejected && (stop() || !nodeFailure(cause))) throw cause;
      const why = cause?.message ?? String(cause);
      const value = (x) => (x.status === 'fulfilled' ? x.value : { status: 'error', node: true, message: why });
      const contenthash = value(settled[0]);
      const texts = settled.slice(1).map((x, i) => (x.status === 'fulfilled' ? x.value : { key: ENS_TEXT_KEYS[i], ...value(x) }));
      return { address, contenthash, texts };
    }));
  }

  /**
   * An `eth_call` at state1's base block: `{block, blockHash, owner, status, output}`,
   * `status` `'done'` or `'reverted'` and `output` as evm.mjs's `World.call` gives them;
   * `{noWholeBase: true}` and null as `tokenBalances`. `from` (default the zero address),
   * `to` and `data` as `0x` hex. No ether is sent with it: the module takes no value. With
   * `stateAt` set it runs at that version, unless `atBase`: a version costs a reader many
   * more records, so an app may ask the base first what is worth reading there.
   */
  async call({ from, to, data }, { atBase = false } = {}) {
    const at = atBase ? (...a) => this.#inWorld(...a) : (...a) => this.#inState(...a);
    return this.#onWholeBase((state, bases) => at(state, bases, async (world, read, stop) => {
      const one = this.#ensReader(read, stop, { limit: CALL_READ_BUDGET, what: 'a call' });
      const r = await world.call(to, data, one(), { ...(from ? { from } : {}), rounds: CALL_ROUNDS });
      one.check();
      return r;
    }));
  }

  // The code of a contract that the base has, for a version, or null. Ethereum gives no way to
  // change it: since Cancun (EIP-6780) a contract is removed only in the transaction that
  // creates it. Only an account that delegates (EIP-7702) can change its code. The base's
  // proof costs 3 reads or so, a version's about 100. A base newer than block `n` says
  // nothing: the contract may have been created after it.
  async #lastingCode(whole, address, n) {
    try {
      const base = await whole.base();
      if (base.block > n) return null;
      const { code } = await whole.code(address, await this.#header(base.block));
      const delegates = code?.[0] === 0xef && code[1] === 0x01 && code[2] === 0x00;
      return code?.length && !delegates ? code : null;
    } catch (e) {
      if (e?.name === 'Replaced' || this.disposed) throw e;
      return null; // the version has it
    }
  }

  /**
   * One account at state1's base block, proved: `{block, blockHash, owner, account}`
   * (`account` null: proved absent), with `code` (`Uint8Array`) when asked for, or `value`,
   * the storage at `slot` (`0x` hex, 32 bytes), a bigint. At the version of `stateAt` when
   * one is set, as calls are, and never at a later one, as `balance` may give.
   * `{noWholeBase: true}` and null as `tokenBalances`.
   */
  async accountAtBase(address, { code = false, slot = null } = {}) {
    return this.#onWholeBase(async (whole) => {
      const at = await this.#atState();
      const base = at ? { block: at.header.number, blockHash: at.header.hash } : await whole.base();
      const header = at?.header ?? (await this.#header(base.block));
      const state = at?.reader ?? whole;
      if (at && code) {
        const kept = await this.#lastingCode(whole, address, at.header.number);
        if (kept) return { block: base.block, blockHash: base.blockHash, code: kept };
      }
      const r = slot !== null ? await state.storage(address, [slot], header) : code ? await state.code(address, header) : await state.account(address, header);
      if (r.outside) throw Object.assign(new Error(`the state data this explorer reads does not hold ${address}`), { name: 'Outside' });
      return {
        block: base.block,
        blockHash: base.blockHash,
        account: r.account,
        ...(code ? { code: r.code ?? new Uint8Array(0) } : {}),
        ...(slot !== null ? { value: r.slots?.get(slot) ?? 0n } : {}),
      };
    });
  }

  /**
   * The block every state read of a whole base answers at: `{block, blockHash, owner,
   * timestamp, firstBlock}`, its header verified; `firstBlock` the explorer's first block,
   * where its history starts. `{noWholeBase: true}` and null as `tokenBalances`. With
   * `stateAt` set it is that version's block, unless `atBase`.
   */
  async baseBlock({ atBase = false } = {}) {
    return this.#onWholeBase(async (state) => {
      const at = atBase ? null : await this.#atState();
      if (at) return { block: at.header.number, blockHash: at.header.hash, timestamp: at.header.timestamp, firstBlock: await this.#firstBlock() };
      const base = await state.base();
      const header = await this.#header(base.block);
      // The origin record is only its publisher's word until the header says the same.
      if (header.hash.toLowerCase() !== base.blockHash.toLowerCase()) {
        state.close(); // opened again the next time: from the cache, if it kept the record
        throw Object.assign(new Error(`state1's base names another block ${base.block} than the verified one`), { name: 'VerifyError' });
      }
      return { block: base.block, blockHash: header.hash, timestamp: header.timestamp, firstBlock: await this.#firstBlock() };
    });
  }

  /**
   * Settles `stateAt`: the newest version that `probes` can be read at (`newestState`), or
   * without `probes` the base. A version settled before stays unless a newer one is found, so
   * an app's state never goes back unasked. As `baseBlock`, with `base` (the base's `{block,
   * timestamp}`), `atBase`: null at a version, else why the base, `{name, message}`, and
   * `kept`: where the version of before stays, why there is no newer one, else null. Searches
   * run one after the other; the base is settled at once, whatever is still searched. `call`
   * is the call's number (`calls`): one overtaken by a later one settles nothing any more.
   */
  settleState(probes = [], slots, call = ++this.calls.count) {
    const before = this.settling;
    const run = probes.length ? Promise.resolve(before).then(() => this.#settle(probes, slots, call)) : this.#settleBase(call);
    this.settling = Promise.allSettled([before, run]);
    return run;
  }

  // Whether `call` may settle the state: no later one has.
  #isLast(call) {
    if (call < this.calls.done) return false;
    this.calls.done = call;
    return true;
  }

  async #settleBase(call) {
    const found = await this.baseBlock({ atBase: true });
    if (!found || found.noWholeBase) return found;
    if (this.#isLast(call)) this.stateAt = null;
    return this.#settledAt(found);
  }

  // The answer of `settleState`: where reads answer now, `why` not at a version.
  #settledAt(found, why = { name: 'Asked', message: 'asked for' }, kept = null) {
    const { block, blockHash, timestamp } = this.stateAt ?? found;
    return { ...found, block, blockHash, timestamp, base: { block: found.block, timestamp: found.timestamp }, atBase: this.stateAt ? null : why, kept };
  }

  async #settle(probes, slots, call) {
    const found = await this.baseBlock({ atBase: true });
    if (!found || found.noWholeBase) return found;
    // A base that caught up with the version of before takes its place.
    const last = this.stateAt?.block > found.block ? this.stateAt : null;
    const newest = await this.newestState(probes, slots, last);
    if (!newest || newest.noWholeBase) return newest;
    if (!this.#isLast(call)) return this.#settledAt(found);
    const { atBase, block, blockHash, timestamp, follower } = newest;
    if (last && atBase) return this.#settledAt(found, null, atBase);
    this.stateAt = atBase ? null : { block, blockHash, timestamp, follower };
    return this.#settledAt(found, atBase);
  }

  /**
   * The newest version that contract storage can be read at, for `stateAt`: `{block,
   * blockHash, timestamp, follower, atBase: null}`, `follower` the owner of its records, or
   * `{atBase: {name, message}}`, why there is none newer than the base. Its block is final
   * and the address index covers it (`newestLogBlock`), so no reorg takes it away and an app's
   * history reaches it. `probes`: addresses, of which the first that is there and has storage is read before
   * (`slots` of the first, else one), as a follower may publish accounts only (`NoStorage`),
   * or this node lack its records. The contract the app reads next costs nothing more; the
   * last has to be one with storage at any block. With `last` (as `stateAt`) only one newer
   * than it, or of the same block by another follower, if this node cannot read `last`'s.
   */
  async newestState(probes, slots = [], last = null) {
    if (!slots.length) slots = [`0x${'0'.repeat(64)}`];
    return this.#onWholeBase(async (state, bases, b) => {
      let atBase = { name: 'NoVersion', message: 'this node has no newer state' };
      const same = []; // the others that have the block of `last`
      if (typeof state.ready !== 'function') return { atBase };
      const base = await state.base();
      try {
        const { genesisTime, secondsPerSlot } = this.e2s.chain(this.config.chain);
        const top = await this.newestLogBlock();
        const slot = Math.floor((top.timestamp - genesisTime) / secondsPerSlot);
        for await (const { source, block } of this.#versionSources(b, slot, 'indexed')) {
          const n = Math.min(block, top.block);
          if (n <= base.block || n < last?.block) continue;
          if (n === last?.block) {
            if (source.owner !== last.follower) same.push(source);
            continue;
          }
          try {
            const header = await this.#header(n);
            await this.#probe(this.#kept(source, header), header, probes, slots);
            return { block: n, blockHash: header.hash, timestamp: header.timestamp, follower: source.owner, atBase: null };
          } catch (e) {
            if (e?.name === 'Replaced' || this.disposed) throw e;
            atBase = { name: e?.name ?? 'Error', message: String(e?.message ?? e) };
          }
        }
        if (same.length) {
          const header = await this.#header(last.block);
          // Asked of the node itself: the cache has what an earlier one served.
          const reader = new this.readers.State1(this.e2s, this.probeSource, { chainId: this.config.chain, owner: last.follower });
          const isThere = await this.#probe(atVersion(reader), header, probes, slots).then(() => true, () => false).finally(() => reader.close?.());
          for (const source of isThere ? [] : same) {
            try {
              await this.#probe(this.#kept(source, header), header, probes, slots);
              return { block: last.block, blockHash: header.hash, timestamp: header.timestamp, follower: source.owner, atBase: null };
            } catch (e) {
              if (e?.name === 'Replaced' || this.disposed) throw e;
            }
          }
        }
      } catch (e) {
        if (e?.name === 'Replaced' || this.disposed) throw e;
        atBase = { name: e?.name ?? 'Error', message: String(e?.message ?? e) };
      }
      return { atBase };
    });
  }

  // Reads the first of `probes` that is a contract with storage (`newestState`), or throws.
  async #probe(state, header, probes, slots) {
    for (const [i, probe] of probes.entries()) {
      const { account } = await state.storage(probe, i ? slots.slice(0, 1) : slots, header);
      if (account && account.codeHash !== EMPTY_CODE && account.storageRoot.toLowerCase() !== EMPTY_ROOT) return;
    }
    throw new Error(`no contract with storage to read at block ${header.number}`);
  }

  // The version all state is read at, `{reader, header}`, or null for the base: `stateAt`,
  // `{block, blockHash, follower}` of `newestState`, which the app sets. Never the base
  // instead: a read of it that fails is an error.
  async #atState() {
    const at = this.stateAt;
    if (!at) return null;
    let source = [...this.state1, ...this.versions].find((s) => s.nibble === null && s.owner === at.follower);
    // The catalog may name others by now. The app's state stays where it is: what this
    // follower wrote is proved against the block's header, whoever is named.
    if (!source && this.settled?.owner !== at.follower) {
      this.settled?.reader.close?.();
      this.settled = { owner: at.follower, nibble: null, reader: new this.readers.State1(this.e2s, this.src, { chainId: this.config.chain, owner: at.follower }) };
    }
    source ??= this.settled;
    const header = await this.#header(at.block);
    if (header.hash.toLowerCase() !== at.blockHash.toLowerCase()) throw Object.assign(new Error(`block ${at.block} is another one than the state was read at`), { name: 'VerifyError' });
    return { reader: this.#kept(source, header), header };
  }

  // `atVersion` of `source` for the one block of `header`, which keeps what it proved: each read at a
  // version checks a hundred signatures or so, also from the cache. Two at a time: the state's
  // own stays while a newer one is looked for.
  #kept(source, header) {
    const kept = this.keptStates;
    const had = kept.find((k) => k.source === source && k.hash === header.hash);
    if (had) return had.reader;
    const state = atVersion(source.reader);
    const accounts = new Map();
    const codes = new Map();
    const slots = new Map();
    const once = (map, key, read) => {
      if (!map.has(key)) {
        const p = read();
        map.set(key, p);
        p.catch(() => map.get(key) === p && map.delete(key));
        if (map.size > STATE_KEPT) map.delete(map.keys().next().value);
      }
      return map.get(key);
    };
    const reader = {
      account: (a, h) => {
        const alone = () => once(accounts, a.toLowerCase(), () => state.account(a, h));
        // The code may be missing where the account is there.
        return codes.get(a.toLowerCase())?.catch(alone) ?? alone();
      },
      code: (a, h) => once(codes, a.toLowerCase(), () => state.code(a, h)),
      storage: async (a, asked, h) => {
        // As asked for: the answer names each slot the way it was asked.
        const key = (slot) => `${a.toLowerCase()}:${slot}`;
        const need = asked.filter((slot) => !slots.has(key(slot)));
        const had = new Map(asked.map((slot) => [slot, slots.get(key(slot))]));
        if (need.length) {
          const read = state.storage(a, need, h);
          for (const slot of need) had.set(slot, once(slots, key(slot), () => read));
        }
        const found = await Promise.all(asked.map((slot) => had.get(slot)));
        const values = asked.flatMap((slot, i) => (found[i].slots?.has(slot) ? [[slot, found[i].slots.get(slot)]] : []));
        return { ...found[0], slots: new Map(values) };
      },
    };
    if (kept.length > 1) {
      const own = kept.findIndex((k) => k.source.owner === this.stateAt?.follower && k.hash === this.stateAt.blockHash);
      kept.splice(own === 0 ? 1 : 0, 1);
    }
    kept.push({ source, hash: header.hash, reader });
    return reader;
  }

  // `#inWorld` at the block of `#atState`.
  async #inState(state, bases, use) {
    const at = await this.#atState();
    return at ? this.#inWorld(at.reader, bases, use, at.header) : this.#inWorld(state, bases, use);
  }

  /**
   * `balance`, with `unchanged`: whether the account's whole storage and its code are, at
   * that block, what they are at block `since`, the one state reads answer at (`baseBlock`:
   * the base's, or `stateAt`'s). Both storage roots and code hashes are proved, so every
   * slot read there (`call`, `accountAtBase`, but not with `atBase` when `stateAt` is set)
   * is then also right at the newer block. Never older than `stateAt`. It says nothing of other contracts: not of a token's balances, nor of
   * the code a proxy points to. False when either account is not there.
   */
  async newestAccount(address) {
    const newest = await this.balance(address);
    const at = this.stateAt;
    const isOlder = newest?.block < at?.block; // `balance` had to read the base
    if (!newest?.account && !isOlder) return newest && { ...newest, unchanged: false };
    const read = await this.accountAtBase(address);
    if (isOlder && read?.block === at.block) {
      return { owner: at.follower, block: at.block, blockHash: at.blockHash, timestamp: at.timestamp, behind: Math.max(0, Math.floor(this.now()) - at.timestamp), head: false, account: accountOut(read.account), unchanged: Boolean(read.account), since: at.block };
    }
    if (!newest.account) return { ...newest, unchanged: false };
    const base = read?.account;
    const unchanged = Boolean(base) && base.storageRoot === newest.account.storageRoot && base.codeHash === newest.account.codeHash;
    return { ...newest, unchanged, since: read?.block ?? null };
  }

  /**
   * The newest block `logs` reads up to: the newest one that is both verified and covered by
   * the address index, `{block, blockHash, timestamp}`. Later than the state's block.
   */
  async newestLogBlock() {
    if (!this.addr1) throw new NoDataset('addr1 is not published for this release yet, so logs cannot be looked up');
    const n = await this.#use(async ({ lc, head }) => Math.min((await this.#indexHead(this.segs.addr1.at(-1), lc, head)).lastBlock, head.trusted.number, this.segs.addr1.at(-1).last ?? Infinity));
    const header = await this.#header(n);
    return { block: n, blockHash: header.hash, timestamp: header.timestamp };
  }

  /**
   * The transaction at position `index` of block `number`, both as `addressEntries` names them
   * (an entry's `block`, and its `slot` less one): `{tx, header}`, all of it from the
   * block's verified header, body and receipts. `Missing` when this node does not have them.
   */
  async txAt({ number, index }) {
    const kept = this.blocks.get(number);
    if (kept?.receipts && Number.isInteger(index)) {
      const tx = kept.body.transactions[index];
      if (tx) return { tx: this.#txOut(tx, kept.receipts[index]), header: this.#headerOut(kept.header) };
    }
    const header = await this.#header(number);
    const { transaction, receipt } = await this.blocks1.transactionAt(header, index);
    return { tx: this.#txOut(transaction, receipt), header: this.#headerOut(header) };
  }

  /**
   * How far this node's history goes, segment by segment, newest first: `{blocks, index}`, each
   * a list of `{first, last}` (`last` null: up to the head). For an older blocks1 segment
   * the range whose header records are there now, found by bisection from the end that is there,
   * as an upload runs in one direction; a hint for a page, as nothing proves that a
   * record between two others is there. An older index segment's `last` is the
   * newest block its index covers. A segment this node does not have is left out: older
   * segments are asked of the node itself, past the cache, which keeps what any node served. One search for all
   * calls of a minute; `fresh` asks again before that.
   */
  historyReach({ fresh = false } = {}) {
    if (this.reach?.until > this.now() && !(fresh && this.reach.until < Infinity)) return this.reach.found;
    const reach = { until: Infinity, found: this.#historyReach() };
    this.reach = reach;
    reach.found.then(() => { reach.until = this.now() + 60; }, () => { reach.until = 0; });
    return reach.found;
  }

  async #historyReach() {
    const newest = async (dataset) => this.segs[dataset].at(-1)?.first ?? (dataset === 'blocks1' ? (await this.blocks1.origin()).firstBlock : null);
    const probe = (Reader, seg) => new Reader(this.e2s, this.probeSource, { chainId: this.config.chain, owner: seg.owner });
    const has = (reader, n) => reader._headerPayload(n).then(() => true, (e) => (e?.name === 'Missing' ? false : Promise.reject(e)));
    const blocks = [{ first: await newest('blocks1'), last: null }];
    for (const seg of this.segs.blocks1.slice(0, -1).reverse()) {
      const reader = probe(this.readers.Blocks1, seg);
      const [low, high] = await Promise.all([has(reader, seg.first), has(reader, seg.last)]);
      if (low && high) blocks.push({ first: seg.first, last: seg.last });
      else if (low || high) {
        let there = low ? seg.first : seg.last;
        let not = low ? seg.last : seg.first;
        while (Math.abs(there - not) > 1) {
          const mid = Math.trunc((there + not) / 2);
          if (await has(reader, mid)) there = mid;
          else not = mid;
        }
        blocks.push(low ? { first: seg.first, last: there } : { first: there, last: seg.last });
      }
    }
    const index = await this.#use(async ({ lc, head }) => {
      const out = [];
      for (const seg of [...this.segs.addr1].reverse()) {
        try {
          // What the node has now, for the reads too, unless they hold a head that covers more.
          const h = seg.last === null ? await this.#indexHead(seg, lc, head) : await probe(this.readers.Addr1, seg).head(seg.last).then((found) => {
            this.#keepIndex(seg, lc.epoch, found);
            return found;
          }, (e) => {
            if (e?.name === 'Missing') throw e;
            // No answer, or a bad one: the head verified before, held or in the cache.
            return seg.index?.head ?? this.#indexHead(seg, lc, head).catch(() => { throw e; });
          });
          out.push({ first: Math.max(seg.first ?? 0, h.firstBlock ?? 0), last: h.lastBlock < seg.last ? h.lastBlock : seg.last });
        } catch (e) {
          if (!out.length || e?.name !== 'Missing') throw e;
          break;
        }
      }
      return out;
    });
    return { blocks, index };
  }

  /** Block `n`'s verified header, whole, and its transactions' hashes: `{header, hashes}`. */
  async headerOf(n) {
    const b = await this.#block(n, { receipts: false });
    return { header: b.header, hashes: b.body.transactions.map((t) => t.hash) };
  }

  /**
   * The logs contract `address` emitted in blocks `from` to `to`, oldest first: `[{block,
   * blockHash, txHash, txIndex, log}]`. addr1 names the blocks (its `EMITTER` role); every
   * log is then taken from its block's verified receipts, all of them of that block. So no
   * log here can be forged, but one is missing if addr1 leaves its block out: the index is
   * its publisher's word. A range that starts before the history, ends past the verified
   * blocks or has blocks the index does not cover is `OutOfWindow`, and one that needs too many reads `OverBudget`: never a part
   * of the answer.
   */
  async logs({ address, from, to }) {
    await this.#askIndexes(from, to);
    const EMITTER = ROLE.EMITTER;
    const blocks = new Set();
    let before = { block: to + 1, slot: 0 };
    let read = 0;
    const tooMany = () => Object.assign(new Error(`the logs of ${address} in blocks ${from} to ${to} need more reads than one request may make`), { name: 'OverBudget' });
    for (let page = 0; ; page++) {
      const r = await this.addressEntries(address, { before, since: from, limit: 250 });
      const first = Math.max(r.indexFirst ?? r.blocksFirst, r.blocksFirst);
      // `OutOfWindow` too: this node's logs start above it, but another try may find more.
      if (r.unread && from <= r.unread.last) throw Object.assign(new Error(`the node did not return the address index of blocks up to ${r.unread.last}, and logs from ${from} on are asked for: try again, or another node`), { name: 'OutOfWindow', firstBlock: first });
      if (from < first) throw Object.assign(new Error(`logs are read from block ${first} on, and ${from} is before it`), { name: 'OutOfWindow', firstBlock: first });
      const gap = r.gaps.find((g) => g.first <= to && g.last >= from);
      if (gap) throw Object.assign(new Error(`the address index does not cover blocks ${gap.first} to ${gap.last}, and logs from ${from} to ${to} are asked for`), { name: 'OutOfWindow', firstBlock: gap.last + 1 });
      // The index may be behind the verified blocks: what it lacks would be missing unsaid.
      if (page === 0 && !(to <= r.indexLast)) throw Object.assign(new Error(`logs are read up to block ${r.indexLast}, the newest the address index covers, and ${to} is after it`), { name: 'OutOfWindow' });
      if (to > r.trustedNumber) throw Object.assign(new Error(`block ${to} is newer than the newest verified block, ${r.trustedNumber}`), { name: 'OutOfWindow' });
      if (r.indexRoles !== null && !(r.indexRoles & EMITTER)) throw new NoDataset('this release\'s addr1 does not name the contracts that emit logs');
      const inRange = r.entries.filter((e) => e.block >= from && e.block <= to);
      for (const e of inRange) if (e.roles & EMITTER) blocks.add(e.block);
      read += r.entries.length;
      if (blocks.size > LOG_BLOCKS_MAX) throw tooMany();
      if (!r.more || !r.entries.length || inRange.length < r.entries.length) break;
      if (read >= LOG_ENTRIES_MAX) throw tooMany();
      const last = r.entries.at(-1);
      before = { block: last.block, slot: last.slot };
    }
    const a = address.toLowerCase();
    const todo = [...blocks].sort((x, y) => x - y);
    const found = new Map();
    let next = 0;
    const worker = async () => {
      while (next < todo.length) {
        const n = todo[next++];
        const b = await this.#block(n).catch((e) => {
          next = todo.length; // the answer has failed: the others read no further block
          throw e;
        });
        const { receipts } = b.receiptsAnswer;
        found.set(n, receipts.flatMap((r, i) => r.logs
          .filter((l) => l.address.toLowerCase() === a)
          .map((log) => ({ block: n, blockHash: b.header.hash, txHash: b.body.transactions[i].hash, txIndex: i, log }))));
      }
    };
    await Promise.all(Array.from({ length: 4 }, worker));
    return todo.flatMap((n) => found.get(n));
  }

  // A `read` per ENS lookup: budgeted (`ENS_READ_BUDGET`; `call` gives its own), and stopped at its next round
  // by a chain replaced or a reader swapped meanwhile; `.check()` after a lookup.
  #ensReader(read, stop, { limit = ENS_READ_BUDGET, what = 'an ENS lookup' } = {}) {
    const stopped = () => Object.assign(new Error('the read was stopped: its chain or reader changed'), { name: 'Stopped' });
    const one = () => {
      const budgeted = read.withBudget({ left: limit, limit, what });
      return (needs) => {
        if (stop()) throw stopped();
        return budgeted(needs);
      };
    };
    one.check = () => {
      if (stop()) throw stopped();
    };
    return one;
  }

  // `run(state, bases, b)` on the first whole base `b` this node has (`wholeBase`: a part cannot
  // run a call), with the base's owner added to what it gives: `{noWholeBase: true}` when
  // the node has none of the release's whole bases, or null when the release names no
  // state1 or this build reads none; a build without the EVM throws `NoEvm`. A chain
  // replaced hands the read on (`Replaced`), and a reader swapped meanwhile (a new source)
  // reads once more with the new one, a few times.
  async #onWholeBase(run, retried = 0) {
    const bases = this.state1;
    if (!bases.length || !this.readers.loadEvm) return null;
    const replaced = () => Object.assign(new Error('the light client was replaced'), { name: 'Replaced' });
    const swapped = () => retried < 3 && bases !== this.state1;
    let r;
    try {
      const whole = await this.wholeBase();
      if (this.disposed) throw replaced();
      if (bases !== this.state1) {
        if (swapped()) return this.#onWholeBase(run, retried + 1);
        throw Object.assign(new Error('the node changed during the read: try again'), { name: 'Swapped' });
      }
      if (!whole) {
        // Not known, rather than not held: an error to retry (`#readBases`, `unsure`).
        const unsure = bases.find((b) => b.nibble === null && b.unsure);
        if (unsure) throw Object.assign(new Error(`the node did not answer whether it has state1 base ${unsure.owner}: try again shortly`), { name: 'NodeError' });
        return { noWholeBase: true };
      }
      r = { ...(await run(whole.reader, bases, whole.base)), owner: whole.owner };
    } catch (e) {
      if (this.disposed) throw replaced();
      if (swapped()) return this.#onWholeBase(run, retried + 1);
      throw e;
    }
    if (this.disposed) throw replaced();
    if (swapped()) return this.#onWholeBase(run, retried + 1);
    return r;
  }

  // `use(world, read, stop)` in the EVM world at base `state`'s block, or at the version of
  // the verified header `at`: `{block, blockHash, timestamp, …what use gives}`. The EVM
  // module loads on the first call; one world for the base and one for the newest version
  // read, each kept while its block is, so a second read reuses what the first read (a
  // proxy's implementation, the registry, the caller, the coinbase).
  async #inWorld(state, bases, use, at = null) {
    const base = at ? { block: at.number, blockHash: at.hash } : await state.base();
    const header = at ?? (await this.#header(base.block));
    const kept = at ? 'version' : 'base';
    // The worker keeps the module (one for every chain), and loads it again if it trapped.
    const evm = await this.readers.loadEvm();
    if (this.disposed) throw new Error('the light client was replaced');
    let w = this.evmWorlds[kept];
    // A world keeps all it was handed: a new one after WORLD_READS reads, so a long visit
    // does not grow the module's memory without end; and one in a module loaded since.
    if (!w || w.evm !== evm || w.state !== state || w.blockHash !== base.blockHash || w.reads >= WORLD_READS) {
      if (w) this.#retireWorld(w);
      delete this.evmWorlds[kept];
      w = this.evmWorlds[kept] = { evm, state, blockHash: base.blockHash, world: evm.world(header, this.config.chain), uses: 0, reads: 0, retired: false };
    }
    // A world is closed only once no read runs in it.
    w.uses++;
    w.reads++;
    // A chain replaced or a reader swapped meanwhile stops the read at its next step.
    const stop = () => this.disposed || bases !== this.state1;
    try {
      return { block: base.block, blockHash: base.blockHash, timestamp: header.timestamp, ...(await use(w.world, stateReader(at && state.storageAt ? atVersion(state) : state, header), stop)) };
    } finally {
      w.uses--;
      if (w.retired && w.uses === 0 && !w.evm.e2s?.trapped) w.world.close();
    }
  }

  #retireWorld(w) {
    w.retired = true;
    // A world of a module that trapped is gone with it.
    if (w.uses === 0 && !w.evm.e2s?.trapped) w.world.close();
  }

  async #balance(b, address) {
    // The base read starts beside the version read. A release whose state1 is a part, or
    // that had no ready record within the last minute, reads no version at all.
    const base = this.#baseBalance(b.reader, address);
    base.catch(() => {});
    const v = await this.#versionBalance(b, address, base);
    return { owner: b.owner, ...(v ?? (await base)) };
  }

  async #baseBalance(state, address) {
    // The origin record names the block at once (state1.mjs, `origin()`): its header is read
    // while the rest of the base opens. The header goes in as the reader returned it.
    const base = state.origin ? await state.origin() : await state.base();
    if (!state.covers(address)) return { block: base.block, blockHash: base.blockHash, outside: true };
    const header = await this.#header(base.block);
    const r = await state.account(address, header);
    if (r.outside) return { block: r.block, blockHash: r.blockHash, timestamp: header.timestamp, outside: true };
    return { block: r.block, blockHash: r.blockHash, timestamp: header.timestamp, head: false, account: accountOut(r.account) };
  }

  // The verified header of the newest block with a stored version, `{header, head}` (`head`:
  // not final yet), or null: no head publisher, no ready record within 8 slots of the head,
  // or a head, ready record or header that cannot be read.
  async #versionHeader(b) {
    const state = b.reader;
    // A part of a base never has versions (a follower starts from a whole base), and a
    // release that had no ready record a minute ago is not asked again yet: no misses on
    // every page.
    if (!this.headReader || typeof state.ready !== 'function' || b.nibble !== null) return null;
    if (b.noVersionsUntil > this.now()) return null;
    let header, n, finalized;
    try {
      // The light client synced first (`#use`): the head is read only from a synced one.
      finalized = await this.#use(({ head }) => head.trusted.number);
      const top = await this.#optimistic();
      if (!top || top.blockNumber === null) return null;
      const ready = await state.ready(top.signatureSlot);
      if (!ready) {
        b.noVersionsUntil = this.now() + 60;
        return null;
      }
      n = Math.min(ready.block, top.blockNumber);
      if (n <= finalized) {
        header = await this.#header(n);
      } else {
        const { headers } = await this.headReader.tips(top, top.blockNumber - n + 1, null);
        header = headers.find((x) => x.number === n);
        if (!header) return null;
      }
    } catch (e) {
      // The head, a ready record or a header that cannot be read: the base, which never
      // needed them. A replaced light client is handed on.
      if (e?.name === 'Replaced' || this.disposed) throw e;
      if (e?.name === 'VerifyError') console.warn(`the newest version: ${e.message}`);
      return null;
    }
    return { header, head: n > finalized };
  }

  // The followers to read a version from, each with its newest one, `{source, block}`: the
  // base's own and the others (`versions`) with a ready record within 8 slots of
  // `slot`, then those behind, the least far first. A source without any near is not asked
  // again for a minute unless it is behind, one the node does not hold not for ten
  // (`#hasBase`). One that cannot be read is asked again after 10 s. `from` names what
  // `slot` is: the head, or the address index's end (`newestState`), which can be far
  // behind it. What is not there at the one says nothing of the other.
  async *#versionSources(b, slot, from = 'head') {
    const rest = [];
    const others = this.versions.filter((v) => v.owner !== b.owner);
    for (const s of [b, ...others]) {
      // All asked at once, as a node can take long to say no.
      if (s === others[0]) for (const v of others) this.#hasBase(v);
      if (s !== b && !(await this.#hasBase(s))) continue;
      let near = null;
      const asked = from === 'head' ? s : (s[from] ??= {});
      if (!(asked.noVersionsUntil > this.now()) && !(asked.unreadUntil > this.now())) {
        try {
          near = await s.reader.ready(slot);
          if (!near) asked.noVersionsUntil = this.now() + 60;
        } catch {
          asked.unreadUntil = this.now() + 10; // says nothing: soon asked again, but not by each read
        }
      }
      if (near) yield { source: s, block: near.block };
      else rest.push([s, asked]);
    }
    const behind = await Promise.all(rest.map(async ([source, asked]) => ({ source, block: (await this.#behind(source, slot, asked))?.block })));
    yield* behind.filter((x) => x.block !== undefined).sort((x, y) => y.block - x.block);
  }

  // `#readyBehind`, one search for all reads of a minute, and of ten where there is nothing,
  // kept in `asked` (`#versionSources`).
  #behind(s, slot, asked) {
    if (asked.behind?.until > this.now()) return asked.behind.ready;
    const search = { until: Infinity };
    const last = asked.behind;
    asked.behind = search;
    // What the last search found is where the next one begins. Every ten minutes one begins
    // anew, for records past a gap (a block that got no version).
    const isKnown = last?.found && last.anew > this.now() && slot - last.found.slot <= MAX_BEHIND;
    search.anew = isKnown ? last.anew : this.now() + 600;
    const run = isKnown ? this.#readyAfter(s, slot, last.found) : this.#readyBehind(s, slot);
    search.ready = run.then(({ found, unsure }) => {
      search.found = found;
      search.until = this.now() + (found || unsure ? 60 : 600);
      return found;
    });
    return search.ready;
  }

  // As `#readyBehind`, from a record found before: mostly nothing follows it, which is one
  // round (past a gap only the next search anew looks), and else the newest is between the first that follows and the head.
  async #readyAfter(s, slot, found) {
    let next;
    try {
      next = await s.reader.ready(Math.min(slot, found.slot + 9));
    } catch {
      // A slot that cannot be read says nothing of those after it, and takes nothing away.
      const anew = await this.#readyBehind(s, slot);
      return anew.found?.slot > found.slot ? anew : { found, unsure: false };
    }
    if (!next || next.slot <= found.slot) return { found, unsure: false };
    if (slot - next.slot <= 8) return { found: next, unsure: false }; // near the head by now
    return { found: await this.#nearest(s, slot, next, 8, slot - next.slot), unsure: false };
  }

  // A ready record of a follower that fell behind or stopped, `{found, unsure}`: distances
  // that double are asked at once, so nothing there costs one round, and the nearest that
  // has one is halved (`#nearest`). That gives the newest one where the records have no gaps but missed
  // slots; past a gap (a block that got no version) it may be an older one, whose block and
  // time are shown all the same. A read that fails ends the search with what was found.
  async #readyBehind(s, slot) {
    const steps = [];
    for (let d = 16; d < MAX_BEHIND; d *= 2) steps.push(d);
    steps.push(MAX_BEHIND);
    const asked = await Promise.allSettled(steps.map((d) => s.reader.ready(slot - d, 1)));
    const i = asked.findIndex((x) => x.value);
    if (i < 0) return { found: null, unsure: asked.some((x) => x.status === 'rejected') };
    // One nearer that could not be read says nothing: looked for between it and the last without any.
    const none = steps.slice(0, i).findLast((_, k) => asked[k].status === 'fulfilled') ?? 8;
    return { found: await this.#nearest(s, slot, asked[i].value, none, steps[i]), unsure: false };
  }

  // The newest ready record between `none` slots before `slot`, where there is none, and
  // `has`, where `found` is.
  async #nearest(s, slot, found, none, has) {
    try {
      // `ready` looks back over 8 slots, so the last read finds the newest of nine.
      while (has - none > 9) {
        const mid = (has + none) >> 1;
        const r = await s.reader.ready(slot - mid);
        if (r) [found, has] = [r, mid];
        else none = mid;
      }
      found = (await s.reader.ready(slot - none - 1)) ?? found;
    } catch { /* what was found stands */ }
    return found;
  }

  // The account at the newest block with a stored version, or null: no head dataset, no
  // version (`#versionSources`) newer than the base, a ready record, header or version that
  // cannot be read, a head that does not verify, or a version or record not there (the base is read then). `behind`: how
  // much older than the head the block is, in seconds (than now, without a head). A record
  // of the base's own follower that does not verify is thrown, as for the base; one of
  // another follower leaves the read to the next.
  async #versionBalance(b, address, base) {
    // A part of a base never has versions (a follower starts from a whole base).
    if (!this.headReader || typeof b.reader.ready !== 'function' || b.nibble !== null) return null;
    const { genesisTime, secondsPerSlot } = this.e2s.chain(this.config.chain);
    const handOn = (e) => {
      if (e?.name === 'Replaced' || this.disposed) throw e;
    };
    let finalized, top, slot;
    try {
      // The light client synced first (`#use`): the head is read only from a synced one.
      finalized = await this.#use(({ head }) => head.trusted.number);
      top = await this.#optimistic().catch((e) => {
        if (e?.name === 'VerifyError') throw e;
        handOn(e);
        return null; // not read, so as without one
      });
      if (top?.blockNumber == null) top = null;
      // Without a head (its publisher is behind, or this node has none) the newest finalized
      // block is the newest header there is: its slot from its time.
      slot = top ? top.signatureSlot : Math.floor(((await this.#header(finalized)).timestamp - genesisTime) / secondsPerSlot);
    } catch (e) {
      // A head that does not verify, or no finalized header: the base, which needs neither.
      handOn(e);
      if (e?.name === 'VerifyError') console.warn(`the newest version: ${e.message}`);
      return null;
    }
    for await (const { source, block } of this.#versionSources(b, slot)) {
      let header;
      let n = Math.min(block, top?.blockNumber ?? finalized);
      try {
        // A tip is reached by parent hash, one read a block: no long way for a version
        // that is behind (8 blocks at most), which is there at the finalized block too. So it is where a tip
        // cannot be read.
        if (n > finalized && top.blockNumber - n <= 8) {
          const { headers } = await this.headReader.tips(top, top.blockNumber - n + 1, null).catch((e) => {
            if (e?.name === 'VerifyError') throw e;
            handOn(e);
            return { headers: [] };
          });
          header = headers.find((x) => x.number === n);
        }
        if (!header) {
          n = Math.min(n, finalized);
          header = await this.#header(n);
        }
      } catch (e) {
        handOn(e);
        if (e?.name === 'VerifyError') {
          console.warn(`the newest version: ${e.message}`);
          return null;
        }
        continue;
      }
      let r;
      try {
        r = await source.reader.accountAt(address, header);
      } catch (e) {
        handOn(e);
        if (source === b && e?.name === 'VerifyError') throw e;
        if (e?.name !== 'Missing') console.warn(`state1 versions of ${source.owner}: ${e?.message ?? e}; the next answers`);
        continue;
      }
      // Another follower may have stopped before this base's block.
      if (source !== b) {
        const at = await base.catch(() => null);
        if (at && r.block <= at.block) continue;
      }
      const behind = Math.max(0, (top ? genesisTime + slot * secondsPerSlot : Math.floor(this.now())) - header.timestamp);
      return { owner: source.owner, block: r.block, blockHash: r.blockHash, timestamp: header.timestamp, behind, head: n > finalized, account: accountOut(r.account) };
    }
    return null;
  }

  // A verified header alone, from the block cache or the segment that holds it.
  async #header(n) {
    const hit = this.blocks.get(n);
    if (hit) return hit.header;
    const read = (head) => this.#withSummaries(head, () => head.reader.header(n, head.trusted));
    const seg = this.#segmentFor(n);
    return seg ? this.#useSegment(seg, read) : this.#use(({ head }) => read(head));
  }

  /**
   * The address page, step 3: one claim checked against its verified block (header and
   * body, which the block page shares, and the receipts when the claimed roles need them:
   * `needsReceipts`). `{block, slot, roles, verifiedRoles, undecided, txHash, trace}` as
   * addr1's `verify`, with the block's `timestamp`.
   */
  async verifyEntry(address, entry) {
    if (!this.addr1) throw new NoDataset('addr1 is not published for this release yet');
    const addr1 = this.addr1;
    const claim = { block: entry.block, slot: entry.slot, roles: entry.roles };
    let b = await this.#entryBlock(address, entry, { receipts: false });
    let v;
    if (addr1.verify) {
      // Its contract (docs/wasm-readers.md, *addr1*): receipts are optional, given when the
      // claim has `EMITTER` or `TOPIC`, and given on a second call when it could not decide
      // without them (`undecided`).
      const withReceipts = async () => {
        b = await this.#entryBlock(address, entry);
        return addr1.verify(address, claim, { header: b.header, body: b.body, receipts: b.receiptsAnswer });
      };
      // A creation's `TO` is the receipt's created address (`needsReceipts`), which the
      // contract does not list as undecided: given at once as well.
      if (claim.roles & (ROLE.EMITTER | ROLE.TOPIC) || needsReceipts(claim, b.body)) v = await withReceipts();
      else {
        // Decided on what this call was given: another row may read the receipts meanwhile.
        const given = b.receiptsAnswer ?? undefined;
        v = await addr1.verify(address, claim, { header: b.header, body: b.body, receipts: given });
        if (v.undecided && !given) v = await withReceipts();
      }
    } else {
      if (needsReceipts(claim, b.body)) b = await this.#entryBlock(address, entry);
      v = detectRoles(address, claim, { header: b.header, body: b.body, receipts: b.receiptsAnswer?.receipts ?? [] });
    }
    return { block: entry.block, timestamp: b.header.timestamp, slot: entry.slot, roles: v.roles, verifiedRoles: v.verifiedRoles, undecided: v.undecided, txHash: v.txHash ?? null, trace: v.trace, noTx: Boolean(v.noTx) };
  }

  /**
   * What the transaction of an address page's row moved for `address` (`movementOf`), from
   * its verified block and receipt: read on its own after the row's check, which reads the
   * receipts only when its roles need them. Null for a block row or no such transaction.
   */
  async movement(address, entry) {
    if (!(entry.slot > 0)) return null;
    const b = await this.#entryBlock(address, entry);
    const tx = b.body.transactions[entry.slot - 1];
    if (!tx) return null;
    return movementOf(address, tx, b.receiptsAnswer?.receipts?.[entry.slot - 1] ?? b.receipts?.[entry.slot - 1], (a) => this.#addr(a));
  }

}

/**
 * `reader` with its verified tip headers kept by hash (docs/explorer-live.md, *What the app
 * reads and verifies*: "the app keeps the walk between refreshes"): a refresh reads the
 * new tips only, and a block page reuses what the home page walked. A hash names one
 * header, so a reorg needs no care: a replaced block's hash is not asked for again.
 */
export function keepTips(reader, max = TIP_WALK_MAX * 2) {
  if (typeof reader.tip !== 'function') return reader;
  const tipOf = reader.tip.bind(reader);
  const kept = new Map();
  // The read itself is kept, so two walks at once read a record once; a failed one is not.
  reader.tip = (hash) => {
    if (typeof hash !== 'string') return tipOf(hash);
    const k = hash.toLowerCase();
    const hit = kept.get(k);
    if (hit) return hit;
    const p = tipOf(hash);
    kept.set(k, p);
    p.catch(() => {
      if (kept.get(k) === p) kept.delete(k);
    });
    while (kept.size > max) kept.delete(kept.keys().next().value);
    return p;
  };
  return reader;
}

// ERC-20's (and ERC-721's) `Transfer(address,address,uint256)` event.
const TRANSFER = '0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef';

/**
 * What transaction `tx`, with its `receipt`, moved to or from `address`: `{failed, value,
 * dir, tokens: [{token, amount, dir}]}`. `value` its ETH value (a bigint) and `dir` how it
 * moved for the address: `out` (sent it), `in` (received it), `self`, or null (neither, or
 * no value). `tokens` the ERC-20 `Transfer` logs from or to the address (three topics and a
 * 32-byte amount: an ERC-721 transfer has four topics and is left out), each with the
 * token's address (`toAddr` gives its form) and `dir` likewise. A failed transaction moved
 * nothing: `failed` true, no value and no tokens. Every field comes from the verified block
 * and receipt.
 */
export function movementOf(address, tx, receipt, toAddr = (x) => x) {
  const a = address.toLowerCase();
  const is = (x) => typeof x === 'string' && x.toLowerCase() === a;
  const dirOf = (from, to) => (from && to ? 'self' : from ? 'out' : to ? 'in' : null);
  // Before Byzantium a receipt has no status (null): not read as a failure. This explorer's
  // window does not reach those blocks; a release that does should say the outcome is
  // unknown there.
  const failed = receipt?.status != null && Number(receipt.status) === 0;
  const value = BigInt(tx.value ?? 0);
  // A creation's value goes to the contract it created, as `detectRoles` reads its `to`.
  const out = { failed, value: failed ? 0n : value, dir: failed || value === 0n ? null : dirOf(is(tx.from), is(tx.to ?? receipt?.contractAddress)), tokens: [] };
  if (failed || !receipt) return out;
  const topicAddr = (t) => (typeof t === 'string' && t.length === 66 ? '0x' + t.slice(26) : null);
  for (const l of receipt.logs ?? []) {
    if (l.topics?.length !== 3 || String(l.topics[0]).toLowerCase() !== TRANSFER) continue;
    const data = String(l.data ?? '');
    if (!/^0x[0-9a-fA-F]{64}$/.test(data)) continue;
    const dir = dirOf(is(topicAddr(l.topics[1])), is(topicAddr(l.topics[2])));
    if (!dir) continue;
    out.tokens.push({ token: toAddr(l.address), amount: BigInt(data), dir });
  }
  return out;
}

// keccak256 of empty code: an account with no contract code.
const accountOut = (a) => a && { nonce: a.nonce, balance: a.balance, contract: a.codeHash !== EMPTY_CODE, storageRoot: a.storageRoot, codeHash: a.codeHash };
const EMPTY_ROOT = '0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421';
const EMPTY_CODE = '0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470';

const ROLE = { FROM: 0x01, TO: 0x02, EMITTER: 0x04, TOPIC: 0x08, WORD: 0x10, TRACE: 0x20, BLOCK: 0x40, AUTH: 0x80 };

/**
 * Whether `detectRoles` needs the block's receipts to decide `claim`: for `EMITTER` (the
 * logs) and for `TO` on a contract creation (the created address). `FROM`, `TO`, `AUTH` and
 * `BLOCK` follow from the header and body alone, and `TOPIC` and `WORD` stay undecided
 * either way, so a row of a sender or recipient checks without them.
 */
export function needsReceipts(claim, body) {
  if (claim.slot === 0) return false;
  const tx = body.transactions[claim.slot - 1];
  if (!tx) return false;
  return Boolean(claim.roles & ROLE.EMITTER) || (Boolean(claim.roles & ROLE.TO) && (tx.to === null || tx.to === undefined));
}

/**
 * addr1's `verify` until M7's part 4b ships it (docs/wasm-readers.md, *addr1*): the claimed
 * roles the verified block shows, by `src/addr/detect.rs`'s rules, for the roles that
 * follow from the block's fields alone: `FROM`, `TO` (the created contract for a creation),
 * `EMITTER`, `AUTH` and `BLOCK` (fee recipient, withdrawals). `TOPIC` and `WORD`, whose
 * rules read event signatures and data words, are left undecided, and so are `BLOCK` claims
 * in a block with ommers. Every field compared was verified by the readers; this only
 * compares addresses.
 */
export function detectRoles(address, claim, { header, body, receipts }) {
  const a = address.toLowerCase();
  const is = (x) => typeof x === 'string' && x.toLowerCase() === a;
  let shown = 0;
  let undecided = claim.roles & (ROLE.TOPIC | ROLE.WORD);
  let txHash = null;
  if (claim.slot === 0) {
    if (is(header.beneficiary) || body.withdrawals.some((w) => is(w.address))) shown |= ROLE.BLOCK;
    const ommers = Array.isArray(body.ommers) ? body.ommers.length : Number(body.ommers ?? 0);
    if (!(shown & ROLE.BLOCK) && ommers) undecided |= claim.roles & ROLE.BLOCK;
  } else {
    const i = claim.slot - 1;
    const tx = body.transactions[i];
    const r = receipts[i];
    if (!tx) return { roles: claim.roles, verifiedRoles: 0, undecided: 0, txHash: null, trace: Boolean(claim.roles & ROLE.TRACE), noTx: true };
    {
      txHash = tx.hash;
      if (is(tx.from)) shown |= ROLE.FROM;
      if (is(tx.to ?? r?.contractAddress)) shown |= ROLE.TO;
      if (tx.authorizations?.some((x) => is(x.authority))) shown |= ROLE.AUTH;
      if (r?.logs.some((l) => is(l.address))) shown |= ROLE.EMITTER;
    }
  }
  undecided &= ~shown;
  return { roles: claim.roles, verifiedRoles: claim.roles & shown, undecided, txHash, trace: Boolean(claim.roles & ROLE.TRACE) };
}
