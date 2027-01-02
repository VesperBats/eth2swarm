// The block and transaction pages' reads (explorer/src/chain.mjs) over fake readers with
// M7b's API (docs/wasm-readers.md), and the page formats. No wasm needed.

import { test } from 'node:test';
import assert from 'node:assert/strict';

const EMPTY_CODE_HASH = '0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470';
import { Chain, NoDataset, BLOCK_CACHE, detectRoles, keepTips, needsReceipts } from '../src/chain.mjs';
import { eip55, units, eth, gwei, short, count, age, when, size, progressText, duration, roleNames, verdict, indexNote, indexReach, headReach, headFailed, INDEX_LATE, noAppearance, anchorBroken, anchorRefused } from '../src/format.mjs';

// keccak256 is not in node:crypto everywhere; EIP-55's own vectors need it, so a
// minimal keccak-f[1600] for the test.
function keccak256(data) {
  const RC = [1n, 0x8082n, 0x800000000000808an, 0x8000000080008000n, 0x808bn, 0x80000001n, 0x8000000080008081n, 0x8000000000008009n, 0x8an, 0x88n, 0x80008009n, 0x8000000an, 0x8000808bn, 0x800000000000008bn, 0x8000000000008089n, 0x8000000000008003n, 0x8000000000008002n, 0x8000000000000080n, 0x800an, 0x800000008000000an, 0x8000000080008081n, 0x8000000000008080n, 0x80000001n, 0x8000000080008008n];
  const R = [0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14];
  const M = (1n << 64n) - 1n;
  const rot = (x, n) => (n === 0 ? x : ((x << BigInt(n)) | (x >> BigInt(64 - n))) & M);
  const s = new Array(25).fill(0n);
  const rate = 136;
  const p = new Uint8Array(Math.ceil((data.length + 1) / rate) * rate);
  p.set(data);
  p[data.length] ^= 1;
  p[p.length - 1] ^= 0x80;
  for (let o = 0; o < p.length; o += rate) {
    for (let i = 0; i < rate / 8; i++) {
      let w = 0n;
      for (let b = 7; b >= 0; b--) w = (w << 8n) | BigInt(p[o + i * 8 + b]);
      s[i] ^= w;
    }
    for (let r = 0; r < 24; r++) {
      const C = [0, 1, 2, 3, 4].map((x) => s[x] ^ s[x + 5] ^ s[x + 10] ^ s[x + 15] ^ s[x + 20]);
      for (let x = 0; x < 5; x++) { const d = C[(x + 4) % 5] ^ rot(C[(x + 1) % 5], 1); for (let y = 0; y < 25; y += 5) s[x + y] ^= d; }
      const B = new Array(25);
      for (let x = 0; x < 5; x++) for (let y = 0; y < 5; y++) B[y + 5 * ((2 * x + 3 * y) % 5)] = rot(s[x + 5 * y], R[x + 5 * y]);
      for (let x = 0; x < 5; x++) for (let y = 0; y < 5; y++) s[x + 5 * y] = B[x + 5 * y] ^ (~B[(x + 1) % 5 + 5 * y] & B[(x + 2) % 5 + 5 * y] & M);
      s[0] ^= RC[r];
    }
  }
  const out = new Uint8Array(32);
  for (let i = 0; i < 4; i++) for (let b = 0; b < 8; b++) out[i * 8 + b] = Number((s[i] >> BigInt(8 * b)) & 0xffn);
  return out;
}

test('formats', () => {
  assert.equal(Buffer.from(keccak256(new Uint8Array())).toString('hex'), 'c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470');
  // EIP-55's own examples.
  for (const a of ['0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed', '0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359', '0xdbF03B407c01E7cD3CBea99509d93f8DDDC8C6FB']) {
    assert.equal(eip55(keccak256, a.toLowerCase()), a);
  }
  assert.throws(() => eip55(keccak256, '0x12'), TypeError);
  assert.equal(units(1500000000000000000n, 18), '1.5');
  assert.equal(units(1234567n * 10n ** 18n, 18), '1,234,567');
  assert.equal(units(0n, 18), '0');
  assert.equal(eth(1n), '0.000000000000000001 ETH');
  assert.equal(gwei(30_100_000_000n), '30.1 gwei');
  assert.equal(count(24_123_456), '24,123,456');
  assert.equal(short('0x' + 'ab'.repeat(32)), '0xababab…ababab');
  assert.equal(age(100, 160), '60 s ago');
  assert.equal(age(0, 7200), '2 h ago');
  // A block's time: an age within a day, its date beyond, either way.
  const day = 1_797_966_600; // 2026-12-22 19:10 UTC
  const berlin = { locale: 'en-GB', timeZone: 'Europe/Berlin' };
  assert.equal(when(day - 300, day, berlin), '5 min ago');
  assert.equal(when(day - 86399, day, berlin), '24 h ago');
  assert.equal(when(day - 86400, day, berlin), '21 Dec 2026, 20:10');
  assert.equal(when(day + 5, day, berlin), '0 s ago', 'a clock a little behind');
  assert.equal(when(day + 90, day, berlin), '0 s ago');
  assert.equal(when(day + 91, day, berlin), '22 Dec 2026, 20:11');
  assert.equal(when(day + 3600, day, berlin), '22 Dec 2026, 21:10', 'a clock an hour behind: no "0 s ago"');
  assert.deepEqual([300, 512 * 1024, 1023.6 * 1024, 5 << 20, 1.25 * (1 << 20)].map(size), ['300 B', '512 KiB', '1 MiB', '5 MiB', '1.3 MiB']);
});

const hash = (n) => '0x' + n.toString(16).padStart(64, '0');
const addr = (n) => '0x' + n.toString(16).padStart(40, '0');
const named = (name, message) => Object.assign(new Error(message), { name });

function header(n) {
  return { number: n, hash: hash(n), parentHash: hash(n - 1), timestamp: 1000 + n, beneficiary: addr(0xfee), gasUsed: 1, gasLimit: 2, baseFeePerGas: 7n, blobGasUsed: null, stateRoot: hash(0), transactionsRoot: hash(0), receiptsRoot: hash(0), withdrawalsRoot: null, extraData: '0x', by: 'walk', rlp: new Uint8Array(500) };
}
const txHash = (n, i) => hash(0x100000 + n * 100 + i);
function body(n) {
  return {
    transactions: [0, 1].map((i) => ({ hash: txHash(n, i), index: i, type: 2, from: addr(1), to: i ? null : addr(2), nonce: 5n, value: 10n ** 18n, gasLimit: 21000, gasPrice: null, maxFeePerGas: 9n, maxPriorityFeePerGas: 1n, input: '0x', authorizations: null, raw: new Uint8Array(100) })),
    withdrawals: [{ index: 1, validatorIndex: 2, address: addr(3), amount: 5n }],
    ommers: 0,
  };
}
const receipts = (n) => [0, 1].map((i) => ({ index: i, status: i === 0, gasUsed: 21000, effectiveGasPrice: 8n, contractAddress: i ? addr(9) : null, logs: [] }));

function readers({ stale = 0, log = [], gate = null, ended = false, missing = null, published = null, end = null, plain = 0, pubGate = null } = {}) {
  let staleLeft = stale;
  let plainLeft = plain;
  let made = 0;
  class Blocks1 {
    constructor(e2s, src, opts) { this.opts = opts; this.src = src; }
    async trust(synced, { summaries }) {
      log.push(['trust', summaries]);
      if (end) throw Object.assign(named('Missing', 'blocks1 ended in period 3'), { end });
      if (plainLeft > 0) { plainLeft--; throw named('Missing', 'the node did not return period:3'); }
      if (published && this.src.n !== 2) throw Object.assign(named('Missing', 'blocks1 end is not there'), { noEnd: true });
      if (gate && this.src.n === 1) await gate.wait;
      const id = ++made;
      const trusted = { id, reader: this, number: 100, hash: hash(100), summaries: (r) => log.push(['handed', r]), drop: () => log.push(['drop', id]) };
      return { trusted, behind: false, ended };
    }
    async origin() { return { firstBlock: 50, firstBlockHash: hash(50) }; }
    async published(to, from) { log.push(['published', to, from]); if (pubGate?.on) await pubGate.wait; const n = published(); return n === null ? null : { number: Math.min(n, to), timestamp: 1000 + n }; }
    async recent(count, trusted) {
      return Array.from({ length: count }, (_, i) => header(trusted.number - i));
    }
    async header(n, trusted) {
      if (trusted.reader !== this) throw new TypeError('a Trusted made by another Blocks1');
      log.push(['header', n]);
      if (n > trusted.number || n < 50) throw named('OutOfWindow', `block ${n}`);
      if (staleLeft > 0) { staleLeft--; throw named('StaleSummaries', 'stale'); }
      if (n === missing) throw named('Missing', `the node did not return block ${n}'s record`);
      return header(n);
    }
    async body(h) { return body(h.number); }
    async receipts(h) { return { receipts: receipts(h.number), file: new Uint8Array(1) }; }
  }
  class Tx1 {
    async head(F) { log.push(['tx1 head', F]); return { firstBlock: 50, lastBlock: 90 }; }
    async find(hsh, head, blocks1, trusted) {
      for (let n = 50; n <= 90; n++) for (let i = 0; i < 2; i++) if (txHash(n, i) === hsh) return { header: header(n), body: body(n), tx: body(n).transactions[i], position: i };
      if (hsh === hash(0xdead)) return { unverified: [{ block: 101, position: 0 }], outside: [] };
      if (hsh === hash(0xfa11)) return { unverified: [], outside: [{ block: 40, position: 1 }] };
      return null;
    }
  }
  class Addr1 {
    async head(n) { log.push(['addr1 head', n]); return { firstBlock: 40, lastBlock: 127 }; }
    async entries(address, head, { before, limit }) {
      log.push(['entries', address, before, limit]);
      return { entries: [{ block: 120, slot: 1, roles: 1 }, { block: 95, slot: 2, roles: 0x21 }, { block: 80, slot: 0, roles: 0x40 }, { block: 45, slot: 1, roles: 2 }], firstBlock: 40, roles: 0xff, more: true };
    }
    verify(address, entry, { header, body, receipts }) {
      log.push(['verify', entry.block, header.number, body.transactions.length, Array.isArray(receipts?.receipts)]);
      // As the module: `EMITTER`, `TOPIC` and `WORD` stay undecided without the receipts.
      return { roles: entry.roles, verifiedRoles: receipts ? entry.roles & ~0x20 : entry.roles & ~0x20 & ~0x1c, undecided: receipts ? 0 : entry.roles & 0x1c, txHash: entry.slot ? txHash(entry.block, entry.slot - 1) : undefined, trace: Boolean(entry.roles & 0x20) };
    }
  }
  return {
    Blocks1,
    Tx1,
    Addr1,
    checkSummaries: async () => ({ blockSummaryRoots: ['roots'] }),
  };
}

const e2s = { keccak256: keccak256, chain: () => ({ genesisTime: 0, secondsPerSlot: 12, slotsPerEpoch: 32, slotsPerPeriod: 8192 }) };
const config = { chain: 1, owners: { blocks1: addr(0xb1), tx1: addr(0x71), addr1: addr(0xad), lc1: addr(0x1c) } };
function trust(F = 100) {
  let epoch = 7;
  return {
    synced: { state: { blockNumber: F } },
    async refresh() { return { epoch, state: { blockNumber: F, finalizedSlot: F + 7 }, behind: false }; },
    next() { epoch++; },
  };
}

test('home, block and cache', async () => {
  const log = [];
  const t = trust();
  const c = new Chain({ e2s, src: {}, config, trust: t, readers: readers({ log }) });
  const r = await c.recent(3);
  assert.deepEqual(r.headers.map((x) => x.number), [100, 99, 98]);
  assert.equal(r.headers[0].beneficiary, eip55(keccak256, addr(0xfee)));
  assert.equal(r.headers[0].rlp, undefined, 'raw bytes stay in the worker');

  const b = await c.block(80);
  assert.equal(b.transactions.length, 2);
  assert.equal(b.transactions[1].to, null);
  assert.equal(b.transactions[1].contractAddress, eip55(keccak256, addr(9)));
  assert.equal(b.transactions[0].status, true);
  await c.block(80);
  assert.equal(log.filter((x) => x[0] === 'header' && x[1] === 80).length, 1, 'cached');
  assert.equal(log.filter((x) => x[0] === 'trust').length, 1, 'trusted once per epoch');
  t.next();
  await c.recent(1);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 2, 'again in a new epoch');

  for (let n = 51; n < 51 + BLOCK_CACHE + 1; n++) await c.block(n);
  assert.ok(c.blocks.size <= BLOCK_CACHE);
  await assert.rejects(c.block(101), (e) => e.name === 'OutOfWindow');
});

test('stale summaries are checked again and handed over once', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ stale: 1, log }) });
  const b = await c.block(60);
  assert.equal(b.header.number, 60);
  assert.deepEqual(log.find((x) => x[0] === 'handed'), ['handed', ['roots']]);
});

test('transactions: hint, wrong hint, tx1, unverified, missing', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log }) });
  const a = await c.tx(txHash(70, 1), { block: 70, index: 1 });
  assert.equal(a.hintWrong, false);
  assert.equal(a.tx.index, 1);
  assert.equal(a.tx.contractAddress, eip55(keccak256, addr(9)));
  assert.equal(log.some((x) => x[0] === 'tx1 head'), false, 'no tx1 read with a right hint');

  const b = await c.tx(txHash(70, 1), { block: 71, index: 1 });
  assert.equal(b.hintWrong, true);
  assert.equal(b.header.number, 70);

  const d = await c.tx(txHash(70, 0), { block: 20, index: 0 });
  assert.equal(d.hintWrong, true, 'a hint below the window is a wrong hint');
  assert.equal(d.tx.hash, txHash(70, 0));
  const d2 = await c.tx(txHash(70, 0), { block: 200, index: 0 });
  assert.equal(d2.tx.hash, txHash(70, 0));
  assert.equal(d2.hintWrong, true, 'found in another block than the hint named');
  await assert.rejects(c.tx(hash(0xbeef), { block: 200, index: 0 }), (e) => e.name === 'NotYet', 'above the trusted block and not in tx1: retry');
  const e = await c.tx(hash(0xbeef), { block: 20, index: 0 });
  assert.deepEqual([e.missing, e.hintWrong], [true, true]);
  assert.equal(d.tx.hash, txHash(70, 0));

  const u = await c.tx(hash(0xdead), null);
  assert.deepEqual([u.unverified, u.outside], [[{ block: 101, position: 0 }], []]);
  const o = await c.tx(hash(0xfa11), null);
  assert.deepEqual([o.unverified, o.outside], [[], [{ block: 40, position: 1 }]], 'a candidate below the window is passed on');
  const m = await c.tx(hash(0xbeef), null);
  assert.equal(m.missing, true);
  assert.deepEqual(m.window, { firstBlock: 50, lastBlock: 90, lastTimestamp: null });
  assert.equal(log.filter((x) => x[0] === 'tx1 head').length, 1, 'one tx1 head per epoch');
});

test('a dataset without an owner', async () => {
  const c = new Chain({ e2s, src: {}, config: { chain: 1, owners: { blocks1: null, tx1: null, lc1: addr(1) } }, trust: trust(), readers: readers() });
  await assert.rejects(c.recent(), NoDataset);
  const c2 = new Chain({ e2s, src: {}, config: { chain: 1, owners: { ...config.owners, tx1: null } }, trust: trust(), readers: readers() });
  await assert.rejects(c2.tx(hash(1), null), NoDataset);
});

test('a replaced head is dropped once no read uses it; a node change or a new light client drops it', async () => {
  const log = [];
  const t = trust();
  const c = new Chain({ e2s, src: { n: 1 }, config, trust: t, readers: readers({ log }) });
  await c.block(60);
  t.next();
  await c.block(61); // a new epoch: a new head, the first one dropped (no read holds it)
  assert.deepEqual(log.filter((x) => x[0] === 'drop'), [['drop', 1]]);
  c.setSource({ n: 2 });
  assert.deepEqual(log.filter((x) => x[0] === 'drop').at(-1), ['drop', 2]);
  await c.block(62);
  c.dispose();
  assert.deepEqual(log.filter((x) => x[0] === 'drop').at(-1), ['drop', 3]);
});

test('a head found by the reader of a node since left is not used', async () => {
  const log = [];
  let open;
  const gate = { wait: new Promise((r) => (open = r)) };
  const c = new Chain({ e2s, src: { n: 1 }, config, trust: trust(), readers: readers({ log, gate }) });
  const p = c.block(70);
  await new Promise((r) => setTimeout(r, 5));
  c.setSource({ n: 2 }); // the first trust() is still waiting
  open();
  const b = await p;
  assert.equal(b.header.number, 70, 'read through the new node, not refused as another reader\'s');
  assert.deepEqual(log.filter((x) => x[0] === 'drop'), [['drop', 1]], 'the old reader\'s head dropped');
  assert.equal(b.newest, 100);
});

test('a node since left failing its head search is not the read\'s failure', async () => {
  let fail;
  const gate = { wait: new Promise((_, r) => (fail = r)) };
  const c = new Chain({ e2s, src: { n: 1 }, config, trust: trust(), readers: readers({ gate }) });
  const p = c.block(70);
  await new Promise((r) => setTimeout(r, 5));
  c.setSource({ n: 2 });
  fail(new Error('node 1 is down'));
  assert.equal((await p).header.number, 70);
});

test('a hinted block the node did not return is a failure to retry, not a wrong hint', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log, missing: 70 }) });
  await assert.rejects(c.tx(txHash(70, 1), { block: 70, index: 1 }), (e) => e.name === 'Missing');
  assert.equal(log.some((x) => x[0] === 'tx1 head'), false, 'not looked up by hash');
  const noTx1 = { chain: 1, owners: { ...config.owners, tx1: null } };
  const c2 = new Chain({ e2s, src: {}, config: noTx1, trust: trust(), readers: readers({ missing: 70 }) });
  await assert.rejects(c2.tx(txHash(70, 1), { block: 70, index: 1 }), (e) => e.name === 'Missing');
});

test('without tx1 a wrong hint says why', async () => {
  const noTx1 = { chain: 1, owners: { ...config.owners, tx1: null } };
  const c = new Chain({ e2s, src: {}, config: noTx1, trust: trust(), readers: readers() });
  await assert.rejects(c.tx(txHash(70, 1), { block: 200, index: 1 }), (e) => e.name === 'NotYet', 'above the trusted block: not verified yet');
  await assert.rejects(c.tx(txHash(70, 1), { block: 20, index: 1 }), (e) => e instanceof NoDataset && /do not hold/.test(e.message), 'below the window');
  await assert.rejects(c.tx(txHash(70, 1), { block: 71, index: 1 }), (e) => e instanceof NoDataset && /do not hold this transaction/.test(e.message));
  await assert.rejects(c.tx(txHash(70, 1), { block: 70, index: 5 }), (e) => e instanceof NoDataset && /do not hold/.test(e.message), 'no such position');
});

test('an ended window: tx1 is aimed at its last block, and its head is kept across epochs', async () => {
  const log = [];
  const t = trust(120); // the light client is past the window's last block, 100
  const c = new Chain({ e2s, src: {}, config, trust: t, readers: readers({ log, ended: true }) });
  await c.tx(hash(0xbeef), null);
  const noTx1 = { chain: 1, owners: { ...config.owners, tx1: null } };
  const c2 = new Chain({ e2s, src: {}, config: noTx1, trust: trust(120), readers: readers({ ended: true }) });
  await c2.recent(1);
  await assert.rejects(c2.tx(txHash(70, 1), { block: 150, index: 0 }), (e) => e instanceof NoDataset && /do not hold/.test(e.message), 'past an ended window: a wrong hint, not NotYet');
  assert.deepEqual(log.find((x) => x[0] === 'tx1 head'), ['tx1 head', 100]);
  t.next();
  await c.recent(1);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 1, 'not searched again');
});

test('a block page bounds its links by the window', async () => {
  const c = new Chain({ e2s, src: { n: 1 }, config, trust: trust(), readers: readers() });
  const b = await c.block(50);
  assert.deepEqual([b.firstBlock, b.newest], [50, 100]);
  c.setSource({ n: 2 });
  assert.equal((await c.block(50)).newest, null, 'a cached block after a node change does not call itself the newest');
});

