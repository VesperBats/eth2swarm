// The settings' batch funding (src/funding.mjs): the config's list, the contract reads
// through a fake RPC, and the days, worst case and costs computed from them.

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { fillStatus, currentBatches, publisherReserve, parseFunding, parseBzz, walletRow, provenFunding, readFunding, fundingRows, fundingDue, worstBlocks, topUpHint, READ_AGAIN, NO_BLOCK, UNKNOWN, bzz, POSTAGE, GNOSIS_RPC, FRESH_MS } from '../src/funding.mjs';
import { parseConfig } from '../src/config.mjs';
import { readdirSync, readFileSync } from 'node:fs';

const ID = (c) => c.repeat(64);
const word = (v) => BigInt(v).toString(16).padStart(64, '0');

test('the config names the batches', () => {
  assert.equal(parseFunding(undefined), null);
  const f = parseFunding({ batches: [{ dataset: 'blocks1', batch: '0x' + ID('A') }, { dataset: 'state1 nibble 0', batch: ID('b') }] });
  assert.deepEqual(f.batches, [{ dataset: 'blocks1', id: ID('a') }, { dataset: 'state1 nibble 0', id: ID('b') }]);
  assert.equal(f.contract, POSTAGE);
  assert.deepEqual(f.rpc, GNOSIS_RPC);
  assert.throws(() => parseFunding({ batches: [] }), /batches/);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: '0x12' }] }), /batch ID/);
  assert.throws(() => parseFunding({ batches: [{ dataset: '<b>', batch: ID('a') }] }), /label/);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }, { dataset: 'y', batch: ID('A') }] }), /twice/);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], rpc: ['ftp://x'] }), /rpc/);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], rpc: ['http://rpc.example'] }), /https/);
  assert.equal(parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], rpc: ['http://localhost:9545'] }).rpc[0], 'http://localhost:9545');
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: [ID('a')] }] }), /batch ID/);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], rpc: ['https://[gnosis'] }), /rpc/);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], rpc: ['https://u:p@rpc.example'] }), /rpc/);
  for (const u of ['http://[::1]:8545', 'http://127.0.0.2:8545', 'http://myotis.localhost:8545']) assert.equal(parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], rpc: [u] }).rpc[0], u);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], contract: ['0x' + 'a'.repeat(40)] }), /contract/);
  assert.throws(() => parseFunding({ batches: [{ dataset: 'x', batch: ID('a') }], contract: '0x12' }), /contract/);

  const base = { chain: 1, anchor: { period: 1, root: '0x' + ID('c') } };
  assert.equal(parseConfig(JSON.stringify(base)).funding, null);
  const c = parseConfig(JSON.stringify({ ...base, funding: { batches: [{ dataset: 'lc1', batch: ID('d') }] } }));
  assert.equal(c.funding.batches[0].id, ID('d'));
  const bad = parseConfig(JSON.stringify({ ...base, funding: [] }));
  assert.equal(bad.funding, null);
  assert.match(bad.fundingError, /funding/);
});

test('every shipped config parses, a funding list included where one is', () => {
  const dir = new URL('../configs/', import.meta.url);
  const files = readdirSync(dir).filter((n) => n.endsWith('.json'));
  assert.ok(files.includes('mainnet.json'));
  for (const n of files) {
    const c = parseConfig(readFileSync(new URL(n, dir), 'utf8'));
    assert.equal(c.fundingError, null, n);
  }
  // The mainnet release has no funding section (owner's decision, 2026-12-21): the settings
  // hide it until one comes back.
  assert.equal(parseConfig(readFileSync(new URL('mainnet.json', dir), 'utf8')).funding, null);
  // And the one in index.html, which a build without E2S_CONFIG ships.
  const page = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
  const m = page.match(/<script type="application\/json" id="e2s-config">([\s\S]*?)<\/script>/);
  assert.equal(parseConfig(m[1]).fundingError, null);
});

