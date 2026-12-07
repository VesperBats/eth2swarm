# state1 versions: the state at every block, keyed by state root (design and cost)

Status: **design for the owner's decision, nothing built** (2026-12-07). Figures are
**estimates** from the measurements cited in [state-on-swarm.md](state-on-swarm.md) and
[explorer-state-options.md](explorer-state-options.md), computed by
`scripts/state1-cost.py`, whose inputs are named constants. The postage price is Bee's
`/chainstate` on the nuc's mainnet node, 2026-12-07 (213,041 PLUR a chunk per Gnosis
block), checked against the state1 nibble-0 batch: depth 22 for 14 days cost 21.6 xBZZ,
and the model gives 21.6.

The owner asked (2026-12-07) for state1 to follow mainnet:

- a new version **every block**;
- several versions readable at once: the head, about **three heights below it**, and at
  least the **last finalized** block;
- versions **keyed by state root** (owner's choice, 2026-12-07), the root a reader already
  holds from a verified header;
- and how stale state is **purged**.

This note specifies what changes in [state1.md](state1.md) for that, and what it costs. It
fills in the slices that state-on-swarm.md sketches, with the account trie as state1.md
has it, and prices storage tries and code alongside.

## Summary

- **Keeping versions costs nothing extra.** Swarm cannot overwrite or delete, so a version
  stays readable as long as the chunks it names live. Writing every block is what costs;
  once that is paid, every version of roughly the last day is readable, not only head−3
  to head and the finalized one.
- **Purging is batch expiry** (*Purging*, below). The base and each size of slice go on
  batches whose lifetime matches how long readers need them, and a batch is left to
  expire when its data is stale. Nothing is deleted.
- **Cost, accounts only** (what state1 covers today), a version every block: about
  **130 xBZZ per 14 days, about 280 a month**: the base about 90, the slices and version
  records about 40, with short-lived slices on batches rotated daily.
- **Cost, full state** (accounts, storage, code): about **525 to 950 xBZZ per 14 days,
  1,100 to 2,000 a month**. The spread is the base's size (45 to 55 M chunks), which falls
  either side of a batch depth; split across two batches the upper end is about 740.
  It also writes about 4.5 M chunks a day, more than the 45 chunks a second (3.9 M a day)
  measured on one node.
- **The coordinator's estimate** of about 700 xBZZ per 14 days for full state, from one
  batch holding the base and 14 days of writes, is in the right range for the wrong
  reason: on one batch the full state needs depth 28, about **1,380 xBZZ**, because
  state-on-swarm.md's 2.6 M chunks a day undercounts the merges (*Writes*, below).
  Separate batches by lifetime halve it.

## Design

### What a version is

A version is the state at one block `N` with state root `R`: the base of `N`'s generation
(`S`, unchanged from state1.md) plus the **cover** of `(S, N]`, the slices that hold what
changed since `S`, as in state-on-swarm.md, *The mountain range*. A reader holding `R`
from a verified header reads the **version record** for `R`, which names the base and the
cover, and then fetches the rest in one wave.

### Identifiers

New, beside state1.md's (`<R>` and `<h>` as `0x` and 64 lower-case hex digits):

| Object | Identifier | Payload |
|---|---|---|
| Version of state root `R` | `keccak256("eth:<chain>:state1:version:<R>")` | `VersionRecord` (kind 28) |
| Crown part `j` of version `R` | `keccak256("eth:<chain>:state1:crown:<R>:<j>")` | `CrownRecord` (kind 23, unchanged) |
| Slice section chunk | `keccak256("eth:<chain>:state1:slice:<k>:<h>:<t>:<i>")` | `SliceRecord` (kind 29) |

- `k` is the slice's level (it covers `2^k` blocks), `h` the hash of its **last block**,
  `t` the section (*Slices*), `i` the chunk within it.
- The base keeps state1.md's identifiers under `<S>`. The base-only `HeadRecord` (kind
  22, found by block hash) stays for the datasets that already use it (the week's and the
  nibble-0 mainnet run); a dataset that follows the chain is a new dataset under a new
  key, as state1.md requires, and has no kind-22 record.
- The `slice:` prefix state1.md reserves is used here; kinds 28 and 29 follow blocks1's 27.

