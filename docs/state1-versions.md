# state1 versions: the state at every block, keyed by state root (design and cost)

Status: **design for the owner's decision** (2026-12-07); the **formats and the reader are
built** (2026-12-10, *As built* below, which is binding where it differs from the design).
The follower that publishes them is built too (*The follower, as built*). Figures are
**estimates** from the measurements cited in [state-on-swarm.md](state-on-swarm.md) and
[explorer-state-options.md](explorer-state-options.md), computed by
`scripts/state1-cost.py`, whose inputs are named constants at its top. As the tools stand,
every batch is one batch of a whole depth (`--two-batches` shows the alternative) and
immutable (`.claude/agent/postage.md`: purging by expiry depends on it). The postage price
is Bee's `/chainstate` on the nuc's mainnet node, 2026-12-07 (213,041 PLUR a chunk per
Gnosis block), checked against the state1 nibble-0 batch: depth 22 for 14 days cost
21.6 xBZZ, and the model gives 21.6. The upload rate is that node's, *measured* once: the
nibble-0 upload stored 589,362 chunks in 5,437 seconds (2026-12-06/07), **108 chunks a
second**, beside the explorer's other uploads.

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

- **Versions ride on what every block writes anyway.** Swarm cannot overwrite or delete,
  so a version stays readable as long as the chunks it names live. Head−3 to head and the
  finalized version need nothing beyond the per-block writes and a **slack** on every
  batch (*Purging*): one day of slack is about 17 xBZZ per 14 days for accounts, and
  it is also what a stopped publisher or a late purchase eats into.
- **Purging is batch expiry** (*Purging*). The base, the small slices and each large slice
  go on immutable batches whose lifetime matches how long readers need them, and a batch
  is left to expire when its data is stale. Nothing is deleted.
- **Cost, accounts only** (what state1 covers today), one day of slack: about **169 to 189
  xBZZ per 14 days, 362 to 405 a month**, with about 14 batch purchases per 14 days; with
  3 to 4 purchases, about **277**. The base is about 90 of it.
- **Cost, full state** (accounts, storage, code): about **567 to 937 xBZZ per 14 days,
  1,220 to 2,010 a month**. The spread is the base (47 to 54 M chunks), which falls either
  side of a batch depth; a sink that stamps one base on two batches would bring the upper
  end to about 590. It writes about 2.6 M chunks a day, 30 a second, which one node holds at
  the measured 108 a second. **These figures are too low**: the base published on
  2026-12-20 to 22 is 80.8 M chunks (mainnet-run.md), which needs depth 27, so neither the
  567 nor the two-batch figure holds; and the writes are about 3.0 M a day or more,
  extrapolated from 362 mainnet blocks with merges up to level 9 (state1-storage.md, *Cost*).
  The upper figure, about 937 xBZZ per 14 days, is the one to budget from, as a lower bound.
  No full-state figure in this document is recomputed, *Owner decisions* included.
- **One batch for everything, 14 days** (the coordinator's model, with a new base every
  14 days): at 90 % fill accounts 173 xBZZ (depth 25), full state 692 (depth 27), as the
  coordinator estimated; at the half-full default 346 and 1,383. It keeps everything
  until the batch expires, and the next batch has to hold a fresh base.
- **Recommended:** accounts only, generation 2^18 blocks, batches by lifetime with one to
  three days of slack, the `ready` record for the head (not gating), and a decision on who
  buys the batches (*Owner decisions*).

## As built (2026-12-10)

The records of a version, their identifiers and the reader are in
`crates/format/src/state1/` (`versions.rs`, `slice.rs`) and `crates/verify/src/state1/vread.rs`; a slice is built by
`slice::build` from the two states it lies between. The owner's decisions behind this
(2026-12-10): versions keyed by state root, updates every block, accounts first and storage
slices later, the follower keeping its own storage tries. Where this differs from *Design*
below, this section holds:

- **Record kinds.** `VersionRecord` is kind 35 and `SliceRecord` kind 36: the 28 and 29 the
  design named were blocks1's already (`HeaderRecord` and `TipRecord` with codecs), 31 is
  lc1's postage record, 32 and 33 are logs1's, and 34 is reserved by lc1's fill record
  (PR 139, not merged yet: whichever of the two merges second checks the numbering again). The record
  below the cut of a slice is a kind of its own, 37. `ReadyRecord` keeps 30. Part 0 of a
  chunk in parts is `SliceMoreRecord`, kind 47 (*Chunk parts*; 38 to 45, 48 and 49 are storage's,
  46 lc1's batch list).
- **Slices are aligned to absolute block numbers** (as state-on-swarm.md has it), not to
  `S`: a level-`k` slice holds the `2^k` blocks that end at a multiple of `2^k`. The cover
  of `(S, N]` is any tiling of it by such slices, newest first, the oldest starting at
  `S + 1`. On a base on the grid this is the design's rule; a base off the grid (block
  26,573,507) gets a logarithmic cover too, and a later base on the grid is covered by the
  same slices as the base before it.
- **`VersionRecord`**: `generation_start` (u64), `generation_bits` (u8, at most 20), the
  cut's three depths, `count` (u8, at most 64), then per entry `level` (u8, at most 20),
  `last` (u64), `hash` (32 bytes) and `m` for sections 0, 3, 4, 5 and 6 (u32 each; between 1
  and the section's number of groups, zero for a section the cut does not have: the flat cut
  has section 0 only, in one chunk). 61 bytes an entry. A reader refuses a cover that does
  not tile `(S, M]`.
