# Explorer live updates: finalized blocks that keep coming, and the head (design)

Status (2026-12-05): **part 1 runs on bee-factory**, the owner's goal being current data a
colleague can verify in the browser on Monday morning. **Part 2 is built** (`ethswarm head`,
the verifier's and the wasm module's readers) and publishes on bee-factory; the app's view is
the web app's part.

The explorer's first data is a fixed five-day window on bee-factory (blocks
26,526,205 to 26,562,204, ended with an end record), and only `lc1` keeps publishing.
The owner asked (2026-12-05) about updates, and about head versus finalized blocks.
This note covers both:

- **Live finalized blocks:** blocks1, tx1 and addr1 keep following the chain after the
  window, about 13 to 19 minutes behind the head, as the follower already does while a
  window is open.
- **Head blocks:** the newest blocks, about half a minute old, shown as unfinalized and
  verified through the light client's optimistic updates. This is the blocks1 and `lc1`
  share of the plan's M10 (*Head following*); addr1's tip index followed on 2026-12-26, tx1's
  stays in M10.

The rolling window (M11, old data expiring with a retention length in the origin
records) is not needed for either. It only matters once a live dataset runs longer than
its batches or the cluster can hold, and stays a later milestone.

## Part 1: live finalized blocks

### A second dataset, not a reopened one

The five-day blocks1 dataset ended: its end record names block 26,562,204 as the last
block it holds (`blocks1.md`, *EndRecord*), and the follower's state says `ended`. A
write-once record cannot be taken back, and a reader that meets it rightly stops there.
So the live data is a **new dataset under a new owner key** (one key publishes one blocks1
dataset per chain, `blocks1.md`, *Identifiers*), started by `ethswarm follow` without
`--to` and without `--end`:

| Dataset | Starts at | Why there |
|---|---|---|
| blocks1 | 26,562,205, the first block of period 1929 | the block after the old end; a period start, so its first period proof has no all-zero entries (findings of the bee-factory load, item 3) |
| tx1, addr1 | unit 415,034 (block 26,562,176) | the unit the old indexes did not reach: they ended on the last full unit, so blocks 26,562,176 to 26,562,204 are in no index today. The new ones cover them; their blocks1 records are in the old dataset |

`lc1` stays as it is: its publisher already runs under the old key, and the live datasets
need nothing new from it.

### What the app changes: datasets as segments

The app config names one owner per dataset today. It becomes a list of segments, newest
last, each with its owner and block range:

```json
"blocks1": [
  { "owner": "0x4719…5a66", "first": 26526205, "last": 26562204 },
  { "owner": "0x<live key>", "first": 26562205 }
]
```

- **blocks1:** the segment whose range holds `n` serves `hdr:<n>`. A walk back over parent
  hashes crosses from the live segment into the old one at 26,562,205 without a change: the
  parent hash links them. The old segment's end record stays what closes it.
