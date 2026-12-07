# state1 versions: the state at every block, keyed by state root (design and cost)

Status: **design for the owner's decision, nothing built** (2026-12-07). Figures are
**estimates** from the measurements cited in [state-on-swarm.md](state-on-swarm.md) and
[explorer-state-options.md](explorer-state-options.md), computed by
`scripts/state1-cost.py`, whose inputs are named constants at its top; every batch is one
batch of a whole depth, as the tools stand, unless `--two-batches` is named. The postage price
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
  once that is paid, every version stays readable for at least a day after it was the
  head, not only head−3 to head and the finalized one.
- **Purging is batch expiry** (*Purging*). The base, the small slices and each large slice
  go on batches whose lifetime matches how long readers need them, and a batch is left to
  expire when its data is stale. Nothing is deleted.
- **Cost, accounts only** (what state1 covers today): about **187 to 211 xBZZ per 14 days,
  400 to 452 a month**, with about 22 batch purchases per 14 days; with 4 purchases per 14
  days, about **287** (615 a month). The base is about 90 to 100 of it.
- **Cost, full state** (accounts, storage, code): about **645 to 1,030 xBZZ per 14 days,
  1,380 to 2,210 a month**. The spread is the base (45 to 55 M chunks), which falls either
  side of a batch depth; a sink that stamps one base on two batches would bring the upper
  end to about 640. It writes about 4.2 M chunks a day, 49 a second, more than one node's
  measured 45, so it needs two uploading nodes, which the figures assume.
- **One batch for everything, 14 days** (the coordinator's model), at 90 % fill: accounts
  346 xBZZ (depth 26), full state 692 (depth 27), as the coordinator estimated; at the
  half-full default 692 and 1,383. It purges nothing until the batch expires, and
  state-on-swarm.md's 2.6 M chunks a day undercounts the merges (*Writes*).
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

**Cut into `m` ranges on group boundaries.** A reader needs, from each section, every
entry it rebuilds with: in section 0 every changed account of its bucket, in section `t`
every changed child of its path's node at depth `t − 1`. So a section is cut on those
groups: an entry belongs to its **group key** `g`, the bucket's 23-bit prefix in section
0 and the parent's `4(t − 1)`-bit position in section `t`, and chunk `i` holds the groups
with `⌊g · m / 2^bits⌋ = i`. A reader computes its one chunk from the cover entry's `m`.
The publisher picks the smallest `m` at which every chunk fits in 4,096 bytes; an empty
chunk is still written, so no reader asks for one that does not exist.

In the account trie a hash group has at most 16 entries (560 bytes), so only section 0
can overflow: a bucket
whose changed accounts alone exceed a chunk (keys ground into one prefix). Its chunk then
holds, for that bucket, a page count `n` instead of the entries, and the entries go to
the page identifiers below, pages `p` from 0 to `n − 1`, sorted by key. A reader of that
bucket fetches all `n`: one more round trip, and the attacker pays a transaction per
account per slice to keep it so. A `SliceRecord` says which form it has: a `form` byte, 0
for entries and 1 for a section-0 chunk with paged buckets, which then lists each paged
bucket's prefix and page count beside its other entries. Storage's sections 7 and 8 need
their own group key and overflow rule, written with the storage tries: one contract can
change more slots in a block than a chunk holds.

| Object | Identifier | Payload |
|---|---|---|
| Page `p` of bucket `b` in chunk `i` of a slice's section 0 | `keccak256("eth:<chain>:state1:slice:<k>:<h>:0:<i>:<b>:<p>")`, `<b>` the 23-bit prefix and `<p>` in decimal | `SliceRecord` (kind 29), form 0 |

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
and up to about 105 (or 210 with pending merges), at most 4 KB each (220 to 430 KB, 860 KB with pending merges). About ten times the
seven chunks of state1's base-only read, within the 600 reads a minute Freedom allows a
connected site.

**No probe:** the publisher stores a block's level-0 slice, crown and version record
before the head publisher puts the optimistic record that names the block or a
descendant. An optimistic record that exists then means every version up to it exists, as
tip records already do; head−1 to head−3 and the finalized version were heads earlier.
The head view waits for about 31 chunks a block (62 with storage), under a second or two
at 45 a second, **if those chunks go first**: the publisher keeps one upload queue per
node, with a block's own chunks ahead of merges, and merges ahead of the next base (the
top slice ahead of the base, *Purging*). On one node for accounts, merges then get about
42 chunks a second and the top slice and the base the 27 left after the steady writes:
the top slice takes about 0.6 days, then the base 4 days, and neither holds up a block.
Full state's 49 chunks a second exceed one node, so the backlog of merges would grow
without bound; it needs a second node, and on two the base takes 12 to 14 days.

