// How long the release's postage batches are paid for (docs/explorer-app.md, *Batch
// funding*), from Swarm's PostageStamp contract on Gnosis Chain: verified, from the hourly
// postage records of the release's Gnosis light client (docs/lc1-postage.md, the worker's
// `postage`, `provenFunding` here), or through an RPC the visitor chose (their own, or the
// release's public ones), which nothing checks. Nothing here signs or sends a transaction.

import { readCapped } from './queue.mjs';
import { isLoopback } from './node.mjs';

/** PostageStamp on Gnosis Chain (chain 100), the contract Bee 2.x uses. */
export const POSTAGE = '0x45a1502382541cd610cc9068e88727426b696293';

/** Gnosis's own public RPC, which a wallet that does not know the chain is also offered (wallet.mjs, `GNOSIS_CHAIN`). */
export const GNOSIS_OWN_RPC = 'https://rpc.gnosischain.com';
/** Public Gnosis RPCs that allow reads from a web page (CORS), tried in order. */
export const GNOSIS_RPC = [GNOSIS_OWN_RPC, 'https://gnosis-rpc.publicnode.com'];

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

/**
 * The chunks this project's streaming publishers (`follow`, `head`) keep free in a bucket of
 * `capacity` before they stop (`FillCheck` in src/sink.rs) at the default `--max-fill` 0.9:
 * a tenth of it, at least 16 (`MIN_FREE`) but at most half. Another `--max-fill`, or a
 * one-off upload without the check (`state1-upload`, `addr import`), stops elsewhere: the
 * page says "by default".
 */
export function publisherReserve(capacity) {
  return Math.max(Math.ceil(capacity / 10), Math.min(16, Math.floor(capacity / 2)));
}

/**
 * A batch's fullest bucket from the publisher's fill record (docs/lc1-postage.md, *Fill
 * records*): `{utilization, capacity}`. The fullest bucket decides, not an average: uploads
 * stop when any one bucket is full.
 * - 'full': the bucket holds no more chunks, or so few more that this project's streaming
 *   publishers stop stamping on the batch at their default (`publisherReserve`).
 * - 'nearly': 70 % of the bucket or more, where the operator's scripts warn
 *   (scripts/mainnet/batch-watch.sh).
 * - else 'room'.
 */
export function fillStatus({ utilization, capacity }) {
  if (utilization + publisherReserve(capacity) > capacity) return 'full';
  if (utilization * 10 >= capacity * 7) return 'nearly';
  return 'room';
}

/** The lifetime the "top up to" column reaches. */
export const TARGET_DAYS = 30;

// Function selectors: the first four bytes of keccak256 of each signature.
export const LAST_PRICE = '0x053f14da'; // lastPrice()
export const TOTAL_OUT = '0x51b17cd0'; // currentTotalOutPayment()
export const BATCHES = '0xc81e25ab'; // batches(bytes32): owner, depth, bucketDepth, immutable, normalisedBalance, lastUpdatedBlockNumber

const BATCH_ID = /^(0x)?[0-9a-fA-F]{64}$/;
export const BZZ_TOKEN = '0x420fc4db'; // bzzToken()
export const BALANCE_OF = '0x70a08231'; // balanceOf(address)
/** The wallet warning: fewer days of rolling batches left than this. */
export const WALLET_LOW_DAYS = 30;

/** An amount of xBZZ in decimal ("0.19", "5") as PLUR; null when it is not one. */
export function parseBzz(s) {
  if (typeof s !== 'string' || !/^(\d+(\.\d{0,16})?|\.\d{1,16})$/.test(s.trim())) return null;
  const [w, f = ''] = s.trim().split('.');
  return BigInt(w || '0') * 10n ** 16n + BigInt((f + '0'.repeat(16)).slice(0, 16));
}

/** An RPC a page can read from: https, or http on this machine (Myotis, a test chain). */
export function rpcUrl(u) {
  if (typeof u !== 'string') return false;
  try {
    const url = new URL(u);
    if (url.username || url.password) return false; // fetch refuses credentials in a URL
    return url.protocol === 'https:' || (url.protocol === 'http:' && isLoopback(u));
  } catch {
    return false;
  }
}

