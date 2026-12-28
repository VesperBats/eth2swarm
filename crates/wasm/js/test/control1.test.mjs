// control1.mjs in Node: the reader conformance vectors (testdata/control1-reader-vectors.txt,
// written by src/control1/vectors.rs) decoded by the module, and lookups and proofs on a
// made-up index and state the Rust tests keep current (crates/wasm/tests/control1-store.bin,
// `the_node_fixture_is_current` in src/control1/node_fixture.rs). Run after building the
// module, as lc1.test.mjs says.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { load, bytes, hex, VerifyError } from '../e2s.mjs';
import { Control1, KINDS, Missing, READ_BUDGET } from '../control1.mjs';
import { load as loadEvm } from '../evm.mjs';
import { searchSorted } from '../sliced.mjs';
import { NoStorage, State1 } from '../state1.mjs';

const repo = fileURLToPath(new URL('../../../../', import.meta.url));
const wasmPath = process.env.E2S_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm`;
const e2s = await load(readFileSync(wasmPath));
const call = (inputs, f) => e2s._json(e2s._call(inputs, f));

// ---- the conformance vectors ----

const vectors = { ids: [], heads: [], cases: [], safes: [], admins: [], answers: [] };
for (const line of readFileSync(`${repo}testdata/control1-reader-vectors.txt`, 'utf8').split('\n')) {
  if (!line || line.startsWith('#')) continue;
  const [what, ...f] = line.split(' ');
  const c = vectors.cases.at(-1);
  if (what === 'id') vectors.ids.push(f);
  else if (what === 'head') vectors.heads.push({ n: +f[0], payload: bytes(f[1]), parts: f[2] });
  else if (what === 'case') vectors.cases.push({ name: f[0], buckets: [], files: new Map(), found: [] });
  else if (what === 'part') c.part = { base: +f[0], level: +f[1], index: +f[2], payload: bytes(f[3]) };
  else if (what === 'bucket') c.buckets[+f[0]] = bytes(f[1]);
  else if (what === 'file') c.files.set('0x' + f[0], bytes(f[1]));
  else if (what === 'controller') c.found.push({ a: bytes(f[0], 20), form: f[1], want: f[2].split(',') });
  else if (what === 'absent') c.found.push({ a: bytes(f[0], 20), form: null, want: [] });
  else if (what === 'safe') vectors.safes.push(f);
  else if (what === 'adminSlot') [vectors.adminSlot] = f;
  else if (what === 'admin') vectors.admins.push(f);
  else if (what === 'answer') vectors.answers.push(f);
  else if (what === 'event') continue; // the publisher's rule: no reader decodes a log
  else throw new Error(`unknown line ${what}`);
}

test('identifiers and heads of the vectors', () => {
  const kinds = { origin: 0, head: 1 };
  for (const [name, want] of vectors.ids) {
    const p = name.split(':');
    let args;
    if (p[0] in kinds) args = [kinds[p[0]], BigInt(p[1] ?? 0), 0, 0, 0, 0];
    else {
      const slice = p[1] === 'slice';
      const rest = p.slice(slice ? 4 : 2);
      args = [rest.length ? 3 : 2, 0n, +p[0], slice ? +p[2] : 255, slice ? +p[3] : 0, +(rest[1] ?? 0)];
    }
    assert.equal(hex(e2s._call([], () => e2s.x.control1_identifier(1n, ...args))), `0x${want}`, name);
  }
  const origin = vectors.heads[0].payload;
  for (const { n, payload, parts } of vectors.heads) {
    const head = (k, p) => call([origin, p], (o, ol, q, ql) => e2s.x.control1_head(o, ol, BigInt(k), q, ql));
    const h = head(n, payload);
    assert.equal(h.slices.map((s) => s.join(':')).join(), parts);
    assert.equal(h.units, 400000 + n);
    assert.deepEqual(h.kinds, [{ kind: 1, rule: 1, name: 'safe-owner', known: true }]);
    assert.throws(() => head(n + 1, payload), VerifyError, 'an older head under a newer number');
  }
});

test('the vectors\' parts, bucket by bucket', async () => {
  for (const c of vectors.cases) {
    const { base, level, index, payload } = c.part;
    const slice = (l, i, b, a) => call([a, payload], (x, _, p, n) => e2s.x.control1_slice(l, i, BigInt(b), x, p, n));
    for (const { a, form, want } of c.found) {
      const s = slice(level, index, base, a);
      const hit = call([payload, a, c.buckets[s.bucket]], (sp, sn, x, _, p, n) => e2s.x.control1_records(sp, sn, x, p, n));
      let how = 'inline';
      let { records } = hit;
      const pagesOf = (ref) => {
        const f = c.files.get(ref);
        assert.equal(hex(e2s.fileReference(f)), ref);
        return Array.from({ length: Math.ceil(f.length / 4096) }, (_, i) => f.slice(4096 * i, 4096 * (i + 1)));
      };
      if (!records) {
        how = 'paged';
        const pages = pagesOf(hit.pagesRef);
        assert.equal(pages.length, hit.pages);
        records = await searchSorted(hit.pages, async (i) => {
          const p = call([a, pages[i]], (x, _, q, n) => e2s.x.control1_page(x, q, n));
          return { first: p.first, found: p.records };
        });
      }
      const got = [];
      for (const r of records) {
        if (r.entries) got.push(...r.entries);
        else {
          how += '+spilled';
          const pages = pagesOf(r.spill.ref);
          assert.equal(pages.length, r.spill.pages);
          pages.forEach((p, i) => {
            got.push(...call([p], (q, n) => e2s.x.control1_spill_page(BigInt(i), BigInt(r.count), q, n)));
          });
        }
      }
      assert.deepEqual(got.map((e) => `${e.contract.slice(2).toLowerCase()}:${e.kind}`), want, c.name);
      if (form) assert.equal(how, form, c.name);
    }
    const { a } = c.found[0];
    assert.throws(() => slice(level, index, base + 1, a), VerifyError);
    assert.throws(() => slice(level === 255 ? 0 : level, index + 1, base, a), VerifyError);
  }
});

test('what a Safe\'s slots say, as the vectors have it', () => {
  for (const [o, slot0, link, count, threshold, slot, want] of vectors.safes) {
    const a = bytes(o, 20);
    const slots = e2s._call([a], (p) => e2s.x.control1_safe_slots(p));
    assert.equal(hex(slots.slice(32, 64)), `0x${slot}`);
    const values = bytes(slot0 + link + count + threshold);
    const c = call([a, values], (p, _, v) => e2s.x.control1_safe_check(p, v));
    const says = c.result === 'controls' ? `owner:${c.version}` : c.reason === 'notOnList' ? `notOnList:${c.version}` : c.reason;
    assert.equal(says, want);
    if (c.result === 'controls') assert.deepEqual([c.owners, c.threshold], ['3', '2']);
  }
});

test('what an admin slot and an answer of owner() say, as the vectors have it', () => {
  assert.equal(hex(e2s._call([], () => e2s.x.control1_admin_slot())), `0x${vectors.adminSlot}`);
  assert.equal(hex(e2s._call([], () => e2s.x.control1_owner_call())), '0x8da5cb5b');
  const zero = '0'.repeat(40);
  const says = (c, by) => (c.result === 'controls' ? 'controls' : [c.reason, c[by]?.slice(2).toLowerCase()]);
  for (const [value, want] of vectors.admins) {
    const check = (a) => call([bytes(a, 20), bytes(value)], (x, _, v) => e2s.x.control1_admin_check(x, v));
    if (want === 'none') assert.deepEqual(says(check(zero), 'admin'), ['noAdmin', undefined]);
    else {
      assert.equal(says(check(want), 'admin'), 'controls');
      assert.deepEqual(says(check(zero), 'admin'), ['otherAdmin', want]);
    }
  }
  for (const [output, want] of vectors.answers) {
    const o = output === '-' ? new Uint8Array(0) : bytes(output);
    const check = (a) => call([bytes(a, 20), o], (x, _, v, n) => e2s.x.control1_owner_check(x, v, n));
    const other = '11'.repeat(20);
    if (want === 'none') assert.deepEqual(says(check(other), 'owner'), ['noAnswer', undefined]);
    else if (want === zero) assert.deepEqual(says(check(zero), 'owner'), ['noOwner', undefined], 'nobody is no owner');
    else {
      assert.equal(says(check(want), 'owner'), 'controls');
      assert.deepEqual(says(check(other), 'owner'), ['otherOwner', want]);
    }
  }
});

// ---- the made-up index ----

const fixture = new Uint8Array(readFileSync(`${repo}crates/wasm/tests/control1-store.bin`));
const view = new DataView(fixture.buffer, fixture.byteOffset);
const chunks = new Map();
let at = 4;
for (let k = view.getUint32(0, true); k > 0; k--) {
  const len = view.getUint32(at + 32, true);
  chunks.set(hex(fixture.slice(at, at + 32)), fixture.slice(at + 36, at + 36 + len));
  at += 36 + len;
}
const meta = JSON.parse(new TextDecoder().decode(fixture.slice(at + 4, at + 4 + view.getUint32(at, true))));

function source({ drop = [], tamper = [], seen = [] } = {}) {
  return {
    async chunk(address) {
      const a = hex(address);
      seen.push(a);
      if (drop.includes(a)) return null;
      const c = chunks.get(a)?.slice() ?? null;
      if (c && tamper.includes(a)) c[c.length - 1] ^= 1;
      return c;
    },
    async bytes() {
      throw new Error('no file is read whole');
    },
  };
}
const index = (owner = meta.owner, src = source()) => new Control1(e2s, src, { chainId: 1, owner });
const state = (src = source()) => new State1(e2s, src, { chainId: 1, owner: meta.stateOwner });
const block = (units) => units * 64 - 1;
const contracts = (r) => r.entries.map((e) => e.contract.toLowerCase());

test('a lookup reads the base and the slices since', async () => {
  const c = index();
  assert.deepEqual(await c.origin(), { firstUnit: 10, firstBlock: 640, n0: 10 });
  let head = await c.head(block(13));
  assert.deepEqual([head.n, head.firstUnit, head.slices], [3, 10, [[0, 2], [1, 0], [255, 0]]]);
  let r = await c.candidates(meta.busy, head);
  assert.equal(r.entries.length, 501, 'the one in two slices once');
  assert.deepEqual([r.block, r.blockHash, r.unresolved, r.next], [block(13), head.lastBlockHash, 3, null]);
  assert.deepEqual(r.kinds.map((k) => k.name), ['safe-owner', 'proxy-admin', 'owner']);
  assert.equal((await c.candidates(meta.late, head)).entries.length, 1);
  assert.equal((await c.candidates(meta.one, head)).entries.length, 1);
  assert.deepEqual((await c.candidates(meta.absent, head)).entries, []);
  head = await c.head(block(11));
  assert.deepEqual((await c.candidates(meta.late, head)).entries, [], 'not yet');
  // The rebase: slice (0, 0) of base 14 is another record than that of base 10.
  head = await c.head(block(15) + 5);
  assert.deepEqual([head.firstUnit, head.slices, head.settled], [14, [[0, 0], [255, 0]], null]);
  r = await c.candidates(meta.few, head);
  const of = (kind) => contracts({ entries: r.entries.filter((e) => e.kind === kind) });
  assert.deepEqual(of(KINDS.SAFE_OWNER), [meta.kept, meta.left, meta.other, meta.none].sort());
  assert.deepEqual(of(KINDS.PROXY_ADMIN), [meta.proxy, meta.moved]);
  assert.deepEqual(of(KINDS.OWNER), [meta.other]);
  assert.deepEqual((await c.candidates(meta.busy, head)).entries, []);
  head = await c.head(block(16));
  assert.equal(head.lastBlock, block(15));
  assert.ok(head.settled);
});

test('a long answer comes in parts, reading only the pages it needs', async () => {
  const c = index();
  const head = await c.head(block(13));
  const whole = (await c.candidates(meta.busy, head)).entries;
  const all = new Map();
  let from = 0;
  let steps = 0;
  while (from !== null) {
    const r = await c.candidates(meta.busy, head, { from, limit: 100 });
    assert.ok(r.entries.length <= 100);
    r.entries.forEach((e) => all.set(e.contract, e));
    from = r.next;
    steps += 1;
  }
  assert.deepEqual([...all.values()], whole);
  assert.equal(steps, 6, '502 stored entries');
  const seen = [];
  const few = index(meta.owner, source({ seen }));
  const h = await few.head(block(13));
  const before = seen.length;
  const r = await few.candidates(meta.busy, h, { limit: 5 });
  assert.deepEqual([r.entries.length, r.next], [4, 5]);
  // Three descriptors, three buckets, the pages file's root and at most four leaves, the
  // spill file's root and one leaf of its three.
  const some = new Set(seen.slice(before)).size;
  assert.ok(some <= 6 + 5 + 2, `${some} chunks read`);
  await few.candidates(meta.busy, h);
  assert.equal(new Set(seen.slice(before)).size, some + 2, 'the other two leaves');
  for (const bad of [{ from: -1 }, { limit: 0 }, { limit: 1.5 }]) {
    await assert.rejects(c.candidates(meta.busy, head, bad), TypeError);
  }
});

test('missing and forged records are errors, never "nothing found"', async () => {
  const seen = [];
  const c = index(meta.owner, source({ seen }));
  const head = await c.head(block(13));
  const start = seen.length;
  await c.candidates(meta.busy, head);
  for (const a of new Set(seen.slice(start))) {
    await assert.rejects(index(meta.owner, source({ drop: [a] })).candidates(meta.busy, head), Missing);
    await assert.rejects(index(meta.owner, source({ tamper: [a] })).candidates(meta.busy, head), VerifyError);
  }
  const f = index(meta.forgedOwner);
  await assert.rejects(f.candidates(meta.few, await f.head(block(10))), /other kinds/);
  await assert.rejects(f.candidates(meta.busy, await f.head(block(11))), VerifyError, 'a spill file of too few pages');
  // The index of one owner under the name of another.
  await assert.rejects(index(meta.stateOwner).head(block(13)), Missing);
});

test('a kind the module does not know is left out, and said', async () => {
  const c = index(meta.futureOwner);
  const r = await c.candidates(meta.few, await c.head(block(10)));
  assert.deepEqual(r.entries.map((e) => e.kind), [KINDS.SAFE_OWNER]);
  assert.deepEqual(r.kinds.map((k) => [k.kind, k.name, k.known]), [[1, 'safe-owner', true], [200, null, false]]);
  await assert.rejects(c.check(meta.few, { contract: meta.kept, kind: 200 }, state(), meta.header), TypeError);
  // One the head does not cover is no entry this index may hold.
  const head = await c.head(block(10));
  const json = c._json.bind(c);
  c._json = (...args) => {
    const r = json(...args);
    if (!Array.isArray(r?.records)) return r;
    const other = (x) => ({ ...x, entries: x.entries?.map((e) => ({ ...e, kind: 7 })) });
    return { ...r, records: r.records.map(other) };
  };
  await assert.rejects(c.candidates(meta.few, head), (e) => e instanceof VerifyError && /kind 7/.test(e.message));
});

test('a claim is proved, refuted, or left unproven', async () => {
  const c = index();
  const check = (contract, st = state(), who = meta.few) => c.check(who, { contract, kind: 1 }, st, meta.header);
  const yes = await check(meta.kept);
  assert.deepEqual(
    { ...yes, singleton: yes.singleton.toLowerCase() },
    {
      result: 'controls',
      block: meta.header.number,
      blockHash: hex(e2s.keccak256(bytes(meta.header.rlp))),
      threshold: 2n,
      owners: 3n,
      singleton: meta.singleton,
      version: '1.4.1',
      l2: true,
      codeHash: meta.codeHash,
    },
  );
  const no = async (contract, st, who) => {
    const r = await check(contract, st, who);
    assert.equal(r.block, meta.header.number);
    return [r.result, r.reason];
  };
  assert.deepEqual(await no(meta.left), ['refuted', 'notOnList']);
  assert.deepEqual(await no(meta.other), ['refuted', 'notListed']);
  assert.deepEqual(await no(meta.none), ['refuted', 'noAccount']);
  assert.deepEqual(await no(meta.kept, state(), meta.busy), ['refuted', 'notOnList']);
  // The list's start and the zero address have a link in every Safe, and own none.
  const sentinel = `0x${'0'.repeat(39)}1`;
  assert.deepEqual(await no(meta.kept, state(), sentinel), ['refuted', 'notOnList']);

  // Whatever record is missing or wrong, it is not "not an owner".
  const seen = [];
  await check(meta.kept, state(source({ seen })));
  for (const a of new Set(seen)) {
    for (const [src, kind] of [[{ drop: [a] }, Missing], [{ tamper: [a] }, VerifyError]]) {
      const r = await check(meta.kept, state(source(src)));
      assert.equal(r.result, 'unproven');
      assert.ok(r.error instanceof kind, r.error);
    }
  }
  const at = (over) => ({ ...state(), base: async () => ({ block: meta.header.number }), ...over });
  const fails = (e) => at({ storage: async () => { throw e; } });
  assert.equal((await check(meta.kept, fails(new NoStorage('none')))).result, 'unproven');
  assert.equal((await check(meta.kept, at({ storage: async () => ({ outside: true }) }))).result, 'unproven');
  await assert.rejects(check(meta.kept, fails(new Error('the network'))), /the network/);
  // At another block than the base's: from a version.
  const later = at({ base: async () => ({ block: 1 }), storageAt: async () => ({ account: null, block: 7 }) });
  assert.deepEqual([(await check(meta.kept, later)).reason], ['noAccount']);
});

test('the admin of a proxy is proved by its slot', async () => {
  const c = index();
  const check = (contract, src) => c.check(meta.few, { contract, kind: KINDS.PROXY_ADMIN }, state(source(src)), meta.header);
  const at = { block: meta.header.number, blockHash: hex(e2s.keccak256(bytes(meta.header.rlp))) };
  assert.deepEqual(await check(meta.proxy), { result: 'controls', ...at, codeHash: meta.codeHash });
  const { admin, ...moved } = await check(meta.moved);
  assert.deepEqual(moved, { result: 'refuted', reason: 'otherAdmin', ...at });
  assert.match(admin, /^0x0e/i);
  assert.deepEqual(await check(meta.kept), { result: 'refuted', reason: 'noAdmin', ...at });
  assert.deepEqual(await check(meta.none), { result: 'refuted', reason: 'noAccount', ...at });
  const seen = [];
  await check(meta.proxy, { seen });
  for (const a of new Set(seen)) assert.equal((await check(meta.proxy, { drop: [a] })).result, 'unproven');
});

// ---- owner(), run by the EVM module over a state1 made up here ----

const evm = await loadEvm(readFileSync(process.env.E2S_EVM_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_evm.wasm`));
const evmWorld = JSON.parse(readFileSync(`${repo}crates/evm/tests/world.json`, 'utf8'));

