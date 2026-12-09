// Topping up from the reader's wallet (src/wallet.mjs), against a fake EIP-1193 provider:
// finding wallets, switching to Gnosis Chain, the approve and topUp calls and their order.

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { shownAsData } from '../src/format.mjs';
import { findWallets, isMobile, metamaskLink, connect, fundWallet, fundFailure, topUp, topUpAmount, topUpFailure, walletChanged, waitForBlock, ask, disconnect, Sent, GNOSIS_CHAIN } from '../src/wallet.mjs';
import { POSTAGE, DAY_BLOCKS } from '../src/funding.mjs';

const TOKEN = '0xdbf3ea6f5bee45c02255b2c26a16f300502f68da';
const ACCOUNT = '0x' + '12'.repeat(20);
const ID = 'ab'.repeat(32);
const word = (v) => '0x' + BigInt(v).toString(16).padStart(64, '0');

// A wallet holding `balance` xBZZ (PLUR) with `allowance` for PostageStamp, on `chain`.
function fakeWallet({ balance, allowance = 0n, chain = '0x1', knowsGnosis = true, refuseTopUp = false, receiptStatus = '0x1', exists = true, remaining = 10n ** 9n, paused = false, depth = 16, price = 1000, failPolls = 0, noReceipt = false, chainAfterChecks = null, refuseDryOnce = false, chainAfterApproval = null, flakyDryOnce = false, cancelTopUp = false, lagAllowance = 0, approveAs = null, hangReceipt = false }) {
  let polls = 0;
  let dryRuns = 0;
  let checked = false;
  const log = [];
  let state = { chain, allowance };
  const provider = {
    async request({ method, params }) {
      log.push(method === 'eth_call' || method === 'eth_sendTransaction' ? `${method} ${params[0].to} ${params[0].data.slice(0, 10)}` : method);
      switch (method) {
        case 'eth_requestAccounts': return [ACCOUNT.toUpperCase().replace('0X', '0x')];
        case 'eth_chainId': return state.chain;
        case 'wallet_switchEthereumChain':
          if (!knowsGnosis) throw Object.assign(new Error('unknown chain'), { code: 4902 });
          state.chain = params[0].chainId;
          return null;
        case 'wallet_addEthereumChain':
          assert.equal(params[0].chainId, GNOSIS_CHAIN.chainId);
          assert.deepEqual(params[0].rpcUrls, ['https://rpc.gnosischain.com']); // Gnosis's own, never a session's
          state.chain = params[0].chainId;
          return null;
        case 'eth_call': {
          const { to, data } = params[0];
          if (to === POSTAGE && data === '0x420fc4db') return word(TOKEN);
          if (to === POSTAGE && data === '0x5c975abb') return word(paused ? 1 : 0);
          if (to === POSTAGE && data.startsWith('0xc81e25ab')) return word(exists ? 1 : 0) + word(depth).slice(2) + '0'.repeat(64 * 4);
          if (to === POSTAGE && data.startsWith('0xd71ba7c4')) return word(remaining);
          if (to === POSTAGE && data === '0x053f14da') return word(price);
          if (to === POSTAGE && data === '0xdd483cfb') { checked = true; if (chainAfterChecks) state.chain = chainAfterChecks; return word(17280); }
          if (to === TOKEN && data.startsWith('0x70a08231')) return word(balance);
          if (to === TOKEN && data.startsWith('0xdd62ed3e')) return word(state.lagging-- > 0 ? state.before : state.allowance);
          if (to === POSTAGE && data.startsWith('0xb67644b9')) {
            if (flakyDryOnce && dryRuns++ === 0) throw new Error('rate limited');
            if (refuseTopUp || (refuseDryOnce && dryRuns++ === 0)) throw Object.assign(new Error('execution reverted'), { code: 3 });
            assert.equal(params[0].from, ACCOUNT);
            return '0x';
          }
          throw new Error(`unexpected call ${to} ${data}`);
        }
        case 'eth_sendTransaction': {
          const { to, data } = params[0];
          if (to === TOKEN && data.startsWith('0x095ea7b3')) {
            state.before = state.allowance;
            state.lagging = lagAllowance;
            state.allowance = approveAs ?? BigInt('0x' + data.slice(74));
            if (chainAfterApproval) state.chain = chainAfterApproval;
          }
          if (to === POSTAGE && cancelTopUp) throw Object.assign(new Error('User rejected'), { code: 4001 });
          return '0x' + String(log.length).padStart(64, '0');
        }
        case 'eth_getTransactionReceipt':
          if (hangReceipt) return new Promise(() => {});
          if (polls++ < failPolls) throw new Error('rate limited');
          return noReceipt ? null : { status: receiptStatus, blockNumber: '0x10' };
        case 'eth_blockNumber': return '0x13';
        default: throw new Error(`unexpected ${method}`);
      }
    },
  };
  return { provider, log, state };
}

test('the amount of a top-up', () => {
  const { perChunk, total } = topUpAmount({ depth: 20 }, 212658n, 7);
  assert.equal(perChunk, 212658n * BigInt(7 * DAY_BLOCKS));
  assert.equal(total, perChunk << 20n);
  assert.throws(() => topUpAmount({ depth: 20 }, 1n, 0));
  assert.throws(() => topUpAmount({ depth: 20 }, 1n, NaN));
});

test('a long reason of a failed connect leaves the advice whole', async () => {
  const provider = { request: async ({ method }) => { if (method === 'eth_requestAccounts') return ['0x' + '12'.repeat(20)]; if (method === 'eth_chainId') return '0x1'; throw Object.assign(new Error('x'.repeat(5000)), { code: 4001 }); } };
  await assert.rejects(connect(provider), (e) => e.code === 4001 && [...e.message.split(' The wallet')[0]].length <= 200 && e.message.includes('x… The wallet') && shownAsData(`That did not work: ${e.message}`).endsWith("if you do not want that."));
});

test('a wallet that answers its chain as a number connects on Gnosis', async () => {
  const provider = { request: async ({ method }) => (method === 'eth_requestAccounts' ? [ACCOUNT] : method === 'eth_chainId' ? 100 : assert.fail(method)) };
  assert.equal(await connect(provider), ACCOUNT);
});

test('connect switches to Gnosis, adding it where the wallet does not know it', async () => {
  const w = fakeWallet({ balance: 0n, knowsGnosis: false });
  assert.equal(await connect(w.provider), ACCOUNT);
  assert.equal(w.state.chain, '0x64');
  assert.ok(w.log.includes('wallet_addEthereumChain'));
});