/**
 * The config's `funding` (index.html's `e2s-config`), checked: `{batches: [{dataset, batch}],
 * rpc?, contract?, proof?}`, `dataset` a label (`blocks1`, `webapp`), `batch` a postage
 * batch ID, `proof` the Gnosis light client whose postage records prove the batches:
 * `{owner, anchor: {period, root}, interval?}` (docs/lc1-postage.md; `interval` the
 * publisher's epochs between records, default an hour; `fast` the epochs a reader looks
 * back first, when the publisher writes a record every epoch), `wallet` the node wallet that
 * pays the publisher's rolling batches: `{address, label, perDay}` (docs/rolling-batches.md;
 * `perDay` its expected spend, xBZZ in decimal). Returns `{batches, rpc, contract, proof,
 * wallet}` with IDs as lowercase hex without `0x` (`proof`, `wallet` null when not given),
 * or null when the config names no batch. Throws on anything else.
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
      throw new Error('config: funding: rpc is not a list of https URLs (http only on this machine), without a user name or password');
    }
    rpc = f.rpc;
  }
  let contract = POSTAGE;
  if (f.contract !== undefined) {
    if (typeof f.contract !== 'string' || !/^0x[0-9a-fA-F]{40}$/.test(f.contract)) throw new Error('config: funding: contract is not an address');
    contract = f.contract.toLowerCase();
  }
  let proof = null;
  if (f.proof !== undefined) {
    const p = f.proof;
    if (typeof p !== 'object' || p === null) throw new Error('config: funding: proof is not an object');
    if (typeof p.owner !== 'string' || !/^0x[0-9a-fA-F]{40}$/.test(p.owner)) throw new Error('config: funding: proof: owner is not an address');
    const a = p.anchor;
    if (typeof a !== 'object' || a === null || !Number.isSafeInteger(a.period) || a.period < 0 || typeof a.root !== 'string' || !/^0x[0-9a-fA-F]{64}$/.test(a.root)) {
      throw new Error('config: funding: proof: the anchor needs a period and a 32-byte root');
    }
    if (contract !== POSTAGE) throw new Error('config: funding: proof proves PostageStamp only, not another contract');
    if (p.interval !== undefined && !(Number.isSafeInteger(p.interval) && p.interval >= 1)) throw new Error('config: funding: proof: interval is not a number of epochs');
    // `fast`: the publisher writes a record every epoch too; the reader looks at this many
    // epochs back first (docs/lc1-postage.md, *Every epoch*).
    if (p.fast !== undefined && !(Number.isSafeInteger(p.fast) && p.fast >= 1 && p.fast <= 64)) throw new Error('config: funding: proof: fast is not a number of epochs from 1 to 64');
    proof = { owner: p.owner.toLowerCase(), anchor: { period: a.period, root: a.root.toLowerCase() }, interval: p.interval ?? null, fast: p.fast ?? 0 };
  }
  let wallet = null;
  if (f.wallet !== undefined) {
    const w = f.wallet;
    if (typeof w !== 'object' || w === null) throw new Error('config: funding: wallet is not an object');
    if (typeof w.address !== 'string' || !/^0x[0-9a-fA-F]{40}$/.test(w.address)) throw new Error('config: funding: wallet: address is not an address');
    if (typeof w.label !== 'string' || !/^[\w .-]{1,40}$/.test(w.label)) throw new Error('config: funding: wallet: label is not a short label');
    const perDay = parseBzz(w.perDay);
    if (!perDay) throw new Error('config: funding: wallet: perDay is not an amount of xBZZ above 0');
    wallet = { address: w.address.toLowerCase(), label: w.label, perDay };
  }
  return { batches, rpc, contract, proof, wallet };
}

/**
 * The node wallet's figures (`readFunding`'s `wallet`): its xBZZ (`bzz`, PLUR) and xDAI
 * (`xdai`, wei), with the days its xBZZ lasts at `perDay` and its status (`low` under
 * `WALLET_LOW_DAYS`, `empty` when it cannot pay a day).
 */
export function walletRow(wallet, read) {
  const days = Number(read.bzz * 1000n / wallet.perDay) / 1000;
  return { ...read, days, status: days < 1 ? 'empty' : days < WALLET_LOW_DAYS ? 'low' : 'ok' };
}

/**
 * A read from a verified postage record (the worker's `postage`: lc1.mjs `postage`, the
 * module's `checkPostage`), in `readFunding`'s shape: `rpc` null, `proven` true, `block`
 * the proven block, and `at` that block's time, so that the days left count from it.
 */