// A fake RPC: `price`, `out` (currentTotalOutPayment) and `batches` by ID: {depth,
// remaining} or absent (expired, deleted). Every call must name the block it first gave.
// `short`: batches() answers '0x'; `huge`: an answer far past the cap.
const TOKEN = '0xdbf3ea6f5bee45c02255b2c26a16f300502f68da';
function fakeRpc({ price, batches, out = 5_000_000n, fail = new Set(), short = false, huge = false, chain = '0x64', latestOnly = false, wallet = null }) {
  const calls = [];
  const BLOCK = '0x2f61ce4';
  const answer = (body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status: 200 });
  const fetchFn = async (url, init) => {
    calls.push(url);
    if (fail.has(url)) return new Response('busy', { status: 503 });
    const { method, params } = JSON.parse(init.body);
    if (method === 'eth_chainId') return answer({ jsonrpc: '2.0', id: 1, result: chain });
    if (method === 'eth_blockNumber') return answer({ jsonrpc: '2.0', id: 1, result: BLOCK });
    if (method === 'eth_getBalance') {
      assert.deepEqual(params, [wallet.address, '0x' + (parseInt(BLOCK, 16) - 2).toString(16)]);
      return answer({ jsonrpc: '2.0', id: 1, result: '0x' + wallet.xdai.toString(16) });
    }
    assert.equal(method, 'eth_call');
    if (params[0].to === TOKEN) {
      assert.equal(params[0].data, '0x70a08231' + wallet.address.slice(2).padStart(64, '0'));
      return answer({ jsonrpc: '2.0', id: 1, result: '0x' + word(wallet.bzz) });
    }
    if (latestOnly && params[1] !== 'latest') return answer({ jsonrpc: '2.0', id: 1, error: { code: -32000, message: 'historical state not available' } });
    if (!latestOnly) assert.equal(params[1], '0x' + (parseInt(BLOCK, 16) - 2).toString(16), 'every call at the same block, 2 behind the head');
    assert.equal(params[0].to, POSTAGE);
    const data = params[0].data;
    const b = batches[data.slice(10)];
    let result;
    if (huge) return answer('{"jsonrpc":"2.0","id":1,"result":"0x' + '0'.repeat(10000) + '"}');
    if (short && data.startsWith('0xc81e25ab')) result = '0x';
    else if (data === '0x053f14da') result = '0x' + word(price);
    else if (data === '0x51b17cd0') result = '0x' + word(out);
    else if (data === '0x420fc4db') result = '0x' + TOKEN.slice(2).padStart(64, '0');
    else if (data.startsWith('0xc81e25ab')) result = '0x' + (b ? word(1) + word(b.depth) + word(16) + word(1) + word(out + b.remaining) + word(9) : word(0).repeat(6));
    else throw new Error(`unexpected call ${data}`);
    return answer({ jsonrpc: '2.0', id: 1, result });
  };
  return { fetchFn, calls };
}

test('reads the batches, falls back to the next RPC, and skips expired ones', async () => {
  const funding = parseFunding({ batches: [{ dataset: 'head', batch: ID('1') }, { dataset: 'blocks1', batch: ID('2') }, { dataset: 'old', batch: ID('3') }] });
  const price = 212658n;
  const { fetchFn, calls } = fakeRpc({
    price,
    batches: { [ID('1')]: { depth: 22, remaining: 12373458676n }, [ID('2')]: { depth: 23, remaining: price * 17280n * 12n } },
    fail: new Set([GNOSIS_RPC[0]]),
  });
  const read = await readFunding(funding, { fetchFn, now: () => 1_000_000 });
  assert.equal(read.rpc, GNOSIS_RPC[1]);
  assert.ok(calls.includes(GNOSIS_RPC[0]));
  assert.equal(read.price, price);
  assert.deepEqual(read.batches.map((b) => [b.dataset, b.exists, b.depth]), [['head', true, 22], ['blocks1', true, 23], ['old', false, null]]);

  const { rows, total } = fundingRows(read);
  assert.deepEqual(rows.map((r) => [r.dataset, r.status]), [['old', 'expired'], ['head', 'low'], ['blocks1', 'ok']]);
  const head = rows[1];
  assert.ok(Math.abs(head.days - 3.367) < 0.01, `head: ${head.days} days`);
  assert.ok(Math.abs(head.worstDays - 2.94) < 0.02, `worst case: ${head.worstDays}`);
  assert.equal(head.until, 1_000_000 + Math.floor(12373458676 / 212658) * 5000);
  // A day of a depth-22 batch at this price: 212,658 · 17,280 · 2^22 PLUR ≈ 1.54 xBZZ.
  assert.equal(bzz(head.costPerDay), '1.54 xBZZ');
  assert.equal(rows[2].days, 12);
  assert.equal(bzz(rows[2].topUp), bzz(price * 17280n * 18n * (1n << 23n)));
  assert.equal(total, head.costPerDay + rows[2].costPerDay);
});