test('a top-up approves exactly what it takes, checks, then sends', async () => {
  const w = fakeWallet({ balance: 10n ** 18n, allowance: 5n, chain: '0x64' });
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const steps = [];
  const { hash, block } = await topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { step: (t) => steps.push(t), sleep: async () => {} });
  assert.match(hash, /^0x[0-9a-f]{64}$/);
  assert.equal(block, 16);
  assert.equal(w.state.allowance, total, 'the allowance is exactly the top-up');
  const sent = w.log.filter((l) => l.startsWith('eth_sendTransaction'));
  assert.deepEqual(sent, [`eth_sendTransaction ${TOKEN} 0x095ea7b3`, `eth_sendTransaction ${POSTAGE} 0xb67644b9`]);
  // The dry run comes between the approval and the top-up.
  const dry = w.log.indexOf(`eth_call ${POSTAGE} 0xb67644b9`);
  assert.ok(dry > w.log.indexOf(sent[0]) && dry < w.log.lastIndexOf(sent[1]));
  assert.ok(steps.some((t) => /Confirm the top-up/.test(t)));
});

test('enough allowance: no approval; too little xBZZ or a refused dry run: nothing sent', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const enough = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  await topUp(enough.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {} });
  assert.equal(enough.log.filter((l) => l.startsWith('eth_sendTransaction')).length, 1);

  const poor = fakeWallet({ balance: total - 1n, chain: '0x64' });
  await assert.rejects(topUp(poor.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }), /holds/);
  assert.ok(!poor.log.some((l) => l.startsWith('eth_sendTransaction')));

  const refused = fakeWallet({ balance: total, allowance: total, chain: '0x64', refuseTopUp: true });
  await assert.rejects(topUp(refused.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {} }), /would refuse/);
  assert.ok(!refused.log.some((l) => l.startsWith('eth_sendTransaction')));

  for (const [opts, err] of [[{ paused: true }, /paused/], [{ exists: false }, /expired/], [{ remaining: 0n }, /run out/], [{ remaining: 1n }, /minimum/]]) {
    const w = fakeWallet({ balance: total, chain: '0x64', ...opts });
    await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk: 1000n, total: 1000n << 16n, depth: 16, price: 1000n }), err);
    assert.ok(!w.log.some((l) => l.startsWith('eth_sendTransaction')), 'refused before anything is signed');
  }

  const failed = fakeWallet({ balance: total, allowance: total, chain: '0x64', receiptStatus: '0x0' });
  await assert.rejects(topUp(failed.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {} }), /failed on chain/);
  // A status in another form counts as what it says; none, or one not known, is no failure:
  // a Sent with the hash at once, the receipt being in a block.
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  for (const st of ['0x01', 1, true]) assert.equal((await topUp(fakeWallet({ balance: total, allowance: total, chain: '0x64', receiptStatus: st }).provider, args, { sleep: async () => {} })).block, 16);
  for (const st of [0, false, '0x00', 0n, ' 0x0 ']) await assert.rejects(topUp(fakeWallet({ balance: total, allowance: total, chain: '0x64', receiptStatus: st }).provider, args, { sleep: async () => {} }), /failed on chain/);
  for (const st of [null, '', 'success', '0x2']) {
    await assert.rejects(topUp(fakeWallet({ balance: total, allowance: total, chain: '0x64', receiptStatus: st }).provider, args, { sleep: async () => assert.fail('polled again'), timeoutMs: 600000 }),
      (e) => e.name === 'Sent' && e.what === 'the top-up' && /^0x[0-9a-f]{64}$/.test(e.hash) && /is in block 16, but its receipt gives no status/.test(e.message), String(st));
  }
  await assert.rejects(topUp(fakeWallet({ balance: total, allowance: total, chain: '0x64', noReceipt: true }).provider, args, { sleep: async () => {}, timeoutMs: 0 }),
    (e) => e.name === 'Sent' && e.what === 'the top-up' && /^0x[0-9a-f]{64}$/.test(e.hash) && /is not in a block after 0 min/.test(e.message));
  // A pending receipt (no block named, whatever its status), as some nodes answer, is asked again.
  for (const early of [{ status: '0x0', blockNumber: null }, { status: '0x0', blockNumber: null, blockHash: '0x' + '0'.repeat(64) }, { status: null, blockNumber: '0x0' }, { status: '0x1', blockNumber: null }, { status: '0x1', blockNumber: null, blockHash: '0x' + '0'.repeat(64) }, { status: '0x0', blockNumber: '0', blockHash: null }, { status: '0x0', blockNumber: 'pending' }, { status: '0x1', blockNumber: 'Pending ' }]) {
    const pending = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
    const preq = pending.provider.request;
    let first = true;
    pending.provider.request = async (a) => {
      if (a.method === 'eth_getTransactionReceipt' && first) { first = false; return early; }
      return preq(a);
    };
    assert.equal((await topUp(pending.provider, args, { sleep: async () => {} })).block, 16, JSON.stringify(early));
  }
  // A mined receipt whose block number is in a form not read is still mined: said at once.
  const odd = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const oreq = odd.provider.request;
  // A failed one in such a block is no sure failure, but no pending one either: a Sent at once.
  for (const receipt of [{ status: '0x0', blockNumber: '16' }, { status: '0x0', blockNumber: null, blockHash: '0x' + 'ab'.repeat(32) }]) {
    odd.provider.request = async (a) => (a.method === 'eth_getTransactionReceipt' ? receipt : oreq(a));
    await assert.rejects(topUp(odd.provider, args, { sleep: async () => assert.fail('polled again') }), (e) => e.name === 'Sent' && /receipt says it failed, but names its block in a form/.test(e.message), JSON.stringify(receipt));
  }
  for (const receipt of [{ status: 'success', blockNumber: '16' }, { status: 'success', blockNumber: null, blockHash: '0x' + 'ab'.repeat(32) }]) {
    odd.provider.request = async (a) => (a.method === 'eth_getTransactionReceipt' ? receipt : oreq(a));
    await assert.rejects(topUp(odd.provider, args, { sleep: async () => assert.fail('polled again') }), (e) => e.name === 'Sent' && /is in a block, but its receipt gives no status/.test(e.message));
  }
});

