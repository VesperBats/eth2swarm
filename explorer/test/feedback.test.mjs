// The colophon's problem report link (src/feedback.mjs): a prefilled GitHub issue that names
// the page and its state, and no one's private data.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { feedbackUrl, issueText, reportedNode, reportedRoute, ISSUE_URL } from '../src/feedback.mjs';
import { GATEWAY, isLoopback } from '../src/node.mjs';

const A = '0x' + 'cd'.repeat(20);
const repo = new URL('../../', import.meta.url).pathname;

test('the route, without a node= value', () => {
  assert.equal(reportedRoute(''), '#/');
  assert.equal(reportedRoute('#'), '#/');
  assert.equal(reportedRoute('#/block/123'), '#/block/123');
  assert.equal(reportedRoute(`#/address/${A}?roles=all`), `#/address/${A}?roles=all`);
  assert.equal(reportedRoute('#/?node=https%3A%2F%2Fmy.node.example'), '#/?node=(given)');
  assert.equal(reportedRoute('#/block/1?anchor=1927:0xab&node=https://secret.example/x&b=1'),
    '#/block/1?anchor=1927:0xab&node=(given)&b=1', 'the other pairs as given');
  assert.equal(reportedRoute('#/?%6Eode=https://secret.example'), '#/?node=(given)', 'an escaped key');
  assert.equal(reportedRoute('#/?node=https://my.node/?a=1&key=secret'), '#/?node=(given)&(other)', 'a parameter the explorer does not read');
});

test('the data node: named only where it is public or this machine', () => {
  const opts = { gateway: GATEWAY, loopback: isLoopback };
  assert.equal(reportedNode(null, opts), 'not chosen yet');
  assert.match(reportedNode({ kind: 'freedom', why: "Freedom Browser's own node" }, opts), /^Freedom/);
  assert.equal(reportedNode({ kind: 'http', url: GATEWAY, why: 'the public gateway' }, opts), `${GATEWAY} (the public gateway)`);
  assert.match(reportedNode({ kind: 'http', url: 'http://localhost:1633', why: 'chosen for this session' }, opts), /^http:\/\/localhost:1633/);
  assert.match(reportedNode({ kind: 'http', url: 'https://bee.example', why: 'the node this page was loaded from' }, opts), /^https:\/\/bee\.example/);
  const chosen = reportedNode({ kind: 'http', url: 'https://my-own-bee.example/api', why: 'chosen for this session' }, opts);
  assert.ok(!chosen.includes('my-own-bee'), chosen);
  assert.match(chosen, /^an http node, not named here/);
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
    lightClient: 'finalized slot 100, epoch 3',
    persistent: true,
    userAgent: 'Mozilla/5.0 `test`',
    viewport: '1280×800',
    warnings: ['https://my-own-bee.example/api answered 500', 'second\nline', 'MY-OWN-BEE.example refused', 'x <!-- @someone ![](https://t.example/p.png)'],
    redact: ['my-own-bee.example', 'https://my-own-bee.example/api'],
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
  assert.ok(body.includes('Light client: finalized slot 100, epoch 3'));
  assert.ok(body.includes('Kept in this browser: yes'));
  assert.ok(body.includes("Mozilla/5.0 'test'"), 'no backticks');
  assert.ok(!/my-own-bee/i.test(body), 'the node is redacted, in any case');
  assert.ok(body.includes('- (node) refused'));
  // Only where it stands as a whole: a short host does not eat every word it is part of.
  const short = issueText({ node: 'an http node, not named here (chosen for this session)', warnings: ['bee.ex answered', 'bee.example answered'], redact: ['bee.ex'] }).body;
  assert.ok(short.includes('- (node) answered') && short.includes('- bee.example answered') && short.includes('an http node'));
  // What the page filled in stands in one code block: no mention, image or comment renders.
  const fence = body.slice(body.indexOf('```text'));
  assert.ok(fence.includes('@someone') && fence.trimEnd().endsWith('```'));
  assert.equal((body.match(/```/g) ?? []).length, 2);
  assert.ok(body.includes('- (node) answered 500'));
  assert.ok(body.includes('- second line'), 'a warning is one line');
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
  assert.ok(long.endsWith('…\n```'), 'the code block is closed after a cut');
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
  assert.ok(wideBody.endsWith('\n```') && (wideBody.match(/```/g) ?? []).length === 2, 'and the code block is closed');
});

test('index.html: the link, opening the empty form without the page code', () => {
  const html = readFileSync(`${repo}explorer/index.html`, 'utf8');
  const m = html.match(/<a id="e2s-feedback" href="([^"]+)"[^>]*>/);
  assert.ok(m, 'the link is in index.html');
  assert.equal(m[1], ISSUE_URL);
  assert.ok(m[0].includes('rel="noopener"'));
});