test('while blocks1 does not reach the light client: how far it has got, and when it gets there', async () => {
  const log = [];
  let n = 60;
  let now = 10_000;
  const t = trust();
  const c = new Chain({ e2s, src: {}, config, trust: t, readers: readers({ log, published: () => n }), now: () => now });
  const first = await c.recent(3).catch((e) => e);
  assert.equal(first.name, 'Missing');
  assert.deepEqual({ ...first.progress }, { published: 60, timestamp: 1060, target: 100, firstBlock: 50, perMinute: null, etaSeconds: null, stalledSince: null });
  assert.match(first.message, /holds no block the light client can verify yet/, 'a lag, not "end is not there"');
  now += 60;
  n = 70;
  const second = await c.recent(3).catch((e) => e);
  assert.equal(second.progress.perMinute, 10);
  assert.equal(second.progress.etaSeconds, 180);
  assert.deepEqual(log.filter((x) => x[0] === 'published').at(-1), ['published', 100, 60], 'searched from the last answer');
  now += 120;
  const third = await c.recent(3).catch((e) => e);
  assert.equal(third.progress.stalledSince, 10_060, 'no new block since the last check');
  assert.equal(third.progress.etaSeconds, null, 'no estimate while it stands still');
  now += 60;
  n = 90;
  const fourth = await c.recent(3).catch((e) => e);
  assert.equal(fourth.progress.stalledSince, null);
  assert.equal(fourth.progress.perMinute, 7.5, 'the rate over the whole watch: 30 blocks in 4 min');
  const reads = log.filter((x) => x[0] === 'trust').length;
  assert.equal(reads, 1, 'the head is searched once per epoch; later reads only check the progress');
  t.next();
  await c.recent(3).catch((e) => e);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 2, 'and again in the next epoch');
});

test('a watch that starts before anything is published still gets a rate', async () => {
  let n = null;
  let now = 10_000;
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ published: () => n }), now: () => now });
  assert.equal((await c.recent(3).catch((e) => e)).progress.published, null);
  now += 60; n = 60;
  await c.recent(3).catch((e) => e);
  now += 60; n = 72;
  assert.equal((await c.recent(3).catch((e) => e)).progress.perMinute, 12);
});

test('the progress text', () => {
  const now = 100_000;
  const base = { published: 26_547_135, timestamp: now - 3600, target: 26_562_237, firstBlock: 26_526_205, perMinute: null, etaSeconds: null, stalledSince: null };
  const a = progressText(base, now);
  assert.match(a[0], /^blocks1 has published up to block 26,547,135, a block from 60 min ago; the light client is at 26,562,237, 15,102 blocks further \(58 % of the way/);
  assert.match(progressText(base, now, now - 1200)[0], /the light client is at 26,562,237 \(20 min ago\), 15,102 blocks further/);
  assert.match(progressText({ ...base, published: base.target }, now, now - 1200)[0], /block, 26,562,237 \(20 min ago\); a record/);
  assert.match(a[1], /next check/);
  assert.match(a.at(-1), /not yet verified/);
  assert.match(progressText({ ...base, perMinute: 252, etaSeconds: 3600 }, now)[1], /^At the 252 blocks a minute .* in about 60 min\.$/);
  assert.match(progressText({ ...base, stalledSince: now - 600 }, now)[1], /^No new block since 10 min ago/);
  assert.match(progressText({ ...base, published: null, firstBlock: null }, now)[0], /upload has not started/);
  assert.deepEqual(progressText(null), []);
  assert.equal(duration(30), 'about a minute');
  assert.equal(duration(7200), 'about 2 h');
  assert.match(progressText({ ...base, perMinute: 0.3, etaSeconds: 86400 * 5 }, now)[1], /less than one block a minute .* about 5 days/);
  const end = progressText({ end: { lastBlock: 26_562_204, lastPeriod: 1928 }, readyAt: now + 1800 }, now);
  assert.match(end[0], /^blocks1's window ended at block 26,562,204, in period 1,928\. .* in about 30 min\.$/);
  assert.match(progressText({ end: { lastBlock: 1, lastPeriod: 1 }, readyAt: now - 60 }, now)[0], /now due, as soon as lc1/);
  assert.match(progressText({ ...base, perMinute: 1.2, etaSeconds: 600 }, now)[1], /^At the one block a minute/);
  assert.match(progressText({ ...base, published: base.target }, now)[0], /has reached the light client's block/);
});

test('an ended window whose end record is there: when the light client can verify it', async () => {
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ end: { lastBlock: 90, lastPeriod: 3 } }), now: () => 0 });
  const e = await c.recent(3).catch((x) => x);
  assert.deepEqual(e.progress, { end: { lastBlock: 90, lastPeriod: 3 }, readyAt: 4 * 8192 * 12 + 2 * 32 * 12 });
});

test('progress: close checks share one; a miss at the light client\'s block is searched again', async () => {
  const log = [];
  let n = 60;
  let now = 10_000;
  const t = trust();
  const c = new Chain({ e2s, src: {}, config, trust: t, readers: readers({ log, published: () => n }), now: () => now });
  await c.recent(3).catch((e) => e);
  now += 5;
  n = 61;
  const near = await c.recent(3).catch((e) => e);
  assert.equal(near.progress.published, 60, 'a check 5 s later shares the first');
  assert.equal(log.filter((x) => x[0] === 'published').length, 1);
  now += 60;
  n = 100; // caught up with the light client's block
  await c.recent(3).catch((e) => e);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 2, 'searched again once the check shows it there');
  // Still a miss with blocks1 at the target: searched again on every read.
  now += 30;
  const at = await c.recent(3).catch((e) => e);
  assert.equal(at.progress.published, 100);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 3);
  now += 31;
  await c.recent(3).catch((e) => e);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 4);
});

test('a miss of a dataset that is there is kept a minute, not the epoch', async () => {
  const log = [];
  let now = 10_000;
  // blocks1 below the light client's block, but the miss is a record's (no `noEnd`).
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log, plain: 1, published: () => 60 }), now: () => now });
  const e = await c.recent(3).catch((x) => x);
  assert.equal(e.name, 'Missing');
  assert.equal(e.progress, undefined, 'a failed read, not shown as an upload that lags');
  now += 30;
  assert.ok(!(await c.recent(3).catch((x) => x)).progress);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 1, 'within the minute: the progress only');
  now += 31;
  const again = await c.recent(3).catch((x) => x);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 2, 'searched again after the minute');
  assert.ok(again.progress && again.progress.published === 60, 'this time the end record is missing: a lag, with its progress');
});

test('a lag whose progress check fails is held, and searched again once a check shows it there', async () => {
  const log = [];
  let now = 10_000;
  let n = null;
  const published = () => { if (n === null) throw named('Missing', 'the origin did not come back'); return n; };
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log, published }), now: () => now });
  assert.equal((await c.recent(3).catch((x) => x)).progress, null);
  now += 61;
  assert.equal((await c.recent(3).catch((x) => x)).progress, null, 'a failed check: no progress for another target');
  assert.equal(log.filter((x) => x[0] === 'trust').length, 1, 'held past the minute');
  n = 100;
  now += 61;
  await c.recent(3).catch((x) => x);
  assert.equal(log.filter((x) => x[0] === 'trust').length, 2);
});

test('a failed progress check falls back to the last good one for the same target', async () => {
  let now = 10_000;
  let n = 60;
  const published = () => { if (n === null) throw named('Missing', 'gone'); return n; };
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ published }), now: () => now });
  await c.recent(3).catch((x) => x);
  now += 30;
  n = 70;
  assert.equal((await c.recent(3).catch((x) => x)).progress.published, 70);
  now += 30;
  n = null;
  assert.equal((await c.recent(3).catch((x) => x)).progress.published, 70, 'the last good check, not the first');
});

test('a node change during a held failure\'s progress check reads the new node', async () => {
  const log = [];
  let now = 10_000;
  let open;
  const pubGate = { on: false, wait: new Promise((r) => (open = r)) };
  const c = new Chain({ e2s, src: { n: 1 }, config, trust: trust(), readers: readers({ log, published: () => 60, pubGate }), now: () => now });
  await c.recent(3).catch((x) => x);
  now += 30;
  pubGate.on = true;
  const p = c.recent(3);
  await new Promise((r) => setTimeout(r, 5));
  c.setSource({ n: 2 });
  open();
  const r = await p;
  assert.equal(r.headers[0].number, 100, 'read through the new node, which holds the block');
});

test('reads during a progress check share it', async () => {
  const log = [];
  let now = 10_000;
  let open;
  const pubGate = { on: false, wait: new Promise((r) => (open = r)) };
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log, published: () => 60, pubGate }), now: () => now });
  await c.recent(3).catch((x) => x);
  now += 30;
  pubGate.on = true;
  const a = c.recent(3).catch((x) => x);
  const b = c.recent(3).catch((x) => x);
  await new Promise((r) => setTimeout(r, 5));
  open();
  await Promise.all([a, b]);
  assert.equal(log.filter((x) => x[0] === 'published').length, 2, 'the first check and one shared');
});

test('the address page: claims at once, each checked against its verified block', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log }) });
  const a = await c.addressEntries(addr(7), { before: { block: 130, slot: 0 }, limit: 4 });
  assert.deepEqual(a.entries.map((e) => [e.block, e.state]), [[120, 'above'], [95, 'claim'], [80, 'claim'], [45, 'outside']]);
  assert.deepEqual([a.more, a.indexFirst, a.blocksFirst, a.trustedNumber], [true, 40, 50, 100]);
  assert.deepEqual(log.find((x) => x[0] === 'addr1 head'), ['addr1 head', 100]);
  assert.deepEqual(log.find((x) => x[0] === 'entries'), ['entries', addr(7), { block: 130, slot: 0 }, 4]);
  const v = await c.verifyEntry(addr(7), a.entries[1]);
  assert.deepEqual(v, { block: 95, timestamp: 1095, slot: 2, roles: 0x21, verifiedRoles: 1, undecided: 0, txHash: txHash(95, 1), trace: true, noTx: false });
  assert.deepEqual(log.find((x) => x[0] === 'verify'), ['verify', 95, 95, 2, false], 'a sender\'s row: the verified block, no receipts');
  assert.equal((await c.verifyEntry(addr(7), a.entries[2])).txHash, null);
  await c.addressEntries(addr(8));
  assert.equal(log.filter((x) => x[0] === 'addr1 head').length, 1, 'one addr1 head per epoch');
  const none = new Chain({ e2s, src: {}, config: { chain: 1, owners: { ...config.owners, addr1: null } }, trust: trust(), readers: readers() });
  await assert.rejects(none.addressEntries(addr(7)), NoDataset);
});

test('role names and verdicts', () => {
  assert.equal(roleNames(0x83), 'from, to, authorization');
  assert.deepEqual(verdict({ roles: 0x01, verifiedRoles: 0x01, undecided: 0 }), { ok: true, text: 'verified' });
  assert.deepEqual(verdict({ roles: 0x21, verifiedRoles: 0x01, undecided: 0 }), { ok: true, text: "verified; trace: the importer's claim" });
  assert.equal(verdict({ roles: 0x03, verifiedRoles: 0x01, undecided: 0 }).ok, false);
  assert.match(verdict({ roles: 0x03, verifiedRoles: 0x01, undecided: 0 }).text, /does not show it as to/);
  assert.deepEqual(verdict({ roles: 0x05, verifiedRoles: 0x01, undecided: 0x04 }), { ok: true, text: 'verified as from; log emitter not checked' });
  // Nothing the block showed: not called verified.
  assert.deepEqual(verdict({ roles: 0x20, verifiedRoles: 0, undecided: 0 }), { ok: true, text: "trace: the importer's claim" });
  assert.deepEqual(verdict({ roles: 0x08, verifiedRoles: 0, undecided: 0x08 }), { ok: true, text: 'log topic not checked' });
  assert.equal(verdict({ roles: 0x08, verifiedRoles: 0, undecided: 0, noTx: true }).ok, false);
});

test('roles shown by a verified block, until addr1 verifies them itself', () => {
  const b = { header: header(80), body: body(80), receipts: receipts(80) };
  b.receipts[0].logs = [{ address: addr(4), topics: [], data: '0x' }];
  const d = (a, slot, roles) => detectRoles(a, { block: 80, slot, roles }, b);
  assert.deepEqual(d(addr(1), 1, 0x01), { roles: 1, verifiedRoles: 1, undecided: 0, txHash: txHash(80, 0), trace: false });
  assert.equal(d(addr(2), 1, 0x02).verifiedRoles, 2);
  assert.equal(d(addr(9), 2, 0x22).verifiedRoles, 2, 'a creation: the created contract is its to');
  assert.equal(d(addr(4), 1, 0x04).verifiedRoles, 4, 'a log emitter');
  assert.deepEqual([d(addr(4), 1, 0x0c).verifiedRoles, d(addr(4), 1, 0x0c).undecided], [4, 8], 'a topic is left undecided');
  assert.equal(d(addr(0xfee), 0, 0x40).verifiedRoles, 0x40, 'the fee recipient');
  assert.equal(d(addr(3), 0, 0x40).verifiedRoles, 0x40, 'a withdrawal');
  assert.equal(d(addr(5), 1, 0x01).verifiedRoles, 0, 'a wrong claim');
  assert.equal(d(addr(5), 3, 0x01).txHash, null, 'no such transaction');
  assert.equal(d(addr(5), 3, 0x08).noTx, true, 'a slot past the block\'s transactions is a wrong claim, whatever the roles');
});

// An ended dataset (blocks 50 to 90) and the live one that continues it (91 on), under
// two owners (docs/explorer-live.md, *Datasets as segments*).
function segmentReaders(log) {
  const OLD = addr(0xb0);
  const ranges = { [OLD]: [50, 90], [addr(0xb1)]: [91, 100] };
  class Blocks1 {
    constructor(e2s, src, { owner }) { this.owner = owner; this.range = ranges[owner]; }
    async trust() {
      log.push(['trust', this.owner]);
      if (this.owner === OLD) throw new Error('the ended segment is not searched for a head');
      return { trusted: { reader: this, number: 100, hash: hash(100), summaries() {}, drop: () => log.push(['drop', this.owner]) }, behind: false, ended: false };
    }
    async _ended(summaries) {
      log.push(['ended', this.owner, summaries]);
      return { reader: this, number: 90, hash: hash(90), summaries() {}, drop: () => log.push(['drop', this.owner]) };
    }
    async origin() { return { firstBlock: this.range[0] }; }
    async header(n, trusted) {
      if (trusted.reader !== this) throw new TypeError('a Trusted made by another Blocks1');
      if (n < this.range[0] || n > trusted.number) throw named('OutOfWindow', `block ${n}`);
      log.push(['header', this.owner, n]);
      return header(n);
    }
    async body(h) { return body(h.number); }
    async receipts(h) { return { receipts: receipts(h.number), file: new Uint8Array(1) }; }
    async recent(count, trusted) { return Array.from({ length: count }, (_, i) => header(trusted.number - i)); }
  }
  class Tx1 {
    constructor(e2s, src, { owner }) { this.owner = owner; }
    async head(n) { log.push(['tx1 head', this.owner, n]); return this.owner === addr(0x70) ? { firstBlock: 40, lastBlock: 89 } : { firstBlock: 89, lastBlock: 100 }; }
    async find(hsh, head, blocks1) {
      // Every candidate below the live blocks1's first block is `outside` for it.
      const first = (await blocks1.origin()).firstBlock;
      for (let n = head.firstBlock; n <= head.lastBlock; n++) {
        for (let i = 0; i < 2; i++) {
          if (txHash(n, i) !== hsh) continue;
          if (n < first) return { unverified: [], outside: [{ block: n, position: i }] };
          return { header: header(n), body: body(n), tx: body(n).transactions[i], position: i };
        }
      }
      return null;
    }
  }
  class Addr1 {
    constructor(e2s, src, { owner }) { this.owner = owner; }
    async head(n) { log.push(['addr1 head', this.owner, n]); return { owner: this.owner }; }
    async entries(address, head, { before, limit }) {
      log.push(['entries', this.owner, before?.block ?? null, limit]);
      const all = this.owner === addr(0xa0) ? [{ block: 80, slot: 1, roles: 1 }, { block: 60, slot: 0, roles: 0x40 }, { block: 45, slot: 1, roles: 1 }] : [{ block: 99, slot: 1, roles: 1 }, { block: 95, slot: 2, roles: 2 }];
      const left = all.filter((e) => !before || e.block < before.block);
      return { entries: left.slice(0, limit), more: left.length > limit, firstBlock: this.owner === addr(0xa0) ? 40 : 89 };
    }
  }
  return { Blocks1, Tx1, Addr1, checkSummaries: async () => ({ blockSummaryRoots: ['roots'] }) };
}

const segConfig = {
  chain: 1,
  owners: { blocks1: addr(0xb1), tx1: addr(0x71), addr1: addr(0xa1), lc1: addr(0x1c) },
  segments: {
    blocks1: [{ owner: addr(0xb0), first: 50, last: 90 }, { owner: addr(0xb1), first: 91, last: null }],
    tx1: [{ owner: addr(0x70), first: 40, last: 88 }, { owner: addr(0x71), first: 89, last: null }],
    addr1: [{ owner: addr(0xa0), first: 40, last: 88 }, { owner: addr(0xa1), first: 89, last: null }],
  },
};

test('segments: the newest blocks from the live dataset, an older block from the ended one', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: segmentReaders(log) });
  const home = await c.recent(3);
  assert.equal(home.headers[0].number, 100);
  assert.equal(home.ended, false);
  const old = await c.block(60);
  assert.equal(old.header.number, 60);
  assert.equal(old.firstBlock, 50, 'the explorer starts at the oldest segment');
  assert.equal(old.newest, 100);
  assert.deepEqual(log.filter((x) => x[0] === 'header').map((x) => x.slice(1)), [[addr(0xb0), 60]]);
  await c.block(70);
  assert.equal(log.filter((x) => x[0] === 'ended').length, 1, 'the ended head is found once');
  assert.equal((await c.block(95)).header.number, 95);
  assert.deepEqual(log.filter((x) => x[0] === 'header').at(-1), ['header', addr(0xb1), 95]);
  assert.equal((await c.block(40).catch((e) => e)).name, 'OutOfWindow', 'below the oldest segment');
  c.setSource({});
  await new Promise((r) => setTimeout(r, 0));
  assert.ok(log.some((x) => x[0] === 'drop' && x[1] === addr(0xb0)), 'the ended head dropped with its reader');
});

test('segments: a transaction in the live tx1, then one only the old tx1 and blocks1 hold', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: segmentReaders(log) });
  const live = await c.tx(txHash(95, 1));
  assert.equal(live.header.number, 95);
  assert.equal(log.filter((x) => x[0] === 'tx1 head').length, 1, 'the old tx1 not read for a hash the live one has');
  // In the live tx1 (from 89) but in the old blocks1 (to 90): verified through the old one.
  assert.equal((await c.tx(txHash(89, 0))).header.number, 89);
  const old = await c.tx(txHash(60, 1));
  assert.equal(old.tx.hash, txHash(60, 1));
  assert.equal(old.header.number, 60);
  assert.deepEqual(log.find((x) => x[0] === 'tx1 head' && x[1] === addr(0x70)), ['tx1 head', addr(0x70), 88], 'the old index read at its last block');
  const none = await c.tx(hash(0x5eed));
  assert.equal(none.missing, true);
  assert.deepEqual(none.window, { firstBlock: 40, lastBlock: 100, lastTimestamp: 107 * 12 }, 'the light client\'s block: its slot\'s time');
  assert.deepEqual((await c.tx(txHash(45, 0))).outside, [{ block: 45, position: 0 }], 'below blocks1\'s first block');
});

test('segments: an address\'s history runs from the live index into the old one', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: segmentReaders(log) });
  const a = await c.addressEntries(addr(7), { limit: 3 });
  assert.deepEqual(a.entries.map((e) => [e.block, e.state]), [[99, 'claim'], [95, 'claim'], [80, 'claim']]);
  assert.equal(a.more, true);
  assert.equal(a.indexFirst, 40);
  assert.equal(a.blocksFirst, 50);
  const b = await c.addressEntries(addr(7), { before: { block: 80, slot: 1 }, limit: 3 });
  assert.deepEqual(b.entries.map((e) => [e.block, e.state]), [[60, 'claim'], [45, 'outside']]);
  assert.equal(b.more, false);
  assert.ok(!log.some((x) => x[0] === 'entries' && x[1] === addr(0xa1) && x[2] === 80), 'the live index not read for a page below it');
  const v = await c.verifyEntry(addr(7), { block: 60, slot: 0, roles: 0x40 });
  assert.equal(v.block, 60);
});