- **tx1:** a hash is looked up in the newest segment first, then the older ones. A miss in
  a segment is a verified absence (tx1's cover), so a lookup costs one extra cover per
  segment.
- **addr1:** an address's history is the concatenation of each segment's entries, newest
  segment first, as the address page pages through them.
- **Home and `F`:** unchanged. `F` comes from `lc1`; `hdr:<F>` is read in the live segment.

A mainnet explorer will have the same shape (a fixed week, then a live dataset), so this
is not a bee-factory workaround.

### Running it on bee-factory

- **Capacity:** the cluster holds about 8.2 M distinct chunks (two reserves,
  `explorer-m0.md`), and each node holds 4.06 M today. A live dataset writes about 1 M
  chunks a day (blocks1 0.52 M, tx1 0.11 M, addr1 0.34 M; the plan's table), so the cluster
  is full in about **four days**. Past one reserve the upload rate fell to 36 to 81 chunks a
  second in M0, still above what a live dataset needs: 12 a second, plus about 6 a second
  for the head publisher, which uploads every block's body and receipts before the
  follower uploads them again (*Head blocks*, below). Before it reaches two reserves the run
  stops, or bee-factory is rebuilt with only the live data.
- **Restarts:** the follower keeps its state file and writes records ahead (plan,
  *Resume*). While it follows it is a service, not a job under `long-jobs.md`; its catch-up
  from block 26,562,205 (or after a long stop) is one, and whether it meets that rule is
  for a `docs/runbook.md` step with its evidence, not this note. `head`'s catch-up is bounded
  by construction: from at most 128 blocks below the finalized one, 384 blocks a step, each
  saved.
- **Postage:** bee-factory (`chainID` 1337) is exempt from `postage.md`'s owner questions;
  the batches are immutable, as everywhere.
- **Where it runs:** zbox, like the five-day export, reading Erigon and the beacon node as
  the `lc1` publisher does, and uploading to the queen over the tailnet.

## Part 2: head blocks

### What the light client gives

A `LightClientOptimisticUpdate` carries an attested beacon header and, since Capella, its
execution header (block number `H`, block hash), signed by the sync committee the app
already trusts. It is about one slot behind the chain, so `H` is the head, give or take a
block. It is not finality: a reorg can still replace the newest one or two blocks, and the
spec accepts an optimistic update with a single participant. The app therefore shows the
participation (for example 498 of 512) and refuses fewer than two thirds. Its signature
slot is not signed, so the update must attest a slot at most 8 before it (`lc1.md`, reader
step 3): an old update relabelled with a new slot would otherwise show an old block as the
head. With the readers' step back of 8 slots from the clock, the head shown is at most
about 16 slots old.

### New records

| Object | Identifier | Payload | When |
|---|---|---|---|
| `lc1` optimistic update | `eth:<chain>:lc1:optimistic:<s>` (kind 18, reserved in `lc1.md`) | the `LightClientOptimisticUpdate` with `signature_slot = s` | each slot the source serves a newer one |
| blocks1 tip header | `eth:<chain>:blocks1:tip:<block hash>`, the hash as `0x` and 64 lower-case hex digits (`TipRecord`, kind 27, after state1's 21 to 26, or kind 29 when its files are compressed) | the header RLP and the references of its body and lean receipts, with each file's codec in kind 29 (blocks1.md, *Compression*), as `HeaderRecord` without an anchor proof | before the optimistic record that names the block or a descendant |

- **Named by hash:** a reorg leaves the replaced block's tip record in place, and nothing
  reaches it, since every read starts from the verified head and walks parent hashes.
  Nothing is overwritten, as the tip index of `address-index.md` already requires.
- **In order:** the publisher puts the tip records of every block from `F + 1` to `H`
  before `optimistic:<s>`, so an optimistic record existing means the blocks it names
  exist, and the reader never probes for a block.
- **Stored once, uploaded twice:** bodies and receipts are Swarm files, content-addressed.
  When the block is final, `follow` (a separate process with its own state) fetches it
  again and uploads the same files under the same references, so Swarm keeps one copy of
  their chunks, but both processes stamp and push them: the upload traffic for bodies and
  receipts, most of blocks1's 0.52 M chunks a day, doubles (*Capacity*, above). Whether the
  second stamp takes a second slot of the batch was not counted; both upload through the
  same node (worker1, Bee 2.8.3), whose stamp store keys a stamp by batch and chunk. Head
  following stores about two chunks a block of its own (the tip record and the optimistic
  record), about 14,400 a day.
- **Publisher:** `ethswarm head` (`src/head.rs`) asks the beacon node for
  `/eth/v1/beacon/light_client/optimistic_update` every two seconds, checks each new update
  with its own light client (started from the node's finalized block and the update of
  its period; started again, at most once a minute, when it cannot check an update),
  fetches the blocks from the one it names down to the last block it published (at most
  128 below the finalized one), each by number and kept only if its hash is the one walked
  to, and publishes in the order above. A head more than 384 blocks above them (a long
  stop) is caught up from below, 384 blocks a step, before the next optimistic record.
  The slot is saved in its state file (`head.json`) before the optimistic record is put, so
  a restart never writes a second record for a slot. Measured on bee-factory on 2026-12-05:
  every record is published in the slot it was signed in, so the head the app sees is one
  to two slots (12 to 24 seconds) behind the chain.
- **One owner for both:** the optimistic and tip records go under the live dataset's key
  (the app's config names it as the head's owner), not `lc1`'s: they are new identifiers,
  and the reader checks an optimistic update with the light client it already synced from
  `lc1`'s records, whoever published it.
- **Postage:** on bee-factory the tip records, the optimistic records, bodies and receipts
  are stamped on the live blocks1 batch, whose later `hdr:<n>` upload stores the same bodies
  and receipts again. Whether the head records keep sharing blocks1's batch on mainnet or
  get their own (`postage.md`: one index per batch) is owner decision 4 below. `head` stops
  putting at `--max-fill`, as `follow` does, and records every batch it stamped with in
  `head.json`.
- **Stops and restarts:** one `head` per state directory (`head.lock`); Ctrl-C or
  SIGTERM (systemd's stop) is seen between blocks; a failed step waits a poll before the
  next. The walk down from the head reads hashes only, then fetches and puts one block at
  a time, oldest first.
- **Codec:** `--blocks1-codec none|zstd` says how the bodies and receipts of tip records are
  stored from that run on, kept in `head.json` (none for a new state). Each tip is saved
  with its codec before its put and recorded after it, so a restart with another codec
  builds a tip that may be out again as it was put. A state last saved by a build from
  before codecs keeps no such record: a switch on it is refused until this build has
  published a block with the state's codec. That covers the tip an older build may have put
  unrecorded when the walk reaches it first; after a reorg away from that tip it does not,
  so a state from an older build is switched after a clean stop of it (Ctrl-C; SIGTERM
  stops cleanly only a build that has issue 177's stop).
- **addr1's tip index:** `--addr-tip` also publishes the addresses of each block, on the same
  batch, after the block's tip record and before the optimistic record that leads to it
  (`address-index.md`, *Tip index*).

### What the app reads and verifies

1. **Head:** from the clock, slot `s`. Read `optimistic:<s>`, stepping back at most 8 slots
   (a missed slot or a slow publisher). Verify its signature with the current sync
   committee: `H` and its hash are now verified, with that participation
   (`lc1.mjs`, `head()`; the module's `lc_check_optimistic`, Rust's
   `Verifier::check_optimistic`, which leaves the light client unchanged).
2. **Blocks above `F`** (`blocks1.mjs`, `tip()` and `tips()`): read `tip:<hash of H>`, check that the header hashes to it, then
   follow `parent_hash` down to `F + 1`, whose parent must be `F`'s verified hash. The reads
   are a chain, one after the other (each hash comes from the record above): about 80 to 95
   reads of one chunk each from the head to `F`, 4 to 10 seconds at 50 to 100 ms a read.
   The home page needs only the newest ten; a block page the blocks from `H` down to its
   own, and the app keeps the walk between refreshes. A tip record that also carried a few
   ancestors' hashes would let the reads run in parallel; that is a change of kind 27's
   layout, left to the app's measurements.
3. **At a period boundary** the head pauses for some minutes: an update signed in period
   `P` needs `P`'s committee, which the reader learns from `update:<P − 1>`, published one
   epoch after `P` starts (plus the upload's delay). Until then `head()` finds no record it
   can verify and the app shows the finalized blocks alone. The publisher has no such gap
   while its beacon node serves the current period's update: it applies that update after
   its bootstrap, which names the next committee, and starts again (at most once a minute)
   when a slot's period is past the committees it knows.
4. **Promotion:** once a later finality update passes `n`, block `n` is read and verified
   as a finalized block (`hdr:<n>`), and its unfinalized mark goes. If the finalized hash
   differs from the one shown, the page says the block was replaced by a reorg.

### What the user sees

- **Home:** the newest ten blocks from the head. Those above `F` carry an *unfinalized*
  mark, with a line between them and the finalized ones ("finalized up to #F, 14 minutes
  ago"). The page refreshes the head every slot (12 s) while it is visible, and `F` every
  epoch.
- **Block page of a head block:** a banner "Unfinalized: signed by 498 of 512 of the sync
  committee, not final yet", re-checked on every refresh; "replaced by a reorg" if the
  block drops out of the chain from the head.
- **Transactions in head blocks:** reachable from the block page (block and index,
  verified against the tip header's transactions root). A search by hash finds them only
  once their block is final and its tx1 unit published, up to about half an hour; tx1's tip
  index is M10's rest.
- **Address pages:** also the blocks not final yet, listed apart, where the config says
  `"addrTip": true` ([explorer-app.md](explorer-app.md), *Blocks not final yet*); else finalized
  blocks only.

## Order of work

1. **Live finalized dataset on bee-factory:** start the follower under a new key from
   26,562,205 (no code change expected), and the app's segments (config, blocks1 walk
   across segments, tx1 and addr1 over several segments). Tested on bee-factory with the
   app.
2. **Head:** spec changes in `lc1.md` (optimistic records) and `blocks1.md` (tip records),
   the publisher loop, the readers in the verifier crate and wasm, the app's head view.
   Tested on bee-factory against mainnet's head; reorgs, a long stop, a failed put and a
   restart in `src/head.rs`'s tests on a made-up chain, in place of the Anvil test M10
   plans.

Each step is a PR into `feature/explorer-week`; the app's view parts are coordinated with
the explorer web app's own work (M8).

## Owner decisions

1. **Finalized updates:** a live dataset beside the fixed five days, as above
   (recommended), or the rolling window (M11) first, so that old blocks expire and a run
   never fills the cluster. *Answered 2026-12-05 in the project thread:* "Please do." to the
   live updates, with the goal that a colleague sees current data on Monday that they can
   verify in the browser; to be confirmed in writing on PR 103.
2. **Head:** head blocks through optimistic updates and tip records now, with tx search and
   address history for head blocks later (recommended), the whole of M10 now (tx1 and addr1
   tip indexes too), or finalized only. *Answered 2026-12-05 in the project thread:* "Can
   you add all that now?", after the freshest block time, even unverified, was asked for:
   head blocks now, the rest of M10 later; to be confirmed in writing on PR 103. This answers the
   plan's owner decision 7 (`explorer-follower-plan.md`).
3. **On bee-factory, after about four days:** stop the live run, or rebuild bee-factory
   with only the live data and keep going.
4. **The head records' batch on mainnet:** the live blocks1 batch, as on bee-factory (the
   head records are blocks1's and `lc1`'s newest blocks, under the live key), or a batch of
   their own, short-lived, as `postage.md` asks of a separate index.
