// The explorer's pure modules in Node: routes, config, data-node choice, the read queue
// and the two transports. Run with `node --test explorer/test/*.test.mjs` (trust.test.mjs needs the wasm module).

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { parseRoute, href, classifySearch, parseAnchor } from '../src/routes.mjs';
import { parseConfig } from '../src/config.mjs';
import { nodeCandidates, parseNodeUrl, mixedContent, sharedOrigin, pageNode, GATEWAY } from '../src/node.mjs';
import { ReadQueue, readCapped, TooLarge, CAP } from '../src/queue.mjs';
import { httpSource, freedomSource, NodeError, RateLimited, Unavailable, METHOD_UNSUPPORTED } from '../src/transport.mjs';
import { connectFreedom, freedomCaller, freedomConnected, serveFreedom } from '../src/freedom.mjs';
import { keepCheckpoint, checkKept } from '../src/keep.mjs';
import { absent, absentStatus, timeoutSignal } from '../src/release.mjs';

const H = '0x' + 'ab'.repeat(32);
const A = '0x' + 'Cd'.repeat(20);

test('routes', () => {
  assert.deepEqual(parseRoute(''), { page: 'home', node: null, anchor: null });
  assert.equal(parseRoute('#/').page, 'home');
  assert.equal(parseRoute('#/settings').page, 'settings');
  assert.equal(parseRoute('#/verification').page, 'verification');
  assert.ok(parseRoute('#/verification/x').error);
  assert.equal(parseRoute('#/block/123').number, 123);
  assert.ok(parseRoute('#/block/0123').error);
  assert.ok(parseRoute('#/block/99999999999999999999').error);
  assert.ok(parseRoute('#/block/12/x').error);
  assert.equal(parseRoute('#/nope').page, 'notfound');

  const tx = parseRoute(`#/tx/${H.toUpperCase().replace('0X', '0x')}?b=7&i=2`);
  assert.equal(tx.hash, H);
  assert.deepEqual(tx.hint, { block: 7, index: 2 });
  assert.equal(parseRoute(`#/tx/${H}?b=7`).hint, null, 'half a hint is dropped');
  assert.equal(parseRoute(`#/tx/${H}?b=7&i=x`).hint, null);
  assert.ok(parseRoute('#/tx/0x12').error);

  const a = parseRoute(`#/address/${A}?before=10.3&roles=all`);
  assert.equal(a.address, A.toLowerCase());
  assert.deepEqual(a.before, { block: 10, slot: 3 });
  assert.equal(a.roles, 'all');
  assert.equal(parseRoute(`#/address/${A}?roles=bogus`).roles, 'tx');
  assert.equal(parseRoute(`#/address/${A}?before=10`).before, null);

  const g = parseRoute(`#/block/1?node=http://x&anchor=5:${H}`);
  assert.equal(g.node, 'http://x');
  assert.deepEqual(g.anchor, { period: 5, root: H });
  assert.ok(parseRoute('#/?anchor=5:0x12').anchorError);
  // Text from a link is shown as data, cut: no bidi override, at most 80 code points and the ellipsis.
  const long = parseRoute(`#/?anchor=${encodeURIComponent('\u202e' + 'x'.repeat(5000))}`).anchorError;
  assert.ok(!long.includes('\u202e') && long.endsWith('…'), long);
  assert.equal([...long].length, 'not an anchor (<period>:<root>): '.length + 80, long);
  // And every other piece of link text: a long block argument is cut too.
  const arg = parseRoute(`#/block/${'9x'.repeat(500)}`).error;
  assert.equal([...arg].length, 'not a block number: '.length + 80, arg);
  for (const [route, prefix] of [
    ['#/tx/', 'not a transaction hash: '],
    ['#/address/', 'not an address: '],
    ['#/name/', 'not a name: '],
    ['#/a/b/c/', 'unknown route: #'],
  ]) {
    const e = parseRoute(`${route}${'\u202e'}${'z'.repeat(500)}`).error;
    assert.ok(!e.includes('\u202e') && [...e].length <= prefix.length + 80, e);
  }
  assert.equal(parseAnchor(`5:${H}:x`), null);
});

test('links round-trip through the parser', () => {
  for (const r of [
    { page: 'home' },
    { page: 'settings' },
    { page: 'verification' },
    { page: 'block', number: 42 },
    { page: 'tx', hash: H, hint: { block: 9, index: 0 } },
    { page: 'tx', hash: H, hint: null },
    { page: 'address', address: A.toLowerCase(), roles: 'all', before: { block: 5, slot: 1 } },
    { page: 'address', address: A.toLowerCase(), roles: 'tx', before: null },
    { page: 'name', name: 'vitalik.eth' },
    { page: 'name', name: '_x.a-b.eth' },
  ]) {
    const back = parseRoute(href(r));
    for (const [k, v] of Object.entries(r)) assert.deepEqual(back[k], v, `${href(r)}: ${k}`);
  }
});

test('the search box', () => {
  assert.deepEqual(classifySearch(' 17 '), { page: 'block', number: 17 });
  assert.equal(classifySearch(H).page, 'tx');
  assert.equal(classifySearch(A).address, A.toLowerCase());
  // ENS names: normalized (ENSIP-15 for ASCII names), anything else refused, never guessed.
  assert.deepEqual(classifySearch(' Vitalik.ETH '), { page: 'name', name: 'vitalik.eth' });
  assert.deepEqual(classifySearch('_dmarc.x-y.eth'), { page: 'name', name: '_dmarc.x-y.eth' });
  assert.match(classifySearch('vitalik..eth').error, /empty label/);
  assert.match(classifySearch('a_b.eth').error, /underscore/);
  assert.match(classifySearch('ab--c.eth').error, /--/);
  assert.match(classifySearch('a b.eth').error, /" ": this explorer looks up only names of ASCII letters/);
  assert.match(classifySearch('💩.eth').error, /ENSIP-15/);
  assert.match(classifySearch('x'.repeat(300) + '.eth').error, /at most 255/);
  assert.match(classifySearch('0x12').error, /not a block number/);
  assert.match(classifySearch('17.000.000').error, /not a block number/);
  assert.match(classifySearch('1.5').error, /not a block number/);
  assert.match(classifySearch('17.').error, /not a block number/);
  assert.match(classifySearch('vitalik.eth.').error, /empty label/);
  assert.match(classifySearch('a.1.').error, /empty label/);
  assert.match(classifySearch('foo.123').error, /not a block number/);
  assert.match(classifySearch('17..').error, /not a block number/);
  assert.match(classifySearch('99999999999999999999').error, /too large/);
  assert.deepEqual(classifySearch('0123'), { page: 'block', number: 123 });
  assert.deepEqual(classifySearch('000'), { page: 'block', number: 0 });
  assert.ok(classifySearch('0xzz').error);
  assert.ok(classifySearch('').error);
});