/** A state1 that takes its answers for proved: `{ address: { code, slots } }`. */
function madeUp(contracts, { missing = [], log = [] } = {}) {
  const at = { block: evmWorld.header.number, blockHash: '0xb10c' };
  const known = (a) => contracts[a.toLowerCase()];
  const codeOf = (a) => bytes(known(a).code);
  const account = (a) =>
    known(a) ? { nonce: 1n, balance: 0n, storageRoot: `0x${'00'.repeat(32)}`, codeHash: hex(e2s.keccak256(codeOf(a))) } : null;
  const read = (what, answer) => async (address, ...args) => {
    log.push(`${what} ${address}`);
    if (missing.includes(`${what} ${address}`)) throw new Missing(what);
    return { ...at, account: account(address), ...answer(address, ...args) };
  };
  return {
    base: async () => ({ block: at.block }),
    account: read('account', () => ({})),
    code: read('code', (a) => (known(a) ? { code: codeOf(a) } : {})),
    storage: read('storage', (a, slots) => ({ slots: new Map(slots.map((s) => [s, known(a)?.slots?.[BigInt(s)] ?? 0n])) })),
  };
}

test('an owner is proved by running owner() over proved state', async () => {
  const c = index();
  const me = `0x${'0e'.repeat(20)}`;
  const contract = `0x${'c0'.repeat(20)}`;
  const target = `0x${'c1'.repeat(20)}`;
  const check = (contracts, opts, who = me) =>
    c.check(who, { contract, kind: KINDS.OWNER }, madeUp(contracts, opts), evmWorld.header, { evm });
  // Returns slot 0, whatever is asked: PUSH0 SLOAD PUSH0 MSTORE PUSH1 32 PUSH0 RETURN.
  const code = '0x5f545f5260205ff3';
  const owned = { [contract]: { code, slots: { 0: BigInt(me) } } };
  const at = { block: evmWorld.header.number, blockHash: '0xb10c' };
  assert.deepEqual(await check(owned), { result: 'controls', ...at, codeHash: hex(e2s.keccak256(bytes(code))) });
  const { owner, ...other } = await check(owned, {}, target);
  assert.deepEqual(other, { result: 'refuted', reason: 'otherOwner', ...at });
  assert.equal(owner.toLowerCase(), me);
  const reason = async (contracts) => {
    const r = await check(contracts);
    assert.equal(r.result, 'refuted');
    return r.reason;
  };
  assert.equal(await reason({ [contract]: { code } }), 'noOwner');
  assert.equal(await reason({ [contract]: { code: '0x5f5ffd' } }), 'noAnswer', 'a revert');
  assert.equal(await reason({ [contract]: { code: '0xfe' } }), 'noAnswer', 'an invalid opcode');
  assert.equal(await reason({ [contract]: { code: '0x5f56' } }), 'noAnswer', 'a jump to nowhere, as old Solidity throws');
  assert.equal(await reason({ [contract]: { code: '0x60205f5f3e' } }), 'noAnswer', 'more than what was returned');
  assert.equal(await reason({ [contract]: { code: '0x00' } }), 'noAnswer', 'nothing returned');
  assert.equal(await reason({}), 'noAccount');
  assert.equal((await check({ [contract]: { code: '0x0c' } })).result, 'unproven', 'an opcode this module does not know');
  // Through a proxy: DELEGATECALL to `target`, its answer returned.
  const proxy = `0x5f5f5f5f73${target.slice(2)}5af45060205f5f3e60205ff3`;
  const log = [];
  const behind = { [contract]: { code: proxy, slots: { 0: BigInt(me) } }, [target]: { code } };
  assert.equal((await check(behind, { log })).result, 'controls');
  // A failure one frame down may be the module's own: it refutes nothing.
  const oz = `0x5f5f5f5f73${target.slice(2)}5af4503d5f5f3e3d5ffd`; // passes the failure on
  for (const [outer, inner] of [[proxy, '0x0c'], [oz, '0x0c'], [oz, '0x5f5ffd']]) {
    const r = await check({ [contract]: { code: outer }, [target]: { code: inner } });
    assert.deepEqual([r.result, r.error?.name], ['unproven', 'EvmError'], `${outer} ${inner}`);
  }
  // The coinbase is another contract too.
  const coinbase = `0x${'22'.repeat(20)}`;
  for (const [inner, result] of [['0x0c', 'unproven'], [code, 'controls']]) {
    const outer = proxy.replace(target.slice(2), coinbase.slice(2));
    const r = await check({ [contract]: { code: outer, slots: { 0: BigInt(me) } }, [coinbase]: { code: inner } });
    assert.equal(r.result, result, `the coinbase: ${inner}`);
  }
  // Also with the contract's own code, which halts at an unknown opcode only there:
  // ADDRESS COINBASE EQ PUSH1 15 JUMPI, CALL to the coinbase, STOP, JUMPDEST 0x0c.
  const twin = { code: '0x304114600f575f5f5f5f5f415af1005b0c' };
  assert.equal((await check({ [contract]: twin, [coinbase]: twin })).result, 'unproven');
  // Accounts without code are no contracts, though their code is the same.
  const gone = { [contract]: { code: '0x' }, [coinbase]: { code: '0x' }, [`0x${'00'.repeat(20)}`]: { code: '0x' } };
  assert.equal(await reason(gone), 'noAnswer', 'an account without code');
  // Each read that failed leaves it open; the coinbase's code is read only for a call into it.
  assert.ok(!log.some((l) => l.startsWith('code') && l.includes(coinbase)), `${log}`);
  for (const missing of new Set(log)) {
    const r = await check(behind, { missing: [missing] });
    assert.equal(r.result, 'unproven', missing);
    assert.ok(r.error instanceof Missing, `${missing}: ${r.error}`);
  }
  // A contract that reads without end costs a bounded number of reads:
  // JUMPDEST PUSH0 MLOAD DUP1 SLOAD POP PUSH1 1 ADD PUSH0 MSTORE PUSH0 JUMP.
  const endless = await check({ [contract]: { code: '0x5b5f518054506001015f525f56' } });
  assert.equal(endless.result, 'unproven');
  assert.ok(READ_BUDGET < 100);
  await assert.rejects(c.check(me, { contract, kind: KINDS.OWNER }, madeUp(owned), evmWorld.header), /give evm/);
});
