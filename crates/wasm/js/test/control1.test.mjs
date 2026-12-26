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
import { Control1, KINDS, Missing } from '../control1.mjs';
import { searchSorted } from '../sliced.mjs';
import { NoStorage, State1 } from '../state1.mjs';

const repo = fileURLToPath(new URL('../../../../', import.meta.url));
const wasmPath = process.env.E2S_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm`;
const e2s = await load(readFileSync(wasmPath));
const call = (inputs, f) => e2s._json(e2s._call(inputs, f));

// ---- the conformance vectors ----

const vectors = { ids: [], heads: [], cases: [], safes: [] };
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
    const says = c.result === 'owner' ? `owner:${c.version}` : c.reason === 'notOnList' ? `notOnList:${c.version}` : c.reason;
    assert.equal(says, want);
    if (c.result === 'owner') assert.deepEqual([c.owners, c.threshold], ['3', '2']);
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
  assert.deepEqual(r.kinds.map((k) => k.name), ['safe-owner']);
  assert.equal((await c.candidates(meta.late, head)).entries.length, 1);
  assert.equal((await c.candidates(meta.one, head)).entries.length, 1);
  assert.deepEqual((await c.candidates(meta.absent, head)).entries, []);
  head = await c.head(block(11));
  assert.deepEqual((await c.candidates(meta.late, head)).entries, [], 'not yet');
  // The rebase: slice (0, 0) of base 14 is another record than that of base 10.
  head = await c.head(block(15) + 5);
  assert.deepEqual([head.firstUnit, head.slices, head.settled], [14, [[0, 0], [255, 0]], null]);
  r = await c.candidates(meta.few, head);
  assert.deepEqual(contracts(r), [meta.kept, meta.left, meta.other, meta.none].sort());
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
});

test('a claim is proved, refuted, or left unproven', async () => {
  const c = index();
  const check = (contract, st = state(), who = meta.few) => c.check(who, { contract, kind: 1 }, st, meta.header);
  const yes = await check(meta.kept);
  assert.deepEqual(
    { ...yes, singleton: yes.singleton.toLowerCase() },
    {
      result: 'owner',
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
  assert.deepEqual(await no(meta.left), ['notOwner', 'notOnList']);
  assert.deepEqual(await no(meta.other), ['notOwner', 'notListed']);
  assert.deepEqual(await no(meta.none), ['notOwner', 'noAccount']);
  assert.deepEqual(await no(meta.kept, state(), meta.busy), ['notOwner', 'notOnList']);
  // The list's start and the zero address have a link in every Safe, and own none.
  const sentinel = `0x${'0'.repeat(39)}1`;
  assert.deepEqual(await no(meta.kept, state(), sentinel), ['notOwner', 'notOnList']);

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