- **`SliceRecord` (kind 36)**: the 5-byte header, then the chunk's groups in ascending
  group key, nothing else. A reader computes the chunk from `m` and refuses a group outside
  it. Group keys are those of the design: the 23-bit bucket prefix in section 0 (0 in the
  flat cut), the parent's `4(t − 1)`-bit position in section `t`. Every chunk of `m` is
  written, empty ones too. `m` is found by a search, which is part of the format, since `m`
  places every group and names every record below the cut (`slice::choose_m`, pinned by
  tests). There are two, and a reader need not know which: it takes `m` from the version and
  never repeats the search. A publisher uses the older one (**first fit**, *The rules before
  it*) until it is started with `--cheapest-chunk-counts` (**cheapest**, issue 232; the owner's
  order, 2026-12-24: readers of both first, publishing later):
  - The counts tried go from `lo = ⌈(bytes of all groups) / 4,091⌉` in steps of
    `max(1, ⌊m / 64⌋)` up to `4·lo` (a step that would pass it lands on it), never past
    `2^bits`.
  - A count fits when every chunk fits in at most 1,023 parts (a chunk that does not fit a
    record continues in parts, below).
  - The cost of a count is the records the section is then written in (one a chunk, and one
    for every later part) plus 4 for every chunk in parts.
  - `m` is the count of the lowest cost among those that fit, the smallest on a tie. If none
    up to `4·lo` fits, the steps go on to the first that does; `2^bits` always fits.

  The 4 is a weight between postage and reading: a key past part 0 costs its reader one more
  round trip.
  - **Chunk parts.** A chunk whose groups do not fit one record is written in parts, each
    holding as many whole groups as fit, in order. Part 0, at the chunk's identifier, is a
    `SliceMoreRecord` (kind 47): the part count `P` (u16, 2 to 1,023), the first group key of
    each of parts 1 to `P − 1` (u32 each, ascending), then its own groups, none when the
    first does not fit beside the index. Every later part holds at least one group. Parts `p ≥ 1` are `SliceRecord`s at
    `keccak256("eth:<chain>:state1:slice:<k>:<h>:<t>:<i>:part:<p>")`. A reader of a key
    fetches part 0 and, when the key is at or past part 1's first key, the one part the
    index names; it checks that the index keys ascend and lie in the chunk's range, that
    part 0's groups end before part 1's first key, and that the part it reads starts at its
    index key and ends before the next one. A chunk that fits one record is that record, as
    before. The writer's split is greedy, part 0's room less its index
    (`versions::chunk_split`), and only it is canonical; the reader does not check that a
    split is the writer's, and another one reads the same groups.
  - **What a dense spot costs** by the cheapest count. Two adjacent groups that do not fit one record together
    need a chunk boundary exactly between them, and anyone can make such a spot with a few
    transfers to ground addresses. It costs its own parts: the rest of the section keeps the
    count it would have without it, but for the step of the search (1/64) and a lower bound
    that counts the spot's own bytes. One spot has a limit: a chunk holds at most 1,022
    groups that cannot share a part (at 1,023 parts, part 0 is all index). From 1,023 such
    groups on (about 2 KB each, some 512 records' worth) `m` grows to about `2^bits / 1,022`,
    about 8,200 chunks in section 0, however much more there is, unless `4·lo` is above that
    anyway. An attacker pays for some 45,000 account changes in adjacent buckets for it.
  - **The rules before it.** The first search took the first count at which every chunk fits
    one record, which a dense spot drove to `2^bits` (2^23 chunks in section 0; claude-review
    of PR 174). The second, first fit (signed off by the owner on 2026-12-16, PR 180), takes the
    first count tried at which every chunk fits one record, stops at `4·lo` if every chunk
    fits its parts there, and past it takes the first at which every chunk does. Ordinary blocks have dense spots too: the level-14 slice
    that ends at mainnet block 26,689,536 took `4·lo`, 79,956 chunks and 79,960 records in
    section 0. By the cost its groups take 27,248 chunks and 27,683 records, 1.6 % of the
    chunks in parts (*measured* 2026-12-24 from its records on Wasp):

    | Level | Groups | `lo` | Records, first fit | Records, cheapest | Chunks in parts, cheapest |
    |---|---|---|---|---|---|
    | 3 | 2,858 | 48 | 65 | 65 | 0 |
    | 6 | 15,352 | 255 | 405 | 354 | 7 |
    | 8 | 53,042 | 815 | 1,442 | 1,162 | 12 |
    | 10 | 114,021 | 1,777 | 3,079 | 2,481 | 34 |
    | 12 | 441,819 | 7,234 | 16,162 | 10,143 | 138 |
    | 13 | 641,448 | 9,996 | 20,685 | 13,696 | 285 |
    | 14 | 1,211,576 | 19,989 | 79,960 | 27,683 | 433 |
  - **Older work.** A reader built before kind 47 refuses a chunk in parts, so readers
    update before a writer that writes them. Every webapp release reads them.
  - **Changing the search.** A slice sent again after a restart must be the same bytes. So
    `--cheapest-chunk-counts` holds from the first block on that no earlier run can have sent
    a slice for, and every slice that ends before it keeps first fit. The block is kept
    (`cheapest_from` in the follower's `follow.json`, and in a backfill's `slices.json`), and
    later runs go by it with or without the flag. A follower that ran an older build runs
    once without the flag first, until the blocks it had published are final: that build did
    not record the last block it sent. Nothing published is written again:
    only slices that end at or after the block get cheaper.
    - A build from before the flag must not run in that directory afterwards. It drops the
      block and sends the head's slices again by first fit: other bytes under identifiers
      already stored. Builds since then refuse a state file with a field they do not know.
    - The block is known to its directory only. A second directory that writes slices of
      blocks already published under the same owner (a backfill started over, or later a
      follower over the next base) takes a block of its own, and so writes other bytes
      under the same identifiers. So go on in the old directory. For a follower's storage
      slices there is a way back when theirs is lost: `follow.json` keeps the rules they all
      went by, `state1-storage-backfill --switches-of` makes them again by these, and the
      follower refuses a directory made by others (state1-storage.md, *Lost slices*).
  - Storage slices (docs/state1-storage.md, section 7 and the contract sections) use section
    0's placement rule, both searches and kind 47 (state1-storage.md, *Chunk parts*).
  - A **hash group**: `parent` (u32), a u16 mask of the changed children, and their
    references in nibble order (zero for a child now empty).
  - A **bucket group**: `prefix` (u32) and a form:
    - **0, changes**: `count` (u16), then per changed account its key, a u8 length and the
      slim account, a length of 0 for a removed account. Written when the bucket's accounts
      fit one record before and after the slice and the changes fit a chunk alone.
    - **2, complete**: `count` and every account of the bucket at the slice's last block, as
      a base bucket's leaf form. Written when the accounts fit one record after the slice
      but form 0 is not (the bucket did not fit before, or its changes do not fit).
    - **1, below the cut**: per top node (two, the flat cut's root alone) the node's RLP as
      a u16-length byte string, empty for an empty slot, and a u16 mask of its children that
      this slice holds a record of (bit 0 for an extension's child). Written when the
      accounts do not fit one record after the slice.
  - A chunk holding nothing but a complete group is byte for byte as large as the base's
    leaf-form bucket record of the same accounts, so "fits one record" is one rule for the
    base and every slice, and whether a bucket is a list or below the cut at a block follows
    from its accounts at that block alone.
- **Below the cut** (this settles the design's open question on removals and new extension
  nodes): a slice does not write changed references below the cut but whole nodes, as the
  base's split buckets do. Kind 37, found at
  `keccak256("eth:<chain>:state1:slice:<k>:<h>:0:<i>:<P>")`, `i` the section-0 chunk
  naming the bucket: the nibble path `P` (u16 length, one nibble a byte), then form 0 (the
  accounts below `P` at the slice's last block, as the base's leaf-form `NodeRecord`, so the
  same accounts fit both or neither) or form 1 (the node's RLP and the mask of its children
  this slice holds). A slice writes the records below a top that the bucket's
  representation before it does not already hold: all of them when the bucket was a list
  before. Otherwise, going down from the tops, a child of a written node is skipped when
  that representation holds a record of the same node (the same reference) at the same
  path, whatever the nodes above it were. Whether it does is found by following the nodes
  before the slice from their top down to that path, as a reader follows an older source.
  So one account that splits or joins an extension above a split subtree costs the nodes on
  its own path, not the subtree. An unchanged node is still written where the representation
  before held it only inside a leaf-form record further up.
  - **The rule before** (issue 228) skipped a child only when the node at its parent's own
    path before the slice named it by the same step, so such an account had the whole
    subtree written again, at every block if it came and went. Slices written by that rule
    hold more records than needed and read the same: one cover may name slices of both, and
    the reader did not change. The reader of webapp 0.4.0, built from its tag, read slices of
    the new rule and of both mixed (2026-12-25: 72 versions of the test histories, 1,980
    reads, all right); 0.1.0 to 0.3.0 walk an account by the same code.
  - **Changing the rule.** A publisher keeps the rule before until it is started with
    `--reuse-held-nodes` (`state1-follow`, `state1-storage-backfill`; the owner's order,
    2026-12-24: readers of both first, publishing later). The block it holds from is found,
    kept (`reuse_from`) and limited as `cheapest_from` is (*Changing the search*, above).
    Nothing published is written again. A follower that takes over from a backfill needs the
    flag itself; only the block the backfill may have begun still goes by the backfill's.
- **Reading an account at a version** (`vread::OpenVersion`): fetch the version record of the
  root, then the base's path and bucket records of the key, the version's three crown
  records, and from each slice of the cover the one chunk of each section that holds the
  bucket or the group on the key's path: in the mainnet cut `5 + 5 × (cover length)` records
  in one wave after the version record, in the flat cut `1 + (cover length)`.
  Merge oldest first: a bucket's changes apply to its list, a complete form replaces it, a
  form 1 makes the bucket a node tree whose newest top nodes count; each group takes the
  newest reference of each child. Rebuild the root with the version's crown and compare it
  with the state root. Below the cut, walk the key's path: for each child, the sources of the
  bucket's top nodes (the base's split records and form-1 slices) are asked, newest first,
  whether they hold a record at the child's path. Each is followed from its own top node
  down its own nodes and masks to that path, whether or not it holds the node the walk is
  at: a slice may write an extension or a branch above a subtree that an older source holds
  below nodes of other shapes (*Below the cut*). The newest that holds the child must
  hold the node its parent names (its hash, or its accounts rebuilt), and an older one is
  asked only when the newer ones do not hold it. So a walk usually takes one record a level,
  and at a subtree that a slice left out also those that the older sources hold on their own
  way to it.
- **Tested** (`state1::vtests`): synthetic histories of 6 to 8 blocks after a base, slices
  built from every aligned pair of states, and versions of every block read under three
  tilings each (every merge stored, every merge pending, one merge pending): buckets that
  grow over the cut and shrink back, a split base bucket, a ground prefix whose extension
  breaks and returns, branches collapsing, a bucket emptied, the flat cut through split,
  list and the empty trie; slices of one range built twice are the same bytes; a changed
  byte in any record a read takes fails the read or leaves its answer right.

## The follower, as built (2026-12-10)

`ethswarm state1-follow` publishes a version for every block (`src/state1/follow.rs`, with
`work.rs`, `disk.rs`, `sidecar.rs`, `rpc_source.rs`, `storage.rs`). It runs until stopped and
resumes from its work directory.

- **The working copy** (`--work`) is the account trie at the finalized block: every bucket's
  accounts (`buckets.dat`, 4,096-byte slots, a bucket too large for one in `big/`) and every
  reference from depth 1 to 6 (`refs.dat`). A block is written into it through a journal
  (`journal.bin`, with a checksum), so a stop anywhere leaves it at one block. A new copy is
  filled from a done `state1-build` directory and the dump it was built from (`--base`,
  `--dump`): every bucket's accounts must rebuild the base's depth-6 references
  (`tops.bin`), and the root the base's state root. A stopped fill starts over (issue 142).
- **The head**: each block above the copy is applied as a `BlockDiff` (the buckets and
  references it changed, before and after), and its state root rebuilt and compared with
  the header's before anything of it is published. A reorganization drops diffs from the
  tip; a node that is behind is waited for. The highest slice of levels 0 to 6 that ends at
  a head block is built from the diffs (a lower one lies inside it, and no cover reaches
  it); then the crown, the version record and, at a new beacon slot, the ready record. A
  block whose cover is longer than a version holds (64 slices, 62 with storage; not reached while merges
  keep up) gets no version and no ready record, with a warning.
- **Finality**: the oldest head block is written into the copy, its diff kept in a window
  of the last 64; the highest slice of level 7 and up that ends at the copy's block is
  merged when the copy reaches it, from the sidecars of its two halves (the buckets and
  references the half changed, at its start) and the copy, never from the blocks again.
  A level's sidecar is written where a merge above reads it (not as the newer half of a
  merge that never fits, issue 177), and a start removes those no merge will read;
  sidecars are read and written as streams, one bucket at a time. A merge built this way is byte for byte the slice built
  from the states (tested).
- **A merge runs beside the head** (issue 144, `merging.rs`), on a thread of its own, since a
  large one takes an hour or more. The state at its last block is what the working copy and
  the storage database hold, so no block is finalized until it is done: the finalized block
  stands still while the head goes on, one more level-6 slice in the cover for every 64
  blocks. The head waits for the merge while the chain's is more than 2,048 blocks
  above the copy (about 7 hours; a longer catch-up so holds no more blocks than before),
  while its cover is full, and after a start that takes storage over in the middle of a
  merge. The records go out through the follower's one writer, `--merge-rate` a second (100 by default;
  0: as fast as they are made), so that a block's own records do not wait behind them on
  their way to the node: with an export, below what its uploader sends (on devcon1 about
  330 a second: 9,268 records in some 28 s over four short rounds on 2026-12-25, timed to
  the second, and not yet timed under a merge; the nuc's node took 108, beside full state too
  little for the default, so there it must be lower). The version that
  names the merged slice comes after all its records. While the head waits, they go out as
  fast as they are made. The blocks that became final meanwhile
  are then finalized in turn with new head blocks. A stop loses the merge under way, which
  the next start makes again with the same bytes, beside the head too.