test('segments: an index that reaches below its segment gives nothing of the next one\'s', async () => {
  // The live index holds 60 and 45 too, below its segment's first block.
  const r = segmentReaders([]);
  const all = [99, 95, 80, 60, 45].map((block) => ({ block, slot: 1, roles: 0x40 }));
  r.Addr1.prototype.head = async (n) => ({ firstBlock: 40, lastBlock: n });
  r.Addr1.prototype.entries = async function (a, head, { before, limit }) {
    const list = all.filter((e) => e.block <= head.lastBlock && (!before || e.block < before.block));
    return { entries: list.slice(0, limit), more: list.length > limit, firstBlock: 40 };
  };
  const config = { ...segConfig, segments: { ...segConfig.segments, addr1: segConfig.segments.addr1.map((g, i) => (i ? { ...g, first: 70 } : { ...g, last: 69 })) } };
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: r });
  for (const limit of [2, 3, 4, 10]) {
    const seen = [];
    for (let before = null, more = true; more && seen.length < 9; ) {
      const p = await c.addressEntries(addr(7), { before, limit });
      seen.push(...p.entries.map((e) => e.block));
      more = p.more;
      before = p.entries.at(-1);
    }
    assert.deepEqual(seen, [99, 95, 80, 60, 45], `pages of ${limit}`);
  }
});

test('segments: an older index that reaches above its segment starts at its cut', async () => {
  // The older index was written in one build: its first head reaches past any block asked for.
  const r = segmentReaders([]);
  const blocks = { [addr(0xa0)]: [92, 91, 80, 60, 45], [addr(0xa1)]: [99, 95, 92, 91] };
  r.Addr1.prototype.head = async function () { return { owner: this.owner, firstBlock: 40, lastBlock: 100 }; };
  r.Addr1.prototype.entries = async function (a, head, { before, limit }) {
    const list = blocks[this.owner].map((block) => ({ block, slot: 1, roles: 0x40 })).filter((e) => !before || e.block < before.block);
    return { entries: list.slice(0, limit), more: list.length > limit, firstBlock: 40 };
  };
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r });
  for (const limit of [1, 2, 3, 10]) {
    const seen = [];
    for (let before = null, more = true; more && seen.length < 12; ) {
      const p = await c.addressEntries(addr(7), { before, limit });
      seen.push(...p.entries.map((e) => e.block));
      more = p.more;
      before = p.entries.at(-1);
    }
    assert.deepEqual(seen, [99, 95, 92, 91, 80, 60, 45], `pages of ${limit}`);
  }
});

test('a transaction by its place, from the segment that holds its block', async () => {
  const log = [];
  const r = segmentReaders(log);
  r.Blocks1.prototype.transactionAt = async function (h, i) { return { transaction: body(h.number).transactions[i], receipt: receipts(h.number)[i] }; };
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r });
  for (const n of [95, 60]) {
    const got = await c.txAt({ number: n, index: 1 });
    assert.equal(got.tx.hash, txHash(n, 1));
    assert.equal(got.header.number, n);
  }
  assert.deepEqual(log.filter((x) => x[0] === 'header').map((x) => x[1]), [addr(0xb1), addr(0xb0)]);
  await c.block(95);
  let asked = null;
  r.Blocks1.prototype.transactionAt = async (h, i) => { asked = i; throw new TypeError('a position'); };
  await assert.rejects(c.txAt({ number: 95, index: 'length' }), TypeError);
  assert.equal(asked, 'length', 'a kept block is not indexed with it');
});

test('segments: an older one without an end record is read under the newest trusted block', async () => {
  const log = [];
  const r = segmentReaders(log);
  r.Blocks1.prototype._ended = async () => { throw Object.assign(named('Missing', 'no end'), { noEnd: true }); };
  r.Blocks1.prototype._under = async function (newer, top, summaries, first) {
    log.push(['under', this.owner, newer.owner, top.number, summaries, first]);
    return { reader: this, number: top.number, hash: top.hash, summaries() {}, drop() {} };
  };
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r });
  assert.equal((await c.block(60)).header.number, 60);
  assert.deepEqual(log.find((x) => x[0] === 'under'), ['under', addr(0xb0), addr(0xb1), 100, ['roots'], 50]);
});

test('segments: a head without an end record is taken again once the light client enters a new period', async () => {
  const log = [];
  const r = segmentReaders(log);
  let ended = false;
  let fail = null;
  const { _ended } = r.Blocks1.prototype;
  r.Blocks1.prototype._ended = async function (...a) {
    if (fail) throw fail;
    if (ended) return _ended.apply(this, a);
    throw Object.assign(named('Missing', 'no end'), { noEnd: true });
  };
  let made = 0;
  r.Blocks1.prototype._under = async function (newer, top) {
    const id = ++made;
    log.push(['under', id]);
    return { reader: this, number: top.number, hash: top.hash, summaries() {}, drop: () => log.push(['drop under', id]) };
  };
  let epoch = 7;
  let finalizedSlot = 107;
  let now = 1000;
  const lc = trust();
  lc.refresh = async () => ({ epoch, state: { blockNumber: 100, finalizedSlot }, behind: false });
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r, now: () => now });
  const count = (what) => log.filter((x) => x[0] === what).length;
  await c.block(60);
  epoch = 8;
  await c.block(61);
  assert.equal(count('under'), 1, 'the same period: kept');
  // A new period, and a node that does not answer: the head held still verifies.
  [epoch, finalizedSlot, fail] = [300, 8200, named('TimeoutError', 'no answer')];
  assert.equal((await c.block(62)).header.number, 62);
  assert.deepEqual([count('under'), count('drop under')], [1, 0]);
  fail = null;
  await c.block(63);
  assert.equal(count('under'), 1, 'not asked again at once');
  now += 61;
  await Promise.all([c.block(64), c.block(65)]);
  assert.deepEqual([count('under'), count('drop under')], [2, 1], 'one new head for both, the old one dropped');
  // The end record is there in the next period: its head is kept for good.
  [epoch, finalizedSlot, ended] = [600, 16400, true];
  await c.block(66);
  assert.deepEqual([count('ended'), count('drop under')], [1, 2]);
  [epoch, finalizedSlot] = [900, 24600];
  await c.block(67);
  assert.deepEqual([count('ended'), count('under')], [1, 2]);
});

test('segments: a node change during a read of an older segment drops its head once, after the read', async () => {
  for (const [when, open] of [['found', false], ['found', true], ['refreshed', true], ['renewed', true]]) {
    const r = segmentReaders([]);
    const heads = [];
    const trusted = (reader) => {
      const t = { reader, number: 100, hash: hash(100), drops: 0, summaries() {}, drop() { t.drops++; } };
      heads.push(t);
      return t;
    };
    let gate = null;
    r.Blocks1.prototype._ended = async function () {
      if (!open) { await gate; return trusted(this); }
      throw Object.assign(named('Missing', 'no end'), { noEnd: true });
    };
    r.Blocks1.prototype._under = async function () { await gate; return trusted(this); };
    const { header: read } = r.Blocks1.prototype;
    r.Blocks1.prototype.header = async function (n, t) {
      if (t.drops) throw named('VerifyError', 'no blocks1 Trusted');
      return read.call(this, n, t);
    };
    let [epoch, finalizedSlot, refreshGate] = [7, 107, null];
    const lc = trust();
    lc.refresh = async () => { await refreshGate; return { epoch, state: { blockNumber: 100, finalizedSlot }, behind: false }; };
    const c = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r });
    let go;
    const hold = new Promise((ok) => { go = ok; });
    if (when !== 'found') await c.block(60);
    if (when === 'refreshed') refreshGate = hold;
    else gate = hold;
    if (when !== 'found') [epoch, finalizedSlot] = [300, 8200];
    const reading = c.block(61);
    await new Promise((ok) => setTimeout(ok, 0));
    c.setSource({});
    go();
    assert.equal((await reading).header.number, 61, `${when}, ${open}`);
    await new Promise((ok) => setTimeout(ok, 0));
    assert.ok(heads.length > 0 && heads.every((t) => t.drops === 1), `${when}, ${open}: ${heads.map((t) => t.drops)}`);
  }
});

test('segments: a read that waits while another renews the head, then the node changes, keeps its own', async () => {
  for (const change of ['setSource', 'dispose']) {
    const r = segmentReaders([]);
    const heads = [];
    r.Blocks1.prototype._ended = async () => { throw Object.assign(named('Missing', 'no end'), { noEnd: true }); };
    r.Blocks1.prototype._under = async function () {
      const t = { reader: this, number: 100, hash: hash(100), drops: 0, summaries() {}, drop() { t.drops++; } };
      heads.push(t);
      return t;
    };
    const { header: read } = r.Blocks1.prototype;
    r.Blocks1.prototype.header = async function (n, t) {
      if (t.drops) throw named('VerifyError', 'no blocks1 Trusted');
      return read.call(this, n, t);
    };
    let [epoch, finalizedSlot, gate] = [7, 107, null];
    const lc = trust();
    lc.refresh = async () => { await gate; return { epoch, state: { blockNumber: 100, finalizedSlot }, behind: false }; };
    const c = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r });
    await c.block(60);
    [epoch, finalizedSlot] = [300, 8200];
    let go;
    gate = new Promise((ok) => { go = ok; });
    const waiting = c.block(61);
    await new Promise((ok) => setTimeout(ok, 0));
    gate = null;
    await c.block(62);
    assert.equal(heads.length, 2);
    c[change]({});
    await new Promise((ok) => setTimeout(ok, 0));
    go();
    assert.equal((await waiting).header.number, 61, change);
    assert.deepEqual(heads.map((t) => t.drops), [1, 1], change);
  }
});

test('segments: a head made under a block behind the light client is taken again each epoch', async () => {
  const r = segmentReaders([]);
  const { trust: find } = r.Blocks1.prototype;
  r.Blocks1.prototype.trust = async function () { return { ...(await find.call(this)), behind: true }; };
  r.Blocks1.prototype._ended = async () => { throw Object.assign(named('Missing', 'no end'), { noEnd: true }); };
  let made = 0;
  r.Blocks1.prototype._under = async function (newer, top) { made++; return { reader: this, number: top.number, hash: top.hash, summaries() {}, drop() {} }; };
  let epoch = 7;
  const lc = trust();
  lc.refresh = async () => ({ epoch, state: { blockNumber: 100, finalizedSlot: 107 }, behind: false });
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r });
  await c.block(60);
  await c.block(61);
  assert.equal(made, 1);
  epoch = 8;
  await c.block(62);
  assert.equal(made, 2);
});

test('segments: an older index this node does not have ends the history there, with no error', async () => {
  const r = segmentReaders([]);
  const { head } = r.Addr1.prototype;
  r.Addr1.prototype.head = async function (n) {
    if (this.owner === addr(0xa0)) throw named('Missing', 'no head');
    return head.call(this, n);
  };
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r });
  const a = await c.addressEntries(addr(7), { limit: 3 });
  assert.deepEqual(a.entries.map((e) => e.block), [99, 95]);
  assert.deepEqual([a.more, a.indexFirst], [false, 89], 'the range the page covers starts at the newer index');
  const b = await c.addressEntries(addr(7), { before: { block: 80, slot: 1 }, limit: 3 });
  assert.deepEqual([b.entries, b.more, b.indexFirst], [[], false, 89]);
  // And says so: this is no end of the history.
  assert.deepEqual([a.unread, b.unread, a.gaps], [{ first: 40, last: 88 }, { first: 40, last: 80 }, []], 'as far as the page reaches');
  await assert.rejects(c.logs({ address: addr(7), from: 60, to: 95 }), (e) => e.name === 'OutOfWindow' && e.firstBlock === 89 && /did not return .* up to 88/.test(e.message));
  await assert.rejects(c.logs({ address: addr(7), from: 60, to: 70 }), (e) => /up to 70,/.test(e.message));
  assert.equal((await c.addressEntries(addr(7), { before: { block: 40, slot: 0 }, limit: 3 })).unread, null, 'nothing of the older index is below its first block');
  r.Addr1.prototype.head = head;
  const whole = await c.addressEntries(addr(7), { limit: 10 });
  assert.deepEqual([whole.entries.length, whole.unread], [5, null], 'asked again on the next read');
});

test('the address page says what its indexes leave out', () => {
  const page = (a) => ({ entries: [], gaps: [], unread: null, ...a });
  assert.equal(indexNote(page()), '');
  assert.match(indexNote(page({ gaps: [{ first: 1081, last: 1088 }, { first: 30, last: 39 }] })), /^No index covers blocks 1,081 to 1,088, blocks 30 to 39: /);
  const unread = { first: 40, last: 1088 };
  assert.match(indexNote(page({ unread })), /did not return the older index for blocks 40 to 1,088: .*Reload/);
  assert.match(indexNote(page({ unread: { first: null, last: 88 } })), /the older index up to block 88: /);
  assert.equal(noAppearance(page(), { block: 80, slot: 1 }), 'No older appearance.');
  assert.equal(noAppearance(page(), null), "No appearance in this explorer's window.");
  assert.match(noAppearance(page({ unread }), { block: 80, slot: 1 }), /^No older appearance in the index this node returned\. .* for blocks 40 to 1,088, which it did not return\.$/);
  assert.match(noAppearance(page({ unread }), null), /^No appearance in the index this node returned\./);
  assert.match(noAppearance(page({ entries: [{}] }), null), /^No transaction or log on this page/);
});

test('the address page says how far its list reaches, and when the index is late', () => {
  const page = (a) => ({ indexLast: 26710015, finalNumber: 26710060, indexEnd: null, lcStale: false, ...a });
  const usual = indexReach(page(), true);
  assert.equal(usual.late, false);
  assert.match(usual.text, /^This list reaches block 26,710,015\. A newer transaction appears once its block is final and indexed, .* The balances above can already include it\.$/);
  assert.doesNotMatch(indexReach(page(), false).text, /balance/, 'a release with no state1 shows none');
  assert.equal(indexReach(page({ finalNumber: 26710015 + INDEX_LATE })).late, false);
  const late = indexReach(page({ finalNumber: 26710015 + INDEX_LATE + 1 }));
  assert.equal(late.late, true);
  assert.match(late.text, /^This list reaches block 26,710,015, 257 blocks short of block 26,710,272, which is final\. .* newer transactions are missing here\.$/);
  const stale = indexReach(page({ lcStale: true }));
  assert.equal(stale.late, true);
  assert.doesNotMatch(stale.text, /minutes/, 'no usual delay while the light client is behind');
  assert.deepEqual(indexReach(page({ indexEnd: 26710015, finalNumber: 26720000 })), { text: "This list reaches block 26,710,015, where this address index ends.", late: false });
  assert.match(indexReach(page({ indexEnd: 26710015, finalNumber: 26710000, lcStale: true })).text, /index ends\.$/, 'whatever the light client has');
  assert.deepEqual(indexReach(page({ indexEnd: 26710100 }), true), usual, 'short of its end: still growing');
  assert.deepEqual(indexReach(page({ indexEnd: 26710015 + INDEX_LATE + 1, finalNumber: 26720000 })), late, 'or late, measured to its end');
  assert.equal(indexReach(page({ indexLast: null })), null);
});

test('an address page says how far the index can grow: the finalized block, and whether it ended', async () => {
  const read = async (config, over = {}, F = 400) => {
    const r = segmentReaders([]);
    const find = r.Blocks1.prototype.trust;
    r.Blocks1.prototype.trust = async function () { return { ...(await find.call(this)), ...over }; };
    r.Addr1.prototype.head = async function () { return { owner: this.owner, firstBlock: 40, lastBlock: 100 }; };
    const a = await new Chain({ e2s, src: {}, config, trust: trust(F), readers: r }).addressEntries(addr(7), { limit: 3 });
    return [a.indexLast, a.trustedNumber, a.finalNumber, a.indexEnd];
  };
  assert.deepEqual(await read(segConfig, { behind: true }), [100, 100, 400, null], 'blocks1 late too: measured from the light client');
  assert.deepEqual(await read(segConfig, {}, null), [100, 100, 100, null], 'no number in the light client\'s header');
  assert.deepEqual(await read(segConfig, { ended: true }), [100, 100, 400, 63], 'the last whole unit of an ended window');
  const [old, live] = segConfig.segments.addr1;
  const ended = { ...segConfig, segments: { ...segConfig.segments, addr1: [old, { ...live, last: 100 }] } };
  assert.equal((await read(ended))[3], 63, 'the last whole unit up to the end the release names');
  const short = { ...segConfig, segments: { ...segConfig.segments, addr1: [old, { ...live, last: 99 }] } };
  assert.equal((await read(short))[0], 99, 'not past the end the release names, where its entries stop');
  const far = { ...segConfig, segments: { ...segConfig.segments, addr1: [old, { ...live, last: 1400 }] } };
  assert.equal((await read(far, { ended: true }))[3], 63, 'an ended window ends the index before the end the release names');
  // As it is read: an index of whole units, in a window that ended at block 100.
  const whole = segmentReaders([]);
  whole.Addr1.prototype.head = async function () { return { owner: this.owner, firstBlock: 40, lastBlock: this.owner === live.owner ? 63 : 100 }; };
  const { trust: find } = whole.Blocks1.prototype;
  whole.Blocks1.prototype.trust = async function () { return { ...(await find.call(this)), ended: true }; };
  for (const last of [null, 100, 1400]) {
    const config = { ...segConfig, segments: { ...segConfig.segments, addr1: [old, { ...live, last }] } };
    const a = await new Chain({ e2s, src: {}, config, trust: trust(400), readers: whole }).addressEntries(addr(7), { limit: 3 });
    assert.deepEqual([a.indexLast, a.indexEnd, a.gaps[0]], [63, 63, { first: 64, last: 100 }]);
    assert.match(indexReach(a).text, /index ends\.$/);
  }
  const cut = segmentReaders([]);
  cut.Addr1.prototype.head = async function () { return { owner: this.owner, firstBlock: 40, lastBlock: 100 }; };
  const c = new Chain({ e2s, src: {}, config: short, trust: trust(), readers: cut });
  assert.equal((await c.newestLogBlock()).block, 99);
  await assert.rejects(c.logs({ address: addr(7), from: 95, to: 100 }), { name: 'OutOfWindow' }, 'never logs with the newest left out');
  const t = trust();
  const { refresh } = t;
  let answer = { behind: true };
  t.refresh = async () => ({ ...(await refresh()), ...answer });
  const late = new Chain({ e2s, src: {}, config: segConfig, trust: t, readers: segmentReaders([]) });
  assert.equal((await late.addressEntries(addr(7), { limit: 3 })).lcStale, true);
  answer = { refreshError: { name: 'Missing', message: 'no record' } };
  assert.equal((await late.addressEntries(addr(7), { limit: 3 })).lcStale, true);
});

test('segments: a partly covered older index is read again beside the reads, not in front of them', async () => {
  const r = segmentReaders([]);
  let covered = 75;
  let asked = 0;
  let answer = null; // holds the older index's head back, when set
  r.Addr1.prototype.head = async function () {
    if (this.owner !== addr(0xa0)) return { firstBlock: 89, lastBlock: 100 };
    asked++;
    await answer;
    return { firstBlock: 40, lastBlock: covered };
  };
  let epoch = 7;
  const lc = trust();
  const { refresh } = lc;
  lc.refresh = async (...a) => ({ ...(await refresh.apply(lc, a)), epoch });
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r });
  const gaps = async () => (await c.addressEntries(addr(7), { limit: 10 })).gaps;
  assert.deepEqual(await gaps(), [{ first: 76, last: 88 }]);
  let go;
  answer = new Promise((ok) => { go = ok; });
  epoch = 8;
  covered = 88;
  assert.deepEqual(await gaps(), [{ first: 76, last: 88 }], 'answered while the index is asked again');
  await gaps();
  const logs = c.logs({ address: addr(7), from: 60, to: 95 });
  await new Promise((ok) => setTimeout(ok, 0));
  assert.equal(asked, 2, 'one search at a time');
  go();
  assert.deepEqual(await logs, [], 'a log filter waits for the answer before it refuses');
  assert.deepEqual(await gaps(), []);
  epoch = 9;
  await gaps();
  assert.equal(asked, 2, 'whole: not asked any more');
});

