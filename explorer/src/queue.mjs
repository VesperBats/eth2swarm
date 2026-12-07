// The worker's read queue (docs/explorer-app-plan.md, *Code layout in the browser*): at
// most 16 requests in flight, every answer read as a stream and dropped once it passes
// its object's cap, and at most 64 MiB reserved over all requests in flight, so an
// oversized answer cannot exhaust the worker before its reference is checked. In Freedom
// Browser it also keeps to the origin's read budget (*Freedom Browser*).

/** Caps for what a read may return, in bytes. */
export const CAP = {
  /** A SOC through `/chunks`: identifier ‖ signature ‖ span ‖ payload (`Bee::get_chunk`). */
  soc: 32 + 65 + 8 + 4096,
  /** A content-addressed chunk: span ‖ payload. */
  chunk: 8 + 4096,
};

export const MAX_IN_FLIGHT = 16;
export const MAX_BYTES_IN_FLIGHT = 64 * 1024 * 1024;

/** Freedom Browser's permission-free read budget per origin, per fixed 60 s window. */
export const FREEDOM_BUDGET = {
  unconnected: { requests: 120, bytes: 512 * 1024, windowMs: 60_000 },
  connected: { requests: 600, bytes: 5 * 1024 * 1024, windowMs: 60_000 },
};

/** An answer longer than its cap. */
export class TooLarge extends Error {
  constructor(message) {
    super(message);
    this.name = 'TooLarge';
  }
}

/** The body of `response`, at most `cap` bytes; throws `TooLarge` and cancels the stream past it. */
export async function readCapped(response, cap) {
  const declared = response.headers?.get?.('content-length');
  if (declared !== null && declared !== undefined && Number(declared) > cap) {
    await response.body?.cancel().catch(() => {});
    throw new TooLarge(`the answer declares ${declared} bytes, more than the ${cap} expected`);
  }
  if (!response.body) return new Uint8Array(0);
  const reader = response.body.getReader();
  const parts = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.length;
    if (total > cap) {
      await reader.cancel().catch(() => {});
      throw new TooLarge(`the answer is longer than the ${cap} bytes expected`);
    }
    parts.push(value);
  }
  const out = new Uint8Array(total);
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

/**
 * Runs reads in priority order (lower first, then in order of arrival) within the limits:
 * `maxInFlight` requests, `maxBytes` reserved by their caps, and an optional `budget`
 * `{requests, bytes, windowMs}`: a fixed window starting at its first read, as Freedom
 * counts it. Only reads run with `budgeted` (Freedom's) count against it, so a node switch
 * never puts a Bee read under Freedom's budget. A budgeted read that would cross it waits
 * for the next window; one whose cap alone is over it is refused with `TooLarge`, when it
 * joins or, if the budget changed meanwhile, when it reaches the head of the queue. `onWait(ms)` is told when reads wait for a
 * window, with the milliseconds left in it; `onUse()` when what the window used changes
 * (`usage()`).
 */
export class ReadQueue {
  constructor({
    maxInFlight = MAX_IN_FLIGHT,
    maxBytes = MAX_BYTES_IN_FLIGHT,
    budget = null,
    now = () => Date.now(),
    onWait = () => {},
    onUse = () => {},
  } = {}) {
    this.maxInFlight = maxInFlight;
    this.maxBytes = maxBytes;
    this.budget = budget;
    this.now = now;
    this.onWait = onWait;
    this.onUse = onUse;
    this.waiting = [];
    this.inFlight = 0;
    this.bytesInFlight = 0;
    this.seq = 0;
    this.window = null; // {start, requests, bytes}
    this.timer = null;
    this.timerAt = 0; // when the armed wait ends
  }

  /**
   * Replaces the budget: on a node change (null for a Bee API) and on Freedom's
   * connection. The window carries on, since Freedom counts per origin, not per choice.
   * A wait armed under the old budget is dropped: the pump arms a new one (and says so
   * through `onWait`) if reads still wait under the new budget.
   */
  setBudget(budget) {
    if (budget === this.budget) return;
    this.budget = budget;
    clearTimeout(this.timer);
    this.timer = null;
    this.onUse();
    this.#pump();
  }

