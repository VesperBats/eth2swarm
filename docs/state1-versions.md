# state1 versions: the state at every block, keyed by state root (design and cost)

Status: **design for the owner's decision, nothing built** (2026-12-07). Figures are
**estimates** from the measurements cited in [state-on-swarm.md](state-on-swarm.md) and
[explorer-state-options.md](explorer-state-options.md), computed by
`scripts/state1-cost.py`, whose inputs are named constants at its top. The postage price
is Bee's `/chainstate` on the nuc's mainnet node, 2026-12-07 (213,041 PLUR a chunk per
Gnosis block), checked against the state1 nibble-0 batch: depth 22 for 14 days cost
21.6 xBZZ, and the model gives 21.6.

The owner asked (2026-12-07) for state1 to follow mainnet:

- a new version **every block**;
- several versions readable at once: the head, about **three heights below it**, and at
  least the **last finalized** block;
- versions **keyed by state root** (owner's choice, 2026-12-07), the root a reader already
  holds from a verified header;
- and how stale state is **purged**.

This note specifies what changes in [state1.md](state1.md) for that, and what it costs. It
fills in the slices that state-on-swarm.md sketches, for the account trie as state1.md has
it, and prices storage tries and code alongside.

## Summary

- **Keeping versions costs nothing extra.** Swarm cannot overwrite or delete, so a version
  stays readable as long as the chunks it names live. Writing every block is what costs;
  once that is paid, every version of at least the last day is readable, not only head−3
  to head and the finalized one.
- **Purging is batch expiry** (*Purging*). The base, the small slices and each large slice
  go on batches whose lifetime matches how long readers need them, and a batch is left to
  expire when its data is stale. Nothing is deleted.
- **Cost, accounts only** (what state1 covers today): about **170 to 190 xBZZ per 14 days,
  365 to 400 a month**, with about 30 batch purchases per 14 days; with 4 purchases per 14
  days, about **285** (610 a month). The base is about 90 to 100 of it.
- **Cost, full state** (accounts, storage, code): about **630 to 660 xBZZ per 14 days,
  1,350 to 1,420 a month**, or 880 to 910 with 5 purchases. It writes about 4.3 M chunks a
  day, 50 a second, more than the 45 a second measured on one node.
- **One batch for everything, 14 days** (the coordinator's model): accounts 346 xBZZ, full
  state 1,383 (depth 28, not the 27 and 700 estimated, because state-on-swarm.md's 2.6 M
  chunks a day undercounts the merges, *Writes*).
- **Recommended:** accounts only, generation 2^18 blocks, batches by lifetime, and a
  decision on who buys them (*Owner decisions*).

## Design

### What a version is

A version is the state at one block `N` with state root `R`: the base of `N`'s generation
(`S`, with state1.md's base records) plus the **cover** of `(S, N]`, the slices that hold
what changed since `S` (state-on-swarm.md, *The mountain range*). A reader holding `R`
from a verified header reads the **version record** for `R`, which names the cover, and
then fetches the rest in one wave.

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
  22, found by block hash) stays for the datasets that use it (the week's and the nibble-0
  mainnet run). A dataset that follows the chain is a new dataset under a new key, as
  state1.md requires, and writes no kind-22 record.
- The `slice:` prefix state1.md reserves is used here; kinds 28 and 29 follow blocks1's 27.

**Keyed by state root.** The version record is found by `R` itself, so a reader asks for
exactly the root it is about to verify against, and two forks at one height never collide.
The slices are named by their last block's hash, so a slice built on a block that is
reorganized away is never named again.

### `VersionRecord` (kind 28)

| Field | Type | Meaning |
|---|---|---|
| `generation_start` | u64 | `S` |
| `generation_bits` | u8 | 16, 18 or 20 (*Owner decisions*) |
| `bucket_bits`, `crown_depth`, `path_depth` | u8 × 3 | as in `HeadRecord` |
| `count` | u8 | the cover's entries |
| `cover` | `count` entries | newest first |

A cover entry is `level` (u8), the last block's number (u64) and hash `h` (32 bytes), and
per section the number of key ranges `m` it is cut into (u32 each, five sections for the
account trie, seven with storage): 61 or 69 bytes.

The record names no block: it describes the state `R`, and the reader takes `N` from the
header it holds. The reader checks that the entries tile `(S, N]` exactly, newest first:
the first ends at `N`, each starts where the one after it ends, the last starts at `S`,
and a level-`k` entry ends at `S` plus a multiple of `2^k`. Any such tiling is accepted,
not only the set bits of `N − S`:

- **A pending merge** stays two level-`k` entries until the merged level-`k + 1` slice is
  stored; only then does a version record name it. A merge never holds up a version
  (state-on-swarm.md, *The mountain range*: readers keep using the slices it replaces).
- **The handover:** after `S + 2^generation_bits`, until the next base is stored, the
  cover keeps the old base and starts with the top slice of level `generation_bits`.

At most `2 × (generation_bits + 1)` entries, 2,900 bytes at 2^20: one chunk. The record is
a hint like every other: a wrong cover only makes the rebuilt root differ from `R`.

The crown of `N` is written once per version, under `R`, instead of once per slice: a
merged slice's crown would repeat the crown of its last block's version.

### Slices

A slice of level `k` holds, as of its last block, everything that changed in its `2^k`
blocks (state-on-swarm.md, *Slices*), in sections the reader fetches one chunk of each:

| Section `t` | Holds, sorted by key |
|---|---|
| 0 | account leaf entries: key and slim account, or an empty value for a removed account |
| 3, 4, 5, 6 | hash entries of the account trie: the changed children at depth `t`, by node position (its nibbles, zero-padded to a 256-bit key) and reference |
| 7, 8 | storage: slot leaf entries and storage-trie hash entries, once storage is specified |

**Cut into `m` equal key ranges.** Chunk `i` of a section holds the entries whose key `x`
has `⌊x · m / 2^256⌋ = i`, so a reader computes the one chunk it needs from the cover
entry's `m`. The publisher picks the smallest `m` at which every chunk fits in 4,096
bytes. An empty chunk is still written, so no reader asks for one that does not exist. A
chunk that would not fit at any reasonable `m` (keys ground into one range) splits like a
bucket (state1.md, *Split buckets*): it names 16 sub-chunks, one more fetch per level.

Merging two slices of level `k` gives one of level `k + 1`, newest value wins.

### Reorgs

- The publisher builds a level-0 slice per block, and keeps its own working copy of the
  buckets and hash groups with an undo for every block above the finalized one (64 to 96
  blocks). On a reorg it rolls back to the fork point and publishes the new branch's
  slices, merges and version records under the new block hashes.
- Slices that contain an orphaned block are named by an orphaned hash and are not named
  again. They expire with their batch (*Purging*).
- Two blocks with one state root share one version record, which proves the same state
  on both; its cover names one branch's slices. Since Dencun every block writes its parent
  beacon root into state (EIP-4788), so two forks practically never reach the same root.

### Reading, and never probing

The reader gets every state root from what the app already verifies:

| Version | State root from |
|---|---|
| Head `H` | the optimistic record's execution header (explorer-live.md, *Head blocks*) |
| `H − 1` to `H − 3` | the tip records the app walks down by `parent_hash` |
| Finalized `F` | `lc1`'s finality update and `hdr:<F>` in blocks1 |

Then two round trips: the version record, then one wave with the base's path record and
bucket, the version's three crown records, and one chunk of each section of each cover
slice. Base records and slices never change, so a reader caches them; the next block's
read fetches the version record, its crown and the newest slice's sections.

**Cold read:** about 6 + 5 × (cover length) chunks, so about 55 for an average cover of 10
and up to about 105 (or 210 with pending merges), at most 4 KB each. About ten times the
seven chunks of state1's base-only read, within the 600 reads a minute Freedom allows a
connected site.

**No probe:** the publisher stores a block's level-0 slice, crown and version record
before the head publisher puts the optimistic record that names the block or a
descendant. An optimistic record that exists then means every version up to it exists, as
tip records already do; head−1 to head−3 and the finalized version were heads earlier.
The head view waits for about 32 chunks a block (60 with storage), under a second or two
at 45 a second, if the publisher uploads them ahead of its merges. The alternative is a
`state1:ready:<s>` record per slot that readers step back over, as they do for optimistic
records (*Owner decisions*).

## Purging

Swarm has no delete. A chunk is kept while a batch that stamped it is valid, and a node
may drop it once the batch has expired. So stale state is purged by putting every chunk on
a batch that expires when the chunk is no longer needed, and by never extending that batch.

| What | Needed for | Batches |
|---|---|---|
| Base of generation `S` | from its upload, through the generation, until the next base is stored | its own, sized from its staged chunks, bought before its upload |
| Version records, crowns, slices of levels 0 to 13 (up to 8,192 blocks) | until merged, plus the finalized lag and half a day for readers: at most 1.7 days | a stream: each batch takes writes until its fullest bucket is 90 % full (the sink's `--max-fill`), then the next; each lives its fill time plus 1.7 days |
| Each slice of level 14 and up, and the top slice | `2^k` blocks until merged (2.3 to 73 days), the top slice through the handover | its own, sized from its staged chunks, like the base |

- **What a version keeps:** a version stays readable while every slice of its cover lives,
  at least a day after it was the head. Head−3 and the finalized version are covered with
  a wide margin.
- **Purged base:** the old base's batch expires once the new base is stored and every
  version record names it.
- **Purged forks:** orphaned slices sit mostly on the small slices' stream and expire
  with it.
- **Keeping more:** a batch can be topped up to keep its versions longer (anyone holding
  the ID can, so every ID is recorded, `.claude/agent/postage.md`). Keeping a day's
  versions for a month, say, means extending that day's stream batch.

This costs about 30 batch purchases per 14 days. Under `.claude/agent/postage.md` the
owner buys every batch. With **three streams** instead (levels 0 to 13, 14 to 16, 17 and
up with the top slice, each batch living its fill time plus the longest need of its
stream) and a new batch at most weekly, it is 4 purchases per 14 days at about 100 xBZZ
more for accounts, 250 for full state (*Cost*). Whether a publisher may buy within a budget the owner sets is a rule change,
the owner's call.

## Cost

`scripts/state1-cost.py`, price of 2026-12-07, steady state.

| Scenario | Base | Written a day | xBZZ / 14 days | xBZZ / month | Purchases / 14 days |
|---|---|---|---|---|---|
| Accounts, generation 2^18 (36 d), batches by lifetime | depth 24 | 1.8 M | **170** (base 98) | 365 | 30 |
| Accounts, generation 2^20 (146 d), batches by lifetime | depth 24 | 1.65 M | 186 (base 89) | 399 | 30 |
| Accounts, 2^20, three streams, new batch at most weekly | depth 24 | 1.65 M | 284 | 609 | 4 |
| Accounts, 2^16 (9 d), batches by lifetime | depth 24 | 2.6 M | 193 (base 132) | 413 | 29 |
| Full, base 45 M, 2^20, batches by lifetime | depth 26 | 4.3 M | **628** (base 404) | 1,345 | 34 |
| Full, base 55 M, 2^20, batches by lifetime | depth 26 + 22 | 4.3 M | 663 (base 438) | 1,421 | 34 |
| Full, 2^20, three streams, at most weekly | | 4.3 M | 879 to 913 | 1,880 to 1,960 | 5 |
| One batch for 14 days, accounts (max-fill 0.9 / 0.5) | depth 26 / 27 | | 346 / 692 | | 1 |
| One batch for 14 days, full | depth 28 | | 1,383 | | 1 |

### Writes

A slice of level `k` holds the distinct changes of `2^k` blocks. Fitted to the week's
measured written accounts (0.18 M in 1,008 blocks, 0.75 M a day, 4.32 M a week), the
distinct accounts grow as about `494 · n^0.84`:

| Level | Blocks | Chunks, accounts | Chunks, full | Needed for |
|---|---|---|---|---|
| 0 | 1 | 28 | 60 | minutes |
| 5 | 32 | 491 | 1,174 | minutes |
| 13 | 8,192 | 40,092 | 128,113 | 1.2 days |
| 16 | 65,536 | 193,815 | 735,906 | 9 days |
| 19 | 524,288 | 915,981 | 4,234,975 | 73 days |

Every level writes each block's changes once, shrunk by how much they repeat, so the 20
levels write about 7.6 times what level 0 writes: 1.54 M chunks a day for the account
slices, plus 29,000 for version records and crowns and 65,000 for the base's share (2^20).
state-on-swarm.md assumed that a block is rewritten in about half the levels (3.3 times
the leaves), and its own shrink assumptions add up to about 7.8 times; that is why its
2.6 M a day is low for full state. Hash entries are about two thirds of an account slice:
a changed account changes one node at each of depths 3 to 6, 35 bytes each, against its
50-byte leaf entry.

### Where the cost sits

- **The base is half of it or more.** Accounts: depth 24 (16.8 M slots for 9.4 M chunks,
  sized from the staged base at 90 % fill), about 90 xBZZ per 14 days. Full state: storage
  is four fifths of the base.
- **The small slices** (levels 0 to 13, 1.45 M chunks a day) are most of the writes but
  live under two days: about 50 xBZZ per 14 days on a stream of depth-22 batches.
- **The large slices** are few but live long: level 19 is about 0.9 M chunks held 73 days.
- **The generation length matters little** from 2^18 up; at 2^16 the base is rewritten
  every 9 days, which costs more than the large slices it saves.

## Reductions that keep every read verified

Already in the figures above:

1. **Batches by lifetime** instead of one batch for everything: 170 to 190 instead of 346
   to 692 xBZZ per 14 days for accounts.
2. **The base sized from its staged chunks** at 90 % fill (`ethswarm stamps plan
   --max-fill 0.9`) instead of the half-full default: depth 24 instead of 25 for accounts,
   half the base's cost. Its chunks are known before the batch is bought, so the margin is
   not needed. A large base may take two batches (the sink stamping each chunk on the
   first with room in its bucket): 55 M chunks on depths 26 and 22 instead of 27.
3. **One crown per version**, not per slice.
4. **Sections cut into `m` key ranges**, not `2^b`, so a section is not rounded up to a
   power of two.

Further, each with its trade:

5. **Accounts first.** Storage is about 80 % of a full base and more than half of the
   writes. The explorer needs balances, nonces and code hashes only
   (explorer-state-options.md, *Storage*).
6. **No code**, or code on its own long batch: found by its hash, written once, never
   stale. 7 M chunks, a depth-24 batch at 90 % fill, about 87 xBZZ per 14 days; in the
   full-state figures it is part of the base.
7. **Merge fanout 4** instead of 2: the slices write 0.82 M chunks a day instead of 1.54 M,
   and a cover has up to 30 slices instead of 20 (about 15 on average): a cold read of
   about 80 chunks. Most of the saving is on the cheap small slices.

Small, and against the ask: a version per epoch instead of per block drops levels 0 to 4,
about half of the slices' chunks (0.8 M of 1.54 M a day for accounts), but those live
minutes, so it saves about 25 xBZZ per 14 days, and loses the head versions.

## Open questions

- **Throughput for full state:** 4.3 M chunks a day is 50 a second, above the 45 measured
  on one node in M0, and the full base takes 12 to 14 days to upload at that rate. It needs
  a second uploading node or a faster one, measured before full state is planned.
- **Storage tries** are not specified (state-on-swarm.md, *Open questions*), so the full
  state figures stand on its rough storage numbers: 1.6 hash entries per changed slot and
  31 to 38 M base chunks.
- **The slice writer** needs the changed keys of every block: Erigon's change sets or a
  prestate tracer until Amsterdam's access lists (state-on-swarm.md, *Publishing*), and
  an undo per unfinalized block.
- **The union fit** (`494 · n^0.84`) is extrapolated beyond the measured week for levels
  13 to 20; the large slices' size and the base's share of the cost move with it.
- **Read cost in the browser:** about 55 chunks for a cold account read, unmeasured
  against Freedom's budget.

## Owner decisions

1. **Scope:** accounts only (recommended: about 170 to 285 xBZZ per 14 days) or full state
   (630 to 910, and a second upload node).
2. **Generation length:** 2^18 blocks, about 36 days (recommended, the cheapest), or 2^20.
3. **Batches:** by lifetime (about 30 purchases per 14 days) or three streams at most
   weekly (4 purchases, about 100 xBZZ per 14 days more for accounts); and whether a publisher may buy
   within a budget the owner sets (a rule change to `.claude/agent/postage.md`).
4. **Head ordering:** state1 versions gate the optimistic record (recommended: no probing,
   the head view about a second later), or a `state1:ready:<s>` record per slot.
5. **Merge fanout:** 2 (recommended) or 4.
