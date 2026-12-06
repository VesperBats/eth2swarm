// "Use and keep" in the settings (docs/explorer-app-plan.md, *Routes*, "Which
// checkpoint"): a checkpoint is kept in this browser only once the light client has
// started from it. Its outside world comes in as `d`, so the flow is tested with fakes
// (test/app.test.mjs):
//
//   d.setAnchor(a, from) -> generation   start over from `a` (null: the shipped anchor)
//   d.newest()           -> generation   the newest anchor change started
//   d.trust()            -> Promise      the light client's answer for the anchor in use
//   d.store              {get(), set(v), remove()}   the kept checkpoint (may throw)
//   d.before             {anchor, from}  the anchor in use before this one ({null, 'fallback'}
//                                        while the shipped one stands in for a kept one)
//   d.shipped            {period, root}  the anchor this release ships
//
// A bootstrap record this node did not return may be the node's moment, so a kept
// checkpoint stays kept then; the visit goes on from the shipped anchor as a session one
// ('fallback'), which stores no state over the kept checkpoint's. A broken one (past the
// bound, or a bootstrap that does not match) leaves the store.

import { anchorBroken, anchorRefused } from './format.mjs';

/** Why a broken checkpoint cannot be used, in a few words. */
export const brokenWhy = (e) => (e?.name === 'Stale' ? 'it is older than the bound the light client starts from' : 'its bootstrap record does not match it');

const same = (a, p) => Boolean(a) && a.period === p.period && a.root === p.root;

/**
 * Starts from checkpoint `p` and keeps it once that worked. `{outcome, notice}`: `kept`;
 * `refused` (not used: the anchor before comes back, or the shipped one if that was this
 * checkpoint; from a fallback, the fallback, or the shipped anchor as usual once the
 * kept checkpoint it stood in for is gone; a kept one leaves the store only when it is broken, never for a record
 * this node did not return); `session` (another failure: it holds for this
 * session, nothing stored); `superseded` (another anchor change came meanwhile: nothing
 * done, nothing said).
 */
export async function keepCheckpoint(p, set, d) {
  const superseded = { outcome: 'superseded', notice: null };
  const gen = await d.setAnchor({ ...p, set }, 'remembered');
  const e = await d.trust().then(() => null, (x) => x);
  if (d.newest() !== gen) return superseded;
  let failed = e;
  if (!e) {
    try {
      d.store.set({ period: p.period, root: p.root, set });
      return { outcome: 'kept', notice: null };
    } catch (x) {
      failed = x;
    }
  }
  const cp = `${p.period}:${p.root}`;
  if (e && anchorRefused(e)) {
    const broken = anchorBroken(e);
    const why = broken ? brokenWhy(e) : 'this node did not return its bootstrap record';
    const fallback = d.before.from === 'fallback';
    const wasInUse = !fallback && same(d.before.anchor, p);
    let dropped = false;
    let keptStill = false;
    try {
      keptStill = same(d.store.get(), p);
    } catch {
      // a store that cannot be read keeps nothing
    }
    if (broken && keptStill) {
      try {
        d.store.remove();
        dropped = true;
      } catch {
        // a store that cannot be written keeps it: said below
      }
    }
    // The anchor before comes back, unless it was this one: then the shipped one, for this
    // visit only while this one stays kept.
    // (From a fallback: it again, unless the kept checkpoint it stood in for was this one
    // and is gone.)
    const [a, from] = fallback ? (dropped ? [null, null] : [d.shipped, 'fallback'])
      : !wasInUse ? [d.before.anchor, d.before.from]
        : !broken && keptStill ? [d.shipped, 'fallback'] : [null, null];
    const back = await d.setAnchor(a, from);
    if (d.newest() !== back) return superseded;
    let tail = '';
    if (wasInUse) tail += ' The light client started from the anchor this release ships.';
    if (fallback && !dropped) tail += ' This visit goes on from the anchor this release ships; the checkpoint kept in this browser is tried again on the next visit.';
    if (keptStill && !dropped && !fallback) tail += broken ? ' It could not be removed from this browser.' : ' It stays kept in this browser, and is tried again on the next visit.';
    return { outcome: 'refused', notice: `The checkpoint ${cp} was not used${dropped ? ', and is no longer kept in this browser' : ''}: ${why}.${tail}` };
  }
  const back = await d.setAnchor({ ...p, set: null }, 'settings'); // nothing stored for it
  if (d.newest() !== back) return superseded;
  const reason = e ? `the light client could not start from it yet (${failed.message || failed.name})` : `the browser refused to store it (${failed.message || failed.name})`;
  return { outcome: 'session', notice: `The checkpoint ${cp} was not kept in this browser: ${reason}. It holds for this session; "Use and keep" can be tried again.` };
}

/**
 * At start, the kept checkpoint `kept` in use (`gen`, its change's generation), once the
 * light client answered `e` (null: it started). `{outcome, notice}`: `ok`; `removed` (broken:
 * it leaves the store, the shipped anchor is used); `fallback` (its bootstrap not returned:
 * the shipped anchor for this visit, still kept); `superseded`.
 */
export async function checkKept(kept, gen, e, d) {
  if (!e || !anchorRefused(e)) return { outcome: 'ok', notice: null };
  if (d.newest() !== gen) return { outcome: 'superseded', notice: null };
  const broken = anchorBroken(e);
  if (broken) {
    try {
      d.store.remove();
    } catch {
      // nothing to remove where nothing can be stored
    }
  }
  const back = await d.setAnchor(broken ? null : d.shipped, broken ? null : 'fallback');
  if (d.newest() !== back) return { outcome: 'superseded', notice: null };
  return broken
    ? { outcome: 'removed', notice: `The checkpoint kept in this browser (period ${kept.period}) was removed, because ${brokenWhy(e)}: the light client started from the anchor this release ships.` }
    : { outcome: 'fallback', notice: `This node did not return the bootstrap record of the checkpoint kept in this browser (period ${kept.period}), so this visit goes on from the anchor this release ships. The checkpoint stays kept, and is tried again on the next visit.` };
}
