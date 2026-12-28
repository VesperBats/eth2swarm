# One-week explorer dataset with a block follower (plan)

Status: **in progress** (2026-12-04): M1 in review (#57 merged, #63), M2, M3 and M6
being written on `feature/explorer-week`. Figures are estimates unless a source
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
  chunks a week, against a cluster capacity of about 4.2 M. state1's base of the account
  trie (option C, 2026-12-05) adds about 9.4 M, more than a local cluster holds.
- **The one-week dataset fits Swarm mainnet at modest cost.** Postage pays for every
  slot of a batch until it expires, so the batches for a week come to about 65–75 M
  slots (*Postage*, below): about $45–110 a month, or $12–30 for an eight-day run, at
  the prices of 2026-12-02. bee-factory stays the place for development and CI, on Anvil
  and on short mainnet ranges.
- **The first explorer does not roll.** It covers one week under one key, and its origin
  records state a start that never moves, as addr1's do today. A rolling window needs a
  change to the readers' contract and is a later milestone (M11).

The web app verifies everything itself, in JavaScript around a wasm build of the Rust
readers and of Myotis's light-client core. Its trust anchor is a checkpoint in the HTML
for a first visit, carried forward by light-client updates that the follower publishes on
Swarm (`lc1`), and after that the browser's own last verified state.

Effort: about 200–315 hours over M0–M9. Since the owner chose option C for the balances
(2026-12-05), they no longer wait for parts 0–7 of the state plan (#52): M5 does the
account-trie share of that work itself.

## Sizing and where it fits

One week of mainnet is about 50,400 blocks. *Written* counts every chunk uploaded,
including slices later merged away; *kept* is what a reader needs at the end of the
window.

| Dataset | Per block | One day | One week | Source |
|---|---|---|---|---|
| blocks1 (header SOC, body, lean receipts) | about 72 chunks, never rewritten | 0.52 M | 3.6 M | derived below from *Verification data* in [address-index.md](address-index.md) |
| tx1, finalized slices | about 2 at level 0, about 8 writes per block | 0.11 M written, about 0.02 M kept | 0.8 M written, about 0.1 M kept | estimate: addr1-style slices with one entry per transaction (280 per block) |
| addr1, finalized slices | about 6 per level, about 8 writes per block | 0.34 M written, 0.04 M kept | 2.4 M written, 0.25 M kept | [address-index.md](address-index.md), *Measurements* (10.4 M written a month) |
| state1 base (option C) | once, at the window's last block | | about 9.4 M | [state1.md](state1.md): 2^23 buckets and 2^20 path records. The plan's earlier options, a filtered base (4.6–7.2 M) plus slices (about 18 M), are sized in [explorer-state-options.md](explorer-state-options.md) |
| HTML, bee-js, wasm reader | once | < 0.001 M | < 0.001 M | |

**blocks1 per block,** from the tip row of *Verification data*: the body (164 KB) is 41 data
chunks and a root, the receipts (192 KB less the 41 % that is logs bloom, recomputed by
the reader) are 28 and a root, and the header SOC is one: about 72.

The state row is nearly fixed since option C (2026-12-05): state1's base is 2^23 bucket
and 2^20 path records whatever the trie holds, plus an estimated 50,000 node records below
split buckets ([state1.md](state1.md), *What a base costs*), and
it needs none of the state plan's parts first.

**bee-factory capacity, checked in Bee v2.8.3's source:**

- Each node's reserve is `DefaultReserveCapacity = 1 << 22`, 4,194,304 chunks
  (`pkg/storer/storer.go`). `--reserve-capacity-doubling` allows at most one doubling, to
  8.4 M (`pkg/node/node.go`, `maxAllowedDoubling = 1`).
- With 5 nodes the storage radius starts at 0, so every node is responsible for every chunk
  and the cluster holds about one reserve. When a reserve runs over, Bee raises the radius
  and keeps its own neighbourhood, so five nodes may hold more than one reserve after the
  first fill. M0 measured it ([explorer-m0.md](explorer-m0.md)): past one reserve all five
  nodes move to radius 1 and the cluster holds about two reserves (8.18 M chunks) with
  nothing lost; with bee-factory's overlays, radius 2 leaves half the address space without
  a node.
- Pinned chunks survive eviction: the chunk store counts references, and an upload with
  pinning adds one (`pkg/storer/uploadstore.go`, `pkg/storer/internal/chunkstore`). Whether
  the other nodes still retrieve a pinned chunk after their own reserves dropped it is not
  verified.
- Bee evicts the chunks of expired batches first.

**What follows:** in a fixed week nothing written expires, so the written figures count.
blocks1, tx1 and addr1 write about 0.97 M chunks a day and fill one reserve in about four
days, before state1's 9.4 M. A one-week dataset with
balances belongs on Swarm mainnet through the nuc's standalone Bee (`bee-mainnet`), at roughly $0.72–1.44 per
million batch slots a month. Batches are proposed to the owner and never bought
(`.claude/agent/postage.md`).

## How it relates to the existing datasets and the state plan

The explorer dataset is a stepping stone of the full-scale plans, not a separate
prototype. Every format is the full one; the window is a parameter.

| Dataset | Exists today | What the explorer needs on top |
|---|---|---|
| blocks1 | SOC block store: header SOC plus body file, keccak accumulator over a fixed range, no receipts | Receipts, identifiers under `eth:<chain>:blocks1:`, and headers anchored to the beacon chain instead of a fixed accumulator. The current accumulator cannot be extended without changing the anchor, so it cannot serve a follower. |
| tx1 | nothing | tx hash → (block, index), in addr1-style slices that reuse `src/addr/slice.rs` and its cover math |
| addr1 | on `main` since 2026-11-21: `addr-import --follow`, `--out`, `addr-upload`, state file and export log | Nothing new in the format, as long as the window does not roll. Its per-unit publication becomes a dataset of the shared follower. |
| state1 | design sketch and plan (#52, parts 0–12) | Since 2026-12-05 (option C): the base of the account trie at the window's last block, specified in [state1.md](state1.md); the filtered base below was not chosen |

**State1 for a week.** The design makes the bucket depths and the generation length
parameters that the head record names, so a short generation is only a parameter. A base
limited to part of the state is not:

- **Short generation.** The design aligns `S` to 2^20 blocks (146 days), which would put
  up to 20 large slices between `S` and the window. A generation of 2^16 blocks (about
  9 days) keeps the week inside one generation. Superseded for the week by option C and
  decision 6 (2026-12-05): no slices, and the base is a one-off at blocks1's last block.
- **Full base or filtered base.** A full mainnet base is 45–55 M chunks (estimate),
  more than the rest of the week together. A filtered base uploads only the buckets below
  some prefixes, and that changes three things the design takes for granted:
    - *The reader would probe.* A base address is computed from the key alone, and the
      design requires that every address a reader computes exists. A filtered base needs
      a presence map the reader reads first: for 2^23 bucket prefixes, one bit each, a
      1 MiB file named by the head record, of which a reader fetches one chunk. Without
      it the reader cannot tell "not in this dataset" from a slow or lost chunk.
    - *Which prefixes is known only afterwards.* The base is at `S`, the window after it.
      A follower uploads a base bucket the first time a block of the window touches its
      prefix, before that block's head record, and the presence map grows with the head
      records. The base is then not written once, but each bucket still is.
    - *"Touches" must cover the address page.* State changes alone leave out an address
      that only received tokens (its own account unchanged), which has an addr1 history.
      The proposal: every account that appears in addr1 for the window, plus every
      account whose state changed.

The filtered base is therefore more than a parameter: a presence map, a lazy base upload,
and a reader that consults both. It was owner decision 3; the owner chose option C of
[explorer-state-options.md](explorer-state-options.md) instead (2026-12-05): the whole
account trie at the window's last block, with no presence map and no slices.

An `eth_getProof` snapshot of the touched accounts at the window's last block was
considered and dropped: it would be a second format that disappears at full scale.
[explorer-state-options.md](explorer-state-options.md) sizes it on mainnet next to this
plan and to a third option, state1's account base at the window's last block with no
slices (about 9.4 M chunks, 50–80 h of #52 work done early), which it recommends.

## Design

### One follower, one order

`ethswarm follow --datasets blocks1,tx1,addr1,state1,lc1 --from <block>` publishes new
finalized blocks. For each new block it:

1. Fetches the header, body and receipts from Erigon (`eth_getBlockByNumber`,
   `eth_getBlockReceipts`), the traces for addr1's `TRACE` role (`trace_block`); and
   from a beacon node the beacon block and, when a period closes, its block roots
   (*Verifying headers*). Everything is checked against the header before use.
2. Builds every dataset's chunks for that block in memory. addr1 and tx1 publish per
   64-block unit, as addr1 does today, so they publish on every 64th block: a transaction
   is found by hash up to about 13 minutes after blocks1 has its block.
3. Publishes in a fixed order: blocks1, then tx1, then addr1, and last each of their head
   or anchor records, which is saved in the state file before it is uploaded (*Resume*).
   Inside a dataset, buckets come before descriptors, as addr1 does today. state1 is not
   published by this loop: under option C its base, head and origin are built from a
   state dump once the window's last block is final, and uploaded after the week by M5's
   upload, so `--datasets` names state1 only from M10 on.
4. Records the block as done in its state file, then starts on the next block. Merges run
   in the background, as addr1's pending merges do.

The in-order rule is what lets a reader trust existence: once a block's head record
exists, everything it names exists, so the reader never probes.

Erigon's load rules apply (`runbook.md`, step 0): the follower is a heavy client.

**`addr-import` stays.** The follower publishes new finalized blocks only. The backfill of
history and `TRACE` from Erigon's frame index (`--trace-index`, which ends where its export
ends) stay in `addr-import`, which built the one-year index that way. The follower takes
`TRACE` from `trace_block`, as `addr-import --follow` does. It starts new indexes under the
explorer's key and does not take over the state directories or exports of the indexes
already deployed. M1 moves addr1's per-unit publication into a module both commands call,
with unchanged output.

### Streaming by default, disk as an option

The builders write to a chunk sink with two implementations from the start:

- **Bee sink (default):** stamps and pushes each chunk or SOC to the node's API as it is
  built. Nothing but the state file, the sort runs below and tx1's entry log touches the
  disk. tx1 builds its units and merges from that log, 44 bytes per transaction from the
  index's first unit on and never pruned (about 0.6 GB for the week on mainnet;
  `docs/tx-index.md`, *Building and publishing*); whether to prune it is the owner's call.
- **Directory sink (`--out <dir>`):** writes the same chunks and the export log, which a
  generalized `addr-upload` sends later, with its capacity check before the upload.

Both produce identical chunks, so a test can compare them byte for byte. Sort runs need
disk in every mode: addr1's slice builder writes them to `--sort-dir` for every slice
larger than one sort buffer (`src/addr/build.rs`), which with the nuc's 128 MB is every
merge from level 5 up, and tx1 inherits that; the state base's build does the same (state
plan, part 4). The chunks themselves never go to disk unless `--out` is given.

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

A restart therefore redoes at most one block's (for addr1 and tx1, one unit's)
deterministic objects and the merges it lists, and re-uploads any prepared record unchanged.

