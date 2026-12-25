// A small subset of Ethereum's JSON-RPC over the explorer's verified reads, for an app that
// speaks it (a wallet) and embeds the worker in an RPC's place (docs/explorer-app.md, *The
// RPC subset*). No node's RPC is asked anything: state comes from state1, proved against a
// verified header; calls run in the browser's EVM; blocks, transactions and logs come from
// blocks1.
//
// Every state read answers at ONE block, state1's base, and that block is `latest`: an app
// that reads a nonce, an owner list and a balance never mixes two states. What this cannot
// answer is an error, never an empty or a guessed value: an unsupported method or field,
// another block's state, state this node does not hold, a node without a whole base.

/** A JSON-RPC error: `code`, `message` and, for a revert, its output as `data`. */
export class RpcError extends Error {
  constructor(code, message, data) {
    super(message);
    this.name = 'RpcError';
    this.code = code;
    this.data = data;
  }
}

/** The codes used: EIP-1474's, and 3 for a revert, as Geth and the others answer. */
export const CODE = { revert: 3, server: -32000, unavailable: -32001, limit: -32005, method: -32601, params: -32602, internal: -32603 };

/** The gas a call runs with in the module (`VIEW_CALL_GAS`, myotis-evm). */
export const CALL_GAS = 30_000_000n;

/** Transactions whose position a served log named, kept to read them without tx1. */
const HINTS_MAX = 2000;

const invalid = (message) => new RpcError(CODE.params, message);

function quantity(v, what) {
  if (typeof v === 'number' && Number.isSafeInteger(v) && v >= 0) return BigInt(v);
  if (typeof v !== 'string' || !/^0x[0-9a-fA-F]+$/.test(v)) throw invalid(`${what} is not a hex quantity: ${JSON.stringify(v)}`);
  return BigInt(v);
}

function address(v, what = 'the address') {
  if (typeof v !== 'string' || !/^0x[0-9a-fA-F]{40}$/.test(v)) throw invalid(`${what} is not 20 bytes of hex: ${JSON.stringify(v)}`);
  return v.toLowerCase();
}

function hash(v, what) {
  if (typeof v !== 'string' || !/^0x[0-9a-fA-F]{64}$/.test(v)) throw invalid(`${what} is not 32 bytes of hex: ${JSON.stringify(v)}`);
  return v.toLowerCase();
}

function bytes(v, what) {
  if (typeof v !== 'string' || !/^0x([0-9a-fA-F]{2})*$/.test(v)) throw invalid(`${what} is not hex bytes`);
  return v.toLowerCase();
}

const hex = (v) => '0x' + BigInt(v).toString(16);
const hexOrNull = (v) => (v === null || v === undefined ? null : hex(v));
const word = (v) => '0x' + BigInt(v).toString(16).padStart(64, '0');
const toHex = (b) => '0x' + Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
const low = (a) => (a ? a.toLowerCase() : null);

// A state answer of the chain (`Chain.call`, `accountAtBase`, `baseBlock`), or the error
// that says why there is none.
function whole(r) {
  if (r === null) throw new RpcError(CODE.unavailable, 'this release reads no contract state');
  if (r.noWholeBase) throw new RpcError(CODE.unavailable, 'this node does not hold the whole state (all accounts, storage and code): choose a node that does');
  return r;
}

const BASE_TAGS = new Set(['latest', 'finalized', 'safe']);

/**
 * Checks that `tag` names the state's block: a tag, its number, or EIP-1898's object. Gives
 * that block when it is named by number or hash, for `ofBlock`, else null.
 */
async function atBase(chain, tag) {
  if (tag === undefined || tag === null || BASE_TAGS.has(tag)) return null;
  if (tag === 'pending' || tag === 'earliest') throw new RpcError(CODE.unavailable, `no state at '${tag}': only one block's state is read`);
  const base = whole(await chain.baseBlock());
  const other = (t) => new RpcError(CODE.unavailable, `no state at block ${t}: only block ${base.block}'s is read`);
  if (typeof tag === 'object') {
    if (tag.blockHash !== undefined) {
      if (hash(tag.blockHash, 'the block hash') !== base.blockHash.toLowerCase()) throw other(tag.blockHash);
      return base;
    }
    tag = tag.blockNumber;
  }
  const n = quantity(tag, 'the block');
  if (n !== BigInt(base.block)) throw other(n);
  return base;
}

