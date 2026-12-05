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

/** Worker: `(method, params) => Promise<result>` over `port` (the worker's global scope). */
export function freedomCaller(port) {
  const pending = new Map();
  let next = 1;
  port.addEventListener('message', (event) => {
    const m = event.data;
    if (m?.type !== 'freedom' || !pending.has(m.id)) return;
    const { resolve, reject } = pending.get(m.id);
    pending.delete(m.id);
    if (m.ok) resolve(m.result);
    else reject(Object.assign(new Error(m.error.message), { code: m.error.code, data: m.error.data }));
  });
  return (method, params) =>
    new Promise((resolve, reject) => {
      const id = next++;
      pending.set(id, { resolve, reject });
      port.postMessage({ type: 'freedom', id, method, params });
    });
}