test('segments: logs see an older index that has grown since, and refuse at once what no answer about it changes', async () => {
  const r = segmentReaders([]);
  let covered = 75;
  let answer = null;
  r.Addr1.prototype.head = async function () {
    if (this.owner !== addr(0xa0)) return { firstBlock: 89, lastBlock: 100 };
    await answer;
    return { firstBlock: 40, lastBlock: covered };
  };
  r.Addr1.prototype.entries = async function () {
    await new Promise((ok) => setTimeout(ok, 5));
    return { entries: [], more: false, firstBlock: this.owner === addr(0xa0) ? 40 : 89 };
  };
  let epoch = 7;
  const lc = trust();
  const { refresh } = lc;
  lc.refresh = async (...a) => ({ ...(await refresh.apply(lc, a)), epoch });
  const make = (last) => new Chain({ e2s, src: {}, config: { ...segConfig, segments: { ...segConfig.segments, addr1: [{ owner: addr(0xa0), first: 40, last }, { owner: addr(0xa1), first: 89, last: null }] } }, trust: lc, readers: r });
  const c = make(88);
  await c.addressEntries(addr(7), { limit: 10 });
  [epoch, covered] = [8, 88];
  assert.deepEqual(await c.logs({ address: addr(7), from: 60, to: 95 }), []);
  // A node change while the older index is asked: the new node's answer counts.
  covered = 75;
  const moved = make(88);
  await moved.addressEntries(addr(7), { limit: 10 });
  let go;
  [epoch, answer] = [81, new Promise((ok) => { go = ok; })];
  const waiting = moved.logs({ address: addr(7), from: 60, to: 95 });
  await new Promise((ok) => setTimeout(ok, 30));
  moved.setSource({});
  answer = null;
  go(); // 75 still, for the old node's question
  await new Promise((ok) => setTimeout(ok, 0));
  covered = 88;
  assert.deepEqual(await waiting, []);
  // And while the light client is asked, before the older index is: the old node's is left out.
  covered = 75;
  const left = make(88);
  await left.addressEntries(addr(7), { limit: 10 });
  const { refresh: now } = lc;
  let ready;
  const gate = new Promise((ok) => { ready = ok; });
  lc.refresh = async (...a) => { await gate; return now(...a); };
  epoch = 82;
  const early = left.logs({ address: addr(7), from: 60, to: 95 });
  await new Promise((ok) => setTimeout(ok, 0));
  const [old] = left.segs.addr1;
  old.reader.head = () => new Promise(() => {}); // the old node does not answer
  left.setSource({});
  covered = 88;
  ready();
  assert.deepEqual(await early, []);
  // Blocks 81 to 88 are in no segment: no answer about the older one changes that.
  covered = 75;
  const hole = make(80);
  await hole.addressEntries(addr(7), { limit: 10 });
  [epoch, answer] = [90, new Promise(() => {})];
  await assert.rejects(hole.logs({ address: addr(7), from: 85, to: 100 }), { name: 'OutOfWindow' });
  await assert.rejects(hole.logs({ address: addr(7), from: 0, to: 100 }), { name: 'OutOfWindow' }, 'from before the history');
});

test('segments: logs over two older indexes that both grew', async () => {
  const r = segmentReaders([]);
  let grown = false;
  let entries = [];
  const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
  r.Addr1.prototype.head = async function () {
    if (this.owner === addr(0xa2)) return { firstBlock: 89, lastBlock: 100 };
    const [first, part, last] = this.owner === addr(0xa0) ? [40, 50, 60] : [61, 70, 88];
    if (grown) await wait(first === 40 ? 20 : 1);
    return { firstBlock: first, lastBlock: grown ? last : part };
  };
  r.Addr1.prototype.entries = async function (a, head, { before }) { return { entries: this.owner === addr(0xa1) && !(before?.block === 65) ? entries : [], more: false, firstBlock: head.firstBlock }; };
  let epoch = 7;
  const lc = trust();
  const { refresh } = lc;
  lc.refresh = async (...a) => ({ ...(await refresh.apply(lc, a)), epoch });
  const addr1 = [{ owner: addr(0xa0), first: 40, last: 60 }, { owner: addr(0xa1), first: 61, last: 88 }, { owner: addr(0xa2), first: 89, last: null }];
  for (const n of [0, 250]) { // 250: the newer of them fills a page, the older one is on the next
    [grown, epoch] = [false, epoch + 1];
    entries = [];
    const c = new Chain({ e2s, src: {}, config: { ...segConfig, segments: { ...segConfig.segments, addr1 } }, trust: lc, readers: r });
    assert.equal((await c.addressEntries(addr(7), { limit: 10 })).gaps.length, 2);
    [grown, epoch] = [true, epoch + 1];
    entries = Array.from({ length: n }, (_, i) => ({ block: 65, slot: 300 - i, roles: 0x01 }));
    assert.deepEqual(await c.logs({ address: addr(7), from: 50, to: 95 }), []);
  }
});

test('segments: a hash not found waits for how far a partly covered older index goes by now', async () => {
  const r = segmentReaders([]);
  let covered = 55;
  let answer = null;
  r.Tx1.prototype.head = async function () {
    if (this.owner !== addr(0x70)) return { firstBlock: 89, lastBlock: 100 };
    await answer;
    return { firstBlock: 40, lastBlock: covered };
  };
  let epoch = 7;
  const lc = trust();
  const { refresh } = lc;
  lc.refresh = async (...a) => ({ ...(await refresh.apply(lc, a)), epoch });
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r });
  assert.equal((await c.tx(txHash(60, 1))).missing, true);
  [covered, epoch] = [88, 8];
  let go;
  answer = new Promise((ok) => { go = ok; });
  assert.equal((await c.tx(txHash(52, 1))).header?.number, 52, 'at once in what it covered before');
  const later = c.tx(txHash(60, 1));
  await new Promise((ok) => setTimeout(ok, 0));
  go();
  assert.equal((await later).header?.number, 60);
  assert.deepEqual((await c.tx(hash(0x5eed))).window, { firstBlock: 40, lastBlock: 100, lastTimestamp: 107 * 12 });
});

test('segments: a disposed chain hands a read of an older segment on', async () => {
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: segmentReaders([]) });
  await c.block(60);
  c.dispose();
  await assert.rejects(c.block(61), { name: 'Replaced' });
});

test('segments: a bad head record of a partly covered older index is said by the next read', async () => {
  const r = segmentReaders([]);
  let bad = false;
  r.Addr1.prototype.head = async function () {
    if (this.owner !== addr(0xa0)) return { firstBlock: 89, lastBlock: 100 };
    if (bad) throw named('VerifyError', 'a bad head');
    return { firstBlock: 40, lastBlock: 75 };
  };
  let epoch = 7;
  const lc = trust();
  const { refresh } = lc;
  lc.refresh = async (...a) => ({ ...(await refresh.apply(lc, a)), epoch });
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r });
  const page = () => c.addressEntries(addr(7), { limit: 10 });
  await page();
  [bad, epoch] = [true, 8];
  await page();
  await new Promise((ok) => setTimeout(ok, 0));
  await assert.rejects(page(), { name: 'VerifyError' });
  // A log filter that waits for that answer says it too, and no gap.
  [bad, epoch] = [false, 9];
  await page();
  [bad, epoch] = [true, 10];
  await assert.rejects(c.logs({ address: addr(7), from: 60, to: 95 }), { name: 'VerifyError' });
});

test('logs: no further block is read once one failed', async () => {
  const r = segmentReaders([]);
  r.Addr1.prototype.head = async function () { return this.owner === addr(0xa0) ? { firstBlock: 40, lastBlock: 88 } : { firstBlock: 89, lastBlock: 100 }; };
  r.Addr1.prototype.entries = async () => ({ entries: Array.from({ length: 30 }, (_, i) => ({ block: 90 - i, slot: 1, roles: 0x04 })), more: false, firstBlock: 40 });
  const read = [];
  r.Blocks1.prototype.receipts = async function (h) {
    read.push(h.number);
    if (h.number === 62) throw named('TimeoutError', 'no answer');
    return { receipts: receipts(h.number), file: new Uint8Array(1) };
  };
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r });
  await assert.rejects(c.logs({ address: addr(7), from: 60, to: 90 }), { name: 'TimeoutError' });
  await new Promise((ok) => setTimeout(ok, 5));
  assert.ok(read.length < 12, `${read.length} blocks read`);
});

test('segments: a record missing in an older index does not take the newer one\'s entries with it', async () => {
  const r = segmentReaders([]);
  const { entries } = r.Addr1.prototype;
  r.Addr1.prototype.entries = async function (...args) {
    if (this.owner === addr(0xa0)) throw named('Missing', 'bucket');
    return entries.apply(this, args);
  };
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r });
  const a = await c.addressEntries(addr(7), { limit: 10 });
  assert.deepEqual([a.entries.map((e) => e.block), a.more], [[99, 95], true]);
  await assert.rejects(c.addressEntries(addr(7), { before: { block: 95, slot: 2 }, limit: 10 }), { name: 'Missing' });
});

test('segments: logs read only the segments their range needs, and refuse a gap in one', async () => {
  const r = segmentReaders([]);
  let covered = 88;
  let read = [];
  let gone = true;
  r.Addr1.prototype.head = async function () { return this.owner === addr(0xa0) ? { firstBlock: 40, lastBlock: covered } : { firstBlock: 89, lastBlock: 100 }; };
  const { entries } = r.Addr1.prototype;
  r.Addr1.prototype.entries = async function (...args) {
    read.push(this.owner);
    if (gone && this.owner === addr(0xa0)) throw named('Missing', 'bucket');
    return entries.apply(this, args);
  };
  const c = new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r });
  const logs = (from, to) => c.logs({ address: addr(7), from, to });
  assert.deepEqual(await logs(90, 100), [], 'whole in the newest index');
  assert.deepEqual(read, [addr(0xa1)]);
  await assert.rejects(logs(80, 100), { name: 'Missing' });
  gone = false;
  assert.deepEqual(await logs(70, 100), []);
  covered = 75;
  let epoch = 7;
  const lc = trust();
  const { refresh } = lc;
  lc.refresh = async (...a) => ({ ...(await refresh.apply(lc, a)), epoch });
  const short = new Chain({ e2s, src: {}, config: segConfig, trust: lc, readers: r, now: () => 1000 });
  await assert.rejects(short.logs({ address: addr(7), from: 70, to: 100 }), (e) => e.name === 'OutOfWindow' && /76 to 88/.test(e.message));
  await assert.rejects(short.logs({ address: addr(7), from: 80, to: 85 }), { name: 'OutOfWindow' });
  assert.deepEqual(await short.logs({ address: addr(7), from: 60, to: 75 }), [], 'below the gap');
  assert.deepEqual((await short.addressEntries(addr(7), { limit: 10 })).gaps, [{ first: 76, last: 88 }]);
  // With the hole after the segment, one gap.
  const apart = { ...segConfig.segments, addr1: [{ owner: addr(0xa0), first: 40, last: 80 }, { owner: addr(0xa1), first: 89, last: null }] };
  const joined = new Chain({ e2s, src: {}, config: { ...segConfig, segments: apart }, trust: trust(), readers: r });
  await assert.rejects(joined.logs({ address: addr(7), from: 78, to: 80 }), (e) => /76 to 88/.test(e.message) && e.firstBlock === 89);
  // Not to be had in the next epoch: what was read before still holds.
  const { head } = r.Addr1.prototype;
  r.Addr1.prototype.head = async function (n) {
    if (this.owner === addr(0xa0)) throw named('TimeoutError', 'no answer');
    return head.call(this, n);
  };
  epoch = 8;
  assert.deepEqual(await short.logs({ address: addr(7), from: 60, to: 75 }), []);
  r.Blocks1.prototype._headerPayload = async () => {};
  assert.deepEqual((await short.historyReach()).index.at(-1), { first: 40, last: 75 }, 'and for what the node has');
  r.Addr1.prototype.head = head;
  // The upload goes on: read again a minute after that, or when asked to.
  covered = 88;
  await assert.rejects(short.logs({ address: addr(7), from: 70, to: 100 }), { name: 'OutOfWindow' });
  await short.historyReach({ fresh: true });
  assert.deepEqual(await short.logs({ address: addr(7), from: 70, to: 100 }), []);
  // Blocks between two segments, and an index that starts after its segment.
  const segments = { ...segConfig.segments, addr1: [{ owner: addr(0xa0), first: 30, last: 80 }, { owner: addr(0xa1), first: 89, last: null }] };
  covered = 80;
  const holes = new Chain({ e2s, src: {}, config: { ...segConfig, segments }, trust: trust(), readers: r });
  assert.deepEqual((await holes.addressEntries(addr(7), { limit: 10 })).gaps, [{ first: 81, last: 88 }, { first: 30, last: 39 }]);
  for (const [from, to] of [[85, 100], [85, 87], [75, 87]]) await assert.rejects(holes.logs({ address: addr(7), from, to }), (e) => e.name === 'OutOfWindow' && /81 to 88/.test(e.message) && e.firstBlock === 89);
  assert.deepEqual((await holes.addressEntries(addr(7), { limit: 3 })).gaps, [{ first: 81, last: 88 }], 'the page ends at block 80');
  assert.deepEqual((await holes.addressEntries(addr(7), { before: { block: 60, slot: 0 }, limit: 3 })).gaps, [{ first: 30, last: 39 }]);
});

test('how far the history reaches: asked of the node, not the cache, and as far as an older index covers', async () => {
  const r = segmentReaders([]);
  const uncached = {};
  const sources = [];
  for (const name of ['Blocks1', 'Addr1']) {
    r[name] = class extends r[name] {
      constructor(e2s_, src, options) { super(e2s_, src, options); this.asked = src; }
    };
  }
  r.Blocks1.prototype._headerPayload = async function () { sources.push(this.asked); };
  r.Addr1.prototype.head = async function () {
    if (this.owner === addr(0xa1)) return { firstBlock: 89, lastBlock: 100 };
    sources.push(this.asked);
    return { firstBlock: 40, lastBlock: 75 };
  };
  const c = new Chain({ e2s, src: { uncached }, config: segConfig, trust: trust(), readers: r });
  const [{ index }] = await Promise.all([c.historyReach(), c.historyReach()]);
  assert.deepEqual(index, [{ first: 89, last: null }, { first: 40, last: 75 }]);
  assert.equal(sources.length, 3);
  await c.historyReach();
  assert.equal(sources.length, 3, 'kept a minute');
  await c.historyReach({ fresh: true });
  assert.equal(sources.length, 6);
  sources.length = 3;
  assert.ok(sources.every((s) => s === uncached));
});

test('how far the history reaches: a node that does not answer for an older index leaves what was read before', async () => {
  const r = segmentReaders([]);
  const uncached = {};
  r.Addr1 = class extends r.Addr1 {
    constructor(e2s_, src, options) { super(e2s_, src, options); this.isProbe = src === uncached; }
    async head() {
      if (this.isProbe) throw named('TimeoutError', 'no answer');
      return this.owner === addr(0xa0) ? { firstBlock: 40, lastBlock: 88 } : { firstBlock: 89, lastBlock: 100 };
    }
  };
  r.Blocks1.prototype._headerPayload = async () => {};
  const { index } = await new Chain({ e2s, src: { uncached }, config: segConfig, trust: trust(), readers: r }).historyReach();
  assert.deepEqual(index, [{ first: 89, last: null }, { first: 40, last: 88 }]);
  // Nothing read before: the failure is said, not that the node has no such segment.
  const { head } = r.Addr1.prototype;
  r.Addr1.prototype.head = async function (n) {
    if (this.owner !== addr(0xa0)) return head.call(this, n);
    throw this.isProbe ? named('VerifyError', 'a bad head') : named('Missing', 'no head');
  };
  const c = new Chain({ e2s, src: { uncached }, config: segConfig, trust: trust(), readers: r });
  await assert.rejects(c.historyReach(), { name: 'VerifyError' });
});

test('how far the history reaches: an older segment that is still being uploaded', async () => {
  const reach = async (there) => {
    const r = segmentReaders([]);
    r.Blocks1.prototype._headerPayload = async (n) => { if (!there(n)) throw named('Missing', `hdr:${n}`); };
    return new Chain({ e2s, src: {}, config: segConfig, trust: trust(), readers: r }).historyReach();
  };
  const newest = { first: 91, last: null };
  const all = await reach(() => true);
  assert.deepEqual(all, { blocks: [newest, { first: 50, last: 90 }], index: [{ first: 89, last: null }, { first: 40, last: 88 }] });
  assert.deepEqual((await reach((n) => n >= 77)).blocks, [newest, { first: 77, last: 90 }], 'newest first');
  assert.deepEqual((await reach((n) => n <= 61)).blocks, [newest, { first: 50, last: 61 }], 'oldest first');
  assert.deepEqual((await reach(() => false)).blocks, [newest]);
});

test('head blocks: the optimistic head, walked down to the newest finalized block', async () => {
  const log = [];
  const r = readers({ log });
  r.Blocks1.prototype.tips = async function (top, count, stopAt) {
    log.push(['tips', this.opts.owner, top.blockNumber, count, stopAt.number, stopAt.hash]);
    return { headers: [header(103), header(102), header(101)], reaches: true };
  };
  let client = null;
  r.head = async (e2s, src, c, { owner }) => {
    client = c;
    log.push(['head', owner]);
    return { signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 };
  };
  const t = trust();
  t.synced.client = { name: 'synced client' };
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee) } }, trust: t, readers: r });
  const out = await c.headBlocks(5);
  assert.deepEqual(out.top, { slot: 900, attestedSlot: 899, blockNumber: 103, participants: 470 });
  assert.deepEqual(out.headers.map((x) => x.number), [103, 102, 101]);
  assert.equal(out.reaches, true);
  assert.equal(out.finalized, 100);
  assert.equal(client, t.synced.client, 'checked by the synced light client');
  assert.deepEqual(log.find((x) => x[0] === 'tips'), ['tips', addr(0xee), 103, 5, 100, hash(100)], 'down to the finalized block shown');
  r.head = async () => null;
  assert.deepEqual(await c.headBlocks(5), { top: null, headers: [], reaches: false, finalized: 100 });
  assert.equal(await new Chain({ e2s, src: {}, config, trust: trust(), readers: r }).headBlocks(), null, 'no head publisher named');
});

// Blocks 101 to 103 not final; the finalized index ends at 98, addr1's tip index at `anchored`.
function headIndex({ anchored = 103, log = [] } = {}) {
  const r = readers({ log });
  r.Addr1.prototype.head = async () => ({ firstBlock: 40, lastBlock: 98, lastBlockHash: hash(98) });
  r.Blocks1.prototype.tip = async (h) => {
    log.push(['tip', Number(h)]);
    return header(Number(h));
  };
  r.Blocks1.prototype.tips = async function (top, count) {
    log.push(['tips', top.blockNumber, count]);
    return { headers: Array.from({ length: count }, (_, i) => header(top.blockNumber - i)) };
  };
  r.Addr1Tip = class {
    constructor(e2s_, src, { owner }) { this.owner = owner; }
    async entries(a, h, head) {
      log.push(['tip entries', this.owner, Number(h), head.lastBlock, head.lastBlockHash]);
      if (Number(h) > anchored) throw Object.assign(named('Missing', `the node did not return addr1 tip:${h}`), { noAnchor: true });
      return {
        block: Number(h), roles: 0xcb,
        entries: [{ block: 102, slot: 2, roles: 8 }, { block: 102, slot: 1, roles: 1 }, { block: 99, slot: 1, roles: 1 }],
        pieces: [{ last: Number(h), hash: h }, { last: 100, hash: hash(100) }],
      };
    }
  };
  r.head = async () => ({ signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 });
  const t = trust();
  t.synced.client = { name: 'synced client' };
  const with_ = (x) => new Chain({ e2s, src: {}, config: { ...config, addrTip: true, owners: { ...config.owners, head: addr(0xee) }, ...x }, trust: t, readers: r });
  return { r, log, with_ };
}

