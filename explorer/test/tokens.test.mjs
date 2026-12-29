// Token balances (explorer/src/tokens.mjs): the ABI decoding, and balanceOf run in the EVM
// module over a state1 base, each account, slot and code proved by State1 from the store
// the Rust tests write (crates/wasm/tests/state1-store.bin: its flat base holds a token the
// EVM runs). Run after building both wasm modules:
//   cargo build -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
//   cargo build -p ethswarm-evm --target wasm32-unknown-unknown --profile wasm

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { TOKENS, balances, calls, decodeDecimals, decodeSymbol, decodeUint, atVersion, stateReader, tokenAddress, tokensOf } from '../src/tokens.mjs';
import { load, hex } from '../wasm/e2s.mjs';
import { Blocks1 } from '../wasm/blocks1.mjs';
import { State1 } from '../wasm/state1.mjs';
import { load as loadEvm } from '../wasm/evm.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));
const wasm = (name, env) => readFileSync(process.env[env] ?? `${repo}target/wasm32-unknown-unknown/wasm/${name}.wasm`);
const e2s = await load(wasm('ethswarm_wasm', 'E2S_WASM'));
const evm = await loadEvm(wasm('ethswarm_evm', 'E2S_EVM_WASM'));

const fixture = new Uint8Array(readFileSync(`${repo}crates/wasm/tests/state1-store.bin`));
const view = new DataView(fixture.buffer, fixture.byteOffset);
const chunks = new Map();
let at = 4;
for (let k = view.getUint32(0, true); k > 0; k--) {
  const len = view.getUint32(at + 32, true);
  chunks.set(hex(fixture.slice(at, at + 32)), fixture.slice(at + 36, at + 36 + len));
  at += 36 + len;
}
const meta = JSON.parse(new TextDecoder().decode(fixture.slice(at + 4, at + 4 + view.getUint32(at, true))));

function source(seen = []) {
  return {
    async chunk(address) {
      seen.push(hex(address));
      return chunks.get(hex(address)) ?? null;
    },
    async bytes() {
      return null;
    },
  };
}

const word = (n) => '0x' + BigInt(n).toString(16).padStart(64, '0');

test('ABI: uint, decimals, a string or bytes32 symbol, and what is refused', () => {
  assert.equal(decodeUint(word(42)), 42n);
  assert.equal(decodeUint('0x'), null);
  assert.equal(decodeUint('0x1234'), null);
  assert.equal(decodeDecimals(word(6)), 6);
  assert.equal(decodeDecimals(word(256)), null);
  const str = (s) => {
    const b = Buffer.from(s);
    return '0x' + word(32).slice(2) + word(b.length).slice(2) + b.toString('hex').padEnd(Math.max(1, Math.ceil(b.length / 32)) * 64, '0');
  };
  assert.equal(decodeSymbol(str('USDC')), 'USDC');
  assert.equal(decodeSymbol('0x' + Buffer.from('MKR').toString('hex').padEnd(64, '0')), 'MKR');
  assert.equal(decodeSymbol(str('A‮B')), null, 'a symbol that turns the text around it');
  assert.equal(decodeSymbol(str('X'.repeat(40))), null, 'longer than 32');
  assert.equal(decodeSymbol('0x' + word(32).slice(2) + word(5000).slice(2) + word(0).slice(2)), null, 'a length past 64');
  assert.equal(decodeSymbol(str('X'.repeat(32))), 'X'.repeat(32), 'exactly 32');
  assert.equal(decodeSymbol('0x'), null);
  assert.equal(calls.balanceOf('0x' + '77'.repeat(20)), '0x70a08231' + '0'.repeat(24) + '77'.repeat(20));
  assert.throws(() => tokenAddress('0x12'), TypeError);
  assert.equal(tokenAddress(' 0xA0b86991c6218b36c1d19d4a2e9eb0ce3606eB48 '), '0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48');
});