test('config', () => {
  const ok = JSON.stringify({ chain: 1, anchor: { period: 3, root: H.toUpperCase().replace('0X', '0x') }, owners: { lc1: A } });
  const c = parseConfig(ok);
  assert.equal(c.anchor.root, H);
  assert.equal(c.owners.lc1, A.toLowerCase());
  assert.equal(c.owners.blocks1, null);
  assert.equal(c.addrTip, false);
  assert.equal(parseConfig(JSON.stringify({ ...JSON.parse(ok), addrTip: true })).addrTip, true);
  assert.throws(() => parseConfig(JSON.stringify({ ...JSON.parse(ok), addrTip: 'yes' })), /addrTip/);
  assert.throws(() => parseConfig('{'), /not JSON/);
  assert.throws(() => parseConfig(JSON.stringify({ chain: 0, anchor: { period: 1, root: H } })), /chain/);
  assert.throws(() => parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: '0x1' } })), /anchor/);
  assert.throws(() => parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: H }, owners: { x: A } })), /unknown/);
  assert.throws(() => parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: H }, owners: { lc1: '0x1' } })), /owner/);
  assert.deepEqual(c.segments.blocks1, []);
  const st = parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: H }, owners: { state1: { owner: A, nibble: 3 } } }));
  assert.deepEqual([st.owners.state1, st.state1Sources], [A.toLowerCase(), [{ owner: A.toLowerCase(), nibble: 3 }]]);
  assert.deepEqual(c.state1Sources, []);
  assert.throws(() => parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: H }, owners: { state1: { owner: A, nibble: 16 } } })), /nibble/);
  // A list of bases, tried in order: a whole one, then a part.
  const W = '0x' + 'c'.repeat(40);
  const s1 = (state1) => JSON.stringify({ chain: 1, anchor: { period: 1, root: H }, owners: { state1 } });
  const two = parseConfig(s1([W, { owner: A, nibble: 0 }]));
  assert.deepEqual(two.state1Sources, [{ owner: W, nibble: null }, { owner: A.toLowerCase(), nibble: 0 }]);
  assert.equal(two.owners.state1, W, 'the first base\'s owner');
  assert.deepEqual(parseConfig(s1(A)).state1Versions, []);
  const versions = (v) => parseConfig(JSON.stringify({ ...JSON.parse(s1(A)), state1Versions: v })).state1Versions;
  assert.deepEqual(versions([W, W.toUpperCase().replace('0X', '0x')]), [W], 'each once');
  assert.throws(() => versions(W), /state1Versions/);
  assert.throws(() => versions(['0x12']), /state1Versions/);
  assert.deepEqual(parseConfig(s1(A)).state1Sources, [{ owner: A.toLowerCase(), nibble: null }]);
  assert.throws(() => parseConfig(s1([])), /no base/);
  assert.throws(() => parseConfig(s1([W, '0x1'])), /owner/);
  assert.throws(() => parseConfig(s1([{ owner: W, nibble: -1 }])), /nibble/);
  assert.throws(() => parseConfig(s1([A, A.toLowerCase()])), /twice/);
  // Segments: an ended dataset, then the live one (docs/explorer-live.md).
  const B = '0x' + 'b'.repeat(40);
  const cfg = (blocks1) => JSON.stringify({ chain: 1, anchor: { period: 1, root: H }, owners: { blocks1, tx1: A } });
  const s = parseConfig(cfg([{ owner: A, first: 10, last: 20 }, { owner: B, first: 21 }]));
  assert.equal(s.owners.blocks1, B, 'the newest segment\'s owner reads the head');
  assert.deepEqual(s.segments.blocks1, [{ owner: A.toLowerCase(), first: 10, last: 20 }, { owner: B, first: 21, last: null }]);
  assert.deepEqual(s.segments.tx1, [{ owner: A.toLowerCase(), first: null, last: null }]);
  assert.throws(() => parseConfig(cfg([{ owner: A, first: 10 }, { owner: B, first: 21 }])), /only the newest/);
  assert.throws(() => parseConfig(cfg([{ owner: A, first: 10, last: 20 }, { owner: B, first: 20 }])), /starts at or below/);
  assert.throws(() => parseConfig(cfg([])), /no segments/);
  assert.throws(() => parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: H }, owners: { lc1: [{ owner: A, first: 1 }] } })), /one owner/);
});

test('which node the app reads from', () => {
  const eth = { pathname: '/', protocol: 'https:', origin: 'https://eth2swarm.eth.limo' };
  const bzz = { pathname: '/bzz/abc/', protocol: 'http:', origin: 'http://localhost:1633' };
  const freedomPage = { pathname: '/', protocol: 'bzz:', origin: 'bzz://eth2swarm.eth' };

  assert.deepEqual(nodeCandidates({ location: eth }).map((c) => c.url), [GATEWAY]);
  assert.equal(sharedOrigin(eth), false);
  assert.equal(sharedOrigin(bzz), true);
  for (const p of ['/v1/bzz/abc/', '/gw/bzz/abc/index.html', '/%62zz/abc/', '/bzz%2Fabc/', '/v1/%62zz/abc/', '/%E0%A4%A/bzz/abc/', '/%E0/%62zz/abc/']) assert.equal(sharedOrigin({ ...bzz, pathname: p }), true, p);
  for (const p of ['/', '/index.html', '/bzzz/abc/', '/abzz/x/']) assert.equal(sharedOrigin({ ...bzz, pathname: p }), false, p);
  assert.equal(pageNode({ ...bzz, pathname: '/gw/bzz/abc/' }), null); // the node's API is not at a proxy's bare origin
  assert.equal(pageNode({ ...bzz, pathname: '/v1/bzz/abc/' }), 'http://localhost:1633'); // Bee's own alias
  assert.equal(pageNode({ ...bzz, pathname: '/%62zz/abc/' }), null); // shared, but no plain route to probe

  const own = nodeCandidates({ location: bzz });
  assert.deepEqual(own.map((c) => [c.url, c.probe]), [['http://localhost:1633', true], [GATEWAY, false]]);

  const chosen = nodeCandidates({ chosen: 'https://bee.example', freedom: true, location: freedomPage });
  assert.deepEqual(chosen.map((c) => c.kind), ['http', 'freedom', 'http']);
  // In Freedom a local node is not reachable: the choice is passed over.
  const local = nodeCandidates({ chosen: 'http://localhost:1633', freedom: true, location: freedomPage });
  assert.deepEqual(local.map((c) => c.kind), ['freedom', 'http']);

  assert.deepEqual(parseNodeUrl('http://localhost:1633/'), { url: 'http://localhost:1633' });
  assert.deepEqual(parseNodeUrl('https://gw.example/api/'), { url: 'https://gw.example/api' });
  assert.ok(parseNodeUrl('ftp://x').error);
  assert.ok(parseNodeUrl('https://u:p@x').error);
  assert.ok(parseNodeUrl('https://x/?a=1').error);
  assert.ok(parseNodeUrl('nope').error);
  const bad = parseNodeUrl('\u202e' + 'y'.repeat(5000)).error;
  assert.ok(!bad.includes('\u202e') && bad.endsWith('…'), bad);
  assert.equal([...bad].length, 'not a URL: '.length + 80, bad);

  assert.equal(mixedContent('https:', 'http://localhost:1633'), null);
  assert.equal(mixedContent('https:', 'http://127.0.0.2:1633'), null);
  assert.equal(mixedContent('https:', 'http://bee.localhost:1633'), null);
  assert.match(mixedContent('https:', 'http://127.0.0.1.example:1633'), /mixed content/);
  assert.match(mixedContent('https:', 'http://192.168.1.5:1633'), /mixed content/);
  assert.equal(mixedContent('http:', 'http://192.168.1.5:1633'), null);
});

test('a test build names its data node, before the gateway', () => {
  const c = parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: '0x' + '11'.repeat(32) }, owners: {}, node: 'http://localhost:1733/' }));
  assert.equal(c.node, 'http://localhost:1733');
  const eth = { protocol: 'https:', pathname: '/', origin: 'https://eth2swarm.eth.limo' };
  assert.deepEqual(nodeCandidates({ location: eth, configNode: c.node }).map((x) => x.url), ['http://localhost:1733', GATEWAY]);
  assert.deepEqual(nodeCandidates({ freedom: true, location: eth, configNode: c.node }).map((x) => x.kind), ['http', 'freedom', 'http'], 'a test build reads its own node before Freedom\'s');
  assert.throws(() => parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: '0x' + '11'.repeat(32) }, node: 'ftp://x' })), /node/);
  // The shipped config names none.
  assert.equal(parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: '0x' + '11'.repeat(32) } })).node, null);
  const rel = (node, base) => parseConfig(JSON.stringify({ chain: 1, anchor: { period: 1, root: '0x' + '11'.repeat(32) }, node }), base).node;
  assert.equal(rel('/swarm', 'https://demo.example/explorer/#/block/5'), 'https://demo.example/swarm', 'a path is on the page\'s origin');
  assert.equal(rel('/swarm/', 'https://demo.example/'), 'https://demo.example/swarm');
  assert.throws(() => rel('/swarm', undefined), /page's URL/);
  assert.throws(() => rel('//evil.example/x', 'https://demo.example/'), /node/);
});

function streamResponse(chunks, { status = 200, length } = {}) {
  const body = new ReadableStream({
    start(c) {
      for (const x of chunks) c.enqueue(x);
      c.close();
    },
  });
  const headers = length === undefined ? {} : { 'content-length': String(length) };
  return new Response(body, { status, headers });
}