test('an address\'s appearances past the finalized index, each checked from the head they were read at', async () => {
  const { r, log, with_ } = headIndex();
  const c = with_();
  const { indexTop } = await c.addressEntries(addr(7));
  assert.deepEqual(indexTop, { block: 98, hash: hash(98) });
  const got = await c.addressHead(addr(7), indexTop);
  const from = { block: 103, hash: hash(103) };
  assert.deepEqual(got, {
    entries: [
      { block: 102, slot: 2, roles: 8, state: 'head', from },
      { block: 102, slot: 1, roles: 1, state: 'head', from },
      { block: 99, slot: 1, roles: 1, state: 'claim' },
    ],
    from, roles: 0xcb, signed: 103, slot: 900, participants: 470,
  });
  assert.deepEqual(log.find((x) => x[0] === 'tip entries'), ['tip entries', addr(0xee), 103, 98, hash(98)]);
  // A new head since, on another branch: the entry's block is still found from its own.
  r.head = async () => assert.fail('no head is read for a check');
  const v = await c.verifyEntry(addr(7), got.entries[0]);
  assert.equal(v.block, 102);
  assert.equal(v.verifiedRoles, 8);
  assert.equal(v.txHash, txHash(102, 1));
  assert.deepEqual(log.find((x) => x[0] === 'tips'), ['tips', 103, 2]);
  // A check that needs no receipts reads none.
  const receipts = r.Blocks1.prototype.receipts;
  r.Blocks1.prototype.receipts = async () => assert.fail('no receipts');
  const d = with_();
  await d.addressEntries(addr(7));
  await d.verifyEntry(addr(7), got.entries[1]);
  r.Blocks1.prototype.receipts = receipts;
  assert.equal((await c.movement(addr(1), got.entries[1])).dir, 'out');
  // The one that is final by now: as any other.
  assert.equal((await c.verifyEntry(addr(7), got.entries[2])).block, 99);
  assert.ok(log.some((x) => x[0] === 'header' && x[1] === 99));
  await assert.rejects(c.verifyEntry(addr(7), { ...got.entries[0], from: { block: 500, hash: hash(500) } }), { name: 'BelowHead' });
});

test('a block final for the light client, past the one blocks1 verifies, is no block that can be replaced', async () => {
  const { log, with_ } = headIndex();
  const c = with_();
  await c.addressEntries(addr(7));
  const { refresh } = c.trust;
  c.trust.refresh = async () => { const s = await refresh.call(c.trust); return { ...s, state: { ...s.state, blockNumber: 102 } }; };
  log.length = 0;
  const { entries } = await c.addressHead(addr(7), { block: 98, hash: hash(98) }, 1);
  // Another address's answer, ended later, leaves this one's as it is.
  await c.addressHead(addr(8), { block: 98, hash: hash(98) }, 0x40);
  assert.deepEqual(entries.map((e) => [e.block, e.state, e.from?.block]), [[102, 'claim', 103], [102, 'claim', 103], [99, 'claim', undefined]]);
  // No header is read ahead before a row is checked.
  assert.equal(log.filter((x) => x[0] === 'tip').length, 0);
  // The other one lists none of its rows: nothing to read ahead.
  await c.verifyEntry(addr(8), entries[1]);
  assert.equal(log.filter((x) => x[0] === 'tip').length, 0);
  assert.equal((await c.verifyEntry(addr(7), entries[1])).block, 102);
  // Down to the only listed row that is not blocks1's, block 102.
  assert.deepEqual(log.filter((x) => x[0] === 'tip').map((x) => x[1]).sort(), [102, 103]);
});

test('the headers of 25 rows are read ahead at a time, once one of them is checked', async () => {
  const { r, log, with_ } = headIndex();
  const { entries } = r.Addr1Tip.prototype;
  // 25 rows of block 103, then 5 of block 102.
  const rows = Array.from({ length: 30 }, (_, i) => ({ block: i < 25 ? 103 : 102, slot: 100 - i, roles: 1 }));
  r.Addr1Tip.prototype.entries = async function (...a) { return { ...(await entries.apply(this, a)), entries: rows }; };
  const c = with_();
  await c.addressEntries(addr(7));
  const got = await c.addressHead(addr(7), { block: 98, hash: hash(98) });
  const tips = () => log.filter((x) => x[0] === 'tip').map((x) => x[1]);
  await c.verifyEntry(addr(7), got.entries[0]);
  await c.verifyEntry(addr(7), got.entries[24]);
  assert.deepEqual(tips(), [103]);
  await c.verifyEntry(addr(7), got.entries[25]);
  await c.verifyEntry(addr(7), got.entries[29]);
  assert.deepEqual(tips(), [103, 102]);
});

test('the tip index: a head block without an anchor is passed over, a few at most', async () => {
  const a = headIndex({ anchored: 101 });
  const got = await a.with_().addressHead(addr(7), { block: 98, hash: hash(98) });
  assert.deepEqual([got.from, got.signed], [{ block: 101, hash: hash(101) }, 103]);
  const b = headIndex({ anchored: 0 });
  await assert.rejects(b.with_().addressHead(addr(7), { block: 98, hash: hash(98) }), { name: 'Missing' });
  assert.equal(b.log.filter((x) => x[0] === 'tip entries').length, 8);
});

test('a tip index that states another block than the head\'s is refused', async () => {
  const { r, with_ } = headIndex();
  const { entries } = r.Addr1Tip.prototype;
  r.Addr1Tip.prototype.entries = async function (...a) { return { ...(await entries.apply(this, a)), block: 104 }; };
  await assert.rejects(with_().addressHead(addr(7), { block: 98, hash: hash(98) }), { name: 'VerifyError' });
  // Also where the signed header names no number: the block's own header does.
  const { head } = r;
  r.head = async () => ({ ...(await head()), blockNumber: null });
  await assert.rejects(with_().addressHead(addr(7), { block: 98, hash: hash(98) }), { name: 'VerifyError' });
});

test('the tip index is read only where the release names it, past an index that grows', async () => {
  const above = { block: 98, hash: hash(98) };
  const { log, with_ } = headIndex();
  assert.equal(await with_({ addrTip: false }).addressHead(addr(7), above), null);
  await assert.rejects(with_({ owners: config.owners }).addressHead(addr(7), above), { name: 'NoDataset' });
  assert.equal(await with_().addressHead(addr(7), null), null);
  assert.equal(log.length, 0);
  const segments = { ...segConfig.segments, blocks1: [{ owner: addr(0xb1), first: null, last: null }], addr1: [{ owner: addr(0xad), first: 40, last: 90 }] };
  assert.equal((await with_({ segments }).addressEntries(addr(7))).indexTop, null, 'an index with an end');
});

test('what the page says of the newest blocks', () => {
  const got = { signed: 26_700_000, from: { block: 26_700_000, hash: hash(1) }, entries: [] };
  const paid = { ...got, entries: [{ block: 26_700_000, slot: 0, roles: 0x40 }] };
  assert.match(headReach(paid, 0, false), /^No newer transaction or token transfer up to block 26,700,000.* 1 more under "Every appearance"\./);
  assert.match(headReach({ ...got, signed: 26_700_002 }, 0, false), /up to block 26,700,000 \(the sync committee signed up to block 26,700,002, which is not indexed\)/);
  assert.match(headReach(got, 0, false), /^Nothing newer up to block 26,700,000, the newest signed one this node returned\./);
  assert.match(headReach(paid, 1, true), /^1 newer, up to block 26,700,000.*not listed until they are final\.$/);
  assert.match(headFailed({ name: 'Missing' }).text, /^This node did not return/);
  assert.match(headFailed({ name: 'TooFarBehind', message: 'x' }).text, /^The index of final blocks is too far behind/);
  assert.match(headFailed(new Error('odd')).text, /\(odd\)/);
  assert.match(headReach(null, 0, false), /newer transactions can be missing here/);
  assert.equal(noAppearance({ entries: [], unread: null, indexLast: 98 }, null, true), "No appearance in this explorer's index of final blocks, up to block 98.");
  const a = { indexLast: 98, indexEnd: null, finalNumber: 100, lcStale: false };
  assert.equal(indexReach(a, true, true).text, 'The list below reaches block 98, which is final.');
  for (const x of [{ lcStale: true }, { finalNumber: 1000 }]) {
    const { late, text } = indexReach({ ...a, ...x }, true, true);
    assert.equal(late, true);
    assert.doesNotMatch(text, /missing/);
  }
});

test('head blocks: shown while blocks1 lags the light client, with no finalized block to stop at', async () => {
  const log = [];
  const r = readers({ log, published: () => 60 });
  r.Blocks1.prototype.tips = async function (top, count, stopAt) {
    log.push(['tips', top.blockNumber, count, stopAt]);
    return { headers: [header(103), header(102)], reaches: false };
  };
  r.head = async () => ({ signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 });
  const t = trust();
  t.synced.client = { name: 'synced client' };
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee) } }, trust: t, readers: r, now: () => 10_000 });
  const out = await c.headBlocks(5);
  assert.deepEqual(out.headers.map((x) => x.number), [103, 102]);
  assert.equal(out.finalized, null, 'no finalized blocks1 block');
  assert.equal(out.reaches, false);
  assert.deepEqual(log.find((x) => x[0] === 'tips'), ['tips', 103, 5, null], 'walked without a block to stop at');
  // Refreshed while the lag is held: no upload check of its own.
  const checks = log.filter((x) => x[0] === 'published').length;
  await c.headBlocks(5);
  assert.equal(log.filter((x) => x[0] === 'published').length, checks, 'the head refresh makes no upload check');
  // Its rows have pages: from the head, marked not final.
  const b = await c.block(102);
  assert.equal(b.header.number, 102);
  assert.equal(b.unfinal.blockNumber, 103);
  // A block blocks1 has published: the lag is the reason, not the head.
  await assert.rejects(c.block(55), /holds no block the light client can verify yet/);
  // A transaction of a head row, from its link (block and position).
  const tx = await c.tx(txHash(102, 1), { block: 102, index: 1 });
  assert.equal(tx.tx.hash, txHash(102, 1));
  assert.equal(tx.unfinal.blockNumber, 103);
  // A failure that is not blocks1's lag is still one.
  const r2 = readers({ plain: 1, published: () => 60 });
  r2.head = r.head;
  r2.Blocks1.prototype.tips = r.Blocks1.prototype.tips;
  const c2 = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee) } }, trust: t, readers: r2, now: () => 10_000 });
  await assert.rejects(c2.headBlocks(5), /did not return period:3/);
});

test('blocks1 lag: an upload check that failed is no lag, and keeps the end record\'s message', async () => {
  const r = readers({ published: () => { throw new Error('the node did not answer'); } });
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: r, now: () => 10_000 });
  const e = await c.recent(3).catch((x) => x);
  assert.equal(e.name, 'Missing');
  assert.equal(e.lags, false);
  assert.match(e.message, /end is not there/);
});

test('blocks1 lag: a later upload check that fails in the same epoch keeps the lag, and the head shown', async () => {
  let now = 10_000;
  let n = 60;
  const published = () => { if (n === null) throw named('Missing', 'gone'); return n; };
  const r = readers({ published });
  r.Blocks1.prototype.tips = async () => ({ headers: [header(103)], reaches: false });
  r.head = async () => ({ signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 });
  const t = trust();
  t.synced.client = { name: 'synced client' };
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee) } }, trust: t, readers: r, now: () => now });
  assert.equal((await c.recent(3).catch((x) => x)).lags, true);
  now += 61;
  n = null;
  const e = await c.recent(3).catch((x) => x);
  assert.equal(e.lags, true, 'the earlier verdict, not "no lag"');
  assert.match(e.message, /holds no block the light client can verify yet/);
  assert.equal((await c.headBlocks(5)).finalized, null, 'the head still shown');
});

test('head blocks: a block above the finalized one has a page from the head, marked not final', async () => {
  const log = [];
  const r = readers({ log });
  let top = { signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 };
  r.Blocks1.prototype.tips = async function (t, count) {
    log.push(['tips', t.blockNumber, count]);
    return { headers: [103, 102, 101].slice(0, count).map((n) => ({ ...header(n), by: 'tip' })), reaches: true };
  };
  r.head = async () => top;
  const t = trust();
  t.synced.client = {};
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee) } }, trust: t, readers: r });
  const fin = await c.block(99);
  assert.equal(fin.unfinal, null);
  const b = await c.block(102);
  assert.equal(b.header.number, 102);
  assert.equal(b.unfinal.participants, 470);
  assert.equal(b.newest, 103);
  assert.deepEqual(log.filter((x) => x[0] === 'tips').at(-1), ['tips', 103, 2], 'walked from the head down to it');
  await c.block(101);
  assert.equal(log.filter((x) => x[0] === 'tips').length, 2, 'a walk that does not hold it is read again');
  await c.block(102);
  assert.equal(log.filter((x) => x[0] === 'tips').length, 2, 'the last walk holds it');
  // A finalized block page names the head as its newest while the walk is recent.
  assert.equal((await c.block(99)).newest, 103);
  // Far below the head: blocks1 shows it once it is there, the walk is not made.
  top = { ...top, blockNumber: 100 + 300 };
  c.tipWalk = null;
  const far = await c.block(102).catch((e) => e);
  assert.equal(far.name, 'BelowHead');
  assert.match(far.message, /more than 256 blocks below the head/);
  // No head within reach (the publisher stalled): the finalized pages only.
  top = null;
  c.tipWalk = null;
  assert.equal((await c.block(102).catch((e) => e)).name, 'OutOfWindow');
  assert.equal((await c.block(99)).header.number, 99);
});

test('balance: the account at state1\'s block, against that block\'s verified header', async () => {
  const log = [];
  const r = readers({ log });
  r.State1 = class {
    constructor(e2s, src, { owner, nibble }) { log.push(['state1', owner, nibble]); }
    close() { this.closed = true; }
    async base() { return { block: 90, blockHash: hash(90), cut: 'test' }; }
    covers(a) { return a !== addr(0xf); }
    async account(a, header) {
      log.push(['account', a, header.number, header.stateRoot]);
      await null;
      if (this.closed) throw new Error('reader closed');
      if (a === addr(0xe)) return { block: 90, blockHash: hash(90), account: null };
      return { block: 90, blockHash: hash(90), account: { nonce: 3n, balance: 10n ** 18n, storageRoot: hash(0), codeHash: hash(7) } };
    }
  };
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: 4 }] }, trust: trust(), readers: r });
  const b = await c.balance(addr(7));
  assert.deepEqual(b, { block: 90, blockHash: hash(90), timestamp: 1090, head: false, account: { nonce: 3n, balance: 10n ** 18n, contract: true, storageRoot: hash(0), codeHash: hash(7) }, owner: addr(0x51) });
  assert.deepEqual(log.find((x) => x[0] === 'state1'), ['state1', addr(0x51), 4]);
  assert.deepEqual(log.find((x) => x[0] === 'header'), ['header', 90], 'S\'s header, read through blocks1');
  assert.equal((await c.balance(addr(0xe))).account, null, 'proved absent');
  assert.deepEqual(await c.balance(addr(0xf)), { block: 90, blockHash: hash(90), outside: true, owner: addr(0x51) });
  assert.equal(await new Chain({ e2s, src: {}, config, trust: trust(), readers: r }).balance(addr(7)), null, 'no state1 named');
  // A new source during the read: read again once, with the new reader.
  const before = log.filter((x) => x[0] === 'state1').length;
  const swap = c.balance(addr(7));
  c.setSource({ n: 2 });
  assert.equal(log.filter((x) => x[0] === 'state1').length, before + 1, 'a new reader');
  assert.equal((await swap).account.nonce, 3n);
  assert.equal(log.filter((x) => x[0] === 'account').length, 2 + 2, 'the old read and one more');
  // A light client replaced during the read: handed on, never answered null.
  const late = c.balance(addr(7));
  c.dispose();
  assert.equal((await late.catch((e) => e)).name, 'Replaced');
});

test('token balances: one EVM world at the base\'s block, its module loaded once', async () => {
  const log = [];
  const r = readers({ log });
  r.State1 = class {
    close() {}
    async base() { return { block: 90, blockHash: hash(90), cut: 'flat' }; }
  };
  let loads = 0;
  const worlds = [];
  let open;
  const gate = new Promise((resolve) => { open = resolve; });
  // As the worker's: one module, loaded once.
  let module = null;
  r.loadEvm = async () => {
    if (module?.e2s?.trapped) module = null;
    return (module ??= makeModule());
  };
  const makeModule = () => {
    loads++;
    return {
      world(header, chainId) {
        const w = {
          header, chainId, closed: false, calls: [],
          async call(to, data) {
            w.calls.push([to, data]);
            if (data.endsWith(addr(9).slice(2))) await gate;
            // balanceOf 7, decimals 6, a string symbol.
            if (data.startsWith('0x70a08231')) return { status: 'done', output: '0x' + '7'.padStart(64, '0') };
            if (data === '0x313ce567') return { status: 'done', output: '0x' + '6'.padStart(64, '0') };
            return { status: 'done', output: '0x' + '20'.padStart(64, '0') + '3'.padStart(64, '0') + Buffer.from('TOK').toString('hex').padEnd(64, '0') };
          },
          close() { w.closed = true; },
        };
        worlds.push(w);
        return w;
      },
    };
  };
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] }, trust: trust(), readers: r });
  const token = addr(0x14);
  const got = await c.tokenBalances(addr(7), [{ address: token }]);
  assert.deepEqual(got, { block: 90, blockHash: hash(90), timestamp: 1090, head: false, atBase: 'NoVersion', owner: addr(0x51), tokens: [{ address: token, symbol: 'TOK', listed: false, decimals: 6, balance: 7n, notes: [] }] });
  // Only a part of the base in the release: no call can run.
  assert.deepEqual(await new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: 0 }] }, trust: trust(), readers: r }).tokenBalances(addr(7), [{ address: token }]), { noWholeBase: true });
  assert.equal(worlds[0].header.number, 90, 'the base\'s verified header');
  await c.tokenBalances(addr(8), [{ address: token }]);
  assert.equal(loads, 1);
  assert.equal(worlds.length, 1, 'the same world for the same base');
  // A module that trapped: the next read gets a new module (the worker's loadEvm loads it
  // again) and a new world; the trapped world is not closed (the module refuses all calls).
  const first = worlds[0];
  first.closed = false;
  module.e2s = { trapped: 'unreachable' };
  await c.tokenBalances(addr(8), [{ address: token }]);
  assert.equal(loads, 2);
  assert.equal(worlds.length, 2);
  assert.equal(first.closed, false, 'a world of a trapped module is not closed');
  worlds.shift();
  // A dispose during a read closes the world only once the read is over, and the read is
  // handed on as Replaced.
  const during = c.tokenBalances(addr(9), [{ address: token }]);
  during.catch(() => {});
  for (let i = 0; !worlds[0].calls.some(([, d]) => d.endsWith(addr(9).slice(2))); i++) {
    assert.ok(i < 1000, 'the read reached its call');
    await new Promise((r) => setTimeout(r, 1));
  }
  c.dispose();
  assert.equal(worlds[0].closed, false, 'not while a read runs in it');
  open();
  assert.equal((await during.catch((e) => e)).name, 'Replaced');
  assert.equal(worlds[0].closed, true);
  // A build without the EVM: NoEvm for the page to name.
  const noEvm = readers({ log });
  noEvm.State1 = r.State1;
  noEvm.loadEvm = async () => { throw Object.assign(new Error('this build has no EVM: no evm.mjs'), { name: 'NoEvm' }); };
  const ne = await new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] }, trust: trust(), readers: noEvm }).tokenBalances(addr(7), [{ address: token }]).catch((e) => e);
  assert.equal(ne.name, 'NoEvm');
  // No state1, or no EVM in the build: no token balances.
  assert.equal(await new Chain({ e2s, src: {}, config, trust: trust(), readers: r }).tokenBalances(addr(7), []), null);
  const bare = readers({ log });
  bare.State1 = r.State1;
  assert.equal(await new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] }, trust: trust(), readers: bare }).tokenBalances(addr(7), []), null);
});