test('wallets: EIP-6963 announcements first, else window.ethereum', async () => {
  const listeners = new Map();
  const mkWin = (announce, ethereum) => ({
    ethereum,
    Event: class { constructor(type) { this.type = type; } },
    addEventListener: (t, fn) => listeners.set(t, fn),
    removeEventListener: (t) => listeners.delete(t),
    dispatchEvent: (e) => {
      if (e.type === 'eip6963:requestProvider') for (const d of announce) listeners.get('eip6963:announceProvider')?.({ detail: d });
    },
  });
  const p = { request: async () => null };
  const two = await findWallets(mkWin([{ info: { uuid: 'a', name: 'MetaMask' }, provider: p }, { info: { uuid: 'a', name: 'MetaMask' }, provider: p }, { info: { uuid: 'b', name: 'Rabby' }, provider: { request: p.request } }], p), 1);
  assert.deepEqual(two.map((w) => w.name), ['MetaMask', 'Rabby']);
  const legacy = await findWallets(mkWin([], { request: p.request, isMetaMask: true }), 1);
  assert.deepEqual(legacy.map((w) => w.name), ['MetaMask']);
  assert.deepEqual(await findWallets(mkWin([], undefined), 1), []);
  // An announced name is shown as data: no bidi override, cut by code point, never blank.
  const odd = await findWallets(mkWin([{ info: { uuid: 'c', name: '\u202eevil' }, provider: p }, { info: { uuid: 'd', name: '😀'.repeat(50) }, provider: { request: p.request } }, { info: { uuid: 'e', name: '\u200b\u2060' }, provider: { request: p.request } }, { info: { uuid: 'f', name: '\u200d' }, provider: { request: p.request } }, { info: { uuid: 'g', name: ' '.repeat(40) + 'Rabby' }, provider: { request: p.request } }, { info: { uuid: 'h', name: '\u3164\u2800' }, provider: { request: p.request } }, { info: { uuid: 'i', name: 'Ra' + '\u200b'.repeat(60) + 'bby' }, provider: { request: p.request } }, { info: { uuid: 'j', name: '🦊' }, provider: { request: p.request } }, { info: { uuid: 'k', name: ' '.repeat(9000) + 'x' }, provider: { request: p.request } }, ...['\u{E0080}', '\u2065', '\ue000', '\u0600', '\u200d', '\ufdd0\ufdd1', '\ufff0'].map((name, i) => ({ info: { uuid: `l${i}`, name }, provider: { request: p.request } })), ...['\u{E0080}'.repeat(39) + 'Rabby', 'Ra\u034fbby', '👨\u200d💻 Dev', 'می\u200cخواهم', '\u0600١٢٣ W', 'Rabby' + '\u200d\u3164'.repeat(17), 'Meta\u00adMask', 'Rab\u2060by', '\u200b\u200dRabby', '\u200b'.repeat(8180) + 'MetaMask Wallet Extension', 'Ra\u200b\u200d\u200b\u200dbby', '\ufe0f\u0301\u2800Rabby', '\u0301\u2800'.repeat(30) + 'Rabby' + '\u2800'.repeat(40) + '\u200d '.repeat(20), 'A'.repeat(40) + ' ', 'a'.repeat(38) + ' bbbbbbbbbbbb', 'a' + '\u2800'.repeat(8190) + 'x', 'MetaMask' + '\u2800'.repeat(40) + 'evil', 'A'.repeat(37) + ' \ufe0fbbbbbb', 'Rabby \ufe0f', '❤\ufe0f', ...[' \ufe0f', ' \u200c', '\u2800\ufe0f', ' \u200d', '\u200d '].map((pad) => 'MetaMask' + pad.repeat(20) + 'evil'), 'x \u200d\u0301', 'क\u094d\u200d ख', 'MetaMask' + ' \u0600'.repeat(20) + 'evil', 'x \u200d\u0639', 'a \u0903b', 'a \u200d😀', 'a \u200d\u{1F3FB}', 'MetaMask' + ' \u20dd'.repeat(20) + 'evil', 'Ra\u200d\u200c\u200dbby'].map((name, i) => ({ info: { uuid: `m${i}`, name }, provider: { request: p.request } }))], p), 1);
  assert.deepEqual(odd.map((w) => w.name), ['evil', '😀'.repeat(39) + '…', 'Browser wallet', 'Browser wallet', 'Rabby', 'Browser wallet', 'Rabby', '🦊', 'Browser wallet', ...Array(7).fill('Browser wallet'), 'Rabby', 'Rabby', '👨\u200d💻 Dev', 'می\u200cخواهم', '\u0600١٢٣ W', 'Rabby', 'MetaMask', 'Rabby', 'Rabby', 'MetaMask Wal…', 'Ra\u200dbby', 'Rabby', 'Rabby', 'A'.repeat(40), 'a'.repeat(38) + '…', 'a x', 'MetaMask evil', 'A'.repeat(37) + ' b…', 'Rabby', '❤\ufe0f', ...Array(3).fill('MetaMask evil'), 'MetaMask \u200devil', 'MetaMask\u200d evil', 'x', 'क\u094d\u200d ख', 'MetaMask \u0600evil', 'x \u200d\u0639', 'a \u0903b', 'a \u200d😀', 'a \u{1F3FB}', 'MetaMask evil', 'Ra\u200dbby']);
});

test('wallet events: the switch to Gnosis and the same account are no change', () => {
  for (const v of ['0x64', '0X64', 100]) assert.equal(walletChanged(v, ACCOUNT), false, String(v));
  for (const v of ['0x1', 1, undefined, null, '', true, '100x', '100', '1e2', ' 0x64 ', '0o144']) assert.equal(walletChanged(v, ACCOUNT), true, String(v));
  assert.equal(walletChanged([ACCOUNT.toUpperCase().replace('0X', '0x')], ACCOUNT), false);
  assert.equal(walletChanged(['0x' + '34'.repeat(20)], ACCOUNT), true);
  assert.equal(walletChanged([], ACCOUNT), true, 'disconnected in the wallet');
});

test('after a transaction is out: polls that fail are asked again, a timeout is Sent, never "did not go through"', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const flaky = fakeWallet({ balance: total, allowance: total, chain: '0x64', failPolls: 3 });
  assert.equal((await topUp(flaky.provider, args, { sleep: async () => {} })).block, 16);
  const lost = fakeWallet({ balance: total, allowance: total, chain: '0x64', noReceipt: true });
  await assert.rejects(topUp(lost.provider, args, { sleep: async () => {}, timeoutMs: -1 }), (e) => e.name === 'Sent' && e.what === 'the top-up' && /may still go through/.test(e.message) && /^0x/.test(e.hash));
});

test('refused before signing: another depth or price than read, a chain left before a send', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  for (const [opts, err] of [[{ depth: 17 }, /depth 17/], [{ price: 1100 }, /price is 1100/]]) {
    const w = fakeWallet({ balance: total, chain: '0x64', ...opts });
    await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }), err);
    assert.ok(!w.log.some((l) => l.startsWith('eth_sendTransaction')));
  }
  const moved = fakeWallet({ balance: total, chain: '0x64', chainAfterChecks: '0x1' });
  await assert.rejects(topUp(moved.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }), /no longer on Gnosis/);
  assert.ok(!moved.log.some((l) => l.startsWith('eth_sendTransaction')));
});