### Which blocks it follows

- **Finalized (first version).** blocks1 and tx1 name records by block number, and addr1's
  finalized slices by position, so they may only hold final blocks. Finality lags the head
  by about 13–19 minutes.
- **Head (later, M10).** Reaching the head needs names by block hash, so that a reorg
  replaces nothing. addr1's *Tip index* design does this, and state1 slices are named by
  the hash of their last block already. blocks1 and tx1 get tip records named by block
  hash in the same way.

### Which state root balances are proven against

**Option C (2026-12-05) narrows this section for the week:** there are no slices, so the
explorer shows no balance while the week runs, and afterwards the balance at the base
block, the window's last block, only ([explorer-state-options.md](explorer-state-options.md),
*What C gives up*; [state1.md](state1.md)). The rest of this section describes state1 with
slices, for later.

Balances are proven at whatever block the reader pins: the state root comes from that
block's verified header, and the state1 head record for that block names the base and the
slices that cover it. The first explorer shows the balance at the newest published block
only. A read at an older block needs the slices as they were then, which merges replace
(state-on-swarm.md, *Options*); keeping every slice written in the window would make the
kept state1 figure the 18 M written, so it is left for later. How a reader finds the newest
published block without probing is open point 5 of the state plan's part 1. Before Amsterdam, mainnet slices come from
Erigon's change sets rather than BALs, so the publisher needs the archive node (state
plan, part 5).

