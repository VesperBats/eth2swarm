// The explorer's worker (docs/explorer-app-plan.md, *Code layout in the browser*): it
// holds the wasm module and the read queue, does every read, and hands the page verified
// values only, but for the upload progress of a page that waits (chain.mjs, `#progress`)
// and the batches' fill (the `fill` op), which the publisher reports and nothing proves.
//
// Messages from the page: `{type: 'call', id, op, args}`, answered with
// `{type: 'reply', id, ok, value}` or `{…, ok: false, error: {name, message, progress, lags,
// gnosis, worded}}` (`progress` on a `Missing` of blocks1 that waits, else null; `gnosis`
// 'client' or 'records' on a failure of the Gnosis light client behind the postage proofs or
// of the publisher's records, else null; `worded` when the worker worded the message). Events the
// page did not ask for: `{type: 'event', name, …}`. Freedom reads go out as
// `{type: 'freedom', …}` (freedom.mjs).

import { load } from '../wasm/e2s.mjs';
import { clock, checkSummaries, head, postage, fill, batchList, readObject, KIND, Missing } from '../wasm/lc1.mjs';
import { absent, absentStatus } from './release.mjs';
import { markGnosis } from './explain.mjs';
import { readSoc } from '../wasm/swarm.mjs';
import { ReadQueue, FREEDOM_BUDGET } from './queue.mjs';
import { httpSource, freedomSource, hex32 } from './transport.mjs';
import { freedomCaller } from './freedom.mjs';
import { openStore } from './store.mjs';
import { openCache, cachedSource } from './cache.mjs';
import { Trust, Replaced } from './trust.mjs';
import { Chain } from './chain.mjs';
import { Rpc } from './rpc.mjs';
import { Blocks1 } from '../wasm/blocks1.mjs';
import { currentCatalog, keptCatalog } from '../wasm/catalog.mjs';
import { withCatalog, differs, due, catalogInfo } from './catalog.mjs';

// One queue for the worker's life: its limits hold over every node, and Freedom's window
// is remembered across node changes (setBudget).
const queue = new ReadQueue({ onWait: (ms) => event('budget', { msLeft: ms }), onUse: () => usageSoon() });

// What the reads used of Freedom's window, for the footer: at most once a second.
let usageTimer = null;
function usageSoon() {
  usageTimer ??= setTimeout(() => {
    usageTimer = null;
    const u = queue.usage();
    if (u) event('usage', u);
  }, 1000);
}
// What the reads did, for the page's loading steps (loading.mjs): every chunk or file a
// reader got (`reads`), how many of them came from the data node (`net`, the rest from
// this browser's cache), the bytes those carried, and the newest address. Sent as an
// `activity` event at most every 150 ms while reads happen.
const activity = { reads: 0, net: 0, bytes: 0, last: null };
let activityTimer = null;
function activitySoon() {
  activityTimer ??= setTimeout(flushActivity, 150);
}

// Sends the counters now if an event is due: before each reply, so a step that ends with
// the reply holds its own last reads.
function flushActivity() {
  if (activityTimer === null) return;
  clearTimeout(activityTimer);
  activityTimer = null;
  event('activity', { ...activity });
}

// `src` with `onRead(address, length)` called for each chunk or file it returns. The counts
// are approximate, for a loading line: readers sharing one read in flight each count it (the
// later ones as from this browser), and reads of the head's refresh or of rows checked meanwhile
// count in whichever step is running.
function counted(src, onRead) {
  return {
    ...src,
    async chunk(address, kind) {
      const raw = await src.chunk(address, kind);
      if (raw) onRead(address, raw.length);
      return raw;
    },
    async bytes(reference, length) {
      const data = await src.bytes(reference, length);
      if (data) onRead(reference, data.length);
      return data;
    },
  };
}

// `anchors()`'s last answer, for the node it was read from.
let anchorsSeen = null;

