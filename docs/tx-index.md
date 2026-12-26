# Transaction-hash index `tx1` (design)

Status: **records, slice builder, reader, conformance vectors and publishing through the
follower (`ethswarm follow --datasets tx1`) implemented** (`src/tx/`, 2026-12-04). Milestone M3 of
[explorer-follower-plan.md](explorer-follower-plan.md). Figures are estimates unless a
source says *measured*.

`tx1` answers one question: **in which block, at which position, is the transaction with
hash `t`?** A client reads the answer from Swarm and checks it against the block itself,
which it takes from blocks1 (M2). A positive answer is therefore fully verified; a negative
one is not (*Verification*).

The index is built like the [address index](address-index.md) `addr1`: the same units,
slices, covers, merges, head records, backfill, start at a later block, export and
lifetimes. Only the key and the record inside a bucket differ. This document says what
differs and points to `address-index.md` for the rest, which applies with `addr1` read as
`tx1`.

## What it holds

One **entry** per transaction of every block the index holds: `(t, block, position)`,
where

- `t` is the transaction hash: keccak256 of the transaction's EIP-2718 encoding (for a
  legacy transaction its RLP), the hash `eth_getBlockByNumber` reports;
- `block` is the block number;
- `position` is the transaction's index in the block's body, from 0.

Every transaction of the body counts, whatever its type. Withdrawals, uncles and the
block's beneficiary are not transactions and have no entry. The importer takes the
transactions from a body it verified against the header's `transactionsRoot` (as addr1's
importer does, `fetch_verified_block` in `src/chain.rs`) and hashes them itself; it
does not trust a hash the node reports.

A hash appears once on a valid chain, because a transaction's nonce can be used only once.
The format does not rely on that: two entries with the same hash are two records, and a
client checks every candidate.

## Parameters

Namespace `tx1` fixes these values. A change of any of them is a new namespace.

| Name | Value | Same as addr1 |
|---|---|---|
| `U` (unit length) | 64 blocks | yes |
| `L_max` (top level) | 16 | yes |
| bucket target `T` | 2816 bytes | yes |
| page size, bucket payload limit | 4096 bytes | yes |
| fingerprint | 8 bytes, `t[4..12]` | the length; addr1 takes it from a hash of the address |

There is no spill threshold: a record holds one entry and never spills.

## Slices, covers and heads

As in `address-index.md`, *Slices and covers*, unchanged: slice `(L, i)` covers units
`[i·2^L, (i+1)·2^L)`; the cover of `[0, N)`; one new slice per unit; deferred merges
listed as `pending` in the head; backfill; an index from a later unit `S`; incremental
sync; lifetimes and the split into a permanent and lower batches. The code is the same as
well (`src/addr/slice.rs`: `cover`, `new_slice`, `held`, `expansion`, `resolve`,
`resolve_after`; the schedule in `src/addr/import.rs`).

**The head is addr1's `HeadRecord` (kind 6), byte for byte,** under tx1's identifiers. Its
fields mean the same: `S`, `N`, the hash and timestamp of block `N·U − 1`, and the pending
merges. Each dataset has its own head because its pending list is its own: the follower
publishes addr1 and tx1 for the same unit, but their merges finish at different times.

## Identifiers

As for addr1, every SOC identifier is the keccak256 of an ASCII string, `<chain>` the
decimal chain ID and every number decimal.

| Object | Identifier | Payload |
|---|---|---|
| Slice descriptor | `keccak256("eth:<chain>:tx1:slice:<L>:<i>")` | `TxSliceRecord` |
| Bucket | `keccak256("eth:<chain>:tx1:bucket:<L>:<i>:<k>")` | `TxBucketRecord` |
| Head (feed update `n`) | `keccak256(topic ‖ n as u64 BE)`, `topic = keccak256("eth:<chain>:tx1:head")` | `HeadRecord` (kind 6) |
| Origin | `keccak256("eth:<chain>:tx1:origin")` | `HeadRecord`: a copy of head update 0 |
| Bucket pages | Swarm file (`/bytes`), referenced from a paged bucket | bucket pages |

`N − n` is constant (`N0`, read once from the origin), and a client finds the newest head
as described for addr1 (*Identifiers*, the three ways from a finalized block number, from
the clock, or by probing).

