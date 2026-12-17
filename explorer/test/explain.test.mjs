import { test } from 'node:test';
import assert from 'node:assert/strict';
import { explain } from '../src/explain.mjs';

const err = (name, message, extra = {}) => Object.assign(new Error(message), { name, ...extra });
const anchor = { period: 1700, root: '0x' + '11'.repeat(32) };

test("the Gnosis client's failures carry no advice about the mainnet checkpoint", () => {
  for (const a of [null, anchor]) {
    // Its age, worded by the worker: shown as it is.
    const old = "this release's Gnosis anchor is older than the demo's two months (too old): a newer release of the explorer is needed";
    assert.equal(explain(err('Stale', old, { gnosis: true }), a).message, old);
    // A missing record or one that does not verify: the generic words, never the checkpoint's.
    for (const [name, message] of [['Missing', 'lc1 bootstrap:3852 is not there'], ['VerifyError', 'the bootstrap is for block 9']]) {
      const shown = explain(err(name, message, { gnosis: true }), a);
      assert.doesNotMatch(shown.message, /checkpoint/, `${name} with ${a ? 'a' : 'no'} checkpoint`);
      assert.match(shown.message, /^The Gnosis light client of the postage proofs: /);
      assert.match(shown.message, new RegExp(message));
      assert.equal(shown.gnosis, true);
    }
  }
  // A refusing Freedom node keeps its name, which moves the page to the next node.
  assert.equal(explain(err('Unavailable', '4900', { gnosis: true }), anchor).name, 'Unavailable');
});

test("the mainnet light client's age is still explained, with and without a checkpoint", () => {
  assert.match(explain(err('Stale', 'too old'), null).message, /Set a newer checkpoint/);
  assert.match(explain(err('Stale', 'too old'), anchor).message, /The checkpoint you set \(period 1700\) is too old/);
  assert.match(explain(err('Missing', 'lc1 bootstrap:1700 is not there'), anchor).message, /No bootstrap is published for period 1700/);
});