// The slot of a LightClientBootstrap's header (SSZ), or null. The header is its first
// field and opens with the beacon block header, whose first field is the slot. From
// Capella to Electra the header is variable-size, so the bootstrap opens with its offset;
// in the Gloas shape it is fixed-size and the slot comes first. The one that falls in
// `period` is taken.
function bootstrapSlot(ssz, period, slotsPerPeriod) {
  const v = new DataView(ssz.buffer, ssz.byteOffset, ssz.byteLength);
  const inPeriod = (s) => Math.floor(s / slotsPerPeriod) === period;
  const at = ssz.length >= 4 ? v.getUint32(0, true) : -1;
  const shapes = [at, 0].filter((o) => o >= 0 && o + 8 <= ssz.length);
  for (const o of shapes) {
    const s = Number(v.getBigUint64(o, true));
    if (inPeriod(s)) return s;
  }
  return null;
}

// `shipped`: the release's config; `config`: the one in use, with the catalog's owners
// (catalog.mjs). `anchor`: the light client's, `{anchor, session}`.
const state = { e2s: null, spec: null, shipped: null, config: null, anchor: null, node: null, source: null, store: null, cache: null, trust: null, readers: null, chain: null, gnosis: null };

// Every owner the release names, whose SOCs the cache keeps (cache.mjs).
function owners(config) {
  const out = Object.values(config.owners);
  // Each state1 base's (config.mjs, `state1Sources`): `owners.state1` is only the first.
  out.push(...(config.state1Sources ?? []).map((b) => b.owner), ...(config.state1Versions ?? []));
  for (const list of Object.values(config.segments ?? {})) out.push(...list.map((g) => g.owner));
  // The Gnosis light client's and postage records' publisher (docs/lc1-postage.md).
  if (config.funding?.proof) out.push(config.funding.proof.owner);
  return out.filter(Boolean);
}

// A page kept from an earlier release runs modules the site may no longer have: the site
// saying this worker's own file is not there tells (release.mjs).
const gone = async () => (await absent(import.meta.url)) === true;
const releaseGone = () => Object.assign(new Error('this release of the explorer is no longer on the site'), { name: 'ReleaseGone' });

// The JSON-RPC subset (rpc.mjs), for an app that embeds this worker in an RPC's place.
const rpc = new Rpc();

// The EVM (docs/wasm-evm.md): one module for the worker, whatever chain reads with it (it
// holds no state between worlds), looked for and loaded on the first token balance only,
// so no visit pays for it at start. Only a site that says `evm.mjs` is not there, while this
// release is (`absent`, release.mjs), makes `NoEvm`, which is remembered; a release gone
// since is `ReleaseGone`; any other failure, and a module that trapped, is tried again.
let evmModule = null;
async function openEvm() {
  try {
    try {
      const { load: loadModule } = await import('../wasm/evm.mjs');
      const wasm = await fetch(new URL('../wasm/ethswarm_evm.wasm', import.meta.url));
      if (!wasm.ok) throw new Error(`the EVM module did not load: HTTP ${wasm.status}`);
      return await loadModule(new Uint8Array(await wasm.arrayBuffer()));
    } catch (e) {
      // Only on failure: whether the site says it has no evm.mjs.
      if ((await absent(new URL('../wasm/evm.mjs', import.meta.url))) === true) {
        if (await gone()) throw releaseGone();
        throw Object.assign(new Error('this build has no EVM: no evm.mjs'), { name: 'NoEvm' });
      }
      throw e;
    }
  } catch (e) {
    if (e.name !== 'NoEvm') evmModule = null;
    throw e;
  }
}

async function loadEvm() {
  const p = (evmModule ??= openEvm());
  const evm = await p;
  if (evm.e2s.trapped) {
    if (evmModule === p) evmModule = null;
    return loadEvm();
  }
  return evm;
}