export function provenFunding(answer, funding) {
  const byId = new Map(answer.batches.map((b) => [b.id.replace(/^0x/, '').toLowerCase(), b]));
  const price = BigInt(answer.lastPrice);
  if (!price) throw new Error('the proven contract reports no price');
  const batches = funding.batches.map((b) => {
    const p = byId.get(b.id);
    if (!p) throw new Error(`the postage record does not prove batch ${b.id}`);
    if (/^0x0{40}$/.test(p.owner)) return { ...b, exists: false, depth: null, immutable: false, remaining: 0n };
    return { ...b, exists: true, depth: p.depth, immutable: p.immutable, remaining: BigInt(p.remaining) };
  });
  return { rpc: null, proven: true, interval: answer.interval, block: answer.blockNumber, price, batches, at: answer.timestamp * 1000 };
}

// The 32-byte words of an eth_call's result, at least `min` of them.
function words(hex, min) {
  if (typeof hex !== 'string' || !/^0x([0-9a-fA-F]{64})*$/.test(hex) || (hex.length - 2) / 64 < min) throw new Error(`not the ABI result expected: ${String(hex).slice(0, 80)}`);
  const out = [];
  for (let i = 2; i < hex.length; i += 64) out.push(BigInt('0x' + hex.slice(i, i + 64)));
  return out;
}

const GNOSIS_CHAIN_ID = 100;

// An RPC's answer is under 1 KB; anything past this is not one (`readCapped`, queue.mjs).
const ANSWER_CAP = 4096;

/** One JSON-RPC request of `method` with `params` at `url`, its result. An RPC error throws. */
async function rpcCall(fetchFn, url, method, params, signal) {
  let r;
  try {
    r = await fetchFn(url, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
      cache: 'no-store',
      signal,
    });
  } catch (e) {
    // The request itself failed (no answer, or one the browser withheld: CORS).
    if (!(e instanceof TypeError)) throw e;
    throw Object.assign(new TypeError(String(e.message || 'Failed to fetch')), { unreached: true, cause: e }); // the original may be frozen
  }
  if (!r.ok) {
    await r.body?.cancel?.().catch?.(() => {});
    throw new Error(`HTTP ${r.status}`);
  }
  let j;
  try {
    j = JSON.parse(new TextDecoder().decode(await readCapped(r, ANSWER_CAP)));
  } catch (e) {
    throw e instanceof SyntaxError ? new Error('the answer is not JSON') : e;
  }
  if (j?.error) throw Object.assign(new Error(String(j.error.message ?? 'an RPC error').slice(0, 120)), { rpcError: true });
  return j?.result;
}

/**
 * Reads the price and every batch of `funding` (`parseFunding`) through the first of its
 * RPCs that answers all of them, every call at one block, so the figures agree with each
 * other (`block`). With `latest`, a round the RPC refuses is asked again at `latest`: the
 * figures may then mix blocks near the head, and `block` is null. Returns `{rpc, block, price, batches: [{dataset, id, exists, depth, immutable,
 * remaining}], at}` (`price` and `remaining` in PLUR per chunk, per block and in all; `at`
 * the time of the read in ms). Throws, naming each RPC's failure, when none answers.
 * Aborted through `signal` (a read a newer one superseded), it stops, asking no further
 * RPC, and throws the signal's reason.
 */
