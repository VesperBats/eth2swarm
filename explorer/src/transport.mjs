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

/**
 * The node cannot serve this page's reads at all: Freedom's `4900` (Identity & Wallet off,
 * node stopped), or its `4100` (the page's origin may not use `window.swarm`: Freedom on
 * Android permits it only to `https` pages and to `http` on loopback).
 */
export class Unavailable extends Error {
  constructor(message, reason) {
    super(message);
    this.name = 'Unavailable';
    this.reason = reason;
  }
}

/** `Unavailable.reason` of a read method this Freedom Browser does not offer (`4200`). */
export const METHOD_UNSUPPORTED = 'method_unsupported';

/** How many reads one join has in the read queue at most (`MAX_IN_FLIGHT`). */
const JOIN_READS = 16;

/** How many content-addressed chunks a Freedom source keeps for a join that follows. */
const RECENT = 16;

/** How deep a file tree joined from Freedom's chunks may be: 4,096 × 128⁷ bytes is past 2⁵³. */
const JOIN_DEPTH = 8;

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

/** How long a Freedom read may take: its page shim allows `swarm_readData` 300 s. */
export const FREEDOM_TIMEOUT_MS = 300_000;

/** How many times a Freedom read refused for a spent budget goes back in the queue. */
export const RATE_LIMIT_RETRIES = 3;

// Bee answers `GET /chunks` for a chunk it does not have, or cannot reach, with 500 and
// `{"code":500,"message":"read chunk failed"}` (measured on Bee 2.8.3, bee-factory,
// 2026-12-04; `Bee::get_chunk_if_any` in src/swarm/bee.rs takes it as a miss too). The
// gateway answers 404. Up to this many bytes of a 500's body are read to tell them apart.
const ERROR_BODY_CAP = 1024;
const READ_CHUNK_FAILED = 'read chunk failed';

/**
 * A source reading a Bee API at `base` (`https://api.gateway.ethswarm.org`,
 * `http://localhost:1633`, …) through `queue`.
 */
