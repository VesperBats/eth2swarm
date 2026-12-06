// "Use and keep" in the settings (docs/explorer-app-plan.md, *Routes*, "Which
// checkpoint"): a checkpoint is kept in this browser only once the light client has
// started from it. Its outside world comes in as `d`, so the flow is tested with fakes
// (test/app.test.mjs):
//
//   d.setAnchor(a, from) -> generation   start over from `a` (null: the shipped anchor)
//   d.newest()           -> generation   the newest anchor change started
//   d.trust()            -> Promise      the light client's answer for the anchor in use
//   d.store              {get(), set(v), remove()}   the kept checkpoint (may throw)
//   d.before             {anchor, from}  the anchor in use before this one

import { anchorBroken, anchorRefused } from './format.mjs';

/** Why a broken checkpoint cannot be used, in a few words. */
export const brokenWhy = (e) => (e?.name === 'Stale' ? 'it is older than the bound the light client starts from' : 'its bootstrap record does not match it');

const same = (a, p) => Boolean(a) && a.period === p.period && a.root === p.root;

/**
 * Starts from checkpoint `p` and keeps it once that worked. `{outcome, notice}`: `kept`;
 * `refused` (not used: the anchor before comes back, or the shipped one if that was this
 * checkpoint; a kept one leaves the store only when it is broken, never for a record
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
    const why = e.name === 'Missing' ? 'this node did not return its bootstrap record' : brokenWhy(e);
    const wasInUse = same(d.before.anchor, p);
    // Kept earlier and broken now (not a record this node did not return): it would fail
    // the next visit too.
    let dropped = false;
    let keptStill = false;
    try {
      keptStill = same(d.store.get(), p);
    } catch {
      // a store that cannot be read keeps nothing
    }
    if (anchorBroken(e) && keptStill) {
      try {
        d.store.remove();
        dropped = true;
      } catch {
        // a store that cannot be written keeps it: said below
      }
    }
    const back = await d.setAnchor(wasInUse ? null : d.before.anchor, wasInUse ? null : d.before.from);
    if (d.newest() !== back) return superseded;
    return {
      outcome: 'refused',
      notice: `The checkpoint ${cp} was not used${dropped ? ', and is no longer kept in this browser' : ''}: ${why}.` +
        (wasInUse ? ' The light client started from the anchor this release ships.' : '') +
        (!dropped && keptStill ? ' It stays kept in this browser, and is tried again on the next visit.' : ''),
    };
  }
  const back = await d.setAnchor({ ...p, set: null }, 'settings'); // nothing stored for it
  if (d.newest() !== back) return superseded;
  const reason = e ? `the light client could not start from it yet (${failed.message || failed.name})` : `the browser refused to store it (${failed.message || failed.name})`;
  return { outcome: 'session', notice: `The checkpoint ${cp} was not kept in this browser: ${reason}. It holds for this session; "Use and keep" can be tried again.` };
}