test('a batch run out but not yet deleted is expired; a short or oversized answer tries the next RPC', async () => {
  const funding = parseFunding({ batches: [{ dataset: 'a', batch: ID('1') }, { dataset: 'b', batch: ID('2') }] });
  const batches = { [ID('1')]: { depth: 20, remaining: 1000n }, [ID('2')]: { depth: 20, remaining: 0n } };
  const read = await readFunding(funding, { fetchFn: fakeRpc({ price: 10n, batches }).fetchFn });
  assert.deepEqual(read.batches.map((b) => [b.exists, b.remaining]), [[true, 1000n], [true, 0n]]);
  assert.deepEqual(fundingRows(read).rows.map((r) => r.status), ['expired', 'critical']);
  // A rolling batch with days left is neither low nor critical; one run out is expired.
  const rolling = { ...read, batches: read.batches.map((b) => ({ ...b, rolling: true })) };
  assert.deepEqual(fundingRows(rolling).rows.map((r) => r.status), ['expired', 'rolling']);
  const short = fakeRpc({ price: 10n, batches, short: true });
  await assert.rejects(readFunding(funding, { fetchFn: short.fetchFn }), /ABI result/);
  assert.ok(GNOSIS_RPC.every((u) => short.calls.includes(u)), 'both RPCs were asked');
  await assert.rejects(readFunding(funding, { fetchFn: fakeRpc({ price: 10n, batches, huge: true }).fetchFn }), /longer than the 4096 bytes/);
});

test('no RPC answering is one error naming each', async () => {
  const funding = parseFunding({ batches: [{ dataset: 'x', batch: ID('1') }] });
  const { fetchFn } = fakeRpc({ price: 1n, batches: {}, fail: new Set(GNOSIS_RPC) });
  await assert.rejects(readFunding(funding, { fetchFn }), (e) => GNOSIS_RPC.every((u) => e.message.includes(new URL(u).host)));
});

test('a read a newer one superseded stops, asking no further RPC', async () => {
  const funding = parseFunding({ batches: [{ dataset: 'x', batch: ID('1') }] });
  const stopper = new AbortController();
  const { fetchFn, calls } = fakeRpc({ price: 1n, batches: {}, fail: new Set([GNOSIS_RPC[0]]) });
  const stopping = async (url, init) => {
    const r = await fetchFn(url, init);
    if (url === GNOSIS_RPC[0]) stopper.abort(new Error('superseded'));
    return r;
  };
  await assert.rejects(readFunding(funding, { fetchFn: stopping, signal: stopper.signal }), /superseded/);
  assert.ok(!calls.includes(GNOSIS_RPC[1]), 'the second RPC is not asked');
  await assert.rejects(readFunding(funding, { fetchFn, signal: stopper.signal }), /superseded/);
});

test('critical below two days, and the worst case', () => {
  const read = { price: 100n, at: 0, batches: [{ dataset: 'a', id: ID('1'), exists: true, depth: 16, remaining: 100n * 17280n }] };
  assert.equal(fundingRows(read).rows[0].status, 'critical');
  // At the fastest rise, 12.4 days at today's price last about 8.3 (the design doc's figure).
  const blocks = 12.4 * 17280;
  assert.ok(Math.abs(worstBlocks(BigInt(Math.round(blocks)) * 1000n, 1000n) / 17280 - 8.3) < 0.15);
  assert.equal(worstBlocks(0n, 5n), 0);
  assert.equal(bzz(15_000_000_000_000_000n), '1.50 xBZZ');
  assert.equal(bzz(4_000_000_000_000n), '0.00 xBZZ');
});

test('the settings read only once asked, then at most once in 10 minutes', () => {
  assert.equal(fundingDue({ asked: false, reading: false, tried: 0 }, 1e12), false);
  assert.equal(fundingDue({ asked: true, reading: false, tried: 0 }, 1e12), true);
  assert.equal(fundingDue({ asked: true, reading: true, tried: 0 }, 1e12), false);
  assert.equal(fundingDue({ asked: true, reading: false, tried: 1e12 - FRESH_MS + 1 }, 1e12), false, 'a failed or done read is not repeated at once');
  assert.equal(fundingDue({ asked: true, reading: false, tried: 1e12 - FRESH_MS - 1 }, 1e12), true);
});