test('after the approval the allowance is read until it shows the total; an amount changed in the wallet is named', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const lagging = fakeWallet({ balance: total, chain: '0x64', lagAllowance: 2 });
  await topUp(lagging.provider, args, { sleep: async () => {} });
  assert.equal(lagging.log.filter((l) => l.startsWith('eth_sendTransaction')).length, 2);
  assert.equal(lagging.log.filter((l) => l.startsWith(`eth_call ${TOKEN} 0xdd62ed3e`)).length, 4); // before, twice behind, then the total
  const edited = fakeWallet({ balance: total, chain: '0x64', approveAs: total / 2n });
  let err;
  const sleep = (ms) => new Promise((r) => setTimeout(r, Math.min(ms, 5)));
  // Any value short of the total is waited for, up to the bound (here 300 ms).
  await assert.rejects(topUp(edited.provider, args, { sleep, timeoutMs: 3000 }), (e) => { err = e; return e.approved === true && e.allowance === total / 2n && /the allowance is 0\.\d+ xBZZ after the approval, the top-up takes/.test(e.message); });
  assert.equal(edited.log.filter((l) => l.startsWith('eth_sendTransaction')).length, 1);
  const reads = edited.log.filter((l) => l.startsWith(`eth_call ${TOKEN} 0xdd62ed3e`)).length;
  assert.ok(reads > 2, `the allowance was read ${reads} times`); // once before, then more than once after
  assert.match(topUpFailure(err), /take up to 0\.\d+ xBZZ from this account, and nothing more\.$/);
});

test('a wallet request that never settles fails after its bound: a receipt poll then counts as failed', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64', hangReceipt: true });
  await assert.rejects(ask(w.provider, { method: 'eth_getTransactionReceipt', params: ['0x1'] }, 5), /no answer to eth_getTransactionReceipt within/);
  const real = globalThis.setTimeout;
  globalThis.setTimeout = (fn, ms, ...a) => real(fn, Math.min(ms, 5), ...a); // the 30 s bound, in 5 ms
  try {
    await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {}, timeoutMs: -1 }), (e) => e.name === 'Sent' && e.what === 'the top-up');
  } finally {
    globalThis.setTimeout = real;
  }
});

test('text past the input cap is cut with a mark; a request that throws at once leaves no timer', async () => {
  assert.equal(shownAsData('\u00ad'.repeat(8200) + 'real reason'), '…');
  assert.equal(shownAsData('x'.repeat(9000), 10000).length, 8193);
  await assert.rejects(ask({ request() { throw new Error('at once'); } }, { method: 'eth_chainId' }, 5), /at once/);
});

test('an allowance that still reads as before the approval is named as a node behind', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, chain: '0x64', lagAllowance: 99 });
  await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {}, timeoutMs: -1 }), (e) => /still reads 0\.00 xBZZ, as before the approval: the wallet's node may be behind.*If it asks, approve the amount as shown$/.test(e.message) && /take the amount approved from/.test(topUpFailure(e)));
});

test('a dry run refused right after the approval is tried once more', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, chain: '0x64', refuseDryOnce: true });
  await topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {} });
  assert.equal(w.log.filter((l) => l.startsWith('eth_sendTransaction')).length, 2);
});

test('a chain switch declined after the account was given says the site may stay connected, revoking nothing', async () => {
  const log = [];
  const provider = {
    async request({ method }) {
      log.push(method);
      if (method === 'eth_requestAccounts') return [ACCOUNT];
      if (method === 'eth_chainId') return '0x1';
      if (method === 'wallet_switchEthereumChain') throw Object.assign(new Error('User rejected the request.'), { code: 4001 });
      throw new Error(`unexpected ${method}`);
    },
  };
  await assert.rejects(connect(provider), (e) => e.code === 4001 && /^User rejected the request\. The wallet may list this site as connected now/.test(e.message));
  assert.ok(!log.includes('wallet_revokePermissions'));
  await assert.rejects(connect({ request: async ({ method }) => { if (method === 'eth_requestAccounts') return ['0x1']; throw new Error(method); } }), /the wallet gave no account\. The wallet may list this site/);
});

test('disconnect ends the connection where the wallet can', async () => {
  const log = [];
  assert.equal(await disconnect({ request: async (a) => { log.push(a); return null; } }), true);
  assert.deepEqual(log[0], { method: 'wallet_revokePermissions', params: [{ eth_accounts: {} }] });
  assert.equal(await disconnect({ request: async () => { throw Object.assign(new Error('no such method'), { code: -32601 }); } }), false);
});

test('waitForBlock waits until the node is past the block', async () => {
  let n = 10;
  const p = { request: async () => '0x' + (n++).toString(16) };
  assert.equal(await waitForBlock(p, 12, { sleep: async () => {} }), true);
  assert.ok(n >= 15);
  assert.equal(await waitForBlock({ request: async () => '0x1' }, 12, { sleep: async () => {}, timeoutMs: -1 }), false);
});

test('after the approval: a lost receipt or a refusal say the approval went through', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const lost = fakeWallet({ balance: total, chain: '0x64', noReceipt: true });
  await assert.rejects(topUp(lost.provider, args, { sleep: async () => {}, timeoutMs: -1 }), (e) => e.name === 'Sent' && e.what === 'the approval' && !e.approved);
  const refused = fakeWallet({ balance: total, chain: '0x64', refuseTopUp: true });
  await assert.rejects(topUp(refused.provider, args, { sleep: async () => {} }), (e) => /would refuse/.test(e.message) && e.approved === true);
});

test('a refused dry run with enough allowance is not tried again', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64', refuseDryOnce: true });
  let slept = 0;
  await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => { slept++; } }), (e) => /would refuse/.test(e.message) && !e.approved);
  assert.equal(slept, 0);
});

test('after the approval: a chain left or a cancel say so; a dry run failing without a revert is asked again', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const moved = fakeWallet({ balance: total, chain: '0x64', chainAfterApproval: '0x1' });
  await assert.rejects(topUp(moved.provider, args, { sleep: async () => {} }), (e) => /the top-up was not sent/.test(e.message) && e.approved === true);
  const cancelled = fakeWallet({ balance: total, chain: '0x64', cancelTopUp: true });
  await assert.rejects(topUp(cancelled.provider, args, { sleep: async () => {} }), (e) => e.code === 4001 && e.approved === true);
  const flaky = fakeWallet({ balance: total, allowance: total, chain: '0x64', flakyDryOnce: true });
  await topUp(flaky.provider, args, { sleep: async () => {} });
  assert.equal(flaky.log.filter((l) => l.startsWith('eth_sendTransaction')).length, 1);
});