- **One version per state root**: a block whose state root an earlier head block has (a
  block that changed nothing) gets that block's version bytes, not a second version under
  the same identifier (found by the explorer's fixture, 2026-12-10); the newest finalized
  block's version is kept for that too. The follower publishes no version of the base
  block itself (a reader reads `S` from the base), unless the block after it changed
  nothing: that block's version then stands for `S`'s root as well.
- **Reading in the explorer** (`State1.ready` and `State1.accountAt` in
  `crates/wasm/js/state1.mjs`, the `s1v_*` exports): the address page reads the ready
  record from the head's slot, stepping back at most 8 slots, takes the newest block at or
  below both it and the head, and reads the account at that block's version, proved against
  its header (from blocks1 at or below the finalized block, else walked down from the head
  by parent hash). Without a ready record or a version it reads the base, as before.
- **No handover yet**: covers go on past `S + 2^18`; a next base, and the move to it, are
  not built.
- **What a block changed** comes from our own nodes only: Erigon's prestate trace in diff
  mode (each transaction's nonce, balance, code hash and slots; an account in `pre` and
  not in `post` deleted), the block's withdrawals, and the slots the system calls write
  (EIP-4788 and EIP-2935 at its start, EIP-7002 and EIP-7251 at its end), read at the
  block's end with `eth_getStorageAt`. Erigon keeps a contract created and self-destructed
  in one transaction in `post` (found 2026-12-14, PR 162), so every account a block gives
  its first nonce (about 25 a block) is asked for its nonce at the block's end
  (`eth_getTransactionCount`): at 0 it is gone, its storage changes are dropped, and its
  fields are what its balance there (`eth_getBalance`) leaves. Headers and finality from
  geth.
- **Storage roots** come from the follower's own storage tries (owner's decision,
  2026-12-10, in redb): every contract's slots, and for a contract of more than 4,096 slots
  its trie's subtrees cached at every depth down to one where a subtree holds about 1,024
  slots, so a block that changes a few of XEN's slots reads a few small ranges. The
  database is at the finalized block, each head block a layer over it, written when the
  block is final. No proof from a node is needed, so the follower catches up from any block
  Erigon holds.
