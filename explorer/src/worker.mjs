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

const state = { e2s: null, spec: null, config: null, queue: null, source: null };
const callFreedom = freedomCaller(self);

function event(name, fields) {
  self.postMessage({ type: 'event', name, ...fields });
}

function setNode(node) {
  // Freedom's larger budget needs the origin connected (`swarm_requestAccess`), which the
  // settings part asks for; until then the unconnected one.
  const budget = node.kind === 'freedom' ? FREEDOM_BUDGET.unconnected : null;
  state.queue = new ReadQueue({ budget, onWait: (ms) => event('budget', { msLeft: ms }) });
  state.source = node.kind === 'freedom' ? freedomSource(callFreedom, state.queue) : httpSource(node.url, state.queue);
  return { kind: state.source.kind, name: state.source.name };
}

const ops = {
  async init({ config, node }) {
    const wasm = await fetch(new URL('../wasm/ethswarm_wasm.wasm', import.meta.url));
    if (!wasm.ok) throw new Error(`the wasm module did not load: HTTP ${wasm.status}`);
    state.e2s = await load(new Uint8Array(await wasm.arrayBuffer()));
    state.spec = state.e2s.chain(config.chain);
    state.config = config;
    return { chain: state.spec, node: setNode(node) };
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
