import { test } from 'node:test';
import assert from 'node:assert/strict';
import { explain } from '../src/explain.mjs';

const err = (name, message) => Object.assign(new Error(message), { name });
const anchor = { period: 1700, root: '0x' + '11'.repeat(32) };

test("the Gnosis client's failures carry no advice about the mainnet checkpoint", () => {
  for (const a of [null, anchor]) {
    for (const message of [
      "this release's Gnosis anchor is older than the demo's two months (too old): a newer release of the explorer is needed",
      'the Gnosis light client: lc1 bootstrap:3852 is not there',
    ]) {
      const e = err('Gnosis', message);
      const shown = explain(e, a);
      assert.equal(shown.message, message);
      assert.doesNotMatch(shown.message, /checkpoint/);
    }
  }
});

test("the mainnet light client's age is still explained, with and without a checkpoint", () => {
  assert.match(explain(err('Stale', 'too old'), null).message, /Set a newer checkpoint/);
  assert.match(explain(err('Stale', 'too old'), anchor).message, /The checkpoint you set \(period 1700\) is too old/);
  assert.match(explain(err('Missing', 'lc1 bootstrap:1700 is not there'), anchor).message, /No bootstrap is published for period 1700/);
});