test('a read is dropped past its cap', async () => {
  const two = [new Uint8Array(3), new Uint8Array(3)];
  assert.equal((await readCapped(streamResponse(two), 6)).length, 6);
  await assert.rejects(readCapped(streamResponse(two), 5), TooLarge);
  await assert.rejects(readCapped(streamResponse([new Uint8Array(1)], { length: 100 }), 5), TooLarge);
});

const tick = () => new Promise((r) => setTimeout(r, 0));

test('the queue keeps to its limits and its priorities', async () => {
  const q = new ReadQueue({ maxInFlight: 2, maxBytes: 100 });
  const order = [];
  let live = 0;
  let most = 0;
  const gates = [];
  const job = (name) => () =>
    new Promise((resolve) => {
      live++;
      most = Math.max(most, live);
      order.push(name);
      gates.push(() => {
        live--;
        resolve(name);
      });
    });
  const done = [
    q.run(10, job('a')),
    q.run(10, job('b')),
    q.run(10, job('later'), { priority: 5 }),
    q.run(10, job('front'), { priority: 0 }),
  ];
  await tick();
  assert.deepEqual(order, ['a', 'b']);
  while (gates.length) {
    gates.shift()();
    await tick();
    await tick();
  }
  assert.deepEqual(await Promise.all(done), ['a', 'b', 'later', 'front']);
  assert.deepEqual(order, ['a', 'b', 'front', 'later']);
  assert.equal(most, 2);

  // The byte limit: two reads of 60 do not run together under 100.
  const qb = new ReadQueue({ maxBytes: 100 });
  let running = 0;
  let peak = 0;
  const slow = () => new Promise((r) => { running++; peak = Math.max(peak, running); setTimeout(() => { running--; r(); }, 5); });
  await Promise.all([qb.run(60, slow), qb.run(60, slow), qb.run(60, slow)]);
  await assert.rejects(qb.run(101, slow), TooLarge, 'a cap over the bytes in flight is refused');
  assert.equal(peak, 1);

  await assert.rejects(q.run(0, job('x')), TypeError);
  await assert.rejects(q.run(10, () => { throw new Error('boom'); }), /boom/);
});

test('the queue keeps to a budget window', async () => {
  let now = 1000;
  const waits = [];
  const q = new ReadQueue({ budget: { requests: 2, bytes: 1000, windowMs: 50 }, now: () => now, onWait: (ms) => waits.push(ms) });
  const ran = [];
  const p = [1, 2, 3].map((i) => q.run(10, async () => ran.push(i), { budgeted: true }));
  await tick();
  assert.deepEqual(ran, [1, 2]);
  assert.deepEqual(waits, [50]);
  now += 50; // the window ends; the queue's timer runs the third read
  await Promise.all(p);
  assert.deepEqual(ran, [1, 2, 3]);
  await assert.rejects(q.run(2000, async () => {}, { budgeted: true }), TooLarge);
  // A read that is not budgeted (a Bee node's) never counts against it.
  assert.equal(await q.run(2000, async () => 'bee'), 'bee');

  // The node says the budget is spent after our window has ended: a new window starts
  // now, full, and reads wait for its end.
  now += 500;
  q.spent();
  assert.equal(q.windowLeft(), 50);
  const late = [];
  const pl = q.run(10, async () => late.push(now), { budgeted: true });
  await tick();
  assert.deepEqual(late, []);
  now += 50;
  await pl;
  assert.deepEqual(late, [now]);
});

test('the queue tells what a window used', async () => {
  let now = 1000;
  let told = 0;
  const q = new ReadQueue({ budget: { requests: 10, bytes: 1000, windowMs: 50 }, now: () => now, onUse: () => told++ });
  assert.deepEqual(q.usage(), { requests: 0, bytes: 0, budget: q.budget, msLeft: 0 });
  await q.run(300, async () => 'x', { budgeted: true, used: () => 100 });
  assert.deepEqual(q.usage(), { requests: 1, bytes: 100, budget: q.budget, msLeft: 50 });
  assert.equal(told, 2, 'charged, then given back');
  await q.run(10, async () => 'bee');
  assert.equal(told, 2, 'a read outside the budget is not counted');
  now += 50;
  assert.equal(q.usage().requests, 0, 'nothing once the window ended');
  assert.equal(new ReadQueue().usage(), null);
  // A new budget, and a window the node says is spent, are told at once.
  const n = told;
  q.setBudget({ requests: 20, bytes: 2000, windowMs: 50 });
  q.spent();
  assert.equal(told, n + 2);
  assert.equal(q.usage().requests, 20);
});

test('a refund that lets the waiting reads go says the wait is over', async () => {
  const waits = [];
  const q = new ReadQueue({ budget: { requests: 100, bytes: 1000, windowMs: 60_000 }, onWait: (ms) => waits.push(ms) });
  let release;
  const first = q.run(800, () => new Promise((r) => { release = r; }), { budgeted: true, used: () => 100 });
  const second = q.run(500, async () => 'b', { budgeted: true });
  await tick();
  assert.equal(waits.length, 1, 'the second waits for the window');
  assert.ok(q.waitLeft() > 0);
  release('a');
  assert.equal(await second, 'b');
  await first;
  assert.deepEqual(waits.slice(1), [0], 'and the page is told it no longer waits');
  assert.equal(q.waitLeft(), 0);

  // A refund that does not make room for the waiting read keeps the wait.
  const w2 = [];
  const q2 = new ReadQueue({ budget: { requests: 100, bytes: 1000, windowMs: 60_000 }, onWait: (ms) => w2.push(ms) });
  let rel;
  const a = q2.run(800, () => new Promise((r) => { rel = r; }), { budgeted: true, used: () => 700 });
  const b = q2.run(500, async () => 'b', { budgeted: true });
  await tick();
  assert.equal(w2.length, 1, 'the wait is announced before the refund');
  rel('a');
  await a;
  await tick();
  assert.ok(!w2.includes(0), 'no false end of the wait');
  assert.ok(q2.waitLeft() > 0);
  q2.setBudget(null); // let it go: no timer left behind
  assert.equal(await b, 'b');
});

test('a budgeted read gives back what the node did not count', async () => {
  let now = 1000;
  const q = new ReadQueue({ budget: { requests: 100, bytes: 1000, windowMs: 50 }, now: () => now });
  // Reserved at its cap, counted at what the node counted: two reads of 600 fit one after
  // the other once the first counted 100.
  await q.run(600, async () => 'a', { budgeted: true, used: () => 100 });
  const ran = [];
  await q.run(600, async () => ran.push('b'), { budgeted: true, used: () => 600 });
  assert.deepEqual(ran, ['b']);
  assert.equal(q.window.bytes, 700);
  // A read charged in an earlier window gives nothing back to the current one.
  const slow = q.run(200, () => new Promise((r) => setTimeout(r, 5)), { budgeted: true, used: () => 0 });
  await tick();
  now += 50;
  await q.run(10, async () => {}, { budgeted: true });
  await slow;
  assert.equal(q.window.bytes, 10);
  // A failed read keeps its charge.
  await assert.rejects(q.run(100, async () => { throw new Error('x'); }, { budgeted: true, used: () => 0 }), /x/);
  assert.equal(q.window.bytes, 110);
});