- **The storage at the base** (`ethswarm state1-storage`): Erigon's storage dump of block
  26,476,544 loaded, every block after it replayed to the base block 26,573,507 from the
  traces as above, then every storage root compared with the base's own account dump
  (geth's); a dump of another block is refused. Each step resumes from what the database
  records, a run stops after at most 8 hours. `--wipe-absent` repairs a database
  the replay before PR 162 built: in the check it wipes the storage of at most 16 accounts
  the dump does not have, or has bare (no nonce, no code, no storage), when they are the
  only difference (the base's database, 2026-12-14: the four contracts of blocks
  26,524,765, 26,526,831, 26,526,836 and 26,526,840).
- **Output**: records go to a Bee node, every one stamped with the batch `--batch` names
  (never a node's default; no lower batch: all its records are permanent, and a full
  batch stops the follower), or to an export directory (`--out`). The version and the
  ready record are records (`Sink::put_record`): each is sent after everything before it
  is stored, and in an export is a barrier for `addr-upload`. Versions, by block and state
  root, and the ready record are kept in `follow.json`, through a reorganization too, so a
  resumed run or a block that comes back sends the same bytes again, never different
  ones.

## Design

### What a version is

A version is the state at one block `N` with state root `R`: the base of `N`'s generation
(`S`, with state1.md's base records) plus the **cover** of `(S, N]`, the slices that hold
what changed since `S` (state-on-swarm.md, *The mountain range*). A reader holding `R`
from a verified header reads the **version record** for `R`, which names the cover, and
then fetches the rest in one wave.

### Identifiers

*As built* above replaces the kinds in this section's tables: `VersionRecord` is 35, a
slice section chunk 36 and a record below the cut 37.

New, beside state1.md's (`<R>` and `<h>` as `0x` and 64 lower-case hex digits; every number
in decimal):

| Object | Identifier | Payload |
|---|---|---|
| Version of state root `R` | `keccak256("eth:<chain>:state1:version:<R>")` | `VersionRecord` (kind 28) |
| Crown part `j` of version `R` | `keccak256("eth:<chain>:state1:crown:<R>:<j>")` | `CrownRecord` (kind 23, unchanged) |
| Slice section chunk | `keccak256("eth:<chain>:state1:slice:<k>:<h>:<t>:<i>")` | `SliceRecord` (kind 29; as built 36, or 47 for part 0 of a chunk in parts) |
| Part `p ≥ 1` of a chunk in parts (as built) | `keccak256("eth:<chain>:state1:slice:<k>:<h>:<t>:<i>:part:<p>")` | `SliceRecord` (kind 36) |
| Below-the-cut record of a slice | `keccak256("eth:<chain>:state1:slice:<k>:<h>:0:<i>:<P>")`, `<P>` a nibble path of 7 to 64 lower-case hex digits | `SliceRecord` (kind 29) |
| Ready, slot `s` | `keccak256("eth:<chain>:state1:ready:<s>")` | `ReadyRecord` (kind 30) |

- `k` is the slice's level (it covers `2^k` blocks), `h` the hash of its **last block**,
  `t` the section (*Slices*), `i` the chunk within it.
- The base keeps state1.md's identifiers under `<S>`. The base-only `HeadRecord` (kind
  22, found by block hash) stays for the datasets that use it (the week's and the nibble-0
  mainnet run). A dataset that follows the chain is a new dataset under a new key, as
  state1.md requires, and writes no kind-22 record. It writes an `OriginRecord` (kind 21)
  once, naming its first base, last of its start (*Reading, and never probing*).