test('token balances: at the newest version with storage, else at the base', async () => {
  const log = [];
  const r = readers({ log });
  let ready = { slot: 897, block: 102, blockHash: hash(102), stateRoot: hash(0) };
  // What the versions' slot reads do: null answers, else the failure's name.
  let fails = null;
  // The one token they fail for, or all.
  let only = null;
  let baseFails = null;
  const account = { nonce: 1n, balance: 0n, storageRoot: hash(5), codeHash: hash(6) };
  const read = (at) => async (a, slots, header) => {
    log.push([at, header.number]);
    if (at === 'storageAt' && fails && (!only || a === only)) throw Object.assign(new Error('not there'), { name: fails });
    if (at === 'storage' && baseFails) throw Object.assign(new Error('too many requests'), { name: baseFails });
    return { block: header.number, account, slots: new Map(slots.map((s) => [s, at === 'storageAt' ? 8n : 7n])) };
  };
  r.State1 = class {
    close() {}
    async base() { return { block: 90, blockHash: hash(90), cut: 'flat' }; }
    async ready() { log.push(['ready']); return ready; }
    storage = read('storage');
    storageAt = read('storageAt');
  };
  r.Blocks1.prototype.tips = async (t, count) => ({ headers: [103, 102, 101].slice(0, count).map((n) => header(n)), reaches: true });
  r.head = async () => ({ signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 });
  const worlds = [];
  const word = (v) => '0x' + v.toString(16).padStart(64, '0');
  const module = {
    world(h) {
      const w = {
        number: h.number, closed: false,
        async call(to, data, read) {
          if (!data.startsWith('0x70a08231')) return { status: 'done', output: word(6n) };
          const got = await read({ accounts: [], slots: [{ address: to, slot: hash(1) }], code: [] });
          assert.equal(got.stateRoot, h.stateRoot, 'proved against the block read');
          return { status: 'done', output: word(got.slots[0].value) };
        },
        close() { w.closed = true; },
      };
      worlds.push(w);
      return w;
    },
  };
  r.loadEvm = async () => module;
  const t = trust();
  t.synced.client = {};
  let clock = 1000;
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee), state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] }, trust: t, readers: r, now: () => clock });
  const get = async () => {
    const x = await c.tokenBalances(addr(7), [{ address: addr(0x14) }]);
    return { block: x.block, head: x.head, atBase: x.atBase, balance: x.tokens[0].balance };
  };
  // Above the finalized block (100), then below it.
  assert.deepEqual(await get(), { block: 102, head: true, atBase: null, balance: 8n });
  assert.deepEqual(await get(), { block: 102, head: true, atBase: null, balance: 8n });
  assert.equal(worlds.length, 1, 'one world while the version is the same');
  ready = { ...ready, block: 99, blockHash: hash(99) };
  assert.deepEqual(await get(), { block: 99, head: false, atBase: null, balance: 8n });
  assert.deepEqual(worlds.map((w) => [w.number, w.closed]), [[102, true], [99, false]], 'the older version\'s world is closed');
  // One request that fails is asked once more; a node that keeps failing is the token's error.
  let lost = 1;
  const chainReader = c.state1[0].reader;
  const plain = chainReader.storageAt;
  chainReader.storageAt = async (...a) => {
    if (lost-- > 0) throw new TypeError('Failed to fetch');
    return plain(...a);
  };
  assert.deepEqual(await get(), { block: 99, head: false, atBase: null, balance: 8n });
  lost = 2;
  assert.equal((await c.tokenBalances(addr(7), [{ address: addr(0x14) }])).tokens[0].error, 'Failed to fetch');
  chainReader.storageAt = plain;
  // The version's records are not on this node yet: the base, and the version again next time.
  const atBase = (why) => ({ block: 90, head: false, atBase: why, balance: 7n });
  for (fails of ['Missing', 'VerifyError']) assert.deepEqual(await get(), atBase(fails));
  // One token of several that the version does not give: that one from the base.
  only = addr(0x15);
  fails = 'Missing';
  const two = await c.tokenBalances(addr(7), [{ address: addr(0x14) }, { address: addr(0x15) }]);
  assert.deepEqual([two.block, ...two.tokens.map((x) => [x.balance, x.older])], [99, [8n, undefined], [7n, { block: 90, timestamp: 1090, why: 'Missing' }]]);
  // The node refuses the base's reads: its failure is thrown, as from any read.
  baseFails = 'Unavailable';
  await assert.rejects(c.tokenBalances(addr(7), [{ address: addr(0x14) }, { address: addr(0x15) }]), { name: 'Unavailable' });
  // A base whose record is not there either, or does not verify: the version's balances stand.
  for (baseFails of ['Missing', 'VerifyError']) {
    const half = await c.tokenBalances(addr(7), [{ address: addr(0x14) }, { address: addr(0x15) }]);
    assert.deepEqual([half.block, half.tokens[0].balance, half.tokens[1].missing, half.tokens[1].older], [99, 8n, true, undefined]);
  }
  baseFails = null;
  only = null;
  // Any other failure is the token's own, at the version.
  fails = 'OverBudget';
  const own = await c.tokenBalances(addr(7), [{ address: addr(0x14) }]);
  assert.deepEqual([own.block, own.tokens[0].error], [99, 'not there']);
  fails = null;
  assert.equal((await get()).block, 99);
  assert.equal(worlds.length, 3, 'the base\'s world does not replace the version\'s');
  // A version of accounts only: the base, and no version asked for within the minute.
  fails = 'NoStorage';
  assert.deepEqual(await get(), atBase('NoStorage'));
  fails = null;
  const asked = log.filter((x) => x[0] === 'ready').length;
  assert.deepEqual(await get(), atBase('NoStorage'));
  assert.equal(log.filter((x) => x[0] === 'ready').length, asked);
  clock += 61;
  assert.equal((await get()).block, 99);
  // No ready record: the base.
  ready = null;
  assert.deepEqual(await get(), atBase('NoVersion'));
  // Asked for at the base: no version is looked for.
  const before = log.filter((x) => x[0] === 'ready').length;
  assert.equal((await c.tokenBalances(addr(7), [{ address: addr(0x14) }], { current: false })).atBase, 'Asked');
  assert.equal(log.filter((x) => x[0] === 'ready').length, before);
  c.dispose();
  assert.ok(worlds.every((w) => w.closed));
});

test('ENS lookups: in the base\'s EVM world, the address in EIP-55 form, budgeted reads', async () => {
  const log = [];
  const r = readers({ log });
  r.State1 = class {
    close() {}
    async base() { return { block: 90, blockHash: hash(90), cut: 'flat' }; }
  };
  const worlds = [];
  const budgets = [];
  const module = {
    world(header) {
      const w = {
        header,
        async ensAddress(name, read) {
          budgets.push(read);
          return name === 'vitalik.eth' ? { status: 'done', address: '0xd8da6bf26964af9d7eed9e03e53415d37aa96045' } : { status: 'done', address: null };
        },
        async ensName(address) {
          return { status: 'done', name: address === addr(7) ? 'seven.eth' : null };
        },
        close() {},
      };
      worlds.push(w);
      return w;
    },
  };
  r.loadEvm = async () => module;
  const whole = { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] };
  const c = new Chain({ e2s, src: {}, config: whole, trust: trust(), readers: r });
  assert.deepEqual(await c.ens({ name: 'vitalik.eth' }), { block: 90, blockHash: hash(90), timestamp: 1090, owner: addr(0x51), status: 'done', address: '0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045' });
  assert.deepEqual(await c.ens({ name: 'nobody.eth' }), { block: 90, blockHash: hash(90), timestamp: 1090, owner: addr(0x51), status: 'done', address: null });
  assert.deepEqual(await c.ens({ address: addr(7) }), { block: 90, blockHash: hash(90), timestamp: 1090, owner: addr(0x51), status: 'done', name: 'seven.eth' });
  assert.equal(worlds.length, 1, 'one world for the base, shared with the token balances');
  assert.equal(typeof budgets[0], 'function', 'reads go through a budgeted state reader');
  await assert.rejects(c.ens({}), TypeError);
  // Only a part of the base: no lookup can run.
  const part = new Chain({ e2s, src: {}, config: { ...whole, state1Sources: [{ owner: addr(0x51), nibble: 0 }] }, trust: trust(), readers: r });
  assert.deepEqual(await part.ens({ name: 'vitalik.eth' }), { noWholeBase: true });
  // No state1 in the release: none.
  assert.equal(await new Chain({ e2s, src: {}, config, trust: trust(), readers: r }).ens({ name: 'vitalik.eth' }), null);
});

test('what a transaction moved for an address: its value and its ERC-20 transfers, in or out', async () => {
  const { movementOf } = await import('../src/chain.mjs');
  const me = addr(7);
  const other = addr(8);
  const token = addr(0x14);
  const T = '0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef';
  const topic = (a) => '0x' + '00'.repeat(12) + a.slice(2);
  const amount = (n) => '0x' + n.toString(16).padStart(64, '0');
  const transfer = (from, to, n) => ({ address: token, topics: [T, topic(from), topic(to)], data: amount(n) });
  const ok = { status: 1, logs: [transfer(other, me, 5n), transfer(me, other, 2n), transfer(other, other, 9n),
    // An ERC-721 transfer (a fourth topic) and another event are left out.
    { address: token, topics: [T, topic(other), topic(me), amount(1n)], data: '0x' },
    { address: token, topics: ['0x' + '11'.repeat(32), topic(me)], data: amount(3n) }] };
  assert.deepEqual(movementOf(me, { from: me, to: other, value: 10n }, ok), {
    failed: false, value: 10n, dir: 'out',
    tokens: [{ token, amount: 5n, dir: 'in' }, { token, amount: 2n, dir: 'out' }],
  });
  assert.equal(movementOf(me, { from: other, to: me, value: '0x1' }, { status: 1, logs: [] }).dir, 'in');
  assert.equal(movementOf(me, { from: me, to: me, value: 1n }, { status: 1, logs: [] }).dir, 'self');
  assert.equal(movementOf(me, { from: me, to: other, value: 0n }, { status: 1, logs: [] }).dir, null);
  // A creation's value goes to the contract it created; a receipt before Byzantium has no
  // status, and is no failure.
  assert.equal(movementOf(me, { from: other, to: null, value: 5n }, { status: 1, contractAddress: me, logs: [] }).dir, 'in');
  assert.equal(movementOf(me, { from: me, to: other, value: 5n }, { status: null, logs: [] }).failed, false);
  // From a verified block: a transaction row's, read with its receipts; none for a block row.
  const log = [];
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log }) });
  const m = await c.movement(addr(1), { block: 70, slot: 1, roles: 0x01 });
  assert.equal(m.failed, false);
  assert.equal(await c.movement(addr(1), { block: 70, slot: 0, roles: 0x40 }), null);
  assert.equal(await c.movement(addr(1), { block: 70, slot: 99, roles: 0x01 }), null);
  // A failed transaction moved nothing, whatever its value.
  assert.deepEqual(movementOf(me, { from: me, to: other, value: 10n }, { status: 0, logs: ok.logs }), { failed: true, value: 0n, dir: null, tokens: [] });
});

test('the name page\'s ENS records: address, content hash and text records in one world', async () => {
  const { ENS_TEXT_KEYS } = await import('../src/chain.mjs');
  const r = readers({ log: [] });
  r.State1 = class {
    close() {}
    async base() { return { block: 90, blockHash: hash(90), cut: 'flat' }; }
  };
  const asked = [];
  const module = {
    world() {
      return {
        async ensAddress(name) {
          return name === 'off.eth' ? { status: 'offchain', lookup: null, claim: null } : { status: 'done', address: '0xd8da6bf26964af9d7eed9e03e53415d37aa96045' };
        },
        async ensRecord(name, spec) {
          asked.push(spec);
          if (spec.kind === 'contenthash') return { status: 'done', contenthash: '0xe40101fa011b20' + 'ab'.repeat(32) };
          if (spec.key === 'url') return { status: 'done', text: 'https://x' };
          if (spec.key === 'avatar') throw Object.assign(new Error('past the budget'), { name: 'OverBudget' });
          return { status: 'done', text: null };
        },
        close() {},
      };
    },
  };
  r.loadEvm = async () => module;
  const whole = { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] };
  const c = new Chain({ e2s, src: {}, config: whole, trust: trust(), readers: r });
  const p = await c.ensProfile('vitalik.eth');
  assert.equal(p.block, 90);
  assert.equal(p.address.address, '0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045');
  assert.equal(p.contenthash.contenthash, '0xe40101fa011b20' + 'ab'.repeat(32));
  assert.deepEqual(p.texts.map((t) => t.key), ENS_TEXT_KEYS);
  assert.deepEqual(p.texts.find((t) => t.key === 'url'), { key: 'url', status: 'done', text: 'https://x' });
  // A record that fails is its own: the rest stand.
  assert.equal(p.texts.find((t) => t.key === 'avatar').status, 'error');
  assert.equal(asked.length, 1 + ENS_TEXT_KEYS.length);
  // An off-chain name's other records are not read.
  asked.length = 0;
  const off = await c.ensProfile('off.eth');
  assert.equal(off.address.status, 'offchain');
  assert.equal(off.contenthash, null);
  assert.deepEqual(off.texts, []);
  assert.equal(asked.length, 0);
  await assert.rejects(c.ensProfile(''), TypeError);
});

test('a node failure in one ENS record halts the others and keeps the address', async () => {
  const { notARecords } = await import('../src/chain.mjs');
  assert.equal(notARecords(Object.assign(new Error('x'), { name: 'NodeError' })), true);
  assert.equal(notARecords(new TypeError('Failed to fetch')), true);
  assert.equal(notARecords(new TypeError('an account read gave no account')), false);
  assert.equal(notARecords(Object.assign(new Error('t'), { name: 'TimeoutError' })), true);
  assert.equal(notARecords(new Error('the module trapped earlier: unreachable')), true);
  assert.equal(notARecords(new Error('past the budget')), false);
  const r = readers({ log: [] });
  r.State1 = class {
    close() {}
    async base() { return { block: 90, blockHash: hash(90), cut: 'flat' }; }
  };
  let rounds = 0;
  r.loadEvm = async () => ({
    world() {
      return {
        async ensAddress() { return { status: 'done', address: null }; },
        async ensRecord(name, spec, read) {
          // The url read fails on the node; the others keep asking for state, round by round.
          if (spec.key === 'url') throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' });
          for (;;) {
            await new Promise((ok) => setTimeout(ok, 1));
            rounds++;
            read({ accounts: [], slots: [], code: [] });
          }
        },
        close() {},
      };
    },
  });
  const whole = { ...config, owners: { ...config.owners, state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] };
  const c = new Chain({ e2s, src: {}, config: whole, trust: trust(), readers: r });
  const p = await c.ensProfile('x.eth');
  // The verified address stands; the records not read say why, the one that failed first.
  assert.equal(p.address.status, 'done');
  assert.ok(p.texts.every((t) => t.status === 'error' && t.node && t.message === 'HTTP 502'), JSON.stringify(p.texts));
  assert.equal(p.contenthash.node, true);
  assert.ok(rounds < 100, `the others stopped at their next round (${rounds})`);
  // A module that trapped is not the node's: thrown, for the page to read again.
  const trap = readers({ log: [] });
  trap.State1 = r.State1;
  trap.loadEvm = async () => ({
    world() {
      return {
        async ensAddress() { return { status: 'done', address: null }; },
        async ensRecord(name, spec) {
          if (spec.key === 'url') throw new WebAssembly.RuntimeError('unreachable');
          return { status: 'done', text: null };
        },
        close() {},
      };
    },
  });
  const t = new Chain({ e2s, src: {}, config: whole, trust: trust(), readers: trap });
  await assert.rejects(t.ensProfile('x.eth'), WebAssembly.RuntimeError);
});

test('newestAccount: unchanged only when the storage root and the code hash are the base\'s', async () => {
  const BASE = { nonce: 3n, balance: 1n, storageRoot: hash(0x51), codeHash: hash(7) };
  let version = null;
  let base = BASE;
  const r = readers({});
  r.loadEvm = async () => ({});
  r.State1 = class {
    close() {}
    async base() { return { block: 90, blockHash: hash(90), cut: 'mainnet' }; }
    covers() { return true; }
    async ready() { return version && { slot: 897, block: 99, blockHash: hash(99), stateRoot: hash(0) }; }
    async accountAt(a, header) { return { block: header.number, blockHash: header.hash, account: version }; }
    async account() { return { block: 90, blockHash: hash(90), account: base }; }
  };
  r.head = async () => ({ signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 });
  const t = trust();
  t.synced.client = {};
  let clock = 1000;
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee), state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] }, trust: t, readers: r, now: () => clock });
  const read = async (v, b = BASE) => {
    version = v;
    base = b;
    clock += 61;
    const { block, unchanged } = await c.newestAccount(addr(7));
    return [block, unchanged];
  };
  assert.deepEqual(await read({ ...BASE, nonce: 4n, balance: 9n }), [99, true], 'its ether may have moved');
  assert.deepEqual(await read({ ...BASE, storageRoot: hash(0x52) }), [99, false]);
  assert.deepEqual(await read({ ...BASE, codeHash: hash(8) }), [99, false]);
  assert.deepEqual(await read({ ...BASE }, null), [99, false], 'not there at the base');
  assert.equal((await read(null))[0], 90, 'no version: the base itself');
});

test('balance: at the newest block with a stored version, finalized or from the head; else at the base', async () => {
  const log = [];
  const r = readers({ log });
  let ready = { slot: 897, block: 102, blockHash: hash(102), stateRoot: hash(0) };
  r.State1 = class {
    close() {}
    async base() { return { block: 90, blockHash: hash(90), cut: 'test' }; }
    covers() { return true; }
    async ready(slot) { log.push(['ready', slot]); return ready; }
    async accountAt(a, header) {
      log.push(['accountAt', a, header.number, header.by]);
      if (header.number === 101) throw Object.assign(new Error('no version'), { name: 'Missing' });
      return { block: header.number, blockHash: hash(header.number), account: { nonce: 4n, balance: 5n, storageRoot: hash(0), codeHash: EMPTY_CODE_HASH } };
    }
    async account(a, header) {
      log.push(['account', a, header.number]);
      return { block: 90, blockHash: hash(90), account: { nonce: 3n, balance: 1n, storageRoot: hash(0), codeHash: EMPTY_CODE_HASH } };
    }
  };
  r.Blocks1.prototype.tips = async function (t, count) {
    log.push(['tips', t.blockNumber, count]);
    return { headers: [103, 102, 101].slice(0, count).map((n) => ({ ...header(n), by: 'tip' })), reaches: true };
  };
  r.head = async () => ({ signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 });
  const t = trust();
  t.synced.client = {};
  let clock = 1000;
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee), state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }] }, trust: t, readers: r, now: () => clock });
  // Above the finalized block (100): its header from the head, walked down by parent hash.
  assert.deepEqual(await c.balance(addr(7)), { block: 102, blockHash: hash(102), timestamp: 1102, behind: 900 * 12 - 1102, head: true, account: { nonce: 4n, balance: 5n, contract: false, storageRoot: hash(0), codeHash: EMPTY_CODE_HASH }, owner: addr(0x51) });
  assert.deepEqual(log.find((x) => x[0] === 'ready'), ['ready', 900], 'from the head\'s slot');
  assert.deepEqual(log.find((x) => x[0] === 'accountAt'), ['accountAt', addr(7), 102, 'tip']);
  // At or below the finalized block: its header from blocks1.
  ready = { ...ready, block: 99, blockHash: hash(99) };
  assert.deepEqual(await c.balance(addr(7)), { block: 99, blockHash: hash(99), timestamp: 1099, behind: 900 * 12 - 1099, head: false, account: { nonce: 4n, balance: 5n, contract: false, storageRoot: hash(0), codeHash: EMPTY_CODE_HASH }, owner: addr(0x51) });
  assert.notEqual(log.filter((x) => x[0] === 'accountAt').at(-1)[3], 'tip', 'blocks1\'s header, not a tip');
  // A version not there, or no ready record: the base.
  ready = { ...ready, block: 101, blockHash: hash(101) };
  assert.equal((await c.balance(addr(7))).block, 90);
  ready = null;
  assert.equal((await c.balance(addr(7))).block, 90);
  // No ready record: not asked again for a minute.
  const asked = log.filter((x) => x[0] === 'ready').length;
  assert.equal((await c.balance(addr(7))).block, 90);
  assert.equal(log.filter((x) => x[0] === 'ready').length, asked, 'no ready read within the minute');
  clock += 61;
  // A ready record above the head (the head publisher behind): the head's block.
  ready = { slot: 897, block: 110, blockHash: hash(110), stateRoot: hash(0) };
  assert.equal((await c.balance(addr(7))).block, 103);
  // A head walk that fails, or a ready record that does not decode: the base, as without
  // a follower.
  ready = { slot: 897, block: 102, blockHash: hash(102), stateRoot: hash(0) };
  const tips = r.Blocks1.prototype.tips;
  r.Blocks1.prototype.tips = async () => { throw Object.assign(new Error('a tip that does not verify'), { name: 'VerifyError' }); };
  assert.equal((await c.balance(addr(7))).block, 90);
  r.Blocks1.prototype.tips = tips;
  r.State1.prototype.ready = async () => { throw new Error('not a ready record'); };
  assert.equal((await c.balance(addr(7))).block, 90);
  // A part of a base never has versions: no ready record is read.
  let partRead = false;
  r.State1.prototype.ready = async () => { partRead = true; return null; };
  const part = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee), state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: 0 }] }, trust: t, readers: r });
  assert.equal((await part.balance(addr(7))).block, 90);
  assert.equal(partRead, false);
});

