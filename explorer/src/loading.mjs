// The loading steps a page shows while it reads: what is being read and checked, one step
// after the other, with the reads each step made as they happen (the worker's `activity`
// events). The page shows nothing it has not verified, so these steps are what a visitor
// waits for: they name them instead of a bare "Loading…".

import { h } from './dom.mjs';
import { size } from './format.mjs';

/** How long a step has run: `0.4 s`, `12 s`, `1 min 5 s`. */
export function elapsed(ms) {
  const s = Math.floor(Math.max(0, ms) / 100) / 10;
  if (s < 10) return `${s.toFixed(1)} s`;
  if (s < 60) return `${Math.floor(s)} s`;
  return `${Math.floor(s / 60)} min ${Math.floor(s % 60)} s`;
}

/**
 * What a step's reads were, from the activity counters at its start (`from`) and now
 * (`to`), both `{reads, net, bytes}`: `''` for none, else e.g. `23 chunks, 410 KiB from
 * Swarm` or `9 chunks, from this browser`.
 */
export function readsText(from, to) {
  const reads = to.reads - from.reads;
  const net = to.net - from.net;
  const bytes = to.bytes - from.bytes;
  if (reads <= 0) return '';
  const what = `${reads} ${reads === 1 ? 'chunk' : 'chunks'}`;
  if (net <= 0) return `${what}, from this browser`;
  if (net < reads) return `${what}, ${size(bytes)} from Swarm, ${reads - net} from this browser`;
  return `${what}, ${size(bytes)} from Swarm`;
}

/** The short form of a chunk address for the ticker, its first 12 hex digits: `3fa9c1e20a4b…`. */
export const chunkTag = (hex) => (hex ? `${hex.replace(/^0x/, '').slice(0, 12)}…` : '');

const ZERO = { reads: 0, net: 0, bytes: 0, last: null };

/**
 * A list of steps. `activity()` gives the worker's newest counters; `watch(fn)` calls
 * `fn` on each new one and returns a function that stops it.
 * Returns `{el, add(title, detail), failActive(note), freeze()}`; `add` returns a step
 * `{start(), done(note), fail(note), detail(text)}`.
 */
export function steps({ activity = () => ZERO, watch = () => () => {}, now = () => performance.now() } = {}) {
  const list = h('ol', { class: 'steps' });
  // Read aloud: a step's start and end only (`say`), not the counters, which change ten
  // times a second and are hidden from screen readers.
  const status = h('p', { class: 'sr-only', 'aria-live': 'polite' });
  const say = (text) => {
    status.textContent = text;
  };
  // A step's end not yet joined to the next start: a polite region reads the newest text
  // only, so a step that ends and the next that starts in the same task (the callers end
  // one and start the next with no await between) are one message. `{text}`, kept by
  // identity until the task is over.
  let ended = null;
  // `aria-busy` on the list only: a live region inside a busy element may be held back.
  list.setAttribute('aria-busy', 'true');
  const el = h('section', { class: 'loading' },
    h('p', { class: 'steps-head' }, 'Reading from Swarm, verifying in this browser'),
    list, status);
  const all = [];
  let active = null;
  let timer = null;
  let frozen = false;

  const tick = () => {
    if (!active || !el.isConnected) return;
    active.showMeter();
  };
  const unwatch = watch((a) => {
    if (!active || !el.isConnected) return;
    active.showMeter(a);
  });

  function add(title, detail = '') {
    const dot = h('span', { class: 'dot', 'aria-hidden': 'true' });
    const detailEl = h('span', { class: 'detail' }, detail);
    const meter = h('span', { class: 'meter' });
    const chunk = h('code', { class: 'chunk', 'aria-hidden': 'true' });
    const li = h('li', { class: 'step pending' }, dot,
      h('div', { class: 'body' }, h('span', { class: 'title' }, title), detailEl, h('span', { class: 'live', 'aria-hidden': 'true' }, meter, chunk)));
    list.append(li);
    let from = null;
    let started = 0;
    let lastShown = null;
    const step = {
      start() {
        if (frozen) return step;
        active?.done();
        active = step;
        from = { ...activity() };
        started = now();
        li.className = 'step active';
        li.setAttribute('aria-current', 'step');
        say(ended ? `${ended.text}. ${title}…` : `${title}…`);
        ended = null;
        step.showMeter();
        timer ??= setInterval(tick, 100);
        return step;
      },
      showMeter(a = activity()) {
        const reads = readsText(from, a);
        meter.textContent = [elapsed(now() - started), reads].filter(Boolean).join(' · ');
        if (a.last && a.last !== lastShown && a.reads > from.reads) {
          lastShown = a.last;
          chunk.textContent = chunkTag(a.last);
          // The tag flashes on each new chunk: the animation restarts.
          chunk.classList.remove('flash');
          void chunk.offsetWidth;
          chunk.classList.add('flash');
        }
      },
      detail(text) {
        detailEl.textContent = text;
        return step;
      },
      done(note) {
        if (from === null || !li.classList.contains('active')) return step;
        step.showMeter();
        finish('done', note);
        return step;
      },
      fail(note) {
        if (from === null) started = now();
        from ??= { ...activity() };
        finish('failed', note);
        return step;
      },
    };
    function finish(state, note) {
      li.className = `step ${state}`;
      li.removeAttribute('aria-current');
      chunk.textContent = '';
      if (note) meter.textContent = [note, meter.textContent].filter(Boolean).join(' · ');
      const mine = { text: `${title}: ${state === 'done' ? 'done' : 'failed'}${note ? `, ${note}` : ''}` };
      ended = mine;
      say(mine.text);
      // Joined only to a start in the same task; after it, it was read on its own.
      setTimeout(() => {
        if (ended === mine) ended = null;
      }, 0);
      if (active === step) active = null;
    }
    all.push(step);
    return step;
  }

  return {
    el,
    add,
    /** Marks the step running now failed (a read threw), with `note`. */
    failActive(note) {
      active?.fail(note);
    },
    /** Stops the counters and the clock; steps not started stay as they are. */
    freeze() {
      frozen = true;
      clearInterval(timer);
      timer = null;
      unwatch();
      list.setAttribute('aria-busy', 'false');
    },
    get steps() {
      return all;
    },
    /** Whether `freeze` ran: its steps no longer start. */
    get frozen() {
      return frozen;
    },
  };
}
