// The colophon's problem report link (src/feedback.mjs): a prefilled GitHub issue that names
// the page and its state, and no one's private data.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { feedbackUrl, hideHostText, issueText, lightClientText, nodeKey, nodeNamed, pickedPrivate, publicSite, reportedNode, reportedRoute, reportedSite, ISSUE_URL } from '../src/feedback.mjs';
import { GATEWAY, isLoopback, parseNodeUrl } from '../src/node.mjs';

const A = '0x' + 'cd'.repeat(20);
const repo = new URL('../../', import.meta.url).pathname;

test('the route, without a node= value', () => {
  assert.equal(reportedRoute(''), '#/');
  assert.equal(reportedRoute('#'), '#/');
  assert.equal(reportedRoute('#/block/123'), '#/block/123');
  assert.equal(reportedRoute(`#/address/${A}?roles=all`), `#/address/${A}?roles=all`);
  assert.equal(reportedRoute('#/?node=https%3A%2F%2Fmy.node.example'), '#/?node=(given)');
  const anchor = `1927:0x${'5e'.repeat(32)}`;
  assert.equal(reportedRoute(`#/block/1?anchor=${anchor}&node=https://secret.example/x&b=1`),
    `#/block/1?anchor=${anchor}&node=(given)&b=1`, 'the other pairs as given');
  assert.equal(reportedRoute('#/block/1?anchor=1927:0xab'), '#/block/1?(other)', 'an anchor that is none');
  assert.equal(reportedRoute('#/?%6Eode=https://secret.example'), '#/?node=(given)', 'an escaped key');
  assert.equal(reportedRoute('#/?node=https://my.node/?a=1&key=secret'), '#/?node=(given)&(other)', 'a parameter the explorer does not read');
  assert.equal(reportedRoute('#/?node=https://my.node/?x=1&b=token123'), '#/?node=(given)&(other)', 'nor a value');
  assert.equal(reportedRoute(`#/tx/0x${'ab'.repeat(32)}?b=1&i=2&`), `#/tx/0x${'ab'.repeat(32)}?b=1&i=2`, 'an empty pair is dropped');
  assert.equal(reportedRoute(`#/address/${A}?before=10.3&roles=all`), `#/address/${A}?before=10.3&roles=all`);
  assert.equal(reportedRoute(`#/address/${A}?before=99999999999999999999.1`), `#/address/${A}?(other)`, 'a value the explorer does not read');
  assert.equal(reportedRoute('#/https://my-bee.example/api?node=https://my-bee.example/api'), '#/(other)?node=(given)', 'a path the explorer does not read');
  assert.equal(reportedRoute('#/block/my-secret'), '#/block/(other)', 'an argument it refuses');
  assert.equal(reportedRoute('#/name/vitalik.eth'), '#/name/vitalik.eth');
  assert.equal(reportedRoute('#/name/my-bee.example?node=https://my-bee.example', { hide: true }), '#/name/(other)?node=(given)', 'a name beside a node not named');
  assert.equal(reportedRoute('#/block/5', { hide: true }), '#/block/5');
});

test('the data node: named only where it is public or this machine', () => {
  const opts = { gateway: GATEWAY, loopback: isLoopback };
  assert.equal(reportedNode(null, opts), 'not chosen yet');
  assert.match(reportedNode({ kind: 'freedom', why: "Freedom Browser's own node" }, opts), /^Freedom/);
  assert.equal(reportedNode({ kind: 'http', url: GATEWAY, why: 'the public gateway' }, opts), `${GATEWAY} (the public gateway)`);
  assert.match(reportedNode({ kind: 'http', url: 'http://localhost:1633', why: 'chosen for this session' }, opts), /^http:\/\/localhost:1633/);
  const own = { kind: 'http', url: 'https://bee.example', why: 'the node this page was loaded from' };
  assert.equal(reportedNode(own, { ...opts, siteShown: true }), 'https://bee.example (the node this page was loaded from)', 'beside a site that names no one');
  assert.equal(reportedNode(own, opts), 'an http node, not named here (the node this page was loaded from)', 'not beside one that may');
  const build = { kind: 'http', url: 'https://t.example', why: "this build's data node" };
  assert.equal(reportedNode(build, { ...opts, siteShown: true }), "https://t.example (this build's data node)");
  assert.equal(reportedNode(build, opts), "an http node, not named here (this build's data node)", 'its config comes from the site');
  const chosen = reportedNode({ kind: 'http', url: 'https://my-own-bee.example/api', why: 'chosen for this session' }, opts);
  assert.ok(!chosen.includes('my-own-bee'), chosen);
  assert.match(chosen, /^an http node, not named here/);
});

