# Log index `logs1` (design)

Status: **design, decided by the owner on 2026-12-09; nothing built.** Figures marked *measured*
come from the nuc's Erigon v3.8.1 archive node on 2026-12-09 (*Measurements*); the others
are estimates and say what they rest on. The owner's answers to its decisions are under
*Decisions*: coverage on 2026-12-09 (index only what blocks1 holds), all others the same day
as recommended. The rolling-batch settings and the spill threshold and fingerprint are
fixed later, as decisions 7 and 8 say.

`logs1` answers what `eth_getLogs` answers: **the logs of a block range, filtered by the
emitting contract's address and by topics**, for Ethereum mainnet, from genesis and then
following the chain. A client reads it from Swarm without an RPC node, and checks every log
it returns against the `receiptsRoot` of a header it verified through blocks1 and `lc1`.

It is built like the [address index](address-index.md) `addr1` and the
[transaction-hash index](tx-index.md) `tx1`: slices merged like a binary counter, hash
buckets of about 2.8 KB, a head per update, lower levels stamped by lifetime. This document
says what differs and points to `address-index.md` for the rest, which applies with `addr1`
read as `logs1`.

The design in one paragraph: every log yields **keys**, the 32-byte values a filter can
name: its emitter (an address, left-padded to 32 bytes) and each of its topics. For every
key, a slice lists **the blocks** in which some log carries that key, each with a role byte
(emitter, topic 0 to 3). The index does not hold the logs: a client takes the blocks it
names, reads their receipts from blocks1, checks them against the header and filters the
logs itself. So a log can never be forged, and within a block the client sees every log, so
nothing in that block can be withheld. What the index alone vouches for is the blocks it
does *not* name; *Completeness and absence* says how far a client can check that. Slices
have a unit of **one block** and merge up to a top level of 2^22 blocks, the same top slice
as addr1's. The index is published **each time finality advances** (an epoch, about 32
blocks), up to the newest finalized block. At today's activity that is about **16 chunks
written per block**, most of them short-lived, and about **11 M chunks for one permanent
copy of the whole history** (*Sizes*).

## What the owner asked for

From the project's standing rules and this item's brief (2026-12-09):

| Requirement | Where |
|---|---|
| Find logs by emitter address and by topics (topic 0, the event signature, and indexed topics such as `from` and `to`), over block ranges | *Keys and entries*, *Reading* |
| Ethereum mainnet, full history, then following the chain | *Writing*, *Building the history*; the range blocks1 holds, following blocks1 back (decision 3, *Extending the start back*) |
| Verifiable by a light client (Myotis): every hit proven to a header's `receiptsRoot` | *Verifying a hit* |
| A story for completeness or absence | *Completeness and absence* |
| As few chunks as possible: postage is the cost | *Sizes*, *Options* |
| Updated per block, with rolling batches for recent data | *Parameters* (what "per block" can mean for finalized data), *Postage* |
| No RPC for clients | *Reading*: Swarm and the light client only |
| Sizing for full history and per day, measured on the nuc's Erigon | *Measurements*, *Sizes* |
| Paged, bounded reads with a memory limit; no node stopped or overloaded | *Reading: bounds*, *Building the history* |
| Query latency in round trips | *Latency* |
| Options with trade-offs | *Options* |

## Keys and entries

### Keys

A log `(address, topics, data)` with up to four topics yields up to five **key
occurrences**:

| Role bit | Name | Key |
|---|---|---|
| `0x01` | `EMITTER` | the log's `address`: 12 zero bytes ‖ the 20 address bytes |
| `0x02` | `T0` | `topics[0]`: the event signature, unless the event is anonymous |
| `0x04` | `T1` | `topics[1]` |
| `0x08` | `T2` | `topics[2]` |
| `0x10` | `T3` | `topics[3]` |

A key is a 32-byte value, whatever its position. An address that emits logs and an address
that appears as an indexed `from` or `to` are the same key, since an indexed address topic
is the address left-padded to 32 bytes. One record then lists both, and the role byte keeps
them apart: a filter on the emitter ignores entries without `EMITTER`, one on `topics[1]`
ignores entries without `T1`. A key that occurs twice in one block is one entry with the OR
of its bits.

Log data is not indexed: `eth_getLogs` does not filter on it. Neither are senders,
recipients or internal calls: those are addr1's.

### Entries

For each key, a slice holds one **entry per block** in which some log carries the key:

```text
entry = varint(block_delta) ‖ roles (u8)
```

- `block_delta`: for the first entry relative to the slice's `first_block`, then to the
  block of the entry before; entries ascend by block, so after the first it is never 0;
- `roles`: the OR of the role bits the key has in that block's logs.

**Why per block, not per log.** A client reads a block's receipts anyway: the index does not
hold log data, and the receipts are the proof. An index that named the log within the block
would save the client no read. Per block, a hot key costs one entry per block, where per log
it costs one per log: the `Transfer` signature occurs in hundreds of logs of a current
block. *Measured* over the 16,384 tip blocks, a block has 820 logs, 3,078 key occurrences in
them and 936 distinct keys, so per log takes about 2.8 times the chunks of per block in a
16,384-block slice (*Measurements*, E3 against E2).

**No log count.** A count of the block's logs per entry (E1) costs 27 % more chunks in a
16,384-block slice and would serve no check: a page is bounded by blocks and by the decoded
size of their receipts, which blocks1's header record states before the file is read, and
the descriptor's totals are recounted from receipts without it. *Options*, A.

**What per block gives up.** A filter with two conditions (an emitter and a `topics[1]`,
say) intersects **block** lists, so a block in which the two keys occur in different logs is
a false candidate. The client reads its receipts and finds no match: it costs a receipts
file, never a wrong answer. The rate depends on the query and is not measured (*Open
points*, 1).

## Parameters

Namespace `logs1` fixes these values. A change of any of them is a new namespace.

| Name | Value | addr1's |
|---|---|---|
| `U` (unit length) | **1 block** | 64 blocks |
| `L_max` (top level) | **22**: top slices of 2^22 = 4,194,304 blocks | 16: top slices of 2^16 units of 64 blocks, the same blocks |
| bucket target `T` | 2816 bytes | the same |
| spill threshold | **1024 bytes** of inline entries | 256 |
| page size, bucket payload limit | 4096 bytes | the same |
| fingerprint | 8 bytes, `h[4..12]` of `h = keccak256(key)` | 8 bytes of a hash of the address |
| grace period | 7 days | the same (`--grace-days`) |

