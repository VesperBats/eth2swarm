# One-week explorer dataset with a block follower (plan)

Status: **plan, nothing started** (2026-12-02). Figures are estimates unless a source
says *measured*. Hours are the owner's time to steer and review each milestone, since
the code is mostly generated; they are rough.

A first block explorer on Swarm: find a block by number, a transaction by hash, an
address's history and its balance, with links from block to transactions to addresses.
Its data is four datasets, all verified by the client:

- **blocks1:** headers, bodies and receipts (the [SOC block store](soc-block-store.md),
  extended).
- **tx1:** transaction hash → (block, index). New.
- **addr1:** the [address index](address-index.md), unchanged.
- **state1:** current state, as designed in [state-on-swarm.md](state-on-swarm.md) and
  planned in issue #52.

## Summary

Build one follower, `ethswarm follow`, that publishes blocks1, tx1, addr1 and state1
block by block in **the same formats the full-scale datasets use**, with the window
length as the only setting that changes (owner's requirement, 2026-12-02: "the only
difference is scale"). It streams from Erigon straight to Bee by default and can write
the same chunks to a directory instead (`--out`), which `addr-import` and `addr-upload`
already do for addr1. Both modes exist from the first milestone.

- **A week does not fit a stock bee-factory.** blocks1 and tx1 alone are about 3.7 M
  chunks a week, against a cluster capacity of about 4.2 M. With state1 at real scale (a
  partial base plus per-block slices) a local cluster holds hours to about a day of
  mainnet, not a week.
- **The one-week dataset fits Swarm mainnet cheaply.** About 12–30 M chunk slots while
  kept, roughly $10–45 a month at the prices of 2026-12-02. bee-factory stays the place
  for development and CI, on Anvil and on short mainnet ranges.

Effort: about 125–200 hours over M0–M7, on top of parts 0–7 of the state plan (#52),
which the balances depend on.

## Sizing and where it fits

One week of mainnet is about 50,400 blocks. *Written* counts every chunk uploaded,
including slices later merged away; *kept* is what a reader needs at the end of the
window.

| Dataset | Per block | One day | One week | Source |
|---|---|---|---|---|
| blocks1 + tx1 (header SOC, body, lean receipts, tx-hash slices) | about 74 chunks, never rewritten | 0.53 M | 3.7 M | blocks sizing (16 M chunks a month at the head), from *Verification data* in [address-index.md](address-index.md) |
| addr1, finalized slices | about 6 per level, about 8 writes per block | 0.34 M written, 0.04 M kept | 2.4 M written, 0.25 M kept | [address-index.md](address-index.md), *Measurements* (10.4 M written a month) |
| state1 slices | 85 at the leaves, 2.6 M a day with merges | 2.6 M written | 18 M written, a few M kept | [state-on-swarm.md](state-on-swarm.md), *Upload* (estimate, not measured) |
| state1 partial base | once per window | about 1–2 M | about 3–5 M | estimate: buckets and path chunks for the prefixes the window touches |
| HTML, bee-js, wasm reader | once | < 0.001 M | < 0.001 M | |

The state rows are the weakest. Part 0 of the state plan measures them; the window length
is not fixed before it has.

**bee-factory capacity, checked in Bee v2.8.3's source:**

- Each node's reserve is `DefaultReserveCapacity = 1 << 22`, 4,194,304 chunks
  (`pkg/storer/storer.go`). `--reserve-capacity-doubling` allows at most one doubling, to
  8.4 M (`pkg/node/node.go`, `maxAllowedDoubling = 1`).
- With 5 nodes the storage radius stays at 0, so every node is responsible for every chunk
  and the cluster holds about one reserve in total. Not tested in a running cluster yet: M0.
- Pinned chunks survive eviction: the chunk store counts references, and an upload with
  pinning adds one (`pkg/storer/uploadstore.go`, `pkg/storer/internal/chunkstore`). Whether
  the other nodes still retrieve a pinned chunk after their own reserves dropped it is not
  verified.
- Bee evicts the chunks of expired batches first. Batches grouped by lifetime, as addr1
  already does with `--lower-batch`, therefore turn a follower's window into a rolling one.

**What follows:** bee-factory holds blocks1, tx1 and addr1 for about a week only without
state1, and with state1 at mainnet scale only hours to a day. A one-week dataset with
balances belongs on Swarm mainnet through the DAppNode Bee, at roughly $0.72–1.44 per
million chunk slots a month. Batches are proposed to the owner and never bought
(`.claude/agent/postage.md`).

## How it relates to the existing datasets and the state plan

The explorer dataset is a stepping stone of the full-scale plans, not a separate
prototype. Every format is the full one; the window is a parameter.

| Dataset | Exists today | What the explorer needs on top |
|---|---|---|
| blocks1 | SOC block store: header SOC plus body file, keccak accumulator over a fixed range, no receipts | Receipts, identifiers under `eth:<chain>:blocks1:`, and headers anchored to the beacon chain instead of a fixed accumulator. The current accumulator cannot be extended without changing the anchor, so it cannot serve a follower. |
| tx1 | nothing | tx hash → (block, index), in addr1-style slices that reuse `src/addr/slice.rs` and its cover math |
| addr1 | on `main` since 2026-11-21: `addr-import --follow`, `--out`, `addr-upload`, state file and export log | Nothing new in the format. Its follower loop becomes the shared one. |
| state1 | design sketch and plan (#52, parts 0–12) | Parts 0–7 of that plan, plus two parameters: a prefix filter on the base and a short generation |

**State1's two knobs.** The design already makes the bucket depths and the generation
length parameters that the head record names. The explorer run uses them rather than a
new format:

- **Partial base.** The base builder still needs the full flat state at block `S` to
  compute hashes, but it uploads only the leaf buckets, path chunks and storage buckets
  below prefixes the window touches, plus the crown. A lookup of an account outside them
  misses, and the explorer says "not in this dataset". At full scale the filter is off.
- **Short generation.** The design aligns `S` to 2^20 blocks (146 days), which would put
  up to 20 large slices between `S` and the window. A generation of 2^16 blocks (about
  9 days) keeps the window inside one generation, and the handover rolls the base forward
  with the window.

An `eth_getProof` snapshot of the touched accounts at the window's last block was
considered and dropped: it would be a second format that disappears at full scale.

## Design

### One follower, one order

`ethswarm follow --datasets blocks1,tx1,addr1,state1 --from <block>` replaces the separate
importers. For each new block it:

1. Fetches the header, body and receipts from Erigon (`eth_getBlockByNumber`,
   `eth_getBlockReceipts`), and the state changes from Erigon's change sets through the
   state plan's export helper. Everything is checked against the header before use.
2. Builds every dataset's chunks for that block in memory.
3. Publishes in a fixed order: blocks1, then tx1, then addr1, then state1 slice buckets,
   and last each dataset's head or anchor record. Inside a dataset, buckets come before
   descriptors, as addr1 does today.
4. Records the block as done in its state file, then starts on the next block. Merges run
   in the background, as addr1's pending merges do.

The in-order rule is what lets a reader trust existence: once a block's head record
exists, everything it names exists, so the reader never probes.

Erigon's load rules apply (`runbook.md`, step 0): the follower is a heavy client.

### Streaming by default, disk as an option

The builders write to a chunk sink with two implementations from the start:

- **Bee sink (default):** stamps and pushes each chunk or SOC to the node's API as it is
  built. Nothing but the state file touches the disk.
- **Directory sink (`--out <dir>`):** writes the same chunks and the export log, which a
  generalized `addr-upload` sends later, with its capacity check before the upload.

Both produce identical chunks, so a test can compare them byte for byte. The large sort
runs of the state base are the one exception that needs disk in every mode, as in the
state plan's part 4.

### Resume

addr1's importer already keeps a state file and an export log, and a resumed run truncates
the log to the last saved state. The follower generalizes that: per dataset, the last
block fully published and the pending merges. SOCs are write-once with deterministic
content, so republishing a half-done block uploads the same chunks again and is harmless.
A restart therefore redoes at most one block and the merges it lists.

### Which blocks it follows

- **Finalized (first version).** blocks1 and tx1 name records by block number, and addr1's
  finalized slices by position, so they may only hold final blocks. Finality lags the head
  by about 13–19 minutes.
- **Head (later, M8).** Reaching the head needs names by block hash, so that a reorg
  replaces nothing. addr1's *Tip index* design does this, and state1 slices are named by
  the hash of their last block already. blocks1 and tx1 get tip records named by block
  hash in the same way.

### Which state root balances are proven against

Balances are proven at whatever block the reader pins: the state root comes from that
block's verified header, and the state1 head record for that block names the base and the
slices that cover it. The explorer shows the balance at the newest published block and
can show it at the block a page is about. Before Amsterdam, mainnet slices come from
Erigon's change sets rather than BALs, so the publisher needs the archive node (state
plan, part 5).

### Verifying headers without a fixed accumulator

The explorer verifies headers against the beacon chain:

- **Older than one beacon period (8,192 slots, about 27 hours):** the header record
  carries a proof from the execution block hash to its beacon block root, and from there
  to the period's entry in `historical_summaries`. That proof never changes, so it is
  written once when the period closes. The light client provides `historical_summaries`
  from a finalized beacon state.
- **Within the open period:** the client walks parent hashes back from a header its light
  client verified. Recent blocks are what an explorer shows most, so the walk is usually
  short; a header file per 64 blocks, like the block store's epoch files, caps it at about
  128 fetches.

### The rolling window

Postage does the rolling. The follower stamps each day's blocks1, tx1 and addr1 chunks
with a batch that lives about eight days, so the oldest day expires as a new one starts.
Bee drops expired batches' chunks first, on bee-factory and on Swarm mainnet alike.
state1 rolls with its generation handover. The explorer reads each dataset's origin
record to learn where its window starts and does not ask for blocks before it.

## Milestones

Hours exclude the state plan's own parts.

- [ ] **M0. Capacity and throughput check** (8–12 h; depends on nothing). bee-factory
  filled past one reserve: what is evicted, and whether pinned chunks are still
  retrievable through the queen. Erigon → Bee chunks per second through the nuc's node.
- [ ] **M1. Shared follower and chunk sinks** (15–25 h; after M0). `ethswarm follow` with
  Bee and directory sinks, state file, in-order publication and batches by lifetime;
  addr1 runs through it with unchanged output.
- [ ] **M2. blocks1** (30–45 h; after M1). Spec and code: header records with beacon
  proofs, body, lean receipts, origin record; a reader that checks a header from
  `historical_summaries` and by parent-hash walk.
- [ ] **M3. tx1** (15–25 h; after M1). tx hash → (block, index) in addr1-style slices
  sharing `src/addr/slice.rs`; reader conformance vectors.
- [ ] **M4. addr1 in the follower** (5–10 h; after M1). Window start from the origin
  record; old slices roll off by batch.
- [ ] **M5. state1 for the window** (10–15 h; after M1 and state plan parts 0–7). Prefix
  filter on the base and a short generation.
- [ ] **M6. Web app** (30–50 h; after M2–M5). HTML plus bee-js, the Rust readers compiled
  to wasm; pages for block by number, tx by hash, address history and balance, linked
  block → tx → address.
- [ ] **M7. One-week run on Swarm mainnet** (10–15 h; after M6 and the owner's batch
  approval). The follower runs a week on the nuc, the app reads through another node,
  batches proposed and recorded; `runbook.md` updated.
- [ ] **M8. Head following** (20–30 h, later, not in the total; after M7). Tip records by
  block hash for blocks1 and tx1, addr1's tip index, a reorg test on Anvil.

**Total M0–M7: about 125–200 hours.** M2, M3 and M4 can run in parallel after M1. M6 can
start on blocks1 and tx1 before state1 is ready and add balances last, so a block and
transaction explorer can be shown early.

```text
M0 ──▶ M1 ──┬──▶ M2 blocks1 ──┐
            ├──▶ M3 tx1 ──────┤
            ├──▶ M4 addr1 ────┼──▶ M6 web app ──▶ M7 week on Swarm mainnet ──▶ M8 head
#52 0–7 ────┴──▶ M5 state1 ───┘
```

## Owner decisions this plan needs

1. **Where the week runs:** Swarm mainnet through the DAppNode Bee (recommended), or a
   local node that pins everything and does not test network retrieval.
2. **Window length:** fixed after the state plan's part 0 has measured slice sizes, or a
   week of blocks1, tx1 and addr1 first, with state1 added when it is ready.
3. **Myotis and the browser:** whether Myotis's light client can run in the web app (wasm)
   and provide verified headers and `historical_summaries`, or the app needs its own.
4. **Generation length for the explorer run:** 2^16 blocks (about 9 days) as proposed, or
   shorter.
5. **Head following:** whether finalized (about 15 minutes behind) is good enough for the
   first explorer, with M8 later.
6. **Batches** for every upload outside bee-factory (`.claude/agent/postage.md`).
