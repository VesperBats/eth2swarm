# state1: the account trie on Swarm (spec, base only)

Status (2026-12-09): **built** on 2026-12-05: the dump, the builder, the upload and `state-get account` are
in the tool, and the end-to-end test publishes the flat cut on bee-factory. On mainnet
the whole base at block 26,651,700 is published, with storage and code (2026-12-22;
[mainnet-run.md](mainnet-run.md)); from 2026-12-07 to 21 it was nibble 0 of the base at
block 26,573,507. Part 1 of milestone M5 of the
[explorer plan](explorer-follower-plan.md), option C of
[explorer-state-options.md](explorer-state-options.md) (owner's choice, 2026-12-05): the
account trie at one finalized block, with no slices, no storage tries and no contract code.
It fixes the byte formats and identifiers of the base that
[state-on-swarm.md](state-on-swarm.md) designs, for the account trie only. Slices, storage
and code are later sections of this file; their identifiers are reserved below so that the
week's dataset is a valid state1 dataset with an empty cover.

A reader that holds a verified header of block `S` proves any account at `S`, or its
absence, against the header's state root, trusting nothing but its light client and the
publisher's owner address. It fetches the origin record, the head record, three crown
records, one path record and one bucket record: two round trips after the header, and one
more per split level (*Split buckets*).

## The cut

`state-on-swarm.md`, *Cutting the trie*, with mainnet's parameters (the **mainnet cut**). A key is
`keccak256(address)`, 64 nibbles; a node's depth is the number of nibbles on its path.

| Tier | Record | Holds |
|---|---|---|
| Crown | 3 `CrownRecord`s | the hashes of all 256 nodes at depth 2 |
| Path | one `PathRecord` per 5-nibble prefix, 2^20 | the child references of the 4 branch nodes at depths 2, 3, 4 and 5 on that path |
| Bucket | one `BucketRecord` per 23-bit prefix, 2^23 | every account whose key starts with the prefix: the subtrees of two neighbouring depth-6 nodes |
| Node | `NodeRecord`s below a split bucket only | a trie node, or the accounts below it |

**The structural requirement** (mainnet cut). The root, and every non-empty child slot at
depths 1 to 5 on any path, must hold a branch node: then the nodes above the buckets are fixed by position and need no
paths of their own. On mainnet every node down to depth 5 is a full branch node (*measured*
on 499 paths, state-on-swarm.md, *Numbers*). The builder checks it for the whole trie and
refuses a state that breaks it.

**Empty slots.** The format still allows an empty slot at depths 1 to 6, so that the
requirement is about node kinds only. Below an empty slot every group is all zero bytes and
every bucket is the leaf form with no accounts; those records are written all the same, so
a reader never asks for one that does not exist. A reader that meets an all-zero group puts
an empty reference into the slot above it instead of hashing a branch node (a branch node
has at least two children).

**The flat cut,** for small chains such as bee-factory's Anvil, where the root's children
are leaves: `bucket_bits = 0`, no crown and no path records, and one bucket record for the
whole trie. Its leaf form holds every account; its split form holds the root node, and
node records hold the rest (*Split buckets*). It has no structural requirement: any trie,
an empty one included, fits it. The head record names the cut, and a reader accepts
exactly these two. The mainnet-cut builder refuses an empty trie. Account-trie nodes are never shorter than
32 bytes, so no child is embedded in its parent: a reference is always a 32-byte hash. A
reader refuses an embedded reference.

**The 23-bit bucket.** The bucket prefix `b` is the key's first 23 bits: five nibbles and
the top three bits `t = b mod 8` of the sixth. So a bucket covers the two depth-6 nodes
whose sixth nibble is `2t` and `2t + 1`. On mainnet it holds about 53 accounts, about
2.5 KB, and a record takes about 80.

## Identifiers

As in blocks1 and addr1, a SOC identifier is the keccak256 of an ASCII string, `<chain>` is
the decimal chain ID and every number is decimal. The SOC address is
`keccak256(identifier ‖ owner)`; a reader checks the SOC signature against the owner it was
given. `<S>` is the base block's number.

| Object | Identifier | Payload |
|---|---|---|
| Origin | `keccak256("eth:<chain>:state1:origin")` | `OriginRecord` (kind 21) |
| Head of block `h` | `keccak256("eth:<chain>:state1:head:<h>")`, `<h>` the block hash as `0x` and 64 lower-case hex digits | `HeadRecord` (kind 22) |
| Crown part `j`, `j` from 0 to 2 | `keccak256("eth:<chain>:state1:<S>:crown:<j>")` | `CrownRecord` (kind 23) |
| Path of 20-bit prefix `p` | `keccak256("eth:<chain>:state1:<S>:path:<p>")` | `PathRecord` (kind 24) |
| Bucket of 23-bit prefix `b` | `keccak256("eth:<chain>:state1:<S>:bucket:<b>")` | `BucketRecord` (kind 25) |
| Node at nibble path `P` | `keccak256("eth:<chain>:state1:<S>:node:<P>")`, `<P>` the nibbles as lower-case hex digits, 1 to 64 of them | `NodeRecord` (kind 26) |

Reserved for later sections, not written by the base: `eth:<chain>:state1:slice:…`,
`eth:<chain>:state1:<S>:storage:…` and `eth:<chain>:state1:code:…`.

Record kinds 21 to 26 belong to state1, and 30 and 35 to 37 to its versions
([state1-versions.md](state1-versions.md), *As built*) (block store 1–3, addr1 4–8, tx1
9–10, blocks1 11–15 and 27–29, `lc1` 16–20, 31 and 34, logs1 32–33).

As with the other datasets, one owner key publishes one state1 dataset per chain. A new
dataset takes a new key.

## Record formats

All records start with `"E2S" ‖ 0x01 ‖ kind` and use the block store's encoder
(`src/layout.rs`): big-endian integers, a hash as 32 bytes, a byte string as a u16 length
and the bytes. A record is at most 4,096 bytes, the SOC payload. Decoders refuse trailing
bytes, unknown versions and forms, and values out of range.

An **empty reference** (an empty child slot) is written as 32 zero bytes. No node hashes to
zero, so the value is unambiguous.

### `OriginRecord` (kind 21)

| Field | Type | Meaning |
|---|---|---|
| `block` | u64 | `S`, the block of the dataset's base |
| `block_hash` | 32 bytes | its hash |

The fixed week has one base and no slices, so the origin names the one block a reader can
read state at. Written last, as a record after everything else (*Publishing*), so a reader that finds it
may rely on the rest having been written (on a node that holds a part of the base, the rest
of that part only: *A part of the base*).

### `HeadRecord` (kind 22)

| Field | Type | Meaning |
|---|---|---|
| `block` | u64 | the block this head describes |
| `generation_start` | u64 | `S`, the base block, a multiple of `2^generation_bits` |
| `generation_bits` | u8 | the generation length as a power of two: 16 or 20 for a base on state1's grid, 0 for a one-off base at any block (the explorer week's, owner's decision 2026-12-05, and a test's) |
| `bucket_bits` | u8 | 23 for the mainnet cut, 0 for the flat cut |
| `crown_depth` | u8 | 2 for the mainnet cut, 0 for the flat cut |
| `path_depth` | u8 | 5 for the mainnet cut (the path record ends at the children of the depth-5 node), 0 for the flat cut |
| `cover` | u16 | the number of slices that follow: 0 in this version |

