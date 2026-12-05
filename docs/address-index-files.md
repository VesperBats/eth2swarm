# Address index: every file and record, on disk and on Swarm

Status: **reference**, describing the code on `main` as of 2026-12-02 (export layout 3). The
design, and the reasons behind it, are in [address-index.md](address-index.md). This file only
says what the bytes are: every record the index publishes on Swarm, the chunks they travel in,
and every file the importer and `addr-upload` keep on disk. Where it and the code disagree, the
code (`src/addr/`, `src/swarm/`) is right and this file is a bug.

## Contents

1. [Where everything lives](#where-everything-lives)
2. [Conventions](#conventions)
3. [On Swarm: chunks](#on-swarm-chunks)
4. [On Swarm: the index's records](#on-swarm-the-indexs-records)
5. [On disk: the export directory](#on-disk-the-export-directory)
6. [On disk: the importer's state and working files](#on-disk-the-importers-state-and-working-files)
7. [On disk: the importer's input (A1TR)](#on-disk-the-importers-input-a1tr)
8. [Disk and Swarm compared](#disk-and-swarm-compared)
9. [A worked example](#a-worked-example)

## Where everything lives

| Place | What | Format | Contract? |
|---|---|---|---|
| Swarm | heads, origin, slice descriptors, buckets: one single-owner chunk (SOC) each | §3.2, §4 | yes: readers depend on it (`addr1` namespace) |
| Swarm | spill files and bucket pages files: content-addressed files | §3.3, §4.6, §4.7 | yes |
| export directory (`addr-import --out`) | `addr1.log` and its bookkeeping files | §5 | yes, between `addr-import`, `addr-upload` and `ethswarm stamps` (which reads the log, `addr1-export.json` and `uploaded.json`), which may be different builds on different machines (versioned: layouts 1–3) |
| state directory (`addr-import --state`) | `addr-import.json`, a lock, and `addr-import-slice.json` while a backfill slice is fetched | §6.1 | between runs of `addr-import`; `ethswarm stamps --state` reads its batches |
| sort directory (`--sort-dir`, default: the state directory) | a lock, and sort runs and a spool while one slice is built | §6.2 | no: the runs and spool are deleted when the slice is done (a backfill slice's checkpointed runs are kept for the next run until its build starts; the next run must use the same sort directory to continue from them, §6.1) |
| trace directory (`addr-import --trace-index`) | A1TR files from `tools/erigon-trace-export` | §7 | yes, between the Go tool and the importer (versioned) |

Nothing on disk is uploaded as a file of its own: `addr-upload` reads the records out of
`addr1.log` and sends each one as what it is on Swarm (§8).

## Conventions

- **Integers** are big-endian, except two: a chunk's `span` is a little-endian u64 (Swarm's
  rule), and a **varint** is unsigned LEB128: 7 bits per byte, the low group first, the high bit
  set on every byte but the last, always in its shortest form.

  | Value | Varint bytes |
  |---|---|
  | 0 … 127 | 1 |
  | 128 … 16,383 | 2 |
  | 16,384 … 2,097,151 | 3 |
  | 2,097,152 … 268,435,455 | 4 |

  Example: 38 is `26`; 200 is `C8 01`.
- **`keccak256`** is Ethereum's Keccak-256 (not SHA3-256). `‖` is byte concatenation.
- **Identifier strings** are ASCII; `<chain>` is the decimal chain ID, all other numbers in them
  are decimal too.
- **Canonical**: the same appearances must give the same bytes in every importer, or slices of
  independent importers cannot be compared (address-index.md, *Verification*). So every field
  has exactly one valid encoding, and readers reject another wherever one record or page shows
  it (§4.9).

## On Swarm: chunks

Swarm stores chunks of at most 4,096 bytes of payload. The index uses both kinds.

### 3.1 Content-addressed chunk (CAC)

| Field | Size | Meaning |
|---|---|---|
| `span` | 8, **little-endian** | bytes of data the chunk covers: its own payload length for a leaf, the bytes of everything below it for an intermediate chunk of a file |
| `payload` | 0 – 4096 | data |

This `span ‖ payload` is the chunk's **wire form**, what `POST /chunks` takes and a retrieval
returns.

**Address:** `keccak256(span ‖ bmt_root(payload))`, where `bmt_root` pads the payload with zeros
to 4,096 bytes, cuts it into 128 segments of 32 bytes, and hashes neighbours pairwise with
keccak256 until one 32-byte root is left (`src/swarm/bmt.rs`). The address does not commit to the
payload's length beyond the span: trailing zeros up to 4,096 bytes hash the same, so a reader
binds the length to the span.

### 3.2 Single-owner chunk (SOC)

| Field | Size | Meaning |
|---|---|---|
| `identifier` | 32 | the record's identifier (§4.1) |
| `signature` | 65 | `r ‖ s ‖ v` |
| `span` | 8, little-endian | the payload's length (≤ 4096) |
| `payload` | 0 – 4096 | the record (§4) |

- **Address:** `keccak256(identifier ‖ owner)`, `owner` being the importer's 20-byte Ethereum
  address. One key's index is therefore separate from every other key's, and a reader that asks
  for an address gets back only the record it asked for.
- **Signature:** EIP-191 personal-sign (`"\x19Ethereum Signed Message:\n32" ‖ digest`) of
  `digest = keccak256(identifier ‖ cac_address(span, payload))`, by the owner's key. Readers
  (Myotis, `ethswarm`) accept `v` as 0/1 or 27/28.
- **Upload:** `POST /soc/{owner hex}/{identifier hex}?sig={signature hex}` with body
  `span ‖ payload` and the header `Swarm-Postage-Batch-Id`.
- Every index SOC fits one chunk: a record that would not (a bucket over 4,096 bytes) is
  **paged** (§4.5) instead.

### 3.3 Files

Spill files (§4.6) and bucket pages files (§4.7) are Swarm files, uploaded with `POST /bytes`
(a spill file over 1 MiB in a layout-3 export or a direct import: chunk by chunk with
`POST /chunks`, the same chunks), **unencrypted and without erasure coding** (`Swarm-Redundancy-Level: 0`; Bee 2.8.3 erasure-codes
`/bytes` otherwise, which changes the reference). That is Bee's default chunker, so the
**reference** (the root chunk's address) can be computed before uploading (`src/swarm/file.rs`),
which is how a bucket can name its spill file:

1. The data is cut into 4,096-byte **leaf** chunks (the last one shorter), each a CAC with
   `span` = its length.
2. Up to 128 leaf addresses (32 bytes each, 4,096 bytes in all) form an **intermediate** chunk,
   whose payload is those addresses in order and whose `span` is the number of data bytes below
   it.
3. Levels are built the same way until one address is left: the reference. A level that ends
   with a single address left over carries that address up unchanged instead of wrapping it in a
   chunk of its own (Bee's "carrier chunk").

A file of up to 4,096 bytes is one chunk; up to 128 × 4,096 = 512 KiB, a root and its leaves; up
to 64 MiB, one more level. Because spill and pages files are made of 4,096-byte pages, **page
`p` is exactly leaf `p`**: a reader fetches one page by walking the tree from the root (one chunk
per level) without reading the rest.

## On Swarm: the index's records

### 4.1 Identifiers

| Record | SOC identifier | Payload | Lifetime |
|---|---|---|---|
| Head update `n` | `keccak256(topic ‖ n)`, `n` as u64 big-endian, `topic = keccak256("eth:<chain>:addr1:head")` | `HeadRecord` | permanent |
| Origin | `keccak256("eth:<chain>:addr1:origin")` | `HeadRecord`, byte for byte head update 0 | permanent |
| Slice descriptor of `(L, i)` | `keccak256("eth:<chain>:addr1:slice:<L>:<i>")` | `SliceRecord` | permanent at `L` = 16, else until the slice leaves the cover (§5.3) |
| Bucket `k` of `(L, i)` | `keccak256("eth:<chain>:addr1:bucket:<L>:<i>:<k>")` | `BucketRecord` | as its slice |
| Spill file | content-addressed (§3.3), named by its reference in a bucket | spill pages | as its slice |
| Bucket pages file | content-addressed, named by a paged bucket | bucket pages | as its slice |

Example: the descriptor of slice (3,0) on mainnet is the SOC whose identifier is
`keccak256("eth:1:addr1:slice:3:0")` and whose address is `keccak256(that ‖ importer)`.

The design sketch of a **tip index** for unfinalized blocks (address-index.md, *Tip index*) adds
identifiers named by block hash. It is not implemented, and nothing in this file covers it.

### 4.2 Common header

Every record (head, slice, bucket) starts with 5 bytes:

| Bytes | Value |
|---|---|
| 3 | `"E2S"` (`45 32 53`) |
| 1 | version, `01` |
| 1 | kind: `04` slice, `05` bucket, `06` head |

Kinds 1–3 are the SOC block store's ([soc-block-store.md](soc-block-store.md)), which shares the
header.

### 4.3 `HeadRecord` (kind 6), 70 + 5·p bytes

| Offset | Field | Size | Meaning |
|---|---|---|---|
| 0 | header | 5 | `E2S 01 06` |
| 5 | `first_block` | 8 | `S · 64`, the first block the index covers (0 from genesis); the same in every update and the origin |
| 13 | `units` | 8 | `N`, complete units, 1 … 2^26 (spill pages store blocks as u32) |
| 21 | `last_block` | 8 | `N · 64 − 1` |
| 29 | `last_block_hash` | 32 | hash of `last_block` |
| 61 | `last_block_timestamp` | 8 | its timestamp, unix seconds |
| 69 | `pending_count` | 1 | `p`, deferred merges |
| 70 | `pending` | 5 · p | each `level (1) ‖ index (4)`, strictly ascending by (first unit of the slice on the grid, level); each ends after unit `S` and at or before unit `N` |

Every update has `units` = `N0 + n` (one update per unit), so `N0` read once from the origin
tells a reader which update `n` holds which `N`. `S < N`.

### 4.4 `SliceRecord` (kind 4), 111 bytes

| Offset | Field | Size | Meaning |
|---|---|---|---|
| 0 | header | 5 | `E2S 01 04` |
| 5 | `unit_blocks` | 4 | 64 |
| 9 | `level` | 1 | `L`, 0 … 16 |
| 10 | `index` | 4 | `i` |
| 14 | `first_block` | 8 | the first block the slice holds: `i · 2^L · 64`, or for the slice an index's start `S` falls into, `max(i · 2^L, S) · 64` |
| 22 | `last_block` | 8 | `(i + 1) · 2^L · 64 − 1` |
| 30 | `last_block_hash` | 32 | hash of `last_block` |
| 62 | `bucket_count` | 4 | `B ≥ 1`; buckets `0 … B−1` all exist |
| 66 | `addresses` | 4 | distinct addresses in the slice |
| 70 | `appearances` | 8 | entries in the slice |
| 78 | `buckets_root` | 32 | Merkle root (keccak256, leaves zero-padded to the next power of two, as `src/accumulator.rs`) over `keccak256(bucket payload)` for `k = 0 … B−1`; for auditors comparing a rebuilt slice, not checkable by a client |
| 110 | `roles` | 1 | the role bits this importer detects (`0xDF` without traces, `0xFF` with) |

`B = max(1, ⌈total bytes of the slice's address records / 2816⌉)`, the records encoded as in
§4.5. Every bucket of a slice and its pages file are decoded relative to this descriptor's
`first_block`, and its spill files are checked against the descriptor's block range (a spill
page counts from its own `first_block`, §4.6), so a bucket is never read without its
descriptor.

### 4.5 `BucketRecord` (kind 5)

An address `A` belongs to bucket `k = (u32(h[0..4]) · B) >> 32` and is recorded by its
**fingerprint** `fp = h[4..12]`, where `h = keccak256(A)` (20 address bytes in), `u32` reads
big-endian and `B` is the slice's `bucket_count`. The address itself is not stored.

**Inline** (the payload, header included, fits 4,096 bytes):

| Offset | Field | Size | Meaning |
|---|---|---|---|
| 0 | header | 5 | `E2S 01 05` |
| 5 | `level` | 1 | `L` |
| 6 | `index` | 4 | `i` |
| 10 | `bucket` | 4 | `k` |
| 14 | `paged` | 1 | `00` |
| 15 | `count` | 4 | address records that follow |
| 19 | records | … | `count` address records, ascending by (fingerprint, address) |

**Paged** (the inline form would exceed 4,096 bytes; 0.01–0.06 % of buckets):

| Offset | Field | Size | Meaning |
|---|---|---|---|
| 0–13 | as inline | 14 | |
| 14 | `paged` | 1 | `01` |
| 15 | `count` | 4 | address records in the pages file |
| 19 | `pages` | 4 | pages in it |
| 23 | `pages_ref` | 32 | reference of the bucket pages file (§4.7) |

The importer orders records by fingerprint and then by the 20 address bytes, which it knows when
it builds the slice; a reader cannot see the second key and reads every record with its
fingerprint.

**Address record:**

| Field | Size | Meaning |
|---|---|---|
| `fp` | 8 | fingerprint |
| `n_spill` | varint | `n << 1 \| spilled`: `n` entries, the low bit 1 when they are in a spill file |
| entries | … | not spilled: `n` entries, ascending by (block, slot) |
| `spill_ref` | 32 | spilled: the spill file's reference |

A record is **spilled** when its entries, encoded inline, would take more than **256 bytes**.

**Entry:** `varint(block_delta) ‖ varint(slot) ‖ roles (1 byte)`.

- `block_delta`: the first entry's block minus the slice's `first_block` (§4.4); every later
  entry's block minus the previous entry's (0 for another slot of the same block).
- `slot`: 0 for the block itself, else the transaction's index + 1.
- `roles`: a non-zero bit set, `01` FROM, `02` TO, `04` EMITTER, `08` TOPIC, `10` WORD,
  `20` TRACE, `40` BLOCK, `80` AUTH. One address at one (block, slot) is one entry with all of
  its roles.

### 4.6 Spill file

A Swarm file (§3.3) of **pages**, page `p` being leaf `p`:

| Field | Size | Meaning |
|---|---|---|
| `count` | 2 | entries in this page |
| `first_block` | 4 | block of the page's first entry |
| entries | … | as in §4.5; the first `block_delta` is relative to this page's `first_block`, so it is `00` |
| padding | to 4,096 | zeros; none in the last page |

Pages are filled greedily (an entry goes into the current page if it fits, else starts the
next), none is empty, and entries run oldest first: the newest are in the last page. The number
of pages is `⌈span / 4096⌉` of the file. A page decodes on its own, so a reader can binary-search
pages by `first_block`.

### 4.7 Bucket pages file

A Swarm file of 4,096-byte pages, each `count (2) ‖ address records`, filled greedily in record
order, zero-padded but the last. Records are encoded exactly as in an inline bucket, relative to
the slice's `first_block`. A reader can binary-search pages by the fingerprint of their first
record; neither `ethswarm` nor Myotis does yet: both read the file whole and check it against
its canonical encoding.

### 4.8 Sizes

| Object | Bytes |
|---|---|
| head | 70 + 5 · pending |
| slice descriptor | 111 |
| bucket | 19 + records, about 2,816 on average, at most 4,096 |
| spill or pages page | 4,096 (the last shorter) |
| address record | 8 + 1 (count, below 64 entries) + the entries inline, or 8 + 1–5 + 32 spilled |
| entry | 3 at least (delta, slot, roles); typically 3–4; up to 8 when a delta needs a 4-byte varint (a record's first entry in a top slice) and a slot of 128 or more needs 2–3 |

### 4.9 What readers reject

Readers decode strictly (Myotis's `myotis-addr1/src/records.rs`, eth2swarm's `layout.rs`): a
wrong header, version or kind; a field out of range (`unit_blocks` ≠ 64, a `first_block` or
`last_block` that does not follow from `(L, i)` and the index's start, more units than 2^26);
varints not in shortest form; entries not ascending, a zero roles byte; records not ascending by
fingerprint; an inline record that should have been spilled, an inline bucket that should have
been paged; non-zero padding; a SOC whose address or signer is not the requested one; a CAC that
does not hash to its address. A chunk that fails a check is never used.

The checks go as far as one record or page shows. Two encodings a writer never produces are
still accepted on `main`: a spilled record whose entries would have fit inline (256 bytes or
less), and a paged bucket whose inline form would have fit 4,096 bytes. Both decode to the
right entries; whether readers should refuse them is open.

## On disk: the export directory

`addr-import --out <dir>` writes the index to a directory instead of a Bee node;
`addr-upload <dir>` sends it through any Bee node later. Everything Swarm will hold is already
final in the directory: SOCs signed, addresses and references computed. Only the postage stamps
come at upload.

### 5.1 Files

| File | Written by | Content |
|---|---|---|
| `addr1-export.json` | `addr-import`, once | `{"format": 3, "chain_id": 1, "owner": "0x…"}`: the layout (§5.5), chain and importer key. A continued export must match chain and owner |
| `addr1.log` | `addr-import`, append only | every record, in upload order (§5.2) |
| `committed` | `addr-import`, atomically | the log length in bytes, decimal ASCII: how far `addr-upload` may read |
| `uploaded.json` | `addr-upload`, atomically | upload progress and batches (§5.4) |
| `addr1.log.lock` | `addr-import` | empty; an exclusive OS lock held while a run writes the log |
| `upload.lock` | `addr-upload` | empty; the same for an upload |
| `addr-import.json`, `addr-import.lock`, `ethswarm-sort/` | `addr-import` | only when `--out` is also the state directory (§6) |

A new export needs an empty directory, or one holding only what an earlier attempt for the same
chain and owner left before its first record (the metadata, an empty log, `committed` = 0, the
locks, and the `ethswarm-sort` directory, whose contents are not checked: it is there, with the
importer's `sort.lock` in it, when `--out` is also the sort directory, §6.2).

### 5.2 `addr1.log`

A sequence of records, no file header:

| Field | Size | Layouts | Meaning |
|---|---|---|---|
| `kind` | 1 | all | `01` FILE, `02` SOC, `03` HEAD, `04` CHUNK (layout 3) |
| `key` | 32 | all | where the record goes on Swarm: a SOC's or chunk's address, a file's reference |
| `life` | 8 | 2, 3 | units the record must still stay retrievable after it was written; `FF…FF` (u64 max) = permanently |
| `len` | 4 | all | bytes of `data` |
| `data` | `len` | all | by kind, below |

The header is 45 bytes in layouts 2 and 3, 37 in layout 1.

| Kind | `key` | `data` | Uploaded as |
|---|---|---|---|
| `01` FILE | the file's reference (§3.3) | the **whole file**: a spill file of up to 1 MiB (up to 256 MiB in an export started in layout 1 or 2), or a bucket pages file (up to 256 MiB; the importer refuses a larger one) | `POST /bytes`, Bee chunks it |
| `02` SOC | the SOC's address | the SOC in wire form, `identifier ‖ signature ‖ span ‖ payload` (§3.2): a bucket or slice descriptor | `POST /soc/…` |
| `03` HEAD | the SOC's address | the same, for a head update or the origin | `POST /soc/…`, as a barrier |
| `04` CHUNK | the chunk's address | one chunk of a spill file over 1 MiB (layout 3 only) in wire form, `span ‖ payload` (§3.1) | `POST /chunks` |

Only a spill file **over 1 MiB** is written chunk by chunk (as it is built, so the builder never
holds it whole): its leaf and intermediate chunks, **the root chunk last**, the root's address
being the reference its bucket names. Every other file is one FILE record.

**Order.** Records come in the order a direct import would upload them:

- a slice's spill files (FILE or CHUNK records) as the records pass makes them, before any of
  its buckets; then its buckets in bucket order, each paged bucket right after its pages file
  (FILE); then its descriptor;
- a head only after every record it makes readers read; the head is a **barrier**:
  `addr-upload` sends the records between two heads in parallel, a head only after all of them;
- a backfill's slices, then head 0, then the origin;
- a deferred merge, built in the background, interleaves record by record with the next units
  and their heads; its descriptor still comes before the head that drops it from `pending`.

**Never pruned.** Offsets in the state and in `uploaded.json` are absolute, so the log only
grows. A run that stops while writing a merge writes the whole merge again on resume: the copies
are identical and cost only disk and a second upload. Splitting the log (rotation) is not
implemented.

### 5.3 `life`

For a record of slice `(L, i)` with `L` < 16, written while the index has `N` units:

```text
dead_at = ((i >> 1) + 1) << (L + 1)       # the unit count at which the slice leaves every cover
life    = max(0, dead_at − N)             # in units of 64 blocks
```

Top-level slices (`L` = 16), heads and the origin are permanent (`FF…FF`). A deferred merge's
lifetime counts from its own end, the first head that can use it. The level-0 slice written
for a deferred merge (the only odd index written below the top level) gets 0: the grace period alone covers it.

`addr-upload` turns units into seconds (`64 × --slot-secs`, default 12 s) plus `--grace-days`
(default 7) and stamps the record with the `--lower-batch` that expires soonest after that, else
with the permanent `--batch` (address-index.md, *Lifetime*). A layout-1 log has no `life` and
uploads everything as permanent.

### 5.4 `committed` and `uploaded.json`

The importer **checkpoints** at every save of its state: it flushes and syncs the log, records
the length in its state (`export_len`, §6.1), and only then writes it to `committed`. A resumed
run truncates the log to its state's length and writes the records of the unfinished unit again,
identically; `committed` is never beyond that length, so the uploader never sees bytes that a
truncation will take away. A copy of a live export takes `committed` first and the log after it.

`uploaded.json`:

```json
{
  "offset": 1824522240,
  "last_head": "0x…",
  "last_head_at": 1824481035,
  "batch": "0x…",
  "batches": ["0x…", "0x…"]
}
```

| Field | Meaning |
|---|---|
| `offset` | every record before this log offset is uploaded |
| `last_head`, `last_head_at` | the last head uploaded and its record's offset, checked against the log on resume |
| `batch` | the permanent batch the upload is tied to; another one needs `--from-start` |
| `batches` | every batch any upload of this directory stamped a record with, permanent and lower, kept across `--from-start`: the batches to top up to keep the index retrievable |

Progress is saved at least every 2,048 records, also between heads. Before a fresh upload sends
anything, it reads the origin from Bee: an index already published under this key with another
origin refuses the export. Every record is checked before it is sent (a FILE against its
reference, a CHUNK against its address, a SOC or HEAD against its address and the export's
owner), and every address Bee returns must equal the record's key.

### 5.5 Layouts

| Layout | Adds | Readers |
|---|---|---|
| 1 | FILE, SOC, HEAD; 37-byte header | everything uploads as permanent; `addr-upload` warns when given lower batches |
| 2 | `life` (45-byte header) | lower batches by lifetime |
| 3 | CHUNK | spill files over 1 MiB streamed; a build that cannot read CHUNK refuses the export up front |

A new export is written in layout 3; a continued export keeps the layout it started in, so an
export started in layout 1 or 2 writes spill files whole and stops at a spill file that would
exceed 256 MiB (`MAX_FILE`, the most a reader fetches).

## On disk: the importer's state and working files

### 6.1 State directory

Every file this section and §5 call atomically written goes through a sibling `<name>.tmp`
(`addr-import.tmp`, `addr1-export.tmp`, `committed.tmp`, `uploaded.tmp`: written, synced,
renamed over the file, the directory synced). A crash between creating and renaming it can
leave one behind; it is safe to delete.

| File | Content |
|---|---|
| `addr-import.json` | the importer's progress (below), written atomically (temporary file, sync, rename, directory sync) |
| `addr-import.lock` | empty; an exclusive OS lock for one run at a time |
| `addr-import-slice.json` | while a backfill slice's blocks are fetched: how far that fetch got (below), written atomically every `--checkpoint-minutes` (default 60, 0: never, though one already there is still continued); removed when the slice's build starts: it covers the fetch only (for a direct Bee upload the build includes the slice's uploads, so a long backfill goes through `--out`) |

`addr-import-slice.json` fields: `version` (the format, 1; another is dropped, so that no
slice mixes runs of two builds), `slice` (`[level, index]`), `next_block` (the first block not
yet in the runs), `first_parent` (the parent of the slice's first block), `last_hash` and
`last_timestamp` (block `next_block - 1`, which the next block must continue), `dir` (the
name of the slice's directory in the sort directory, §6.2: the next run looks for it in its
own sort directory, so it needs the same `--state` and `--sort-dir`) and `runs` (`[name, bytes]` of each run file
in it, all synced before the file is written). A run that continues the backfill with exactly this slice reads
the runs and fetches from `next_block`, and logs "continuing the slice from its checkpoint"; a
checkpoint of another slice, one whose `first_parent` is not the published parent of the
slice, one whose runs are missing or not their recorded length, or one that does not parse is
dropped with a warning, and that slice is fetched from its start. A fresh fetch checks the
published parent at the slice's first block, so no checkpoint this version writes holds a wrong one. A resume whose
first fetched block does not continue the checkpoint's last block (a reorg,
or another chain) drops it too, and that run fails; the next one fetches the slice from its
start. A drop that cannot remove the file or its runs stops the run and names what to delete. Its
runs are looked for in the run's own sort directory only: after a change of `--sort-dir`
those an earlier run left in the old one stay there, to be deleted by hand. Deleting the file (with or without its directory) is always safe: it only spares work.

`addr-import.json` fields:

| Field | Meaning |
|---|---|
| `chain_id`, `owner`, `roles` | what this index is: chain, importer key, detected roles |
| `first_unit` | `S`, fixed by the first run |
| `n0` | units of head update 0; update `n` announces `n0 + n` |
| `units` | units of the last head known to be published |
| `schedule` | `pending`: merges listed in the last head; `built`: those built and uploaded since |
| `unit_hashes` | last block hash of each published unit, as far back as a later slice can start: what that slice must continue or end with |
| `prepared` | `null`, or the next head, saved before it is uploaded (write-ahead); a run that finds it uploads exactly this record again (signatures are deterministic, so the SOC is byte-identical) |
| `export_len` | for an export: the log length at this save (§5.4); `null` for a direct import |
| `backfilling` | a backfill of `n0` units from `first_unit` started and not finished: a run after a failure continues it with exactly these values, after `backfill_progress` (from its first slice without it) |
| `backfill_progress` | during a backfill, from its first saved slice on: `slices` (how many slices of its cover are published, from the first), `last_slice` (the last of them, `[level, index]`), `last_hash` and `last_timestamp` (that slice's last block: the next slice's parent, and head 0's block). Checked on resume against the cover and against `unit_hashes`; for an export the log is committed up to that slice's end, and a resumed run truncates it there. Left out when absent (before the first slice is saved, after the backfill, and in a state from before the field: that backfill starts over once) |
| `trace_source` | `"index"` (A1TR files), `"trace_block"`, or `null` without traces (absent only in a state from before the field); fixed by the first run so that sources are never mixed in one index |
| `batches` | for a direct import (no `--out`): every batch it stamped records with; left out when empty |

### 6.2 Sort directory (temporary)

The sort directory is `<sort-dir>/ethswarm-sort/`. While one slice is built (`src/addr/build.rs`), the builder works in
`<sort-dir>/ethswarm-sort/slice-<L>-<i>-<pid>-<n>/` and removes it when the slice is done. A
backfill slice's directory is kept when the run stops after a checkpoint (`addr-import-slice.json`,
§6.1) and taken over by the next run, until that slice's build starts:

| File | Content |
|---|---|
| `sort.lock` (in `ethswarm-sort/` itself) | empty; an exclusive OS lock taken at the start of every run and kept: one importer per sort directory. At start a run also removes the `slice-…` directories an earlier run left, except the one its slice checkpoint names |
| `run-<k>` | one sorted run: 45-byte items, back to back |
| `merge-<round>-<j>` | the same, merged from up to 128 runs when there are more |
| `records` | the spool: per address, `key (32) ‖ len (4, big-endian) ‖ address record` (§4.5), in hash order |

**Item**, 45 bytes, whose byte order is the sort order:

| Bytes | Field |
|---|---|
| 0–11 | `h[0..12]`, the first 12 bytes of `keccak256(address)`: bucket prefix, then fingerprint |
| 12–31 | the address |
| 32–39 | block, u64 big-endian |
| 40–43 | slot, u32 big-endian |
| 44 | roles |

The spool's `key` is the item's first 32 bytes (`h[0..12] ‖ address`). A slice whose items fit one
sort buffer (`--sort-memory-mb`, default 512) keeps its spool in memory and writes nothing here.
Disk use: 45 bytes per appearance for the runs, up to twice that during a merge round, then the
spool. None of this is a contract: it changes with the code and is never uploaded.

## On disk: the importer's input (A1TR)

`tools/erigon-trace-export` writes the `TRACE` appearances of a block range as
`trace-<first>-<last>.a1tr` files that `addr-import --trace-index <dir>` reads. Their format
(A1TR v2: header, per-block hash and transaction count, 32-byte records of block, transaction
index and address) is documented in that tool's [README](../tools/erigon-trace-export/README.md).

## Disk and Swarm compared

| | In the export (`addr1.log`) | On Swarm |
|---|---|---|
| Bucket, slice descriptor | SOC record: the SOC in wire form, signed | **the same bytes**, one chunk, plus a postage stamp Bee keeps beside it |
| Head, origin | HEAD record, the same | the same, one chunk |
| Pages file; spill file up to 1 MiB (any spill file in layouts 1–2) | **one FILE record: the whole file** | split by Bee into 4 KB leaves and intermediate chunks under the reference the log names |
| Spill file over 1 MiB (layout 3) | CHUNK records: each chunk in wire form, root last | those chunks |
| Lifetime | explicit: `life` per record | implicit: the TTL of the batch the record was stamped with |
| Order | upload order, heads as barriers | none; a head only points at what came before it |
| Addresses | computed locally, the record's `key` | checked: Bee must return the same |
| Not uploaded | `addr1-export.json`, `committed`, `uploaded.json`, locks; the state directory; the sort directory | |

A direct import (no `--out`) sends the same records in the same order straight to Bee; an export
uploaded with `addr-upload` publishes byte for byte the same index. Nothing in the export is a
4 KB file of its own: the log is one file, and only CHUNK records hold a chunk of a file.

## A worked example

Address A appears in a slice starting at block 0 at block 2 slot 1 (FROM, TRACE), block 2
slot 2 (FROM, TOPIC, TRACE) and block 40 slot 1 (TO). Its record, inline:

```text
<fp: 8 bytes = keccak256(A)[4..12]>
06            n_spill: 3 entries << 1 | 0 (not spilled)
02 01 21      block 0 + 2 = 2,  slot 1, roles FROM|TRACE        (01 | 20)
00 02 29      block 2 + 0 = 2,  slot 2, roles FROM|TOPIC|TRACE  (01 | 08 | 20)
26 01 02      block 2 + 38 = 40, slot 1, roles TO               (0x26 = 38)
```

18 bytes (8 + 1 + 3 × 3). In a mainnet slice starting at block 26,000,000, the first delta would count from
that block, so the bytes would be the same for the same offsets.

A bucket holding that record and six others, slice (0,0), bucket 0, starts:

```text
45 32 53 01 05      "E2S", version 1, kind 5 (bucket)
00                  level 0
00 00 00 00         index 0
00 00 00 00         bucket 0
00                  inline
00 00 00 07         7 address records follow, ascending by fingerprint
…                   the records
```

In the export it is one SOC record. The sizes below are illustrative: they assume the seven
records take 177 bytes, so the payload is 19 + 177 = 196 bytes.

```text
02                  kind SOC
<32 bytes>          key: keccak256(identifier ‖ owner)
00 00 00 00 00 00 00 01   life: 1 unit (slice (0,0) leaves the cover at N = 2, written at N = 1)
00 00 01 2D         len: 32 + 65 + 8 + 196 = 301
<identifier 32> <signature 65> <span 8, LE: C4 00 00 00 00 00 00 00> <payload 196>
```

where the identifier is `keccak256("eth:1:addr1:bucket:0:0:0")`. On Swarm the same
`identifier ‖ signature ‖ span ‖ payload` is the chunk at the key's address.