test('an RPC on another chain is named so, and a fetch that fails names the origin to allow', async () => {
  const funding = parseFunding({ batches: [{ dataset: 'head', batch: ID('1') }], rpc: ['http://localhost:8545'] });
  const { fetchFn } = fakeRpc({ price: 1n, batches: {}, chain: '0x1' });
  await assert.rejects(readFunding(funding, { fetchFn }), /localhost:8545: it is chain 1, not Gnosis Chain \(100\)/);
  const refused = async () => { throw Object.freeze(new TypeError('Failed to fetch')); }; // frozen: marked on a new error
  const odd = async () => new Response('{"jsonrpc":"2.0","id":1,"result":"0x64"}', { status: 200 });
  await assert.rejects(readFunding(funding, { fetchFn: refused, origin: 'https://example.eth.limo' }), /Failed to fetch \(is it running, and does it allow requests from https:\/\/example\.eth\.limo\?\)/);
  await assert.rejects(readFunding(funding, { fetchFn: odd, origin: 'https://example.eth.limo' }), (e) => !/does it allow/.test(e.message));
});

test('a node that answers eth_call at latest only is asked the round again there', async () => {
  const funding = parseFunding({ batches: [{ dataset: 'head', batch: ID('1') }], rpc: ['http://localhost:8545'] });
  const { fetchFn } = fakeRpc({ price: 10n, batches: { [ID('1')]: { depth: 20, remaining: 10n ** 9n } }, latestOnly: true });
  await assert.rejects(readFunding(funding, { fetchFn }), /historical state/); // a public RPC's round is not asked twice
  const r = await readFunding(funding, { fetchFn, latest: true });
  assert.equal(r.batches[0].exists, true);
  assert.equal(r.block, null); // read at latest: no block it could name
});

test('a top-up\'s hint follows the reads after it', () => {
  const msg = 'Done: topped up.';
  const m = { block: 100, msg };
  // At or past the block: taken back, done.
  assert.deepEqual(topUpHint(m, msg, { block: 100 }), { msg, again: false });
  assert.deepEqual(topUpHint(m, msg + READ_AGAIN, { block: 101 }), { msg, again: false });
  // Behind it, or failed: read again.
  assert.deepEqual(topUpHint(m, msg, { block: 99 }), { msg: msg + READ_AGAIN, again: true });
  assert.deepEqual(topUpHint(m, msg + READ_AGAIN, null), { msg: msg + READ_AGAIN, again: true });
  // A read with no block cannot tell, a later one with a block settles it.
  assert.deepEqual(topUpHint(m, msg + READ_AGAIN, { block: null }), { msg: msg + NO_BLOCK, again: true });
  assert.deepEqual(topUpHint(m, msg + NO_BLOCK, { block: 120 }), { msg, again: false });
  assert.deepEqual(topUpHint(m, msg + NO_BLOCK, null), { msg: msg + NO_BLOCK, again: true });
  // The top-up's block not known: no read can tell, said once, a failed read included.
  const u = { block: null, msg };
  assert.deepEqual(topUpHint(u, msg, null), { msg: msg + UNKNOWN, again: false });
  assert.deepEqual(topUpHint(u, msg, { block: 120 }), { msg: msg + UNKNOWN, again: false });
  assert.deepEqual(topUpHint(u, msg, { block: null }), { msg: msg + UNKNOWN, again: false });
  // Another message since: left alone.
  assert.deepEqual(topUpHint(m, 'Not sent: the wallet refused.', { block: 120 }), { msg: 'Not sent: the wallet refused.', again: false });
});