- The `slice:` prefix state1.md reserves is used here. The kinds in this section are the
  design's; *As built* gives the ones written (30, 35 to 37 and 47).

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
| `count` | u8 | the cover's entries, at most 64 (62 with storage) |
| `cover` | `count` entries | newest first |

A cover entry is `level` (u8), the last block's number (u64) and hash `h` (32 bytes), and
per section the number of ranges `m` it is cut into (u32 each, five sections for the
account trie, one more in kind 43): 61 or 65 bytes, so 64 entries fit one chunk, or 62 with
storage.

The record names no block: it describes the state `R`, and the reader takes `N` from the
header it holds. The reader checks that the entries tile `(S, M]` exactly for some `M` at
or below `N`, newest first: each starts where the one after it ends, the last starts at
`S`, and a level-`k` entry ends at `S` plus a multiple of `2^k`. `M` is `N` except where
two blocks share a state root (*Reorgs*). Any such tiling is accepted, not only the set
bits of `N − S`:

- **A pending merge.** As in the address index, a block's own level-0 slice is uploaded
  at once, and at a boundary only the one merged slice the cover gains (state-on-swarm.md,
  *Upload*). Until that merge is stored, the cover names the slices it replaces and the
  level-0 slices of the blocks since.
- **The handover:** after `S + 2^generation_bits`, until the next base is stored, the
  cover keeps the old base and its last entry is the top slice of level `generation_bits`.

The publisher uploads merges lowest level first, so at most one merge is pending at each
level and a cover has at most `2 × (generation_bits + 1)` entries. If a cover would pass
64 (a catch-up after a long stop), the publisher holds that version until a merge is
stored. The record is a hint like every other: a wrong cover only makes the rebuilt root
differ from `R`.

The crown of `N` is written once per version, under `R`, instead of once per slice: a
merged slice's crown would repeat the crown of its last block's version.

### Slices

A slice of level `k` holds, as of its last block, everything that changed in its `2^k`
blocks (state-on-swarm.md, *Slices*), in sections the reader fetches one chunk of each:

| Section `t` | Holds, sorted by key |
|---|---|
| 0 | account leaf entries: key and slim account, or an empty value for a removed account |
| 3, 4, 5, 6 | hash entries of the account trie: the changed children at depth `t`, by node position and reference |
| 7, 8 | storage: slot leaf entries and storage-trie hash entries, once storage is specified |

**Cut into `m` ranges on group boundaries.** A reader needs, from each section, every
entry it rebuilds with: in section 0 every changed account of its bucket, in section `t`
every changed child of its path's node at depth `t − 1`. So a section is cut on those
groups: an entry belongs to its **group key** `g`, the bucket's 23-bit prefix in section
0 and the parent's `4(t − 1)`-bit position in section `t`, and chunk `i` holds the groups
with `⌊g · m / 2^bits⌋ = i`. A reader computes its one chunk from the cover entry's `m`.
The publisher picks the smallest `m` at which every chunk fits in 4,096 bytes (as built,
by a search with a bound, *As built*); an empty
chunk is still written, so no reader asks for one that does not exist. A `SliceRecord`
starts with a `form` byte: 0 for entries.