// M7b's readers (docs/wasm-readers.md). blocks1.mjs is part of every build; tx1.mjs, state1.mjs and
// addr1.mjs are optional until a build has them, and a load failure other than their
// absence is reported.
async function loadReaders() {
  // Browsers word a failed import differently: the file's presence is asked first.
  const there = (url) => fetch(url, { method: 'HEAD' }).then((r) => r.ok, () => false);
  let Tx1 = null;
  if (await there(new URL('../wasm/tx1.mjs', import.meta.url))) {
    try {
      Tx1 = (await import('../wasm/tx1.mjs')).Tx1;
    } catch (e) {
      console.warn('tx1.mjs did not load:', e);
    }
  }
  let Addr1 = null;
  if (await there(new URL('../wasm/addr1.mjs', import.meta.url))) {
    try {
      Addr1 = (await import('../wasm/addr1.mjs')).Addr1;
    } catch (e) {
      console.warn('addr1.mjs did not load:', e);
    }
  }
  // addr1's tip index (docs/address-index.md): optional as well. Without it an address page
  // ends at the finalized index.
  let Addr1Tip = null;
  if (await there(new URL('../wasm/addr1-tip.mjs', import.meta.url))) {
    try {
      Addr1Tip = (await import('../wasm/addr1-tip.mjs')).Addr1Tip;
    } catch (e) {
      console.warn('addr1-tip.mjs did not load:', e);
    }
  }
  let State1 = null;
  if (await there(new URL('../wasm/state1.mjs', import.meta.url))) {
    try {
      State1 = (await import('../wasm/state1.mjs')).State1;
    } catch (e) {
      console.warn('state1.mjs did not load:', e);
    }
  }
  // The EVM (docs/wasm-evm.md): a module of its own, looked for and loaded on the first
  // token balance only, so no visit pays for it at start. A build without it shows no token
  // balances (`NoEvm`).
  // A reader missing while the site says this worker's own file is not there either: the
  // release is gone (a page kept from an earlier one), which says nothing about its readers.
  if ((!Tx1 || !Addr1 || !State1) && (await gone())) throw releaseGone();
  return { Blocks1, Tx1, Addr1, Addr1Tip, State1, loadEvm, checkSummaries, head };
}

// A read whose chain was replaced meanwhile (a checkpoint accepted) runs on the new one.
async function onChain(fn) {
  for (;;) {
    const c = chain();
    try {
      return await fn(c);
    } catch (e) {
      if (e?.name !== 'Replaced' || state.chain === c) throw e;
    }
  }
}

function chain() {
  if (!state.chain) throw Object.assign(new Error('this build has no blocks1 reader'), { name: 'NoDataset' });
  return state.chain;
}

const callFreedom = freedomCaller(self);

function event(name, fields) {
  self.postMessage({ type: 'event', name, ...fields });
}

function freedomBudget(connected) {
  return connected ? FREEDOM_BUDGET.connected : FREEDOM_BUDGET.unconnected;
}

function setNode(node) {
  state.node = node;
  // Freedom's larger budget needs the origin connected (`swarm_requestAccess`): the main
  // thread says whether it is (`node.connected`), and `setFreedomBudget` when that changes.
  // Reads already waiting in the queue keep the source they were made for.
  queue.setBudget(node.kind === 'freedom' ? freedomBudget(node.connected) : null);
  const base = counted(node.kind === 'freedom' ? freedomSource(callFreedom, queue) : httpSource(node.url, queue), (_, length) => {
    activity.net++;
    activity.bytes += length;
  });
  // What was read and verified is kept across nodes: it checked against its address, not
  // against the node that served it.
  state.source = counted(cachedSource(base, { e2s: state.e2s, cache: state.cache, owners: owners(state.config) }), (address) => {
    activity.reads++;
    activity.last = hex32(address);
    activitySoon();
  });
  state.trust?.setSource(state.source);
  state.chain?.setSource(state.source);
  return { kind: state.source.kind, name: state.source.name };
}

function ready() {
  if (!state.trust) throw new Error('the explorer is still starting (or did not start): reload the page');
}

function newTrust(anchor, sessionAnchor) {
  state.trust?.dispose();
  state.anchor = { anchor, session: sessionAnchor };
  const { chain: chainId, owners } = state.config;
  state.trust = new Trust(state.e2s, state.source, {
    chainId, owner: owners.lc1, anchor, store: state.store, sessionAnchor,
    onSync: (s) => event('sync', s),
  });
  newChain();
}

function newChain() {
  state.chain?.dispose();
  state.chain = state.readers
    ? new Chain({ e2s: state.e2s, src: state.source, config: state.config, trust: state.trust, readers: state.readers })
    : null;
  if (state.chain) state.chain.stateAt = state.stateAt ?? null;
}

// The catalog feed (docs/explorer-app.md, *The catalog*): what was last read of it, when it
// was last tried, the read in flight, and whether the node changed under it. Read beside the pages, never waited for.
const feed = { last: null, tried: null, reading: null, again: false };

const publicConfig = ({ owners: o, segments, state1Sources }) => ({ owners: o, segments, state1Sources });