test('the fixed list: mainnet\'s tokens, each address once', () => {
  const list = tokensOf(1);
  assert.ok(list.length >= 5);
  assert.equal(new Set(list.map((t) => t.address)).size, list.length);
  for (const t of list) assert.equal(tokenAddress(t.address), t.address);
  assert.deepEqual(tokensOf(100), []);
  assert.ok(TOKENS[1].some((t) => t.symbol === 'USDC'));
  assert.equal(new Set(list.map((t) => t.symbol)).size, list.length, 'each symbol once: the page labels a listed token by it');
  // Added 2026-12-20: Ethereum mainnet's SAFE and GNO, not Gnosis chain's bridged GNO.
  const by = Object.fromEntries(list.map((t) => [t.symbol, t]));
  assert.deepEqual(by.SAFE, { symbol: 'SAFE', address: '0x5afe3855358e112b5647b952709e6165e1c1eeee', decimals: 18 });
  assert.deepEqual(by.GNO, { symbol: 'GNO', address: '0x6810e776880c02933d47db1b9fc05908e5386b96', decimals: 18 });
  // Added 2026-12-23: CoW Protocol's COW, not its vesting token vCOW.
  assert.deepEqual(by.COW, { symbol: 'COW', address: '0xdef1ca1fb7fbcdc777520aa7f396b4e015f497ab', decimals: 18 });
  // Added 2026-12-23: Gnosis' OWL, through its proxy (StealthSwap's OWL is another token).
  assert.deepEqual(by.OWL, { symbol: 'OWL', address: '0x1a5f9352af8af974bfc03399e3767df6370d82e4', decimals: 18 });
});

test('balanceOf run in the EVM over state proved from state1', async () => {
  const src = source();
  const blocks = new Blocks1(e2s, src, { chainId: 1, owner: meta.blocks1Owner });
  const trusted = await blocks._fromFinalized(meta.last, meta.hashes[meta.last - meta.first]);
  const state = new State1(e2s, src, { chainId: 1, owner: meta.flatOwner });
  const base = await state.base();
  const header = await blocks.header(base.block, trusted);
  const world = evm.world(header, 1);
  const [token, long] = meta.contracts;
  const got = await balances(world, stateReader(state, header), meta.holder, [
    { address: token.address },
    { address: long.address }, // code that is no token: its calls fail
    { address: '0x' + '42'.repeat(20) }, // no account at all
  ]);
  assert.deepEqual(got[0], { address: token.address, symbol: null, listed: false, decimals: 18, balance: 1234567n, notes: [] });
  assert.ok(got[1].error, 'not a token');
  assert.ok(got[2].error, 'no contract');
  // Another holder of the same token: nothing new to read but its slot.
  const asked = [];
  const read = stateReader(state, header);
  const logged = (needs) => {
    asked.push(needs);
    return read(needs);
  };
  const other = await balances(world, logged, '0x' + '01'.repeat(20), [{ address: token.address }]);
  assert.equal(other[0].balance, 0n);
  assert.equal(asked.length, 1);
  assert.deepEqual([asked[0].accounts, asked[0].code], [[], []]);
  assert.equal(asked[0].slots.length, 1);
  world.close();
  state.close();
});

test('a field that fails keeps the balance; a failure that is not the token\'s ends the list', async () => {
  const world = (fail) => ({
    async call(to, data) {
      if (data.startsWith('0x70a08231')) return { status: 'done', output: '0x' + '5'.padStart(64, '0') };
      if (fail) throw fail;
      return { status: 'reverted', output: '0x' };
    },
  });
  const tok = { address: '0x' + '14'.repeat(20) };
  const [r] = await balances(world(Object.assign(new Error('out of gas'), { name: 'EvmError' })), null, '0x' + '77'.repeat(20), [tok]);
  assert.equal(r.balance, 5n);
  assert.equal(r.decimals, null);
  assert.deepEqual(r.notes, ['decimals not answered', 'symbol not answered']);
  const [m] = await balances(world(Object.assign(new Error('a record is not there'), { name: 'Missing' })), null, '0x' + '77'.repeat(20), [{ ...tok, symbol: 'TOK' }]);
  assert.deepEqual([m.balance, m.symbol, m.listed, m.notes], [5n, 'TOK', true, ['decimals not readable from this node yet']]);
  await assert.rejects(balances(world(Object.assign(new Error('Freedom refuses'), { name: 'Unavailable' })), null, '0x' + '77'.repeat(20), [tok]), (e) => e.name === 'Unavailable');
  let n = 0;
  await assert.rejects(balances(world(null), null, '0x' + '77'.repeat(20), [tok, tok], () => n++ > 0), (e) => e.name === 'Stopped');
});