**What "updated per block" can mean.** logs1 indexes finalized blocks only, as blocks1 does,
so that a slice named by its position never holds a block a reorg can replace. Finality
advances an epoch at a time: about every 6.4 minutes the newest finalized block moves on by
about 32 blocks. An index of finalized blocks is therefore as fresh as it can be when it is
published at every finalized checkpoint, and every block is in it once its epoch is final.
Publishing a head for each of the 32 blocks in between (the first draft of this document)
gives a reader nothing more, since a reader finds the head from its light client's newest
finalized block and only ever asks for the last of them, and costs about 9 chunks a block
more (*Options*, B). So the unit is one block, so that the index reaches every finalized
block and not only a 64-block boundary below it (13–19 minutes behind the tip, against
addr1's 13–32), and an update is published per **finalized epoch**. Blocks not final yet are
*Following the head*.

**Why a spill threshold of 1024 bytes.** A spill file takes at least one chunk, however
short it is, and at 256 bytes most spill files are far shorter than a chunk. *Measured* on
the 16,384 tip blocks, raising the threshold from 256 to 1024 bytes cuts the chunks of a
16,384-block slice by 27 % (E2: from 1.83 to 1.34 a block) and of a 256-block slice by 16 %.
A larger threshold makes buckets uneven, and the measurement did not model paged buckets
(*Open points*, 2): the builder's own count decides before the namespace is fixed.

## Slices, covers and heads

As in `address-index.md`, *Slices and covers*, with a unit of one block:

- slice `(L, i)` covers blocks `[i·2^L, (i+1)·2^L)`;
- the cover of `[0, N)` is every complete top-level slice and one slice per set bit of `N`
  below `L_max`;
- large merges may be deferred and listed as `pending` in the head, and the reader expands
  them; a backfill writes only what a cover can still reference; an index may start at a
  later block `S`; a client `d` blocks behind reads up to `⌈log2(d + 1)⌉` new slices.

One rule differs from addr1's: **logs1's start can move back.** addr1's start is fixed for
the life of the index, because the slices that hold its start are written from `S` and are
immutable (address-index.md, *Starting at a later block*). logs1 starts where blocks1 starts
(*Decisions*, 3) and must follow blocks1 back when blocks1 reaches further, so it names
those slices apart (*Extending the start back*, below).

### Extending the start back

A slice `(L, i)` is **whole** when it starts at or after the index's start
(`i·2^L ≥ S`), and **partial** when the start falls inside it (`i·2^L < S ≤ (i+1)·2^L − 1`):
it then holds the blocks `[S, (i+1)·2^L)`. A whole slice's bytes depend only on its blocks;
a partial slice's depend on `S` as well, so its identifiers carry `S`
(`slice:<L>:<i>:from:<S>`, *Identifiers*). There is at most one partial slice per level.

A blocks1 dataset's start never moves (blocks1.md, *`OriginRecord`*), so blocks1 reaches
further back as **another dataset**: one that starts earlier, up to genesis. A logs1 reader
is configured, as the explorer is, with the blocks1 datasets it trusts (each a feed owner and
its first block) and reads each block from one that holds it (*Reading*, step 5). Once such
a dataset holds the blocks from an earlier block `S' < S` and is complete up to `S`, logs1
moves its start to `S'`. That is a job beside the follower, with a switch the follower makes:

1. **Recorded first.** The job records `S'` in the follower's state before it writes
   anything. From then on, the follower builds every new slice that holds `S` twice: under
   `from:<S>` for its own heads, and from `S'` (whole, or under `from:<S'>`) for the heads
   after the switch. At most one slice a level holds `S`, so this costs little.
2. **The job** builds from `S'` on every slice of the follower's resolved cover at the
   moment of recording (pending merges expanded) that ends before `S` or holds `S`: the
   slices before the old start, and the slices that held it. Whole slices after `S` are not
   touched: they are the same bytes either way. Resumable as a backfill is (*Building the
   history*), in steps of at most 8 hours.
3. **The switch.** When the job has finished, the follower alone publishes its next head
   with `first_block = S'`, after checking that every slice of that head's resolved cover
   exists under the identifier `S'` gives it. Heads before it keep `S` and name the old
   partial slices, which stay readable while their batches last. No head is written by the
   job, so no `head:<b>` has two versions.

Nothing is written twice in a second version: every slice the job or the follower writes
has an identifier no earlier slice had. The old index serves readers until the switch. The
cost is the slices before `S` (for genesis, most of one copy of the history) plus the slices
that held `S`. Those are cheap while the top-level slice holding `S` is unwritten, that is
while `S` is in the open top-level period (today from block 25,165,824, closing at block
29,360,128 in late 2027): then they are lower slices of levels up to 21. Once that top-level
slice is written (for any older `S`, such as the Merge, it already is when the index
starts), it is about 5.5 M chunks at today's activity, and its partial version on the
permanent batch is paid for twice.

The origin keeps the first head ever written and serves to find the index only: a reader
takes `S`, and every slice it reads, from the newest head, never from the origin.

**Publishing per finalized epoch.** When the newest finalized block moves from `F'` to `F`,
the importer writes every slice of the cover of `[0, F + 1)` that the cover of `[0, F' + 1)`
did not hold, each built from the entry log (*Writing*), and then the head for `N = F + 1`.
A slice's content follows from its position (and `S`) alone, so a slice is the same
whichever checkpoint writes it, and none is written twice. Most epochs write a few small
slices (the low bits of `N`) and, every 2^L blocks, the level-`L` slice that completes.

The functions are addr1's (`src/addr/slice.rs`, re-exporting
`crates/verify/src/addr/cover.rs`: `cover`, `held`, `expansion`, `resolve`,
`resolve_after`). They count in units, so `U` does not concern them, but `cover` and
`new_slice` pass addr1's `L_MAX` = 16 to `cover_with` and `new_slice_with`, which are
private: logs1 needs those (and whatever else stops at level 16) to take `L_max` = 22, and
a function for the difference of two covers. `U` matters wherever a unit becomes a block:
the codecs and block-number helpers of `crates/verify/src/addr/layout.rs` (`first_block`,
`last_block`, `held_first_block`, `MAX_UNITS`, the head's `first_block` and `last_block`),
the import schedule, the stamp lifetimes, and the browser reader
(`crates/wasm/js/sliced.mjs`). A start that moves back (*Extending the start back*) needs
three more changes: identifier functions with `from:<S>` beside `slice_id` and `bucket_id`
in `layout.rs`; head checks that allow a start earlier than the origin's
(`crates/verify/src/addr/read.rs`, `head`, and `same_start` in `src/addr/verify.rs` refuse
it); and a descriptor cache keyed by identifier, not by `level:index`, in `sliced.mjs`, which
assumes a descriptor is the same for every head.

A cover has at most `(N >> 22) + 22` slices: 6 complete top-level slices at mainnet's height
in December 2026 plus up to 22 lower ones, 28 at most until block 29,360,128 (late 2027),
and one more every 1.6 years after that. A pending merge of level `L` adds `L` (its expansion
replaces one slice by `L + 1`): up to 22 more while a top-level merge is pending, and more if
a merge is deferred inside it (address-index.md, *Large merges in the background*).

### Heads

A head has addr1's `HeadRecord` layout (kind 6), read with logs1's parameters: `units`
counts blocks, `last_block` is `N − 1`, `first_block` (`S`) may be any block, pending levels
go up to 22, and `units` is bounded by 2^32 (spill pages store blocks as u32), not addr1's
2^26 units. addr1's decoder checks `first_block` and `last_block` against 64-block units and
the levels against 16, so it refuses a logs1 head as it stands; the decoder takes the
namespace's `U` and `L_max` (the slice functions take only `L_max`).

**Named by finalized block, not by an update counter.** Head `head:<b>` is the head for
`N = b + 1`, written when `b` is the newest finalized block. A reader gets the newest
finalized block `F` from its light client and asks for `head:<F>`. On a miss (the importer
has not caught up with that epoch, or skipped it), it asks for the finalized blocks of the
epochs before, newest first, as blocks1's reader does (blocks1.md, *No head record*):
`lc1`'s finality records give `F` for epochs `E − 1`, `E − 2`, `E − 4`, … and the reader
bisects between the newest hit and the miss above it. It never asks for a head older than
the grace period: heads live on short batches (*Postage*), and a head that old may be gone.
Every head within the grace period exists if the importer ran: after downtime it catches
up one finalized epoch at a time, writing the head of each epoch's checkpoint, so the heads
the reader can name are all there.

**Anchors.** Every `N` that is a multiple of 2^16 gets a head of its own on the permanent
batch, `anchor:<N / 2^16>`, written when the follower passes that block (about 40 a year).
Its cover is the top-level slices and levels 16 to 21, no small slices. A reader that finds
no head within the grace period (the follower is stopped for longer) reads the newest anchor
below `F` (computable from `F`, so no search) and serves from it what is still stamped, with
the blocks after it as not covered. See *Postage: a stopped follower*.

## Identifiers

As for addr1: every SOC identifier is the keccak256 of an ASCII string, `<chain>` the decimal
chain ID and every number decimal.

| Object | Identifier | Payload |
|---|---|---|
| Slice descriptor, whole slice | `keccak256("eth:<chain>:logs1:slice:<L>:<i>")` | `LogSliceRecord` |
| Bucket, whole slice | `keccak256("eth:<chain>:logs1:bucket:<L>:<i>:<k>")` | `LogBucketRecord` |
| Slice descriptor, partial slice from block `S` | `keccak256("eth:<chain>:logs1:slice:<L>:<i>:from:<S>")` | `LogSliceRecord` |
| Bucket, partial slice from block `S` | `keccak256("eth:<chain>:logs1:bucket:<L>:<i>:<k>:from:<S>")` | `LogBucketRecord` |
| Head for the finalized block `b` | `keccak256("eth:<chain>:logs1:head:<b>")` | `HeadRecord` (kind 6), `N = b + 1` |
| Anchor `a` | `keccak256("eth:<chain>:logs1:anchor:<a>")` | `HeadRecord` (kind 6), `N = a · 2^16` |
| Origin | `keccak256("eth:<chain>:logs1:origin")` | `HeadRecord`: a copy of the first head ever written |
| Spill file | Swarm file (`/bytes`), referenced from a bucket | spill pages |
| Bucket pages | Swarm file (`/bytes`), referenced from a paged bucket | bucket pages |

## Record formats

All records start with `MAGIC ‖ VERSION ‖ kind` (`"E2S"`, `1`); integers are big-endian
unless they are varints (unsigned LEB128, shortest form); encodings are canonical, so two
importers' slices are equal byte for byte (address-index.md, *Record formats*). Proposed
kinds: **32 and 33**. 30 is state1-versions' `ReadyRecord` (designed) and 31 `lc1`'s postage
record; the lists of kinds in `blocks1.md`, `lc1.md` and `tx-index.md` record the pair.

### `LogSliceRecord` (kind 32), 118 bytes

| Field | Type | Meaning |
|---|---|---|
| header | 5 bytes | `"E2S" ‖ 0x01 ‖ 0x20` |
| `unit_blocks` | u32 | `U` (1) |
| `level` | u8 | `L` |
| `index` | u32 | `i` |
| `first_block` | u64 | `i·2^L`, or `S` for a partial slice (*Extending the start back*) |
| `last_block` | u64 | `(i+1)·2^L − 1` |
| `last_block_hash` | 32 bytes | hash of `last_block` |
| `bucket_count` | u32 | `B ≥ 1`; all of `0 … B−1` exist |
| `keys` | u32 | distinct keys in the slice |
| `entries` | u64 | entries (key, block) in the slice |
| `logs` | u64 | logs in the slice's blocks |
| `buckets_root` | 32 bytes | Merkle root over `keccak256(bucket payload)`, as addr1's |

`B = max(1, ⌈(sum of key-record bytes) / T⌉)`. `keys`, `entries` and `logs` are what anyone
with the receipts can recount (*Completeness and absence*).

### `LogBucketRecord` (kind 33)

addr1's `BucketRecord` with key records in place of address records: `level`, `index`,
`bucket`, `paged`, `count`, then the records ascending by (fingerprint, key), or the
reference of a pages file. Key `K` belongs to bucket `k = (u32(h[0..4]) · B) >> 32` and has
fingerprint `h[4..12]`, `h = keccak256(K)`.

Key record: `fp (8 bytes) ‖ varint(n << 1 | spilled)`, then either the `n` entries, or, when
they take more than 1024 bytes, the 32-byte reference of a spill file. A spill file is
addr1's: 4096-byte pages, each `count (u16) ‖ first_block (u32) ‖ entries`, filled greedily,
so a reader finds a block range by binary search over the pages.

The key is hashed although most topics are hashes already: an address key can be chosen at
will (a `CREATE2` salt), and many topic values (amounts, token ids) are not hashes at all.
A crowded bucket is paged, as in addr1.

## Reading

A client turns an `eth_getLogs` filter into lookups:

```text
filter = { addresses: [A…] or any, topics: [S0, S1, S2, S3] (each a set of values, or any),
           from_block, to_block }
```

A **condition** is the address set (role `EMITTER`) or one topic position's set (role
`T<j>`). Within a condition the values are ORed, and the conditions are ANDed, as in
`eth_getLogs`.