test('the site beside a node not named, and the node key', () => {
  const at = (u) => new URL(u);
  assert.ok(!publicSite(at('https://dirk-node.eth.limo/'), isLoopback), 'an ENS name may name someone');
  assert.ok(publicSite(at('https://eth2swarm.eth.limo/'), isLoopback), "the project's own name");
  const cid = `bah5acgza${'a'.repeat(52)}`;
  assert.ok(publicSite(at(`https://${cid}.bzz.link/`), isLoopback), 'a content address');
  assert.ok(publicSite(at(`https://${cid}.bzz.freedom.baby/`), isLoopback), 'one in Freedom on Android');
  assert.ok(publicSite(at('https://eth2swarm-eth.ens.freedom.baby/'), isLoopback));
  assert.ok(!publicSite(at('https://bzz.link/bzz/dirk.eth/'), isLoopback), 'the bare host serves names in its path');
  assert.ok(publicSite({ protocol: 'bzz:', hostname: cid, origin: 'null' }, isLoopback), 'bzz://<cid> in Freedom');
  assert.ok(publicSite({ protocol: 'bzz:', hostname: 'ab'.repeat(32), origin: 'null' }, isLoopback), 'bzz://<ref>');
  assert.ok(!publicSite({ protocol: 'bzz:', hostname: 'dirk.eth', origin: 'null' }, isLoopback), 'bzz://<name>');
  // The site line: the origin only where it names no one, the path only where it is the
  // root or a content address.
  assert.equal(reportedSite(at('https://eth2swarm.eth.limo/'), isLoopback), 'https://eth2swarm.eth.limo/');
  assert.equal(reportedSite(at(`https://api.gateway.ethswarm.org/bzz/${'ab'.repeat(32)}/`), isLoopback), `https://api.gateway.ethswarm.org/bzz/${'ab'.repeat(32)}/`);
  assert.equal(reportedSite(at('https://api.gateway.ethswarm.org/bzz/dirk.eth/'), isLoopback), 'https://api.gateway.ethswarm.org (path not shown)');
  assert.equal(reportedSite(at(`https://bee.lan.example/bzz/${cid}/`), isLoopback), `another host, not named here; path /bzz/${cid}/`);
  assert.equal(reportedSite(at('https://bee.lan.example/bzz/dirk.eth/'), isLoopback), 'another host, not named here');
  assert.equal(reportedSite(at('https://eth2swarm.eth.limo/index.html'), isLoopback), 'https://eth2swarm.eth.limo/index.html');
  assert.equal(reportedSite(at(`https://api.gateway.ethswarm.org/bzz/${'ab'.repeat(32)}/index.html`), isLoopback), `https://api.gateway.ethswarm.org/bzz/${'ab'.repeat(32)}/index.html`);
  assert.equal(reportedSite(at(`https://api.gateway.ethswarm.org/bzz/${'ab'.repeat(32)}/my-home.example/`), isLoopback), 'https://api.gateway.ethswarm.org (path not shown)', 'a path after the address');
  assert.equal(reportedSite({ protocol: 'bzz:', hostname: cid, origin: 'null', pathname: '/' }, isLoopback), `bzz://${cid}/`);
  assert.ok(!publicSite(at(`https://ba${'a'.repeat(59)}.bzz.link/`), isLoopback), 'a name shaped like a CID, without its prefix');
  assert.ok(!publicSite(at(`https://${cid}a.bzz.link/`), isLoopback), 'nor its length');
  assert.ok(!publicSite(at('https://dirk-node.bzz.link/'), isLoopback), 'an ENS name under bzz.link');
  assert.ok(publicSite(at('https://api.gateway.ethswarm.org/bzz/ab/'), isLoopback));
  assert.ok(publicSite(at('http://localhost:1633/bzz/ab/'), isLoopback));
  assert.ok(publicSite(at('http://127.0.0.1:8080/'), isLoopback));
  assert.ok(!publicSite(at('https://evilethswarm.org/'), isLoopback));
  assert.ok(!publicSite(at('https://bzz.link.evil.example/'), isLoopback));
  assert.ok(!publicSite(at('https://bzz.my-bee.example/bzz/ab/'), isLoopback));
  assert.ok(!publicSite({ hostname: '', origin: 'null' }, isLoopback), 'an opaque origin');
  const picked = (u) => pickedPrivate(u, { gateway: GATEWAY, loopback: isLoopback, parse: parseNodeUrl });
  assert.equal(picked(null), false);
  assert.equal(picked(''), false, 'an empty node= names nothing');
  assert.equal(picked(GATEWAY), false);
  assert.equal(picked('http://localhost:1633'), false);
  assert.equal(picked('https://my-bee.example'), true);
  assert.equal(picked('not a url'), true, 'an unreadable one may still name someone');
  const nopts = { gateway: GATEWAY, loopback: isLoopback, siteShown: true };
  const shownFor = (node) => nodeNamed(node, nopts);
  const gwNode = { kind: 'http', url: GATEWAY, why: 'the public gateway' };
  assert.equal(hideHostText({ siteShown: true, nodeShown: shownFor(gwNode) }), false);
  assert.equal(hideHostText({ siteShown: false, nodeShown: shownFor(gwNode) }), true, 'a site not named, beside the gateway');
  const mine = { kind: 'http', url: 'https://my-bee.example', why: 'chosen for this session' };
  assert.equal(hideHostText({ siteShown: true, nodeShown: shownFor(mine) }), true, 'a node not named');
  assert.equal(reportedNode(mine, nopts).includes('my-bee'), shownFor(mine), 'the text and the decision agree');
  assert.equal(hideHostText({ siteShown: true, nodeShown: true, picked: [false, true] }), true, 'a node tried earlier in the visit');
  assert.equal(shownFor({ kind: 'http', url: 'https://bee.example', why: 'the node this page was loaded from (Freedom refused: off)' }), true, 'a note after the kind');
  assert.equal(shownFor(null), true);
  assert.equal(shownFor({ kind: 'freedom', why: 'x' }), true);
  assert.equal(reportedSite(at(`https://api.gateway.ethswarm.org/bzz/${'ab'.repeat(64)}/`), isLoopback), 'https://api.gateway.ethswarm.org (path not shown)', 'an encrypted reference: its second half is the key');
  assert.equal(reportedSite(at(`https://bee.lan.example/bzz/${'ab'.repeat(64)}/`), isLoopback), 'another host, not named here');
  assert.equal(nodeKey(null), null);
  assert.equal(nodeKey({ kind: 'http', url: GATEWAY, name: 'a' }), nodeKey({ kind: 'http', url: GATEWAY, name: 'b' }), 'the same node');
  assert.notEqual(nodeKey({ kind: 'http', url: GATEWAY }), nodeKey({ kind: 'http', url: 'http://localhost:1633' }));
  assert.notEqual(nodeKey({ kind: 'freedom' }), nodeKey({ kind: 'http', url: '' }));
});