export async function readFunding(funding, { fetchFn = globalThis.fetch.bind(globalThis), now = Date.now, timeoutMs = 15000, origin = null, latest = false, signal = null } = {}) {
  const errors = [];
  for (const url of funding.rpc) {
    // A read that a newer one superseded (`signal`) stops: it asks no further RPC.
    if (signal?.aborted) throw signal.reason ?? new Error('superseded');
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(new Error(`no answer within ${timeoutMs / 1000} s`)), timeoutMs);
    const stop = () => ac.abort(signal.reason);
    signal?.addEventListener('abort', stop, { once: true });
    try {
      // The chain first: an RPC of the visitor's own may be another chain's (an Ethereum
      // node on localhost:8545), whose answers would be no funding of this release's.
      const [chain, head] = await Promise.all([rpcCall(fetchFn, url, 'eth_chainId', [], ac.signal), rpcCall(fetchFn, url, 'eth_blockNumber', [], ac.signal)]);
      if (typeof chain !== 'string' || !/^0x[0-9a-fA-F]{1,16}$/.test(chain)) throw new Error('no chain ID');
      if (parseInt(chain, 16) !== GNOSIS_CHAIN_ID) throw new Error(`it is chain ${parseInt(chain, 16)}, not Gnosis Chain (${GNOSIS_CHAIN_ID})`);
      if (typeof head !== 'string' || !/^0x[0-9a-fA-F]{1,16}$/.test(head)) throw new Error('no block number');
      // A few blocks back (10 s), so a load-balanced RPC's other nodes have it too. With
      // `latest` (the visitor's own node), any RPC error on that round has the round asked
      // again at `latest`, for a node that answers `eth_call` there only (a light client).
      // Its figures may then come from different blocks near the head, which no answer
      // names, so the read names no block (`block` null): after a top-up the page then
      // says the table may not show it yet, which may be needless, never wrong, until a
      // read that names a block settles it (topUpHint). The first
      // round's calls still running are aborted first.
      const pinned = '0x' + Math.max(0, parseInt(head, 16) - 2).toString(16);
      const round = (at) => {
        const own = new AbortController(); // this round's, aborted with this RPC's too
        if (ac.signal.aborted) own.abort(ac.signal.reason);
        else ac.signal.addEventListener('abort', () => own.abort(ac.signal.reason), { once: true });
        const call = (data) => rpcCall(fetchFn, url, 'eth_call', [{ to: funding.contract, data }, at], own.signal);
        const rpc = (method, params) => rpcCall(fetchFn, url, method, params, own.signal);
        // The node wallet of the rolling batches: its xBZZ (the contract's token) and xDAI.
        // A wallet that cannot be read leaves its line without a balance, never the table.
        const wallet = () => readWallet().catch(() => null);
        const readWallet = async () => {
          if (!funding.wallet) return null;
          const [t] = words(await call(BZZ_TOKEN), 1);
          const token = '0x' + t.toString(16).padStart(40, '0');
          const holder = funding.wallet.address.slice(2).padStart(64, '0');
          const [b, x] = await Promise.all([
            rpcCall(fetchFn, url, 'eth_call', [{ to: token, data: BALANCE_OF + holder }, at], own.signal),
            rpc('eth_getBalance', [funding.wallet.address, at]),
          ]);
          if (typeof x !== 'string' || !/^0x[0-9a-fA-F]{1,64}$/.test(x)) throw new Error('no xDAI balance');
          return { bzz: words(b, 1)[0], xdai: BigInt(x) };
        };
        return Promise.all([call(LAST_PRICE), call(TOTAL_OUT), wallet(), ...funding.batches.map((b) => call(BATCHES + b.id))]).finally(() => own.abort());
      };
      let block = parseInt(pinned, 16);
      let answers;
      try {
        answers = await round(pinned);
      } catch (e) {
        if (!latest || !e?.rpcError) throw e;
        try {
          answers = await round('latest');
        } catch (e2) {
          throw Object.assign(new Error(`at block ${parseInt(pinned, 16)}: ${e?.message}; at latest: ${e2?.message ?? e2}`), { unreached: e2?.unreached });
        }
        block = null;
      }
      const [price, paid, wallet, ...stored] = answers;
      const p = words(price, 1)[0];
      if (!p) throw new Error('the contract reports no price');
      const out = words(paid, 1)[0];
      // remainingBalance(id) is normalisedBalance − currentTotalOutPayment(), 0 once that is
      // not above it (PostageStamp.sol; the same figure as remainingBalance at that block,
      // checked live 2026-12-08). An expired batch the contract deleted has owner 0.
      const batches = funding.batches.map((b, i) => {
        const [owner, depth, , immutable, normalised] = words(stored[i], 6);
        if (owner === 0n) return { ...b, exists: false, depth: null, immutable: false, remaining: 0n };
        if (depth > 64n) throw new Error(`batch ${b.id}: depth ${depth}`);
        return { ...b, exists: true, depth: Number(depth), immutable: immutable === 1n, remaining: normalised > out ? normalised - out : 0n };
      });
      return { rpc: url, block, price: p, batches, wallet, at: now() };
    } catch (e) {
      // A fetch that fails outright ("Failed to fetch") is a node that is not there or does
      // not allow this page's origin: say which origin it must allow. (An http RPC is one on
      // this machine, `rpcUrl`, so mixed content is no cause.)
      const cors = e?.unreached && origin ? ` (is it running, and does it allow requests from ${origin}?)` : '';
      errors.push(`${new URL(url).host}: ${e?.message ?? e}${cors}`);
    } finally {
      clearTimeout(timer);
      signal?.removeEventListener('abort', stop);
      ac.abort(); // the round's other calls, after one failed (nothing after a success)
    }
    if (signal?.aborted) throw signal.reason ?? new Error('superseded');
  }
  throw new Error(`no Gnosis RPC answered (${errors.join('; ')})`);
}

