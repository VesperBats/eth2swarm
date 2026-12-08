// How long the release's postage batches are paid for (docs/explorer-app.md, *Batch
// funding*), read from Swarm's PostageStamp contract on Gnosis Chain through a public RPC.
// The light client does not check these numbers: they come from Gnosis, not Ethereum, and
// the RPC could lie. Nothing here signs or sends a transaction.

/** PostageStamp on Gnosis Chain (chain 100), the contract Bee 2.x uses. */
export const POSTAGE = '0x45a1502382541cd610cc9068e88727426b696293';

/** Public Gnosis RPCs that allow reads from a web page (CORS), tried in order. */
export const GNOSIS_RPC = ['https://rpc.gnosischain.com', 'https://gnosis-rpc.publicnode.com'];

/** Gnosis Chain's block time, in seconds. */
export const BLOCK_SECONDS = 5;
/** Gnosis blocks in a day: 17,280. */
export const DAY_BLOCKS = 86400 / BLOCK_SECONDS;

// The price oracle (PriceOracle.sol) changes the price once per 152-block round, by at
// most a factor of 1049417 / 1048576 (+0.080 %) a round.
const ROUND_BLOCKS = 152;
const MAX_RISE = 1049417 / 1048576;

/** Below this many days a batch is shown as needing a top-up soon, and below `CRITICAL_DAYS` urgently. */
export const LOW_DAYS = 7;
export const CRITICAL_DAYS = 2;

/** The lifetime the "top up to" column reaches. */
export const TARGET_DAYS = 30;

// Function selectors: the first four bytes of keccak256 of each signature.
const LAST_PRICE = '0x053f14da'; // lastPrice()
const REMAINING = '0xd71ba7c4'; // remainingBalance(bytes32)
const BATCHES = '0xc81e25ab'; // batches(bytes32): owner, depth, bucketDepth, immutable, normalisedBalance, lastUpdatedBlockNumber

const BATCH_ID = /^(0x)?[0-9a-fA-F]{64}$/;

// An RPC a page can read from: https, or http on this machine (a test chain).
function rpcUrl(u) {
  if (typeof u !== 'string') return false;
  try {
    const url = new URL(u);
    return url.protocol === 'https:' || (url.protocol === 'http:' && ['localhost', '127.0.0.1'].includes(url.hostname));
  } catch {
    return false;
  }
}

/**
 * The config's `funding` (index.html's `e2s-config`), checked: `{batches: [{dataset, batch}],
 * rpc?, contract?}`, `dataset` a label (`blocks1`, `webapp`), `batch` a postage batch ID.
 * Returns `{batches, rpc, contract}` with IDs as lowercase hex without `0x`, or null when
 * the config names none. Throws on anything else.
 */
export function parseFunding(f) {
  if (f === undefined || f === null) return null;
  if (typeof f !== 'object' || Array.isArray(f)) throw new Error('config: funding is not an object');
  if (!Array.isArray(f.batches) || !f.batches.length) throw new Error('config: funding: batches is not a list of batches');
  const seen = new Set();
  const batches = f.batches.map((b, i) => {
    if (typeof b !== 'object' || b === null) throw new Error(`config: funding batch ${i} is not an object`);
    if (typeof b.dataset !== 'string' || !/^[\w .-]{1,40}$/.test(b.dataset)) throw new Error(`config: funding batch ${i}: dataset is not a short label`);
    if (typeof b.batch !== 'string' || !BATCH_ID.test(b.batch)) throw new Error(`config: funding batch ${i}: not a 32-byte batch ID`);
    const id = b.batch.replace(/^0x/, '').toLowerCase();
    if (seen.has(id)) throw new Error(`config: funding batch ${i}: batch ${id} is listed twice`);
    seen.add(id);
    return { dataset: b.dataset, id };
  });
  let rpc = GNOSIS_RPC;
  if (f.rpc !== undefined) {
    if (!Array.isArray(f.rpc) || !f.rpc.length || !f.rpc.every(rpcUrl)) {
      throw new Error('config: funding: rpc is not a list of https URLs (http only on localhost)');
    }
    rpc = f.rpc;
  }
  let contract = POSTAGE;
  if (f.contract !== undefined) {
    if (typeof f.contract !== 'string' || !/^0x[0-9a-fA-F]{40}$/.test(f.contract)) throw new Error('config: funding: contract is not an address');
    contract = f.contract.toLowerCase();
  }
  return { batches, rpc, contract };
}

// The 32-byte words of an eth_call's result, at least `min` of them.
function words(hex, min) {
  if (typeof hex !== 'string' || !/^0x([0-9a-fA-F]{64})*$/.test(hex) || (hex.length - 2) / 64 < min) throw new Error(`not the ABI result expected: ${String(hex).slice(0, 80)}`);
  const out = [];
  for (let i = 2; i < hex.length; i += 64) out.push(BigInt('0x' + hex.slice(i, i + 64)));
  return out;
}

/** A call the contract reverted. */
class Reverted extends Error {}

/**
 * One JSON-RPC `eth_call` of `data` to `to` at `url`, its result hex. A revert or an RPC
 * error throws.
 */