test('the config may name the postage records that prove the batches', () => {
  const base = { batches: [{ dataset: 'x', batch: ID('a') }] };
  assert.equal(parseFunding(base).proof, null);
  const anchor = { period: 3852, root: '0x' + ID('C') };
  const f = parseFunding({ ...base, proof: { owner: '0x' + 'AB'.repeat(20), anchor } });
  assert.deepEqual(f.proof, { owner: '0x' + 'ab'.repeat(20), anchor: { period: 3852, root: '0x' + ID('c') }, interval: null, fast: 0 });
  assert.equal(f.wallet, null);
  assert.equal(parseFunding({ ...base, proof: { owner: '0x' + 'ab'.repeat(20), anchor, interval: 90 } }).proof.interval, 90);
  assert.equal(parseFunding({ ...base, proof: { owner: '0x' + 'ab'.repeat(20), anchor, fast: 8 } }).proof.fast, 8);
  for (const fast of [0, 65, 2.5, '8']) {
    assert.throws(() => parseFunding({ ...base, proof: { owner: '0x' + 'ab'.repeat(20), anchor, fast } }), /fast/);
  }
  assert.throws(() => parseFunding({ ...base, proof: { owner: '0x12', anchor } }), /owner/);
  assert.throws(() => parseFunding({ ...base, proof: { owner: '0x' + 'ab'.repeat(20), anchor: { period: -1, root: anchor.root } } }), /anchor/);
  assert.throws(() => parseFunding({ ...base, proof: { owner: '0x' + 'ab'.repeat(20), anchor, interval: 0 } }), /interval/);
  assert.throws(() => parseFunding({ ...base, contract: '0x' + '11'.repeat(20), proof: { owner: '0x' + 'ab'.repeat(20), anchor } }), /PostageStamp only/);
});

test('a proven read takes the shape of an RPC read, timed by its block', () => {
  const funding = parseFunding({ batches: [{ dataset: 'lc1', batch: ID('a') }, { dataset: 'gone', batch: ID('b') }] });
  const answer = {
    interval: 693_360,
    blockNumber: 49_690_831,
    timestamp: 1_765_240_000,
    lastPrice: '212488',
    batches: [
      { id: '0x' + ID('a'), owner: '0x' + '12'.repeat(20), depth: 22, immutable: true, remaining: '43853397473' },
      { id: '0x' + ID('b'), owner: '0x' + '00'.repeat(20), depth: 0, immutable: false, remaining: '0' },
    ],
  };
  const read = provenFunding(answer, funding);
  assert.equal(read.proven, true);
  assert.equal(read.rpc, null);
  assert.equal(read.block, 49_690_831);
  assert.equal(read.at, 1_765_240_000_000);
  assert.equal(read.price, 212488n);
  assert.deepEqual(read.batches[0], { dataset: 'lc1', id: ID('a'), exists: true, depth: 22, immutable: true, remaining: 43853397473n });
  assert.equal(read.batches[1].exists, false);
  const { rows } = fundingRows(read);
  // 206,382 blocks of 5 s at that price: 11.9 days from the proven block.
  assert.equal(rows.find((r) => r.dataset === 'lc1').status, 'ok');
  assert.ok(Math.abs(rows.find((r) => r.dataset === 'lc1').days - 11.94) < 0.01);
  // Read three hours later: three hours fewer, the same end date.
  const later = fundingRows(read, read.at + 3 * 3600_000).rows.find((r) => r.dataset === 'lc1');
  assert.ok(Math.abs(later.days - (11.94 - 0.125)) < 0.01);
  assert.equal(later.until, rows.find((r) => r.dataset === 'lc1').until);
  // Past its end: expired, though the proven block still had balance.
  assert.equal(fundingRows(read, read.at + 13 * 86400_000).rows.find((r) => r.dataset === 'lc1').status, 'expired');
  assert.throws(() => provenFunding({ ...answer, batches: answer.batches.slice(0, 1) }, funding), /does not prove/);
  assert.throws(() => provenFunding({ ...answer, lastPrice: '0' }, funding), /no price/);
});

