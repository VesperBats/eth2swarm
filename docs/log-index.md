# Log index `logs1` (design)

Status: **design, for the owner's decisions; nothing built.** Figures marked *measured*
come from the nuc's Erigon v3.8.1 archive node on 2026-12-09 (*Measurements*); the others
are estimates and say what they rest on. The decisions this document needs are under
*Open decisions*.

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
(emitter, topic 0 to 3) and a log count. The index does not hold the logs: a client takes
the blocks it names, reads their receipts from blocks1, checks them against the header and
filters the logs itself. So a log can never be forged, and within a block the client sees
every log, so nothing in that block can be withheld. What the index alone vouches for is
the blocks it does *not* name; *Completeness and absence* says how far a client can check
that. Slices are written **per finalized block** (unit length 1) and merged up to a top
level of 2^22 blocks, the same top slice as addr1's. At today's activity that is about
**28 chunks written per block**, most of them short-lived on rolling batches, and about
**14 M chunks for one permanent copy of the whole history** (*Sizes*).

## What the owner asked for

From the project's standing rules and this item's brief (2026-12-09):

| Requirement | Where |
|---|---|
| Find logs by emitter address and by topics (topic 0, the event signature, and indexed topics such as `from` and `to`), over block ranges | *Keys and entries*, *Reading* |
| Ethereum mainnet, full history, then following the chain | *Writing*, *Building the history* |
| Verifiable by a light client (Myotis): every hit proven to a header's `receiptsRoot` | *Verifying a hit* |
| A story for completeness or absence | *Completeness and absence* |
| As few chunks as possible: postage is the cost | *Sizes*, *Options* |
| Updated per block, with rolling batches for recent data | *Parameters*, *Postage* |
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
ignores entries without `T1`. A key that occurs twice in one log (an address as `from` and
`to`) is one occurrence with both bits.

Log data is not indexed: `eth_getLogs` does not filter on it. Neither are senders,
recipients or internal calls: those are addr1's.

### Entries

For each key, a slice holds one **entry per block** in which some log carries the key:

```text
entry = varint(block_delta) ‖ roles (u8) ‖ varint(count)
```

- `block_delta`: for the first entry relative to the slice's `first_block`, then to the
  block of the entry before; entries ascend by block, so after the first it is never 0;
- `roles`: the OR of the role bits the key has in that block's logs;
- `count`: how many of the block's logs carry the key in any role, at least 1.

**Why per block, not per log.** A client reads a block's receipts anyway: the index does not
hold log data, and the receipts are the proof. An index that named the log within the block
would save the client no read. Per block, a hot key costs one entry per block, where per log
it costs one per log: the `Transfer` signature occurs in hundreds of logs of a current
block. *Measured* at the tip, a block has 820 logs, 3,078 key occurrences in them and 936
distinct keys, so per log is about 2.1 times the chunks of per block (*Measurements*, E3
against E1).

**Why `count`.** It lets a reader size a page before it reads a receipt (*Bounds*) and makes
a slice's totals checkable against the receipts (*Completeness and absence*). E1 takes
about 6 % more chunks than E2 for a one-block slice and 30 % more for a 16,384-block slice
(2.37 against 1.83 a block, so dropping it saves 23 %); *Options* lists dropping it.

**What per block gives up.** A filter with two conditions (an emitter and a `topics[1]`,
say) intersects **block** lists, so a block in which the two keys occur in different logs is
a false candidate. The client reads its receipts and finds no match: it costs a receipts
file, never a wrong answer. The rate depends on the query and is not measured.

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

**Why `U` = 1.** The brief asks for an update per block. addr1 reaches the tip through a
second grid of tip slices named by block hash (address-index.md, *Tip index*), because a
64-block unit is complete only once it is final. logs1 indexes finalized blocks only, as
blocks1 does, so one grid of one-block units does the same job: a finalized block's slice
is named by its position, and the levels 0 to 5 that addr1's tip index would add are
logs1's own lowest levels. The price is one head update per block (one chunk) and those
levels, which are the least dense: a one-block slice takes 5.5 chunks (*Measurements*).
*Options*, B and C, lists the alternatives.