## Record formats

All records start with `MAGIC ‖ VERSION ‖ kind` (`"E2S"`, `1`), integers are big-endian
unless they are varints, and a varint is unsigned LEB128 in its shortest form, as in
`address-index.md`, *Record formats*. Encodings are canonical: the same blocks give
byte-identical records and pages files, so two importers' slices are equal byte for byte.

Record kinds: 1–3 the block store, 4–6 addr1, 7 and 8 addr1's tip index,
**9 and 10 tx1**, 11–15 and 27–29 blocks1 (M2; 27 its tip record, 28 and 29 its header and tip records with codecs), 16–20 `lc1` (M6), 21–26
state1, 30 and 35–37 state1-versions ([state1-versions.md](state1-versions.md), *As
built*), 31 `lc1`'s postage record, 32 and 33 logs1 (designed, [log-index.md](log-index.md)),
34 `lc1`'s fill record ([lc1-postage.md](lc1-postage.md), *Fill records*), 50–52
control1 ([control-index.md](control-index.md)).

### `TxSliceRecord` (kind 9), 106 bytes

| Field | Type | Meaning |
|---|---|---|
| header | 5 bytes | `"E2S" ‖ 0x01 ‖ 0x09` |
| `unit_blocks` | u32 | `U` (64) |
| `level` | u8 | `L` |
| `index` | u32 | `i` |
| `first_block` | u64 | the first block the slice holds: `i·2^L·U`, or `S·U` for the slice the start of an index from unit `S` falls into |
| `last_block` | u64 | `(i+1)·2^L·U − 1` |
| `last_block_hash` | 32 bytes | hash of `last_block` |
| `bucket_count` | u32 | number of buckets `B ≥ 1`; all of `0 … B−1` exist |
| `transactions` | u64 | entries in the slice: the transactions of blocks `first_block … last_block` |
| `buckets_root` | 32 bytes | Merkle root over `keccak256(bucket payload)` for `k = 0 … B−1`, as addr1's |

`B = max(1, ⌈(sum of transaction-record bytes) / T⌉)`. A slice without transactions (a
dev chain, or early mainnet) still has one, empty, bucket.

addr1's `addresses` and `roles` have no counterpart: every entry is its own record, and
there are no roles to detect. So two honest importers always agree on every field.

### `TxBucketRecord` (kind 10)

| Field | Type | Meaning |
|---|---|---|
| header | 5 bytes | `"E2S" ‖ 0x01 ‖ 0x0a` |
| `level` | u8 | `L` |
| `index` | u32 | `i` |
| `bucket` | u32 | `k` |
| `paged` | u8 | 0: the records follow; 1: they are in a pages file |
| `count` | u32 | number of transaction records |
| records | | if not paged: `count` records, in bucket order (below) |
| `pages` | u32 | if paged: number of pages |
| `pages_ref` | 32 bytes | if paged: Swarm reference of the bucket pages file |

The layout is addr1's `BucketRecord` with transaction records in place of address records.

Transaction `t` belongs to bucket `k = (u32(t[0..4]) · B) >> 32` and has fingerprint
`fp = t[4..12]`, `u32` read big-endian.

**The hash is used as it is,** where addr1 hashes the address first. A transaction hash is
already a keccak256 output, so it spreads evenly over the buckets. An address can be chosen
cheaply (a `CREATE2` salt); a transaction hash only by signing and paying for a
transaction that gets included, and paging (below) keeps even a crowded bucket writable.

Transaction record:

| Field | Type | Meaning |
|---|---|---|
| `fp` | 8 bytes | fingerprint |
| `block_delta` | varint | `block − first_block` of the slice (its `TxSliceRecord`'s) |
| `position` | varint | position in the block |

Unlike addr1's entries, the delta is not chained from the previous record: records are in
hash order, not block order.

**Bucket order:** strictly ascending by `(fp, block, position)`. No two records are equal,
because a block has one transaction at each position, so a decoder checks the order in full.
Records with the same fingerprint are adjacent, and a client takes all of them as candidates.

**Size.** A record is 10 to 14 bytes: 8 for `fp`, 1–4 for the delta (up to 64 blocks at
level 0, 4,194,304 at level 16) and 1–2 for the position. A bucket of `T` bytes holds about
230 to 280 records.

**Paged buckets** as in addr1: a bucket whose inline payload, header included, would exceed
4096 bytes is stored paged. Its SOC holds the header, `count`, `pages` and `pages_ref`; the
records go to a pages file of 4096-byte pages, `count (u16) ‖ records`, filled greedily in
bucket order, zero-padded except the last; page `p` is the `p`-th data chunk of the file,
uploaded with Bee's default chunker, unencrypted, redundancy level 0. A client
binary-searches the pages by the fingerprint of their first record. The records of one
fingerprint can cross a page boundary: they start on the last page whose first fingerprint
is below `fp` (or on page 0) and go on into every following page whose first fingerprint
is `fp`, so a reader reads that run of pages, not just the last page whose first
fingerprint is at most `fp`. Paging is rare by chance
and needs about 340 included transactions whose hashes share `t[0..4]` to force; it keeps
every bucket SOC one chunk. A reader of a whole pages file checks that there are `count`
records, that they would not have fit inline, and that the file is exactly what greedy
paging of them gives.

## Client lookup

For hash `t`:

1. Read the head (from the cached head or the origin) → `S`, `N` and the pending merges.
2. Compute the cover of `[0, N)`, expand the pending slices (`resolve`), and keep the slices
   that end after unit `S`. Blocks before `S·U` are **not covered**.
3. Fetch every slice's `TxSliceRecord` (immutable, cached forever) in parallel; compute `k`
   from each slice's `B` and fetch those buckets in parallel. Two round trips for a cold
   lookup, one with the descriptors cached.
4. In each bucket collect the records whose fingerprint is `fp` (for a paged bucket,
   binary-search its pages). Each is a candidate `(first_block + block_delta, position)`.
5. Verify the candidates, newest first, against blocks1 (*Verification*). The first that
   verifies is the answer; a candidate that does not is dropped.

A lookup reads one bucket per slice of the cover: about 10 for the explorer's week, up to
`(N >> 16) + 16` for an index from genesis, plus `L + 1` per pending merge of level `L`.
Fetching them all at once keeps a lookup at two round trips; a client that expects a recent
transaction may read the newest slices first and stop at the first verified hit.

An index from genesis and the explorer's week answer the same way; only `S` differs.

## Verification

- **A hit is verified completely.** The candidate names a block and a position. The client
  takes that block's header from blocks1, verified against its trust anchor (M2), and the
  transaction at that position, proven against the header's `transactionsRoot` (from the
  whole body, or with the proof blocks1 provides for one transaction). It accepts the
  candidate if keccak256 of that transaction's encoding is `t` and the block lies in the
  slice that named it. A wrong record, a fingerprint collision or a forged bucket can only
  make a lookup fail, never make it return a wrong block.
- **A miss is not proven.** As for addr1, a bucket is signed by the importer but nothing the
  client trusts commits to the set of transaction hashes, so an importer can leave one out.
  What helps:
  - *Reproducibility and comparison.* tx1 slices have no roles, so every honest importer
    writes the same descriptor, and the same buckets byte for byte. A client compares the
    descriptor (`bucket_count`, `transactions`, `buckets_root`) and the bucket it read across
    importers, as described for addr1.
  - *Counts.* `transactions` must equal the number of transactions in the slice's blocks,
    which anyone with the bodies can check; a lower count is evidence of an omission.
  - The block's `transactionsRoot` commits to the block's transactions, so once a client
    knows the block, completeness within it is proven. What is unproven is only "no other
    block holds `t`".
- **An index from a later block claims nothing before it,** exactly as addr1's.

## Building and publishing