  /**
   * Runs `fn()` once a slot is free, with `cap` bytes reserved for its answer; resolves to
   * what it returns. `priority`: lower runs first (the page in front is 0). `budgeted`:
   * the read counts against the budget. `used(value)`: the bytes the node counted for the
   * answer, when it counts fewer than `cap` (Freedom counts a chunk's payload, and nothing
   * for a chunk it did not find): the rest goes back to the window it was taken from.
   */
  run(cap, fn, { priority = 0, budgeted = false, used = null } = {}) {
    if (!(cap > 0)) return Promise.reject(new TypeError(`a read needs a cap: ${cap}`));
    if (cap > this.maxBytes) {
      return Promise.reject(new TooLarge(`a read of up to ${cap} bytes is over the ${this.maxBytes} bytes in flight at most`));
    }
    if (budgeted && this.budget && cap > this.budget.bytes) return Promise.reject(this.#overBudget(cap));
    return new Promise((resolve, reject) => {
      this.waiting.push({ cap, fn, priority, budgeted, used, seq: this.seq++, resolve, reject });
      this.waiting.sort((a, b) => a.priority - b.priority || a.seq - b.seq);
      this.#pump();
    });
  }

  /** Milliseconds reads still wait for the budget window to end (0 when none wait for it). */
  waitLeft() {
    return this.timer ? Math.max(0, this.timerAt - this.now()) : 0;
  }

  /**
   * What the budgeted reads used of the current window: `{requests, bytes, budget, msLeft}`
   * (nothing used once the window has ended), or null without a budget.
   */
  usage() {
    if (!this.budget) return null;
    const msLeft = this.windowLeft();
    const w = msLeft > 0 ? this.window : null;
    return { requests: w?.requests ?? 0, bytes: w?.bytes ?? 0, budget: this.budget, msLeft };
  }

  /** Milliseconds until the current budget window ends (0 without a budget or a window). */
  windowLeft() {
    if (!this.budget || !this.window) return 0;
    return Math.max(0, this.window.start + this.budget.windowMs - this.now());
  }

  /** Starts a new window now (after the node said the budget was spent, ahead of our own count). */
  spent() {
    if (!this.budget) return;
    const now = this.now();
    // Freedom counts its own window, which need not match ours: if ours has ended, the
    // node's is the one that is spent, so a fresh window starts now, full.
    if (!this.window || now >= this.window.start + this.budget.windowMs) this.window = { start: now, requests: 0, bytes: 0 };
    this.window.requests = this.budget.requests;
    this.onUse();
    this.#pump();
  }

  #pump() {
    while (this.waiting.length && this.inFlight < this.maxInFlight) {
      const next = this.waiting[0];
      if (this.inFlight > 0 && this.bytesInFlight + next.cap > this.maxBytes) return;
      if (next.budgeted && this.budget) {
        if (next.cap > this.budget.bytes) {
          this.waiting.shift();
          next.reject(this.#overBudget(next.cap));
          continue;
        }
        if (!this.#charge(next.cap)) return;
      }
      this.waiting.shift();
      this.inFlight++;
      this.bytesInFlight += next.cap;
      const charged = next.budgeted && this.budget ? this.window : null;
      Promise.resolve()
        .then(next.fn)
        .then((value) => {
          if (charged && next.used) this.#refund(charged, next.cap, next.used(value));
          return value;
        })
        .then(next.resolve, next.reject)
        .finally(() => {
          this.inFlight--;
          this.bytesInFlight -= next.cap;
          this.#pump();
        });
    }
  }

  // Gives back what a read reserved beyond what the node counted, to the window it was
  // charged in (a later window owes nothing). Never below what the window spent.
  #refund(window, cap, used) {
    const back = cap - Math.max(0, Number(used) || 0);
    if (!(back > 0) || window !== this.window) return;
    window.bytes = Math.max(0, window.bytes - back);
    this.onUse();
    this.#pump();
    // The bytes given back let the reads a wait was announced for go out (no budgeted read
    // waits, or the first one fits the window now): no wait now.
    if (this.timer && this.#fitsOrNone()) {
      clearTimeout(this.timer);
      this.timer = null;
      this.onWait(0);
    }
  }

  // No budgeted read waits, or the first one would fit the current window.
  #fitsOrNone() {
    const next = this.waiting.find((r) => r.budgeted);
    if (!next || !this.budget) return true;
    const w = this.window;
    if (!w || this.now() >= w.start + this.budget.windowMs) return true;
    return w.requests + 1 <= this.budget.requests && w.bytes + next.cap <= this.budget.bytes;
  }

  #overBudget(cap) {
    return new TooLarge(`a read of up to ${cap} bytes is over the node's budget of ${this.budget.bytes}`);
  }

  // Counts a read against the budget window, or arranges a retry when the window ends.
  #charge(cap) {
    const now = this.now();
    const { requests, bytes, windowMs } = this.budget;
    if (!this.window || now >= this.window.start + windowMs) this.window = { start: now, requests: 0, bytes: 0 };
    if (this.window.requests + 1 <= requests && this.window.bytes + cap <= bytes) {
      this.window.requests++;
      this.window.bytes += cap;
      this.onUse();
      return true;
    }
    const left = this.window.start + windowMs - now;
    if (!this.timer) {
      this.onWait(left);
      this.timerAt = now + left;
      this.timer = setTimeout(() => {
        this.timer = null;
        this.#pump();
      }, left);
    }
    return false;
  }
}
