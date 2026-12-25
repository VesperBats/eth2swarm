// The JSON-RPC subset (explorer/src/rpc.mjs) over the real Chain (chain.mjs) with fake
// readers, and its calls in the real EVM module over the world of crates/evm's tests
// (crates/evm/tests/world.json). Run after building the module:
//   cargo build -p ethswarm-evm --target wasm32-unknown-unknown --profile wasm

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { Chain } from '../src/chain.mjs';
import { Rpc, CODE, topicsMatch } from '../src/rpc.mjs';
import { load } from '../../crates/wasm/js/evm.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));
const module = await load(readFileSync(process.env.E2S_EVM_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_evm.wasm`));
const world = JSON.parse(readFileSync(`${repo}crates/evm/tests/world.json`, 'utf8'));

// The fixture's world is at a mainnet block; the fakes count from 50 to 100. Only the EVM
// sees the fixture's number and time: it refuses blocks from before London.
const evm = {
  e2s: module.e2s,
  world: (h, chainId) => module.world({ ...h, number: world.header.number, timestamp: world.header.timestamp }, chainId),
};

const hash = (n) => '0x' + n.toString(16).padStart(64, '0');
const addr = (n) => '0x' + n.toString(16).padStart(40, '0');
const named = (name, message) => Object.assign(new Error(message), { name });

const BASE = 90; // the state's block
const FIRST = 50; // where the history starts
const EMITTER = 0x04;
const CONTRACT = addr(0xc0);
const TOPIC = hash(0x7071c);

const accounts = new Map(world.accounts.map((a) => [a.address, a.account]));
const storage = new Map(world.storage.map((s) => [`${s.address}:${s.slot}`, BigInt(s.value)]));
const EMPTY = '0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470';

function header(n) {
  return { ...world.header, number: n, hash: hash(n), parentHash: hash(n - 1), stateRoot: world.header.stateRoot, timestamp: 1000 + n, gasUsed: 1, difficulty: 0n, transactionsRoot: hash(1), receiptsRoot: hash(2), extraData: '0x' };
}
const txHash = (n, i) => hash(0x100000 + n * 100 + i);
const body = (n) => ({
  transactions: [0, 1].map((i) => ({ hash: txHash(n, i), index: i, type: 2, from: addr(1), to: CONTRACT, nonce: 5n, value: 0n, gasLimit: 99_000, gasPrice: null, maxFeePerGas: 9n, maxPriorityFeePerGas: 1n, input: '0x1234', accessList: [], authorizations: null })),
  withdrawals: [],
  ommers: 0,
});
// Each transaction logs once from CONTRACT and once from another; the log index runs on.
const receipts = (n) => [0, 1].map((i) => ({
  index: i, status: i === 0, gasUsed: 21_000, cumulativeGasUsed: 21_000 * (i + 1), effectiveGasPrice: 8n, contractAddress: null,
  logs: [{ index: 2 * i, address: CONTRACT, topics: [TOPIC, hash(n)], data: '0x' }, { index: 2 * i + 1, address: addr(0xee), topics: [TOPIC], data: '0x' }],
}));

function chain({ nibble = null, there = true, entries = [], roles = 0xff, log = [], missing = null, bases = true, indexed = 100, baseHash = hash(BASE) } = {}) {
  class Blocks1 {
    async trust() { return { trusted: { number: 100, hash: hash(100), summaries() {}, drop() {} }, behind: false, ended: false }; }
    async origin() { return { firstBlock: FIRST }; }
    async header(n) {
      if (n > 100 || n < FIRST) throw named('OutOfWindow', `block ${n}`);
      return header(n);
    }
    async body(h) { return body(h.number); }
    async receipts(h) { log.push(['receipts', h.number]); return { receipts: receipts(h.number), file: new Uint8Array(1) }; }
  }
  class Tx1 {
    async head() { return { firstBlock: FIRST, lastBlock: 100 }; }
    async find(h) { log.push(['tx1', h]); return null; }
  }
  class Addr1 {
    async head() { return { firstBlock: FIRST, lastBlock: indexed }; }
    async entries(a, head, { before, limit }) {
      log.push(['entries', before]);
      const older = entries.filter((e) => !before || e.block < before.block || (e.block === before.block && e.slot < before.slot));
      return { entries: older.slice(0, limit), firstBlock: FIRST, roles, more: older.length > limit };
    }
  }
  class State1 {
    closed = 0;
    close() { this.closed++; }
    covers() { return true; }
    async base() {
      if (!there) throw named('Missing', 'no origin');
      return { block: BASE, blockHash: baseHash, cut: 'mainnet' };
    }
    async account(a) {
      log.push(['account', a]);
      if (a === missing) throw named('Missing', `state1 record of ${a}`);
      const x = accounts.get(a);
      return { block: BASE, blockHash: hash(BASE), account: x ? { ...x, nonce: BigInt(x.nonce), balance: BigInt(x.balance) } : null };
    }
    async code(a) {
      const r = await this.account(a);
      if (!r.account) return r;
      const code = world.code.find((c) => c.hash === r.account.codeHash)?.code;
      if (!code && r.account.codeHash !== EMPTY) throw named('Missing', 'no code');
      return { ...r, code: Uint8Array.from(Buffer.from((code ?? '0x').slice(2), 'hex')) };
    }
    async storage(a, slots) {
      const r = await this.account(a);
      return r.account ? { ...r, slots: new Map(slots.map((s) => [s, storage.get(`${a}:${s}`) ?? 0n])) } : r;
    }
  }
  const owner = addr(0x51);
  return new Chain({
    e2s: { keccak256: () => new Uint8Array(32), chain: () => ({ genesisTime: 0, secondsPerSlot: 12 }) },
    src: {},
    config: { chain: 1, owners: { blocks1: addr(0xb1), tx1: addr(0x71), addr1: addr(0xad), lc1: addr(0x1c), state1: owner }, state1Sources: bases ? [{ owner, nibble }] : [] },
    trust: { synced: { state: { blockNumber: 100 } }, async refresh() { return { epoch: 7, state: { blockNumber: 100, finalizedSlot: 107 }, behind: false }; } },
    readers: { Blocks1, Tx1, Addr1, State1, loadEvm: async () => evm, checkSummaries: async () => ({ blockSummaryRoots: [] }) },
  });
}

const ask = async (c, method, ...params) => new Rpc().request(c, method, params);
const code = async (c, method, ...params) => {
  const r = await ask(c, method, ...params);
  assert.ok(!('result' in r), `${method} answered ${JSON.stringify(r.result)}`);
  return r.error.code;
};
const done = world.calls.find((c) => c.outcome.status === 'done');
const reverted = world.calls.find((c) => c.outcome.status === 'reverted');
const known = world.accounts[0].address;

test('the chain and the state\'s block are what every read answers at', async () => {
  const c = chain();
  assert.deepEqual(await ask(c, 'eth_chainId'), { result: '0x1' });
  assert.deepEqual(await ask(c, 'eth_blockNumber'), { result: '0x5a' });
  const { result: b } = await ask(c, 'eth_getBlockByNumber', 'latest', false);
  assert.deepEqual([b.number, b.hash, b.transactions], ['0x5a', hash(BASE), [txHash(BASE, 0), txHash(BASE, 1)]]);
  assert.equal((await ask(c, 'eth_getBlockByNumber', '0x46', false)).result.timestamp, '0x42e');
  assert.equal(await code(c, 'eth_getBlockByNumber', 'latest', true), CODE.params);
  assert.equal(await code(c, 'eth_getBlockByNumber', '0x1', false), CODE.unavailable, 'before the history: not null');
  assert.deepEqual(await c.baseBlock(), { block: BASE, blockHash: hash(BASE), timestamp: 1000 + BASE, firstBlock: FIRST, owner: addr(0x51) });
});

test('calls run in the EVM: a result, a revert with its data, a contract that is not there', async () => {
  const c = chain();
  assert.deepEqual(await ask(c, 'eth_call', { to: done.to, data: done.data }, 'latest'), { result: done.outcome.output });
  assert.deepEqual(await ask(c, 'eth_call', { to: done.to, input: done.data, value: '0x0', gas: '0x1c9c380' }, '0x5a'), { result: done.outcome.output });
  assert.deepEqual((await ask(c, 'eth_call', { to: reverted.to, data: reverted.data }, 'latest')).error, { code: 3, message: 'execution reverted', data: reverted.outcome.output });
  assert.deepEqual(await ask(c, 'eth_call', { to: addr(0x999), data: '0x' }), { result: '0x' });
});

test('a call this module cannot run as asked is refused', async () => {
  const c = chain();
  const to = done.to;
  for (const bad of [{ to, value: '0x1' }, { to, gas: '0x5208' }, { to, gasPrice: '0x1' }, { to, chainId: '0x64' }, { data: '0x' }, { to, data: '0x1' }, { to, data: '0x12', input: '0x34' }, { to, blobs: [] }, { to, accessList: [{}] }, { to: '0x12' }, null]) {
    assert.equal(await code(c, 'eth_call', bad, 'latest'), CODE.params, JSON.stringify(bad));
  }
  assert.equal(await code(c, 'eth_call', { to }, 'latest', { [to]: { balance: '0x1' } }), CODE.params);
});

test('accounts: balance, nonce, code and storage, and a proved absence', async () => {
  const c = chain();
  const a = accounts.get(known);
  assert.equal(BigInt((await ask(c, 'eth_getBalance', known, 'latest')).result), BigInt(a.balance));
  assert.equal(BigInt((await ask(c, 'eth_getTransactionCount', known)).result), BigInt(a.nonce));
  assert.equal((await ask(c, 'eth_getCode', known, 'latest')).result, world.code.find((x) => x.hash === a.codeHash).code);
  const s = world.storage[0];
  assert.equal(BigInt((await ask(c, 'eth_getStorageAt', s.address, s.slot, 'latest')).result), BigInt(s.value));
  assert.equal((await ask(c, 'eth_getStorageAt', s.address, '0xffff', 'latest')).result, hash(0));
  const none = addr(0x999);
  assert.deepEqual([(await ask(c, 'eth_getBalance', none)).result, (await ask(c, 'eth_getCode', none)).result, (await ask(c, 'eth_getStorageAt', none, '0x0')).result], ['0x0', '0x', hash(0)]);
});

test('another block\'s state is refused', async () => {
  const c = chain();
  for (const tag of ['pending', 'earliest', '0x59', '0x5b', { blockNumber: '0x59' }, { blockHash: hash(89) }]) {
    assert.equal(await code(c, 'eth_getBalance', known, tag), CODE.unavailable, JSON.stringify(tag));
    assert.equal(await code(c, 'eth_call', { to: done.to, data: done.data }, tag), CODE.unavailable);
  }
  assert.ok('result' in (await ask(c, 'eth_getBalance', known, { blockHash: hash(BASE) })));
  assert.equal(await code(c, 'eth_getBalance', known, 'newest'), CODE.params);
});

test('a base that changes between the check of the named block and the read is refused', async () => {
  const c = chain();
  const { baseBlock } = c;
  c.baseBlock = async () => ({ ...(await baseBlock.call(c)), block: 89, blockHash: hash(89) });
  const reads = [['eth_call', { to: done.to, data: done.data }], ['eth_getBalance', known], ['eth_getTransactionCount', known], ['eth_getCode', known], ['eth_getStorageAt', known, '0x0']];
  for (const [m, ...p] of reads) {
    assert.equal(await code(c, m, ...p, '0x59'), CODE.unavailable, m);
    assert.ok('result' in (await ask(c, m, ...p, 'latest')), m);
  }
});

test('the state\'s block is the verified one, not the base record\'s word', async () => {
  const c = chain({ baseHash: hash(0xbad) });
  await assert.rejects(c.baseBlock(), { name: 'VerifyError' });
  assert.equal(await code(c, 'eth_blockNumber'), CODE.internal);
  assert.equal(c.state1[0].reader.closed, 2, 'read again each time');
});

test('state that is not there is an error, never zero', async () => {
  const c = chain({ missing: known });
  assert.equal(await code(c, 'eth_getBalance', known), CODE.unavailable);
  assert.equal(await code(c, 'eth_getCode', known), CODE.unavailable);
  assert.equal(await code(chain({ missing: done.to }), 'eth_call', { to: done.to, data: done.data }), CODE.unavailable);
  for (const without of [chain({ nibble: 0 }), chain({ there: false }), chain({ bases: false })]) {
    for (const [m, ...p] of [['eth_blockNumber'], ['eth_getBalance', known], ['eth_call', { to: done.to, data: done.data }], ['eth_getLogs', { address: CONTRACT }]]) {
      assert.equal(await code(without, m, ...p), CODE.unavailable, m);
    }
    // Blocks named by their number need no state; a tag does.
    assert.equal(await code(without, 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c' }), CODE.unavailable);
    assert.equal(await code(without, 'eth_getBlockByNumber', 'latest', false), CODE.unavailable);
    assert.equal((await ask(without, 'eth_getBlockByNumber', '0x50', false)).result.number, '0x50');
    assert.deepEqual(await ask(without, 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c', toBlock: '0x50' }), { result: [] });
  }
});

test('unsupported methods are errors by name', async () => {
  const c = chain();
  for (const m of ['eth_estimateGas', 'eth_sendRawTransaction', 'eth_gasPrice', 'constructor', 'toString', '__proto__', undefined]) assert.equal(await code(c, m), CODE.method, String(m));
  assert.equal((await new Rpc().request(c, 'eth_chainId', {})).error.code, CODE.params);
});

test('logs: found through addr1, taken from verified receipts, oldest first', async () => {
  const log = [];
  const at = (block, slot, r = EMITTER) => ({ block, slot, roles: r });
  const c = chain({ log, entries: [at(95, 1), at(80, 2), at(80, 1), at(70, 1), at(60, 1, 0x02), at(55, 1)] });
  const rpc = new Rpc();
  const { result } = await rpc.request(c, 'eth_getLogs', [{ address: CONTRACT, fromBlock: '0x3c', toBlock: 'latest', topics: [TOPIC] }]);
  assert.deepEqual(result.map((l) => [l.blockNumber, l.transactionHash, l.logIndex]), [['0x46', txHash(70, 0), '0x0'], ['0x46', txHash(70, 1), '0x2'], ['0x50', txHash(80, 0), '0x0'], ['0x50', txHash(80, 1), '0x2']]);
  assert.ok(result.every((l) => l.address === CONTRACT));
  assert.deepEqual(log.filter((x) => x[0] === 'receipts').map((x) => x[1]).sort(), [70, 80], 'no block after the state\'s, none where it only received');
  // A served log's transaction is read by its place, checked against the hash, without tx1.
  const tx = (await rpc.request(c, 'eth_getTransactionByHash', [txHash(80, 1)])).result;
  assert.deepEqual([tx.hash, tx.blockNumber, tx.transactionIndex, tx.input, tx.gasPrice, tx.type], [txHash(80, 1), '0x50', '0x1', '0x1234', '0x8', '0x2']);
  const r = (await rpc.request(c, 'eth_getTransactionReceipt', [txHash(80, 1)])).result;
  assert.deepEqual([r.status, r.cumulativeGasUsed, r.logs.length], ['0x0', '0xa410', 2]);
  assert.equal(log.some((x) => x[0] === 'tx1'), false);
  const other = await rpc.request(c, 'eth_getLogs', [{ address: [CONTRACT], fromBlock: '0x3c', topics: [null, [hash(80), hash(1)]] }]);
  assert.equal(other.result.length, 2);
  assert.equal((await rpc.request(c, 'eth_getLogs', [{ address: CONTRACT, fromBlock: '0x3c', topics: [hash(5)] }])).result.length, 0);
});

test('logs after the state\'s block are read when they are asked for, up to the newest one', async () => {
  const c = chain({ entries: [{ block: 95, slot: 1, roles: EMITTER }, { block: 80, slot: 1, roles: EMITTER }] });
  const blocks = async (toBlock) => [...new Set((await ask(c, 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c', toBlock })).result.map((l) => Number(l.blockNumber)))];
  assert.deepEqual(await c.newestLogBlock(), { block: 100, blockHash: hash(100), timestamp: 1100 });
  assert.deepEqual(await blocks('0x64'), [80, 95]);
  assert.deepEqual(await blocks('latest'), [80], 'latest is the state\'s block');
  assert.equal((await chain({ indexed: 97 }).newestLogBlock()).block, 97, 'as far as the index goes');
});

test('a log filter reads the state\'s block once for both its ends', async () => {
  const c = chain();
  const { baseBlock } = c;
  let asked = 0;
  c.baseBlock = async () => ({ ...(await baseBlock.call(c)), block: BASE - asked++ });
  assert.deepEqual(await ask(c, 'eth_getLogs', { address: CONTRACT, fromBlock: 'latest', toBlock: 'latest' }), { result: [] });
  assert.equal(asked, 1);
});

test('logs that would be a part of the answer are errors', async () => {
  const c = chain();
  const e = (await ask(c, 'eth_getLogs', { address: CONTRACT, fromBlock: '0x0', toBlock: 'latest' })).error;
  assert.deepEqual([e.code, e.data], [CODE.unavailable, { name: 'OutOfWindow', firstBlock: FIRST }], 'and says where the history starts');
  assert.equal(await code(c, 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c', toBlock: '0x65' }), CODE.unavailable, 'after the newest verified block');
  assert.equal(await code(chain({ indexed: BASE + 1 }), 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c', toBlock: '0x5c' }), CODE.unavailable, 'after the index');
  assert.equal(await code(c, 'eth_getLogs', { fromBlock: '0x3c' }), CODE.params, 'every contract\'s logs');
  assert.equal(await code(c, 'eth_getLogs', { address: CONTRACT, blockHash: hash(80) }), CODE.params);
  assert.equal(await code(chain({ roles: 0x03 }), 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c' }), CODE.unavailable, 'an index without the role');
  assert.equal(await code(chain({ indexed: BASE - 1 }), 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c' }), CODE.unavailable, 'an index behind the range');
  const many = Array.from({ length: 2500 }, (_, i) => ({ block: 80, slot: 2500 - i, roles: EMITTER }));
  assert.equal(await code(chain({ entries: many }), 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c' }), CODE.limit);
  // 2000 entries read to the last page, which ends below the range: the whole answer.
  const enough = Array.from({ length: 2500 }, (_, i) => ({ block: i < 1900 ? 80 : 55, slot: 2500 - i, roles: EMITTER }));
  assert.equal((await ask(chain({ entries: enough }), 'eth_getLogs', { address: CONTRACT, fromBlock: '0x3c' })).result.length, 2);
});

test('a blob transaction and one with authorizations keep what makes them so', async () => {
  const c = chain();
  const one = { hash: hash(7), index: 0, from: addr(1), to: addr(2), nonce: 1n, value: 0n, gasLimit: 21_000, maxFeePerGas: 9n, maxPriorityFeePerGas: 1n, input: '0x' };
  const get = async (tx) => {
    c.tx = async () => ({ tx: { ...one, ...tx }, header: header(80) });
    return (await ask(c, 'eth_getTransactionByHash', hash(7))).result;
  };
  const blob = await get({ type: 3, maxFeePerBlobGas: 5n, blobVersionedHashes: [hash(1)] });
  assert.deepEqual([blob.maxFeePerBlobGas, blob.blobVersionedHashes, 'authorizationList' in blob], ['0x5', [hash(1)], false]);
  const set = await get({ type: 4, authorizations: [{ chainId: 1n, address: addr(3), nonce: 2n, authority: null }] });
  assert.deepEqual([blob.chainId, 'chainId' in blob], [undefined, false], 'signed for no chain');
  assert.equal((await get({ type: 0, chainId: 5n })).chainId, '0x5', 'its own');
  assert.deepEqual([set.authorizationList, 'blobVersionedHashes' in set], [[{ chainId: '0x1', address: addr(3), nonce: '0x2', authority: null }], false]);
});

test('a transaction not found is an error, not null: tx1 covers a window only', async () => {
  assert.equal(await code(chain(), 'eth_getTransactionByHash', hash(0xdead)), CODE.unavailable);
  assert.equal(await code(chain(), 'eth_getTransactionReceipt', hash(0xdead)), CODE.unavailable);
  assert.equal(await code(chain(), 'eth_getTransactionByHash', '0x12'), CODE.params);
});

test('a chain replaced meanwhile is thrown on, for the worker to ask the new one', async () => {
  const c = chain();
  c.dispose();
  c.state1 = [{}];
  c.wholeBase = async () => null;
  await assert.rejects(new Rpc().request(c, 'eth_blockNumber', []), { name: 'Replaced' });
});

test('topic filters: a place left open, one of several, more places than the log has', () => {
  assert.equal(topicsMatch([], ['0x1']), true);
  assert.equal(topicsMatch([null, '0xa'], ['0x1', '0xA']), true);
  assert.equal(topicsMatch([['0x2', '0x1']], ['0x1']), true);
  assert.equal(topicsMatch(['0x1', null], ['0x1', '0x2']), true);
  assert.equal(topicsMatch(['0x1', null], ['0x1']), false);
  assert.equal(topicsMatch(['0x1', '0x2'], ['0x1']), false);
});