- **One slice per unit,** written when the unit is complete and finalized: buckets and the
  pages files they name first, the `TxSliceRecord` after them, the head last. Deferred
  merges, backfill and the state file with records written ahead are addr1's
  (`address-index.md`, *Slices and covers*; the follower's *Resume*).
- **In the follower** (M1), tx1 is published per unit after blocks1 has the unit's blocks
  and before addr1, so a hit always names a block a client can already fetch. Like addr1 it
  appears up to one unit, about 13 minutes, after blocks1. One exception: a window whose
  `--from` lies inside a unit. tx1 starts at that unit (`S·U`) and fetches its blocks before
  `--from` itself, while blocks1 starts at `--from`. So for up to 63 blocks a hit names a
  block blocks1 does not hold, and a reader that drops it sees a miss. The plan's windows
  start on a unit boundary, where the two starts agree; addr1's backfill behaves the same.
- **Bounded memory.** `tx-slice` builds a slice from the blocks. The follower keeps the
  entries of every block it took in an append-only log in its work directory and builds
  units and merges from that log, without fetching blocks again; the log takes 44 bytes per
  entry from the index's first unit on and is not pruned (about 0.6 GB for the explorer's
  week on mainnet). Each entry
  becomes a 44-byte sort item `t ‖ block (u64) ‖ position (u32)`; full sort buffers go to
  disk as runs (`--sort-memory-mb`, `--sort-dir`), and one pass over their merge writes the
  buckets in order, since `(t[0..4]·B) >> 32` never decreases along it. Each bucket is put
  in bucket order in memory before it is written. `B` needs the total record size first: the builder sums it while the
  items come in (a record's size follows from its own entry alone), so tx1 needs no spool.
  Memory is the sort buffer, one bucket and 32 bytes per bucket; disk 44 bytes per entry of
  the slice. A level-9 slice of the explorer week (32,768 blocks, about 9 M transactions)
  needs about 400 MB of runs.
- **Export.** `--out <dir>` writes the same records to an export log, as addr1's does, and
  the generalized `addr-upload` sends it.

## Sizes

A mainnet unit has about 18,000 transactions (*measured*, below):

| | Per unit | Per block | Source |
|---|---|---|---|
| level-0 slice | about 197 KB of records: 70 buckets, a descriptor | 1.11 chunks | measured |
| written over all levels | about 10 slices' worth (levels 0–15 half the time, 16 once) | about 8–12 chunks | addr1's rule, *Writing: one slice per unit* |
| kept | the cover only: one copy of every entry | about 1.2 chunks | 12–14 bytes per record at the higher levels |

For the explorer's week (50,400 blocks, 787 units, no merge above level 9): about 0.4–0.6 M
chunks written and about 0.06 M kept, within the plan's estimate (0.8 M and 0.1 M). M9's
measurements replace these figures (M0 measured none for tx1: see the "Not measured" list
in [explorer-m0.md](explorer-m0.md)).

**Measured** with `ethswarm tx-slice` against geth, 2026-12-03 (every transaction read back
from the slice):

| Slice | Blocks | Transactions | Buckets (paged) | Largest bucket | Bytes per transaction | Chunks per block |
|---|---|---|---|---|---|---|
| (0, 414820) | 26,548,480–26,548,543 | 18,476 | 70 (0) | 3,301 | 10.64 | 1.11 |
| (2, 103704) | 26,548,224–26,548,479 | 71,622 | 281 (0) | 3,307 | 11.11 | 1.10 |

## Conformance vectors

`testdata/tx1-reader-vectors.txt` gives independent readers (the wasm verifier of M7
among them) slices built by the builder at the edges of the format: an empty slice, a
bucket of exactly 4096 bytes inline and one of 4097 paged, a pages file of several pages
with a page filled to its last byte and one fingerprint across its boundary, two hashes
sharing a fingerprint, a hash appearing twice, a slice of an index that starts inside it, and a slice at mainnet height with deltas
of three and four bytes. For each it lists every bucket, every hash's records as read back
from those bytes, and a hash the slice does not hold. A test fails when the builder's
output changes, so a format change shows up as a diff of that file.

## Open points

1. **Record kinds** 9 and 10, as agreed with the blocks1 (M2) and `lc1` (M6) work: 7 and 8
   are addr1's tip-index records.
2. **Fingerprint length.** 8 bytes mirrors addr1. Six would do for a lookup that verifies
   every candidate (a false candidate in about one lookup in 10^11, at 250 records a
   bucket and 10 slices) and save about 18 % of the chunks; addr1's reasoning about chosen collisions does not
   apply, since a collision only costs the colliding transaction's own lookups an extra
   candidate. Kept at 8 unless the owner prefers the saving.
3. **Head following** (M10) adds tip records named by block hash, as addr1's *Tip index*
   does; not part of this spec.