**Why a spill threshold of 1024 bytes.** A spill file takes at least one chunk, however
short it is, and at 256 bytes most spill files are far shorter than a chunk. *Measured* on
the 16,384 tip blocks, raising the threshold from 256 to 1024 bytes cuts the chunks of a
16,384-block slice by 28 % (from 2.37 to 1.70 a block) and of a 256-block slice by 34 %. A
larger threshold makes buckets uneven, and the measurement did not model paged buckets
(*Open points*, 2): the builder's own count decides before the namespace is fixed.

## Slices, covers and heads

As in `address-index.md`, *Slices and covers*, with a unit of one block:

- slice `(L, i)` covers blocks `[i·2^L, (i+1)·2^L)`;
- the cover of `[0, N)` is every complete top-level slice and one slice per set bit of `N`
  below `L_max`;
- when block `N − 1` is final, the importer writes the one new slice `(L, (N >> L) − 1)`,
  `L = min(trailing zeros of N, 22)`, then the head for `N`;
- large merges may be deferred and listed as `pending` in the head, and the reader expands
  them; a backfill writes only what a cover can still reference; an index may start at a
  later block `S`; a client `d` blocks behind reads up to `⌈log2(d + 1)⌉` new slices.

The functions are addr1's (`src/addr/slice.rs`, re-exporting
`crates/verify/src/addr/cover.rs`: `cover`, `new_slice`, `held`, `expansion`, `resolve`,
`resolve_after`). They count in units, so `U` does not concern them, but `cover` and
`new_slice` pass addr1's `L_MAX` = 16 to `cover_with` and `new_slice_with`, which are
private: logs1 needs those (and whatever else stops at level 16) to take `L_max` = 22.
`U` matters to `crates/verify/src/addr/layout.rs` only: its codecs and its block-number
helpers (`first_block`, `last_block`, `held_first_block`, `MAX_UNITS`, the head's
`first_block` and `last_block`), which multiply by `UNIT_BLOCKS`.

A cover has at most `(N >> 22) + 22` slices: 6 complete top-level slices at mainnet's height
in December 2026 plus up to 22 lower ones, 28 at most until block 29,360,128 (late 2027),
and one more every 1.6 years after that.

**The head has addr1's `HeadRecord` layout (kind 6)** under logs1's identifiers, one update
per block, read with logs1's parameters: `units` counts blocks, `last_block` is `N − 1`,
`first_block` (`S`) may be any block, pending levels go up to 22, and `units` is bounded by
2^32 (spill pages store blocks as u32), not addr1's 2^26 units. addr1's decoder checks
`first_block` and `last_block` against 64-block units and the levels against 16, so it
refuses a logs1 head as it stands; the decoder takes the namespace's `U` and `L_max` (the
slice functions take only `L_max`). A client finds the newest update from the newest
finalized block number `F` its light client gives it (update `n` announces `N0 + n`
blocks), so a miss means only that the importer is behind (address-index.md,
*Identifiers*).

## Identifiers

As for addr1: every SOC identifier is the keccak256 of an ASCII string, `<chain>` the decimal
chain ID and every number decimal.

| Object | Identifier | Payload |
|---|---|---|
| Slice descriptor | `keccak256("eth:<chain>:logs1:slice:<L>:<i>")` | `LogSliceRecord` |
| Bucket | `keccak256("eth:<chain>:logs1:bucket:<L>:<i>:<k>")` | `LogBucketRecord` |
| Head (feed update `n`) | `keccak256(topic ‖ n as u64 BE)`, `topic = keccak256("eth:<chain>:logs1:head")` | `HeadRecord` (kind 6) |
| Origin | `keccak256("eth:<chain>:logs1:origin")` | `HeadRecord`: a copy of head update 0 |
| Spill file | Swarm file (`/bytes`), referenced from a bucket | spill pages |
| Bucket pages | Swarm file (`/bytes`), referenced from a paged bucket | bucket pages |