**Below the cut.** In the account trie a hash group has at most 16 entries (560 bytes), so
only section 0 can overflow. A bucket is taken below the cut, in the slice as in the base
(state1.md, *Split buckets*), when its changed accounts do not fit the chunk (keys ground
into one prefix) or its base bucket is split:

- its section-0 chunk lists, for that bucket (form 1), the changed nodes at depth 7 that
  are branch children of its two depth-6 nodes, with their new references, instead of its
  accounts;
- each such node has a below-the-cut record at its path `P`: the changed accounts under
  `P` if they fit, otherwise the changed nodes one level down, and so on.

A reader of that bucket follows its own key's path: one more fetch per level, as in a
split base bucket, and each level costs an attacker 16 times the one above (paging would
let one transfer per ground account weigh on every reader of the bucket until the
handover; state-on-swarm.md, *Cutting the trie*). A split base bucket's reader takes the
base's node records on its own path and replaces every reference the cover changed. A
removal that collapses a branch, or a new extension node below the cut, changes a node's
shape and not only a reference: *As built* settles it by writing whole nodes (kind 37).

Storage's sections 7 and 8 need their own group key and overflow rule, written with the
storage tries: one contract can change more slots in a block than a chunk holds.

### Reorgs

- The publisher builds a level-0 slice per block, and keeps its own working copy of the
  buckets and hash groups with an undo for every block above the finalized one (64 to 96
  blocks). On a reorg it rolls back to the fork point and publishes the new branch's
  slices, merges and version records under the new block hashes.
- Slices that contain an orphaned block are named by an orphaned hash and are not named
  again. They expire with their batch (*Purging*).
- Two blocks with one state root share one version record, which proves the same state
  for both: its cover tiles up to the first block it was written for. Since Dencun every
  mainnet block writes its parent beacon root into state (EIP-4788), so that is two forks
  that reached the same state, or a chain without that contract (bee-factory's Anvil, where
  an empty block keeps the root; to check before an end-to-end test).

### Reading, and never probing

The reader gets every state root from what the app already verifies:

| Version | State root from |
|---|---|
| Head `H` | the optimistic record's execution header (explorer-live.md, *Head blocks*) |
| `H − 1` to `H − 3` | the tip records the app walks down by `parent_hash` |
| Finalized `F` | `lc1`'s finality update and `hdr:<F>` in blocks1 |

Then two round trips: the version record, then one wave with the base's path record and
bucket, the version's three crown records, and one chunk of each section of each cover
slice. A chunk in parts (*As built*, *Chunk parts*) adds one more record and round trip for
a key past its part 0, never more. Base records and slices never change, so a reader caches
them; the next block's read fetches the version record, its crown and the newest slice's
sections.

**Cold read:** about 6 + 5 × (cover length) chunks, so about 55 for an average cover of 10
and up to about 105 (or 210 with pending merges), at most 4 KB each: 220 to 430 KB, 860 KB
with pending merges. About ten times the seven chunks of state1's base-only read. Freedom
allows a connected site 600 reads and 5 MiB a minute, an unconnected one 120 reads and
512 KiB (explorer-app.md), which a cold read nearly uses up: the app should read state
only on a connected site, or one account at a time.

**Which versions exist.** The publisher writes, each slot `s`, a `ReadyRecord` (kind 30):
the number, hash and state root of the newest block whose version, crown and slices are
stored, every version from `S + 1` up to it included. A reader reads `ready:<s>` for the
current slot, stepping back at most 8 slots as it does for optimistic records, and asks
only for versions at or below the block it names:

- a head above it is shown without state, and the page says so;
- `F` above it (state1 stopped for 13 minutes or more while `lc1` went on) is shown
  without state too;
- no ready record within 8 slots: no state read at all.

The head view itself never waits for state1, and a reader never asks for a version that
may not exist. The alternative is **gating**: the head publisher puts the optimistic
record for a block only after its version is stored. That saves the ready record (7,200
chunks a day) but stops the whole head view, blocks included, whenever state1 stops (its
changed-keys source behind, a batch full, a queue behind a merge), and its delay of about
a second a block stands on an upload rate measured once.

**Start of a dataset.** The publisher uploads the first base, then the versions from
`S + 1` to the head, then starts the ready records, and writes the origin last
(state1.md, *Who learns that the base is out*). The app names state1's owner in a release
only once the origin exists.

**Upload order.** One queue per node: a block's own chunks (its level-0 slice, crown,
version and ready record) first, then merges, lowest level first, then the top slice and
the next base. At the measured 108 chunks a second, accounts leave about 97 a second for
the top slice and the base: 0.2 days, then 1.1 days. Full state leaves about 82: 1.1 days,
then 6.7 to 7.6. At the explorer plan's assumed 45, full state's base would take 28 to 32 days
(`--upload-rate 45`).

## Purging

Swarm has no delete. A chunk is kept while a batch that stamped it is valid, and a node
may drop it once the batch has expired. So stale state is purged by putting every chunk on
an immutable batch that expires when the chunk is no longer needed, and by never extending
that batch.

| What | Needed for | Batches |
|---|---|---|
| Base of generation `S` | from its upload, after the top slice's, until the next base is stored a generation later, plus the slack | its own, sized from its staged chunks, bought before its upload |
| Version, crown and ready records, slices of levels 0 to 13 (up to 8,192 blocks) | `2^k` blocks in the cover, until the merge that replaces it is stored (any level above it, the top slice included), the finalized lag, plus the slack: at most 2.4 days for accounts at one day of slack | a stream: each batch takes writes until the sink's `--max-fill 0.9` stops it (which keeps at least 16 chunks free in a bucket, so a depth-22 batch stops at 48 of 64), then the next; each lives its fill time plus that need |
| Each slice of level 14 and up | its own upload, `2^k` blocks in the cover, until its replacing merge is stored, the finalized lag, plus the slack: 3.5 to 74 days for accounts | its own, sized from its staged chunks so that the sink's free floor still leaves room (today's `stamps plan --max-fill 0.9` ignores that floor and proposes one depth too small below depth 24) |
| The top slice | from its upload until the next base is stored, plus the slack | its own; uploaded before the next base |