test('http source', async () => {
  const seen = [];
  const answers = {
    [`/chunks/${'11'.repeat(32)}`]: () => streamResponse([new Uint8Array(200)]),
    [`/chunks/${'22'.repeat(32)}`]: () => streamResponse([], { status: 404 }),
    [`/chunks/${'33'.repeat(32)}`]: () => streamResponse([], { status: 500 }),
    // Bee's answer for a chunk it does not have (measured on Bee 2.8.3).
    [`/chunks/${'66'.repeat(32)}`]: () => streamResponse([new TextEncoder().encode('{"code":500,"message":"read chunk failed"}')], { status: 500 }),
    [`/bytes/${'66'.repeat(32)}`]: () => streamResponse([new TextEncoder().encode('{"code":500,"message":"read chunk failed"}')], { status: 500 }),
    [`/bytes/${'44'.repeat(32)}`]: () => streamResponse([new Uint8Array(10)]),
    [`/chunks/${'55'.repeat(32)}`]: () => streamResponse([new Uint8Array(CAP.soc + 1)]),
  };
  const fetch = async (url) => {
    const path = url.replace('https://gw.example', '');
    seen.push(path);
    return answers[path]();
  };
  const src = httpSource('https://gw.example/', new ReadQueue(), { fetch });
  assert.equal((await src.chunk('0x' + '11'.repeat(32))).length, 200);
  assert.equal(await src.chunk(new Uint8Array(32).fill(0x22)), null);
  await assert.rejects(src.chunk('0x' + '33'.repeat(32)), NodeError);
  assert.equal(await src.chunk('0x' + '66'.repeat(32)), null, "Bee's 500 for a missing chunk is a miss");
  await assert.rejects(src.bytes('0x' + '66'.repeat(32), 100), NodeError, 'only for /chunks');
  await assert.rejects(src.chunk('0x12'), TypeError, 'a bad reference rejects, as Freedom does');
  assert.equal((await src.bytes('0x' + '44'.repeat(32), 10)).length, 10);
  await assert.rejects(src.bytes('0x' + '44'.repeat(32), 9), TooLarge);
  await assert.rejects(src.chunk('0x' + '55'.repeat(32)), TooLarge);

});

test('Freedom source through the bridge', async () => {
  // A fake worker/page pair: two EventTargets that deliver each other's messages.
  const pageSide = new EventTarget();
  const workerSide = new EventTarget();
  const deliver = (to) => (data) => queueMicrotask(() => to.dispatchEvent(Object.assign(new Event('message'), { data })));
  pageSide.postMessage = deliver(workerSide); // the page posting to the worker
  workerSide.postMessage = deliver(pageSide); // the worker posting to the page

  const payload = new Uint8Array([1, 2, 3]);
  const b64 = Buffer.from(payload).toString('base64');
  const calls = [];
  const swarm = {
    isFreedomBrowser: true,
    async request({ method, params }) {
      calls.push([method, params]);
      const ref = params.address ?? params.reference;
      if (ref === '00'.repeat(32)) throw Object.assign(new Error('nf'), { code: -32602, data: { reason: 'chunk_not_found' } });
      if (ref === '99'.repeat(32)) throw Object.assign(new Error('rl'), { code: -32602, data: { reason: 'rate_limited' } });
      if (ref === '88'.repeat(32)) throw Object.assign(new Error('off'), { code: 4900, data: { reason: 'provider-disabled' } });
      if (ref === '13'.repeat(32) && method === 'swarm_readSingleOwnerChunk') {
        throw Object.assign(new Error('cac'), { code: -32602, data: { reason: 'chunk_type_mismatch' } });
      }
      if (method === 'swarm_readSingleOwnerChunk') {
        return { data: b64, encoding: 'base64', span: 3, identifier: '0x' + '0a'.repeat(32), signature: '0b'.repeat(65) };
      }
      return { data: b64, encoding: 'base64', span: 3 };
    },
  };
  serveFreedom(pageSide, swarm);
  const queue = new ReadQueue({ budget: { requests: 100, bytes: 1 << 20, windowMs: 30 } });
  const src = freedomSource(freedomCaller(workerSide), queue);

  const soc = await src.chunk('0x' + '12'.repeat(32));
  assert.equal(soc.length, 32 + 65 + 8 + 3);
  assert.equal(soc[0], 0x0a);
  assert.equal(soc[32], 0x0b);
  assert.deepEqual([...soc.slice(97, 105)], [3, 0, 0, 0, 0, 0, 0, 0]);
  assert.deepEqual([...soc.slice(105)], [1, 2, 3]);
  assert.deepEqual(calls[0], ['swarm_readSingleOwnerChunk', { address: '12'.repeat(32) }]);

  // A content-addressed chunk: Freedom says it is no SOC, and it is read as a chunk.
  assert.deepEqual([...(await src.chunk('0x' + '13'.repeat(32)))], [3, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3]);
  assert.equal(calls.at(-1)[0], 'swarm_readChunk');
  assert.deepEqual([...(await src.bytes('0x' + '14'.repeat(32), 3))], [1, 2, 3]);
  await assert.rejects(src.bytes('0x' + '14'.repeat(32), 2), TooLarge);
  assert.equal(await src.chunk('0x' + '00'.repeat(32)), null);
  // A rate limit spends the window: the read waits for the next one and is tried again,
  // three times, before it fails.
  const n = calls.length;
  const t0 = Date.now();
  await assert.rejects(src.chunk('0x' + '99'.repeat(32)), RateLimited);
  assert.equal(calls.length - n, 4);
  // The first retry waits for the rest of the window in force (any time up to 30 ms); each
  // later one for a whole new window.
  assert.ok(Date.now() - t0 >= 2 * 30 - 5, 'each retry waited for a new window');

  // A content-addressed chunk asked for as such costs one request.
  const m = calls.length;
  assert.deepEqual([...(await src.chunk('0x' + '15'.repeat(32), 'cac'))], [3, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3]);
  assert.deepEqual(calls.slice(m).map((c) => c[0]), ['swarm_readChunk']);

  // The window counts what Freedom counts: a chunk's payload, nothing for a chunk not
  // found, a file's size; and a request for each.
  const q2 = new ReadQueue({ budget: { requests: 100, bytes: 1 << 20, windowMs: 60_000 } });
  const src2 = freedomSource(freedomCaller(workerSide), q2);
  await src2.chunk('0x' + '12'.repeat(32));
  assert.equal(q2.window.bytes, 3);
  assert.equal(await src2.chunk('0x' + '00'.repeat(32)), null);
  await src2.bytes('0x' + '14'.repeat(32), 3);
  assert.deepEqual([q2.window.requests, q2.window.bytes], [3, 6]);
});

test('Freedom unavailable and refused methods', async () => {
  const pageSide = new EventTarget();
  const workerSide = new EventTarget();
  const deliver = (to) => (data) => queueMicrotask(() => to.dispatchEvent(Object.assign(new Event('message'), { data })));
  pageSide.postMessage = deliver(workerSide);
  workerSide.postMessage = deliver(pageSide);
  const swarm = {
    isFreedomBrowser: true,
    async request() {
      throw Object.assign(new Error('off'), { code: 4900, data: { reason: 'provider-disabled' } });
    },
  };
  serveFreedom(pageSide, swarm);
  const call = freedomCaller(workerSide);
  const src = freedomSource(call, new ReadQueue());
  await assert.rejects(src.chunk('0x' + '88'.repeat(32)), Unavailable);
  await assert.rejects(call('swarm_publishData', {}), (e) => e.code === 4200);

  // Freedom on Android refuses `window.swarm` to an http page off loopback: no reads at all.
  const refusing = new EventTarget();
  const worker2 = new EventTarget();
  refusing.postMessage = deliver(worker2);
  worker2.postMessage = deliver(refusing);
  serveFreedom(refusing, { isFreedomBrowser: true, async request() { throw Object.assign(new Error('Origin not permitted'), { code: 4100 }); } });
  const src2 = freedomSource(freedomCaller(worker2), new ReadQueue());
  await assert.rejects(src2.chunk('0x' + '12'.repeat(32)), (e) => e instanceof Unavailable && /origin/.test(e.message));
});

/**
 * A file tree as Swarm builds it (a level that ends in a single reference carries it up,
 * crates/format/src/file.rs `ChunkTree::finish`), under made-up addresses, unique across
 * trees (Freedom checks each chunk's address, not the transport): `{root, chunks}`,
 * `chunks` mapping a hex address to `{span, data}` as `swarm_readChunk` answers.
 */
let fakeAddress = 1;
function fakeTree(file) {
  const chunks = new Map();
  const put = (span, data) => {
    const a = (fakeAddress++).toString(16).padStart(64, '0');
    chunks.set(a, { span, data });
    return a;
  };
  let level = [];
  for (let at = 0; at < file.length || at === 0; at += 4096) {
    const leaf = file.subarray(at, at + 4096);
    level.push({ ref: put(leaf.length, leaf), span: leaf.length });
  }
  while (level.length > 1) {
    const up = [];
    for (let i = 0; i < level.length; i += 128) {
      const kids = level.slice(i, i + 128);
      if (kids.length === 1) {
        up.push(kids[0]);
        continue;
      }
      const data = new Uint8Array(32 * kids.length);
      kids.forEach((k, j) => data.set(Buffer.from(k.ref, 'hex'), 32 * j));
      const span = kids.reduce((n, k) => n + k.span, 0);
      up.push({ ref: put(span, data), span });
    }
    level = up;
  }
  return { root: level[0].ref, chunks };
}

