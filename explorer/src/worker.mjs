// The explorer's worker (docs/explorer-app-plan.md, *Code layout in the browser*): it
// holds the wasm module and the read queue, does every read, and hands the page verified
// values only, but for the upload progress of a page that waits (chain.mjs, `#progress`).
//
// Messages from the page: `{type: 'call', id, op, args}`, answered with
// `{type: 'reply', id, ok, value}` or `{…, ok: false, error: {name, message, progress}}`
// (`progress` on a `Missing` of blocks1 that waits, else absent). Events the
// page did not ask for: `{type: 'event', name, …}`. Freedom reads go out as
// `{type: 'freedom', …}` (freedom.mjs).

import { load } from '../wasm/e2s.mjs';
import { clock, checkSummaries } from '../wasm/lc1.mjs';
import { ReadQueue, FREEDOM_BUDGET } from './queue.mjs';
import { httpSource, freedomSource } from './transport.mjs';
import { freedomCaller } from './freedom.mjs';
import { openStore } from './store.mjs';
import { Trust, Replaced } from './trust.mjs';
import { Chain } from './chain.mjs';
import { Blocks1 } from '../wasm/blocks1.mjs';

// One queue for the worker's life: its limits hold over every node, and Freedom's window
// is remembered across node changes (setBudget).
const queue = new ReadQueue({ onWait: (ms) => event('budget', { msLeft: ms }) });
const state = { e2s: null, spec: null, config: null, source: null, store: null, trust: null, readers: null, chain: null };

// M7b's readers (docs/wasm-readers.md). blocks1.mjs is part of every build; tx1.mjs is
// optional until M7b ships it, and a load failure other than its absence is reported.
async function loadReaders() {
  // Browsers word a failed import differently: the file's presence is asked first.
  let Tx1 = null;
  const there = await fetch(new URL('../wasm/tx1.mjs', import.meta.url), { method: 'HEAD' }).then((r) => r.ok, () => false);
  if (there) {
    try {
      Tx1 = (await import('../wasm/tx1.mjs')).Tx1;
    } catch (e) {
      console.warn('tx1.mjs did not load:', e);
    }
  }
  return { Blocks1, Tx1, checkSummaries };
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

function setNode(node) {
  // Freedom's larger budget needs the origin connected (`swarm_requestAccess`), which the
  // settings part asks for; until then the unconnected one.
  // Reads already waiting in the queue keep the source they were made for.
  queue.setBudget(node.kind === 'freedom' ? FREEDOM_BUDGET.unconnected : null);
  state.source = node.kind === 'freedom' ? freedomSource(callFreedom, queue) : httpSource(node.url, queue);
  state.trust?.setSource(state.source);
  state.chain?.setSource(state.source);
  return { kind: state.source.kind, name: state.source.name };
}

function ready() {
  if (!state.trust) throw new Error('the explorer is still starting (or did not start): reload the page');
}

function newTrust(anchor, sessionAnchor) {
  state.trust?.dispose();
  state.chain?.dispose();
  const { chain: chainId, owners } = state.config;
  state.trust = new Trust(state.e2s, state.source, { chainId, owner: owners.lc1, anchor, store: state.store, sessionAnchor });
  state.chain = state.readers
    ? new Chain({ e2s: state.e2s, src: state.source, config: state.config, trust: state.trust, readers: state.readers })
    : null;
}

const ops = {
  async init({ config, node, shared }) {
    const wasm = await fetch(new URL('../wasm/ethswarm_wasm.wasm', import.meta.url));
    if (!wasm.ok) throw new Error(`the wasm module did not load: HTTP ${wasm.status}`);
    state.e2s = await load(new Uint8Array(await wasm.arrayBuffer()));
    state.spec = state.e2s.chain(config.chain);
    state.config = config;
    state.store = await openStore({ shared });
    state.readers = await loadReaders();
    const info = setNode(node);
    newTrust(config.anchor, false);
    return { chain: state.spec, node: info, persistent: state.store.persistent };
  },

  /** Starts over from a checkpoint the user accepted for this session (never stored). */
  setAnchor({ anchor }) {
    ready();
    newTrust(anchor ?? state.config.anchor, Boolean(anchor));
    return true;
  },

  /** The home page's newest headers: `{headers, behind, ended, lcBehind}`. */
  recent({ count }) {
    return onChain((c) => c.recent(count));
  },

  /** The block page: `{header, newest, transactions, withdrawals, ommers}`. */
  block({ number }) {
    return onChain((c) => c.block(number));
  },

  /** The transaction page (chain.mjs, `Chain.tx`). */
  tx({ hash, hint }) {
    return onChain((c) => c.tx(hash, hint));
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

  setNode({ node }) {
    return setNode(node);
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
    self.postMessage({ type: 'reply', id: m.id, ok: true, value });
  } catch (e) {
    self.postMessage({ type: 'reply', id: m.id, ok: false, error: { name: e?.name ?? 'Error', message: String(e?.message ?? e), progress: e?.progress ?? null } });
  }
});
