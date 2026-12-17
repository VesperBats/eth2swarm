import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Resync } from '../src/resync.mjs';

test('a change shows steps once, at the render that draws with it', () => {
  const r = new Resync();
  assert.equal(r.read(), 0, 'nothing pending at first');
  r.bump();
  const seen = r.read();
  assert.ok(seen > 0);
  r.drew(seen);
  assert.equal(r.read(), 0);
});

test('a change during a render that was already reading survives that render', () => {
  const r = new Resync();
  const before = r.read(); // a render starts reading with nothing pending
  r.bump(); // the user changes the anchor meanwhile
  r.drew(before); // that render draws
  assert.ok(r.read() > 0, 'the next render still shows steps');
});

test('a render that read a change, then a newer one came: only the newer survives', () => {
  const r = new Resync();
  r.bump();
  const first = r.read();
  r.bump();
  r.drew(first);
  const second = r.read();
  assert.ok(second > first);
  r.drew(second);
  assert.equal(r.read(), 0);
});

test('a superseded render clears nothing; a page that does not read leaves it pending', () => {
  const r = new Resync();
  r.bump();
  // A render read it and was replaced before drawing: it never calls drew.
  r.read();
  // A settings page draws without reading it.
  r.drew(0);
  assert.ok(r.read() > 0);
});