/** A Freedom as on iOS: chunk reads only, `swarm_readData` refused with 4200. */
function iosFreedom(chunks, calls = []) {
  return {
    isFreedomBrowser: true,
    async request({ method, params }) {
      calls.push(method);
      if (method !== 'swarm_readChunk' && method !== 'swarm_readSingleOwnerChunk') {
        throw Object.assign(new Error(`Method not supported: ${method}`), { code: 4200 });
      }
      const c = chunks.get(params.reference ?? params.address);
      if (!c) throw Object.assign(new Error('nf'), { code: -32602, data: { reason: 'chunk_not_found' } });
      return { data: Buffer.from(c.data).toString('base64'), encoding: 'base64', span: c.span };
    },
  };
}

function bridged(swarm) {
  const pageSide = new EventTarget();
  const workerSide = new EventTarget();
  const deliver = (to) => (data) => queueMicrotask(() => to.dispatchEvent(Object.assign(new Event('message'), { data })));
  pageSide.postMessage = deliver(workerSide);
  workerSide.postMessage = deliver(pageSide);
  serveFreedom(pageSide, swarm);
  return freedomCaller(workerSide);
}

test('a Freedom without swarm_readData: files are joined from their chunks', async () => {
  // 147 leaves: a root over two intermediate chunks, the first full (128 leaves).
  const file = Uint8Array.from({ length: 4096 * 146 + 1000 }, (_, i) => (i * 7) & 0xff);
  const { root, chunks } = fakeTree(file);
  const calls = [];
  const queue = new ReadQueue({ budget: { requests: 1000, bytes: 1 << 30, windowMs: 60_000 } });
  const src = freedomSource(bridged(iosFreedom(chunks, calls)), queue);
  const got = await src.bytes('0x' + root, file.length);
  assert.deepEqual(got, file);
  // One `swarm_readData`, refused, then a chunk read for each chunk of the tree.
  assert.deepEqual([calls[0], calls.length], ['swarm_readData', 1 + chunks.size]);
  assert.ok(calls.slice(1).every((m) => m === 'swarm_readChunk'));
  // The refused read cost nothing; each chunk counts its payload, as Freedom counts it.
  const payloads = [...chunks.values()].reduce((n, c) => n + c.data.length, 0);
  assert.deepEqual([queue.window.requests, queue.window.bytes], [1 + chunks.size, payloads]);

  // Once refused, `swarm_readData` is not asked again.
  const small = fakeTree(file.subarray(0, 5000));
  for (const [a, c] of small.chunks) chunks.set(a, c);
  const n = calls.length;
  assert.deepEqual(await src.bytes('0x' + small.root, 5000), file.subarray(0, 5000));
  assert.deepEqual(calls.slice(n), ['swarm_readChunk', 'swarm_readChunk', 'swarm_readChunk']);

  // A root wider than the length asked for is refused before anything else is read.
  const m = calls.length;
  await assert.rejects(src.bytes('0x' + root, file.length - 1), TooLarge);
  assert.equal(calls.length - m, 1);
  // A file not there, or with a chunk of it not there, is not there.
  assert.equal(await src.bytes('0x' + 'ee'.repeat(32), 10), null);
  const leaf = [...small.chunks.keys()][1];
  const kept = small.chunks.get(leaf);
  chunks.delete(leaf);
  assert.equal(await src.bytes('0x' + small.root, 5000), null);
  chunks.set(leaf, kept);
  // A tree whose chunks do not add up is the node's error, not a file.
  chunks.set(leaf, { span: kept.span - 1, data: kept.data.subarray(1) });
  await assert.rejects(src.bytes('0x' + small.root, 5000), NodeError);
  chunks.set(leaf, { span: kept.span, data: kept.data.subarray(1) });
  await assert.rejects(src.bytes('0x' + small.root, 5000), NodeError);
  const rootChunk = small.chunks.get(small.root);
  chunks.set(small.root, { span: rootChunk.span, data: rootChunk.data.subarray(32) });
  await assert.rejects(src.bytes('0x' + small.root, 5000), NodeError);
});

test('a joined file: its root read once, a miss ends the reads, a file over the budget joined', async () => {
  const file = Uint8Array.from({ length: 4096 * 146 + 1000 }, (_, i) => (i * 11) & 0xff);
  const { root, chunks } = fakeTree(file);
  const calls = [];
  const src = freedomSource(bridged(iosFreedom(chunks, calls)), new ReadQueue());
  // As `readFile` reads: the root chunk for its span, then the file. The root is not read again.
  await src.chunk('0x' + root, 'cac');
  assert.deepEqual(await src.bytes('0x' + root, file.length), file);
  assert.equal(calls.filter((m) => m === 'swarm_readChunk').length, chunks.size);

  // A leaf missing at the start: the join has at most 16 reads out, so at most those
  // follow the miss (the root, two intermediate chunks, then leaves).
  const first = [...chunks.keys()][0];
  chunks.delete(first);
  const n = calls.length;
  assert.equal(await src.bytes('0x' + root, file.length), null);
  assert.ok(calls.length - n <= 3 + 16, `${calls.length - n} reads for a file with a leaf missing`);

  // Never more than 16 reads of one join out at once.
  const tree = fakeTree(file);
  const ios = iosFreedom(tree.chunks);
  let out = 0;
  let most = 0;
  const counting = { ...ios, async request(q) {
    if (q.method === 'swarm_readData') return ios.request(q);
    out++;
    most = Math.max(most, out);
    await new Promise((r) => setTimeout(r, 1));
    out--;
    return ios.request(q);
  } };
  const src3 = freedomSource(bridged(counting), new ReadQueue({ maxInFlight: 64 }));
  assert.deepEqual(await src3.bytes('0x' + tree.root, file.length), file);
  assert.ok(most <= 16, `${most} reads out at once`);

  // A level that ends in a single reference carries it up: 128 full leaves and one byte
  // are a root over a full intermediate chunk and a leaf.
  const odd = Uint8Array.from({ length: 4096 * 128 + 1 }, (_, i) => i & 0xff);
  const t = fakeTree(odd);
  assert.deepEqual(t.chunks.get(t.root).data.length, 64);
  assert.deepEqual(await freedomSource(bridged(iosFreedom(t.chunks)), new ReadQueue()).bytes('0x' + t.root, odd.length), odd);

  // A file over the window's byte budget is joined over several windows, without asking
  // for it whole (which the queue would refuse), whatever Freedom offers.
  const { root: r2, chunks: c2 } = fakeTree(file);
  const calls2 = [];
  const whole = iosFreedom(c2, calls2);
  const desktop = { ...whole, async request(q) { if (q.method === 'swarm_readData') { calls2.push(q.method); throw new Error('asked for the whole file'); } return whole.request(q); } };
  const q = new ReadQueue({ budget: { requests: 1000, bytes: 200 * 1024, windowMs: 20 } });
  const src2 = freedomSource(bridged(desktop), q);
  assert.deepEqual(await src2.bytes('0x' + r2, file.length), file);
  assert.ok(!calls2.includes('swarm_readData'));
});

test('a Freedom without a chunk read method is unavailable: the next node', async () => {
  const src = freedomSource(bridged({
    isFreedomBrowser: true,
    async request({ method }) {
      throw Object.assign(new Error(`Method not supported: ${method}`), { code: 4200 });
    },
  }), new ReadQueue({ budget: { requests: 10, bytes: 1 << 20, windowMs: 60_000 } }));
  for (const read of [() => src.chunk('0x' + '12'.repeat(32)), () => src.chunk('0x' + '12'.repeat(32), 'cac'), () => src.bytes('0x' + '12'.repeat(32), 10)]) {
    await assert.rejects(read(), (e) => e instanceof Unavailable && e.reason === METHOD_UNSUPPORTED && /does not offer swarm_read/.test(e.message));
  }
});