test('a wallet-wrapped rate limit is asked again, a wrapped revert is final, a frozen cancel keeps its code', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const wrap = (inner, reverts) => {
    const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
    const req = w.provider.request;
    let n = 0;
    w.provider.request = async (a) => {
      if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9') && (reverts || n++ === 0)) throw Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: inner });
      return req(a);
    };
    return w;
  };
  const limited = wrap({ code: 429, message: 'Too many requests' }, false);
  await topUp(limited.provider, args, { sleep: async () => {} });
  const reverted = wrap({ code: 3, message: 'execution reverted: batch does not exist' }, true);
  let slept = 0;
  await assert.rejects(topUp(reverted.provider, args, { sleep: async () => { slept++; } }), /would refuse.*does not exist/);
  assert.equal(slept, 0);
  const down = wrap({ code: 429, message: 'Too many requests' }, true);
  await assert.rejects(topUp(down.provider, args, { sleep: async () => {} }), /could not be checked/);
  const frozen = fakeWallet({ balance: total, chain: '0x64' });
  const req = frozen.provider.request;
  frozen.provider.request = async (a) => {
    if (a.method === 'eth_sendTransaction' && a.params[0].to === POSTAGE) throw Object.freeze({ code: 4001, message: 'User rejected' });
    return req(a);
  };
  await assert.rejects(topUp(frozen.provider, args, { sleep: async () => {} }), (e) => e.code === 4001 && e.approved === true);
  // Any other error of the send may come after the wallet sent it: its outcome is not known.
  const relay = fakeWallet({ balance: total, chain: '0x64' });
  const req2 = relay.provider.request;
  relay.provider.request = async (a) => {
    if (a.method === 'eth_sendTransaction' && a.params[0].to === POSTAGE) throw Object.assign(new Error('Request timed out\u202e.'), { code: -32603 });
    return req2(a);
  };
  await assert.rejects(topUp(relay.provider, args, { sleep: async () => {} }), (e) => e.name === 'Sent' && e.what === 'the top-up' && e.hash === null && e.code === -32603
    && /^the top-up may have been sent: the wallet answered "Request timed out" when asked/.test(e.message) && /Outcome not known yet/.test(topUpFailure(e)));
  // Refused before anything was signed: a wrapped cancel, a provider error, the wallet's gas check.
  for (const [err, check] of [
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { originalError: { code: 4001 } } }), (e) => e.code === 4001 && topUpFailure(e).startsWith('Cancelled in the wallet. The approval went through')],
    [Object.assign(new Error('Disconnected'), { code: 4900 }), (e) => e.name === 'Sent' && e.code === 4900],
    [Object.assign(new Error('user rejected action'), { code: 'ACTION_REJECTED', info: { error: { code: 4001 } } }), (e) => e.code === 4001 && e.cause?.code === 'ACTION_REJECTED'],
    [Object.assign(new Error('Unsupported'), { code: 4200 }), (e) => e.name !== 'Sent' && e.code === 4200],
    [Object.assign(new Error('transaction reverted'), { code: -32015, data: '0x08c379a0' }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('transaction reverted (0x12)'), { code: -32015, data: '0x12' }), (e) => e.name === 'Sent'],
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, cause: { code: -32602 } }), (e) => e.name === 'Sent'],
    [Object.assign(new Error('Request timed out'), { code: -32603, cause: { code: 4001 } }), (e) => e.name === 'Sent'],
    [Object.assign(new Error('could not coalesce error'), { code: 'UNKNOWN_ERROR', error: { code: 3, message: 'execution reverted' } }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('missing revert data'), { code: 'CALL_EXCEPTION', info: { error: { code: 4200 } } }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('VM execution error.'), { code: -32015, data: '0x' }), (e) => e.name === 'Sent'],
    [Object.assign(new Error('VM execution error.'), { code: -32015, data: 'Reverted 0x12' }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('VM execution error.'), { code: -32015, data: 'Reverted 0x' }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('VM execution error.'), { code: -32015, data: '0x08c379a0' }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('VM execution error.'), { code: -32015, data: '0x123456789' }), (e) => e.name === 'Sent'],
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { originalError: { code: -32000, message: 'insufficient funds for gas * price + value' } } }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: 4200, message: 'Unsupported method' } }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32000, data: { message: 'insufficient funds' } } }), (e) => e.name === 'Sent'],
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32015, message: 'VM execution error.', data: 'Reverted 0x' } }), (e) => e.name !== 'Sent'],
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: 4001, message: 'User denied' } }), (e) => e.code === 4001],
    [Object.assign(new Error('Chain disconnected'), { code: 4901 }), (e) => e.name === 'Sent'],
    [Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32000, message: 'insufficient funds for gas * price + value' } }), (e) => e.name !== 'Sent' && /did not go through/.test(topUpFailure(e))],
    [Object.assign(new Error('execution reverted'), { code: -32603, data: { code: 3, message: 'execution reverted' } }), (e) => e.name !== 'Sent'],
  ]) {
    const w = fakeWallet({ balance: total, chain: '0x64' });
    const r = w.provider.request;
    w.provider.request = async (a) => {
      if (a.method === 'eth_sendTransaction' && a.params[0].to === POSTAGE) throw err;
      return r(a);
    };
    await assert.rejects(topUp(w.provider, args, { sleep: async () => {} }), check);
  }
});

test('a check that finds the depth or the price moved since the read marks its error stale', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const base = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total };
  await assert.rejects(topUp(w.provider, { ...base, depth: 17, price: 1000n }), (e) => e.stale === true && /at depth 16 now, not 17 as read/.test(e.message));
  await assert.rejects(topUp(w.provider, { ...base, depth: 16, price: 2000n }), (e) => e.stale === true && /PLUR now, not 2000 as read/.test(e.message));
  await assert.rejects(topUp(w.provider, { ...base, total: total - 1n, depth: 16, price: 1000n }), (e) => e.stale === undefined && /does not match the batch's depth/.test(e.message));
});

test('a revert as Nethermind words it, wrapped by the wallet, is final', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const req = w.provider.request;
  w.provider.request = async (a) => {
    if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9')) throw Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32015, message: 'VM execution error.', data: 'Reverted 0x' } });
    return req(a);
  };
  let slept = 0;
  await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => { slept++; } }), /would refuse/);
  assert.equal(slept, 0);
});

test('the words for a failed top-up, with the approval that stands', () => {
  const approved = (e) => Object.assign(e, { approved: true });
  assert.equal(topUpFailure({ code: 4001 }), 'Cancelled in the wallet.');
  assert.match(topUpFailure(approved({ code: 4001 })), /^Cancelled in the wallet\. The approval went through/);
  assert.match(topUpFailure(approved(new Error('the wallet is no longer on Gnosis Chain: the top-up was not sent'))), /not sent\. The approval went through/);
  const sent = approved(new Sent('the top-up was sent (0x1) but is not in a block', '0x1', 'the top-up'));
  assert.equal(topUpFailure(sent), 'Sent, outcome not known yet: the top-up was sent (0x1) but is not in a block.');
  assert.match(topUpFailure(new Sent('the approval was sent (0x1)', '0x1', 'the approval')), /^The top-up was not sent: the approval was sent/);
  assert.doesNotMatch(topUpFailure(new Error('x')), /approval/);
});

test('bare 0x data is no revert: asked again', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const req = w.provider.request;
  let n = 0;
  w.provider.request = async (a) => {
    if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9') && n++ === 0) throw Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: '0x' });
    return req(a);
  };
  let slept = 0;
  await topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => { slept++; } });
  assert.equal(n, 2);
  assert.ok(slept >= 1);
});

