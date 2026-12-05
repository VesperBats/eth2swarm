// The explorer's worker (docs/explorer-app-plan.md, *Code layout in the browser*): it
// holds the wasm module and the read queue, does every read, and hands the page verified
// values only.
//
// Messages from the page: `{type: 'call', id, op, args}`, answered with
// `{type: 'reply', id, ok, value}` or `{…, ok: false, error: {name, message}}`. Events the
// page did not ask for: `{type: 'event', name, …}`. Freedom reads go out as
// `{type: 'freedom', …}` (freedom.mjs).

import { load } from '../wasm/e2s.mjs';
import { clock } from '../wasm/lc1.mjs';
import { ReadQueue, FREEDOM_BUDGET } from './queue.mjs';
import { httpSource, freedomSource } from './transport.mjs';
import { freedomCaller } from './freedom.mjs';
import { openStore } from './store.mjs';
import { Trust, Replaced } from './trust.mjs';

// One queue for the worker's life: its limits hold over every node, and Freedom's window
// is remembered across node changes (setBudget).
const queue = new ReadQueue({ onWait: (ms) => event('budget', { msLeft: ms }) });
const state = { e2s: null, spec: null, config: null, source: null, store: null, trust: null };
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
  return { kind: state.source.kind, name: state.source.name };
}

function ready() {
  if (!state.trust) throw new Error('the explorer is still starting (or did not start): reload the page');
}

function newTrust(anchor, sessionAnchor) {
  state.trust?.dispose();
  const { chain, owners } = state.config;
  state.trust = new Trust(state.e2s, state.source, { chainId: chain, owner: owners.lc1, anchor, store: state.store, sessionAnchor });
}

const ops = {
  async init({ config, node, shared }) {
    const wasm = await fetch(new URL('../wasm/ethswarm_wasm.wasm', import.meta.url));
    if (!wasm.ok) throw new Error(`the wasm module did not load: HTTP ${wasm.status}`);
    state.e2s = await load(new Uint8Array(await wasm.arrayBuffer()));
    state.spec = state.e2s.chain(config.chain);
    state.config = config;
    state.store = await openStore({ shared });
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
    self.postMessage({ type: 'reply', id: m.id, ok: false, error: { name: e?.name ?? 'Error', message: String(e?.message ?? e) } });
  }
});