test('a Freedom read that never settles ends', async () => {
  const never = () => new Promise(() => {});
  const src = freedomSource(never, new ReadQueue(), { timeoutMs: 20 });
  await assert.rejects(src.chunk('0x' + '12'.repeat(32)), (e) => e instanceof NodeError && /^Freedom Browser: [^:]+ took longer than/.test(e.message));
});

test('a budgeted read over a budget set while it waited is refused at the head', async () => {
  const q = new ReadQueue({ maxInFlight: 1 });
  let release;
  const first = q.run(10, () => new Promise((r) => (release = r)));
  const big = q.run(1000, async () => 'ran', { budgeted: true });
  const small = q.run(10, async () => 'small', { budgeted: true });
  q.setBudget({ requests: 10, bytes: 100, windowMs: 1000 });
  await tick();
  release();
  await first;
  await assert.rejects(big, TooLarge);
  assert.equal(await small, 'small');
});

test('an aborted Freedom call forgets its id and drops the late answer', async () => {
  const port = new EventTarget();
  const sent = [];
  port.postMessage = (m) => sent.push(m);
  const call = freedomCaller(port);
  const ac = new AbortController();
  const p = call('swarm_readChunk', { reference: '00' }, { signal: ac.signal });
  ac.abort(new Error('gave up'));
  await assert.rejects(p, /gave up/);
  // The answer arriving later finds no caller and is ignored.
  port.dispatchEvent(Object.assign(new Event('message'), { data: { type: 'freedom', id: sent[0].id, ok: true, result: {} } }));
});

test('every test config in explorer/configs parses', async () => {
  const { readFileSync, readdirSync } = await import('node:fs');
  const { fileURLToPath } = await import('node:url');
  const dir = fileURLToPath(new URL('../configs/', import.meta.url));
  const files = readdirSync(dir).filter((f) => f.endsWith('.json'));
  assert.ok(files.length >= 3);
  for (const f of files) assert.doesNotThrow(() => parseConfig(readFileSync(dir + f, 'utf8')), f);
});