test('balance: versions of another follower, and of one that is behind', async () => {
  const log = [];
  const r = readers({ log });
  // Per owner: the slots with a ready record, and the block of each (slot - 800).
  const newest = { [addr(0x51)]: 0, [addr(0x61)]: 0, [addr(0x62)]: 0 };
  const broken = new Set();
  const bad = {};
  const gap = new Set();
  let reads = 0;
  let probes = 0;
  r.State1 = class {
    constructor(e2s, src, { owner }) { this.owner = owner; }
    close() {}
    async origin() {
      if (this.owner !== addr(0x51)) probes++;
      if (!newest[this.owner] && this.owner !== addr(0x51)) throw Object.assign(new Error('not there'), { name: 'Missing' });
      return { block: 90, blockHash: hash(90) };
    }
    async base() { return { block: 90, blockHash: hash(90), cut: 'test' }; }
    covers() { return true; }
    async ready(slot, back = 8) {
      reads++;
      if (broken.has(this.owner)) throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' });
      // Slot 10004 was missed.
      for (let s = slot; s >= slot - back; s--) if (s <= newest[this.owner] && s !== 10004 && !gap.has(s)) return { slot: s, block: s - 9905 };
      return null;
    }
    async accountAt(a, h) {
      if (bad[this.owner]) throw Object.assign(new Error('a wrong record'), { name: bad[this.owner] });
      return { block: h.number, blockHash: hash(h.number), account: { nonce: 4n, balance: 5n, storageRoot: hash(0), codeHash: EMPTY_CODE_HASH } };
    }
    async account() { return { block: 90, blockHash: hash(90), account: null }; }
  };
  let slot = 10008;
  r.head = async () => ({ signatureSlot: slot, attestedSlot: slot - 1, blockNumber: 103, blockHash: hash(103), participants: 470 });
  r.Blocks1.prototype.tips = async () => ({ headers: [103, 102, 101].map((n) => header(n)), reaches: true });
  const t = trust();
  t.synced.client = {};
  let clock = 1000;
  const cfg = { ...config, owners: { ...config.owners, head: addr(0xee), state1: addr(0x51) }, state1Sources: [{ owner: addr(0x51), nibble: null }], state1Versions: [addr(0x61), addr(0x62)] };
  const read = async (n) => {
    Object.assign(newest, n);
    clock += 700;
    const c = new Chain({ e2s, src: {}, config: cfg, trust: t, readers: r, now: () => clock });
    const { block, owner } = await c.balance(addr(7));
    return [block, owner];
  };
  const [own, one, two] = [addr(0x51), addr(0x61), addr(0x62)];
  assert.deepEqual(await read({ [own]: 10007, [one]: 10008 }), [102, own], 'the base\'s own follower is near the head');
  assert.equal(probes, 0, 'no other is asked then');
  assert.deepEqual(await read({ [own]: 0, [one]: 10006 }), [101, one], 'another one');
  assert.deepEqual(await read({ [one]: 0, [two]: 10006 }), [101, two], 'the node has the second');
  broken.add(own);
  assert.deepEqual(await read({}), [101, two], 'one that cannot be read');
  broken.clear();
  // Behind: every distance is found to the slot, and the least far behind is taken.
  for (const behind of [9, 16, 17, 100, 1023, 7199, 7200]) {
    slot = 10003 + behind;
    assert.deepEqual(await read({ [own]: 9999, [one]: 10003, [two]: 9000 }), [98, one], `${behind} slots behind`);
  }
  slot = 10003 + 7300;
  assert.deepEqual(await read({}), [90, own], 'more than a day behind: the base');
  // A version that is not there, or another follower's that does not verify: the next one.
  slot = 10103;
  bad[one] = 'VerifyError';
  assert.deepEqual(await read({ [own]: 9999, [two]: 9998 }), [94, own], 'the next behind');
  bad[own] = 'Missing';
  assert.deepEqual(await read({}), [93, two]);
  bad[own] = 'VerifyError';
  await assert.rejects(read({ [one]: 0, [two]: 0 }), { name: 'VerifyError' }, 'the base\'s own is not hidden');
  delete bad[own];
  delete bad[one];
  assert.deepEqual(await read({ [own]: 0, [one]: 9995 }), [90, own], 'not newer than the base');
  // One read that fails does not lose what was found.
  const answers = r.State1.prototype.ready;
  r.State1.prototype.ready = async function (s, back) {
    if (s < 10103 && back === undefined) throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' });
    return answers.call(this, s, back);
  };
  assert.deepEqual(await read({ [own]: 10003, [one]: 0 }), [70, own], 'as found at 128 slots');
  // Nor does one at a nearer distance (64 slots) make what is there look older.
  r.State1.prototype.ready = async function (s, back) {
    if (s === 10103 - 64) throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' });
    return answers.call(this, s, back);
  };
  assert.deepEqual(await read({ [own]: 10050, [one]: 0 }), [103, own], 'not above the head');
  assert.deepEqual(await read({ [own]: 10003 - 1 }), [97, own], 'nearer than 128 slots');
  r.State1.prototype.ready = answers;
  // The base's own follower cannot be read: the next answers, and without one the base.
  bad[own] = 'NodeError';
  assert.deepEqual(await read({ [own]: 10002, [one]: 10001 }), [96, one]);
  assert.deepEqual(await read({ [one]: 0 }), [90, own]);
  delete bad[own];
  // A tip that cannot be read: at the finalized block.
  slot = 10008;
  const { tips } = r.Blocks1.prototype;
  assert.deepEqual(await read({ [own]: 10008 }), [103, own]);
  r.Blocks1.prototype.tips = async () => { throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' }); };
  assert.deepEqual(await read({}), [100, own]);
  r.Blocks1.prototype.tips = tips;
  // Without a head: from the newest finalized block, whose slot its time gives (1100 / 12).
  const head = r.head;
  r.head = async () => null;
  assert.deepEqual(await read({ [own]: 0, [one]: 0, [two]: 0 }), [90, own], 'and no versions');
  // The same where the head cannot be read.
  r.head = async () => { throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' }); };
  const ready = r.State1.prototype.ready;
  r.State1.prototype.ready = async function (s) { return this.owner === one && s <= 91 && s + 8 >= 85 ? { slot: 85, block: 97 } : null; };
  assert.deepEqual(await read({ [one]: 1 }), [97, one], 'a head that cannot be read');
  r.head = async () => null;
  r.State1.prototype.ready = async function (s) { return this.owner === one && s <= 91 && s + 8 >= 85 ? { slot: 85, block: 97 } : null; };
  assert.deepEqual(await read({ [one]: 1 }), [97, one], 'the finalized block\'s slot is asked');
  r.State1.prototype.ready = ready;
  r.head = head;
  Object.assign(newest, { [own]: 9999, [one]: 10003, [two]: 9000 });
  // Found once, it is not searched again for a minute.
  slot = 10103;
  const c = new Chain({ e2s, src: {}, config: cfg, trust: t, readers: r, now: () => clock });
  await c.balance(addr(7));
  reads = 0;
  assert.equal((await c.balance(addr(8))).block, 98);
  assert.ok(reads <= 3, `${reads} reads`);
  // Later it goes on from there: one read more for each source while nothing follows.
  const later = async (n, seconds = 61) => {
    clock += seconds;
    Object.assign(newest, n);
    reads = 0;
    return (await c.balance(addr(7))).block;
  };
  assert.equal(await later({}), 98);
  assert.equal(reads, 6);
  assert.equal(await later({ [one]: 10006 }), 101, 'a few slots on');
  assert.equal(await later({ [one]: 0 }), 101, 'nothing follows: what was found stands');
  // One slot that cannot be read right after it: searched from the start.
  const whole = r.State1.prototype.ready;
  r.State1.prototype.ready = async function (s, back) {
    if (s === 10006 + 9) throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' });
    return whole.call(this, s, back);
  };
  assert.equal(await later({ [one]: 10050 }), 103);
  r.State1.prototype.ready = whole;
  // Nothing can be read for a while: what was found stands.
  assert.equal(await later({ [one]: 10006 }, 700), 101);
  broken.add(one);
  assert.equal(await later({}), 101);
  broken.clear();
  // Near the head by now, but the read near the head failed: what follows is not lost.
  assert.equal(await later({ [own]: 0, [one]: 9993, [two]: 0 }, 700), 90);
  slot = 10010;
  assert.equal(await later({ [one]: 9998 }), 93);
  r.State1.prototype.ready = async function (s, back) {
    if (s === 10010) throw Object.assign(new Error('HTTP 502'), { name: 'NodeError' });
    return whole.call(this, s, back);
  };
  assert.equal(await later({ [one]: 10005 }), 100);
  r.State1.prototype.ready = whole;
  slot = 10103;
  // Many slots on, and past a gap of nine slots only when it begins anew after ten minutes.
  assert.equal(await later({ [own]: 0, [one]: 9996, [two]: 0 }, 700), 91);
  assert.equal(await later({ [one]: 10007 }), 102);
  assert.equal(await later({ [one]: 9996 }, 700), 91);
  for (let s = 9997; s <= 10005; s++) gap.add(s);
  assert.equal(await later({ [one]: 10007 }), 91);
  assert.equal(await later({}, 700), 102);
  gap.clear();
  // One failed read near the head is not remembered for long: asked again after 10 s.
  Object.assign(newest, { [own]: 10103, [one]: 0, [two]: 0 });
  clock += 700;
  const d = new Chain({ e2s, src: {}, config: cfg, trust: t, readers: r, now: () => clock });
  broken.add(own);
  assert.equal((await d.balance(addr(7))).block, 90);
  broken.clear();
  clock += 11;
  assert.equal((await d.balance(addr(7))).block, 103);
});

test('balance: a list of bases, the first the node has that holds the address', async () => {
  const log = [];
  const r = readers({ log });
  // The whole base 0x52 is on the node when `whole` says so; the part 0x51 (nibble 0)
  // holds the addresses below 0x8.
  let whole = 'there';
  let missingAccount = false;
  let badAccount = false;
  let clock = 1000;
  r.State1 = class {
    constructor(e2s, src, { owner, nibble }) {
      this.src = src;
      this.owner = owner;
      this.nibble = nibble;
      log.push(['state1', owner, nibble]);
    }
    close() {}
    async origin() {
      log.push(['origin', this.owner]);
      if (this.owner === addr(0x52) && (whole !== 'there' || this.src?.node === 'without')) throw Object.assign(new Error('not there'), { name: whole === 'there' ? 'Missing' : whole });
      return { block: 90, blockHash: hash(90) };
    }
    async base() { return { block: 90, blockHash: hash(90), cut: 'test' }; }
    covers(a) { return this.nibble === null || Number(BigInt(a)) < 8; }
    async account(a) {
      log.push(['account', this.owner, a]);
      if (this.owner === addr(0x52) && missingAccount) throw Object.assign(new Error('not there'), { name: 'Missing' });
      if (this.owner === addr(0x52) && badAccount) throw Object.assign(new Error('a wrong record'), { name: 'VerifyError' });
      return { block: 90, blockHash: hash(90), account: { nonce: 1n, balance: 2n, storageRoot: hash(0), codeHash: EMPTY_CODE_HASH } };
    }
  };
  const sources = [{ owner: addr(0x52), nibble: null }, { owner: addr(0x51), nibble: 0 }];
  const cfg = { ...config, owners: { ...config.owners, state1: addr(0x52) }, state1Sources: sources };
  const origins = () => log.filter((x) => x[0] === 'origin' && x[1] === addr(0x52)).length;
  // The node has the whole base: every address is read from it.
  let c = new Chain({ e2s, src: {}, config: cfg, trust: trust(), readers: r, now: () => clock });
  assert.equal(origins(), 1, 'asked at once');
  // While that probe is under way, an address a later base holds is read from that base,
  // not held up; one only the whole base holds waits for it.
  const early = [c.balance(addr(7)), c.balance(addr(0xf))];
  assert.equal((await early[0]).owner, addr(0x51), 'not held up by the probe');
  assert.equal((await early[1]).owner, addr(0x52), 'waits for it');
  // Passed over, and the later base fails: the passed-over base answers.
  const failing = new Chain({ e2s, src: {}, config: cfg, trust: trust(), readers: r, now: () => clock });
  const partAccount = r.State1.prototype.account;
  r.State1.prototype.account = async function (a) {
    if (this.owner === addr(0x51)) throw Object.assign(new Error('a node error'), { name: 'NodeError' });
    return partAccount.call(this, a);
  };
  try {
    assert.equal((await failing.balance(addr(7))).owner, addr(0x52));
  } finally {
    r.State1.prototype.account = partAccount;
  }
  await new Promise((r) => setTimeout(r, 0));
  assert.equal((await c.balance(addr(7))).owner, addr(0x52));
  assert.equal((await c.balance(addr(0xf))).owner, addr(0x52));
  // A node without it (mainnet Swarm): the part, for an address it holds; outside for the
  // rest. The miss is asked once, at the start.
  whole = 'Missing';
  log.length = 0;
  c = new Chain({ e2s, src: {}, config: cfg, trust: trust(), readers: r, now: () => clock });
  const b = await c.balance(addr(7));
  assert.deepEqual([b.owner, b.account.balance], [addr(0x51), 2n]);
  assert.deepEqual(await c.balance(addr(0xf)), { block: 90, blockHash: hash(90), outside: true, owner: addr(0x51) });
  await c.balance(addr(3));
  assert.equal(origins(), 1, 'a base not there is remembered');
  assert.equal(log.filter((x) => x[0] === 'account' && x[1] === addr(0x52)).length, 0);
  // Asked again after 10 minutes (a node that was still connecting), in the background: the
  // page that asks goes on without it, the next one reads it.
  clock += 601;
  whole = 'there';
  assert.equal((await c.balance(addr(3))).owner, addr(0x51));
  assert.equal(origins(), 2, 'asked again');
  await new Promise((r) => setTimeout(r, 0));
  assert.equal((await c.balance(addr(3))).owner, addr(0x52));
  // A probe that failed otherwise (a timeout, a gateway's 502): the base is left out for a
  // minute, then asked again in the background.
  whole = 'Error';
  log.length = 0;
  c = new Chain({ e2s, src: {}, config: cfg, trust: trust(), readers: r, now: () => clock });
  assert.equal((await c.balance(addr(7))).owner, addr(0x51));
  assert.match((await c.balance(addr(0xf)).catch((e) => e)).message, /did not answer whether it has state1 base/, 'not known: never "outside"');
  // Failing so again: not there, its addresses outside.
  clock += 61;
  await c.balance(addr(7));
  await new Promise((r) => setTimeout(r, 0));
  assert.equal((await c.balance(addr(0xf))).outside, true, 'a node that keeps failing so');
  whole = 'there';
  assert.equal((await c.balance(addr(7))).owner, addr(0x51), 'not asked within the minute');
  clock += 61;
  assert.equal((await c.balance(addr(7))).owner, addr(0x51));
  await new Promise((r) => setTimeout(r, 0));
  assert.equal((await c.balance(addr(7))).owner, addr(0x52), 'asked again');
  // Its origin there, a record of it not (an upload under way): the next base answers for
  // an address it holds, and the error stands for one it does not.
  missingAccount = true;
  assert.equal((await c.balance(addr(7))).owner, addr(0x51));
  assert.equal((await c.balance(addr(0xf)).catch((e) => e)).name, 'Missing');
  missingAccount = false;
  assert.equal((await c.balance(addr(7))).owner, addr(0x52), 'the base is read again');
  // A record that does not verify: handed on for an address the next base holds, thrown for
  // one only this base holds.
  badAccount = true;
  assert.equal((await c.balance(addr(7))).owner, addr(0x51));
  assert.equal((await c.balance(addr(0xf)).catch((e) => e)).name, 'VerifyError');
  badAccount = false;
  // The node is asked past the cache (`uncached`): a cache that holds the whole base's
  // origin from another node does not answer for this one.
  const behind = new Chain({ e2s, src: { node: 'with', uncached: { node: 'without' } }, config: cfg, trust: trust(), readers: r, now: () => clock });
  assert.equal((await behind.balance(addr(7))).owner, addr(0x51));
  assert.equal(await behind.wholeBase(), null);
  // A source replaced during the read: read again with the new bases, at most three times.
  let swaps = 0;
  const swapping = new Chain({ e2s, src: {}, config: cfg, trust: trust(), readers: r, now: () => clock });
  await swapping.wholeBase();
  const account0 = r.State1.prototype.account;
  r.State1.prototype.account = async function (a) {
    if (swaps-- > 0) swapping.setSource({});
    return account0.call(this, a);
  };
  try {
    swaps = 1;
    assert.equal((await swapping.balance(addr(0xf))).account.balance, 2n, 'read again once');
    swaps = 5;
    assert.equal((await swapping.balance(addr(0xf)).catch((e) => e)).name, 'Swapped', 'no answer of an old source after three reads');
    missingAccount = true;
    swaps = 5;
    assert.equal((await swapping.balance(addr(0xf)).catch((e) => e)).name, 'Swapped', 'no error of an old source either');
    missingAccount = false;
  } finally {
    r.State1.prototype.account = account0;
  }
  // wholeBase: the first whole base the node has.
  assert.equal((await c.wholeBase()).owner, addr(0x52));
  // A new source asks again, at once.
  const asked = origins();
  c.setSource({ n: 2 });
  assert.equal(origins(), asked + 1);
});

test('an address row reads its block\'s receipts only when its roles need them', async () => {
  const log = [];
  const r = readers({ log });
  delete r.Addr1.prototype.verify; // detectRoles: the roles a block's fields show
  const receipts0 = r.Blocks1.prototype.receipts;
  r.Blocks1.prototype.receipts = async function (h, b) {
    log.push(['receipts', h.number]);
    return receipts0.call(this, h, b);
  };
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: r });
  const got = (n) => log.filter((x) => x[0] === 'receipts' && x[1] === n).length;
  // A sender's row: the body shows it.
  const v = await c.verifyEntry(addr(1), { block: 70, slot: 1, roles: 0x01 });
  assert.equal(v.verifiedRoles, 0x01);
  assert.equal(v.txHash, txHash(70, 0));
  assert.equal(got(70), 0);
  // A block's fee recipient: the header shows it.
  assert.equal((await c.verifyEntry(addr(0xfee), { block: 71, slot: 0, roles: 0x40 })).verifiedRoles, 0x40);
  assert.equal(got(71), 0);
  // The created contract (`TO` of a creation) is in the receipt; so are the logs.
  assert.equal((await c.verifyEntry(addr(9), { block: 70, slot: 2, roles: 0x02 })).verifiedRoles, 0x02);
  assert.equal(got(70), 1);
  await c.verifyEntry(addr(2), { block: 72, slot: 1, roles: 0x04 });
  assert.equal(got(72), 1);
  // The block page needs them; read once for a block that has them.
  await c.block(70);
  await c.block(71);
  assert.equal(got(70), 1);
  assert.equal(got(71), 1);
  assert.equal((await c.block(71)).transactions[0].status, true);
  assert.equal(needsReceipts({ slot: 3, roles: 0x04 }, body(1)), false, 'no such transaction: nothing to read');
});

