// Topping up from the reader's wallet (src/wallet.mjs), against a fake EIP-1193 provider:
// finding wallets, switching to Gnosis Chain, the approve and topUp calls and their order.

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { findWallets, connect, topUp, topUpAmount, walletChanged, GNOSIS_CHAIN } from '../src/wallet.mjs';
import { POSTAGE, DAY_BLOCKS } from '../src/funding.mjs';

const TOKEN = '0xdbf3ea6f5bee45c02255b2c26a16f300502f68da';
const ACCOUNT = '0x' + '12'.repeat(20);
const ID = 'ab'.repeat(32);
const word = (v) => '0x' + BigInt(v).toString(16).padStart(64, '0');

// A wallet holding `balance` xBZZ (PLUR) with `allowance` for PostageStamp, on `chain`.
function fakeWallet({ balance, allowance = 0n, chain = '0x1', knowsGnosis = true, refuseTopUp = false, receiptStatus = '0x1', exists = true, remaining = 10n ** 9n, paused = false }) {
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
          state.chain = params[0].chainId;
          return null;
        case 'eth_call': {
          const { to, data } = params[0];
          if (to === POSTAGE && data === '0x420fc4db') return word(TOKEN);
          if (to === POSTAGE && data === '0x5c975abb') return word(paused ? 1 : 0);
          if (to === POSTAGE && data.startsWith('0xc81e25ab')) return word(exists ? 1 : 0) + '0'.repeat(64 * 5);
          if (to === POSTAGE && data.startsWith('0xd71ba7c4')) return word(remaining);
          if (to === POSTAGE && data === '0x053f14da') return word(1000);
          if (to === POSTAGE && data === '0xdd483cfb') return word(17280);
          if (to === TOKEN && data.startsWith('0x70a08231')) return word(balance);
          if (to === TOKEN && data.startsWith('0xdd62ed3e')) return word(state.allowance);
          if (to === POSTAGE && data.startsWith('0xb67644b9')) {
            if (refuseTopUp) throw Object.assign(new Error('execution reverted'), { code: 3 });
            assert.equal(params[0].from, ACCOUNT);
            return '0x';
          }
          throw new Error(`unexpected call ${to} ${data}`);
        }
        case 'eth_sendTransaction': {
          const { to, data } = params[0];
          if (to === TOKEN && data.startsWith('0x095ea7b3')) state.allowance = BigInt('0x' + data.slice(74));
          return '0x' + String(log.length).padStart(64, '0');
        }
        case 'eth_getTransactionReceipt': return { status: receiptStatus };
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
  const hash = await topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total }, { step: (t) => steps.push(t), sleep: async () => {} });
  assert.match(hash, /^0x[0-9a-f]{64}$/);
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
  await topUp(enough.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total }, { sleep: async () => {} });
  assert.equal(enough.log.filter((l) => l.startsWith('eth_sendTransaction')).length, 1);

  const poor = fakeWallet({ balance: total - 1n, chain: '0x64' });
  await assert.rejects(topUp(poor.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total }), /holds/);
  assert.ok(!poor.log.some((l) => l.startsWith('eth_sendTransaction')));

  const refused = fakeWallet({ balance: total, allowance: total, chain: '0x64', refuseTopUp: true });
  await assert.rejects(topUp(refused.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total }), /would refuse/);
  assert.ok(!refused.log.some((l) => l.startsWith('eth_sendTransaction')));

  for (const [opts, err] of [[{ paused: true }, /paused/], [{ exists: false }, /expired/], [{ remaining: 0n }, /run out/], [{ remaining: 1n }, /minimum/]]) {
    const w = fakeWallet({ balance: total, chain: '0x64', ...opts });
    await assert.rejects(topUp(w.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk: 1000n, total }), err);
    assert.ok(!w.log.some((l) => l.startsWith('eth_sendTransaction')), 'refused before anything is signed');
  }

  const failed = fakeWallet({ balance: total, allowance: total, chain: '0x64', receiptStatus: '0x0' });
  await assert.rejects(topUp(failed.provider, { contract: POSTAGE, account: ACCOUNT, id: ID, perChunk, total }, { sleep: async () => {} }), /failed on chain/);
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
});

test('wallet events: the switch to Gnosis and the same account are no change', () => {
  for (const v of ['0x64', '0X64', 100]) assert.equal(walletChanged(v, ACCOUNT), false, String(v));
  for (const v of ['0x1', 1, undefined]) assert.equal(walletChanged(v, ACCOUNT), true, String(v));
  assert.equal(walletChanged([ACCOUNT.toUpperCase().replace('0X', '0x')], ACCOUNT), false);
  assert.equal(walletChanged(['0x' + '34'.repeat(20)], ACCOUNT), true);
  assert.equal(walletChanged([], ACCOUNT), true, 'disconnected in the wallet');
});
