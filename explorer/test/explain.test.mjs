import { test } from 'node:test';
import assert from 'node:assert/strict';
import { explain, markGnosis } from '../src/explain.mjs';

const err = (name, message, extra = {}) => Object.assign(new Error(message), { name, ...extra });
const anchor = { period: 1700, root: '0x' + '11'.repeat(32) };

test("the Gnosis client's failures carry no advice about the mainnet checkpoint", () => {
  for (const a of [null, anchor]) {
    // Its age, worded by the worker: shown as it is.
    const old = "this release's Gnosis anchor is older than the demo's two months (too old): a newer release of the explorer is needed";
    assert.equal(explain(err('Stale', old, { gnosis: 'client', worded: true }), a).message, old);
    // A missing record or one that does not verify: the generic words, never the checkpoint's.
    for (const [name, message] of [['Missing', 'lc1 bootstrap:3852 is not there'], ['VerifyError', 'the bootstrap is for block 9']]) {
      const shown = explain(err(name, message, { gnosis: 'client' }), a);
      assert.doesNotMatch(shown.message, /checkpoint/, `${name} with ${a ? 'a' : 'no'} checkpoint`);
      assert.match(shown.message, /^The Gnosis light client of the postage proofs: /);
      assert.match(shown.message, new RegExp(message));
      assert.equal(shown.gnosis, 'client');
    }
  }
  // The worker's mark: a copy that keeps the name (a refusing Freedom node's `Unavailable`
  // moves the page to the next node) and the fields, the input untouched, `Replaced` as it is.
  const cached = err('Unavailable', '4900', { progress: 3, lags: true });
  const m = markGnosis(cached, 'client');
  assert.deepEqual([m.name, m.message, m.progress, m.lags, m.gnosis, m.cause], ['Unavailable', '4900', 3, true, 'client', cached]);
  assert.equal(cached.gnosis, undefined);
  assert.equal(explain(m, anchor).name, 'Unavailable');
  const replaced = err('Replaced', 'replaced');
  assert.equal(markGnosis(replaced, 'records'), replaced);
  // A message that names the records already is not prefixed twice.
  assert.equal(explain(err('Error', "the Gnosis publisher's postage records do not prove batch ab", { gnosis: 'records' }), null).message, "The Gnosis publisher's postage records do not prove batch ab");
  // The publisher's records are named as such, not the light client.
  assert.match(explain(err('Missing', 'postage:12 is not there', { gnosis: 'records' }), anchor).message, /^The Gnosis publisher's postage records: Not published/);
  // A Stale the worker did not word gets the generic words, still without the checkpoint's.
  assert.doesNotMatch(explain(err('Stale', 'too old', { gnosis: 'records' }), anchor).message, /checkpoint/);
  // Not an object: passed through.
  assert.equal(explain(undefined, anchor), undefined);
});

test("the mainnet light client's age is still explained, with and without a checkpoint", () => {
  assert.match(explain(err('Stale', 'too old'), null).message, /Set a newer checkpoint/);
  assert.match(explain(err('Stale', 'too old'), anchor).message, /The checkpoint you set \(period 1700\) is too old/);
  assert.match(explain(err('Missing', 'lc1 bootstrap:1700 is not there'), anchor).message, /No bootstrap is published for period 1700/);
});