- **The slack** (`--grace-days`) is the only margin in the design. A version stays
  readable for the slack after it was last the head, so one day covers head−3 and the
  finalized version with a wide margin. The same days absorb a stopped publisher (zbox's
  outage of 2026-12-07 lasted about four hours), a purchase that comes late, and a price
  rise, which shortens a lifetime bought at today's price. The address index uses 7.
- **When a batch runs out while a cover still names its slices,** the versions that name
  them stop resolving until the publisher stores the merge that replaces them; nothing
  wrong is ever read. The owner can prevent it by topping the batch up (anyone holding the
  ID can, so every ID is recorded, `.claude/agent/postage.md`); the publisher can only
  report it, as `upload-loop.sh` does with its `WARN` lines.
- **Purchases gate merges.** A slice of level 14 and up goes on a batch bought before its
  upload, so its merge waits for the owner's purchase while the slices below keep being
  named. Buying each such batch one boundary ahead keeps the wait out of the slack.
- **Purged base:** the old base's batch expires once the new base is stored and every
  version record names it.
- **Purged forks:** orphaned slices sit mostly on the small slices' stream and expire
  with it.
- **Keeping more:** keeping a day's versions for a month means topping up that day's
  stream batch; keeping a version every 2^13 blocks, the large slices' batches.

| Slack (days) | 0 | 1 | 3 | 7 |
|---|---|---|---|---|
| Accounts, 2^18, xBZZ / 14 days | 151 | 169 | 206 | 269 |
| Accounts, 2^20 | 172 | 189 | 222 | 279 |
| Full, base 47 M, 2^20 | 539 | 567 | 623 | 736 |

This takes about 14 batch purchases per 14 days. Under `.claude/agent/postage.md` the owner
buys every batch. With **three streams** instead (levels 0 to 13, 14 to 16, 17 and up with
the top slice, each batch living its fill time plus the longest need of its stream) and a
new batch at most weekly, it is 3 to 4 purchases per 14 days at about 90 xBZZ more for
accounts, about 205 for full state (*Cost*). Whether a publisher may buy within a budget
the owner sets is a rule change, the owner's call.

## Cost

`scripts/state1-cost.py`, price of 2026-12-07, one day of slack, 108 chunks a second,
steady state.

| Scenario | Base | Written a day | xBZZ / 14 days | xBZZ / month | Purchases / 14 days |
|---|---|---|---|---|---|
| Accounts, generation 2^18 (36 d), batches by lifetime | depth 24 | 1.2 M | **169** (base 92) | 362 | 14 |
| Accounts, generation 2^20 (146 d), batches by lifetime | depth 24 | 1.0 M | 189 (base 88) | 405 | 14 |
| Accounts, 2^18, stream batch at most weekly | depth 24 | 1.2 M | 223 | 477 | 8 |
| Accounts, 2^20, three streams, at most weekly | depth 24 | 1.0 M | 277 | 594 | 3.5 |
| Accounts, 2^16 (9 d), batches by lifetime | depth 24 | 2.0 M | 167 (base 107) | 358 | 15 |
| Full, base 47 M, 2^20, batches by lifetime | depth 26 | 2.6 M | **567** (base 364) | 1,216 | 12 |
| Full, base 54 M, 2^20, batches by lifetime | depth 27 | 2.6 M | 937 (base 733) | 2,007 | 12 |
| Full, base 54 M, `--two-batches` (26 + 22) | | 2.6 M | 587 | 1,258 | 13 |
| Full, 2^20, three streams, at most weekly | | 2.6 M | 772 to 1,140 | 1,650 to 2,440 | 3 |
| Accounts 2^18 / full 47 M at the plan's 45 chunks a second | | | 177 / 724 | | |
| One batch for 14 days, accounts (90 % / half full) | depth 25 / 26 | | 173 / 346 | | 1 |
| One batch for 14 days, full (90 % / half full) | depth 27 / 28 | | 692 / 1,383 | | 1 |

### Writes

A slice of level `k` holds the distinct changes of `2^k` blocks. Fitted to the week's
measured written accounts (0.18 M in 1,008 blocks, 0.75 M a day, 4.32 M a week), the
distinct accounts grow as about `494 · n^0.84`:

| Level | Blocks | Chunks, accounts | Chunks, full | Uploaded a day | Needed for (accounts, 2^20) |
|---|---|---|---|---|---|
| 0 | 1 | 29 | 60 | 7,200 | 1.2 days |
| 5 | 32 | 515 | 1,179 | 112 | 1.2 days |
| 13 | 8,192 | 44,104 | 130,005 | 0.44 | 2.4 days |
| 16 | 65,536 | 218,929 | 750,341 | 0.055 | 10.4 days |
| 19 | 524,288 | 1,081,023 | 4,334,622 | once a generation | 74 days |

As in the address index, every block's level-0 slice is uploaded, and at a boundary only
the one merged slice the cover gains, so a level `k ≥ 1` is uploaded once in `2^(k + 1)`
blocks and a block's changes are written in about half of the levels. The merges then add
about 3.4 times the level-0 slices for accounts (4.0 for full state), as state-on-swarm.md
estimated (3.3): 0.92 M chunks a
day for the account slices, plus 36,000 for version, crown and ready records and the
base's share (65,000 a day at 2^20, 260,000 at 2^18). An account entry is taken at 60
bytes, since changed accounts are more often contracts with a storage root and a code
hash; hash entries are about two thirds of an account slice, a changed account changing one node
at each of depths 3 to 6, 35 bytes each.

### Where the cost sits

