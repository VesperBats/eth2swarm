# Tamper demo: data that does not verify

Status: built and uploaded to the nuc's bee-factory on 2026-12-05, for showing colleagues the
explorer refusing forged data. Test data only: nothing here goes to a real Swarm network, and
the real datasets (the five-day set, the live set) are untouched.

**Not reproducible from `feature/explorer-week` alone yet.** The builds were made from the
explorer of `m8-demo` at `aaf5c02`, a local branch on zbox that is not on GitHub (the M8 web app
thread's demo branch),
which carries what this branch does not have yet: the addr1 reader (`crates/wasm/js/addr1.mjs`
and its wasm exports, PR 101), the address page (M8 part 5) and the "Verification failed"
heading. Case 3 needs the first two, so it cannot be made again from the repository until PR 101 and
the address page are on this branch; from this branch alone `collect.mjs` collects blocks1
(cases 1 and 2) for a plan without `addresses`, and a build shows the address page's stub and
"Something went wrong". The quoted app texts are that branch's and can still change.

## What it shows

Four forgeries, each reached by a link on one page (`scripts/tamper-demo/index.html`):

| Case | What was forged | What the app says |
|---|---|---|
| Block body | block 26,550,000, transaction 25: value 0.7667 ETH made 766.7 ETH (a new body file the header record names) | `transactions root … != header …`: the block page shows nothing |
| Header record | block 26,550,003: fee recipient replaced by `0x…dEaD`, the record correctly signed | `the execution branch leads to …, not to beacon block …` |
| addr1 entry | `0xdb93…7332` given a third appearance, as the sender of transaction 3 of block 26,550,005 | the row says `the block does not show it as from: the index's claim is wrong`; the two real rows say `verified` |
| lc1 update | `update:1928` with one sync-committee participant bit cleared, so the aggregate signature no longer verifies | `the update of period 1928 does not verify`: no page loads |

A forged record cannot sit beside the honest one: under the honest key it would have the
honest record's address and replace it. Each forgery
therefore lives under a test key of its own, as a sparse copy of the honest dataset: the
records the demo's pages read, signed anew, a few of them altered. Content-addressed files
(bodies, receipts, period proofs, bucket pages) are not copied: a copied record names the
honest file, which the node already holds.

- **Data key** `0xefe1cdddc42a02084152a087278957ae0041a650`: blocks1 (origin, end, period
  records, the header records of blocks 26,549,998 to 26,550,006 and of the last 10 blocks, the
  blocks of the address's entries) and addr1 (origin, head, the slices and buckets of the one
  address). Build `explorer/configs/tamper-data.json`: lc1 is the honest owner's, tx1 none.
  Other blocks are not copied, and their pages say so (`Not published on Swarm`).
- **lc1 key** `0xfd5da3199826161656751253fa0643b52c770036`: `bootstrap:1928` (honest, from
  zbox's Nimbus, for block root `0x810ab346…5069`, slot 15,802,336) and the forged
  `update:1928`. Build `explorer/configs/tamper-lc1.json`, anchored at that checkpoint: it
  reads the forged update on every first sync. A forged *finality* record would not show: the
  light client steps over a finality record it cannot verify (docs/lc1.md, step 3) and shows
  the newest one that does.

The addr1 forgery leaves the slice record as it was: its `appearances` and `buckets_root`
still count the honest bucket, which no reader checks (docs/address-index.md, *SliceRecord*).
The update keeps 510 of 512 participants after the cleared bit (511 honest), so it fails on its
signature, not on participation; `forge.py` refuses to go below two thirds plus a margin.

Both builds are served as `/bzz/<ref>/` sites, so the app keeps its state in memory there
(explorer/src/store.mjs): they never write into, or read from, the IndexedDB of the demo on the
same origin. Their configs name no `node`: the app reads from the node the page came from,
whose `GET /health`, `/chunks` and `/bytes` the netcup Caddy forwards to the queen as well
(checked 2026-12-05), and the queen on the tailnet is that node itself.

## Uploaded (2026-12-05)

On bee-factory, through worker `nuc:1735`, batch `ce73e5b0…1151` (immutable, depth 21, the
batch of the explorer's bzz demo site; bee-factory, so no postage question, `.claude/agent/postage.md`):

| What | Reference |
|---|---|
| Index page | `a5dd9d8062f5d6588e484b8edd868d661de363d2187c2fcdb319dbc981e10a0d` |
| Data build | `95b524aaf8eed8edf5ffda93878ff8aa60bab0a3b4a305e19eb0ccbcd4bdd5aa` |
| lc1 build | `3b7e3246e13c07c609a43b69bce274040ddd3180d063fdab0a1e11fa8bf69206` |

The index page is `https://netcup.jaeckel.com/bzz/a5dd9d80…0a0d/` (Caddy sends `/bzz` to the
queen) or `http://nuc.tail2ab6c8.ts.net:1733/bzz/a5dd9d80…0a0d/` on the tailnet. A bee-factory
restart loses all of it: run the steps again.

**It also ends by itself.** The light client refuses an anchor more than 13 periods old
(`crates/wasm/js/lc1.mjs`, `Stale`): the lc1 build (anchor 1928) from period 1942, about
2026-12-20, and the data build (anchor 1929) from period 1943, about 2026-12-21. From then on
every link shows the stale-anchor message, and running the steps again does not help: take a
newer period `p` whose `update:<p>` the honest owner has published (and, for the data build, one
whose `bootstrap:<p>` it has), and a block root of `p` whose bootstrap the beacon node still
serves; change the anchor in `plan-data.json` and both configs and the `forge.py lc1`
arguments. A newer data anchor also needs a `summaries` record the honest lc1 has.

## Making it again

The keys are in `~/bf-tamper` on zbox (`key-data`, `key-lc1`, made with `os.urandom`), with
copies of `scripts/tamper-demo/plan-data.json` and `tampers-data.json`. `collect.mjs` needs a tree whose `crates/wasm/js` has `addr1.mjs`
(`m8-demo`, above) and the matching wasm module; `forge.py` needs `eth_keys` and `eth_utils`,
and refuses a mutable, unusable or full batch, and any node whose `GET /wallet` does not
report bee-factory's chain 1337.

```bash
cd ~/bf-tamper
E2S_WASM=<wasm> node <repo>/scripts/tamper-demo/collect.mjs <repo> http://nuc.tail2ab6c8.ts.net:1733 plan-data.json work/socs-data.json
python3 <repo>/scripts/tamper-demo/forge.py data http://nuc.tail2ab6c8.ts.net:1735 <batch> key-data work/socs-data.json tampers-data.json
python3 <repo>/scripts/tamper-demo/forge.py lc1 http://nuc.tail2ab6c8.ts.net:1735 <batch> key-lc1 \
  0x471905dcad3bebc432c490d9308a60d2fcb85a66 http://localhost:5054 1928 0x810ab3467b5379845b2876a0d3ee7f0d31ccd9e983ebdcfacd340e24f3b25069
```

`plan-data.json` names the honest owner and anchor, the blocks read whole, `recent` (10) and
the address; `tampers-data.json` the three data forgeries (`forge.py`'s header lists the kinds).

Then each build with `E2S_CONFIG=explorer/configs/tamper-<data|lc1>.json explorer/build.sh <dir>`,
uploaded with `forge.py site <bee> <batch> <dir>` (which asks the node for chain 1337 first),
and the index page with `{{DATA}}`, `{{LC1}}`, `{{DATA_OWNER}}` and `{{LC1_OWNER}}` filled in,
in a directory of its own, uploaded the same way.
