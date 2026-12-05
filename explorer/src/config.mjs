// The trust configuration in index.html (docs/explorer-app-plan.md, *Trust configuration
// in the HTML*): the chain, the light client's anchor and the dataset owners. It is as
// trusted as the code that reads it; this only checks its shape.

import { parseNodeUrl } from './node.mjs';

const ROOT = /^0x[0-9a-fA-F]{64}$/;
const OWNER = /^0x[0-9a-fA-F]{40}$/;

/** The datasets whose owners the app reads with. */
export const DATASETS = ['blocks1', 'tx1', 'addr1', 'lc1', 'state1'];

/**
 * The config in `text` (the JSON of `<script id="e2s-config">`), checked:
 * `{chain, anchor: {period, root}, owners: {<dataset>: hex | null}, release, node}`.
 * An owner left out or null is a dataset not published yet. `node`, optional, is the data
 * node of a test build (a bee-factory's Bee API, `explorer/configs/`): it comes before the
 * public gateway, which holds none of a test build's data. Throws on anything else.
 */
export function parseConfig(text) {
  let c;
  try {
    c = JSON.parse(text);
  } catch (e) {
    throw new Error(`the config is not JSON: ${e.message}`);
  }
  if (typeof c !== 'object' || c === null) throw new Error('the config is not an object');
  if (!Number.isSafeInteger(c.chain) || c.chain <= 0) throw new Error(`config: not a chain ID: ${c.chain}`);
  const a = c.anchor;
  if (!a || !Number.isSafeInteger(a.period) || a.period < 0 || !ROOT.test(a.root ?? '')) {
    throw new Error('config: the anchor needs a period and a 32-byte root');
  }
  const owners = {};
  for (const [k, v] of Object.entries(c.owners ?? {})) {
    if (!DATASETS.includes(k)) throw new Error(`config: unknown dataset ${k}`);
    if (v !== null && !OWNER.test(v)) throw new Error(`config: the ${k} owner is not an address: ${v}`);
  }
  for (const d of DATASETS) owners[d] = c.owners?.[d] ? c.owners[d].toLowerCase() : null;
  if (c.release !== undefined && typeof c.release !== 'string') throw new Error('config: release is not a string');
  let node = null;
  if (c.node !== undefined && c.node !== null) {
    const p = parseNodeUrl(c.node);
    if (p.error) throw new Error(`config: node: ${p.error}`);
    node = p.url;
  }
  return {
    chain: c.chain,
    anchor: { period: a.period, root: a.root.toLowerCase() },
    owners,
    release: c.release ?? null,
    node,
  };
}