/** `r`, a state answer, if it is of the block the request named: the base can change between two reads. */
function ofBlock(named, r) {
  whole(r);
  if (named && (r.block !== named.block || r.blockHash.toLowerCase() !== named.blockHash.toLowerCase())) {
    throw new RpcError(CODE.unavailable, `the state read is block ${r.block}'s now, no longer block ${named.block}'s`);
  }
  return r;
}

/**
 * A block tag as a number, for blocks and logs: `latest` is the state's block, which `base()`
 * gives. It is asked for only then, so that a block named by its number needs no state.
 */
async function blockNumber(base, tag) {
  if (tag === 'pending') throw new RpcError(CODE.unavailable, "no 'pending' block");
  if (tag === undefined || tag === null || BASE_TAGS.has(tag)) return whole(await base()).block;
  if (tag === 'earliest') return 0;
  const n = quantity(tag, 'the block');
  if (n > BigInt(Number.MAX_SAFE_INTEGER)) throw invalid('the block number is too large');
  return Number(n);
}

// The fields of a call object that change nothing here when they say nothing.
const EMPTY_FIELDS = ['value', 'gasPrice', 'maxFeePerGas', 'maxPriorityFeePerGas', 'maxFeePerBlobGas'];
const CALL_FIELDS = new Set(['from', 'to', 'data', 'input', 'gas', 'type', 'chainId', 'nonce', 'accessList', ...EMPTY_FIELDS]);

function callObject(tx, chainId) {
  if (typeof tx !== 'object' || tx === null) throw invalid('a call object is needed');
  const given = Object.entries(tx).filter(([, v]) => v !== undefined && v !== null);
  for (const [k] of given) if (!CALL_FIELDS.has(k)) throw invalid(`a call's ${k} is not supported`);
  for (const k of EMPTY_FIELDS) if (tx[k] != null && quantity(tx[k], k) !== 0n) throw invalid(`a call with a ${k} is not supported`);
  if (tx.accessList?.length) throw invalid('a call with an access list is not supported');
  // Less gas could make the call fail where this one does not.
  if (tx.gas != null && quantity(tx.gas, 'gas') < CALL_GAS) throw invalid(`a call runs with ${CALL_GAS} gas: a lower limit is not supported`);
  if (tx.chainId != null && quantity(tx.chainId, 'chainId') !== BigInt(chainId)) throw invalid('a call on another chain');
  if (tx.to == null) throw invalid('a call without a target (a contract creation) is not supported');
  const data = tx.input != null ? bytes(tx.input, 'input') : tx.data != null ? bytes(tx.data, 'data') : '0x';
  if (tx.input != null && tx.data != null && bytes(tx.data, 'data') !== data) throw invalid('a call whose data and input differ');
  return { to: address(tx.to, "the call's target"), data, ...(tx.from != null ? { from: address(tx.from, "the call's sender") } : {}) };
}

/** Whether `log`'s topics match an eth_getLogs filter's. */
export function topicsMatch(filter, topics) {
  // As Geth: a place left open still asks for a topic there.
  return filter.length <= topics.length && filter.every((want, i) => {
    if (want === null) return true;
    const t = topics[i]?.toLowerCase();
    return t !== undefined && (Array.isArray(want) ? want.length === 0 || want.includes(t) : want === t);
  });
}

function topicFilter(v) {
  if (v === undefined || v === null) return [];
  if (!Array.isArray(v) || v.length > 4) throw invalid('topics is a list of at most four');
  return v.map((t) => (t === null || t === undefined ? null : Array.isArray(t) ? t.map((x) => hash(x, 'a topic')) : hash(t, 'a topic')));
}

function logOut({ block, blockHash, txHash, txIndex, log }) {
  return {
    address: low(log.address),
    topics: log.topics,
    data: log.data,
    blockNumber: hex(block),
    blockHash,
    transactionHash: txHash,
    transactionIndex: hex(txIndex),
    logIndex: hex(log.index),
    removed: false,
  };
}