1. **Head.** Read the newest head (*Heads*) for `S`, `N` and the pending merges. Clamp
   `to_block` to `N − 1`; later blocks are *Following the head*. Blocks before `S` are
   reported as **not covered**, never as empty.
2. **Slices.** The resolved cover of `[0, N)`, keeping the slices that overlap
   `[from_block, to_block]`.
3. **Buckets.** For every slice and every value of every condition: the slice's descriptor
   (immutable, cached for good), then the value's bucket, all in parallel. Each gives a
   record per value: inline entries, or `n` and a spill file.
4. **Candidates.** Per slice, newest first: a condition's blocks are the union of its values'
   entries whose roles have the condition's bit, and the candidates are the blocks every
   condition has. With spilled records the reader starts with the condition whose records
   hold the fewest entries (`n` is in the bucket), reads its spill pages for the range, and
   reads the other conditions' pages only where they overlap the candidates (each page
   carries its `first_block`).
5. **Verify and filter.** For each candidate block, newest first: its header from a blocks1
   dataset that holds the block (the reader's configured datasets, *Extending the start
   back*; verified, blocks1.md, *Reading a header*), its lean receipts, checked against
   `receiptsRoot` and `logsBloom`, and the filter applied to its logs. Each log comes back
   with block number and hash, transaction index and log index, all verified. The
   **transaction hash** is not in the receipts: the reader gives it only when the caller
   asks for it, by also reading and checking the block's body (about 18 more chunks a block
   at the tip, *Latency*). Without it a result is one field short of `eth_getLogs`'s, and
   says so.