export function httpSource(base, queue, { fetch = globalThis.fetch, timeoutMs = READ_TIMEOUT_MS, priority = () => 0 } = {}) {
  const root = base.replace(/\/+$/, '');
  async function get(path, cap, { chunk = false } = {}) {
    return queue.run(
      cap,
      async () => {
        const response = await fetch(`${root}${path}`, { signal: AbortSignal.timeout(timeoutMs) });
        if (response.status === 404) {
          await response.body?.cancel().catch(() => {});
          return null;
        }
        if (chunk && response.status === 500) {
          let text = '';
          try {
            text = new TextDecoder().decode(await readCapped(response, ERROR_BODY_CAP));
          } catch {
            // a longer body is not Bee's miss
          }
          if (text.includes(READ_CHUNK_FAILED)) return null;
          throw new NodeError(`${root}${path}: HTTP 500`, { status: 500 });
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
    chunk: async (address) => get(`/chunks/${hex32(address)}`, CAP.soc, { chunk: true }),
    bytes: async (reference, length) => get(`/bytes/${hex32(reference)}`, length),
  };
}

function hexBytes(s, len, what) {
  const h = String(s ?? '').replace(/^0x/, '');
  if (h.length !== 2 * len || /[^0-9a-fA-F]/.test(h)) throw new NodeError(`Freedom returned a malformed ${what}`);
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i++) out[i] = parseInt(h.slice(2 * i, 2 * i + 2), 16);
  return out;
}

function spanValue(bytes) {
  return new DataView(bytes.buffer, bytes.byteOffset, 8).getBigUint64(0, true);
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
export function freedomSource(call, queue, { priority = () => 0, timeoutMs = FREEDOM_TIMEOUT_MS } = {}) {
  // One provider call, ended after `timeoutMs` so a request that never settles does not
  // hold a slot of the queue for good. `call` drops its wait on the signal; the provider
  // has no way to cancel, so Freedom may still finish (and count) the read.
  function timed(method, params) {
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(new NodeError(`Freedom Browser: ${method} took longer than ${timeoutMs / 1000} s`)), timeoutMs);
    return new Promise((resolve, reject) => {
      ac.signal.addEventListener('abort', () => reject(ac.signal.reason), { once: true });
      call(method, params, { signal: ac.signal }).then(resolve, reject);
    }).finally(() => clearTimeout(timer));
  }
  // Freedom counts a chunk's payload against the budget, and no bytes for one it did not
  // find (swarm-provider-ipc.js, `consumePermissionFreeReadBudget`): the queue is told, so
  // the cap it reserved beyond that goes back to the window. A file is counted at its
  // size, and one not found keeps that whole charge (below).
  const NOT_FOUND = Symbol('not found');
  // A method this Freedom does not offer (`4200`, "Method not supported"): it is refused
  // before Freedom counts the read against the budget, so its bytes go back to the window
  // (the request stays counted here: one, once per source).
  const UNSUPPORTED = Symbol('unsupported');
  async function read(cap, method, params, tries = 0) {
    try {
      const r = await queue.run(
        cap,
        () => timed(method, params).catch((e) => {
          if (e?.data?.reason === 'chunk_not_found') return NOT_FOUND;
          if (e?.code === 4200) return UNSUPPORTED;
          throw e;
        }),
        // A file not found keeps its whole charge. Freedom counts its root chunk and
        // reserves the rest of its size before it joins it, whatever the join then finds
        // (`handleReadData`); only a missing root chunk costs it nothing, and an answer
        // does not say which. The safe side: at worst the page waits for a minute Freedom
        // has not spent (a file named by a record and not there is rare: `readFile` has
        // most often just read its root chunk).
        { priority: priority(), budgeted: true, used: (v) => (v === UNSUPPORTED ? 0 : v === NOT_FOUND ? (method === 'swarm_readData' ? cap : 0) : v?.data?.length ?? cap) },
      );
      if (r === UNSUPPORTED) {
        console.warn(`Freedom Browser: ${method}: 4200 Method not supported`);
        throw new Unavailable(`Freedom Browser does not offer ${method}`, METHOD_UNSUPPORTED);
      }
      return r === NOT_FOUND ? null : r;
    } catch (e) {
      const reason = e?.data?.reason;
      if (reason === 'rate_limited') {
        // Freedom's window is spent, whatever our count said: the read waits in the queue
        // for the next one, behind the reads already waiting.
        queue.spent();
        if (tries < RATE_LIMIT_RETRIES) return read(cap, method, params, tries + 1);
        throw new RateLimited('Freedom Browser: the read budget is spent');
      }
      if (reason === 'data_too_large') throw new TooLarge(`Freedom Browser: ${e.message}`);
      // Short reasons for the footer; Freedom's own words go to the console. Reads need no
      // `swarm_requestAccess`, so a `4100` on one is the origin refused (checked 2026-12-05).
      if (e instanceof Unavailable) throw e;
      if (e?.code === 4900 || e?.code === 4100) console.warn(`Freedom Browser: ${method}: ${e.code} ${e.message}`);
      if (e?.code === 4900) throw new Unavailable("Freedom's node is not available: Settings → Advanced → Enable Identity & Wallet reads through it", reason);
      if (e?.code === 4100) throw new Unavailable("Freedom Browser does not let this page's origin read through its node", reason);
      if (e instanceof TooLarge || e instanceof NodeError) throw e;
      throw new NodeError(`Freedom Browser: ${e?.message ?? e}`, { reason });
    }
  }
  // Freedom on iOS has no `swarm_readData` (freedom-browser-ios `SwarmRouter.handle`, at
  // 155e3c6, 2026-12-10: `swarm_readChunk` and `swarm_readSingleOwnerChunk` only, anything
  // else `4200`). Once it said so, files are joined here from their chunks.
  let joinFiles = false;
  // The newest content-addressed chunks read: `readFile` reads a file's root chunk for its
  // span just before it asks for the file, and a join takes it from here, not from Freedom
  // again. At most `RECENT` chunks of at most 4 KiB.
  const recent = new Map();
  function remember(reference, c) {
    recent.delete(reference);
    recent.set(reference, c);
    if (recent.size > RECENT) recent.delete(recent.keys().next().value);
    return c;
  }
  async function cac(reference) {
    const c = await read(CAP.chunk, 'swarm_readChunk', { reference });
    return c === null ? null : { span: spanValue(spanBytes(c.span)), data: payload(c.data) };
  }
  // A chunk asked for from outside (`chunk`), kept for a join; a join's own reads are not.
  const wire = (reference, c) => (c === null ? null : concat(spanBytes(c.span), remember(reference, c).data));
  // The file under `reference`, at most `length` bytes, read chunk by chunk down its tree
  // (4,096-byte leaves, 128 references of 32 bytes per intermediate chunk, each child but
  // the last full). Freedom checks each chunk against its address; the shape is checked
  // here, so a node cannot make the page read more than the root's span, which is at most
  // `length`, and the wasm module checks the joined file against `reference`.
  // A missing chunk or a malformed one ends the join: the reads not yet handed to the queue
  // are not made. The whole join has at most `JOIN_READS` reads in the queue at once, at
  // any depth of the tree, so a miss costs at most those and a large file cannot put
  // hundreds of reads ahead of the page's others.
  async function join(reference, length) {
    const root = recent.get(reference) ?? (await cac(reference));
    if (root === null) return null;
    if (root.span > BigInt(length)) throw new TooLarge(`Freedom Browser: the file ${reference} is ${root.span} bytes, more than the ${length} expected`);
    const out = new Uint8Array(Number(root.span));
    let missing = false;
    let failed = false;
    let reading = 0;
    const waiting = [];
    // One read of the join, once fewer than `JOIN_READS` are out; none after a miss or a failure.
    async function slot(address) {
      // A slot freed is handed straight to the first waiter, so the count never passes the cap.
      if (reading >= JOIN_READS) await new Promise((resolve) => waiting.push(resolve));
      else reading++;
      try {
        if (missing || failed) return undefined;
        const c = await cac(address);
        // Said before the slot goes to the next read, which then is not made.
        if (c === null) missing = true;
        return c;
      } catch (e) {
        failed = true;
        throw e;
      } finally {
        const next = waiting.shift();
        if (next) next();
        else reading--;
      }
    }
    async function fill(c, at, depth) {
      if (c.span <= 4096n) {
        if (c.data.length !== Number(c.span)) throw new NodeError(`Freedom Browser: a leaf of ${reference} has ${c.data.length} bytes, not its span's ${c.span}`);
        out.set(c.data, at);
        return;
      }
      let child = 4096n;
      while (child * 128n < c.span) child *= 128n;
      const n = Number((c.span + child - 1n) / child);
      if (depth >= JOIN_DEPTH || c.data.length !== 32 * n) throw new NodeError(`Freedom Browser: a chunk of ${reference} is not a file tree's`);
      const one = async (i) => {
        const span = i < n - 1 ? child : c.span - child * BigInt(n - 1);
        try {
          // null: not there (`slot` said so), undefined: not read after a miss or a failure.
          const k = await slot(hex32(c.data.subarray(32 * i, 32 * i + 32)));
          if (k == null) return;
          if (k.span !== span) throw new NodeError(`Freedom Browser: a chunk of ${reference} spans ${k.span} bytes, not ${span}`);
          await fill(k, at + Number(child) * i, depth + 1);
        } catch (e) {
          // A miss wins: the file is not there, whatever a read still out then says.
          if (missing) return;
          failed = true;
          throw e;
        }
      };
      // At most `JOIN_READS` children of this chunk wait for a slot at once: pending work is
      // bounded per intermediate chunk being filled (16 per level, multiplied across levels),
      // reads in the queue by `JOIN_READS` for the whole join.
      let next = 0;
      const lane = async () => {
        while (next < n && !missing && !failed) await one(next++);
      };
      await Promise.all(Array.from({ length: Math.min(JOIN_READS, n) }, lane));
    }
    try {
      await fill(root, 0, 0);
    } finally {
      recent.delete(reference);
    }
    return missing ? null : out;
  }
  return {
    kind: 'freedom',
    name: 'Freedom Browser',
    // A SOC, or a content-addressed chunk (a file tree's) when Freedom says it is not a
    // SOC: `/chunks` serves both, and Freedom has a method for each. A reader that knows
    // it wants a content-addressed chunk passes `'cac'` and spends one request, not two.
    async chunk(address, kind) {
      const a = hex32(address);
      if (kind === 'cac') return wire(a, await cac(a));
      let r;
      try {
        r = await read(CAP.soc, 'swarm_readSingleOwnerChunk', { address: a });
      } catch (e) {
        if (e.reason !== 'chunk_type_mismatch') throw e;
        return wire(a, await cac(a));
      }
      if (r === null) return null;
      // The wire `/chunks` returns, which the module's SOC check takes.
      return concat(hexBytes(r.identifier, 32, 'identifier'), hexBytes(r.signature, 65, 'signature'), spanBytes(r.span), payload(r.data));
    },
    async bytes(reference, length) {
      const a = hex32(reference);
      // A file larger than the window's whole byte budget cannot be read in one answer
      // (the queue refuses it, as Freedom does with `data_too_large`): it is joined over
      // several windows.
      if (joinFiles || length > (queue.budget?.bytes ?? Infinity)) return join(a, length);
      let r;
      try {
        r = await read(length, 'swarm_readData', { reference: a });
      } catch (e) {
        if (e?.reason !== METHOD_UNSUPPORTED) throw e;
        joinFiles = true;
        return join(a, length);
      }
      if (r === null) return null;
      if (r.data.length > length) throw new TooLarge(`Freedom Browser returned ${r.data.length} bytes, more than the ${length} expected`);
      return r.data;
    },
  };
}