**Keyed by state root.** The version record is found by `R` itself, so a reader asks for
exactly the root it is about to verify against, and two forks at one height never collide.
The slices are named by their last block's hash, so a slice built on a block that is
reorganized away is never named again (state-on-swarm.md, *The mountain range*).

### `VersionRecord` (kind 28)

| Field | Type | Meaning |
|---|---|---|
| `block` | u64 | `N` |
| `block_hash` | 32 bytes | `N`'s hash, which the reader compares with its header |
| `generation_start` | u64 | `S` |
| `generation_bits` | u8 | 16, 18 or 20 (*Choices*) |
| `bucket_bits`, `crown_depth`, `path_depth` | u8 × 3 | as in `HeadRecord` |
| `cover` | u8, then entries | the cover, newest first |

A cover entry is `level` (u8), the last block's hash `h` (32 bytes), and per section the
number of key bits `b` it is cut at (u8 each, five or seven sections). The cover has one
entry per set bit of `N − S`, at most 20: about 700 bytes, one chunk. The reader checks
that the levels match the set bits of `N − S`, newest (lowest) first, and that each
level-`k` slice ends `2^k` blocks after the one before it ends. The record is a hint like
every other: a wrong cover only makes the rebuilt root differ from `R`.

The crown of `N` is written once per version, under `R`, instead of once per slice: a
merged slice's crown would repeat the crown of its last block's version.

### Slices

A slice of level `k` holds, as of its last block, everything that changed in its `2^k`
blocks (state-on-swarm.md, *Slices*), in sections the reader fetches one chunk of each:

| Section `t` | Holds, sorted by key |
|---|---|
| 0 | account leaf entries: key and slim account, or an empty value for a removed account |
| 3, 4, 5, 6 | hash entries of the account trie: the changed children at depth `t` (node position and reference) |
| 7, 8 | storage: slot leaf entries and storage-trie hash entries, once storage is specified |

A section is cut at `b` key bits, `b` the smallest that fits each chunk in 4,096 bytes:
chunk `i` holds the entries whose key (for a hash entry, its node position) starts with
the `b`-bit value `i`, so a reader computes the one chunk it needs. A chunk that would not
fit at any `b` the others fit at (keys ground into one prefix) splits like a bucket
(state1.md, *Split buckets*): it names its sub-chunks at `b + 4` bits, one more fetch per
level. An empty chunk is still written, so no reader asks for one that does not exist.