## Record formats

All records start with `MAGIC ‖ VERSION ‖ kind` (`"E2S"`, `1`); integers are big-endian
unless they are varints (unsigned LEB128, shortest form); encodings are canonical, so two
importers' slices are equal byte for byte (address-index.md, *Record formats*). Proposed
kinds: **31 and 32**; 30 is state1-versions' `ReadyRecord` (designed).

### `LogSliceRecord` (kind 31), 118 bytes

| Field | Type | Meaning |
|---|---|---|
| header | 5 bytes | `"E2S" ‖ 0x01 ‖ 0x1f` |
| `unit_blocks` | u32 | `U` (1) |
| `level` | u8 | `L` |
| `index` | u32 | `i` |
| `first_block` | u64 | `i·2^L`, or `S` for the slice the index's start falls into |
| `last_block` | u64 | `(i+1)·2^L − 1` |
| `last_block_hash` | 32 bytes | hash of `last_block` |
| `bucket_count` | u32 | `B ≥ 1`; all of `0 … B−1` exist |
| `keys` | u32 | distinct keys in the slice |
| `entries` | u64 | entries (key, block) in the slice |
| `logs` | u64 | logs in the slice's blocks |
| `buckets_root` | 32 bytes | Merkle root over `keccak256(bucket payload)`, as addr1's |

`B = max(1, ⌈(sum of key-record bytes) / T⌉)`. `logs` and `entries` are what anyone with the
receipts can recount (*Completeness and absence*).

### `LogBucketRecord` (kind 32)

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

1. **Head.** Read the newest head (cached, or from the origin) for `S`, `N` and the pending
   merges. Clamp `to_block` to `N − 1`; later blocks are *Following the head*. Blocks before
   `S` are reported as **not covered**, never as empty.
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
5. **Verify and filter.** For each candidate block, newest first: its header from blocks1
   (verified, blocks1.md, *Reading a header*), its lean receipts, checked against
   `receiptsRoot` and `logsBloom`, and the filter applied to its logs. Each log comes back
   with what `eth_getLogs` gives: block number and hash, transaction index, log index, and
   the transaction hash, for which the reader also reads the body (or tx1 is extended to
   map a position to a hash; not planned).
6. **Next page** from the cursor (below).

A filter **without any condition** (every log of a range) uses no index: it is step 5 for
every block of the range.

### Bounds

A page is bounded before it is read, so that a hot key over a long range never loads more
than one page at a time:

- **Cursor:** `(block, log index)` of the last log returned, and the `N` the query started
  at, so that the pages of one query stay the same while the head moves (as the `upto`
  parameter proposed for the explorer's address history).
- **Per page:** at most `P` candidate blocks verified (default 16) and at most `M` bytes of
  decoded receipts held (default 16 MiB). `M` is a soft bound: a page always takes at least
  one block, so a single block larger than `M` is held alone, and the hard bound is
  max(`M`, 64 MiB): a block's receipts are one file, and blocks1 refuses one that decodes
  to more (`MAX_DECODED` in `crates/verify/src/blocks1/codec.rs`). The
  `count` of the entries tells the reader how many logs a block will give before it reads
  it.
- **Requests:** at most `C` chunk requests in flight (default 16), paced the way the explorer
  paces its reads (Freedom's read budget), so that a query never floods the Bee node or
  gateway it reads from.
- **Memory:** the buckets (about 2.8 KB each, at most 28 per value), the spill pages of the
  current range (4 KB each), the candidates of the current page and its receipts (at most
  max(`M`, 64 MiB)). Nothing
  else is kept; a client may cache descriptors and verified headers.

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
hit can name, so blocks1 must cover every block logs1 covers. For full history that is
blocks1 from genesis (header records and receipts; bodies are not needed for logs), which
today holds only the explorer's window. Its receipts are the larger part of the bill:
*Sizes*.

## Completeness and absence

A block the index does not name is the importer's claim: "no log in that block carries these
keys". Nothing in Ethereum's headers commits to that set except the lossy `logsBloom`. What
a client can check, from the cheapest to the strongest:

1. **Within a named block: exact.** The receipts root covers every log of the block.
2. **Header blooms: a proof of absence for most blocks, until recently.** A block whose
   `logsBloom` lacks one of a key's three bits has no log with that key. A client can verify
   the headers of a range (blocks1's group files: 64 headers in about 10 chunks, 0.16 chunks
   a block) and check, for every block the index does not name, that its bloom rules the
   filter out; a block whose bloom does not is read in full (its receipts). This is sound
   and trusts no one. *Measured*, the share of blocks whose bloom lets a key through that is
   not there:

   | Block | Bloom bits set | One key passes | Two keys pass (address and topic 0) |
   |---|---|---|---|
   | 4.4 M (October 2017) | 6 % | 0.08 % | 0 |
   | 10 M (January 2020) | 30 % | 3.4 % | 0.16 % |
   | 16 M (December 2022) | 39 % | 7.1 % | 0.8 % |
   | 22 M (March 2025) | 45 % | 12 % | 3.2 % |
   | 26.6 M (today) | 70 % | 40 % | 22 % |

   So a client can prove the absence of a key from a range by reading about 0.2–0.5 chunks
   a block before 2023, about 0.8 in early 2025, and about 4 chunks a block today (0.16 for headers plus 40 % of the
   blocks' 10-chunk receipts; 2.4 for a two-key filter). A day of today's blocks then costs
   about 30,000 chunks for one key, 17,000 for two: affordable for a range the user cares
   about, not for a whole history. It also checks the index: a block that the bloom cannot
   rule out and whose receipts show a match the index did not name is evidence (item 4).
3. **Counts.** A descriptor's `logs` and `entries` can be recounted by anyone with the
   receipts. A count below the chain's is evidence of an omission.
4. **Signed absence.** A bucket is signed by the importer and holds every key of the slice
   that hashes to it. A key it lacks for a block whose receipts show the key is permanent,
   portable evidence: the descriptor, the bucket and one receipts file. That is the fraud
   proof of completeness-proofs.md, *Step 2*, simpler for logs1 than for addr1: no role needs
   a transaction or signature recovery.
5. **Several importers.** logs1 has no optional roles (addr1's `TRACE`), so honest importers
   write the same descriptors and buckets byte for byte, for every slice whose grid start
   `i·2^L` is at or after both importers' starts; a slice whose grid start is before either
   start differs (its `first_block` is that importer's `S`) and is not compared. A client that compares the
   descriptor and the bucket it read across two importers has a complete answer unless both
   omit the same entry.
6. **A public commitment, and validity proofs** (completeness-proofs.md, *Steps 1 and 3*).
   logs1's statement is cheaper to prove than addr1's: the function from receipts to a slice
   needs the receipts trie and the encoding only, no transactions, no `ecrecover`, no
   traces. A proven slice makes the index complete without trusting the importer.
7. **EIP-7745** (a log index root in the header) would make absence provable from
   consensus. It is a draft and is listed as declined for Glamsterdam; not to be planned on.

**Why not a filter or a tree from the publisher.** A per-block or per-range filter the
publisher builds (a larger bloom, an exact key set) is only as trustworthy as the publisher:
it proves absence against the publisher's own data, as a signed bucket already does. The
*indexed Merkle tree* (sorted leaves, each linked to the next key; parked from the Arkiv
review) proves the non-membership of a key with one leaf and a path to a root, and proves
value ranges. logs1 asks only for exact keys, and block ranges are the slices' job, so a
hash bucket with a path to `buckets_root` proves the same non-membership in about the same
bytes (one bucket and about 20 hashes against one leaf and about 30). The root matters once
something the client trusts commits to it (item 6); then a bucket needs its Merkle path,
which logs1 does not store yet (*Open decisions*, 5). The indexed Merkle tree stays parked
for an index that needs value ranges.

## Writing

For each finalized block `N − 1`, in the follower (explorer-follower-plan.md, *One follower,
one order*), after blocks1 has published the block, so that a hit names a block a client can
read:

1. Take the block's logs from the receipts the follower has fetched and checked against the
   header for blocks1: logs1 needs no RPC request of its own.
2. Append the block's entries to the follower's entry log (sort items of `h[0..12] ‖ key ‖
   block ‖ roles ‖ count`, about 50 bytes each), from which every larger slice is built with
   bounded memory (`--sort-memory-mb`), as tx1's are.
3. Build the new slice `(L, (N >> L) − 1)`, or defer it (*Large merges in the background* in
   address-index.md), and upload its buckets, spill and pages files, then its descriptor,
   then the head.

### Following the head

logs1 indexes finalized blocks, about 13–19 minutes behind the tip. For the blocks after its
head a client reads blocks1's tip records (`ethswarm head`, explorer-live.md) and filters
their receipts itself: about 10 chunks a block today, for up to about 100 blocks. That suits
a filter that asks for new logs since its last look; for every query it is about 1,000
chunks. A tip index named by block hash, like addr1's, would cut that to one bucket per
level and value (*Options*, F).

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
- **Long-job rules** (`.claude/agent/long-jobs.md`): resumable from its state after every
  slice, with the sort runs within a slice kept (addr1's checkpoints), in steps of at most 8
  hours that find their next step themselves, never writing a second version of a record.
- **Erigon's own log index.** Erigon 3 keeps inverted indexes of log addresses and topics,
  keyed by transaction number. An exporter could read them, as `erigon-trace-export` reads
  the call-frame index, but the importer must check every block's receipts against its
  header anyway, so it would save little: not planned.

## Postage

As addr1's (*Lifetime*): a lower slice `(L, i)` stays in the cover for `2^L` blocks after it
is written, plus a grace period, here **2 days**: a head is published every block and
clients find the newest one from their light client, so old heads are rarely held long.
Top-level slices and the origin are permanent. Records go to batches by lifetime:

| Records | Lifetime | Batches |
|---|---|---|
| Levels 0–16 and head updates | up to 2^16 blocks (9.1 days) + 2 days | **rolling batches**, once the exception below is in `postage.md`: immutable, depth 20 at most, 14 days at most, bought by the follower's rolling-batch manager on settings the owner approves. Until then: lower batches the owner buys |
| Levels 17–21 | 18 to 291 days + 2 days | lower batches the owner buys, staggered |
| Level 22, origin | permanent | the permanent batch |

A head update is needed only until a newer one is out, plus the grace period, so heads go to
rolling batches as well.

**Rolling batches are a rule change in progress.** The owner signed off on 2026-12-09 an
exception to `postage.md` rule 3 that lets a job's or a follower's rolling-batch manager buy
such batches by itself, on settings the owner approved for it (PR 130, into `main`, not
merged yet; its code is PR 131). Until that exception is in `postage.md`, rule 3 holds: no
batch is bought by anything but the owner, and logs1's lower levels go to lower batches the
owner buys, as addr1's do.

**Rolling batches suffice for the recent part.** *Measured* rates give about 163,000 chunks
a day on levels 0–16 and heads (*Sizes*). A depth-20 batch takes about 130,000 chunks with
its fullest bucket half full and about 370,000 with it full, so the manager buys one every
one to two days. Grouped by lifetime, as addr1's lower batches are, the levels up to 12 (85 %
of the volume, dead within 3 days) go to batches of about 3 days and the rest to batches of
about 11; *Sizes* gives the cost. The exception as signed off allows a purchase every 6
hours, so the rate has room.

## Measurements

*Measured* on 2026-12-09 from the nuc's Erigon (`eth_getBlockByNumber` and
`eth_getBlockReceipts`, one request at a time) with a throwaway script, not an `ethswarm`
command: the logs of every block, the lean receipts (blocks1's encoding) compressed with
`zstd -3` for every fourth block, and the header's `logsBloom`. The slice sizes come from a
model of the encoding above: exact for record and spill bytes, buckets as
`⌈record bytes / 2816⌉`, paged buckets not modelled, one descriptor per slice.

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

Encodings: **E1** block, roles and count (the proposal); **E2** block and roles; **E3** one
entry per log (block, log index, roles). Spill threshold 256 bytes unless marked.

| Slice | Level | Keys / slice | E1 | E2 | E3 | E1, spill at 1024 |
|---|---|---|---|---|---|---|
| 1 block | 0 | 946 | 5.52 | 5.20 | 10.43 | 5.52 |
| 4 | 2 | 3,089 | 3.81 | 3.48 | 8.57 | 3.81 |
| 16 | 4 | 9,894 | 3.06 | 2.73 | 7.84 | 3.06 |
| 64 | 6 | 29,077 | 2.45 | 2.13 | 6.91 | 2.45 |
| 256 | 8 | 86,529 | 2.87 | 2.12 | 6.37 | 1.89 |
| 1,024 | 10 | 272,754 | 2.61 | 2.08 | 5.60 | — |
| 4,096 | 12 | 879,183 | 2.63 | 2.01 | 5.38 | 1.69 |
| 16,384 | 14 | 2,612,210 | 2.37 | 1.83 | 4.90 | 1.70 |

- From 256 blocks on, the 256-byte threshold spills many short records into files of one
  mostly empty chunk each, which is why E1 rises from 64 to 256 blocks; at 1024 bytes it
  does not. Per 1,000 entries, a 16,384-block slice takes 2.53 chunks at 256 and 1.81 at
  1024.
- A 6-byte fingerprint saves about 5 % (2.26 instead of 2.37 at 16,384 blocks, spill at
  256).
- Older eras are as dense per entry: E1 at 1,024 blocks takes 3.0–3.4 chunks per 1,000
  entries at 4.4 M, 10 M, 16 M and 22 M (2.98 at the tip), all at the 256-byte threshold.

### Header blooms

The bloom table under *Completeness and absence*: the mean share of the 2,048 bits set, and
the mean over blocks of `f³` (one absent key passes) and `f⁶` (two absent keys pass), `f`
being the block's share of bits set. It assumes the bits of absent keys fall independently.

## Sizes

At the 1024-byte spill threshold and E1, at today's activity (936 entries a block). Levels
above 14 are taken at 1.65 chunks a block, a little below the 16,384-block slice, since
longer slices are denser; this is an assumption, on the high side for level 22.

| | Chunks | Notes |
|---|---|---|
| **Written per block** | **≈ 28.4** | each level written for every other block (0.5 × 51.5), level 22 once (1.65), the head (1) |
| of which levels 0–16 and heads (rolling batches) | ≈ 22.6 | levels 0–5 alone ≈ 11.6: the price of an update per block |
| of which levels 17–21 (lower batches) | ≈ 4.1 | |
| of which permanent | ≈ 1.65 | stamped once the top slice is written, every 1.6 years |
| **Written per day** (7,200 blocks) | **≈ 205,000** | rolling ≈ 163,000, lower ≈ 30,000, permanent ≈ 12,000 |
| **One copy of the history** (genesis to 26.6 M) | **≈ 14.3 M** | 7.9 billion entries × 1.81 per 1,000; with the 256-byte threshold ≈ 20 M |
| Growth of the copy | ≈ 0.37 M a month | 936 entries a block × 1.81 per 1,000 × 216,000 blocks |
| Lower levels, live | ≈ 3.4 M on average, up to twice that | half of 2^17…2^21 blocks × 1.65 |

**Postage**, at the price of 2026-12-09 (212,020 PLUR per chunk per Gnosis block, 0.098 EUR
per BZZ; 518,400 Gnosis blocks a month, so a slot costs about 1.1 × 10⁻⁵ BZZ a month):

| Batches | Size | Per month |
|---|---|---|
| Permanent | 14.3 M chunks: depth 26 with the fullest bucket at most half full (`stamps plan`), about 2.8 years of growth; depth 25 filled to Bee's effective volume | ≈ 740 BZZ ≈ 72 EUR at depth 26; ≈ 370 BZZ ≈ 36 EUR at depth 25 |
| Lower (levels 17–21) | about 5–7 M slots stamped, with lifetimes matched as addr1's | depth 24 ≈ 185 BZZ ≈ 18 EUR |
| Rolling (levels 0–16, heads) | about 11–32 depth-20 batches of about 3 days and 2–5 of about 11 days a month | ≈ 20–60 BZZ ≈ 2–6 EUR |
| **logs1, total** | | **≈ 580–985 BZZ ≈ 57–96 EUR** |

**The receipts the hits need** (blocks1, *Verifying a hit*) are much larger: about 112 M
chunks of compressed receipts from genesis, plus one header record a block (26.6 M) and the
group files (about 4.5 M), about 143 M chunks: a depth-29 batch, about 5,900 BZZ ≈ 580 EUR
a month at the same price. That is a decision about blocks1's coverage, not logs1's format
(*Open decisions*, 3).

## Latency

In round trips to Swarm, a Bee node's retrieval of one or more chunks in parallel; about
0.3–1 s each through a light node.

| Step | Round trips | Chunks |
|---|---|---|
| Newest head (`F` from the light client) | 1 (0 when the cached head is fresh enough) | 1 |
| Descriptors of the cover's slices in the range | 1 (0 when cached) | up to 28 per query |
| Buckets, every value in parallel | 1 | up to 28 per value |
| Spill file, newest pages first | 2 for a file of up to 128 pages, 3 up to 16,384 (1 for a one-chunk file) | root, intermediate, pages |
| Spill file, a range deep inside it | binary search over pages: about log2(pages) probes, one round trip each up to 128 pages (7), up to two each above, where a probe may need its intermediate chunk first (about 21 for 16,384 pages) | per probe a page, and an intermediate chunk at most once each |
| Verify a candidate block: header record, receipts file | 2–3 | 1 + about 10 at the tip (1–5 before 2023) |
| Header anchor (closed period: period record and proofs entry) | 0–3, once per period, then cached | 4 |

- **First page, cold, newest first:** head 1, descriptors 1, buckets 1, spill 0–3,
  candidate blocks 2–3, header anchors 0–3: about 5–12 round trips, 3–8 s through a light
  node. A range deep inside a long spill file adds its binary search: up to about 30 round
  trips, 10–25 s, for the first page of a range in the middle of a 16,384-page file.
- **Next page:** 2–3 round trips (receipts only, plus spill pages when a page crosses into
  new ones).
- **Data for a one-key lookup over all history:** about 56 chunks (28 descriptors and 28
  buckets, about 80 KB) before the first receipt; then about 11 chunks per candidate block
  at the tip.
- **Proof of absence by bloom sweep** (*Completeness and absence*, 2): about 0.16 chunks a
  block for headers, plus the receipts of the blocks whose bloom passes; 64 headers per
  round trip per group file, all groups in parallel up to `C`.

## Options

| | Option | Chunks | Reads | Verdict |
|---|---|---|---|---|
| A | **Entry:** per block with count (E1, proposed) / without count (E2) / per log (E3) | E2 −6 % (one block) to −23 % (16,384 blocks), E3 about twice E1 | E3 names the log; it saves no read, since the receipts are read anyway | E1; E2 if the count is not wanted for paging and checks |
| B | **Unit:** 1 block (proposed) / 64 blocks with no per-block levels | −12.6 a block written (levels 0–5 and the per-block head) | with 64: no update per block; the client reads up to 63 blocks of receipts (about 640 chunks) to reach the head | 1 block, as asked |
| C | **Skip levels 1–5:** write level 0 per block and level 6 onwards | about −8.8 a block written | up to 63 level-0 slices in a cover, about 29 buckets more per value on average | only if rolling postage matters more than read cost |
| D | **Spill threshold** 256 / 1024 (proposed) | 1024: −28 % permanent | none, if paging stays rare | 1024, after the builder measures paging |
| E | **Fingerprint** 8 / 6 bytes | 6: −5 % | a false candidate in about one lookup in 10^11, costing one receipts file | owner's call (as tx1's open point 2) |
| F | **Tip index** for unfinalized blocks (addr1's design, by block hash) | of the order of addr1's tip estimate, about 40 chunks a block, on short batches | the newest 13–19 minutes cost one bucket per level and value, not 10 chunks per block | later, when a reader needs logs at the head |
| G | **Reuse addr1** for address keys | logs1 keeps only non-address topics: less than half the entries | addr1 has no topic position, is per transaction, and mixes `FROM`, `TO`, `WORD`, `TRACE` into the same records; a filter on an emitter reads all of them | no |
| H | **No index, bloom sweep only** (headers, then receipts where the bloom passes) | none for logs1 | complete and trustless, but about 4 chunks a block today per key: a day ≈ 30,000 chunks | as the completeness check (above), not as the index |
| I | **Index from a later block** (the Merge, or blocks1's window) instead of genesis | from the Merge, about two thirds of the entries: a copy of ≈ 9.5 M chunks instead of 14.3 M | blocks before `S` not covered | depends on decision 3 |

## Open decisions

For the owner. Recommendations first.

1. **Granularity (Option A):** entries per block with roles and count (E1). Recommended.
2. **Per-block updates (Options B, C):** unit of one block with every level, as asked,
   about 11.6 chunks a block on rolling batches for levels 0–5. Recommended.
3. **Coverage:** the index can be built from genesis, but its hits can only be verified
   where blocks1 holds headers and receipts. Choose:
   - (a) logs1 from genesis and blocks1's headers and receipts from genesis (about 143 M
     chunks, ≈ 580 EUR a month, and blocks1's anchor kinds 1 and 2 built);
   - (b) logs1 over the range blocks1 holds (the explorer's window first), extended as
     blocks1 is;
   - (c) logs1 from genesis now, with hits outside blocks1's range shown as **unverified**
     until blocks1 reaches them. Myotis would not show those (its data-sources rule).

   Recommended: (b) now, and (a) as its own decision once the cost of blocks1's history is
   put to you.
4. **Completeness:** ship hits verified per block, the counts, signed absence, and the
   bloom sweep as an opt-in "prove absence for this range" in the reader; commitments and
   validity proofs later (completeness-proofs.md). Recommended.
5. **Bucket paths:** store each slice's bucket hashes as a file (about 32 bytes per bucket,
   under 1 % of the chunks) so that a later on-chain commitment or fraud proof can check a
   bucket against `buckets_root`. Slices are immutable, so adding it later means a new
   namespace. Recommended: store them from the start.
6. **Rolling batches for logs1:** the manager's settings (depth 20, lifetimes of about 3 and
   11 days, label, node, state directory), approved as postage.md rule 3's exception
   requires. Needed before the first live run, not for this document.
7. **Spill threshold (Option D) and fingerprint (Option E):** 1024 bytes and 8 bytes
   recommended, fixed when the builder has measured paging.

## Open points

1. **False candidates** of two-condition filters (per block): measure on typical queries
   (a token's transfers to one address).
2. **Paged buckets at the 1024-byte threshold:** count them with the real builder.
3. **Hot keys:** a key in nearly every block of a long slice (the `Transfer` signature)
   could be a bitmap of blocks instead of entries; not modelled.
4. **The tip index** (Option F) and the follower's order between blocks1, tx1, addr1 and
   logs1 for the same block.
5. **Record kinds** 31 and 32, to be agreed with the other datasets' work.
