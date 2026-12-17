// Whether the next render of a reading page shows its loading steps although it redraws the
// page already drawn (issue 177): after the user changed the anchor or the data node, the
// light client syncs anew, which can take minutes. A generation, not a flag, so that a render
// that was still reading when a change came cannot clear it.
//
// `bump()` at a change; a reading render takes `read()` when it picks its loader (steps when
// it is not 0) and calls `drew(seen)` when it draws, which clears only the generation it read.

export class Resync {
  #gen = 0;
  #pending = 0;

  /** A change of anchor or node: the next reading render shows its steps. */
  bump() {
    this.#pending = ++this.#gen;
  }

  /** The pending generation (0: none), for a render picking its loader. */
  read() {
    return this.#pending;
  }

  /** A render drew with generation `seen`: cleared, unless a newer change came meanwhile. */
  drew(seen) {
    if (seen && this.#pending === seen) this.#pending = 0;
  }
}