function blockOut({ header: h, hashes }) {
  return {
    number: hex(h.number),
    hash: h.hash,
    parentHash: h.parentHash,
    nonce: h.nonce ?? null,
    mixHash: h.mixHash ?? null,
    logsBloom: h.logsBloom ?? null,
    difficulty: hex(h.difficulty ?? 0),
    miner: low(h.beneficiary),
    stateRoot: h.stateRoot,
    transactionsRoot: h.transactionsRoot,
    receiptsRoot: h.receiptsRoot,
    withdrawalsRoot: h.withdrawalsRoot ?? null,
    extraData: h.extraData,
    gasLimit: hex(h.gasLimit),
    gasUsed: hex(h.gasUsed),
    timestamp: hex(h.timestamp),
    baseFeePerGas: hexOrNull(h.baseFeePerGas),
    blobGasUsed: hexOrNull(h.blobGasUsed),
    excessBlobGas: hexOrNull(h.excessBlobGas),
    parentBeaconBlockRoot: h.parentBeaconBlockRoot ?? null,
    requestsHash: h.requestsHash ?? null,
    sha3Uncles: h.ommersHash ?? null,
    transactions: hashes,
  };
}

// The signatures are left out, an authorization's too: the readers verify them and hand out
// the sender (and each `authority`).
function txOut({ tx, header }) {
  return {
    hash: tx.hash,
    type: hex(tx.type),
    blockHash: header.hash,
    blockNumber: hex(header.number),
    transactionIndex: hex(tx.index),
    from: low(tx.from),
    to: low(tx.to),
    nonce: hex(tx.nonce),
    value: hex(tx.value),
    gas: hex(tx.gasLimit),
    // A mined transaction's gasPrice is what it paid, as nodes answer.
    gasPrice: hexOrNull(tx.effectiveGasPrice ?? tx.gasPrice),
    ...(tx.maxFeePerGas == null ? {} : { maxFeePerGas: hex(tx.maxFeePerGas), maxPriorityFeePerGas: hexOrNull(tx.maxPriorityFeePerGas) }),
    ...(tx.accessList ? { accessList: tx.accessList } : {}),
    ...(tx.blobVersionedHashes ? { maxFeePerBlobGas: hexOrNull(tx.maxFeePerBlobGas), blobVersionedHashes: tx.blobVersionedHashes } : {}),
    ...(tx.authorizations ? { authorizationList: tx.authorizations.map((a) => ({ chainId: hex(a.chainId), address: low(a.address), nonce: hex(a.nonce), authority: low(a.authority) })) } : {}),
    input: tx.input,
    // None for a legacy transaction signed for no chain, as nodes answer.
    ...(tx.chainId == null ? {} : { chainId: hex(tx.chainId) }),
  };
}

function receiptOut({ tx, header }) {
  return {
    transactionHash: tx.hash,
    transactionIndex: hex(tx.index),
    blockHash: header.hash,
    blockNumber: hex(header.number),
    from: low(tx.from),
    to: low(tx.to),
    type: hex(tx.type),
    status: tx.status == null ? null : tx.status ? '0x1' : '0x0',
    cumulativeGasUsed: hex(tx.cumulativeGasUsed),
    gasUsed: hex(tx.gasUsed),
    effectiveGasPrice: hexOrNull(tx.effectiveGasPrice),
    contractAddress: low(tx.contractAddress),
    logs: tx.logs.map((log) => logOut({ block: header.number, blockHash: header.hash, txHash: tx.hash, txIndex: tx.index, log })),
  };
}

const UNAVAILABLE = new Set(['Missing', 'Unavailable', 'NodeError', 'RateLimited', 'NoDataset', 'NoEvm', 'Outside', 'OutOfWindow', 'NotYet', 'Stopped', 'Swapped', 'TimeoutError', 'AbortError', 'StaleSummaries', 'Stale']);

function errorOut(e) {
  if (e instanceof RpcError) return { code: e.code, message: e.message, ...(e.data === undefined ? {} : { data: e.data }) };
  const message = String(e?.message ?? e);
  const data = { name: e?.name ?? 'Error', ...(e?.firstBlock === undefined ? {} : { firstBlock: e.firstBlock }) };
  if (e?.name === 'OverBudget') return { code: CODE.limit, message, data };
  if (UNAVAILABLE.has(e?.name)) return { code: CODE.unavailable, message, data };
  // A call that halted (out of gas, an invalid opcode) or that the module cannot run.
  if (e?.name === 'EvmError') return { code: CODE.server, message, data };
  return { code: CODE.internal, message, data };
}

export class Rpc {
  constructor() {
    this.hints = new Map(); // transaction hash -> {block, index}, from the logs served
  }