### Verifying headers without a fixed accumulator

The explorer verifies headers against the beacon chain. The header record is published
with its block; the proof that ties it to a closed period cannot be, because it exists only
once the period's block roots are final, up to 27 hours later. So:

- **Period proof records.** When a period of 8,192 slots is final, the follower writes one
  record per period, `eth:<chain>:blocks1:period:<p>`: for every block of the period the
  branch from the execution block hash to its beacon block root, and the period's block
  roots, whose root is the period's entry in `historical_summaries`. The reader knows which
  periods are closed from the length of `historical_summaries` it verified (`lc1`), so it
  only asks for records that exist. The source is the beacon node of decision 4 (beacon
  blocks and the finalized state's `block_roots`); Erigon's RPC has neither.
- **Within the open period:** the client walks parent hashes back from a header its light
  client verified. Recent blocks are what an explorer shows most, so the walk is usually
  short; a header file per 64 blocks, like the block store's epoch files, caps it at about
  128 fetches.
- **Older eras.** `historical_summaries` starts at Capella. Blocks from the Merge to Capella
  sit under the frozen `historical_roots`, and blocks before the Merge have no beacon anchor
  at all (the block store's keccak accumulator, frozen like Portal's, serves them). So the
  header record carries an anchor kind from the start: `historical_summaries`,
  `historical_roots`, or the pre-Merge accumulator. The explorer week uses only the first;
  the others are specified in M2 and built when the window reaches back.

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

### A fixed week first, rolling later

The first explorer covers one week that does not move. Its origin records, like addr1's,
state a start that is fixed for the life of the index, and a reader asks for every slice
of the cover from that start (`resolve_after` in `src/addr/lookup.rs`). If old data simply
expired, readers would time out on slices that the format promises, the cover would keep
naming slices older than the window while they wait for their pair (a level-11 slice for
18 days), and the importer would keep merging blocks the window no longer holds.

A rolling window is therefore a format change, not a postage trick: for example a
retention length in each origin record, from which readers derive the start, and a cap on
the merge level. It is M11, after the fixed week works, with its own note in
`address-index.md` and the same for blocks1 and tx1. Until then the follower's block
datasets stop at the end of their window, or keep going only as long as their batches last.

**What happens after the window** (owner, 2026-12-04, decision 4 of
[explorer-app-plan.md](explorer-app-plan.md), its G1 (a) and (b)):

- **The window ends at a finalized block on a period boundary** (refined in the review of
  VesperBats/eth2swarm#62): `--to` names the last block of a period and `--end` ends
  there (blocks1 does not run on to the boundary by itself; a `--to` inside a period ends
  nothing), and blocks1 writes that period's `period:<p>` once it is final (up to 27 hours later), then an **end
  record** naming the last block, its hash and its period, proven through that period
  record (`blocks1.md`, *`EndRecord`*). A period boundary is not a unit boundary: the blocks
  after the last complete unit are in blocks1 but in no tx1 or addr1 unit. A bounded run with
  `--end` (`explorer-follower-interfaces.md`) ends blocks1 there in its `finish` (tx1 and
  addr1 read it once they have an end of their own); without `--end`, `--to` is only a stop.
- **lc1 keeps running** on its own clock after that, for as long as the explorer should
  stay open. Without it the week becomes unreadable about 51 minutes after the stop.
- **How long** is not set yet. It is the lifetime of every batch of the week, not only
  lc1's, since the data has to stay retrievable as long as lc1 leads to it; the owner sets
  it with M9's batch proposal.

### Postage

The rules of `.claude/agent/postage.md` apply unchanged:

- **One batch per index.** Every dataset has its own batches: blocks1, tx1, addr1
  (permanent and lower, as `addr-import` splits them), the state1 base, and `lc1` (no
  state1 slices under option C). Heads, anchors and origin records go to each dataset's longest-lived batch.
- **The owner buys every batch.** For a fixed week that is one set, bought before the run,
  except the state1 base's: the base is built after the week and uploaded for about 2.4
  days at 45 chunks a second, so its batch is proposed when the base is ready to upload,
  and its lifetime starts there.
  The follower is given each batch with `--batch` and `--lower-batch` and never falls back
  to a node's first usable batch.
- **Lifetimes:** the week plus the time the explorer stays open after it (*A fixed week
  first*; the owner sets it with M9's proposal) for all of them (the state1 base's from
  its upload until the explorer closes), so the dataset stays
  readable after the run. The cost below prices an eight-day run, so a longer open time
  costs more. addr1's lower slices follow `addr-import`'s existing
  rule (a lower batch whose TTL covers the slice's remaining life plus `--grace-days`,
  else the permanent batch).
- **Depth from the written count, not the kept count.** A batch pays for 2^depth slots
  until it expires, and every chunk written takes one, merged-away slices included.
- **A capacity check while streaming.** The directory sink has `addr-upload`'s check; the
  Bee sink has none, and an immutable batch's full bucket stops the run. The follower
  therefore reads each batch's utilization from the node (`/stamps`) as it goes and stops
  cleanly, with the batch named, well before a bucket fills.

Sized with the written figures above, the fullest bucket at most half full as `stamps
plan` sizes it:

| Batch | Stamped in a week | Depth | Slots |
|---|---|---|---|
| blocks1 | about 3.6 M | 24 | 16.8 M |
| tx1 | about 0.8 M | 22 | 4.2 M |
| addr1 | about 2.4 M | 23–24 | 8.4–16.8 M |
| state1 base | about 9.4 M | 25 | 33.6 M |
| `lc1` | about 0.01 M | 21 | 2.1 M |

About 65–75 M slots in all. At $0.72–1.44 per million slots a month, that is roughly
$45–110 a month, or about $12–30 for an eight-day run (the base's batch priced over the
same eight days, from its upload on). The state1 row is option C
(2026-12-05); the plan's earlier filtered base and slices came to 115–140 M slots
([explorer-state-options.md](explorer-state-options.md)).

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
  recent blocks can go before older ones. Batches that expire whole are predictable (M11).
- **Pointers** such as head records and `lc1` records are new SOCs under new identifiers
  and need no mutable batch either.

## Milestones

Hours exclude the state plan's own parts, except M5, which does their account-trie share
(option C, 2026-12-05).

- [ ] **M0. Capacity and throughput check on bee-factory** (8–12 h; depends on nothing).
  bee-factory filled past one reserve: what is evicted, the storage radius afterwards, and
  whether pinned chunks are still retrievable through the queen. Erigon → Bee chunks per
  second into bee-factory (exempt from the postage rules). The week needs about 45 chunks
  a second sustained; Swarm mainnet's rate is measured in M9.
  Results: [explorer-m0.md](explorer-m0.md). Not measured there: eviction past two
  reserves (the owner skipped that run), retrieval of a chunk only a pin holds, and the
  Erigon → Bee rate.
- [ ] **M1. Shared follower and chunk sinks** (15–25 h; after M0). `ethswarm follow` with
  Bee and directory sinks, state file with records written ahead, in-order publication,
  one batch per index and the utilization check; addr1's publication moved into a shared
  module with unchanged output.
- [ ] **M2. blocks1** (35–50 h; after M1). Spec and code: header records with beacon
  proofs, body, lean receipts, origin record, period proof records, the anchor kinds of all
  three eras; a reader that checks a header from
  `historical_summaries` and by parent-hash walk; the end record (kind 15) and the window
  ending at a finalized block on a period boundary, after the last `period:<p>` (*A fixed
  week first*).
- [ ] **M3. tx1** (15–25 h; after M1). tx hash → (block, index) in addr1-style slices
  sharing `src/addr/slice.rs`; reader conformance vectors.
- [ ] **M4. addr1 in the follower** (5–10 h; after M1). A new index from the window's
  start, `TRACE` from `trace_block`, stopping at the window's end.
- [ ] **M5. state1 for the window** (50–80 h; after M1). Option C of
  [explorer-state-options.md](explorer-state-options.md) (owner's choice, 2026-12-05):
  state1's base of the whole account trie at the window's last block, no slices, no storage,
  no code, specified in [state1.md](state1.md). Five parts: the spec, the trie core, the
  record formats and an offline reader, a resumable dump and base builder, and a resumable
  upload with the head record and `state-get account`. The trie core and the reader live
  in `crates/verify` (the trie core in `crates/format` since 2026-12-25), so M7's wasm module takes them as they are; the wasm reader and the
  balance on the address page stay M7's and M8's. The 4–8 h that
  explorer-state-options.md counts inside M5 for the upload, the wasm reader and the
  address page stay in M5's range, so M7's and M8's ranges may overlap them by a few
  hours; the total is not reduced for it. It needs none of
  #52's parts first; it does those parts' account-trie share early.
- [ ] **M6. Light-client records (`lc1`)** (10–15 h; after M1). The follower publishes
  period updates, finality updates and `historical_summaries` with their proof, from a
  beacon node's light-client API; backfill of all periods since Altair; a reader check
  that walks from a checkpoint to the newest finalized header. lc1 keeps running after the
  window's last block (*A fixed week first*).
- [ ] **M7. Wasm verifier** (20–35 h; after M2–M4 and M6, and M5's trie core and offline
  reader, its parts 2 and 3). First prove `blst` (or a pure Rust BLS
  fallback) on `wasm32-unknown-unknown`; then one wasm module with `myotis-consensus`, the
  blocks1, tx1, addr1 and state1 readers, and the `historical_summaries` check, exposing
  only "verify this" calls to JavaScript. Myotis-side changes go through Myotis's own
  review rules.
- [ ] **M8. Web app** (25–40 h; after M7). HTML plus bee-js around the wasm module: anchor
  from the HTML, IndexedDB trust state, the weak-subjectivity check, anchor shown in the
  UI and settable by URL parameter; pages for block by number, tx by hash, address
  history and balance, linked block → tx → address. Links, reads and verification:
  [explorer-app-plan.md](explorer-app-plan.md).
- [ ] **M9. One-week run on Swarm mainnet** (15–25 h; after M8). *Running since 2026-12-06*,
  from period 1930 with no end, on the owner's instructions ([mainnet-run.md](mainnet-run.md));
  the throughput test and the runbook's long-jobs verdicts are still open. First the node: the
  nuc's standalone Bee (`bee-mainnet`, API on the default port 1633; no DAppNode on any
  host, owner, 2026-12-04) is at 2.8.3 (its `/health`, 2026-12-04); `runbook.md` lists a mainnet node and its funding as open, so its funding is
  checked (xDAI and xBZZ are the owner's) and the docs that still name a DAppNode Bee were corrected on 2026-12-04. Then a throughput test with a
  small batch the owner approved, and the week itself: the follower runs on the nuc, the
  app is uploaded to Swarm and reads through another node, batches proposed and recorded,
  `runbook.md` updated.
- [ ] **M10. Head following** (20–30 h, later, not in the total; after M9). Tip records by
  block hash for blocks1 and tx1, addr1's tip index, optimistic `lc1` updates, a reorg test
  on Anvil. blocks1's tip records and the optimistic updates came first, on 2026-12-05
  (`explorer-live.md`, part 2), addr1's tip index on 2026-12-26; tx1's remains.
- [ ] **M11. Rolling window** (20–30 h, later, not in the total; after M9). A retention
  length in the origin records of addr1, tx1 and blocks1, readers that derive the start
  from it, a merge-level cap; format notes in the docs first.

**Total M0–M9: about 200–315 hours** (M5 at 50–80 h since 2026-12-05). M2–M4 and M6 can run in parallel after M1. The app
can show blocks and transactions once M2, M3, M6 and M7's first readers work, and add
balances last, so a block and transaction explorer can be shown early.

```text
M0 ──▶ M1 ──┬──▶ M2 blocks1 ──┐
            ├──▶ M3 tx1 ──────┤
            ├──▶ M4 addr1 ────┤
            ├──▶ M6 lc1 ──────┼──▶ M7 wasm verifier ──▶ M8 web app ──▶ M9 week on Swarm ──▶ M10 head
            └──▶ M5 state1 ───┘  (M7 needs M5's parts 2 and 3; M5's upload runs in M9)
```

## Owner decisions this plan needs

1. **How the plan lands** (`.claude/agent/multi-pr-plans.md`): M1–M9 are several PRs, so
   they go through a feature branch, for example `feature/explorer`, and the owner says
   whether the parts may be merged into it without them. The dependency on #52 this
   decision was about is gone since option C (2026-12-05): M5 lands on the feature branch
   like the other milestones.

2. **Where the week runs:** Swarm mainnet through the nuc's standalone Bee (recommended), or a
   local node that pins everything and does not test network retrieval.
3. **State for the week:** a full base (45–55 M chunks, the reader unchanged) or a filtered
   base (presence map and lazy upload), first to be decided after the state plan's part 0
   had measured the sizes.
   [explorer-state-options.md](explorer-state-options.md) adds two options with measured
   sizes: proofs of the touched accounts at the window's end, and state1's account base at
   the window's end without slices (recommended there). **Decided 2026-12-05:** that last
   one (option C), without contract code; M5 above.
4. **Beacon source** for `lc1` and the period proofs: `roost` or the nuc's consensus
   client.
5. **Erigon for the week:** the follower holds the nuc's one heavy-client slot
   (`runbook.md`, step 0) for the whole week, alongside the month index follower and the
   year build on the same node. Which of them pauses, or whether zbox serves the follower's
   blocks and receipts (it has no traces, so addr1 would lose `TRACE`).
6. **Where the week's state1 base sits** (was: the generation length, 2^16 blocks or
   shorter, which only slices needed). blocks1 ends the window on the last block of a
   beacon period (*A fixed week first*), which is a multiple of 2^16 about once in 65,536
   periods. **Decided 2026-12-05:** the base at blocks1's last block with
   `generation_bits = 0` ([state1.md](state1.md), *Publishing*), off state1's grid, so the
   week need not wait for a 2^16 boundary.
7. **Head following:** whether finalized (about 15 minutes behind) is good enough for the
   first explorer, with M10 later. *Answered 2026-12-05, to be confirmed in writing on PR 103:* head blocks now, through
   optimistic updates and blocks1 tip records; tx1's and addr1's tip indexes stay in M10 (addr1's built 2026-12-26)
   (`explorer-live.md`, owner decision 2).
8. **Release cadence of the app:** a new build with a fresh anchor at least every 13
   sync-committee periods (about two weeks), or first visits accept a pasted checkpoint
   once the shipped one is too old.
9. **Batches** for every upload outside bee-factory (`.claude/agent/postage.md`): one set per dataset, sized as in *Postage*, bought before the run (the state1 base's when the base is ready).