- **The base is about half of it or more**: 47 to 54 % for accounts, 65 to 80 % for full state.
  Accounts: depth 24 (16.8 M slots for 9.4 M chunks, sized from the staged base at 90 %
  fill), about 90 xBZZ per 14 days. Full state: storage is 65 to 70 % of the base, storage
  and code together four fifths.
- **The small slices** (levels 0 to 13, 0.88 M chunks a day) are most of the writes but
  are needed at most about 2.4 days: about 50 xBZZ per 14 days on a stream of depth-22
  batches.
- **The large slices** are few but each takes a whole-depth batch 4 to 14 times its size,
  sized so that the sink, which keeps at least 16 chunks free in a bucket, takes it all
  (level 19: 1.08 M chunks on depth 22, 4.2 M slots, for 74 days): about 50 xBZZ per 14
  days for under a tenth of the writes. That is the case for `--two-batches`, or for one
  shared long-lived stream.
- **The generation length matters little** from 2^18 up; at 2^16 the base is rewritten
  every 9 days, which costs more than the large slices it saves.

## Reductions that keep every read verified

Already in the figures above:

1. **Batches by lifetime** instead of one batch held for 14 days: the slices expire within
   days, and for accounts the cost is about that of one 14-day batch at 90 % fill (169 to
   189 against 173), with a base that lasts a generation instead of being rebuilt every
   14 days.
2. **The base sized from its staged chunks** at 90 % fill (`ethswarm stamps plan
   --max-fill 0.9`) instead of the half-full default: depth 24 instead of 25 for accounts,
   half the base's cost. Its chunks are known before the batch is bought, so the margin is
   not needed.
3. **One crown per version**, not per slice.
4. **Sections cut into `m` ranges**, not `2^b`, so a section is not rounded up to a power
   of two.
5. **Only the slices a cover gains** are uploaded, as in the address index: half of the
   merged slices.

Further, each with its trade:

6. **A base or large slice on two batches** (`--two-batches`): the sink would stamp each
   chunk on the first batch with room in its bucket, which it cannot today (lower batches
   are chosen by lifetime, and a full batch stops the upload). A 54 M full base then takes
   depths 26 and 22 instead of 27, about 350 xBZZ per 14 days less; for accounts about 8
   less, on the large slices.
7. **Accounts first.** Storage and code are about four fifths of a full base and more than
   half of the writes. The explorer needs balances, nonces and code hashes only
   (explorer-state-options.md, *Storage*).
8. **No code**, or code on its own long batch: found by its hash, written once, never
   stale. 7 M chunks, a depth-24 batch at 90 % fill, about 87 xBZZ per 14 days; in the
   full-state figures it is part of the base.
9. **Merge fanout 4** instead of 2: the slices write 0.70 M chunks a day instead of 0.92 M,
   and a cover has up to 30 slices instead of 20 (about 15 on average): a cold read of
   about 80 chunks. Not worth it at these figures.
10. **Less slack:** each day is about 17 xBZZ per 14 days for accounts, about 28 for full
    state, against the risk in *Purging*.

Small, and against the ask: a version per epoch instead of per block drops the level-0 to
level-4 uploads, about half of the slice chunks, but those live a day or two on the cheap
stream, so it saves roughly 20 xBZZ per 14 days, and loses the head versions.

## Open questions

- **The upload rate** is one run on the nuc's mainnet Bee (108 chunks a second, beside the
  explorer's other uploads). A second measurement, and the rate while blocks1, tx1, addr1
  and the head all upload at once, should come before a plan. At 45 chunks a second full
  state still fits one node, but its base takes 28 to 32 days.
- **Long jobs:** the base's upload each generation (about a day for accounts, 6.7 to 7.6 for
  full state), the top slice's, and a catch-up after a stop are jobs under
  `.claude/agent/long-jobs.md`; their resume is designed with the publisher, and a stop
  that redoes up to 8 hours comes out of the slack.
- **Below the cut:** settled by *As built* (whole nodes, kind 37; a reader takes about
  one record a level of the key's path below the cut, beyond `5 + 5 × (cover length)`),
  for the owner to sign off with the PR that brings it (PR 140).
- **Storage tries** are not specified (state-on-swarm.md, *Open questions*), so the full
  state figures stand on its rough storage numbers: 1.6 hash entries per changed slot and
  31 to 38 M base chunks.
- **The slice writer** needs the changed keys of every block: Erigon's change sets or a
  prestate tracer until Amsterdam's access lists (state-on-swarm.md, *Publishing*), and
  an undo per unfinalized block.
- **The union fit** (`494 · n^0.84`) is measured up to a week (level 15); levels 16 to 20
  are extrapolated. The measured union grows faster at the long end (0.75 M a day to 4.32 M
  a week is an exponent of 0.89), so the large slices and the top slice are more likely
  under- than over-estimated.
- **Read cost in the browser:** about 55 chunks for a cold account read, unmeasured
  against Freedom's budget.

## Owner decisions

1. **Scope:** accounts only (recommended: about 169 to 277 xBZZ per 14 days, by how often
   batches are bought) or full state (567 to 1,140).
2. **Generation length:** 2^18 blocks, about 36 days (recommended, the cheapest), or 2^20.
3. **Slack:** one day (recommended for the head versions: 169 for accounts at 2^18), three
   (206) or seven, as the address index (269).
4. **Batches:** by lifetime (about 14 purchases per 14 days), a weekly stream (8), or
   three streams at most weekly (3 to 4, about 90 xBZZ per 14 days more for accounts);
   and whether a publisher may buy within a budget the owner sets (a rule change to
   `.claude/agent/postage.md`).
5. **Head:** the `ready` record per slot (recommended: the head view never waits for
   state1), or gating the optimistic record.
6. **Merge fanout:** 2 (recommended) or 4.