// Reads the feed if it is time (`due`), and goes over to the owners it names if they are
// others: reads in flight run again on the new chain (`onChain`).
function catalogSoon(missing = false) {
  const owner = state.shipped?.catalog;
  const now = Date.now() / 1000;
  if (!owner || !state.trust || feed.reading || !due({ at: feed.last?.at, tried: feed.tried }, now, missing)) return;
  feed.tried = now;
  feed.reading = currentCatalog(state.e2s, state.source, state.store, { owner, now })
    .then((c) => {
      // A read that found nothing leaves what is in use.
      feed.last = c.catalog ? c : { ...(feed.last ?? c), error: c.error };
      const config = withCatalog(state.shipped, feed.last.catalog);
      const changed = differs(state.config, config);
      if (changed) {
        const lc1 = state.config.owners.lc1;
        state.config = config;
        state.chain?.dispose();
        state.chain = null;
        setNode(state.node); // the cache keeps the new owners' records too
        if (config.owners.lc1 === lc1) newChain();
        else newTrust(state.anchor.anchor, state.anchor.session);
      }
      event('catalog', { info: catalogInfo(feed.last, state.shipped.chain), config: changed ? publicConfig(config) : null });
    })
    .catch((e) => console.warn('the catalog:', e))
    .finally(() => {
      feed.reading = null;
      if (!feed.again) return;
      feed.again = false;
      if (!feed.last?.catalog || feed.last.error) feed.tried = null;
      catalogSoon();
    });
}

// Gnosis Chain, whose PostageStamp the postage records prove.
const GNOSIS = 100;
// The Gnosis client's weak-subjectivity bound, in periods of 11.4 h: the demo's two months
// and a few days (the owner, 2026-12-09: "it needs to work at most 2 months"), instead of
// the chain's three (docs/lc1-postage.md, *Anchor age*). Past it the release says so.
const GNOSIS_DEMO_BOUND = 135;