test('the bee-factory test config parses, and a build embeds it', async () => {
  const { readFileSync, readdirSync, mkdtempSync, rmSync, existsSync } = await import('node:fs');
  const { execFileSync } = await import('node:child_process');
  const { tmpdir } = await import('node:os');
  const repo = new URL('../../', import.meta.url).pathname;
  const file = `${repo}explorer/configs/bee-factory.json`;
  const c = parseConfig(readFileSync(file, 'utf8'));
  assert.equal(c.chain, 1);
  assert.equal(c.node, 'http://localhost:1733');
  // The build needs the module: E2S_WASM, or where cargo puts it (CI's Wasm module job).
  const wasm = process.env.E2S_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm`;
  if (process.env.E2S_WASM) assert.ok(existsSync(wasm), `E2S_WASM names no file: ${wasm}`);
  else if (!existsSync(wasm)) return;
  const out = mkdtempSync(`${tmpdir()}/e2s-site-`);
  try {
    execFileSync('bash', [`${repo}explorer/build.sh`, `${out}/site`], { env: { ...process.env, E2S_CONFIG: file, E2S_WASM: wasm } });
    const page = readFileSync(`${out}/site/index.html`, 'utf8');
    const m = page.match(/<script type="application\/json" id="e2s-config">([\s\S]*?)<\/script>/);
    // Without E2S_VERSION a development build; an invalid version is refused before the
    // earlier build is touched.
    const rel = page.match(/<script type="application\/json" id="e2s-release">([\s\S]*?)<\/script>/);
    assert.equal(JSON.parse(rel[1]).version, null);
    assert.ok(page.includes('<span id="e2s-version">Development build'), 'colophon');
    assert.throws(() => execFileSync('bash', [`${repo}explorer/build.sh`, `${out}/site`],
      { env: { ...process.env, E2S_WASM: wasm, E2S_VERSION: 'v1' }, stdio: 'pipe' }));
    assert.ok(existsSync(`${out}/site/index.html`), 'the earlier build is kept');
    // The colophon's static text is releaseText's.
    const { parseRelease, releaseText } = await import('../src/version.mjs');
    const span = page.match(/<span id="e2s-version">([^<]*)<\/span>/);
    assert.equal(span[1], `${releaseText(parseRelease(rel[1]))}.`);
    assert.deepEqual(parseConfig(m[1]), c);
    // Every file of the release under v/<version>/, named by index.html; nothing at the
    // old unversioned paths, and the version follows the contents.
    const [, version] = page.match(/src="\.\/v\/([0-9a-f]{16})\/src\/main\.mjs"/);
    assert.ok(page.includes(`href="./v/${version}/style.css"`));
    for (const f of ['src/main.mjs', 'src/worker.mjs', 'wasm/lc1.mjs', 'wasm/ethswarm_wasm.wasm', 'style.css']) {
      assert.ok(existsSync(`${out}/site/v/${version}/${f}`), f);
    }
    assert.ok(!existsSync(`${out}/site/style.css`));
    // Every font style.css loads, and its license (site.test.mjs: they are all its url()s).
    for (const [, f] of readFileSync(`${repo}explorer/style.css`, 'utf8').matchAll(/url\("\.\/([^"]+)"\)/g)) {
      assert.ok(existsSync(`${out}/site/v/${version}/${f}`), f);
      assert.ok(existsSync(`${out}/site/v/${version}/${f.replace(/\.woff2$/, '-OFL.txt')}`), f);
    }
    // At the old entry only the shim for a page from before versioned URLs: it reloads.
    const shim = readFileSync(`${out}/site/src/main.mjs`, 'utf8');
    const { runInNewContext } = await import('node:vm');
    const runShim = (href) => {
      const seen = { replaced: [], text: {}, address: null };
      const el = (id) => (id === 'view' || id === 'node' ? { set textContent(t) { seen.text[id] = t; } } : null);
      runInNewContext(shim, {
        URL,
        location: { href, replace: (u) => seen.replaced.push(u) },
        history: { replaceState: (_s, _t, u) => (seen.address = u) },
        fetch: (u, init) => ((seen.fetched = [u, init.cache]), Promise.resolve()),
        document: { getElementById: el },
      });
      return seen;
    };
    const first = runShim('https://x/?a=1#/block/5');
    assert.equal(first.replaced.length, 1);
    assert.match(first.replaced[0], /^https:\/\/x\/\?a=1&e2s-reload=\d+#\/block\/5$/);
    const again = runShim('https://x/?a=1&e2s-reload=1#/');
    assert.deepEqual(again.replaced, []);
    assert.match(again.text.view, /old copy of the explorer/);
    assert.equal(again.text.node, '');
    assert.equal(again.address, 'https://x/?a=1#/'); // the next reload tries once more
    assert.equal(runShim('https://x/?e2s-reload=1#/').address, 'https://x/#/');
    assert.deepEqual(again.fetched, ['/?a=1', 'reload']); // the address read again past the cache
    assert.deepEqual(readdirSync(`${out}/site/src`), ['main.mjs']);
    execFileSync('bash', [`${repo}explorer/build.sh`, `${out}/again`], { env: { ...process.env, E2S_CONFIG: file, E2S_WASM: wasm } });
    assert.ok(existsSync(`${out}/again/v/${version}`), 'the same files give the same version');
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});

// "Use and keep" (keep.mjs) with fakes for the worker, the light client and the store.
function keepWorld({ trust = () => Promise.resolve(), stored = null, setThrows = false, before = { anchor: null, from: null } } = {}) {
  const w = { gen: 0, anchors: [], stored, before };
  w.d = {
    setAnchor: async (a, from) => {
      const g = ++w.gen;
      await null;
      w.anchors.push([a && `${a.period}:${a.root}`, from]);
      return g;
    },
    newest: () => w.gen,
    trust: () => trust(w),
    store: {
      get: () => w.stored,
      set: (v) => {
        if (setThrows) throw Object.assign(new Error('quota'), { name: 'QuotaExceededError' });
        w.stored = v;
      },
      remove: () => {
        w.stored = null;
      },
    },
    before,
  };
  return w;
}
const cp = { period: 7, root: `0x${'ab'.repeat(32)}` };
const other = { period: 6, root: `0x${'cd'.repeat(32)}` };
const err = (name, message) => Object.assign(new Error(message), { name });

test('keep: stored once the light client started from it', async () => {
  const w = keepWorld();
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.equal(r.outcome, 'kept');
  assert.deepEqual(w.stored, { period: 7, root: cp.root, set: 'now' });
});

test('keep: a refused checkpoint is not used, the anchor before comes back', async () => {
  const w = keepWorld({ trust: () => Promise.reject(err('VerifyError', `the bootstrap is for block ${other.root}, not ${cp.root}`)), before: { anchor: other, from: 'link' } });
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.equal(r.outcome, 'refused');
  assert.match(r.notice, /was not used: its bootstrap record does not match it/);
  assert.equal(w.stored, null);
  assert.deepEqual(w.anchors.at(-1), [`6:${other.root}`, 'link']);
});

test('keep: the refused checkpoint was the one in use: the shipped anchor, and it leaves the store', async () => {
  const w = keepWorld({ trust: () => Promise.reject(err('Stale', 'too old')), stored: { ...cp, set: 'then' }, before: { anchor: cp, from: 'remembered' } });
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.equal(r.outcome, 'refused');
  assert.match(r.notice, /no longer kept.*older than the bound.*anchor this release ships/);
  assert.equal(w.stored, null);
  assert.deepEqual(w.anchors.at(-1), [null, null]);
});

test('keep: another failure, or a store that refuses: for this session only', async () => {
  for (const opts of [{ trust: () => Promise.reject(err('Unavailable', 'node down')) }, { setThrows: true }]) {
    const w = keepWorld(opts);
    const r = await keepCheckpoint(cp, 'now', w.d);
    assert.equal(r.outcome, 'session');
    assert.match(r.notice, /holds for this session/);
    assert.equal(w.stored, null);
    assert.deepEqual(w.anchors.at(-1), [`7:${cp.root}`, 'settings']);
  }
});

test('keep: another anchor change meanwhile: nothing stored, nothing said', async () => {
  // During the light client's answer (a reset), and during the roll-back.
  const w = keepWorld({ trust: async (x) => void (x.gen += 1) });
  assert.deepEqual(await keepCheckpoint(cp, 'now', w.d), { outcome: 'superseded', notice: null });
  assert.equal(w.stored, null);
  const v = keepWorld({ trust: () => Promise.reject(err('Stale', 'too old')) });
  const setAnchor = v.d.setAnchor;
  let n = 0;
  v.d.setAnchor = async (a, from) => {
    const g = await setAnchor(a, from);
    if (++n === 2) v.gen += 1; // a link accepted while it rolled back
    return g;
  };
  assert.equal((await keepCheckpoint(cp, 'now', v.d)).outcome, 'superseded');
});

test('keep: a bootstrap not returned is refused; the store keeps another checkpoint', async () => {
  const w = keepWorld({ trust: () => Promise.reject(err('Missing', 'lc1 bootstrap:7 is not there')), stored: { ...other, set: 'then' }, before: { anchor: cp, from: 'settings' } });
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.equal(r.outcome, 'refused');
  assert.match(r.notice, /this node did not return its bootstrap record/);
  assert.deepEqual(w.stored, { ...other, set: 'then' }, 'another checkpoint stays kept');
  assert.doesNotMatch(r.notice, /no longer kept/);
});

test('keep: a broken checkpoint kept earlier leaves the store, whatever is in use', async () => {
  const w = keepWorld({ trust: () => Promise.reject(err('Stale', 'too old')), stored: { ...cp, set: 'then' }, before: { anchor: other, from: 'link' } });
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.equal(r.outcome, 'refused');
  assert.match(r.notice, /not used, and is no longer kept/);
  assert.doesNotMatch(r.notice, /anchor this release ships/);
  assert.equal(w.stored, null);
  assert.deepEqual(w.anchors.at(-1), [`6:${other.root}`, 'link']);
  // A bootstrap this node did not return may be the node's: the kept one stays.
  const m = keepWorld({ trust: () => Promise.reject(err('Missing', 'lc1 bootstrap:7 is not there')), stored: { ...cp, set: 'then' }, before: { anchor: other, from: 'link' } });
  await keepCheckpoint(cp, 'now', m.d);
  assert.deepEqual(m.stored, { ...cp, set: 'then' });
  // The same, for the checkpoint in use: the shipped anchor for now, still kept.
  const u = keepWorld({ trust: () => Promise.reject(err('Missing', 'lc1 bootstrap:7 is not there')), stored: { ...cp, set: 'then' }, before: { anchor: cp, from: 'remembered' } });
  u.d.shipped = other;
  const ru = await keepCheckpoint(cp, 'now', u.d);
  assert.deepEqual(u.stored, { ...cp, set: 'then' });
  assert.doesNotMatch(ru.notice, /no longer kept/);
  assert.match(ru.notice, /anchor this release ships.*stays kept/);
  assert.deepEqual(u.anchors.at(-1), [`6:${other.root}`, 'fallback']);
});

test('keep: a bootstrap not returned for the kept checkpoint in use: the shipped anchor for this visit', async () => {
  const shipped = { period: 5, root: `0x${'ef'.repeat(32)}` };
  const w = keepWorld({ trust: () => Promise.reject(err('Missing', 'lc1 bootstrap:7 is not there')), stored: { ...cp, set: 'then' }, before: { anchor: cp, from: 'remembered' } });
  w.d.shipped = shipped;
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.deepEqual(w.anchors.at(-1), [`5:${shipped.root}`, 'fallback'], 'a session one: no state stored over the kept one');
  assert.match(r.notice, /stays kept/);
  // A broken one whose removal fails is not said to be tried again.
  const b = keepWorld({ trust: () => Promise.reject(err('Stale', 'too old')), stored: { ...cp, set: 'then' }, before: { anchor: cp, from: 'remembered' } });
  b.d.store.remove = () => {
    throw new Error('refused');
  };
  const rb = await keepCheckpoint(cp, 'now', b.d);
  assert.match(rb.notice, /could not be removed/);
  assert.doesNotMatch(rb.notice, /tried again/);
});

test('start: a kept checkpoint broken leaves the store; one whose bootstrap is not returned stays, for the next visit', async () => {
  const shipped = { period: 5, root: `0x${'ef'.repeat(32)}` };
  const world = () => {
    const w = keepWorld({ stored: { ...cp, set: 'then' } });
    w.d.shipped = shipped;
    return w;
  };
  const a = world();
  assert.equal((await checkKept(cp, a.gen, null, a.d)).outcome, 'ok');
  const b = world();
  const rb = await checkKept(cp, b.gen, err('Stale', 'too old'), b.d);
  assert.equal(rb.outcome, 'removed');
  assert.equal(b.stored, null);
  assert.deepEqual(b.anchors.at(-1), [null, null]);
  const c = world();
  const rc = await checkKept(cp, c.gen, err('Missing', 'lc1 bootstrap:7 is not there'), c.d);
  assert.equal(rc.outcome, 'fallback');
  assert.deepEqual(c.stored, { ...cp, set: 'then' });
  assert.deepEqual(c.anchors.at(-1), [`5:${shipped.root}`, 'fallback']);
  const d = world();
  assert.equal((await checkKept(cp, d.gen, err('Unavailable', 'node down'), d.d)).outcome, 'ok', 'another failure: nothing changes');
  const e = world();
  assert.equal((await checkKept(cp, e.gen - 1, err('Stale', 'too old'), e.d)).outcome, 'superseded');
  assert.deepEqual(e.stored, { ...cp, set: 'then' });
});

test('keep: from a fallback, the fallback comes back unless the kept checkpoint is gone', async () => {
  const shipped = { period: 5, root: `0x${'ef'.repeat(32)}` };
  const w = keepWorld({ trust: () => Promise.reject(err('Stale', 'too old')), stored: { ...cp, set: 'then' }, before: { anchor: null, from: 'fallback' } });
  w.d.shipped = shipped;
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.equal(w.stored, null);
  assert.deepEqual(w.anchors.at(-1), [null, null], 'nothing kept any more: the shipped anchor as usual');
  assert.doesNotMatch(r.notice, /started from the anchor this release ships/);
  const v = keepWorld({ trust: () => Promise.reject(err('VerifyError', `the bootstrap is for block ${cp.root}, not ${other.root}`)), stored: { ...cp, set: 'then' }, before: { anchor: null, from: 'fallback' } });
  v.d.shipped = shipped;
  await keepCheckpoint(other, 'now', v.d);
  assert.deepEqual(v.anchors.at(-1), [`5:${shipped.root}`, 'fallback'], 'the kept one is still there: the fallback again');
});

test('keep: from a fallback, the kept checkpoint itself still not returned: the fallback again', async () => {
  const shipped = { period: 5, root: `0x${'ef'.repeat(32)}` };
  const w = keepWorld({ trust: () => Promise.reject(err('Missing', 'lc1 bootstrap:7 is not there')), stored: { ...cp, set: 'then' }, before: { anchor: null, from: 'fallback' } });
  w.d.shipped = shipped;
  const r = await keepCheckpoint(cp, 'now', w.d);
  assert.deepEqual(w.stored, { ...cp, set: 'then' });
  assert.deepEqual(w.anchors.at(-1), [`5:${shipped.root}`, 'fallback']);
  assert.match(r.notice, /This visit goes on from the anchor this release ships/);
});

test("Freedom's connection: read from its capabilities, asked for with swarm_requestAccess", async () => {
  const swarm = (answers) => ({
    calls: [],
    async request({ method }) {
      this.calls.push(method);
      const a = answers[method];
      if (a instanceof Error) throw a;
      return a;
    },
  });
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: false, reason: 'not-connected' } })), false);
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: false, reason: 'no-usable-stamps' } })), true);
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: new Error('4900') })), null);
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: true, reason: null } })), true);
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: undefined })), null);
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: false } })), null);
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: false, reason: 'not-authorized' } })), null);
  for (const reason of ['node-stopped', 'node-not-ready', 'ultra-light-mode', 'no-usable-stamps']) {
    assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: false, reason } })), true, reason);
  }
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: true, reason: 'node-syncing' } })), true);
  // 'not-connected' wins over everything else in the answer.
  assert.equal(await freedomConnected(swarm({ swarm_getCapabilities: { canPublish: true, reason: 'not-connected' } })), false);
  assert.equal(await freedomConnected({ request: () => new Promise(() => {}) }, 20), null);
  const s = swarm({ swarm_requestAccess: { connected: true, origin: 'x', capabilities: ['publish'] } });
  assert.equal(await connectFreedom(s), true);
  assert.deepEqual(s.calls, ['swarm_requestAccess']);
  assert.equal(await connectFreedom(swarm({ swarm_requestAccess: Object.assign(new Error('rejected'), { code: 4001 }) })), false);
  await assert.rejects(connectFreedom(swarm({ swarm_requestAccess: Object.assign(new Error('off'), { code: 4900 }) })));
});

test('the queue takes a larger budget at once: reads held by the smaller one go on', async () => {
  let now = 0;
  const q = new ReadQueue({ budget: { requests: 1, bytes: 1 << 20, windowMs: 50 }, now: () => now });
  const a = q.run(10, async () => 'a', { budgeted: true });
  const b = q.run(10, async () => 'b', { budgeted: true });
  assert.equal(await a, 'a');
  let done = false;
  b.then(() => (done = true));
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(done, false);
  assert.equal(q.waitLeft(), 50);
  now = 20; // the wait ends when its timer does, 30 ms on
  assert.equal(q.waitLeft(), 30);
  q.setBudget({ requests: 5, bytes: 1 << 20, windowMs: 50 });
  assert.equal(q.timer, null);
  assert.equal(q.waitLeft(), 0);
  assert.equal(await b, 'b');
});

test('a release is gone only when the site says its file is not there', async () => {
  const answer = (status) => async () => ({ ok: status >= 200 && status < 300, status });
  assert.equal(await absent('u', answer(200)), false);
  assert.equal(await absent('u', answer(404)), true);
  assert.equal(await absent('u', answer(410)), true);
  for (const s of [405, 429, 500, 503]) assert.equal(await absent('u', answer(s)), null, String(s));
  assert.equal(await absent('u', async () => { throw new TypeError('network'); }), null);
  assert.ok(absentStatus(404) && absentStatus(410) && !absentStatus(500));
  const seen = [];
  await absent('u', async (url, init) => (seen.push(init), { ok: true, status: 200 }));
  assert.equal(seen[0].method, undefined); // GET
  assert.equal(seen[0].cache, 'no-store');
  assert.ok(seen[0].signal instanceof AbortSignal);
  const t = AbortSignal.timeout;
  try {
    delete AbortSignal.timeout;
    const sig = timeoutSignal(10);
    await new Promise((r) => setTimeout(r, 30));
    assert.ok(sig.aborted);
  } finally {
    AbortSignal.timeout = t;
  }
});

test('loading steps: elapsed time, reads and chunk tags', async () => {
  const { elapsed, readsText, chunkTag } = await import('../src/loading.mjs');
  assert.equal(elapsed(420), '0.4 s');
  assert.equal(elapsed(12_300), '12 s');
  assert.equal(elapsed(65_000), '1 min 5 s');
  assert.equal(elapsed(-5), '0.0 s');
  assert.equal(elapsed(9_960), '9.9 s');
  const z = { reads: 10, net: 4, bytes: 4096 };
  assert.equal(readsText(z, z), '');
  assert.equal(readsText(z, { reads: 11, net: 4, bytes: 4096 }), '1 chunk, from this browser');
  assert.equal(readsText(z, { reads: 33, net: 27, bytes: 4096 + 420 * 1024 }), '23 chunks, 420 KiB from Swarm');
  assert.equal(readsText(z, { reads: 33, net: 18, bytes: 4096 + 2048 }), '23 chunks, 2 KiB from Swarm, 9 from this browser');
  assert.equal(chunkTag('0x3fa9c1e2' + '0'.repeat(56)), '3fa9c1e20000…');
  assert.equal(chunkTag(null), '');
});

test('ENS on a chain: what Myotis\'s name trees look up', async () => {
  const { ensOn, ensRefusal, isNormalized } = await import('../src/ens.mjs');
  assert.deepEqual(ensOn(1), { names: true, reverse: true });
  assert.deepEqual(ensOn(100), { names: 'gno', reverse: false });
  assert.deepEqual(ensOn(10200), { names: false, reverse: false });
  assert.equal(ensRefusal(1, 'vitalik.eth'), null);
  assert.equal(ensRefusal(100, 'levvv.gno'), null);
  assert.match(ensRefusal(100, 'vitalik.eth'), /\.gno/);
  assert.match(ensRefusal(1337, 'vitalik.eth'), /no name service/);
  assert.equal(isNormalized('vitalik.eth'), true);
  assert.equal(isNormalized('Vitalik.eth'), false);
  assert.equal(isNormalized('vitalik.eth '), false);
  assert.equal(isNormalized('vİtalik.eth'), null);
});

test('a content hash as its URL: Swarm, IPFS and IPNS; anything else is none', async () => {
  const { contenthashUrl } = await import('../src/ens.mjs');
  // vitalik.eth's record at mainnet block 26,650,000 or so (crates/evm/tests/ens-mainnet.json).
  assert.equal(contenthashUrl('0xe30101701220e9b06476008348f54804525bd8fb96840c32c0b759c13ff1f15b803c22feba53'),
    'ipfs://bafybeihjwbshmaedjd2uqbcslpmpxfuebqzmbn2zye77d4k3qa6cf7v2km');
  assert.equal(contenthashUrl('0xe40101fa011b20' + 'ab'.repeat(32)), 'bzz://' + 'ab'.repeat(32));
  assert.ok(contenthashUrl('0xe50101720024080112' + '11'.repeat(32)).startsWith('ipns://b'));
  for (const bad of ['0x', '0xe40101fa011b20ab', '0xbc0301', 'zz', null, '0xe3010']) assert.equal(contenthashUrl(bad), null, String(bad));
});