  /**
   * One request over `chain` (chain.mjs): `{result}` or `{error: {code, message, data}}`.
   * Throws only `Replaced`, for the caller to run it on the new chain.
   */
  async request(chain, method, params = []) {
    try {
      const run = Object.hasOwn(this.#methods, method) ? this.#methods[method] : null;
      if (!run) throw new RpcError(CODE.method, `${method} is not supported: this app reads from Swarm, not from an RPC node`);
      if (!Array.isArray(params)) throw invalid('params is a list');
      return { result: await run(chain, params) };
    } catch (e) {
      if (e?.name === 'Replaced') throw e;
      return { error: errorOut(e) };
    }
  }

  async #tx(chain, v) {
    const h = hash(v, 'the transaction hash');
    const r = await chain.tx(h, this.hints.get(h));
    // Not found is no proof that there is none: tx1 covers a window, and a null would say so.
    if (!r?.tx) throw new RpcError(CODE.unavailable, `transaction ${h} is not in the verified blocks this app reads`);
    return r;
  }

  #methods = {
    eth_chainId: async (chain) => hex(chain.config.chain),

    eth_blockNumber: async (chain) => hex(whole(await chain.baseBlock()).block),

    eth_call: async (chain, [tx, tag, overrides, blockOverrides]) => {
      if (overrides != null || blockOverrides != null) throw invalid('state overrides are not supported');
      const call = callObject(tx, chain.config.chain);
      const named = await atBase(chain, tag);
      const r = ofBlock(named, await chain.call(call));
      if (r.status === 'reverted') throw new RpcError(CODE.revert, 'execution reverted', r.output);
      if (r.status !== 'done') throw new RpcError(CODE.internal, `the call ended as ${r.status}`);
      return r.output;
    },

    eth_getBalance: async (chain, [a, tag]) => {
      const of = address(a);
      const named = await atBase(chain, tag);
      return hex(ofBlock(named, await chain.accountAtBase(of)).account?.balance ?? 0n);
    },

    eth_getTransactionCount: async (chain, [a, tag]) => {
      const of = address(a);
      const named = await atBase(chain, tag);
      return hex(ofBlock(named, await chain.accountAtBase(of)).account?.nonce ?? 0n);
    },

    eth_getCode: async (chain, [a, tag]) => {
      const of = address(a);
      const named = await atBase(chain, tag);
      return toHex(ofBlock(named, await chain.accountAtBase(of, { code: true })).code);
    },

    eth_getStorageAt: async (chain, [a, slot, tag]) => {
      const of = address(a);
      const n = quantity(slot, 'the storage slot');
      if (n >> 256n) throw invalid('the storage slot is over 32 bytes');
      const named = await atBase(chain, tag);
      return word(ofBlock(named, await chain.accountAtBase(of, { slot: word(n) })).value);
    },

    eth_getBlockByNumber: async (chain, [tag, full]) => {
      if (full) throw invalid('blocks with whole transactions are not supported');
      return blockOut(await chain.headerOf(await blockNumber(() => chain.baseBlock(), tag)));
    },

    eth_getTransactionByHash: async (chain, [h]) => txOut(await this.#tx(chain, h)),

    eth_getTransactionReceipt: async (chain, [h]) => receiptOut(await this.#tx(chain, h)),

    eth_getLogs: async (chain, [filter]) => {
      if (typeof filter !== 'object' || filter === null) throw invalid('a filter object is needed');
      if (filter.blockHash != null) throw invalid('a filter by block hash is not supported');
      const of = Array.isArray(filter.address) && filter.address.length === 1 ? filter.address[0] : filter.address;
      if (typeof of !== 'string') throw invalid('logs are read for one contract address: a filter without one is not supported');
      const a = address(of);
      const topics = topicFilter(filter.topics);
      // Read once for both ends, so that they are of one state.
      let read = null;
      const base = () => (read ??= chain.baseBlock());
      const from = await blockNumber(base, filter.fromBlock);
      const to = await blockNumber(base, filter.toBlock);
      if (from > to) throw invalid(`fromBlock ${from} is after toBlock ${to}`);
      // Blocks after the state's are read when they are named: `latest` is the state's.
      const found = await chain.logs({ address: a, from, to });
      for (const l of found) {
        this.hints.delete(l.txHash);
        this.hints.set(l.txHash, { block: l.block, index: l.txIndex });
      }
      while (this.hints.size > HINTS_MAX) this.hints.delete(this.hints.keys().next().value);
      return found.filter((l) => topicsMatch(topics, l.log.topics)).map(logOut);
    },
  };
}
