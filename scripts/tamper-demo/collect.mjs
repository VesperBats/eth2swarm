// The tamper demo's first step (docs/tamper-demo.md): reads, with the explorer's own readers,
// what the demo's pages read from the honest datasets, and writes every single owner chunk
// (SOC) they read to a JSON file, so that forge.py can sign copies of them, some altered,
// under a test key of its own. Content-addressed files (bodies, receipts, proofs, pages) are
// not copied: a copied record names the same file, which the node already holds.
//
//   node collect.mjs <repo> <bee> <plan.json> <out.json>
//
// <repo> (absolute or relative to the working directory) holds crates/wasm/js, with addr1.mjs
// for a plan that names addresses; E2S_WASM names the wasm module. The plan:
//   {"chain": 1, "owner": "0x…", "anchor": {"period": …, "root": "0x…"},
//    "blocks": [n, …], "recent": 10, "addresses": ["0x…"], "extraHeaders": [n, …]}
// `blocks`: header, body and receipts read and verified; `recent`: the home page's newest
// headers; `addresses`: every addr1 entry of each, and the header of each entry's block;
// `extraHeaders`: header records copied as they are (a block a forged entry points to).

import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [repo, bee, planFile, outFile] = process.argv.slice(2);
if (!outFile) throw new Error('usage: node collect.mjs <repo> <bee> <plan.json> <out.json>');
const plan = JSON.parse(readFileSync(planFile, 'utf8'));
const js = (m) => import(pathToFileURL(resolve(repo, 'crates/wasm/js', m)).href);
const { load, hex } = await js('e2s.mjs');
const { sync, checkSummaries } = await js('lc1.mjs');
const { Blocks1 } = await js('blocks1.mjs');
// The addr1 reader only for a plan that names addresses: a tree without it (no addr1.mjs)
// still collects blocks1.
const Addr1 = plan.addresses?.length ? (await js('addr1.mjs')).Addr1 : null;
const e2s = await load(readFileSync(process.env.E2S_WASM));

// Like explorer/src/transport.mjs (without its body limit): Bee answers a chunk it does not have with 404, or with 500
// and "read chunk failed"; any other failure stops the run, so that no record is left out.
const get = async (path) => {
  const r = await fetch(`${bee}${path}`);
  if (r.status === 404) return null;
  if (r.status === 500 && path.startsWith('/chunks/') && (await r.text()).includes('read chunk failed')) return null;
  if (!r.ok) throw new Error(`${path}: ${r.status}`);
  return new Uint8Array(await r.arrayBuffer());
};
const h = (a) => (typeof a === 'string' ? a : hex(a)).replace(/^0x/, '');
const plain = {
  chunk: (a) => get(`/chunks/${h(a)}`),
  bytes: async (ref, n) => {
    const b = await get(`/bytes/${h(ref)}`);
    return b && n !== undefined ? b.slice(0, n) : b;
  },
};

// Every chunk a reader asks for as a SOC, by address: the wire bytes (identifier, signature,
// span, payload). A content chunk is told apart by the caller's `kind`; readSoc asks with none.
const socs = new Map();
const recording = (dataset) => ({
  ...plain,
  chunk: async (a, kind) => {
    const wire = await plain.chunk(a);
    if (wire && kind !== 'cac' && wire.length >= 105) {
      const id = h(wire.slice(0, 32));
      if (h(e2s.keccak256(Uint8Array.from([...wire.slice(0, 32), ...Buffer.from(h(plan.owner), 'hex')]))) === h(a)) {
        socs.set(h(a), { dataset, id, span: h(wire.slice(97, 105)), payload: h(wire.slice(105)) });
      }
    }
    return wire;
  },
});

const ctx = { chainId: plan.chain, owner: plan.owner };
const now = Math.floor(Date.now() / 1000);
const synced = await sync(e2s, plain, { ...ctx, anchor: plan.anchor, now });
const sums = await checkSummaries(e2s, plain, synced, ctx);
const b = new Blocks1(e2s, recording('blocks1'), ctx);
const t = await b.trust(synced, { lc1Owner: plan.owner, summaries: sums.blockSummaryRoots, now });
console.log(`blocks1: trusted ${t.trusted.number}, ended ${t.ended}`);
await b.recent(plan.recent ?? 10, t.trusted);

const read = async (n) => {
  const hd = await b.header(n, t.trusted);
  const body = await b.body(hd);
  await b.receipts(hd, body);
};
for (const n of plan.blocks ?? []) await read(n);
for (const n of plan.extraHeaders ?? []) await b.header(n, t.trusted);

if (Addr1) {
  const a1 = new Addr1(e2s, recording('addr1'), ctx);
  const head = await a1.head(t.trusted.number);
  for (const address of plan.addresses ?? []) {
    let before = null;
    for (;;) {
      const r = await a1.entries(address, head, { before, limit: 25 });
      for (const e of r.entries) if (e.block >= (await b.origin()).firstBlock) await read(e.block);
      console.log(`addr1 ${address}: ${r.entries.length} entries${r.more ? ', more' : ''}`);
      if (!r.more) break;
      before = r.entries.at(-1);
    }
  }
}
writeFileSync(outFile, JSON.stringify([...socs.values()], null, 1));
console.log(`${socs.size} SOCs written to ${outFile}`);