const ops = {
  async init({ config, node, shared }) {
    const wasm = await fetch(new URL('../wasm/ethswarm_wasm.wasm', import.meta.url));
    if (!wasm.ok) {
      if (absentStatus(wasm.status)) {
        const own = await absent(import.meta.url);
        if (own === true) throw releaseGone();
        if (own === false) throw new Error(`the wasm module is not on this node (HTTP ${wasm.status}): this release looks incomplete there; another node may have it`);
      }
      throw new Error(`the wasm module did not load: HTTP ${wasm.status}`);
    }
    state.e2s = await load(new Uint8Array(await wasm.arrayBuffer()));
    state.spec = state.e2s.chain(config.chain);
    state.shipped = config;
    state.store = await openStore({ shared });
    // The owners of the catalog this browser kept, whose signature was checked when it was read.
    feed.last = config.catalog ? await keptCatalog(state.e2s, state.store, { owner: config.catalog }) : null;
    state.config = withCatalog(config, feed.last?.catalog);
    state.cache = await openCache({ shared });
    state.readers = await loadReaders();
    const info = setNode(node);
    newTrust(config.anchor, false);
    if (config.catalog) {
      setTimeout(catalogSoon, 0);
      setInterval(catalogSoon, 600_000);
    }
    return {
      chain: state.spec, node: info, persistent: state.store.persistent,
      config: publicConfig(state.config),
      catalog: feed.last && catalogInfo(feed.last, config.chain),
    };
  },

  /**
   * Starts over from a checkpoint the user accepted: for this session (the light client's
   * state never stored), or remembered in this browser (`remember`: stored as for the
   * shipped anchor, under its own anchor). No anchor: back to the shipped one.
   */
  setAnchor({ anchor, remember = false }) {
    ready();
    newTrust(anchor ?? state.config.anchor, Boolean(anchor) && !remember);
    return true;
  },

  /** The home page's newest headers: `{headers, behind, ended, lcBehind}`. */
  recent({ count }) {
    return onChain((c) => c.recent(count));
  },

  /** The home page's head blocks, not finalized (chain.mjs, `Chain.headBlocks`). */
  headBlocks({ count }) {
    return onChain((c) => c.headBlocks(count));
  },

  /** The block page: `{header, newest, transactions, withdrawals, ommers}`. */
  block({ number }) {
    return onChain((c) => c.block(number));
  },

  /** The transaction page (chain.mjs, `Chain.tx`). */
  tx({ hash, hint }) {
    return onChain((c) => c.tx(hash, hint));
  },

  /** The address page: addr1's claims at once (chain.mjs, `Chain.addressEntries`). */
  addressEntries({ address, before, limit }) {
    return onChain((c) => c.addressEntries(address, { before, limit }));
  },

  /** The address page: the appearances past the finalized index (`Chain.addressHead`). */
  addressHead({ address, above, listed }) {
    return onChain((c) => c.addressHead(address, above, listed));
  },

  /** The address page's balance from state1 (`Chain.balance`). */
  balance({ address }) {
    return onChain((c) => c.balance(address));
  },

  /** The address page's ERC-20 balances, at the newest version with storage or the base block (`Chain.tokenBalances`). */
  tokenBalances({ address, tokens, current }) {
    return onChain((c) => c.tokenBalances(address, tokens, { current }));
  },

  /** An ENS name's address, at state1's base block (`Chain.ens`). */
  ensAddress({ name }) {
    return onChain((c) => c.ens({ name }));
  },

  /** An ENS name's records for the name page, at state1's base block (`Chain.ensProfile`). */
  ensProfile({ name }) {
    return onChain((c) => c.ensProfile(name));
  },

  /** An address's primary ENS name, with its forward check, at state1's base block (`Chain.ens`). */
  ensName({ address, atBase = false }) {
    return onChain((c) => c.ens({ address }, { atBase }));
  },

  /**
   * One request of the JSON-RPC subset (rpc.mjs): `{result}` or `{error: {code, message,
   * data}}`, an error of the request being an answer here and not a failed op.
   */
  rpc({ method, params }) {
    return onChain((c) => rpc.request(c, method, params));
  },

  /** The block the RPC subset's state reads answer at (`Chain.baseBlock`). */
  baseBlock() {
    return onChain((c) => c.baseBlock());
  },

  /**
   * Settles the block that all of the RPC subset's state is read at from now on, also after a
   * new light client: the newest version with contract storage (`Chain.newestState`, by reading
   * `slots` of `probes`), or without `probes` or such a version the base. As `baseBlock`, with
   * `base` (the base's `{block, timestamp}`) and `atBase`: null at a version, else why the
   * base, `{name, message}`.
   */
  stateBlock({ probes = [], slots } = {}) {
    return onChain(async (c) => {
      const use = (at) => {
        state.stateAt = c.stateAt = at;
      };
      use(null);
      const found = await c.baseBlock();
      if (!found || found.noWholeBase) return found;
      const base = { block: found.block, timestamp: found.timestamp };
      if (!probes.length) return { ...found, base, atBase: { name: 'Asked', message: 'asked for' } };
      const { atBase, block, blockHash, timestamp, follower } = await c.newestState(probes, slots);
      if (atBase) return { ...found, base, atBase };
      use({ block, blockHash, follower });
      return { ...found, block, blockHash, timestamp, base, atBase: null };
    });
  },

  /** An `eth_call` at state1's base, whatever `stateBlock` settled on (`Chain.call`). */
  baseCall({ to, data }) {
    return onChain((c) => c.call({ to, data }, { atBase: true }));
  },

  /** The address's newest account, and whether its storage and code are the base's (`Chain.newestAccount`). */
  newestAccount({ address }) {
    return onChain((c) => c.newestAccount(address));
  },

  /** The newest block the RPC subset's logs reach (`Chain.newestLogBlock`). */
  newestLogBlock() {
    return onChain((c) => c.newestLogBlock());
  },

  /** One transaction by its place, with its receipt (`Chain.txAt`). */
  txAt({ number, index }) {
    return onChain((c) => c.txAt({ number, index }));
  },

  /** How far back this node's blocks and address index go (`Chain.historyReach`). */
  historyReach({ fresh = false } = {}) {
    return onChain((c) => c.historyReach({ fresh }));
  },

  /** What an address page row's transaction moved for the address (`Chain.movement`). */
  movement({ address, entry }) {
    return onChain((c) => c.movement(address, entry));
  },

  /** One claim of the address page checked against its block (`Chain.verifyEntry`). */
  verifyEntry({ address, entry }) {
    return onChain((c) => c.verifyEntry(address, entry));
  },

  /**
   * The newest finalized block the light client verified:
   * `{state: {blockNumber, blockHash, finalizedSlot, period, …}, from, behind, finality, epoch}`.
   */
  async trust() {
    ready();
    // A light client replaced meanwhile (a checkpoint accepted) answers for the new one.
    for (;;) {
      const t = state.trust;
      try {
        return await t.refresh(Date.now() / 1000);
      } catch (e) {
        if (!(e instanceof Replaced) || state.trust === t) throw e;
      }
    }
  },

  /**
   * The periods a checkpoint can be set for: those within the weak-subjectivity bound whose
   * bootstrap record lc1 holds (the light client starts from nothing else).
   * `{current, bound, published: [period, …]}`, newest first.
   */
  async anchors({ fresh = false } = {}) {
    ready();
    const current = clock(state.spec, Date.now() / 1000).period;
    // Asked again at most every few minutes, per node (a period's bootstrap appears once),
    // unless asked `fresh`.
    const seen = anchorsSeen;
    if (!fresh && seen && seen.period === current && seen.source === state.source && Date.now() - seen.at < 300_000) return seen.value;
    const bound = state.spec.weakSubjectivityPeriods ?? 0;
    const { chain: chainId, owners: { lc1: owner } } = state.config;
    const ctx = { chainId, owner };
    const periods = Array.from({ length: bound + 1 }, (_, i) => current - i).filter((p) => p >= 0);
    const missing = (e) => {
      if (e instanceof Missing || e?.name === 'Missing') return false;
      throw e;
    };
    // That a record is there: its signed chunk alone (the bootstrap's file, about 25 KB of
    // committee keys, is not read for it).
    const there = await Promise.all(periods.map((p) => {
      const name = `lc1 bootstrap:${p}`;
      return readSoc(state.e2s, state.source, state.e2s.lc1Identifier(chainId, KIND.bootstrap, p), owner, name)
        .then((payload) => (state.e2s.lc1Record(payload, KIND.bootstrap, p), true), missing);
    }));
    const published = periods.filter((_, i) => there[i]);
    // The newest one's block slot, for the user to ask a source they trust for that
    // block's root (the plan, *Routes*, "Which checkpoint"). Read from the record, not
    // verified: the light client verifies it once started from it.
    // Best effort: a failure here (a chunk that does not verify may be the node's moment)
    // costs the hint, not the list.
    let newest = null;
    if (published.length) {
      const p = published[0];
      const ssz = await readObject(state.e2s, state.source, ctx, KIND.bootstrap, p).catch(() => null);
      const slot = ssz ? bootstrapSlot(ssz, p, state.spec.slotsPerPeriod) : null;
      if (slot !== null) newest = { period: p, slot };
    }
    const value = { current, bound, published, newest };
    anchorsSeen = { period: current, source: state.source, at: Date.now(), value };
    return value;
  },

  /**
   * Freedom's connection changed: its budget follows, if Freedom is the source. Returns
   * how long reads still wait under the new budget (0: none wait).
   */
  setFreedomBudget({ connected }) {
    if (state.source?.kind !== 'freedom') return { msLeft: 0 };
    state.node = { ...state.node, connected };
    queue.setBudget(freedomBudget(connected));
    return { msLeft: queue.waitLeft() };
  },
  setNode({ node }) {
    const info = setNode(node);
    // A read of the catalog that failed says nothing of this node: again, after one in flight.
    feed.again = Boolean(feed.reading);
    if (!feed.last?.catalog || feed.last.error) {
      feed.tried = null;
      setTimeout(catalogSoon, 0);
    }
    return info;
  },

  /**
   * The batches `ids` (hex; default the release's) as the newest postage record proves
   * them (docs/lc1-postage.md): a light client of Gnosis Chain (chain 100) synced from the
   * release's `funding.proof` anchor, kept for the worker's life, then lc1.mjs's `postage`.
   * `listed`: the ids come from the publisher's batch-list record, which the record of its
   * interval proves, so a newer record that does not prove them is passed over. Throws when
   * the release names no proofs, or no record within reach verifies.
   */
  async postage({ ids = null, listed = false } = {}) {
    ready();
    const funding = state.config.funding;
    const p = funding?.proof;
    if (!p) throw new Error('this release publishes no postage proofs');
    if (!state.gnosis || state.gnosis.owner !== p.owner || state.gnosis.anchor.period !== p.anchor.period || state.gnosis.anchor.root !== p.anchor.root) {
      state.gnosis?.dispose();
      state.gnosis = new Trust(state.e2s, state.source, { chainId: GNOSIS, owner: p.owner, anchor: p.anchor, store: state.store, walked: true, bound: GNOSIS_DEMO_BOUND });
    }
    const g = state.gnosis;
    if (g.src !== state.source) g.setSource(state.source);
    // The Gnosis client's failures are marked `gnosis`: the page never gives them the advice
    // it gives for the mainnet checkpoint (issue 177). Its age is said here; the rest keep
    // their names (a refusing Freedom node's `Unavailable` moves the page to the next node).
    // A copy carries the mark: the caught error may be shared (a refresh's cached failure).
    try {
      await g.refresh(Date.now() / 1000);
    } catch (e) {
      if (e?.name === 'Stale') throw Object.assign(new Error(`this release's Gnosis anchor is older than the demo's two months (${e.message}): a newer release of the explorer is needed`), { name: 'Stale', gnosis: 'client', worded: true });
      throw markGnosis(e, 'client');
    }
    if (ids !== null && !(Array.isArray(ids) && ids.length && ids.every((id) => typeof id === 'string' && /^[0-9a-f]{64}$/.test(id)))) throw new Error('not a list of batch IDs');
    const batches = ids ?? funding.batches.map((b) => b.id);
    // The clock after the refresh, which can walk for minutes: a record attested meanwhile
    // is not later than it.
    const now = Date.now() / 1000;
    let r;
    try {
      r = await postage(state.e2s, state.source, g.synced, { chainId: GNOSIS, owner: p.owner, now, batches, interval: p.interval, fast: p.fast, strict: !listed });
    } catch (e) {
      throw markGnosis(e, 'records');
    }
    if (!r) throw Object.assign(new Error("The Gnosis publisher's postage records: none of the last hours verifies, the publisher is behind"), { name: 'Missing', gnosis: 'records', worded: true });
    return r;
  },

  /**
   * How full each batch is, from the newest fill record of the release's postage publisher
   * (docs/lc1-postage.md, *Fill records*): its word, signed, not proven. Needs no light
   * client: only the SOC's owner is checked. `null` when no record is within reach (a
   * publisher that writes none).
   */
  async fill() {
    ready();
    const p = state.config.funding?.proof;
    if (!p) throw new Error('this release publishes no postage proofs');
    return fill(state.e2s, state.source, { chainId: GNOSIS, owner: p.owner, now: Date.now() / 1000, interval: p.interval });
  },

  /**
   * The publisher's current batch list (docs/lc1-postage.md, *Batch lists*): its newest
   * batch-list record, `{interval, batches: [{id, label, rolling}]}`, signed, not proven;
   * `null` when none is within reach (a publisher that writes none). Needs no light client:
   * only the SOC's owner is checked.
   */
  async batches() {
    ready();
    const p = state.config.funding?.proof;
    if (!p) throw new Error('this release publishes no postage proofs');
    return batchList(state.e2s, state.source, { chainId: GNOSIS, owner: p.owner, now: Date.now() / 1000, interval: p.interval });
  },

  /** The chain's clock now: `{slot, epoch, period}`. */
  clock() {
    return clock(state.spec, Date.now() / 1000);
  },
};

self.addEventListener('message', async (event) => {
  const m = event.data;
  if (m?.type !== 'call') return;
  try {
    const op = ops[m.op];
    if (!op) throw new Error(`unknown operation ${m.op}`);
    const value = await op(m.args ?? {});
    flushActivity();
    self.postMessage({ type: 'reply', id: m.id, ok: true, value });
  } catch (e) {
    flushActivity();
    // Its records may have moved to another owner.
    if (e?.name === 'Missing' || e?.name === 'TooFarBehind') catalogSoon(true);
    self.postMessage({ type: 'reply', id: m.id, ok: false, error: { name: e?.name ?? 'Error', message: String(e?.message ?? e), progress: e?.progress ?? null, lags: e?.lags === true, gnosis: e?.gnosis ?? null, worded: e?.worded === true } });
  }
});