test('a token whose calls read more than the budget is refused before the reads', async () => {
  let reads = 0;
  const state = { code: async () => { reads++; return { account: null }; }, storage: async () => { reads++; return { account: null }; } };
  const read = stateReader(state, { stateRoot: '0x' + '11'.repeat(32) }).withBudget({ left: 2 });
  const many = { accounts: ['0x' + '01'.repeat(20), '0x' + '02'.repeat(20), '0x' + '03'.repeat(20)], slots: [], code: [] };
  await assert.rejects(read(many), (e) => e.name === 'OverBudget');
  assert.equal(reads, 0);
  const two = await read({ ...many, accounts: many.accounts.slice(0, 2) });
  assert.equal(two.stateRoot, '0x' + '11'.repeat(32));
  await assert.rejects(read({ ...many, accounts: many.accounts.slice(0, 1) }), (e) => e.name === 'OverBudget', 'the budget is spent');
});

test('an account whose code is not on the node is handed in without it', async () => {
  const acct = { nonce: 1n, balance: 0n, storageRoot: '0x' + '22'.repeat(32), codeHash: '0x' + '33'.repeat(32) };
  const state = {
    code: async () => { throw Object.assign(new Error('a code chunk is not there'), { name: 'Missing' }); },
    account: async () => ({ account: acct }),
  };
  const r = await stateReader(state, { stateRoot: '0x' + '11'.repeat(32) })({ accounts: ['0x' + '01'.repeat(20)], slots: [], code: [] });
  assert.deepEqual(r.accounts, [{ address: '0x' + '01'.repeat(20), account: acct }]);
  assert.deepEqual(r.code, []);
});

test('at a version the reads go to accountAt, codeAt and storageAt', async () => {
  const [a, b] = ['0x' + '01'.repeat(20), '0x' + '02'.repeat(20)];
  const acct = { nonce: 1n, balance: 0n, storageRoot: '0x' + '22'.repeat(32), codeHash: '0x' + '33'.repeat(32) };
  const header = { number: 5, stateRoot: '0x' + '11'.repeat(32) };
  const slot = '0x' + '00'.repeat(32);
  // Only the versioned reads: any other name is a TypeError.
  const state = {
    codeAt: async (x, h) => {
      assert.equal(h, header);
      if (x === b) throw Object.assign(new Error('its code is not there'), { name: 'Missing' });
      return { account: acct, code: new Uint8Array([1]) };
    },
    accountAt: async (x, h) => (assert.equal(h, header), { account: { ...acct, nonce: 2n } }),
    storageAt: async (x, slots, h) => (assert.equal(h, header), { account: acct, slots: new Map(slots.map((s) => [s, 9n])) }),
  };
  const r = await stateReader(atVersion(state), header)({ accounts: [a, b], slots: [{ address: a, slot }], code: [] });
  assert.deepEqual(r.accounts, [{ address: a, account: acct }, { address: b, account: { ...acct, nonce: 2n } }]);
  assert.deepEqual(r.slots, [{ address: a, slot, value: 9n }]);
  assert.deepEqual(r.code, [new Uint8Array([1])]);
  assert.equal(r.stateRoot, header.stateRoot);
});

test('a record the node does not have is a missing token, not a wrong balance', async () => {
  const src = source();
  const blocks = new Blocks1(e2s, src, { chainId: 1, owner: meta.blocks1Owner });
  const trusted = await blocks._fromFinalized(meta.last, meta.hashes[meta.last - meta.first]);
  const state = new State1(e2s, src, { chainId: 1, owner: meta.flatOwner });
  const base = await state.base();
  const header = await blocks.header(base.block, trusted);
  const companion = hex(e2s.socAddress(meta.companion, meta.flatOwner));
  const held = chunks.get(companion);
  chunks.delete(companion);
  try {
    const world = evm.world(header, 1);
    const [r] = await balances(world, stateReader(state, header), meta.holder, [{ address: meta.contracts[0].address }]);
    assert.equal(r.missing, true);
    assert.equal(r.balance, undefined);
    world.close();
  } finally {
    chunks.set(companion, held);
    state.close();
  }
});