test('with addr1\'s verify: receipts only for EMITTER or TOPIC, or when it could not decide', async () => {
  const log = [];
  const r = readers({ log });
  const receipts0 = r.Blocks1.prototype.receipts;
  r.Blocks1.prototype.receipts = async function (h, b) {
    log.push(['receipts', h.number]);
    return receipts0.call(this, h, b);
  };
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: r });
  const got = (n) => log.filter((x) => x[0] === 'receipts' && x[1] === n).length;
  assert.equal((await c.verifyEntry(addr(1), { block: 70, slot: 1, roles: 0x01 })).verifiedRoles, 0x01);
  assert.equal(got(70), 0, 'a sender\'s row reads no receipts');
  await c.verifyEntry(addr(1), { block: 71, slot: 1, roles: 0x04 });
  assert.equal(got(71), 1, 'EMITTER: given at once');
  assert.equal(log.filter((x) => x[0] === 'verify' && x[1] === 71).length, 1, 'in one call');
  await c.verifyEntry(addr(9), { block: 73, slot: 2, roles: 0x02 });
  assert.equal(got(73), 1, 'TO of a creation: given at once');
  const v = await c.verifyEntry(addr(1), { block: 72, slot: 1, roles: 0x11 });
  assert.equal(got(72), 1, 'WORD undecided without them: asked again with them');
  assert.equal(v.undecided, 0);
  assert.equal(log.filter((x) => x[0] === 'verify' && x[1] === 72).length, 2);
});

test('rows of one block share its read', async () => {
  const log = [];
  const c = new Chain({ e2s, src: {}, config, trust: trust(), readers: readers({ log }) });
  const [a, b] = await Promise.all([c.block(95), c.block(95), c.block(95)]);
  assert.equal(a.header.number, 95);
  assert.equal(b.header.number, 95);
  assert.equal(log.filter((x) => x[0] === 'header' && x[1] === 95).length, 1, 'one read');
});

test('head blocks: a light client replaced during the read is asked once more', async () => {
  const r = readers({});
  const top = { signatureSlot: 900, attestedSlot: 899, blockNumber: 103, blockHash: hash(103), participants: 470 };
  r.Blocks1.prototype.tips = async () => ({ headers: [header(103)], reaches: true });
  const t = trust();
  const first = {};
  const second = {};
  t.synced.client = first;
  const asked = [];
  r.head = async (e2s, src, client) => {
    asked.push(client);
    if (client === first) {
      t.synced.client = second; // dropped under the read: its checks fail, no head
      return null;
    }
    return top;
  };
  const c = new Chain({ e2s, src: {}, config: { ...config, owners: { ...config.owners, head: addr(0xee) } }, trust: t, readers: r });
  const out = await c.headBlocks(1);
  assert.equal(out.top.blockNumber, 103);
  assert.deepEqual(asked, [first, second]);
});

test('tip headers are kept by hash between walks', async () => {
  const asked = [];
  const reader = {
    async tip(h) {
      asked.push(h);
      return { hash: h, number: 1 };
    },
    async tips(top, count) {
      const out = [];
      for (let i = 0; i < count; i++) out.push(await this.tip(`0x${(top + i).toString(16)}`));
      return out;
    },
  };
  keepTips(reader, 3);
  await reader.tips(1, 2);
  await reader.tips(1, 3);
  assert.deepEqual(asked, ['0x1', '0x2', '0x3'], 'a refresh reads the new ones only');
  await reader.tips(5, 1);
  await reader.tips(1, 1);
  assert.deepEqual(asked.slice(3), ['0x5', '0x1'], 'the oldest dropped past the bound');
});

test('a user checkpoint: which failures are its own', () => {
  const err = (name, message) => Object.assign(new Error(message), { name });
  const root = `0x${'ab'.repeat(32)}`;
  // The module's and lc1.mjs's messages (crates/verify/src/lc1/verify.rs, crates/wasm/js/lc1.mjs).
  assert.ok(anchorBroken(err('VerifyError', `the bootstrap is for block ${root}, not 0x${'11'.repeat(32)}`)));
  assert.ok(anchorBroken(err('VerifyError', `the bootstrap of ${root} does not verify: InvalidBranch`)));
  assert.ok(anchorBroken(err('Error', 'the bootstrap of period 1928 is for a block in period 1929')));
  assert.ok(anchorBroken(err('Stale', 'the anchor of period 1900 is older than 13 periods')));
  // The node's moment: neither removed nor refused.
  assert.ok(!anchorBroken(err('VerifyError', 'the file of lc1 bootstrap:1929 is not the file 0x12')));
  assert.ok(!anchorRefused(err('Missing', 'the root chunk of the file of lc1 bootstrap:1929 (0x12) is not there')));
  // Not there at all: not kept, never removed.
  assert.ok(anchorRefused(err('Missing', 'lc1 bootstrap:1928 is not there')));
  assert.ok(!anchorBroken(err('Missing', 'lc1 bootstrap:1928 is not there')));
});

test('newestState and stateAt: all state of an app at one newer version, or an error, never the base\'s', async () => {
  const { Rpc } = await import('../src/rpc.mjs');
  const log = [];
  const r = readers({ log });
  const [own, other] = [addr(0x51), addr(0x61)];
  const SLOT = hash(3);
  const contract = { nonce: 1n, balance: 5n, storageRoot: hash(5), codeHash: hash(6) };
  let ready = { [own]: 99, [other]: 98 };
  const fails = {};
  let baseCode = new Uint8Array([1]);
  const bare = new Set(); // contracts without storage
  const missing = new Set(); // blocks
  const fail = (name, where) => Object.assign(new Error(`${where}: not there`), { name });
  r.State1 = class {
    constructor(e2s, src, { owner }) { this.owner = owner; }
    close() {}
    covers() { return true; }
    async origin() { return { block: 90, blockHash: hash(90) }; }
    async base() { return { block: 90, blockHash: hash(90), cut: 'test' }; }
    async ready(slot) { log.push(['ready', slot]); return ready[this.owner] ? { slot, block: ready[this.owner] } : null; }
    #read(where, h, value) {
      log.push([where, this.owner, h.number]);
      if (fails[this.owner]) throw fail(fails[this.owner], where);
      return { block: h.number, blockHash: h.hash, ...value };
    }
    async account(a, h) { return this.#read('account', h, { account: { ...contract, balance: 1n } }); }
    async storage(a, slots, h) { return { block: h.number, account: contract, slots: new Map(slots.map((s) => [s, 7n])) }; }
    async code(a, h) { return { block: h.number, account: contract, code: baseCode }; }
    async accountAt(a, h) { return this.#read('accountAt', h, { account: contract }); }
    async codeAt(a, h) { return this.#read('codeAt', h, { account: contract, code: new Uint8Array([2]) }); }
    async storageAt(a, slots, h) {
      if (a === addr(9)) return this.#read('storageAt', h, { account: null });
      if (missing.has(h.number)) throw fail('Missing', 'storageAt');
      if (bare.has(a)) return { block: h.number, account: { ...contract, storageRoot: '0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421' }, slots: new Map() };
      if (slots.includes(SLOT) && h.number > 90) throw fail('Missing', 'storageAt');
      return this.#read('storageAt', h, { account: contract, slots: new Map(slots.map((s) => [s, 8n])) });
    }
  };
  r.loadEvm = async () => ({
    world: (h) => ({
      async call(to, data, read) {
        const got = await read({ accounts: [], slots: [{ address: to, slot: data === '0x03' ? SLOT : hash(1) }], code: [] });
        assert.equal(got.stateRoot, h.stateRoot);
        return { status: 'done', output: `0x0${got.slots[0].value}` };
      },
      close() {},
    }),
  });
  const cfg = { ...config, owners: { ...config.owners, state1: own }, state1Sources: [{ owner: own, nibble: null }], state1Versions: [other] };
  const make = () => {
    const c = new Chain({ e2s, src: {}, config: cfg, trust: trust(), readers: r, now: () => 1000 });
    // The index covers less than the light client verified.
    c.newestLogBlock = async () => ({ block: 97, blockHash: hash(97), timestamp: 1097 });
    return c;
  };
  const probes = [addr(9), addr(7)];
  let c = make();
  const found = await c.newestState(probes);
  assert.deepEqual([found.block, found.blockHash, found.timestamp, found.follower, found.atBase], [97, hash(97), 1097, own, null], 'no newer than the index');
  // Without `stateAt` nothing changes.
  const to = addr(7);
  assert.deepEqual([(await c.baseBlock()).block, (await c.call({ to, data: '0x01' })).output], [90, '0x07']);

  c.stateAt = found;
  const rpc = new Rpc();
  const ask = (method, ...params) => rpc.request(c, method, params);
  assert.equal((await c.baseBlock()).block, 97);
  assert.equal((await c.baseBlock()).firstBlock, (await make().baseBlock()).firstBlock);
  assert.deepEqual(await ask('eth_blockNumber'), { result: '0x61' });
  assert.deepEqual(await ask('eth_call', { to, data: '0x01' }, 'latest'), { result: '0x08' });
  assert.deepEqual(await ask('eth_call', { to, data: '0x01' }, '0x61'), { result: '0x08' });
  assert.equal((await ask('eth_call', { to, data: '0x01' }, '0x5a')).error.code, -32001, 'another block, though the base\'s');
  assert.deepEqual(await ask('eth_getBalance', to, 'latest'), { result: '0x5' });
  assert.deepEqual(await ask('eth_getCode', to, 'latest'), { result: '0x01' }, 'the base has it: it cannot change');
  for (const lacks of [new Uint8Array(), null, new Uint8Array([0xef, 0x01, 0x00, 9])]) {
    baseCode = lacks;
    assert.deepEqual(await ask('eth_getCode', to, 'latest'), { result: '0x02' }, 'none then, or a delegation, which can change');
  }
  const asked = log.filter(([what]) => what === 'storageAt').length;
  assert.deepEqual(await ask('eth_getStorageAt', to, '0x1', 'latest'), { result: hash(8) });
  assert.equal(log.filter(([what]) => what === 'storageAt').length, asked, 'proved once');
  assert.deepEqual(await ask('eth_getStorageAt', to, '0x1', 'latest'), { result: hash(8) });
  assert.equal((await c.call({ to, data: '0x01' }, { atBase: true })).output, '0x07', 'asked for the base');

  // A slot that changed after the base and whose records are not there: missing, not the base's 7.
  for (const answer of [await ask('eth_call', { to, data: '0x03' }, 'latest'), await ask('eth_getStorageAt', to, '0x3', 'latest')]) {
    assert.deepEqual([answer.result, answer.error.code, answer.error.data.name], [undefined, -32001, 'Missing']);
  }
  // Also when its block is another one.
  // The catalog names another owner by now: the settled follower is still read, and proved.
  c.stateAt = { ...found, follower: addr(0x77) };
  assert.deepEqual(await ask('eth_call', { to, data: '0x01' }, 'latest'), { result: '0x08' });
  assert.ok(log.some(([what, owner]) => what === 'storageAt' && owner === addr(0x77)));
  fails[addr(0x77)] = 'Missing';
  assert.equal((await ask('eth_getBalance', to, 'latest')).error.data.name, 'Missing', 'never the base\'s');
  c.stateAt = { ...found, blockHash: hash(1) };
  assert.equal((await ask('eth_getBalance', to, 'latest')).error.data.name, 'VerifyError');

  // One that cannot be used: the next one, or why there is none.
  fails[own] = 'NoStorage';
  c = make();
  assert.equal((await c.newestState(probes)).follower, other);
  fails[other] = 'Missing';
  assert.deepEqual((await make().newestState(probes)).atBase, { name: 'Missing', message: 'storageAt: not there' });
  delete fails[own];
  delete fails[other];
  assert.equal((await make().newestState([addr(9)])).atBase.message, 'no contract with storage to read at block 97');
  ready = { [own]: 90 };
  assert.equal((await make().newestState(probes)).atBase.name, 'NoVersion', 'not newer than the base');
  // A probe without storage says nothing of a follower that publishes accounts only.
  ready = { [own]: 99 };
  bare.add(addr(8));
  assert.equal((await make().newestState([addr(8)])).atBase.message, 'no contract with storage to read at block 97');
  assert.equal((await make().newestState([addr(8), to])).block, 97);

  // Settled anew: reads answer where they did until it is found, and when it fails.
  c = make();
  assert.equal((await c.settleState(probes)).atBase, null);
  const settled = c.stateAt;
  const { base } = r.State1.prototype;
  r.State1.prototype.base = async () => { throw fail('NodeError', 'base'); };
  await assert.rejects(c.settleState(probes), { name: 'NodeError' });
  assert.equal(c.stateAt, settled);
  let during;
  r.State1.prototype.base = async function () {
    during = await c.baseBlock();
    return base.call(this);
  };
  assert.deepEqual([(await c.settleState()).block, during.block, c.stateAt], [90, 97, null], 'asked for the base');
  r.State1.prototype.base = base;

  // It moves to a newer block only: a failed read, a follower further behind or one that the
  // catalog no longer names leave it where it is.
  const settle = async (chain) => {
    const { block, atBase, kept } = await chain.settleState(probes);
    return [block, chain.stateAt?.follower ?? null, atBase?.name ?? null, kept?.name ?? null];
  };
  ready = { [own]: 97, [other]: 95 };
  c = make();
  assert.deepEqual(await settle(c), [97, own, null, null]);
  assert.deepEqual(await settle(c), [97, own, null, 'NoVersion']);
  const index = c.newestLogBlock;
  c.newestLogBlock = async () => { throw fail('NodeError', 'index'); };
  assert.deepEqual(await settle(c), [97, own, null, 'NodeError']);
  c.newestLogBlock = index;
  ready = { [other]: 95 };
  let next = make();
  next.stateAt = c.stateAt;
  assert.deepEqual(await settle(next), [97, own, null, 'NoVersion'], 'not back to 95');
  next = make();
  next.stateAt = { ...c.stateAt, block: 95, blockHash: hash(95), follower: addr(0x78) };
  ready = { [own]: 97 };
  assert.deepEqual(await settle(next), [97, own, null, null], 'on to a newer one');
  // Two at a time: the last one asked for holds.
  c = make();
  const both = await Promise.all([c.settleState(probes), c.settleState()]);
  assert.deepEqual([both.map((x) => [x.block, x.atBase?.name]), c.stateAt], [[[90, 'Asked'], [90, 'Asked']], null]);
  // The base does not wait for a search that hangs.
  c.newestLogBlock = () => new Promise(() => {});
  c.settleState(probes);
  assert.equal((await c.settleState()).block, 90);
  // The last call holds: over searches that wait, and one that runs again on a new chain.
  c = make();
  await Promise.all([c.settleState(probes), c.settleState(probes), c.settleState()]);
  assert.equal(c.stateAt, null);
  next = make();
  next.calls = c.calls;
  assert.deepEqual([(await next.settleState(probes, undefined, 1)).block, next.stateAt], [90, null]);
  assert.equal((await next.settleState(probes)).block, 97);
  // A request for the base that fails lets no older search overwrite a newer one.
  c = make();
  let end;
  c.newestLogBlock = () => new Promise((resolve) => { end = () => resolve({ block: 95, blockHash: hash(95), timestamp: 1095 }); });
  const slow = c.settleState(probes);
  while (!end) await new Promise((resolve) => setImmediate(resolve));
  r.State1.prototype.base = async () => { throw fail('NodeError', 'base'); };
  await assert.rejects(c.settleState(), { name: 'NodeError' });
  r.State1.prototype.base = base;
  c.newestLogBlock = index;
  const later = await c.settleState(probes);
  end();
  assert.deepEqual([(await slow).block, later.block, c.stateAt.block], [97, 97, 97]);
  // A search that hangs holds up no later one, and one is compared with what an earlier call settled meanwhile.
  c = make();
  c.newestLogBlock = () => new Promise(() => {});
  c.settleState(probes);
  await c.settleState();
  c.newestLogBlock = index;
  assert.equal((await c.settleState(probes)).block, 97);
  c.newestLogBlock = () => new Promise((resolve) => { end = () => resolve({ block: 97, blockHash: hash(97), timestamp: 1097 }); });
  end = null;
  const [early, search] = [++c.calls.count, c.settleState(probes)];
  while (!end) await new Promise((resolve) => setImmediate(resolve));
  await c.settleState([], undefined, early);
  const first = end;
  c.newestLogBlock = index;
  first();
  assert.deepEqual([(await search).block, c.stateAt.block], [97, 97]);
  c = make();
  // One within reach of the head but older does not hide a newer one.
  c.stateAt = { block: 95, blockHash: hash(95), timestamp: 1095, follower: other };
  ready = { [own]: 92, [other]: 97 };
  assert.deepEqual(await settle(c), [97, other, null, null]);
  // The same block by another follower: only where the settled one's cannot be read, and
  // what was proved is not read again.
  ready = { [own]: 97, [other]: 97 };
  await c.accountAtBase(to, { slot: hash(4) });
  assert.deepEqual(await settle(c), [97, other, null, 'NoVersion']);
  const before = log.length;
  await c.accountAtBase(to, { slot: hash(4) });
  assert.deepEqual(log.slice(before).filter(([what]) => what === 'storageAt'), []);
  fails[other] = 'Missing';
  assert.deepEqual(await settle(c), [97, own, null, null]);
  delete fails[other];
  // Also after the node changed.
  c.stateAt = { ...c.stateAt, block: 95, blockHash: hash(95), timestamp: 1095 };
  await c.accountAtBase(to, { slot: hash(4) });
  c.setSource({});
  await c.accountAtBase(to, { slot: hash(4) });
  c.newestLogBlock = async () => ({ block: 96, blockHash: hash(96), timestamp: 1096 });
  ready = { [own]: 96 };
  missing.add(96);
  assert.deepEqual(await settle(c), [95, own, null, 'Missing']);
  const then = log.length;
  await c.accountAtBase(to, { slot: hash(4) });
  assert.deepEqual(log.slice(then).filter(([what]) => what === 'storageAt'), []);
  missing.clear();
  ready = { [own]: 97 };
  c = make();
  assert.equal((await c.settleState(probes, [])).block, 97, 'no slots named: the first');
  // Without a head the balance is the base's: never older than the state.
  const newest = await c.newestAccount(to);
  assert.deepEqual([newest.block, newest.since, newest.account.balance, newest.unchanged, newest.owner], [97, 97, 5n, true, own]);

  // Code of a base newer than the version: the contract may be younger than the version.
  c.stateAt = found;
  baseCode = new Uint8Array([1]);
  r.State1.prototype.base = async () => ({ block: 98, blockHash: hash(98), cut: 'test' });
  assert.deepEqual((await c.accountAtBase(to, { code: true })).code, new Uint8Array([2]));
  r.State1.prototype.base = base;

  // `unchanged` is since the block state reads answer at.
  assert.deepEqual([(await c.newestAccount(to)).since, (await make().newestAccount(to)).since], [97, 90]);
});

test('newestState asks at the index, which says nothing of the head', async () => {
  const r = readers();
  const own = addr(0x51);
  r.State1 = class {
    close() {}
    covers() { return true; }
    async origin() { return { block: 90, blockHash: hash(90) }; }
    async base() { return { block: 90, blockHash: hash(90), cut: 'test' }; }
    async ready(slot) { return slot >= 95 ? { slot, block: 99 } : null; }
    async account(a, h) { return { block: h.number, blockHash: h.hash, account: null }; }
    async accountAt(a, h) { return { block: h.number, blockHash: h.hash, account: null }; }
  };
  r.loadEvm = async () => ({});
  r.head = async () => ({ signatureSlot: 100, attestedSlot: 99, blockNumber: 100, blockHash: hash(100), participants: 470 });
  const cfg = { ...config, owners: { ...config.owners, head: addr(0xee), state1: own }, state1Sources: [{ owner: own, nibble: null }] };
  const t = trust();
  t.synced.client = {};
  const c = new Chain({ e2s: { ...e2s, chain: () => ({ genesisTime: 1000, secondsPerSlot: 1 }) }, src: {}, config: cfg, trust: t, readers: r, now: () => 1100 });
  c.newestLogBlock = async () => ({ block: 80, blockHash: hash(80), timestamp: 1080 });
  assert.equal((await c.newestState([addr(7)])).atBase.name, 'NoVersion');
  assert.equal((await c.balance(addr(7))).block, 99, 'the head\'s version is found all the same');
});