Merging two slices of level `k` gives one of level `k + 1`, newest value wins. Readers
keep using the two until the merged one is stored (the address index's `pending`).

### Reorgs

- The publisher builds a level-0 slice per block, and keeps its own working copy of the
  buckets and hash groups with an undo for every block above the finalized one (64 to 96
  blocks). On a reorg it rolls back to the fork point and publishes the new branch's
  slices, merges and version records. The cover's shape depends only on `N − S`, so the
  new branch reuses the same levels under new block hashes.
- Merged slices that contain an orphaned block are named by an orphaned hash and are not
  named again. They expire with their batch (*Purging*).
- Two blocks with one state root would share a version record. Since Dencun every block
  writes its parent beacon root into state (EIP-4788), so two forks practically never
  reach the same root; if they did, the publisher writes the record once and keeps it: it
  proves the same state on both.

### Reading, and never probing

The reader gets every state root from what it already verifies:

| Version | State root from | Reads before the state |
|---|---|---|
| Head `H` | the optimistic record's execution header (explorer-live.md, *Head blocks*) | already read by the app |
| `H − 1` to `H − 3` | the tip records the app walks down by `parent_hash` | already read by the app |
| Finalized `F` | `lc1`'s finality update, `hdr:<F>` in blocks1 | already read by the app |

Then two round trips: the version record, then one wave with the base's path record and
bucket, the version's three crown records, and one chunk of each section of each cover
slice. The base records and the slices never change, so a reader caches them; the next
block's read fetches the version record, its crown and the newest slice's sections.

**Cold read size:** about 5 + 5 × (cover length) chunks, so about 55 for an average
cover of 10 and up to about 105, about 100 to 250 KB. Within the 600 reads a minute
Freedom allows a connected site, but about ten times the seven chunks of state1's
base-only read (state1.md, *Reading an account*).

**No probe:** the publisher stores a block's version record, its crown and its slices
before the head publisher puts the optimistic record that names the block or a
descendant. Then an optimistic record that exists means every version up to it exists,
as tip records already do. Head−1 to head−3 and the finalized version were heads earlier,
so they exist too. The price is that the head view waits for state1: a slice is about 40
chunks for accounts and about 80 with storage, under two seconds at 45 a second. The
alternative is a `state1:ready:<s>` record per slot that the reader steps back over, as
it does for optimistic records; owner decision 3.

## Purging

Swarm has no delete. A chunk is kept while a batch that stamped it is valid, and a node
may drop it once the batch has expired. So stale state is purged by putting every chunk on
a batch that expires when the chunk is no longer needed, and by never extending that batch.

| Class | What | Needed for | Batch |
|---|---|---|---|
| Base | the base of generation `S` | the generation, plus the next base's upload (handover) | one per generation, sized from the staged base, bought before its upload |
| Short | version records, crowns, slices of levels 0 to 13 (up to 8,192 blocks) | until merged, plus the finalized lag: at most about 1.2 days | rotated by fill (below), each living its fill time plus 1.2 days |
| Medium | levels 14 to 16 (up to 9 days) | up to about 9.5 days | rotated by fill |
| Long | levels 17 to 19 (up to 73 days) | up to about 75 days | rotated by fill |

- **Rotated by fill:** a class writes to one batch until its fullest bucket reaches 90 %
  (the sink's `--max-fill`), then to the next. A batch's lifetime is its fill time plus the
  longest life of its class. With a fill time of one day the short class needs a new batch
  every day; with seven days, a weekly one at 80 xBZZ more per 14 days (*Cost*).
- **What a version keeps:** a version stays readable while every slice of its cover lives,
  which is at least a day after it was the head. The finalized version and head−3 are
  covered with a wide margin.
- **Purged base:** the old base's batch expires once the new base is complete and every
  version record names it, plus a day for readers.
- **Purged forks:** orphaned slices sit mostly in the short class and expire with it.
- **Keeping more:** a batch can be topped up to keep its versions longer (anyone holding
  the ID can, so the IDs are recorded, `.claude/agent/postage.md`). Keeping every version
  of a day, or every 2^13th block for a month, is a choice of which classes to extend
  (state-on-swarm.md, *Options*).

Under `.claude/agent/postage.md` the owner buys every batch. Daily rotation means a
purchase a day, so whether rotation is allowed to buy batches within a budget the owner
sets is a rule change, the owner's call (decision 4).

## Cost

`scripts/state1-cost.py`, price of 2026-12-07; xBZZ for the steady state, every class
included.

| Scenario | Base depth | Written a day | xBZZ / 14 days | xBZZ / month |
|---|---|---|---|---|
| Accounts, generation 2^20 (146 d), daily rotation | 24 | 1.8 M | **129** (base 89) | 277 |
| Accounts, generation 2^20, weekly rotation | 24 | 1.8 M | 210 | 449 |
| Accounts, generation 2^18 (36 d), daily rotation | 24 | 2.0 M | 129 | 275 |
| Accounts, generation 2^16 (9 d), daily rotation | 24 | 2.7 M | 159 | 341 |
| Full, base 45 M, generation 2^20, daily rotation | 26 | 4.5 M | **525** (base 404) | 1,125 |
| Full, base 55 M, generation 2^20, daily rotation | 27 | 4.5 M | 946 (base 825) | 2,027 |
| Full, base 55 M on two batches (26 + 25) | | 4.5 M | about 740 | about 1,600 |
| One batch for 14 days, accounts (max-fill 0.9 / 0.5) | 26 / 27 | | 346 / 692 | |
| One batch for 14 days, full | 28 | | 1,383 | |

### Writes

A slice of level `k` holds the distinct changes of `2^k` blocks. Fitted to the week's
measured written accounts (0.18 M in 1,008 blocks, 0.75 M a day, 4.32 M a week), the
distinct accounts grow as about `494 · n^0.84`:

| Level | Blocks | Chunks, accounts | Chunks, full |
|---|---|---|---|
| 0 | 1 | 36 | 74 |
| 5 | 32 | 543 | 1,252 |
| 13 | 8,192 | 37,440 | 116,255 |
| 19 | 524,288 | 753,910 | 3,456,948 |

Every level writes a whole day's changes once, shrunk by how much they repeat, so the 20
levels write about 7 times what level 0 writes: 1.7 M chunks a day for the account slices,
plus 29,000 for version records and crowns and the base's share. state-on-swarm.md
assumed that a block is rewritten in about half the levels (3.3 times the leaves), and its
own shrink assumptions add up to about 7.8 times; that is why its 2.6 M a day is low for
full state. The hash entries are two thirds of an account slice: a changed account
changes one node at each of depths 3 to 6, 35 bytes each, against its 50-byte leaf entry.

### Where the cost sits

- **The base is most of it.** Accounts: depth 24 (16.8 M slots for 9.4 M chunks, sized
  from the staged base at 90 % fill) for about 89 xBZZ per 14 days. Full state: storage
  is four fifths of the base.
- **The slices are cheap because they are short-lived.** 1.8 M chunks a day, most of them
  needed for a day or two, cost about 40 xBZZ per 14 days; held for 14 days on one batch
  they would cost several times that. (The script gives each level its own lifetime; the
  classes of *Purging* group them.)
- **The generation length matters little** from 2^18 up; at 2^16 the base is rewritten
  every 9 days, which costs more than the large slices it saves.

## Reductions that keep every read verified

Already in the figures above:

1. **Short-lived batches per class** instead of one batch for everything: 129 instead of
   346 to 692 xBZZ per 14 days for accounts.
2. **The base sized from its staged chunks** at 90 % fill (`ethswarm stamps plan
   --max-fill 0.9`) instead of the half-full default: depth 24 instead of 25 for accounts,
   half the base's cost. The base's chunks are known before the batch is bought, so the
   margin is not needed.
3. **One crown per version**, not per slice.

Further, each with its trade:

4. **Accounts first.** Storage is about 80 % of a full base and half of the writes. The
   explorer needs balances, nonces and code hashes only (explorer-state-options.md,
   *Storage*).
5. **No code**, or code on its own long batch: found by its hash, written once, never
   stale. 7 M chunks, a depth-24 batch at 90 % fill, about 87 xBZZ per 14 days; in the
   full-state figures it is part of the base.
6. **Merge fanout 4** instead of 2: the slices write 0.93 M chunks a day instead of 1.72 M
   (about 15 to 20 xBZZ per 14 days less for accounts), and a cover has up to 30 slices instead
   of 20 (about 15 on average instead of 10): a cold read of about 80 chunks.
7. **A full base on two batches** (depth 26 and 25, the sink stamping each chunk on the
   first batch with room in its bucket): about 210 xBZZ per 14 days less than one batch of
   depth 27 for a 55 M base.
8. **Finalized merges addressed by number:** merging only finalized blocks above a low
   level would let a reader compute those slices' identifiers from `N` and `S` alone. It
   saves the reader no round trip for the head (the version record is still needed for the
   low levels) and is left out.

Small, and against the ask: updating per epoch instead of per block. It drops levels 0 to
4, more than half of the slices' chunks (1.0 M of 1.7 M a day for accounts), but those live
a day or two, so it saves about 15 xBZZ per 14 days of 129, and loses the head versions.

## Open questions

- **Throughput for full state:** 4.5 M chunks a day is 52 a second, above the 45 measured
  on one node in M0, and the full base takes 12 to 14 days to upload at that rate. It needs
  a second uploading node or a faster one, measured before full state is planned.
- **Storage tries** are not specified (state-on-swarm.md, *Open questions*), so the full
  state figures stand on its rough storage numbers: 1.6 hash entries per changed slot and
  31 to 38 M base chunks.
- **The slice writer** needs the changed keys of every block: Erigon's change sets or a
  prestate tracer until Amsterdam's access lists (state-on-swarm.md, *Publishing*), and
  an undo per unfinalized block.
- **Read cost in the browser:** about 55 chunks for a cold account read against Freedom's
  budget, unmeasured.

## Owner decisions

1. **Scope:** accounts only (recommended: about 130 xBZZ per 14 days) or full state (525
   to 950, and a second upload node).
2. **Generation length:** 2^20 blocks, about 146 days (recommended), or 2^18.
3. **Head ordering:** state1 versions gate the optimistic record (recommended: no
   probing, head view later by a second or two), or a `state1:ready:<s>` record per slot.
4. **Batch rotation:** daily (recommended for cost, but a purchase a day, which under the
   postage rule the owner makes) or weekly (about 80 xBZZ per 14 days more for accounts),
   and whether rotation may buy within a budget the owner sets (a rule change).
5. **Merge fanout:** 2 (recommended) or 4.
