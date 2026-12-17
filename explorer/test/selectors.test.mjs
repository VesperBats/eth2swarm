// The hand-written function selectors of wallet.mjs and funding.mjs, checked against keccak256
// of their signatures, computed here independently of the literals (issue 177). The deployed
// PostageStamp (funding.mjs, POSTAGE) holds every one of its selectors below in its code, and
// `batches(bytes32)` answers (owner, depth, bucketDepth, immutable, normalisedBalance,
// lastUpdatedBlockNumber): checked by hand on Gnosis Chain on 2026-12-17, not by this test.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as wallet from '../src/wallet.mjs';
import * as funding from '../src/funding.mjs';
import { calls } from '../src/tokens.mjs';

// Keccak-256 (the original padding, as Ethereum uses it), small and slow: for tests only.
const RC = [
  0x0000000000000001n, 0x0000000000008082n, 0x800000000000808an, 0x8000000080008000n,
  0x000000000000808bn, 0x0000000080000001n, 0x8000000080008081n, 0x8000000000008009n,
  0x000000000000008an, 0x0000000000000088n, 0x0000000080008009n, 0x000000008000000an,
  0x000000008000808bn, 0x800000000000008bn, 0x8000000000008089n, 0x8000000000008003n,
  0x8000000000008002n, 0x8000000000000080n, 0x000000000000800an, 0x800000008000000an,
  0x8000000080008081n, 0x8000000000008080n, 0x0000000080000001n, 0x8000000080008008n,
];
const ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61], [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]];
const M = (1n << 64n) - 1n;
const rot = (x, n) => (n === 0 ? x : ((x << BigInt(n)) | (x >> BigInt(64 - n))) & M);

function keccakF(a) {
  for (const rc of RC) {
    const c = [0, 1, 2, 3, 4].map((x) => a[x][0] ^ a[x][1] ^ a[x][2] ^ a[x][3] ^ a[x][4]);
    const d = [0, 1, 2, 3, 4].map((x) => c[(x + 4) % 5] ^ rot(c[(x + 1) % 5], 1));
    a = a.map((col, x) => col.map((v) => v ^ d[x]));
    const b = [0, 1, 2, 3, 4].map(() => [0n, 0n, 0n, 0n, 0n]);
    for (let x = 0; x < 5; x++) for (let y = 0; y < 5; y++) b[y][(2 * x + 3 * y) % 5] = rot(a[x][y], ROT[x][y]);
    a = b.map((col, x) => col.map((v, y) => v ^ (~b[(x + 1) % 5][y] & M & b[(x + 2) % 5][y])));
    a[0][0] ^= rc;
  }
  return a;
}

function keccak256(text) {
  const rate = 136;
  const m = [...new TextEncoder().encode(text), 1];
  while (m.length % rate) m.push(0);
  m[m.length - 1] |= 0x80;
  let a = [0, 1, 2, 3, 4].map(() => [0n, 0n, 0n, 0n, 0n]);
  for (let i = 0; i < m.length; i += rate) {
    for (let j = 0; j < rate / 8; j++) {
      let lane = 0n;
      for (let k = 7; k >= 0; k--) lane = (lane << 8n) | BigInt(m[i + 8 * j + k]);
      a[j % 5][Math.floor(j / 5)] ^= lane;
    }
    a = keccakF(a);
  }
  let hex = '';
  for (let j = 0; j < 4; j++) {
    const lane = a[j % 5][Math.floor(j / 5)];
    for (let k = 0; k < 8; k++) hex += ((lane >> BigInt(8 * k)) & 0xffn).toString(16).padStart(2, '0');
  }
  return hex;
}

const selector = (signature) => `0x${keccak256(signature).slice(0, 8)}`;

test('the keccak here is keccak256', () => {
  assert.equal(keccak256(''), 'c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470');
});

const cases = [
  ['wallet', 'TOP_UP', 'topUp(bytes32,uint256)'],
  ['wallet', 'BZZ_TOKEN', 'bzzToken()'],
  ['wallet', 'APPROVE', 'approve(address,uint256)'],
  ['wallet', 'ALLOWANCE', 'allowance(address,address)'],
  ['wallet', 'BALANCE_OF', 'balanceOf(address)'],
  ['wallet', 'TRANSFER', 'transfer(address,uint256)'],
  ['wallet', 'REMAINING', 'remainingBalance(bytes32)'],
  ['wallet', 'MIN_VALIDITY', 'minimumValidityBlocks()'],
  ['wallet', 'PAUSED', 'paused()'],
  ['funding', 'LAST_PRICE', 'lastPrice()'],
  ['funding', 'TOTAL_OUT', 'currentTotalOutPayment()'],
  ['funding', 'BATCHES', 'batches(bytes32)'],
  ['funding', 'BZZ_TOKEN', 'bzzToken()'],
  ['funding', 'BALANCE_OF', 'balanceOf(address)'],
];

const modules = { wallet, funding };

test('every selector is keccak256 of its signature', () => {
  for (const [m, name, signature] of cases) assert.equal(modules[m][name], selector(signature), `${m}.${name}`);
});

test("PostageStamp's errors, Solidity's Panic and Error, and the token lookup's calls", () => {
  assert.equal(Object.keys(wallet.POSTAGE_ERRORS).length, 6);
  for (const [sel, name] of Object.entries(wallet.POSTAGE_ERRORS)) assert.equal(sel, selector(`${name}()`), name);
  assert.equal(wallet.PANIC, selector('Panic(uint256)'));
  assert.equal(wallet.ERROR_STRING, selector('Error(string)'));
  assert.equal(calls.balanceOf('0x' + '11'.repeat(20)).slice(0, 10), selector('balanceOf(address)'));
  assert.equal(calls.decimals, selector('decimals()'));
  assert.equal(calls.symbol, selector('symbol()'));
});

test('every exported selector has a row', () => {
  // By export name, so that a selector pasted under another name needs a row of its own.
  const rows = new Set([...cases.map(([m, name]) => `${m}.${name}`), 'wallet.PANIC', 'wallet.ERROR_STRING']);
  for (const [m, mod] of Object.entries(modules)) {
    for (const [name, v] of Object.entries(mod)) {
      if (typeof v === 'string' && /^0x[0-9a-f]{8}$/i.test(v)) assert.ok(rows.has(`${m}.${name}`), `${m}.${name} has no signature row`);
    }
  }
});