A reader refuses a head whose `block` or `generation_start` is not the origin's `block`,
whose `generation_bits` is not 0, 16 or 20, whose `generation_start` is not a multiple of
`2^generation_bits`, whose three depths are
neither (23, 2, 5) nor (0, 0, 0), or whose `cover` is not 0. The slice entries that follow a non-zero `cover` are specified with the
slices.

For the week, `block = generation_start = S`: the head of the base block itself.

### `CrownRecord` (kind 23)

| Field | Type | Meaning |
|---|---|---|
| `part` | u8 | `j`: depth-1 nibbles `6j` to `min(6j + 5, 15)` |
| `refs` | 96 or 64 hashes | the references of the depth-2 nodes below those depth-1 nibbles, in key order: 16 per depth-1 nibble |

Parts 0 and 1 hold 6 depth-1 nibbles (3,072 bytes of hashes), part 2 holds 4. The count
follows from `part`, so it is not written.

### `PathRecord` (kind 24)

| Field | Type | Meaning |
|---|---|---|
| `prefix` | u32 | `p`, the key's first 20 bits; the top 12 bits are zero |
| `groups` | 4 × 16 hashes | the child references of the branch nodes at `p[0..2]`, `p[0..3]`, `p[0..4]` and `p[0..5]`, each in nibble order |

