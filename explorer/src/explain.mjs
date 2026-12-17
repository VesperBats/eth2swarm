// The page's words for the readers' refusals: kept apart from main.mjs, which needs a page,
// so that tests can read them.

import { MISMATCH } from './format.mjs';

/**
 * A failure of the Gnosis light client behind the postage proofs (`gnosis` 'client') or of
 * the publisher's records ('records'), marked for explain() on a copy: the caught error may be
 * shared (a refresh's cached failure). The name is kept (a refusing Freedom node's
 * `Unavailable` moves the page to the next node); `Replaced` passes as it is.
 */
export function markGnosis(e, gnosis) {
  if (e?.name === 'Replaced') return e;
  return Object.assign(new Error(String(e?.message ?? e)), { name: e?.name ?? 'Error', progress: e?.progress ?? null, lags: e?.lags === true, gnosis, cause: e });
}

/**
 * What the page says for the readers' refusals (docs/wasm-readers.md, *Errors*), with
 * `anchor` the checkpoint the user set (`{ period, root }`), or null for the shipped one.
 */
export function explain(e, anchor) {
  if (!e || typeof e !== 'object') return e;
  // The Gnosis client of the postage proofs starts from the release's own anchor: nothing
  // said of the mainnet checkpoint applies to it (its age is worded in the worker). The rest
  // get the generic words, said to be the Gnosis client's; a refusing Freedom node's
  // `Unavailable` keeps its name, which moves the page to the next node.
  if (e.gnosis) {
    if (e.worded) return e;
    // The generic words, except a Stale's, which are the mainnet checkpoint's.
    const plain = e.name === 'Stale' ? e : explain(Object.assign(new Error(e.message), { name: e.name, progress: e.progress ?? null, lags: e.lags === true }), null);
    const whose = e.gnosis === 'records' ? "The Gnosis publisher's postage records" : 'The Gnosis light client of the postage proofs';
    // Not twice, when the message names the records already.
    const named = plain.message.toLowerCase().startsWith(whose.toLowerCase());
    const text = named ? plain.message[0].toUpperCase() + plain.message.slice(1) : `${whose}: ${plain.message}`;
    return Object.assign(new Error(text), { name: e.name, progress: e.progress ?? null, lags: e.lags === true, gnosis: e.gnosis, worded: true });
  }
  const out = (msg) => Object.assign(new Error(msg), { name: e.name, progress: e.progress ?? null, lags: e.lags === true });
  // A checkpoint the user set: its bootstrap record is what refuses it, not the node.
  if (anchor && /bootstrap/.test(e.message ?? '')) {
    const p = anchor.period;
    // The module's message names the published root: not shown, so it is not pasted back in
    // in place of one from a source the user trusts. A chunk that does not verify is the
    // node's, below.
    if (MISMATCH.test(e.message ?? '')) return out(`The checkpoint you set does not match the bootstrap published for period ${p}: that record is for another block, or does not verify for this root. Check its root and period with a source you trust, or go back to the shipped anchor in the settings.`);
    if (e.name === 'Missing' && /lc1 bootstrap:\d+ is not there/.test(e.message ?? '')) return out(`No bootstrap is published for period ${p}, the period of the checkpoint you set: ${e.message}. Set one of another period, or go back to the shipped anchor in the settings.`);
  }
  if (anchor && e.name === 'Stale') {
    return out(`${e.message}. The checkpoint you set (period ${anchor.period}) is too old: set a newer one, or go back to the shipped anchor in the settings.`);
  }
  if (e.name === 'NotPublished') return out('This release names no lc1 owner yet, so there is no light client to start: the datasets are not published.');
  if (e.name === 'Stale') return out(`${e.message}. Set a newer checkpoint from a source you trust in the settings (or open a link with anchor=<period>:<root>), or use a newer release of the explorer.`);
  if (e.name === 'Missing') return out(`Not published on Swarm (yet): ${e.message}. Try again later.`);
  if (e.name === 'OutOfWindow') return out(`Outside this explorer's window: ${e.message}.`);
  if (e.name === 'BelowHead') return out(`Not published as a finalized block yet, and too far below the head to reach from it: ${e.message}.`);
  if (e.name === 'VerifyError') return out(`The data node served something that does not verify, so nothing is shown: ${e.message}.`);
  return e;
}