test('the node wallet of the rolling batches: its config, its read, and its days', async () => {
  assert.equal(parseBzz('0.19'), 1_900_000_000_000_000n);
  assert.equal(parseBzz('5'), 50_000_000_000_000_000n);
  assert.equal(parseBzz('.5'), 5_000_000_000_000_000n);
  for (const bad of ['', '.', '1e3', '-1', '0.00000000000000001', 5]) assert.equal(parseBzz(bad), null, String(bad));
  const address = '0x' + 'Ab'.repeat(20);
  const base = { batches: [{ dataset: 'lc1', batch: ID('1') }] };
  const funding = parseFunding({ ...base, wallet: { address, label: 'rolling batches', perDay: '0.19' } });
  assert.deepEqual(funding.wallet, { address: address.toLowerCase(), label: 'rolling batches', perDay: 1_900_000_000_000_000n });
  for (const wallet of [{ address: '0x12', label: 'x', perDay: '1' }, { address, label: '', perDay: '1' }, { address, label: 'x', perDay: '0' }, { address, label: 'x', perDay: 1 }, 'x']) {
    assert.throws(() => parseFunding({ ...base, wallet }), /wallet/);
  }
  const w = { address: address.toLowerCase(), bzz: 20_700_000_000_000_000_0n, xdai: 3n * 10n ** 17n };
  const read = await readFunding(funding, { fetchFn: fakeRpc({ price: 10n, batches: { [ID('1')]: { depth: 20, remaining: 1n } }, wallet: w }).fetchFn });
  assert.deepEqual(read.wallet, { bzz: w.bzz, xdai: w.xdai });
  const row = walletRow(funding.wallet, read.wallet);
  assert.equal(Math.round(row.days), 109);
  assert.equal(row.status, 'ok');
  assert.equal(walletRow(funding.wallet, { bzz: 19n * 10n ** 15n, xdai: 0n }).status, 'low');
  assert.equal(walletRow(funding.wallet, { bzz: 10n ** 15n, xdai: 0n }).status, 'empty');
  // No wallet in the config: none read.
  assert.equal((await readFunding(parseFunding(base), { fetchFn: fakeRpc({ price: 10n, batches: { [ID('1')]: { depth: 20, remaining: 1n } } }).fetchFn })).wallet, null);
});

test('a batch is full where the streaming publishers stop by default, nearly full from 70 %', () => {
  // The publishers keep max(⌈cap/10⌉, min(16, cap/2)) free (src/sink.rs, FillCheck).
  assert.equal(publisherReserve(32), 16);
  assert.equal(publisherReserve(64), 16);
  assert.equal(publisherReserve(256), 26);
  assert.equal(publisherReserve(2), 1);
  // Depth 22 (64 a bucket): the publisher stops at 49.
  assert.equal(fillStatus({ utilization: 44, capacity: 64 }), 'room');
  assert.equal(fillStatus({ utilization: 45, capacity: 64 }), 'nearly');
  assert.equal(fillStatus({ utilization: 48, capacity: 64 }), 'nearly');
  assert.equal(fillStatus({ utilization: 49, capacity: 64 }), 'full');
  assert.equal(fillStatus({ utilization: 64, capacity: 64 }), 'full');
  // Depth 21 (32 a bucket): the publisher stops at 17, before 70 %.
  assert.equal(fillStatus({ utilization: 16, capacity: 32 }), 'room');
  assert.equal(fillStatus({ utilization: 17, capacity: 32 }), 'full');
  // Depth 23 (128): nearly from 90, full from 113.
  assert.equal(fillStatus({ utilization: 89, capacity: 128 }), 'room');
  assert.equal(fillStatus({ utilization: 90, capacity: 128 }), 'nearly');
  assert.equal(fillStatus({ utilization: 113, capacity: 128 }), 'full');
});

test("the table shows the publisher's current list, else the release's", () => {
  const funding = parseFunding({ batches: [{ dataset: 'head', batch: ID('a') }] });
  assert.deepEqual(currentBatches(funding, null), [{ dataset: 'head', id: ID('a'), rolling: false }]);
  assert.deepEqual(currentBatches(funding, { interval: 45, batches: [] }), [{ dataset: 'head', id: ID('a'), rolling: false }]);
  const list = { interval: 45, batches: [{ id: ID('b'), label: 'head', rolling: false }, { id: ID('c'), label: 'lc1 per epoch', rolling: true }] };
  assert.deepEqual(currentBatches(funding, list), [{ dataset: 'head', id: ID('b'), rolling: false }, { dataset: 'lc1 per epoch', id: ID('c'), rolling: true }]);
  // The rows keep `rolling`, so the table offers no top-up for it.
  const answer = {
    interval: 45, blockNumber: 1, timestamp: 1_765_240_000, lastPrice: '212488',
    batches: [ID('b'), ID('c')].map((id) => ({ id: '0x' + id, owner: '0x' + '12'.repeat(20), depth: 20, immutable: true, remaining: '43853397473' })),
  };
  const { rows } = fundingRows(provenFunding(answer, { ...funding, batches: currentBatches(funding, list) }));
  assert.deepEqual(rows.map((r) => [r.dataset, r.rolling]), [['head', false], ['lc1 per epoch', true]]);
});