The alternative is a `state1:ready:<s>` record per slot that readers step back over, as
they do for optimistic records: the head view never waits for state1, and a reader may
see a head whose state is not out yet (*Owner decisions*).

## Purging

Swarm has no delete. A chunk is kept while a batch that stamped it is valid, and a node
may drop it once the batch has expired. So stale state is purged by putting every chunk on
a batch that expires when the chunk is no longer needed, and by never extending that batch.

| What | Needed for | Batches |
|---|---|---|
| Base of generation `S` | from its upload, after the top slice's, until the next base is stored a generation later, plus a day | its own, sized from its staged chunks, bought before its upload |
| Version records, crowns, slices of levels 0 to 13 (up to 8,192 blocks) | until merged and the finalized lag, plus a day for readers: at most 2.2 days | a stream: each batch takes writes until its fullest bucket is 90 % full (the sink's `--max-fill`), then the next; each lives its fill time plus 2.2 days |
| Each slice of level 14 and up | its own upload, `2^k` blocks until its successor is complete, the merge cascade's upload (every lower merge at that boundary first; for the level just below the top, 19 at 2^20, the top slice's upload in the base's queue), the finalized lag, and a day: 3.4 to 75 days for accounts, up to 77.5 for full state | its own, sized from its staged chunks, like the base |
| The top slice | from its upload until the next base is stored, plus a day: about 5.6 days for accounts | its own; uploaded before the next base |

- **What a version keeps:** a version stays readable while every slice of its cover lives:
  each slice's batch lives a day past the last version that names it, so every version
  is readable for at least a day after it was the head. Head−3 and the finalized version
  are covered with a wide margin.
- **Purged base:** the old base's batch expires once the new base is stored and every
  version record names it.
- **Purged forks:** orphaned slices sit mostly on the small slices' stream and expire
  with it.
- **Keeping more:** a batch can be topped up to keep its versions longer (anyone holding
  the ID can, so every ID is recorded, `.claude/agent/postage.md`). Keeping a day's
  versions for a month, say, means extending that day's stream batch.

This costs about 22 batch purchases per 14 days. Under `.claude/agent/postage.md` the
owner buys every batch. With **three streams** instead (levels 0 to 13, 14 to 16, 17 and
up with the top slice, each batch living its fill time plus the longest need of its
stream) and a new batch at most weekly, it is 4 purchases per 14 days (5 for full state) at about 75 xBZZ
more for accounts, about 215 for full state (*Cost*). Whether a publisher may buy within a budget the owner sets is a rule change,
the owner's call.

## Cost

`scripts/state1-cost.py`, price of 2026-12-07, steady state.

| Scenario | Base | Written a day | xBZZ / 14 days | xBZZ / month | Purchases / 14 days |
|---|---|---|---|---|---|
| Accounts, generation 2^18 (36 d), batches by lifetime | depth 24 | 1.8 M | **187** (base 98) | 401 | 22 |
| Accounts, generation 2^20 (146 d), batches by lifetime | depth 24 | 1.6 M | 211 (base 89) | 452 | 22 |
| Accounts, 2^20, three streams, new batch at most weekly | depth 24 | 1.6 M | 287 | 615 | 4 |
| Accounts, 2^16 (9 d), batches by lifetime | depth 24 | 2.5 M | 205 (base 133) | 440 | 22 |
| Full, base 45 M, 2^20, batches by lifetime, two nodes | depth 26 | 4.2 M | **645** (base 377) | 1,381 | 22 |
| Full, base 55 M, 2^20, batches by lifetime, two nodes | depth 27 | 4.2 M | 1,031 (base 762) | 2,209 | 22 |
| Full, base 55 M, `--two-batches` (26 + 22) | | 4.2 M | 641 | 1,375 | 26 |
| Full, 2^20, three streams, at most weekly | | 4.2 M | 860 to 1,246 | 1,840 to 2,670 | 5 |
| One batch for 14 days, accounts (90 % / half full) | depth 26 / 27 | | 346 / 692 | | 1 |
| One batch for 14 days, full (90 % / half full) | depth 27 / 28 | | 692 / 1,383 | | 1 |

### Writes

A slice of level `k` holds the distinct changes of `2^k` blocks. Fitted to the week's
measured written accounts (0.18 M in 1,008 blocks, 0.75 M a day, 4.32 M a week), the
distinct accounts grow as about `494 · n^0.84`:

| Level | Blocks | Chunks, accounts | Chunks, full | Needed for |
|---|---|---|---|---|
| 0 | 1 | 27 | 58 | a day |
| 5 | 32 | 480 | 1,144 | a day |
| 13 | 8,192 | 39,119 | 125,020 | 2.2 days |
| 16 | 65,536 | 190,000 | 721,412 | 10.4 days |
| 19 | 524,288 | 897,936 | 4,151,535 | 75 days |

("Needed for" includes the day readers keep a version, *Purging*.)

Every level writes each block's changes once, shrunk by how much they repeat, so the 20
levels together write about 7.8 times what level 0 writes (the merges, levels 1 up, 6.8
times): 1.51 M chunks a day for the account slices, plus 29,000 for version records and
crowns and 65,000 for the base's share (2^20). state-on-swarm.md took the merges to add
3.3 times the leaves, assuming a block is rewritten in about half the levels; its own
shrink assumptions add up to the same 7.8 times as this model, which is why its 2.6 M a
day is low for full state. Hash entries are about two thirds of an account slice:
a changed account changes one node at each of depths 3 to 6, 35 bytes each, against its
50-byte leaf entry.

### Where the cost sits

- **The base is half of it or more**: about half for accounts, 60 to 75 % for full state. Accounts: depth 24 (16.8 M slots for 9.4 M chunks,
  sized from the staged base at 90 % fill), about 90 xBZZ per 14 days. Full state: storage
  is four fifths of the base.
- **The small slices** (levels 0 to 13, 1.41 M chunks a day) are most of the writes but
  are needed at most 2.2 days: about 55 xBZZ per 14 days on a stream of depth-22 batches.
- **The large slices** are few but live long: level 19 is about 0.9 M chunks held 75 days,
  on a whole-depth batch about twice its size.
- **The generation length matters little** from 2^18 up; at 2^16 the base is rewritten
  every 9 days, which costs more than the large slices it saves.

## Reductions that keep every read verified

Already in the figures above:

1. **Batches by lifetime** instead of one batch for everything: 187 to 211 instead of 346
   to 692 xBZZ per 14 days for accounts, and stale data purged within days.
2. **The base sized from its staged chunks** at 90 % fill (`ethswarm stamps plan
   --max-fill 0.9`) instead of the half-full default: depth 24 instead of 25 for accounts,
   half the base's cost. Its chunks are known before the batch is bought, so the margin is
   not needed.
3. **One crown per version**, not per slice.
4. **Sections cut into `m` ranges**, not `2^b`, so a section is not rounded up to a power
   of two.

Further, each with its trade:

5. **A base or large slice on two batches** (`--two-batches`): the sink would stamp each
   chunk on the first batch with room in its bucket, which it cannot today (lower batches
   are chosen by lifetime, and a full batch stops the upload). A 55 M full base then takes
   depths 26 and 22 instead of 27: about 390 xBZZ per 14 days less; for accounts about 5
   to 20 less, on the large slices.

6. **Accounts first.** Storage is about 80 % of a full base and more than half of the
   writes. The explorer needs balances, nonces and code hashes only
   (explorer-state-options.md, *Storage*).
7. **No code**, or code on its own long batch: found by its hash, written once, never
   stale. 7 M chunks, a depth-24 batch at 90 % fill, about 87 xBZZ per 14 days; in the
   full-state figures it is part of the base.
8. **Merge fanout 4** instead of 2: the slices write 0.80 M chunks a day instead of 1.51 M,
   and a cover has up to 30 slices instead of 20 (about 15 on average): a cold read of
   about 80 chunks. Most of the saving is on the cheap small slices.

Small, and against the ask: a version per epoch instead of per block drops levels 0 to 4,
about half of the slices' chunks (0.79 M of 1.51 M a day for accounts), but those are on
the short-lived stream, so it saves about 25 xBZZ per 14 days, and loses the head
versions.

## Open questions

- **Throughput for full state:** 4.2 M chunks a day is 49 a second, above the 45 measured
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

1. **Scope:** accounts only (recommended: about 187 to 287 xBZZ per 14 days) or full state
   (645 to 1,250, and a second upload node).
2. **Generation length:** 2^18 blocks, about 36 days (recommended, the cheapest), or 2^20.
3. **Batches:** by lifetime (about 22 purchases per 14 days) or three streams at most
   weekly (4 purchases, about 75 xBZZ per 14 days more for accounts); and whether a
   publisher may buy within a budget the owner sets (a rule change to
   `.claude/agent/postage.md`).
4. **Head ordering:** state1 versions gate the optimistic record (recommended: no probing,
   the head view about a second later), or a `state1:ready:<s>` record per slot.
5. **Merge fanout:** 2 (recommended) or 4.
