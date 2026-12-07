// The loading steps (src/loading.mjs) over a small DOM fake: what each step shows, and what
// a screen reader hears. Run with `node --test explorer/test/*.test.mjs`.

import { test } from 'node:test';
import assert from 'node:assert/strict';

class FakeNode {}
class FakeEl extends FakeNode {
  constructor(tag) {
    super();
    this.tag = tag;
    this.children = [];
    this.attrs = {};
    this.className = '';
    this._text = null;
    this.offsetWidth = 0;
    const el = this;
    this.classList = {
      add: (c) => { el.className = [...new Set([...el.className.split(' ').filter(Boolean), c])].join(' '); },
      remove: (c) => { el.className = el.className.split(' ').filter((x) => x && x !== c).join(' '); },
      contains: (c) => el.className.split(' ').includes(c),
    };
  }
  setAttribute(k, v) {
    if (k === 'class') this.className = v;
    else this.attrs[k] = v;
  }
  getAttribute(k) {
    return this.attrs[k] ?? null;
  }
  removeAttribute(k) {
    delete this.attrs[k];
  }
  addEventListener() {}
  append(...cs) {
    this._text = null;
    this.children.push(...cs);
  }
  get textContent() {
    return this._text ?? this.children.map((c) => (typeof c === 'string' ? c : c.textContent)).join('');
  }
  set textContent(v) {
    this.children = [];
    this._text = String(v);
  }
  get isConnected() {
    return true;
  }
  find(pred) {
    if (pred(this)) return this;
    for (const c of this.children) {
      const f = c instanceof FakeEl ? c.find(pred) : null;
      if (f) return f;
    }
    return null;
  }
  findAll(pred, out = []) {
    if (pred(this)) out.push(this);
    for (const c of this.children) if (c instanceof FakeEl) c.findAll(pred, out);
    return out;
  }
}
globalThis.Node = FakeNode;
globalThis.document = {
  createElement: (tag) => new FakeEl(tag),
  createTextNode: (t) => String(t),
};

const { steps } = await import('../src/loading.mjs');

function setup() {
  let a = { reads: 0, net: 0, bytes: 0, last: null };
  let t = 0;
  const s = steps({ activity: () => a, now: () => t });
  const live = s.el.find((e) => e.attrs['aria-live'] === 'polite');
  const items = () => s.el.findAll((e) => e.tag === 'li');
  return { s, live, items, set: (x) => { a = { ...a, ...x }; }, clock: (ms) => { t += ms; } };
}

test('loading steps: a step runs, counts its own reads, and ends', () => {
  const { s, live, items, set, clock } = setup();
  const lc = s.add('Light client', 'from the anchor');
  const page = s.add('Block 1', 'its header');
  assert.deepEqual(items().map((li) => li.className), ['step pending', 'step pending']);
  set({ reads: 5, net: 5, bytes: 100 });
  lc.start();
  assert.equal(live.textContent, 'Light client…');
  assert.equal(items()[0].className, 'step active');
  assert.equal(items()[0].attrs['aria-current'], 'step');
  set({ reads: 8, net: 7, bytes: 2148, last: '0x' + 'ab'.repeat(32) });
  clock(400);
  lc.showMeter();
  const meter = items()[0].find((e) => e.className === 'meter');
  assert.equal(meter.textContent, '0.4 s · 3 chunks, 2 KiB from Swarm, 1 from this browser');
  lc.done('block 9 finalized');
  assert.equal(items()[0].className, 'step done');
  assert.equal(items()[0].attrs['aria-current'], undefined);
  assert.match(meter.textContent, /^block 9 finalized · 0\.4 s/);
  // The end and the next start in one task: one message.
  page.start();
  assert.equal(live.textContent, 'Light client: done, block 9 finalized. Block 1…');
  s.failActive('stopped');
  assert.equal(items()[1].className, 'step failed');
  assert.equal(live.textContent, 'Block 1: failed, stopped');
  s.freeze();
});

test('loading steps: an end read on its own is not joined to a later start; freeze stops them', async () => {
  const { s, live, items } = setup();
  const a = s.add('A');
  const b = s.add('B');
  a.start();
  a.done();
  assert.equal(live.textContent, 'A: done');
  await new Promise((r) => setTimeout(r, 5));
  b.start();
  assert.equal(live.textContent, 'B…', 'a start in a later task is said alone');
  s.freeze();
  assert.equal(s.frozen, true);
  const c = s.add('C');
  c.start();
  assert.equal(items()[2].className, 'step pending', 'a frozen list starts no step');
  b.done(); // done after freeze still ends the step it ran
  assert.equal(items()[1].className, 'step done');
});

test('loading steps: start ends the step running before it', () => {
  const { s, items } = setup();
  const a = s.add('A');
  const b = s.add('B');
  a.start();
  b.start();
  assert.deepEqual(items().map((li) => li.className), ['step done', 'step active']);
  s.freeze();
});