2,048 bytes of hashes. The record repeats the upper groups of its neighbours, about 1 M
half-full chunks, so that a read needs one path record instead of three.

### `BucketRecord` (kind 25)

| Field | Type | Meaning |
|---|---|---|
| `prefix` | u32 | `b`, the key's first 23 bits, the top 9 bits zero; 0 for the flat cut |
| `form` | u8 | 0 leaves, 1 split |
| then, for form 0: `count` | u16 | the number of accounts |
| `accounts` | `count` × entry | sorted by key, strictly ascending |
| or, for form 1: `nodes` | bytes, 2 or 1 times | the RLP of the nodes at the bucket's top (*Split buckets*): the depth-6 nodes with sixth nibble `2t` and `2t + 1` in the mainnet cut, the root in the flat cut; empty for an empty slot |

An entry is `key` (32 bytes, the full key hash) and `account` (a u8 length and the
account in **snap's slim encoding**: the RLP list `[nonce, balance, storageRoot,
codeHash]` with an empty string in place of the empty-trie root and of the empty code
hash). A reader refuses an entry whose key does not start with `b`, a full-form
`storageRoot` or `codeHash` equal to the empty value (the encoding is canonical), and
keys out of order.

The leaf form is used when the record fits in 4,096 bytes, the split form otherwise.

### `NodeRecord` (kind 26)

| Field | Type | Meaning |
|---|---|---|
| `path` | bytes | the nibble path `P`, one nibble a byte, 1 to 64 of them |
| `form` | u8 | 0 leaves, 1 node |
| then, for form 0: `count`, `accounts` | | as in `BucketRecord`: every account whose key starts with `P` |
| or, for form 1: `node` | bytes | the RLP of the trie node at `P` |

## Split buckets

A bucket whose accounts do not fit one record is split. This refines state-on-swarm.md's
rule (hash groups in the chunk, sub-buckets with a longer prefix): a split record holds the
trie nodes themselves, and the records below follow the trie's own paths, extension nodes
included, so the rule needs no assumption about the trie's shape below the cut. As there,
the reader pays one fetch per extra level and never asks for a record that may not exist,
because every split names its children.

- The `BucketRecord` holds the RLP of the nodes at its top: two depth-6 nodes, each at most
  532 bytes, in the mainnet cut; the root in the flat cut.
- Below a node held in a record, every child is a `NodeRecord` at the child's path: for a
  branch node, the path plus the child's nibble, for each non-empty slot; for an extension
  node with nibbles `K`, the path plus `K`. A leaf node needs no child: it is the account.
- A `NodeRecord` takes the leaf form when the accounts below its path fit, the node form
  otherwise.

A reader verifies a node by hashing its RLP and comparing it with the reference its parent
holds, and the accounts of a leaf-form record by rebuilding the node at the record's path
from them. A ground prefix (state-on-swarm.md, *Cutting the trie*) costs the reader one
record per extra level, and each level costs the attacker 16 times the effort of the one above.

**Mainnet today.** About 53 accounts in a bucket and room for about 80 in a record: for an
even spread of key hashes about 0.02 % of the buckets overflow, some 1,800 of 8.4 M, more
where contracts with long slim accounts cluster. The builder reports how many it split.

## Reading an account

A reader that holds the publisher's owner address and a verified header for every block it
reads (blocks1 and `lc1`):

1. **Origin.** Fetch the origin record: `S` and its hash. Verify header `S` (blocks1,
   *Reading a header*), and check that its hash is the origin's. The state root `R` comes
   from that header.
2. **Head.** Fetch the head record for `S`'s hash and check it (*`HeadRecord`*).
3. **One wave.** With `k = keccak256(address)`: the three crown records (cached for the
   dataset's life), the path record of `k`'s first 20 bits and the bucket record of its
   first 23 bits (the flat cut: the one bucket record only). Each must decode, carry the
   prefix or part it was asked for, and come from the owner.
4. **Below a split,** walk `k`'s path from the bucket's top node on it (one of the two
   depth-6 nodes, or the root in the flat cut) through the node records. Each node record
   must carry the path it was asked for. Stop at a leaf-form record (every key in it must
   start with its path), at a leaf node, at an empty slot on `k`'s path, or at an extension
   node whose nibbles differ from `k`'s next ones; the bucket's top node is subject to the
   same stops. Records exist only for the paths their parents name, so the reader asks for
   no other.
5. **Rebuild.**
   - From the accounts of the leaf form, rebuild the node at its path (for a bucket, the
     two depth-6 nodes it covers, or the root in the flat cut; for a node record, the node
     at the record's path), as the trie builds it: keys relative to the path, the
     full account RLP `[nonce, balance, storageRoot, codeHash]` as each leaf's value.
     A subtree with no account is an empty reference.
   - Below a split, go back up the walk: put each rebuilt reference into its slot in the
     node above, hash that node's RLP, and continue to the bucket's top node. Each node's
     RLP is the one its record holds, except for the one slot on `k`'s path, so the
     rebuilt reference must reproduce the hash the parent holds there (it is compared, as
     the parent is fixed by its own parent's reference).
   - Put each rebuilt reference into its slot in the group above, hash that branch node,
     and continue up the path record's four groups and through the crown: the depth-2 hash
     goes into its crown slot, the 16 depth-1 nodes are hashed from the crown, and the root
     from them.
   - In the flat cut, an empty trie rebuilds to the empty reference, which at the root
     means the empty-trie root `keccak256(0x80)` (`0x56e8…b421`).
   - The result must equal `R`. Otherwise the read fails and nothing is returned.
   - The order of 4 and 5 is free where the result is the same. The reader in
     `crates/verify` rebuilds from the bucket's top nodes up and checks `R` before it walks
     below a split, since those references do not depend on the walk. Each node record is
     then compared with a reference its proved parent holds, so a refused node record is
     the wrong one, and a wrong path, bucket or crown record is found at the bucket (the
     step API, `state1::step`, builds its refusals on this).
6. **Answer.** The account if `k` is among the leaves (or is a leaf node's key), else its
   absence: the rebuilt root commits to every account below the path, so absence is proven
   like presence. An empty slot on `k`'s path, or an extension or leaf node whose nibbles
   leave `k`'s path, proves absence once the levels above it are verified.

From the bucket up, the reader substitutes what it computed at every level rather than
comparing level by level: any record that is wrong anywhere changes the root. Below a split
it compares, because a node record carries its node's RLP whole.

Caching: the crown, path and bucket records of a base never change, so a reader keeps them
for the dataset's life.

## Publishing

The base is built from a complete flat dump of the account trie at `S`, in key order
(part 4 of M5). For mainnet the dump was first `geth snapshot dump` on zbox's geth, stopped
at `S` (owner's decision, 2026-12-05; explorer-state-options.md, *The flat-state source*).
Since 2026-12-09 no node that feeds Swarm may be stopped (owner's rule), so the dump is
`state1-dump-erigon` on the nuc's Erigon archive node, which keeps running
(issue 52, part 4):

- **Only paged requests.** `debug_accountRange` in pages of 8,192 accounts with storage and
  code left out; `debug_storageRangeAt` in pages of 8,192 slots, at the state before block
  `S + 1`'s first transaction, except for the two system contracts a block's start writes
  (EIP-4788, EIP-2935), whose slots there already hold `S + 1`'s writes: theirs are read
  after `S`'s last transaction; `eth_getCode` once per new code hash, checked against it. A
  single request with a contract's whole storage inline (XEN) made that Erigon grow to
  48 GB and be OOM-killed on 2026-12-09.
- **Storage roots rebuilt.** With the storage left out, Erigon reports every storage root
  as zero, so each contract's root is rebuilt from its slots, sorted by hashed key (on disk
  past 4 Mi slots), with the streamed root of `ethswarm_verify::state1::trie`, in memory
  bounded by the trie's depth. Storage is read for every account with code, and every
  account without code is asked for one slot (32 requests in flight): mainnet has accounts
  with storage and no code (created before EIP-161, a constructor that returned no code, an
  EIP-7702 delegation cleared), 25 in a sample of 2.75 M accounts.
- **Beside the account dump**, the work directory keeps `storage.bin` (per contract its key,
  slot count and slots in key order) and `code.bin` (per new code hash its code) for the
  storage tries and code of a later base.
- **Resumes by design** (the checks below; that it meets `.claude/agent/long-jobs.md` is
  the owner's to sign off). Checkpointed after every page, files cut back to the
  checkpoint on a resume, which reads that page again; a run stops after `--hours` (at most
  8, the default) and the next goes on. The work state names the tool's version and the
  block's hash: a resume by a binary that reads pages otherwise, or on a node whose block
  `S` changed, is refused. When every account is listed, the next run sorts them by key
  into the dump file `state1-build` reads: a step of its own. A finished dump whose dump
  file is missing or cut is sorted again; an `--out` that holds another dump, or whose
  state cannot be read, is refused, not overwritten.
- **Memory and disk.** Listing: under 1 GB. Sorting: runs of 4 Mi accounts (570 MB). For
  mainnet's about 440 M accounts, `accounts.unsorted`, its runs and `accounts.sorted` are
  60 GB each, up to 180 GB at once, beside `storage.bin` and `code.bin`.
- **Checked on 2026-12-09** on mainnet block 26,592,312: a ten-minute step listed 16,384
  accounts, 933 contracts with 77 M slots and 1,495 codes (130 k slots/s, under 1 GB of
  memory), and all 1,911 checked accounts (every contract, every 50th other) matched
  zbox's geth's `eth_getProof`: balance, nonce, code hash and storage root. On block
  26,592,444, samples started below each of the four system contracts (EIP-4788, 2935,
  7002, 7251) matched in all 3,912 accounts checked, the four included. On block
  26,593,948, with accounts without code probed, a sample from `0x80…` listed 2.75 M
  accounts in 144 s (19 k a second), found 25 accounts with storage and no code, and all
  of them matched. On block 26,593,963, samples started at the accounts a block boundary
  changes (the fee recipient, a withdrawal's recipient, the last transaction's sender and
  recipient of `S`, the same of `S + 1`'s first) matched in all 5,614 accounts checked.
  It has to run on the nuc: through the nuc's uplink a page takes 30 times longer.
- **Resume checked on 2026-12-09** on the nuc, block 26,593,988, each stop a `kill -9`:
  - *Listing*, stopped 45 s into the first page's large contracts, with 3 runs spilled to
    disk and 8,192 accounts checkpointed: the resume removed the spill, cut the files back
    and read that page again (the most a stop redoes: one page, at worst the 16,384
    accounts and 77 M slots of the address space's first pages, about 10 minutes). Its
    `accounts.unsorted`, `storage.bin` (3.8 GB) and `code.bin` were byte for byte the
    uninterrupted run's.
  - *Sort*, of a 3.39 M-account sample (50 accounts with storage and no code), stopped
    with 8 MB of the 171 MB dump file written: its state said not done, the resume sorted
    again, and the file was the uninterrupted one's. A stop between the dump file's state
    and the work state's `done`, made by hand, sorted again into the same file. The
    sort's time for mainnet's 440 M accounts is not measured yet; the full dump's sort
    step will give it.
  - These stops ran on e04e137's binary; e04e137 and 6ad1fa2 then changed the `--out`
    refusals and the finished path, which the unit tests
    `the_sort_writes_the_dump_in_key_order_and_again_after_a_stop` and
    `another_dump_in_out_is_refused` now run (the cut dump file, the stop between the two
    `done`s, and each refusal). The listing's resume has no unit test yet (issue 135).
- **The whole state is not checked yet.** The samples above compare a few thousand
  accounts each with geth; only `state1-build` rebuilding header `S`'s state root from a
  complete dump shows that the listing reaches the last address, that no account is
  missing between pages and that every storage root is right. The first full dump (block
  26,476,544, the start of the 2^18 generation) runs on the nuc as the user unit
  `e2s-mainnet-state1-dump` (`scripts/mainnet/state1-dump-erigon.sh`; docs/mainnet-run.md,
  *What runs*). Its block, counts and the times of the listing and the sort go here once
  it has passed the build. It runs beside the follower, two heavy clients on the nuc's
  Erigon, against runbook.md's step 0 (written for 32 GB; the nuc has 62 GB now): Erigon
  stayed within 15 s of the head, and the dump's unit is memory-limited.

The builder:

1. Streams the accounts, sorted by key, and checks the order.
2. Builds each bucket's records (splitting where needed), and in the mainnet cut the path
   records and the crown, and computes the state root from them.
3. Compares that root with header `S`'s state root **before anything past the bucket
   pass is staged**: in the mainnet cut that pass stages `buckets.bin` (the buckets with
   their node records) and `tops.bin` as it goes; the flat cut checks the root before it
   writes anything. A mismatch stops it.
4. Stages the remaining records in files, in upload order: paths, crown, head and origin
   in the mainnet cut; `buckets.bin` (the one bucket with its node records), head and
   origin in the flat cut.

All four steps are `state1-build`.

The upload (`state1-upload`) then writes them through the sink to a Bee node in that order:
buckets and node records, path records, crown, the head record, and the origin last. The
head and the origin are records in the sink's sense (`src/sink.rs`, *Order*): `put_record`
is the barrier that stores everything before each first. They are the staged `head.bin` and
`origin.bin`, and `state1-build` refuses to restage them once `upload.json` exists, so a
resumed run republishes exactly those records. Before the origin, the upload checks that
every earlier record can be fetched back, and sends one that cannot again. Every record is
deterministic, so a resumed run rewrites byte-identical chunks from the last group saved.
A key that published another base's origin is refused before anything is sent: the
origin's identifier names no block.

`S` is blocks1's last block, and the week's head carries `generation_bits = 0` (owner's
decision 6 of the [explorer plan](explorer-follower-plan.md), 2026-12-05). blocks1
ends a window only on the last block of a beacon period (blocks1.md, *Ending a window*),
which is a multiple of `2^16` about once in 65,536 periods, so a base on state1's grid
cannot sit at the window's end. The mainnet run of 2026-12-06 has a window with no end, on the
owner's instruction, and publishes nibble 0 of a base inside it ([mainnet-run.md](mainnet-run.md),
*Departures from the plan*).

**Running it.** Each step keeps its own record of what is finished, and a run after a stop
continues from it. Whether each meets `.claude/agent/long-jobs.md` is the owner's to sign
off; it is put to the owner in the PR of M5's part 5 (#93), with the conditions below, and
goes into `docs/runbook.md` with M9.

```sh
# 1. The dump: from an Erigon archive (mainnet, on its host), geth stopped at S, or from
#    eth_getProof on a dev chain (Anvil)
ethswarm --rpc http://127.0.0.1:8645 state1-dump-erigon --block <S> --work erigon --out dump.bin
ethswarm state1-dump --datadir <geth datadir> --block <S> --out dump.bin --state-root <root>
ethswarm --rpc <anvil> state1-dump-dev --addresses <file> --block <S> --out dump.bin
# 2. The base, staged and checked against the state root (--flat on a dev chain)
ethswarm state1-build --dump dump.bin --out base --chain-id 1 --block <S> --block-hash <hash> --state-root <root>
# 3. The upload, after checking header S from --rpc, and the batch's room for every chunk
ethswarm --rpc <rpc> --bee <bee> state1-upload base --batch <immutable batch the owner approved>
# 4. A read, proved against the state root of the header the origin names
ethswarm --rpc <rpc> --bee <bee> state-get account <address> --owner <owner> --chain-id 1
```

- **The dump** from Erigon checkpoints every page (`<work>/state.json`), as above. From a
  stopped geth it checkpoints every million accounts or minute (`<out>.state.json`), and
  resumes geth at the key after the last one written. On a dev chain it takes seconds and is not
  resumable: a stopped one is removed and run again.
- **The build** checkpoints its bucket pass every minute (`build.json`); the pass after it
  reads only the tops and takes minutes, and is redone whole.
- **The upload** saves `upload.json` after every 4,096 records stored, then after the head,
  after every 4,096 records fetched back, and after the origin; a stop loses one group.
  `--batch` is required on every node but bee-factory, also to resume; a resume goes on,
  without asking, on the batch recorded for it (`.claude/agent/postage.md`, rule 4). A record
  that cannot be fetched back is sent again and fetched once more. The end-to-end test
  stops it once in each phase, on a flat cut whose bucket splits into several groups of
  records, and resumes it; it makes one record act as missing at its fetch-back, which
  re-uploads a chunk Bee still holds (a chunk Bee really lost is not tested). Before
  anything is sent, the upload looks for an origin of the key, which on a new key waits
  out Bee's retries of a missing chunk. The mainnet cut's step
  from one staged file to the next is not covered there: the flat cut has one file.
- **State-get** fetches the records through the step API (`ethswarm_verify::state1::step`),
  as the wasm module does, and verifies header `S` from `--rpc` against the origin's hash.
  The end-to-end test reads every account of the dump and one absent account, and uploads
  two changed copies of the base under keys of their own, over which a read must be refused: one
  child reference flipped in the bucket's root node (the records rebuild another root), and
  a head naming another block than the origin.

**A part of the base.** A node that cannot hold the whole base (bee-factory's demo, about
8 M chunks in all, already holding the explorer's other datasets) takes a sixteenth of it:
`state1-select` copies, from a done build, the records of the keys (keccak256 of the
address) whose first nibble is
`--nibble` (the 2^19 buckets under it, each split one with its node records, and the 2^16
path records under it), and the crown, head and origin unchanged, into a new staging
directory. That is about 0.6 M of the 9.4 M records. `state1-upload` takes it like a whole
base. Every record is the whole base's, so an account in the part is proved against the
state root exactly as in the whole; an account outside it finds no path record, which a
reader cannot tell from a record not yet stored. So the app names the part's nibble in its
configuration (`owners.state1` as `{owner, nibble}`, PR 106) and shows no balance for an
address outside it (a list of bases can put a whole one first, read where a node has it:
[explorer-app.md](explorer-app.md), *Balance*);
`state-get` does not know of parts and waits out the missing record. The select reads the
staged base once and writes the part under temporary names, `build.json` last; a stopped
one is run again whole.

```sh
ethswarm state1-select base --out part --nibble <0-f>
ethswarm --rpc <rpc> --bee <bee> state1-upload part --batch <the part's own batch>
```

`state1-upload` locks a staged base exclusively for its whole run, so no part is selected
from a base while it uploads.

**Who learns that the base is out.** (A part on a demo node is out once its origin is,
for its sixteenth only: *A part of the base*.) The origin is written last, days after the week ends
(the upload alone takes about 2.4 days). Until it exists a reader would only miss, so the app learns of state1
from its release: a build names state1's owner address only once the origin record can be
fetched, and until then shows no balance and asks for nothing.

Postage: one immutable batch for the base, about 9.4 M chunks (depth 25 by `ethswarm stamps
plan`'s half-full rule), proposed to the
owner and never bought (`.claude/agent/postage.md`); its batch ID is recorded in the run's PR.

## What a base costs (mainnet)

| Object | Records |
|---|---|
| Buckets | 2^23, 8.4 M |
| Node records | about 50,000, below some 1,800 split buckets |
| Path records | 2^20, 1.0 M |
| Crown | 3 |
| Head and origin | 2 |
| **Total** | **about 9.4 M chunks** |

## Testing the mainnet cut

bee-factory cannot hold the mainnet cut (9.4 M chunks against a reserve of about 4.2 M,
explorer-follower-plan.md, *Sizing*), and Anvil's trie fails its structural requirement,
so part 5's end-to-end test publishes and reads the flat cut only. The mainnet cut is
covered without a Bee node:

- **Reader (part 3):** an offline reader runs over a synthetic mainnet-cut base generated
  on demand: the accounts of a few buckets are real records, every other subtree is a
  random 32-byte hash, and the path, crown and state root are computed from them. The
  reader cannot tell the difference, since it only ever hashes what lies on its path, so
  this tests the crown, the path groups, the 23-bit prefix, the substitution up six
  levels, the all-zero group, split buckets and absence, with a few dozen records.
- **Builder (part 4):** the builder checks the root it computes against header `S`'s
  state root before anything past the bucket pass is staged (*Publishing*, step 3), on the real dump, so a
  mainnet-cut build that is wrong stops offline, before any upload. It runs first on a
  mainnet dump written to a directory sink, where part 3's reader reads it back.

## Reader conformance vectors

`testdata/state1-reader-vectors.txt` holds bases at the edges of this format, for a reader
written elsewhere (Myotis's is the first, issue 52, part 9; nothing in this repository
parses the file) to read and compare: the flat cut empty, with one account and split; and
the mainnet cut with a small bucket, empty buckets (one in an all-zero depth-5 group), a
split bucket, a split whose top node is an extension and whose other top node is empty, a
leaf-form node record below an extension, and a split whose one top node is a leaf and whose
other is a branch with empty slots. The reads end at every stop of step 4 of *Reading an
account*. Each case lists every record by its SOC identifier, the state root, and reads: the
account or its absence, with the identifiers the step API asked for in order, and reads that
must fail with one record changed. The root check catches some of those changes (an account
in a bucket, a node record, a top leaf node, a path group, a crown reference); a format check
alone catches the others (a head of another block, a crown part, a path record or a bucket
naming another prefix). Not covered: a slim account with the empty root or code hash written
in full. The mainnet-cut bases are synthetic, as in *Testing the mainnet cut*.
`src/state1/vectors.rs` writes the file and fails when the builder's output changes;
`ETH2SWARM_WRITE_VECTORS=1 cargo test --locked state1::vectors` regenerates it.

## Out of this version

- **Slices**, and a head record with a non-zero cover. A version every block, found by
  its state root, with its slices, reorgs, purging and cost, is designed in
  [state1-versions.md](state1-versions.md) (2026-12-07, for the owner's decision).
- **Storage tries** and **contract code**: an account's `storageRoot` and `codeHash` are
  proven, but nothing below them is published. The app shows whether an address is a
  contract by its code hash (explorer-state-options.md, *Code*).
- **More than one base**, and finding the newest one without probing: the week has one,
  named by the origin.