/**
 * The batches the funding table shows: the publisher's current list (`list`, the worker's
 * `batches`, docs/lc1-postage.md, *Batch lists*) when it names any, else the release's
 * `funding.batches`. Each `{dataset, id, rolling}`; `rolling` a batch the publisher replaces
 * by itself (docs/rolling-batches.md), never to be topped up.
 */
export function currentBatches(funding, list) {
  if (list?.batches?.length) return list.batches.map((b) => ({ dataset: b.label, id: b.id, rolling: !!b.rolling }));
  return funding.batches.map((b) => ({ ...b, rolling: false }));
}

/** How long a read stays fresh while the settings are open. */
export const FRESH_MS = 10 * 60 * 1000;

// What a top-up's message says once a read ends: whether the table may not show the top-up
// yet, as the RPC may be behind its block (another node than the wallet's). `mined`:
// {block, msg}, the top-up's block (null: not known) and its message; `shown`: the message
// as shown now; `read`: this read, null when it failed. Returns {msg, again}: the message,
// and whether a later read decides again.
// - A read that names a block at or past the top-up's takes the hint back.
// - One behind it, or a failed one, asks to read again (a failed one after one that named
//   no block keeps what that one said).
// - One that names no block (asked again at `latest`) cannot tell: it says so, and a later
//   read that names one may still settle it. No ask to read again: an RPC that answers at
//   `latest` only names none in any read.
// - With the top-up's block not known no read can tell: said once, and done, a failed read
//   included.
// - Another message shown since (another top-up, a closed row) is left alone, and done.
export const READ_AGAIN = ' The table may not show it yet: read again in a minute.';
export const NO_BLOCK = ' The table may not show it yet: the last read that answered names no block to compare it by.';
export const UNKNOWN = ' The table may not show it yet: the top-up names no block to compare it by.';
export function topUpHint({ block, msg }, shown, read) {
  if (![msg, msg + READ_AGAIN, msg + NO_BLOCK].includes(shown)) return { msg: shown, again: false };
  if (block === null) return { msg: msg + UNKNOWN, again: false };
  // A failed read after one with no block keeps what that one said (no ask it cannot keep).
  if (!read) return { msg: shown === msg + NO_BLOCK ? shown : msg + READ_AGAIN, again: true };
  if (read.block == null) return { msg: msg + NO_BLOCK, again: true };
  if (read.block >= block) return { msg, again: false };
  return { msg: msg + READ_AGAIN, again: true };
}

/**
 * Whether the settings read the batches now: only after the visitor asked (`asked`), not
 * while a read runs, and not again within `FRESH_MS` of the last try (`tried`, ms), failed
 * or not.
 */
export function fundingDue({ asked, reading, tried }, now) {
  return !!asked && !reading && now - tried > FRESH_MS;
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
 * or 'ok'. `total` is the cost of a day of every live batch, in PLUR. Days count from
 * `now` (ms; default the read's time `at`): a proven read's block is up to some hours old,
 * and the blocks since it are taken off (none left: expired).
 */
export function fundingRows(read, now = read.at) {
  const { price, at } = read;
  const since = Math.max(0, Math.floor((now - at) / 1000 / BLOCK_SECONDS));
  const rows = read.batches.map((b) => {
    const left = b.exists && b.remaining > 0n ? b.remaining / price - BigInt(since) : 0n;
    if (left <= 0n) {
      return { ...b, status: 'expired', days: 0, worstDays: 0, until: null, worstUntil: null, costPerDay: null, topUp: null };
    }
    const chunks = 1n << BigInt(b.depth);
    const blocks = left;
    const worst = Math.max(0, worstBlocks(b.remaining, price) - since);
    const days = Number(blocks) / DAY_BLOCKS;
    const target = BigInt(TARGET_DAYS * DAY_BLOCKS);
    return {
      ...b,
      days,
      worstDays: worst / DAY_BLOCKS,
      until: at + (Number(blocks) + since) * BLOCK_SECONDS * 1000,
      worstUntil: at + (worst + since) * BLOCK_SECONDS * 1000,
      costPerDay: price * BigInt(DAY_BLOCKS) * chunks,
      topUp: blocks >= target ? 0n : (target - blocks) * price * chunks,
      // A rolling batch is short by design and replaced before it runs out: never low.
      status: b.rolling ? 'rolling' : days < CRITICAL_DAYS ? 'critical' : days < LOW_DAYS ? 'low' : 'ok',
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
