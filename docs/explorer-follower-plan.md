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

The web app verifies everything itself, in JavaScript around a wasm build of the Rust
readers and of Myotis's light-client core. Its trust anchor is a checkpoint in the HTML
for a first visit, carried forward by light-client updates that the follower publishes on
Swarm (`lc1`), and after that the browser's own last verified state.

Effort: about 150–240 hours over M0–M9, on top of parts 0–7 of the state plan (#52),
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
   and last each dataset's head or anchor record, which is saved in the state file before
   it is uploaded (*Resume*). Inside a dataset, buckets come before descriptors, as addr1
   does today.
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
the log to the last saved state. The follower generalizes that per dataset: the last block
fully published, the pending merges, and the prepared records. Two kinds of objects need
different handling:

- **Deterministic objects** (buckets, bodies, receipts, slices): their content
  follows from the chain alone, so uploading them again after a crash writes byte-identical
  chunks and is harmless.
- **Head, anchor and origin records, and `lc1` records:** a head's `pending` list depends on which background
  merges had finished when it was built (`Schedule::next_head_pending` in
  `src/addr/import.rs`), so rebuilding it after a restart can give a second version of a
  write-once SOC. These records are written ahead, as `addr-import` does today
  (`State::prepared`): built, saved in the state file, uploaded, then marked published. A
  resumed run uploads exactly the saved record (signatures are deterministic, so the SOC is
  byte-identical) and never rebuilds it. An `lc1` record is written ahead the same way,
  because the best update of a period depends on what the beacon node served.

A restart therefore redoes at most one block's deterministic objects and the merges it
lists, and re-uploads any prepared record unchanged.

### Which blocks it follows

- **Finalized (first version).** blocks1 and tx1 name records by block number, and addr1's
  finalized slices by position, so they may only hold final blocks. Finality lags the head
  by about 13–19 minutes.
- **Head (later, M10).** Reaching the head needs names by block hash, so that a reorg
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

A light client holds finalized beacon headers but not `historical_summaries`, which live in
the beacon state. The follower therefore publishes them with a Merkle proof against the
state root of a finalized beacon header (`lc1`, below), and the client checks that proof
against a header its light client verified.

### Trust anchor in the browser

The app verifies everything in the browser: SOC signatures and chunk addresses, headers,
bodies, receipts, index entries and state proofs. What it cannot derive is where the chain
is, so it needs one trusted value to start from.

- **First visit: a checkpoint in the HTML.** The app ships with a finalized beacon block
  root, and verifies a `LightClientBootstrap` against it. This is less odd than it looks:
  the user already trusts the HTML, because its code does all the verifying, and loaded
  from Swarm by content hash (or through ENS naming one) the anchor is exactly as trusted
  as the code. The real problem is staleness, which the update records solve.
- **Moving forward: light-client updates on Swarm.** The follower publishes one
  `LightClientUpdate` per sync-committee period (8,192 slots, about 27 hours) and the latest
  finality and optimistic updates. The client walks forward from its anchor, checking each
  update's aggregate signature with the committee it already trusts. The records are
  untrusted input, so anyone may publish them, and a second publisher needs no
  coordination.
- **Returning visits: the browser's own state.** After each sync the app keeps its latest
  verified committee and finalized header in IndexedDB. A returning user then trusts their
  own last state, not the anchor of a newer release. Only a first visit, or an absence
  longer than the weak-subjectivity bound, depends on the shipped anchor.
- **Weak subjectivity.** Myotis bounds an anchor's age at 13 periods (about 14.7 days) on
  mainnet (`WeakSubjectivity.DEFAULT_BOUND_PERIODS`, derived from the spec's 3,532 epochs
  for 262,144 validators or more), and much shorter on Gnosis Chain. The app refuses an
  older stored state or shipped anchor and asks for a fresh one, so a release must be
  rebuilt within that bound to bootstrap new users on its own.
- **Escape hatches.** The UI shows the anchor in use, and a user can paste a checkpoint
  root they trust or pass one as a URL parameter.

**`lc1` records.** They follow the repository's identifier style rather than a feed with a
moving index, so that a client computes every address from the clock and never probes:

| Object | Identifier | Payload |
|---|---|---|
| Period update | `keccak256("eth:<chain>:lc1:update:<p>")` | the best `LightClientUpdate` of sync-committee period `p`, written once the period is over |
| Finality update | `keccak256("eth:<chain>:lc1:finality:<slot>")` | `LightClientFinalityUpdate`, written when finality advances to `slot` |
| Optimistic update | `keccak256("eth:<chain>:lc1:optimistic:<slot>")` | `LightClientOptimisticUpdate` per slot (later, with head following) |
| Historical summaries | `keccak256("eth:<chain>:lc1:summaries:<slot>")` | `historical_summaries` with its branch to the state root of the finalized header at `slot` |

An update is about 25 KB, so all periods since Altair (about 1,600) are some 11,000 chunks:
negligible next to the datasets, and kept on a long-lived batch. Sources are a beacon
node's light-client REST API (`/eth/v1/beacon/light_client/…`): Myotis's `roost`, or the
nuc's consensus client.

**Myotis in wasm.** Myotis's verification core is Rust and sans-I/O:
`myotis-consensus` (SSZ, merkleization, sync-committee verification) is `no_std` capable,
`myotis-addr1` already reads the address index, and the workspace has a wasm32 build in
its `no-std-canary` workflow, which self-skips in CI because the runner has no wasm32
target. BLS goes through `blst` with the `portable` feature; compiling `blst` (C and
assembly) to `wasm32-unknown-unknown` is the step that has to be proven first, with a pure
Rust BLS crate as the fallback. The app drives I/O itself: bee-js fetches the chunks, and
the wasm module only verifies.

### The rolling window

Postage does the rolling. The follower stamps each day's blocks1, tx1 and addr1 chunks
with a batch that lives about eight days, so the oldest day expires as a new one starts.
Bee drops expired batches' chunks first, on bee-factory and on Swarm mainnet alike.
state1 rolls with its generation handover. The explorer reads each dataset's origin
record to learn where its window starts and does not ask for blocks before it.

### Immutable batches only

Every batch the follower uses is immutable, as `.claude/agent/postage.md` already requires.
Checked in Bee v2.8.3 (`pkg/postage/stampissuer.go`, `increment`): when a bucket of a
mutable batch is full, its counter wraps to 0 and the next chunk takes the stamp slot of
that bucket's oldest chunk, which the reserve then drops in favour of the newer stamp. An
immutable batch returns `ErrBucketFull` instead.

- **State:** cold trie buckets are old but still current. In a mutable batch, fresh churn
  would silently push them out and break reads. Lifetimes come from batches that expire,
  as the state plan's part 8 already plans, so #52 needs no change.
- **A rolling block window:** a mutable batch sized to a week looks like a ring buffer,
  but the wrap is per bucket, not oldest first overall. Buckets fill unevenly, so parts of
  recent blocks can go before older ones. Daily batches that expire are predictable.
- **Pointers** such as head records and `lc1` records are new SOCs under new identifiers
  and need no mutable batch either.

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
- [ ] **M6. Light-client records (`lc1`)** (10–15 h; after M1). The follower publishes
  period updates, finality updates and `historical_summaries` with their proof, from a
  beacon node's light-client API; backfill of all periods since Altair; a reader check
  that walks from a checkpoint to the newest finalized header.
- [ ] **M7. Wasm verifier** (20–35 h; after M2–M6). First prove `blst` (or a pure Rust BLS
  fallback) on `wasm32-unknown-unknown`; then one wasm module with `myotis-consensus`, the
  blocks1, tx1, addr1 and state1 readers, and the `historical_summaries` check, exposing
  only "verify this" calls to JavaScript. Myotis-side changes go through Myotis's own
  review rules.
- [ ] **M8. Web app** (25–40 h; after M7). HTML plus bee-js around the wasm module: anchor
  from the HTML, IndexedDB trust state, the weak-subjectivity check, anchor shown in the
  UI and settable by URL parameter; pages for block by number, tx by hash, address
  history and balance, linked block → tx → address.
- [ ] **M9. One-week run on Swarm mainnet** (10–15 h; after M8 and the owner's batch
  approval). The follower runs a week on the nuc, the app is itself uploaded to Swarm and
  reads through another node, batches proposed and recorded; `runbook.md` updated.
- [ ] **M10. Head following** (20–30 h, later, not in the total; after M9). Tip records by
  block hash for blocks1 and tx1, addr1's tip index, optimistic `lc1` updates, a reorg test
  on Anvil.

**Total M0–M9: about 150–240 hours.** M2–M4 and M6 can run in parallel after M1. The app
can show blocks and transactions once M2, M3, M6 and M7's first readers work, and add
balances last, so a block and transaction explorer can be shown early.

```text
M0 ──▶ M1 ──┬──▶ M2 blocks1 ──┐
            ├──▶ M3 tx1 ──────┤
            ├──▶ M4 addr1 ────┤
            ├──▶ M6 lc1 ──────┼──▶ M7 wasm verifier ──▶ M8 web app ──▶ M9 week on Swarm ──▶ M10 head
#52 0–7 ────┴──▶ M5 state1 ───┘
```

## Owner decisions this plan needs

1. **Where the week runs:** Swarm mainnet through the DAppNode Bee (recommended), or a
   local node that pins everything and does not test network retrieval.
2. **Window length:** fixed after the state plan's part 0 has measured slice sizes, or a
   week of blocks1, tx1 and addr1 first, with state1 added when it is ready.
3. **Light-client source for `lc1`:** `roost` or the nuc's consensus client.
4. **Generation length for the explorer run:** 2^16 blocks (about 9 days) as proposed, or
   shorter.
5. **Head following:** whether finalized (about 15 minutes behind) is good enough for the
   first explorer, with M10 later.
6. **Release cadence of the app:** a new build with a fresh anchor at least every 13
   sync-committee periods (about two weeks), or first visits accept a pasted checkpoint
   once the shipped one is too old.
7. **Batches** for every upload outside bee-factory (`.claude/agent/postage.md`).
