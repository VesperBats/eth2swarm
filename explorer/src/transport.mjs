// Where the worker's reads go (docs/explorer-app-plan.md, *Which Bee API the app reads
// from*): a Bee API over HTTP (the public gateway, the page's own node, a local node), or
// Freedom Browser's own node through `window.swarm`, which only the main thread has.
//
// A source has the shape `crates/wasm/js/lc1.mjs` reads through:
//
//   chunk(address)            -> Uint8Array | null   `GET /chunks/<address>`: a SOC
//                                                    (identifier ‖ signature ‖ span ‖ payload)
//                                                    or a content-addressed chunk (span ‖ payload)
//   bytes(reference, length)  -> Uint8Array | null   a file, at most `length` bytes
//
// null means "not there". Nothing a source returns is trusted: the wasm module checks
// every answer against what was asked for.

import { CAP, TooLarge, readCapped } from './queue.mjs';

/** The node answered with something other than the object or "not found". */
export class NodeError extends Error {
  constructor(message, { status, reason } = {}) {
    super(message);
    this.name = 'NodeError';
    this.status = status;
    this.reason = reason;
  }
}

/** Freedom's read budget for this window is spent. */
export class RateLimited extends Error {
  constructor(message) {
    super(message);
    this.name = 'RateLimited';
  }
}

/** The node cannot serve reads at all (Freedom's `4900`: Identity & Wallet off, node stopped). */
export class Unavailable extends Error {
  constructor(message, reason) {
    super(message);
    this.name = 'Unavailable';
    this.reason = reason;
  }
}

/** `0x…` hex or bytes, as 64 lowercase hex digits without `0x`. */
export function hex32(v) {
  let s;
  if (v instanceof Uint8Array) s = Array.from(v, (x) => x.toString(16).padStart(2, '0')).join('');
  else s = String(v).replace(/^0x/, '').toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(s)) throw new TypeError(`not a 32-byte reference: ${v}`);
  return s;
}

/** How long one HTTP read may take: the gateway took up to 17 s for an existing chunk (measured). */
export const READ_TIMEOUT_MS = 60_000;

/**
 * A source reading a Bee API at `base` (`https://api.gateway.ethswarm.org`,
 * `http://localhost:1633`, …) through `queue`.
 */
export function httpSource(base, queue, { fetch = globalThis.fetch, timeoutMs = READ_TIMEOUT_MS, priority = () => 0 } = {}) {
  const root = base.replace(/\/+$/, '');
  async function get(path, cap) {
    return queue.run(
      cap,
      async () => {
        const response = await fetch(`${root}${path}`, { signal: AbortSignal.timeout(timeoutMs) });
        if (response.status === 404) {
          await response.body?.cancel().catch(() => {});
          return null;
        }
        if (!response.ok) {
          await response.body?.cancel().catch(() => {});
          throw new NodeError(`${root}${path}: HTTP ${response.status}`, { status: response.status });
        }
        return readCapped(response, cap);
      },
      { priority: priority() },
    );
  }
  return {
    kind: 'http',
    name: root,
    chunk: (address) => get(`/chunks/${hex32(address)}`, CAP.soc),
    bytes: (reference, length) => get(`/bytes/${hex32(reference)}`, length),
  };
}

/** Bytes of standard base64. */
export function fromBase64(s) {
  if (typeof s !== 'string') throw new TypeError('expected base64');
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function hexBytes(s, len, what) {
  const h = String(s ?? '').replace(/^0x/, '');
  if (h.length !== 2 * len || /[^0-9a-fA-F]/.test(h)) throw new NodeError(`Freedom returned a malformed ${what}`);
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i++) out[i] = parseInt(h.slice(2 * i, 2 * i + 2), 16);
  return out;
}

function spanBytes(span) {
  let v;
  try {
    v = BigInt(span);
  } catch {
    throw new NodeError(`Freedom returned a malformed span: ${span}`);
  }
  if (v < 0n || v >= 1n << 64n) throw new NodeError(`Freedom returned a span out of range: ${span}`);
  const b = new Uint8Array(8);
  new DataView(b.buffer).setBigUint64(0, v, true);
  return b;
}

// A chunk's payload is at most 4,096 bytes; Freedom's answer is held to that as a stream
// read from a Bee node is held to its cap.
function payload(data) {
  if (data.length > 4096) throw new TooLarge(`Freedom returned a chunk payload of ${data.length} bytes`);
  return data;
}

function concat(...parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

/**
 * A source reading through Freedom Browser's `window.swarm` (*Freedom Browser*): `call`
 * is `(method, params) => Promise<result>`, the main thread's transport (freedom.mjs),
 * rejecting with `{code, data: {reason}}` as the provider does, and returning `data` as
 * bytes already decoded. The answers are rebuilt into what `/chunks` and `/bytes` return,
 * so the wasm module checks them the same way.
 */
export function freedomSource(call, queue, { priority = () => 0 } = {}) {
  async function read(cap, method, params) {
    try {
      return await queue.run(cap, () => call(method, params), { priority: priority() });
    } catch (e) {
      const reason = e?.data?.reason;
      if (reason === 'chunk_not_found') return null;
      if (reason === 'rate_limited') {
        queue.spent();
        throw new RateLimited('Freedom Browser: the read budget of this minute is spent');
      }
      if (reason === 'data_too_large') throw new TooLarge(`Freedom Browser: ${e.message}`);
      if (e?.code === 4900) throw new Unavailable(`Freedom Browser's node is not available: ${e.message}`, reason);
      if (e instanceof TooLarge) throw e;
      throw new NodeError(`Freedom Browser: ${e?.message ?? e}`, { reason });
    }
  }
  return {
    kind: 'freedom',
    name: 'Freedom Browser',
    // A SOC, or a content-addressed chunk (a file tree's) when Freedom says it is not a
    // SOC: `/chunks` serves both, and Freedom has a method for each.
    async chunk(address) {
      const a = hex32(address);
      let r;
      try {
        r = await read(CAP.soc, 'swarm_readSingleOwnerChunk', { address: a });
      } catch (e) {
        if (e.reason !== 'chunk_type_mismatch') throw e;
        const c = await read(CAP.chunk, 'swarm_readChunk', { reference: a });
        return c === null ? null : concat(spanBytes(c.span), payload(c.data));
      }
      if (r === null) return null;
      // The wire `/chunks` returns, which the module's SOC check takes.
      return concat(hexBytes(r.identifier, 32, 'identifier'), hexBytes(r.signature, 65, 'signature'), spanBytes(r.span), payload(r.data));
    },
    async bytes(reference, length) {
      const r = await read(length, 'swarm_readData', { reference: hex32(reference) });
      if (r === null) return null;
      if (r.data.length > length) throw new TooLarge(`Freedom Browser returned ${r.data.length} bytes, more than the ${length} expected`);
      return r.data;
    },
  };
}