async function ethCall(fetchFn, url, to, data, signal) {
  const r = await fetchFn(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'eth_call', params: [{ to, data }, 'latest'] }),
    cache: 'no-store',
    signal,
  });
  if (!r.ok) throw new Error(`HTTP ${r.status}`);
  const j = await r.json();
  if (j.error) throw j.error.code === 3 || /revert/i.test(j.error.message ?? '') ? new Reverted(j.error.message) : new Error(j.error.message ?? 'an RPC error');
  return j.result;
}

/**
 * Reads the price and every batch of `funding` (`parseFunding`) through the first of its
 * RPCs that answers all of them. Returns `{rpc, price, batches: [{dataset, id, exists,
 * depth, immutable, remaining}], at}` (`price` and `remaining` in PLUR per chunk, per block
 * and in all; `at` the time of the read in ms). Throws, naming each RPC's failure, when
 * none answers.
 */
export async function readFunding(funding, { fetchFn = globalThis.fetch.bind(globalThis), now = Date.now, timeoutMs = 15000 } = {}) {
  const errors = [];
  for (const url of funding.rpc) {
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(new Error(`no answer within ${timeoutMs / 1000} s`)), timeoutMs);
    try {
      const call = (data) => ethCall(fetchFn, url, funding.contract, data, ac.signal);
      const [price, ...stored] = await Promise.all([call(LAST_PRICE), ...funding.batches.map((b) => call(BATCHES + b.id))]);
      const p = words(price, 1)[0];
      if (!p) throw new Error('the contract reports no price');
      // An expired batch is deleted from the contract (owner 0), and remainingBalance of a
      // batch that is not there reverts: only the others are asked.
      const batches = await Promise.all(funding.batches.map(async (b, i) => {
        const [owner, depth, , immutable] = words(stored[i], 6);
        const gone = { ...b, exists: false, depth: null, immutable: false, remaining: 0n };
        if (owner === 0n) return gone;
        if (depth > 64n) throw new Error(`batch ${b.id}: depth ${depth}`);
        let remaining;
        try {
          remaining = words(await call(REMAINING + b.id), 1)[0];
        } catch (e) {
          // Expired and deleted since batches() was read, or a node behind the one that
          // answered it: gone only if batches() now agrees, else the next RPC is asked.
          if (e instanceof Reverted && words(await call(BATCHES + b.id), 6)[0] === 0n) return gone;
          throw e;
        }
        return { ...b, exists: true, depth: Number(depth), immutable: immutable === 1n, remaining };
      }));
      return { rpc: url, price: p, batches, at: now() };
    } catch (e) {
      errors.push(`${new URL(url).host}: ${e?.message ?? e}`);
    } finally {
      clearTimeout(timer);
    }
  }
  throw new Error(`no Gnosis RPC answered (${errors.join('; ')})`);
}

/**
 * Blocks until a balance of `remaining` per chunk runs out if the price rises as fast as
 * the oracle allows every round, starting at `price`: the worst case.
 */
export function worstBlocks(remaining, price) {
  const r = Number(remaining) / Number(price);
  if (!(r > 0)) return 0;
  // Rounds n with ROUND_BLOCKS · (g^n − 1)/(g − 1) = r.
  const n = Math.log(1 + (r * (MAX_RISE - 1)) / ROUND_BLOCKS) / Math.log(MAX_RISE);
  return Math.floor(n * ROUND_BLOCKS);
}

/**
 * What the settings show for a read (`readFunding`): one row per batch, the batch that runs
 * out first on top. Each has `days` (at today's price), `worstDays`, `until` and
 * `worstUntil` (ms), `costPerDay` and `topUp` (PLUR for the whole batch: a day at today's
 * price, and what brings it to `TARGET_DAYS`) and `status`: 'expired', 'critical', 'low'
 * or 'ok'. `total` is the cost of a day of every live batch, in PLUR.
 */
export function fundingRows(read) {
  const { price, at } = read;
  const rows = read.batches.map((b) => {
    if (!b.exists || b.remaining === 0n) {
      return { ...b, status: 'expired', days: 0, worstDays: 0, until: null, worstUntil: null, costPerDay: null, topUp: null };
    }
    const chunks = 1n << BigInt(b.depth);
    const blocks = b.remaining / price;
    const worst = worstBlocks(b.remaining, price);
    const days = Number(blocks) / DAY_BLOCKS;
    const target = BigInt(TARGET_DAYS * DAY_BLOCKS);
    return {
      ...b,
      days,
      worstDays: worst / DAY_BLOCKS,
      until: at + Number(blocks) * BLOCK_SECONDS * 1000,
      worstUntil: at + worst * BLOCK_SECONDS * 1000,
      costPerDay: price * BigInt(DAY_BLOCKS) * chunks,
      topUp: blocks >= target ? 0n : (target - blocks) * price * chunks,
      status: days < CRITICAL_DAYS ? 'critical' : days < LOW_DAYS ? 'low' : 'ok',
    };
  });
  rows.sort((a, b) => a.days - b.days);
  const total = rows.reduce((s, r) => s + (r.costPerDay ?? 0n), 0n);
  return { rows, total };
}

/** PLUR (10^16 to the BZZ) as "1.54 xBZZ", rounded to `places` decimals. */
export function bzz(plur, places = 2) {
  const scale = 10n ** BigInt(16 - places);
  const v = (BigInt(plur) + scale / 2n) / scale; // round half up
  const s = v.toString().padStart(places + 1, '0');
  return `${s.slice(0, -places)}.${s.slice(-places)} xBZZ`;
}