test('revert data nested by the wallet is a revert, and its data is in the reason', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const req = w.provider.request;
  w.provider.request = async (a) => {
    if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9')) throw Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32000, message: 'VM execution error.', data: '0x08c379a0' + (32).toString(16).padStart(64, '0') + (2).toString(16).padStart(64, '0') + '6e6f'.padEnd(64, '0') } });
    return req(a);
  };
  await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {} }), /would refuse this top-up: VM execution error \("no"\)/);
});

test('an Error(string) revert shows its text; a hash next to a rate limit is no revert', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const text = 'batch does not exist';
  const hex = [...new TextEncoder().encode(text)].map((b) => b.toString(16).padStart(2, '0')).join('');
  const encoded = '0x08c379a0' + (32).toString(16).padStart(64, '0') + text.length.toString(16).padStart(64, '0') + hex.padEnd(64, '0');
  const failing = (err, times) => {
    const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
    const req = w.provider.request;
    let n = 0;
    w.provider.request = async (a) => {
      if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9') && n++ < times) throw err;
      return req(a);
    };
    return w;
  };
  const reverted = failing(Object.assign(new Error(''), { code: -32603, data: encoded }), 9);
  await assert.rejects(topUp(reverted.provider, args, { sleep: async () => {} }), /would refuse this top-up: "batch does not exist"/);
  const limited = failing(Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32005, message: 'limit exceeded', data: '0xdeadbeefdeadbeef' } }), 1);
  let slept = 0;
  await topUp(limited.provider, args, { sleep: async () => { slept++; } });
  assert.equal(slept, 1);
  const custom = failing(Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: '0x1234abcd' }), 9);
  await assert.rejects(topUp(custom.provider, args, { sleep: async () => {} }), /could not be checked \(Internal JSON-RPC error \(0x1234abcd\)\)\. .*may be refusing it/);
  const panic = failing(Object.assign(new Error('x'), { code: -32603, data: '0x4e487b71' + (0x11).toString(16).padStart(64, '0') }), 9);
  await assert.rejects(topUp(panic.provider, args, { sleep: async () => {} }), /Panic\(0x11\)/);
  const nothing = failing(undefined, 9);
  await assert.rejects(topUp(nothing.provider, args, { sleep: async () => {} }), (e) => /could not be checked\. Read the batches again/.test(e.message));
});

test('revert shapes: a short Error payload, Nethermind\'s "Reverted 0x…" decoded, a limit with hex data asked again', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const failing = (err, times) => {
    const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
    const req = w.provider.request;
    let n = 0;
    w.provider.request = async (a) => {
      if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9') && n++ < times) throw err;
      return req(a);
    };
    w.calls = () => n;
    return w;
  };
  // A cut-off Error payload is not plainly a revert: asked again, then named neutrally.
  const short = failing(Object.assign(new Error('VM error'), { code: -32603, data: { code: -32603, message: 'VM error', data: '0x08c379a0aabbccdd' } }), 9);
  await assert.rejects(topUp(short.provider, args, { sleep: async () => {} }), (e) => /could not be checked \(VM error \(0x08c379a0aabbccdd\)\)/.test(e.message) && /data in parentheses may say why/.test(e.message));
  assert.equal(short.calls(), 2);
  // A Panic under a limit's code is still the contract's.
  const panic = failing(Object.assign(new Error('limit'), { code: -32002, data: '0x4e487b71' + (0x12).toString(16).padStart(64, '0') }), 9);
  await assert.rejects(topUp(panic.provider, args, { sleep: async () => {} }), /would refuse this top-up: limit \(Panic\(0x12\)\)/);
  const text = 'paused';
  const hex = [...new TextEncoder().encode(text)].map((b) => b.toString(16).padStart(2, '0')).join('');
  const encoded = '0x08c379a0' + (32).toString(16).padStart(64, '0') + text.length.toString(16).padStart(64, '0') + hex.padEnd(64, '0');
  const nm = failing(Object.assign(new Error('VM execution error'), { code: -32015, data: 'Reverted ' + encoded }), 9);
  await assert.rejects(topUp(nm.provider, args, { sleep: async () => {} }), /would refuse this top-up: VM execution error \("paused"\)/);
  // Not plainly a revert: asked again once, after 2 s.
  for (const err of [
    Object.assign(new Error('limit exceeded'), { code: -32005, data: '0xdeadbeef' }),
    Object.assign(new Error('limit exceeded'), { code: -32005, data: { data: '0x4e487b71' } }),
    Object.assign(new Error('request timed out'), { code: -32603, data: '0x' + 'ab'.repeat(36) }),
    Object.assign(new Error('RateLimitExceeded'), { code: -32603, data: '0x12345678' }),
    Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32603, message: 'upstream error', data: '0xabcdef01' } }),
    Object.assign(new Error('batch lifetime out of range'), { code: -32603, data: '0x1234abcd' }),
    Object.assign(new Error('execution error'), { code: -32000, data: '0x1234abcd' }),
    Object.assign(new Error('VM execution error.'), { code: -32015, data: '0x12' }),
    Object.assign(new Error('limit exceeded, request reverted by gateway'), { code: -32005 }),
    Object.assign(new Error('resource unavailable: upstream reverted to fallback node'), { code: -32002 }),
    Object.assign(new Error('limit exceeded'), { code: -32005, data: '0x4ee9bc0f' + 'ab'.repeat(32) }),
  ]) {
    const w = failing(err, 1);
    const sleeps = [];
    await topUp(w.provider, args, { sleep: async (ms) => { sleeps.push(ms); } });
    assert.deepEqual(sleeps, [2000]);
    assert.equal(w.calls(), 2);
  }
  // Plainly a revert, whatever its words: final at once.
  const encode = (t) => '0x08c379a0' + (32).toString(16).padStart(64, '0') + t.length.toString(16).padStart(64, '0') + [...new TextEncoder().encode(t)].map((b) => b.toString(16).padStart(2, '0')).join('').padEnd(64, '0');
  for (const err of [
    Object.assign(new Error('VM execution error: timeout'), { code: -32015, data: '0x08c379a0aabbccdd' }),
    Object.assign(new Error('VM execution error.'), { code: -32015, data: '0x1234abcd' }),
    Object.assign(new Error('Internal JSON-RPC error: rate limited by contract'), { code: -32603, data: encode('rate limited') }),
    Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: 3, message: 'timeout', data: '0x1234abcd' } }),
    Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: '0x68aebbc5' }),
    Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: { code: -32603, data: '0x4ee9bc0f' } }),
    Object.assign(new Error('rate limited'), { code: -32005, data: { data: '0xb72bcb2f' } }),
    Object.assign(new Error('execution error'), { code: -32000, data: { code: -32005, data: encode('paused') } }),
  ]) {
    const w = failing(err, 9);
    await assert.rejects(topUp(w.provider, args, { sleep: async () => {} }), /would refuse/);
    assert.equal(w.calls(), 1);
  }
});

