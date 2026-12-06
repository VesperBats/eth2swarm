// Freedom Browser's `window.swarm` exists only in the page's main thread, not in workers
// (docs/explorer-app-plan.md, *Freedom Browser*). The worker's reads reach it through
// this bridge: the worker posts `{type: 'freedom', id, method, params}`, the main thread
// calls the provider, decodes its base64 answer and transfers the bytes back.

/** The read methods the bridge passes on; anything else is refused in the main thread. */
export const READ_METHODS = new Set(['swarm_readChunk', 'swarm_readSingleOwnerChunk', 'swarm_readData']);

/** Whether `swarm` (the page's `window.swarm`) is Freedom Browser's provider. */
export function isFreedom(swarm) {
  return swarm?.isFreedomBrowser === true && typeof swarm.request === 'function';
}

/** The node states `swarm_getCapabilities` gives a connected origin (`checkSwarmPreFlight`). */
const CONNECTED_REASONS = new Set(['node-stopped', 'node-not-ready', 'ultra-light-mode', 'no-usable-stamps']);

/**
 * Whether this page's origin is connected in Freedom (`swarm_getCapabilities`, which
 * prompts for nothing): true or false, or null when it cannot say: no answer within the
 * timeout, a throw, or an answer that is neither `canPublish: true` nor has a `reason`
 * of `'not-connected'`, null or a known node state. A connected origin reads on the larger budget
 * (`FREEDOM_BUDGET.connected`).
 */
export async function freedomConnected(swarm, timeoutMs = 3000) {
  let timer;
  try {
    // A provider that never answers (its node still starting) must not hold the start.
    const late = new Promise((resolve) => (timer = setTimeout(resolve, timeoutMs, undefined)));
    const r = await Promise.race([swarm.request({ method: 'swarm_getCapabilities' }), late]);
    // Freedom names 'not-connected' before any other reason, and a connected origin's
    // `reason` is null or a node state (`handleGetCapabilities` and `checkSwarmPreFlight`,
    // in its June and December 2026 sources alike). Anything else is unknown: a wrong
    // "connected" would hide the Connect button, a wrong "unknown" costs a click.
    if (r === null || typeof r !== 'object') return null;
    if (r.reason === 'not-connected') return false;
    // `canPublish` needs the connection, whatever the node state.
    return r.canPublish === true || r.reason === null || CONNECTED_REASONS.has(r.reason) ? true : null;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Asks Freedom to connect this page's origin (`swarm_requestAccess`): Freedom shows its
 * own prompt, once per origin. True once connected; false if the user declined.
 */
export async function connectFreedom(swarm) {
  try {
    const r = await swarm.request({ method: 'swarm_requestAccess' });
    return r?.connected === true;
  } catch (e) {
    if (e?.code === 4001) return false;
    throw e;
  }
}

function decode64(s) {
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** Main thread: answers the worker's Freedom reads with `swarm.request`. Returns a function that stops it. */
export function serveFreedom(worker, swarm) {
  async function onMessage(event) {
    const m = event.data;
    if (m?.type !== 'freedom') return;
    try {
      if (!READ_METHODS.has(m.method)) throw Object.assign(new Error(`not a read: ${m.method}`), { code: 4200 });
      const r = await swarm.request({ method: m.method, params: m.params });
      if (r?.encoding !== 'base64' || typeof r.data !== 'string') throw new Error('Freedom returned no base64 data');
      const data = decode64(r.data);
      // `span` may be a BigInt, which structured clone carries; keep only what the reader uses.
      const result = { data, span: r.span, identifier: r.identifier, signature: r.signature };
      worker.postMessage({ type: 'freedom', id: m.id, ok: true, result }, [data.buffer]);
    } catch (e) {
      worker.postMessage({
        type: 'freedom',
        id: m.id,
        ok: false,
        error: { code: e?.code, message: String(e?.message ?? e), data: e?.data ? { reason: e.data.reason } : undefined },
      });
    }
  }
  worker.addEventListener('message', onMessage);
  return () => worker.removeEventListener('message', onMessage);
}

/**
 * Worker: `(method, params, {signal}) => Promise<result>` over `port` (the worker's global
 * scope). An aborted call stops waiting and forgets its id; a late answer is dropped.
 */
export function freedomCaller(port) {
  const pending = new Map();
  let next = 1;
  port.addEventListener('message', (event) => {
    const m = event.data;
    if (m?.type !== 'freedom' || !pending.has(m.id)) return;
    const { resolve, reject } = pending.get(m.id);
    pending.delete(m.id);
    if (m.ok) resolve(m.result);
    else reject(Object.assign(new Error(m.error?.message ?? 'Freedom Browser: no answer'), { code: m.error?.code, data: m.error?.data }));
  });
  return (method, params, { signal } = {}) =>
    new Promise((resolve, reject) => {
      if (signal?.aborted) return reject(signal.reason);
      const id = next++;
      const forget = () => {
        pending.delete(id);
        reject(signal.reason);
      };
      signal?.addEventListener('abort', forget, { once: true });
      const done = () => signal?.removeEventListener('abort', forget);
      pending.set(id, {
        resolve: (v) => (done(), resolve(v)),
        reject: (e) => (done(), reject(e)),
      });
      port.postMessage({ type: 'freedom', id, method, params });
    });
}