test('the issue: both sections, the state, a node not named left out of every line', () => {
  const { title, body } = issueText({
    release: { version: '1.2.3', commit: 'a'.repeat(40) },
    page: 'block',
    route: '#/block/7',
    origin: 'https://explorer.eth.limo/',
    node: 'an http node, not named here (chosen for this session)',
    chain: 1,
    configRelease: 'webapp-v1.2.3',
    anchor: { period: 1927, from: 'link' },
    lightClient: lightClientText({ slot: 100, epoch: 3, failed: new Error('https://my-own-bee.example/api withheld it') }, true),
    persistent: true,
    userAgent: 'Mozilla/5.0 `test`',
    viewport: '1280×800',
    warnings: ['https://my-own-bee.example/api answered 500', 'gw.my-own-bee.example refused', 'https%3A%2F%2Fmy-own-bee.example'],
    hideNodeText: true,
  });
  assert.equal(title, 'Explorer: problem on the block page');
  assert.equal(issueText({ page: 'block', notFound: true }).title, 'Explorer: problem on the block page (not found)');
  assert.equal(issueText({ page: 'notfound', notFound: true }).title, 'Explorer: problem on a page not found');
  assert.ok(body.includes('### Expected behaviour'));
  assert.ok(body.includes('### Observed behaviour'));
  assert.ok(body.indexOf('### Expected behaviour') < body.indexOf('### Observed behaviour'));
  assert.ok(body.includes(`Version 1.2.3 · commit aaaaaaa (${'a'.repeat(40)})`));
  assert.ok(body.includes('Page: #/block/7'));
  assert.ok(body.includes('Anchor: period 1927 (link)'));
  assert.ok(body.includes('Light client: finalized slot 100, epoch 3; newest answer failed\n'));
  assert.ok(body.includes('Kept in this browser: yes'));
  assert.ok(body.includes("Mozilla/5.0 'test'"), 'no backticks');
  assert.ok(!/my-own-bee/i.test(body), 'no text that names the node: warnings and error messages left out');
  assert.ok(body.includes('Warnings on the page: left out'));
  assert.equal((body.match(/```/g) ?? []).length, 2);
  // Without a node to hide, the warnings, one line each, in the one code block: no mention,
  // image or comment renders.
  const open = issueText({ warnings: ['second\nline', 'x <!-- @someone ![](https://t.example/p.png)', ' '] }).body;
  const fence = open.slice(open.indexOf('```text'));
  assert.ok(fence.includes('- x <!-- @someone') && fence.trimEnd().endsWith('```'));
  assert.ok(open.includes('- second line'), 'a warning is one line');
  assert.equal((open.match(/^- /gm) ?? []).length, 2, 'an empty one is dropped');
  assert.equal((open.match(/```/g) ?? []).length, 2);
});

test('the light client line', () => {
  assert.equal(lightClientText({}), null);
  assert.equal(lightClientText({ syncing: true }), 'syncing');
  assert.equal(lightClientText({ slot: 5, epoch: 0, refreshError: new Error('late') }), 'finalized slot 5, epoch 0; last refresh failed: late');
  assert.equal(lightClientText({ failed: new Error('') }), 'newest answer failed: Error');
  assert.equal(lightClientText({ failed: 4900 }), 'newest answer failed: 4900');
  assert.equal(lightClientText({ failed: {} }), 'newest answer failed: no message');
  assert.equal(lightClientText({ failed: 'gone' }), 'newest answer failed: gone');
  assert.equal(lightClientText({ refreshError: new Error('x'), failed: new Error('y') }, true), 'last refresh failed; newest answer failed');
});

test('the issue: what is not known yet, and a long page cut short', () => {
  const { title, body } = issueText({});
  assert.equal(title, 'Explorer: problem report');
  assert.ok(body.includes('Release: Development build'));
  assert.ok(body.includes('Anchor: the shipped one'));
  assert.ok(body.includes('Light client: no answer yet'));
  assert.ok(body.includes('Kept in this browser: unknown'));
  const long = issueText({ warnings: Array(50).fill('x'.repeat(2000)) }).body;
  assert.ok(long.length <= 6000);
  assert.ok(long.endsWith('…\n```') && !long.includes('……'), 'the code block is closed after a cut');
  // A cut lands after a line's own ellipsis, or inside a surrogate pair: one ellipsis, no
  // half a letter.
  for (let n = 1; n < 400; n++) {
    const b = issueText({ warnings: ['😀'.repeat(n), 'y'.repeat(299 + n), ...Array(30).fill('z'.repeat(400))] }).body;
    assert.ok(!b.includes('……'), `n=${n}`);
    assert.ok(!issueText({ warnings: [`${'w'.repeat(n % 300)}${'…'.repeat(400)}`] }).body.includes('……\n'), `n=${n}: an ellipsis of the text's own`);
    assert.ok(!/[\uD800-\uDBFF](?![\uDC00-\uDFFF])/.test(b), `n=${n}: no lone high surrogate`);
  }
  assert.equal((long.match(/^- x/gm) ?? []).length, 5, 'at most five warnings');
});

test('the URL: the new-issue form with title and body as parameters', () => {
  const u = new URL(feedbackUrl({ page: 'home', route: '#/' }));
  assert.equal(`${u.origin}${u.pathname}`, ISSUE_URL);
  assert.equal(ISSUE_URL, 'https://github.com/VesperBats/eth2swarm/issues/new');
  assert.equal(u.searchParams.get('title'), 'Explorer: problem on the home page');
  assert.ok(u.searchParams.get('body').includes('Page: #/'));
  // Well below the length GitHub refuses, even at the largest body.
  const wide = feedbackUrl({ warnings: Array(50).fill('é'.repeat(2000)) });
  assert.ok(wide.length <= 8000, String(wide.length));
  const wideBody = new URL(wide).searchParams.get('body');
  assert.ok(wideBody.includes('### Observed behaviour'), 'the sections stay');
  assert.ok(wideBody.endsWith('…\n```') && (wideBody.match(/```/g) ?? []).length === 2, 'and the code block is closed');
  assert.ok(!wideBody.includes('……'), 'cut once');
});

test('index.html: the link, opening the empty form without the page code', () => {
  const html = readFileSync(`${repo}explorer/index.html`, 'utf8');
  const m = html.match(/<a id="e2s-feedback" href="([^"]+)"[^>]*>/);
  assert.ok(m, 'the link is in index.html');
  assert.equal(m[1], ISSUE_URL);
  assert.ok(m[0].includes('rel="noopener noreferrer"'), 'no Referer: GitHub does not learn a site the report leaves out');
  // Nor from any other link or read: the policy in <head>, before the first resource.
  const meta = html.indexOf('<meta name="referrer" content="same-origin">');
  assert.ok(meta > 0, 'a referrer policy of same-origin');
  assert.ok(meta < html.indexOf('<link rel="stylesheet"'), 'before the stylesheet');
  assert.ok(meta < html.indexOf('<script'), 'before the first script');
  assert.ok(meta < html.indexOf('</head>'), 'in <head>');
});