test('PostageStamp\'s own errors are named in the reason', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const req = w.provider.request;
  w.provider.request = async (a) => {
    if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9')) throw Object.assign(new Error('Internal JSON-RPC error.'), { code: -32603, data: '0x68aebbc5' });
    return req(a);
  };
  await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {} }), /would refuse this top-up: Internal JSON-RPC error \(BatchExpired\)/);
});

test('an Error(string) is shown as data: control characters, bad UTF-8 and a long text', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  const encodeHex = (hex) => '0x08c379a0' + (32).toString(16).padStart(64, '0') + (hex.length / 2).toString(16).padStart(64, '0') + hex.padEnd(Math.ceil(hex.length / 64) * 64 || 64, '0');
  const ascii = (t) => [...new TextEncoder().encode(t)].map((b) => b.toString(16).padStart(2, '0')).join('');
  const failing = (data) => {
    const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
    const req = w.provider.request;
    w.provider.request = async (a) => {
      if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9')) throw Object.assign(new Error('VM error'), { code: -32603, data });
      return req(a);
    };
    return w;
  };
  await assert.rejects(topUp(failing(encodeHex(ascii('a\nb"c'))).provider, args, { sleep: async () => {} }), (e) => e.message.endsWith('VM error ("a b”c")') && !e.message.includes('\n'));
  await assert.rejects(topUp(failing(encodeHex(ascii('👨\u200d👩 no'))).provider, args, { sleep: async () => {} }), (e) => e.message.endsWith('VM error ("👨\u200d👩 no")'));
  await assert.rejects(topUp(failing(encodeHex(ascii('a\u2028b\u202ec'))).provider, args, { sleep: async () => {} }), (e) => e.message.endsWith('VM error ("a b c")'));
  await assert.rejects(topUp(failing('0x4e487b71' + 'f'.repeat(64)).provider, args, { sleep: async () => {} }), (e) => /Panic\(0xfffffffff…\)\)$/.test(e.message));
  await assert.rejects(topUp(failing(encodeHex('ff fe'.replace(' ', ''))).provider, args, { sleep: async () => {} }), /would refuse/);
  await assert.rejects(topUp(failing(encodeHex(ascii('x'.repeat(70)))).provider, args, { sleep: async () => {} }), (e) => /"x{55}…"\)$/.test(e.message));
  // A plain revert() wrapped under a node failure's code beside an execution error's is one.
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const req = w.provider.request;
  w.provider.request = async (a) => {
    if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9')) throw Object.assign(new Error('Internal error'), { code: -32002, data: { code: -32000, message: 'execution reverted' } });
    return req(a);
  };
  await assert.rejects(topUp(w.provider, args, { sleep: async () => {} }), /would refuse/);
});

test('a -32000 relaying a revert in other words beside a node failure\'s code is one; a wallet\'s words are shown as data', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const args = { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n };
  for (const inner of [{ code: -32000, message: 'VM execution error.', data: 'Reverted 0x' }, { code: -32000, message: 'err: execution reverted' }, { code: -32000, message: 'rpc error: code = Unknown desc = execution reverted' }, { code: -32000, message: 'VM Exception while processing transaction: reverted with reason string' }]) {
    const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
    const req = w.provider.request;
    w.provider.request = async (a) => {
      if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9')) throw Object.assign(new Error('Internal error'), { code: -32002, data: inner });
      return req(a);
    };
    await assert.rejects(topUp(w.provider, args, { sleep: async () => {} }), /would refuse/);
  }
  const shown = topUpFailure(new Error('line\nbreak \u202eevil\u200bhidden' + 'x'.repeat(700)));
  assert.ok(shown.startsWith('The top-up did not go through: line break  evil hidden'));
  assert.ok(shown.endsWith('x…'));
  assert.equal(Array.from(shown).length, 'The top-up did not go through: '.length + 600);
  assert.equal(topUpFailure({ code: -32603, data: {} }), 'The top-up did not go through: error -32603.');
  assert.equal(topUpFailure(new Error('')), 'The top-up did not go through: no reason given.');
  assert.equal(topUpFailure({ code: null, message: '' }), 'The top-up did not go through: no reason given.');
  assert.equal(topUpFailure(new Error('ok\u{E0041}\u{E0042} \u0600١ so\u00adft')), 'The top-up did not go through: ok   \u0600١ soft.');
  // A cut keeps whole surrogate pairs, and drops a mark or half a flag left at its end.
  const astral = topUpFailure(new Error('😀'.repeat(700)));
  assert.ok(astral.endsWith('😀…') && !/[\ud800-\udfff](?![\udc00-\udfff])/.test(astral.replace(/[\ud800-\udbff][\udc00-\udfff]/g, '')));
  assert.ok(topUpFailure(new Error('x'.repeat(598) + '\u0600١٢')).endsWith('x…'));
  assert.ok(topUpFailure(new Error('x'.repeat(598) + '🇩🇪🇩🇪')).endsWith('x…'));
  assert.ok(topUpFailure(new Error('x'.repeat(597) + '\u200d🇩🇪🇩🇪')).endsWith('x…'));
  assert.ok(topUpFailure(new Error('x'.repeat(597) + '\u0600🇩🇪🇩🇪')).endsWith('x…'));
  // Line breaks, bidi controls and zero-width spaces are spaces; what scripts and emoji
  // write with stays (joiners, selectors, marks, Hebrew points, an ideographic variant).
  assert.equal(shownAsData('a\u2028b\u202ec\u200bd'), 'a b c d');
  // Runs are cut short: marks past 8 on one character, selectors and joiners past one (an emoji's U+FE0F U+200D stays).
  assert.equal(shownAsData('a' + '\u0301'.repeat(500)), 'a' + '\u0301'.repeat(8) + ' ');
  assert.equal(shownAsData('ok' + '\u{E0100}'.repeat(200) + '\u3164'), 'ok\u{E0100} \u3164');
  assert.equal(shownAsData('a\u200d\u200c\u200db'), 'a\u200d b');
  assert.equal(shownAsData('x\ufe0f\u200d\u200dy'), 'x\ufe0f\u200d y');
  assert.equal(shownAsData('x\u200c\ufe0f\u200dy'), 'x\u200c y');
  assert.equal(shownAsData('\u0928\u094d\u200d \u0928\u094d\u200c'), '\u0928\u094d\u200d \u0928\u094d\u200c'); // a virama's joiner
  assert.equal(shownAsData('a\ufe0e\u200cb a\u200c\u200db'), 'a\ufe0e b a\u200c b');
  // Cut on purpose (each kept pair is room for hidden bits): Mongolian's selector then joiner.
  assert.equal(shownAsData('a\u180b\u200db'), 'a\u180b b');
  // Cut on purpose: an emoji's pair on a character that already has 7 marks, a flag's tags.
  assert.equal(shownAsData('a' + '\u0301'.repeat(7) + '\ufe0f\u200d\u{1F525}'), 'a' + '\u0301'.repeat(7) + '\ufe0f \u{1F525}');
  assert.equal(shownAsData('\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F} x'), '\u{1F3F4}' + ' '.repeat(7) + 'x');
  assert.equal(shownAsData('x' + '\u200d\ufe0f'.repeat(50)), 'x\u200d ');
  assert.equal(shownAsData('a' + ('\u0301'.repeat(8) + '\u200c').repeat(30)), 'a' + '\u0301'.repeat(8) + ' ');
  assert.equal(shownAsData('\u2764\ufe0f\u200d\u{1F525}'), '\u2764\ufe0f\u200d\u{1F525}');
  assert.equal(shownAsData('👨\u200d👩 ❤\ufe0f 1\ufe0f\u20e3 \u2139\ufe0f \u05e9\u05c1\u05bc\u05b8\u05bd\u0591 \u845b\u{E0100}'), '👨\u200d👩 ❤\ufe0f 1\ufe0f\u20e3 \u2139\ufe0f \u05e9\u05c1\u05bc\u05b8\u05bd\u0591 \u845b\u{E0100}');
  // Tags are format characters, so spaces, in a flag too (it shows as a black one).
  const tags = (t) => [...t].map((c) => String.fromCodePoint(0xE0000 + c.codePointAt(0))).join('');
  assert.equal(topUpFailure(new Error(`a\u{1F3F4}${tags('ignore')}\u{E007F} \u0890١`)), `The top-up did not go through: a\u{1F3F4}${' '.repeat(7)} \u0890١.`);
  assert.match(topUpFailure(new Sent('the top-up may have been sent, but the wallet gave no transaction hash', null, 'the top-up')), /^Outcome not known yet/);
  // A Sent's advice is never cut.
  const long = new Sent('the top-up was sent (0x1) ' + 'y'.repeat(700) + ' read the batches again before another try', '0x1', 'the top-up');
  assert.ok(topUpFailure(long).endsWith('before another try.'));
  // A -32000 that only mentions a revert in passing beside a limit is no revert.
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const req = w.provider.request;
  let n = 0;
  w.provider.request = async (a) => {
    if (a.method === 'eth_call' && a.params[0].data.startsWith('0xb67644b9') && n++ === 0) throw Object.assign(new Error('x'), { code: -32005, data: { code: -32000, message: 'backend error: failed to revert state, retry' } });
    return req(a);
  };
  await topUp(w.provider, args, { sleep: async () => {} });
  assert.equal(n, 2);
});