6. **Next page** from the cursor (below).

A filter **without any condition** (every log of a range) uses no index: it is step 5 for
every block of the range.

### Bounds

A page is bounded before it is read, so that a hot key over a long range never loads more
than one page at a time:

- **Cursor:** `(block, log index)` of the last log returned, and the `N` the query started
  at, so that the pages of one query stay the same while the head moves (as proposed for the
  explorer's address history, binding a page to a block number rather than a head update;
  not in this repository yet).
- **Per page:** at most `P` candidate blocks verified (default 16) and at most `M` bytes of
  decoded files held (default 16 MiB), counting the receipts and, when asked for, the
  bodies. blocks1's header record states each file's decoded length before it is read
  (blocks1.md, *Compression*), so the reader stops adding blocks to a page before it would
  pass `M`. `M` is a soft bound: a page always takes at least one block, so a block larger
  than `M` is held alone, and the hard bound is max(`M`, 2 × 64 MiB): a block's receipts
  and its body are one file each, and blocks1 refuses one that decodes to more than 64 MiB
  (`MAX_DECODED` in `crates/verify/src/blocks1/codec.rs`).
- **Requests:** at most `C` chunk requests in flight (default 16), paced the way the explorer
  paces its reads (Freedom's read budget), so that a query never floods the Bee node or
  gateway it reads from.
- **Memory:** the buckets (about 2.8 KB each, one per slice of the resolved cover: at most 28
  per value with no merge pending, up to 50 while a top-level merge is), the spill pages of
  the current range (4 KB each), the candidates of the current page and its files (at most
  max(`M`, 128 MiB)). Nothing else is kept; a client may cache descriptors and verified
  headers.

A hot key over a long range (every `Transfer` of a month) is then a long sequence of small
pages, each costing about `P` receipts files: what RPC providers do with their result
limits, with a cursor instead of an error.

## Verifying a hit

Every log the reader returns comes from receipts it checked against a header it verified:

- **The header:** blocks1's header record, verified through `lc1` since Capella, the frozen
  `historical_roots` from the Merge to Capella, or Portal's pre-Merge accumulator before the
  Merge (blocks1 anchor kinds 3, 2 and 1; kinds 1 and 2 are specified, not built).
- **The receipts:** blocks1's lean receipts file, rebuilt and checked against `receiptsRoot`
  and `logsBloom` (blocks1.md, *Lean receipts*). Before Byzantium a receipt holds the
  post-state root, which blocks1 keeps, so the check holds there too.

So **a hit is fully verified**, and a wrong or forged entry only costs a receipts read: a
block with no matching log yields nothing. And **within a verified block nothing can be
withheld**: the client sees every log of the block and filters them itself.

**What this needs from blocks1:** the header record and the receipts file of every block a
hit can name, and the body as well for transaction hashes. A blocks1 header record names its
body (`body_ref`), and its existence means the body exists, so a blocks1 without bodies would
be a variant of it, not today's dataset. blocks1 must cover every block logs1 covers; for
full history that is blocks1 from genesis, which today holds only the explorer's window. Its
size is the larger part of the bill: *Sizes*, and *Decisions*, 3.

## Completeness and absence

A block the index does not name is the importer's claim: "no log in that block carries these
keys". Nothing in Ethereum's headers commits to that set except the lossy `logsBloom`. What
a client can check, from the cheapest to the strongest:

1. **Within a named block: exact.** The receipts root covers every log of the block.
2. **Header blooms: a proof of absence for most blocks, until recently.** The bloom of a
   block sets three bits for each log's address, taken as its **20 bytes**, and three for
   each topic, taken as its 32 bytes (the Yellow Paper's `M3:2048`). So the bits to test
   depend on the condition: for an `EMITTER` condition, those of the 20-byte address; for a
   topic condition, those of the 32-byte value, which for an address topic is the
   left-padded address. A block whose bloom lacks one of the three bits of every value of a
   condition has no log meeting it. A client can verify the headers of a range (blocks1's
   group files: 64 headers in about 11 chunks, 0.17 chunks a block) and check, for every
   block the index does not name, that its bloom rules the filter out; a block whose bloom
   does not is read in full (its receipts). This is sound and trusts no one. *Measured*,
   the share of blocks whose bloom lets through a key that is not there:

   | Block | Bloom bits set | One key passes | Two keys pass (address and topic 0) |
   |---|---|---|---|
   | 4.4 M (October 2017) | 6 % | 0.08 % | 0 |
   | 10 M (January 2020) | 30 % | 3.4 % | 0.16 % |
   | 16 M (December 2022) | 39 % | 7.1 % | 0.8 % |
   | 22 M (March 2025) | 45 % | 12 % | 3.2 % |
   | 26.6 M (today) | 70 % | 40 % | 22 % |

   The two-key column holds only when both keys are absent from the block. In the usual
   filter, an address with a common event (`Transfer`), the event's signature is in nearly
   every block and only the address can rule a block out: the one-key column applies. So a
   client can prove the absence of such a filter's logs from a range by reading about
   0.2–0.5 chunks a block before 2023, about 0.8 in early 2025, and about 4 chunks a block
   today (0.17 for headers plus 40 % of the blocks' 10-chunk receipts; about 2.4 only when
   two rare keys are both missing). A day of today's blocks then costs about 30,000 chunks:
   affordable for a range the user cares about, not for a whole history. It also checks the index: a block
   that the bloom cannot rule out and whose receipts show a match the index did not name is
   evidence (item 4).
3. **Counts.** A descriptor's `keys`, `entries` and `logs` can be recounted by anyone with
   the receipts. A count below the chain's is evidence of an omission.
4. **Signed absence.** A bucket is signed by the importer and holds every key of the slice
   that hashes to it. A key it lacks for a block whose receipts show the key is permanent,
   portable evidence: the descriptor, the bucket and one receipts file. That is the fraud
   proof of completeness-proofs.md, *Step 2*, simpler for logs1 than for addr1: no role needs
   a transaction or signature recovery.
5. **Several importers.** logs1 has no optional roles (addr1's `TRACE`), so honest importers
   write the same descriptors and buckets byte for byte, for every slice whose grid start
   `i·2^L` is at or after both importers' starts; a slice whose grid start is before either
   start differs (its `first_block` is that importer's `S`) and is not compared.
6. **A public commitment, and validity proofs** (completeness-proofs.md, *Steps 1 and 3*).
   logs1's statement is cheaper to prove than addr1's: the function from receipts to a slice
   needs the receipts trie and the encoding only, no transactions, no `ecrecover`, no
   traces. A proven slice makes the index complete without trusting the importer.
7. **EIP-7745** (a log index root in the header) would make absence provable from
   consensus. It is a draft and is listed as declined for Glamsterdam; not to be planned on.

**What this means for Myotis.** Myotis bars `eth_getLogs` answers from an index today,
because their completeness would rest on the importer (completeness-proofs.md, *What changes
for readers*). With item 2 switched on, an answer over a range is complete without trusting
anyone, at the costs above; with it off (items 3–5 only), completeness rests on the importer,
which is the barred case. Which of the two Myotis would use, and any change to its
data-sources rule, is Myotis's owner's decision (*Decisions*, 5).

**Why not a filter or a tree from the publisher.** A per-block or per-range filter the
publisher builds (a larger bloom, an exact key set) is only as trustworthy as the publisher:
it proves absence against the publisher's own data, as a signed bucket already does. The
*indexed Merkle tree* (sorted leaves, each linked to the next key; parked from the Arkiv
review) proves the non-membership of a key with one leaf and a path to a root, and proves
value ranges. logs1 asks only for exact keys, and block ranges are the slices' job, so a
hash bucket with a path to `buckets_root` proves the same non-membership in about the same
bytes (one bucket and about 20 hashes against one leaf and about 30). The root matters once
something the client trusts commits to it (item 6); then a bucket needs its Merkle path,
which logs1 does not store yet (*Decisions*, 6). The indexed Merkle tree stays parked
for an index that needs value ranges.

## Writing

At each finalized checkpoint, in the follower (explorer-follower-plan.md, *One follower, one
order*), after blocks1 has published the epoch's blocks, so that a hit names a block a
client can read:

1. Take each new block's logs from the receipts the follower has fetched and checked against
   the header for blocks1: logs1 needs no RPC request of its own.
2. Append the blocks' entries to the follower's **entry log**: one sort item per entry,
   `h[0..12] ‖ key ‖ block (u32) ‖ roles`, 49 bytes. Every slice is built from it with
   bounded memory (`--sort-memory-mb`), as tx1's are.
3. Build the slices the new cover adds (*Publishing per finalized epoch*), or defer a large
   one (*Large merges in the background* in address-index.md), and upload their buckets,
   spill and pages files, then their descriptors, then the head (and an anchor when the
   epoch passes a multiple of 2^16).

**The entry log's disk.** At 936 entries a block it grows by about 330 MB a day, 120 GB a
year. Nothing below a top-level slice is built again once that slice is written, so the log
is pruned to the current top-level slice's blocks: at most 4,194,304 blocks, about 190 GB at
today's rate. Building a top-level slice (once every 1.6 years) sorts all of it, with as much
again in sort runs: about 400 GB at peak on the follower's disk. The nuc has the room
(1.2 TB free on 2026-12-09); netcup does not (about 113 GB).

### Following the head

logs1 indexes finalized blocks, about 13–19 minutes behind the tip. For the blocks after its
head a client reads blocks1's tip records (`ethswarm head`, explorer-live.md) and filters
their receipts itself: about 10 chunks a block today, for up to about 100 blocks. That suits
a filter that asks for new logs since its last look; for every query it is about 1,000
chunks. A tip index named by block hash, like addr1's, would cut that to one bucket per
piece and value (*Options*, F).

## Building the history

The backfill writes only the slices a cover can still reference: the 6 top-level slices and
the lower slices of the cover of `[0, N0)` (address-index.md, *Initial import*). Each block's
receipts are read once.

- **Source:** `eth_getBlockReceipts` from the nuc's Erigon, every block checked against its
  header; before Byzantium from zbox's geth (`--receipts-rpc`), because Erigon 3 drops the
  receipts' state root there (address-index.md, *Receipts before Byzantium*).
- **Load:** one request at a time per node by default (at most two), backing off when the
  node answers slowly: a backfill never takes the follower's node down. *Measured* with one
  request at a time (the measurement's own reads), 33 blocks a second at the tip and about
  12 to 60 a second in the older eras sampled: about ten days for the history at one request
  at a time, five to six at two.
- **Erigon's own log index.** Erigon 3 keeps inverted indexes of log addresses and topics,
  keyed by transaction number. An exporter could read them, as `erigon-trace-export` reads
  the call-frame index, but the importer must check every block's receipts against its
  header anyway, so it would save little: not planned.

**Resumable, phase by phase** (`.claude/agent/long-jobs.md`). addr1's backfill does not meet
that rule yet: a stop during a slice's build loses the slice's whole fetch (runbook.md, step
2). For logs1 a top-level slice is 4,194,304 blocks, 19 to 97 hours of fetch, so the backfill
keeps everything it fetched in the entry log and builds from there:

| Phase | What is recorded | The most a stop loses |
|---|---|---|
| Fetch | the entry log, synced every few minutes, with its length and the last block in the state (`committed`, as addr1's export log) | the blocks since the last sync: minutes |
| Sort | each finished sort run, listed in the state with its range | the run in progress: one sort buffer, minutes |
| Build | the merge pass writes buckets in bucket order into the export log, and the state records the last bucket written; the merge is deterministic, so a resumed build skips the records before it | the bucket in progress |
| Upload | addr1's export and `uploaded.json` progress (address-index.md, *Exporting for a later upload*) | nothing: a chunk is sent again, identically |

The job runs in steps of at most 8 hours, each ending at the next recorded point after
8 hours and finding its next step from the state: so a top-level slice is fetched over
several steps, sorted, built and uploaded over more, and no step repeats another's work.
Until a builder that records these phases exists and is tested, each start or resume of a
logs1 backfill is put to the owner, as addr1's is.

## Postage

As addr1's (*Lifetime*): a lower slice `(L, i)` stays in the cover for `2^L` blocks after it
is written, plus the grace period of 7 days (addr1's), which covers the importer being
stopped or behind, a long deferred merge and a backfill. A slice of levels 0 to 4 stays named
until the next head, about an epoch (32 blocks) later, so it lives max(2^L, one epoch) plus
the grace period; the grace period absorbs the difference. Top-level slices, the origin and
the anchors are permanent. Records go to batches by lifetime:

| Records | Lifetime when written | Batches |
|---|---|---|
| Levels 0–12 and heads | up to 0.57 days + 7 days | **rolling batches**, short group, once the exception below is in `postage.md`; until then lower batches the owner buys |
| Levels 13–15 | up to 4.6 days + 7 days | **rolling batches**, long group, likewise |
| Levels 16–21 | 9.1 to 291 days + 7 days | lower batches the owner buys, staggered |
| Level 22, origin, anchors | permanent | the permanent batch |

A head is needed only until a newer one is out, plus the grace period, so heads go to
rolling batches as well; the anchors keep a stopped index findable.

**Rolling batches are a rule change in progress.** The owner signed off on 2026-12-09 an
exception to `postage.md` rule 3 that lets a job's or a follower's rolling-batch manager buy
batches by itself, on settings the owner approved for it (PR 130, into `main`, not merged
yet; its code is PR 131). Until that exception is in `postage.md`, rule 3 holds: no batch is
bought by anything but the owner, and every group above goes to batches the owner buys.

**Sizing the rolling batches, with the time a batch is written to.** A record needs its
whole life left on the batch when it is stamped, so a batch written to for `w` days must
live `w` plus the longest life it takes. A depth-20 batch holds about 83,000 chunks with its
fullest bucket at most half full and about 300,000 with it full (a uniform hash over 65,536
buckets of 16).

- **Short group** (about 64,000 chunks a day, life up to 7.6 days): a depth-20 batch takes
  1.3 to 4.7 days of writes and lives 8.9 to 12.3 days, within the exception's 14. That is
  6 to 23 batches a month, about 30–80 BZZ.
- **Long group** (about 15,000 chunks a day, life up to 11.6 days): under the 14-day cap a
  batch can be written to for at most 2.4 days, about 35,000 chunks, which a depth-19 batch
  (8 a bucket) holds; the largest burst, a level-15 slice of about 43,000 chunks, fits as
  well. That is about 13 batches a month of 14 days, about 35 BZZ.

The exception as signed off allows a purchase every 6 hours; this needs at most about one a
day.

### A stopped follower

- **A stop shorter than the grace period** (7 days): every head and slice a reader can reach
  is still stamped. The follower resumes and catches up one epoch at a time.
- **A longer stop:** the newest heads and the small slices they name expire. A reader finds
  no head within the grace period and falls back to the newest anchor (*Heads*), whose cover
  is the top-level slices and levels 16 to 21, stamped for 9 days to 291 days and more after
  they were written; what has expired of it is reported as not covered. When the follower
  restarts, it uploads again, on new batches, the slices of its current cover whose batches
  have expired: the same bytes under the same identifiers, which is allowed (nothing is
  written in a second version), as addr1's "importing again" is.
- **A purchase that fails:** the records that were to go on it are named by the next head
  and cannot be dropped. So logs1 then publishes nothing further, no head included, and the
  session reports it at once as a failed job (`long-jobs.md`); no lower batch takes them
  instead (*Decisions*, 7).
- **A stop for good:** the follower stops at a multiple of 2^16 blocks, after that anchor.
  The anchor names the last block; its lower slices last as long as their batches, which the
  owner tops up if the index is to stay readable, as for addr1.

## Measurements

*Measured* on 2026-12-09 from the nuc's Erigon (`eth_getBlockByNumber` and
`eth_getBlockReceipts`, one request at a time) with `scripts/logs1-measure.py`: the logs of
every block, the lean receipts (blocks1's encoding) compressed with `zstd -3` for every
fourth block, and the header's `logsBloom`. `scripts/logs1-analyze.py` models the slices:
exact record and spill bytes, buckets as `⌈record bytes / 2816⌉`, paged buckets not
modelled, one descriptor per slice, the spill threshold `SPILL` (default 1024 bytes).
`scripts/logs1-blocks.py` summarizes the blocks. Erigon 3 drops the post-state root of
receipts before Byzantium; the windows from 0.5 M to 3.5 M were measured without it, and
with 33 bytes more per receipt they stay at one chunk a block (the script now counts them).

**Sampled:** the 16,384 blocks 26,574,848 to 26,591,231 (the tip, 2026-12-08/09); 1,024
blocks at 4.4 M, 10 M, 16 M and 22 M; 128 blocks at every million from 0.5 M to 26.5 M.

### Per era (128 blocks every million, selection)

| Window at block | Logs / block | Key occurrences / block | Entries (key, block) / block | Lean receipts, zstd | Receipts chunks / block |
|---|---|---|---|---|---|
| 0.5 M | 0.4 | 0.8 | 0.7 | 62 B | 1 |
| 4.5 M | 41 | 142 | 62 | 2.9 KB | 1.7 |
| 8.5 M | 99 | 379 | 154 | 4.3 KB | 1.9 |
| 12.5 M | 348 | 1,239 | 321 | 15.9 KB | 5.4 |
| 16.5 M | 367 | 1,423 | 412 | 15.2 KB | 5.2 |
| 20.5 M | 369 | 1,298 | 341 | 13.5 KB | 4.8 |
| 24.5 M | 720 | 2,633 | 733 | 30.8 KB | 9.0 |
| 26.5 M | 834 | 3,072 | 867 | 34.8 KB | 10.0 |
| tip (16,384 blocks) | 820 | 3,078 | 936 | 35.8 KB | 10.2 |

Summed over all 27 windows (each standing for its million blocks, the last for 0.6 M):
**7.3 billion logs and 7.9 billion entries from genesis to block 26.6 M**, and 321 GB of
compressed lean receipts in about 112 M chunks.

### Slice length (16,384 tip blocks, chunks per block)

Encodings: **E2** block and roles (the proposal); **E1** block, roles and a log count;
**E3** one entry per log (block, log index, roles). Each at the spill threshold of 1024 bytes
(the proposal) and E1 also at addr1's 256. Averages over the sampled slices of each length
(256 one-block slices, down to the one 16,384-block slice); the one-block row averages 946
keys a slice, a little above the 936 of the whole window.

| Slice | Level | Keys / slice | E2 | E1 | E3 | E1, spill at 256 |
|---|---|---|---|---|---|---|
| 1 block | 0 | 946 | 5.20 | 5.52 | 8.45 | 5.52 |
| 4 | 2 | 3,089 | 3.48 | 3.81 | 6.85 | 3.81 |
| 16 | 4 | 9,894 | 2.73 | 3.06 | 5.94 | 3.06 |
| 64 | 6 | 29,077 | 2.13 | 2.45 | 5.17 | 2.45 |
| 256 | 8 | 86,529 | 1.79 | 2.11 | 4.63 | 2.87 |
| 1,024 | 10 | 272,754 | 1.62 | 1.98 | 4.27 | 2.61 |
| 4,096 | 12 | 879,183 | 1.53 | 1.91 | 4.11 | 2.63 |
| 16,384 | 14 | 2,612,210 | 1.34 | 1.70 | 3.80 | 2.37 |

- At the 256-byte threshold many short records spill into files of one mostly empty chunk
  each, which is why E1 rises from 64 to 256 blocks there; at 1024 it does not. Per 1,000
  entries, a 16,384-block slice takes 1.44 chunks in E2 and 1.81 in E1 at 1024, 2.53 in E1
  at 256.
- A 6-byte fingerprint saves about 5 % (measured in E1 at 256: 2.26 instead of 2.37 at
  16,384 blocks).
- Older eras are about as dense per entry: E1 at 1,024 blocks and the 256-byte threshold
  takes 3.0–3.4 chunks per 1,000 entries at 4.4 M, 10 M, 16 M and 22 M, 2.98 over the eight
  1,024-block slices sampled at the tip.

### Header blooms

The bloom table under *Completeness and absence*: the mean share of the 2,048 bits set, and
the mean over blocks of `f³` (one absent key passes) and `f⁶` (two absent keys pass), `f`
being the block's share of bits set. It assumes the bits of absent keys fall independently.

### Publishing per epoch against per block

Simulated over one whole top-level period (2^22 blocks) from the measured chunks per block of
each level (odd levels interpolated, levels above 14 taken at 1.30 in E2), with checkpoints
of 31 or 32 blocks:

| | Per finalized epoch (proposed) | A head and slice per block |
|---|---|---|
| Slices, chunks per block | 16.1 | 24.0 |
| of which levels 0–12 | 8.9 | 16.8 |
| levels 13–15 | 2.0 | 2.0 |
| levels 16–21 | 3.9 | 3.9 |
| level 22 | 1.3 | 1.3 |
| Heads, chunks per block | 0.03 | 1 |

## Sizes

E2 at the 1024-byte spill threshold, at today's activity (936 entries a block). Levels above
14 are taken at 1.30 chunks a block, a little below the 16,384-block slice, since longer
slices are denser; an assumption, on the high side for level 22.

| | Chunks | Notes |
|---|---|---|
| **Written per block** | **≈ 16.1** | per finalized epoch (*Measurements*) |
| of which levels 0–15 and heads (rolling) | ≈ 10.9 | short group 8.9, long group 2.0 |
| of which levels 16–21 (lower batches) | ≈ 3.9 | |
| of which permanent | ≈ 1.3 | stamped once the top slice is written, every 1.6 years |
| **Written per day** (7,200 blocks) | **≈ 116,000** | rolling ≈ 79,000, lower ≈ 28,000, permanent ≈ 9,400 |
| **One copy of the history** (genesis to 26.6 M) | **≈ 11.4 M** | 7.9 billion entries × 1.44 per 1,000 |
| Growth of the copy | ≈ 0.29 M a month | 936 entries a block × 1.44 per 1,000 × 216,000 blocks |
| Lower levels, live | ≈ 2.7 M on average, up to twice that | half of 2^16…2^21 blocks × 1.30 |
| Entry log on the follower | up to ≈ 190 GB, ≈ 400 GB while a top slice is built | *Writing* |

**Postage**, at the price of 2026-12-09 (212,020 PLUR per chunk per Gnosis block, 0.098 EUR
per BZZ; 518,400 Gnosis blocks a month, so a slot costs about 1.1 × 10⁻⁵ BZZ a month):

| Batches | Size | Per month |
|---|---|---|
| Permanent | 11.4 M chunks: depth 26 with the fullest bucket at most half full for about 4 years of growth (`stamps plan`); depth 25 is half full today and full in about 4 years | ≈ 740 BZZ ≈ 72 EUR at depth 26; ≈ 370 BZZ ≈ 36 EUR at depth 25 |
| Lower (levels 16–21) | about 4–5.5 M slots stamped, with lifetimes matched as addr1's | depth 24 ≈ 185 BZZ ≈ 18 EUR; depth 23 filled to Bee's effective volume ≈ 92 BZZ |
| Rolling (levels 0–15, heads) | *Postage* above | ≈ 65–115 BZZ ≈ 6–11 EUR |
| **logs1, total** | | **≈ 530–1,040 BZZ ≈ 52–102 EUR** |

**The blocks the hits need** (blocks1, *Verifying a hit*) are much larger than the index:

- **Headers and receipts from genesis:** about 112 M chunks of compressed receipts (measured
  above), one header record a block (26.6 M) and the group files (about 4.5 M): about 143 M
  chunks, a depth-29 batch, about 5,900 BZZ ≈ 580 EUR a month.
- **With bodies,** for transaction hashes and for today's blocks1 records: bodies at 42 % of
  their size after zstd are 1.5–2 times the receipts' chunks by address-index.md's body sizes
  per era (estimated, not measured here), about 170–225 M chunks more: 310–370 M in all, a
  depth-30 batch, about 11,800 BZZ ≈ 1,150 EUR a month.

That is a decision about blocks1's coverage, not logs1's format (*Decisions*, 3).

## Latency

In round trips to Swarm, a Bee node's retrieval of one or more chunks in parallel; about
0.3–1 s each through a light node.

| Step | Round trips | Chunks |
|---|---|---|
| Newest head (`F` from the light client) | 1 (more after a miss: *Heads*) | 1 |
| Descriptors of the cover's slices in the range | 1 (0 when cached) | up to 28 per query, up to 50 with a top-level merge pending |
| Buckets, every value in parallel | 1 | as many per value |
| Spill file, newest pages first | 2 for a file of up to 128 pages, 3 up to 16,384 (1 for a one-chunk file) | root, intermediate, pages |
| Spill file, a range deep inside it | binary search over pages: about log2(pages) probes, one round trip each up to 128 pages (7), up to two each above, where a probe may need its intermediate chunk first (about 21 for 16,384 pages) | per probe a page, and an intermediate chunk at most once each |
| Candidate block: header record, then receipts file | 2–3 | 1 + about 10 at the tip (1–5 before 2023) |
| Its transaction hashes, when asked for: the body file | +0 (read with the receipts) | about 18 at the tip |
| Its header, closed period: period record and the root of the proofs file once per period, then a proofs entry per block | 1–2 per block, 3 more once per period | 1–2 per block (a leaf chunk, and an intermediate every 512 slots), 4 once |
| Its header, open period (the last up to 27 hours): a walk over group files down from the newest finalized block | the group files in parallel, up to `C` at a time | about 11 per 64 blocks walked, up to about 128 group files (about 1,400 chunks) for a block 27 hours old |

- **First page, cold, newest first, closed period:** head 1, descriptors 1, buckets 1, spill
  0–3, candidate blocks 2–3, header anchors 1–5: about 6–14 round trips, 3–10 s through a
  light node. A range deep inside a long spill file adds its binary search: up to about 30
  round trips, 10–25 s.
- **First page with a candidate in the open period:** the group walk dominates. For a block
  20 hours old, about 90 group files (about 1,000 chunks), tens of seconds at `C` = 16; a
  block an hour old, about 5 group files. A reader keeps the walked headers for later pages
  (blocks1.md, *Reading a header*, step 4).
- **Next page:** 2–3 round trips (receipts and their proofs entries, plus spill pages when a
  page crosses into new ones).
- **Data for a one-key lookup over all history:** about 56 chunks (28 descriptors and 28
  buckets, about 80 KB) before the first receipt; then about 12 chunks per candidate block at
  the tip, 30 with its body.
- **Proof of absence by bloom sweep** (*Completeness and absence*, 2): about 0.17 chunks a
  block for headers, plus the receipts of the blocks whose bloom passes; 64 headers per
  group file, the groups in parallel up to `C`.

## Options

| | Option | Chunks | Reads | Verdict |
|---|---|---|---|---|
| A | **Entry:** per block (E2, proposed) / with a log count (E1) / per log (E3) | E1 +27 %, E3 about 2.8 × E2 (16,384-block slices) | E3 names the log, which saves no read: the receipts are read anyway. E1's count serves no bound or check of this design | E2 |
| B | **Updates:** per finalized epoch (proposed) / a head and slices per block | per block: about +9 a block written (24.0 + 1 against 16.1), all on rolling batches | none for a reader, which asks for the newest finalized block's head either way | per epoch |
| C | **Unit:** 1 block (proposed) / 64 blocks, as addr1 | 64: no slices below 64 blocks, saving most of levels 0–5 | the index stops at the last 64-block boundary below `F` (13–32 minutes behind); the reader covers up to 63 more blocks from blocks1's receipts (about 640 chunks) | 1 block |
| D | **Spill threshold** 256 / 1024 (proposed) | 1024: −27 % for long slices | none, if paging stays rare | 1024, after the builder measures paging |
| E | **Fingerprint** 8 / 6 bytes | 6: about −5 % | a false candidate in about one lookup in 10^11, costing one receipts file | owner's call (as tx1's open point 2) |
| F | **Tip index** for unfinalized blocks (addr1's design, by block hash) | of the order of addr1's tip index, 11.6 chunks a block on the head publisher's batch | the newest 13–19 minutes cost one bucket per piece and value, not 10 chunks per block | later, when a reader needs logs at the head |
| G | **Reuse addr1** for address keys | logs1 keeps only non-address topics: less than half the entries | addr1 has no topic position, is per transaction, and mixes `FROM`, `TO`, `WORD`, `TRACE` into the same records; a filter on an emitter reads all of them | no |
| H | **No index, bloom sweep only** (headers, then receipts where the bloom passes) | none for logs1 | complete and trustless, but about 4 chunks a block today per key: a day ≈ 30,000 chunks | as the completeness check (above), not as the index |
| I | **Index from a later block** (where blocks1 starts) instead of genesis | from the Merge, about two thirds of the entries: a copy of ≈ 7.6 M chunks instead of 11.4 M | blocks before `S` not covered until the start moves back with blocks1 | chosen (decision 3) |

## Decisions

Put to the owner with a recommendation each, and answered in the project chat on 2026-12-09:
decision 3 with (b), all others "as recommended".

1. **Granularity (Option A):** one entry per block with roles, no count (E2). Decided (2026-12-09, as recommended).
2. **Updates (Options B, C):** a unit of one block, published at every finalized epoch, about
   16 chunks a block. That is the freshest a finalized index can be: an update per block
   would cost about 9 chunks a block more and no reader would see it. Decided (2026-12-09, as recommended).
3. **Coverage. Decided by the owner on 2026-12-09: (b), index only what blocks1 holds.**
   When blocks1 reaches further back, logs1 follows it (*Extending the start back*): a
   blocks1 from genesis brings a logs1 from genesis. The options were: the index can be
   built from genesis, but its hits can only be verified where blocks1 holds headers and
   receipts, and bodies for transaction hashes:
   - (a) logs1 from genesis and blocks1 from genesis: about 143 M chunks (≈ 580 EUR a month)
     without bodies, which is a blocks1 variant, or 310–370 M (≈ 1,150 EUR) with them; and
     blocks1's anchor kinds 1 and 2 built;
   - (b) logs1 over the range blocks1 holds (the explorer's window first), extended as
     blocks1 is;
   - (c) logs1 from genesis now, with hits outside blocks1's range shown as **unverified**
     until blocks1 reaches them. Myotis would not show those (its data-sources rule).

   Recommended was (b) now, and (a) as its own decision once the cost of blocks1's history
   is put to the owner.
4. **Transaction hashes:** returned only when the caller asks, by reading the body (about
   18 chunks more per block at the tip), not always. Decided (2026-12-09, as recommended).
5. **Completeness:** ship hits verified per block, the counts, signed absence, and the bloom
   sweep as an opt-in "prove absence for this range" in the reader; commitments and validity
   proofs later (completeness-proofs.md). Decided (2026-12-09, as recommended). Whether Myotis answers `eth_getLogs`
   from logs1 only with the sweep on, and any change to its data-sources rule, is Myotis's
   owner's decision.
6. **Bucket paths:** store each slice's bucket hashes as a file (about 32 bytes per bucket,
   under 1 % of the chunks) so that a later on-chain commitment or fraud proof can check a
   bucket against `buckets_root`. Slices are immutable, so adding it later means a new
   namespace. Store them from the start: Decided (2026-12-09, as recommended).
7. **Rolling batches for logs1:** once PR 130's exception is in `postage.md`, the manager's
   settings for the two groups (depth 20 and 19, lifetimes of about 9–12 and 14 days, label,
   node, state directory), and its behaviour when a purchase fails. Decided (2026-12-09, as
   recommended in the project chat that day): a failed purchase makes logs1 stop publishing
   and the failure is reported (`long-jobs.md`), with no fallback to a lower batch. The
   settings are proposed to the owner before the first live run.
8. **Spill threshold (Option D) and fingerprint (Option E):** 1024 bytes and 8 bytes,
   fixed when the builder has measured paging. Decided (2026-12-09, as recommended).

## Open points

1. **False candidates** of two-condition filters (per block): measure on typical queries
   (a token's transfers to one address).
2. **Paged buckets at the 1024-byte threshold:** count them with the real builder.
3. **Hot keys:** a key in nearly every block of a long slice (the `Transfer` signature)
   could be a bitmap of blocks instead of entries; not modelled.
4. **The tip index** (Option F) and the follower's order between blocks1, tx1, addr1 and
   logs1 for the same epoch.
5. **Bodies' share of blocks1 from genesis**: measured per era, not estimated from
   address-index.md's sizes, before blocks1's history (decision 3, option (a)) is put to the
   owner as its own decision.