test('a wallet that answers no transaction hash: Sent, nothing polled', async () => {
  const { perChunk, total } = topUpAmount({ depth: 16 }, 1000n, 2);
  const w = fakeWallet({ balance: total, allowance: total, chain: '0x64' });
  const req = w.provider.request;
  w.provider.request = async (a) => (a.method === 'eth_sendTransaction' ? { id: 'x'.repeat(500) } : req(a));
  await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total, depth: 16, price: 1000n }, { sleep: async () => {} }), (e) => e.name === 'Sent' && e.hash === null && /no transaction hash/.test(e.message));
  assert.ok(!w.log.includes('eth_getTransactionReceipt'));
});

test('funding the rolling batches\' wallet sends one xBZZ transfer, after a balance check', async () => {
  const node = '0x' + 'cd'.repeat(20);
  const w = fakeWallet({ balance: 10n ** 17n, chain: '0x1' });
  const steps = [];
  const { hash, block } = await fundWallet(w.provider, { contract: POSTAGE, account: ACCOUNT, to: node, amount: 5n * 10n ** 16n }, { step: (t) => steps.push(t), sleep: async () => {} });
  assert.match(hash, /^0x[0-9a-f]{64}$/);
  assert.equal(block, 16);
  assert.equal(w.state.chain, '0x64', 'switched to Gnosis first');
  const sent = w.log.filter((l) => l.startsWith('eth_sendTransaction'));
  assert.deepEqual(sent, [`eth_sendTransaction ${TOKEN} 0xa9059cbb`], 'a transfer on the token, no approval');
  assert.ok(steps.includes('Confirm the transfer in your wallet…'));
  // More than the account holds: nothing sent.
  const poor = fakeWallet({ balance: 1n, chain: '0x64' });
  await assert.rejects(fundWallet(poor.provider, { contract: POSTAGE, account: ACCOUNT, to: node, amount: 2n }), /holds 0.00 xBZZ, the transfer takes 0.00/);
  assert.ok(!poor.log.some((l) => l.startsWith('eth_sendTransaction')));
  await assert.rejects(fundWallet(poor.provider, { contract: POSTAGE, account: ACCOUNT, to: '0x12', amount: 2n }), /address/);
  await assert.rejects(fundWallet(poor.provider, { contract: POSTAGE, account: ACCOUNT, to: node, amount: 0n }), /above 0/);
  assert.equal(fundFailure(Object.assign(new Error('User rejected'), { code: 4001 })), 'Cancelled in the wallet.');
  assert.equal(fundFailure(new Sent('the transfer was sent (0xab) but is not in a block: read the batches again', '0xab', 'the transfer')), 'Sent, outcome not known yet: the transfer was sent (0xab) but is not in a block: read its balance again.');
  assert.match(fundFailure(new Error('insufficient funds for gas')), /^The transfer did not go through: insufficient funds/);
});

test('the MetaMask app link and the phone check', () => {
  assert.equal(metamaskLink({ protocol: 'https:', host: 'ethonswarm.eth.limo', pathname: '/', hash: '#/settings' }), 'https://link.metamask.io/dapp/ethonswarm.eth.limo/');
  assert.equal(metamaskLink({ protocol: 'https:', host: 'example.org:8443', pathname: '/explorer/' }), 'https://link.metamask.io/dapp/example.org:8443/explorer/');
  assert.equal(metamaskLink({ protocol: 'http:', host: '127.0.0.1:8080', pathname: '/' }), null, 'not over plain http');
  assert.equal(metamaskLink(undefined), null);
  assert.equal(isMobile({ userAgentData: { mobile: true }, userAgent: 'X11; Linux' }), true, 'client hints mobile: true counts');
  assert.equal(isMobile({ userAgentData: { mobile: false }, userAgent: 'Mozilla/5.0 (Linux; Android 14; SM-X710)' }), true, 'an Android tablet');
  assert.equal(isMobile({ userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 5 }), true, 'an iPad');
  assert.equal(isMobile({ userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 0 }), false, 'a Mac');
  assert.equal(isMobile({ userAgentData: { mobile: false }, userAgent: 'Mozilla/5.0 (X11; Linux x86_64)' }), false);
  assert.equal(isMobile({ userAgent: 'Mozilla/5.0 (Android 14; Mobile; rv:133.0) Gecko/133.0 Firefox/133.0' }), true);
  assert.equal(isMobile({ userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X)' }), true);
  assert.equal(isMobile({ userAgent: 'Mozilla/5.0 (X11; Linux x86_64)' }), false);
  assert.equal(isMobile(undefined), false);
});
