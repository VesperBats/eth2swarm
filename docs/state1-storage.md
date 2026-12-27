# state1 storage and code: contract storage and code on Swarm (format proposal)

**Status: approved by the owner on 2026-12-11** (*Owner decisions*). The record codecs are
built (`crates/format/src/state1/storage.rs`, PR 150), and so are the reader's slot and code
proofs on a base (`sproof.rs` beside it; `sread.rs`, and `SlotRead` and `CodeRead` in
`step.rs`, in `crates/verify/src/state1/`), and the browser's `State1.storage()` and `State1.code()` over them (wasm-readers.md, *state1*). The
slices' storage builder (`sslice.rs`, in `crates/format`) and the slot read at a version
(`svread.rs`, in `crates/verify`) are built, tested on synthetic histories. The follower writes storage and code
with `--storage-slices` (`src/state1/storage_slices.rs`, `storage_diff.rs`), from the block
`state1-storage-backfill` brought its slices to. The step API and the browser read slots and
code at a version too (`SlotRead::at_version`, `State1.storageAt()` and `State1.codeAt()`).
Small codes can be packed into the slices (*Small codes*, issue 229): built, off until the
follower is started with `--pack-small-codes` (*Owner decisions*).
state1 publishes
the account trie: a base (state1.md) and, since PR 140, 143 and 146, a version at every
block (state1-versions.md). This document adds the two parts still *planned* there:

- the **storage tries**: the base's companion and storage records (state-on-swarm.md,
  *Base*) and the slices' storage sections (state1-versions.md, *Slices*);
- **contract code**: one record per code hash, or, once small codes are packed, a code of at
  most 255 bytes in the slices of the blocks that brought it (*Small codes*).

It fixes the formats, the rules that decide which form a contract takes, what a reader
fetches and checks, and how the base builder and the follower write them. *Owner
decisions*, at the end, lists what needs a yes before the writers are built.

The owner's decisions it builds on (2026-12-10): versions keyed by state root, one every
block; accounts first, storage later; the follower keeps its own storage tries (redb,
`src/state1/storage.rs`); the base at block 26,573,507; Wasp first, Swarm mainnet's
postage as a separate question. Wasp is `ethswarm wasp`, a fake Bee node that stores chunks
on disk and simulates postage batches; its `GET /wallet` reports chain 1337, so
`.claude/agent/postage.md` treats it as bee-factory, and its rules hold for any other node
the writers upload to.

## What a reader gets

| Read | Proven by | Round trips after the header |
|---|---|---|
| A slot, or that it is zero | the storage trie rebuilt from the records equals the account's `storageRoot`, the account proven as today | 2 for a small contract, 3 for a large one |
| Code of at most 255 bytes that a block from `codes_from` on brought (*Small codes*) | `keccak256(code)` equals the account's `codeHash` | 2, one more for each height of a slice's tree of small codes above its leaves |
| Any other code | as above | 3 for code up to 4,088 bytes, 4 for longer code (the record names its data chunks); at a version, one more for each height above the leaves after the first |

The counts assume nothing is split. Every split level (a ground companion, a storage
bucket that overflows, a slice's chunk below the cut) adds one round trip, as a split
account bucket does today. A large contract is read in 2 round trips, not 3, in the slices
whose changes to it are written inline (*Slices*, form 4).

An ERC-20 balance is a slot: `keccak256(holder ‖ p)` for the token's balance mapping at
slot `p`. Which `p` a token uses is not in the state. This document proves the slot's
value; the app needs `p` or an EVM call (*Out of this document*).

## The shape of storage

Measured on mainnet (state-on-swarm.md, *Measured*): 1.69 B slots in about 22.5 M
contracts with storage (the nuc's storage load counts 22,520,244), 913 slots changed a
block. Sizes span eight orders of magnitude: most contracts hold a few slots, a few tens
of millions (the large tokens). So a contract takes one of two forms:

- **Small**: its slot entries take at most `T` bytes (`T` = 1,024 to start; *Measurements*
  settles it). They are written inline in the **companion record** of its account's
  bucket, beside the other contracts there. The reader fetches the companion with the
  account, in the same wave, and rebuilds the whole storage trie from its slots.
- **Large**, with **bucket bits** `b` (0 to 28, never 1 more than a multiple of 4): the
  trie is cut like the account trie. A **storage bucket** holds the slots below a `b`-bit
  prefix of the slot key; with `D = ⌈b/4⌉` the bucket's top is the `2^(4D − b)` nodes at
  depth `D` below the prefix: one, two or four (two in the account trie's 23 bits). Eight
  full branch nodes would take 4,256 bytes and could not be held in one record, so `b` is
  never `4D − 3`. A **storage path record** per `(D − 1)`-nibble prefix holds the child
  references of the branch nodes at depths 0 to `D − 1` on it. `b` = 0 is one bucket, the
  root its top, and no path record.

Slot entries: the slot key (32 bytes, hashed) and the value as a u8 length and the value
big-endian without leading zeros (1 to 32 bytes; a zero slot is not in the trie). An entry
takes 34 to 65 bytes, about 48 on average (state-on-swarm.md's estimate; *Measurements*),
so a record holds about 85.

**Choosing `b`**, by bytes, since an entry's size is a property of the contract (one that
stores full words fits 62 entries in a record, one that stores small numbers about 110):
the smallest `b` at which the slot entries below a `b`-bit prefix average at most two
thirds of a record (2,722 bytes), raised by one if it is `4D − 3`; then, if needed,
smaller (never to a `4D − 3`), until every node at depths 0 to `D − 1` on every existing
path is a branch node, since a path record describes branch nodes only. A bucket's average
then lies between a third and two thirds of a record. The base builder reads every slot of
a large contract anyway to write its buckets, and checks the nodes above the cut in the
same pass. (The nuc database's cached subtrees, `storage::Sub`, follow their own rule,
`depth_for`, and do not give `b`.)

**A contract's cut belongs to the contract, not to a generation.** Slices are shared by two
bases around a handover (state-on-swarm.md, *Handover*), so a form or `b` that a new base
recomputed would disagree with the slices written before that base is stored. Instead:

- A contract's form and `b` change only by a **re-cut**, in the slice of the block where
  the follower makes it; a next base takes every contract's form and `b` as they are at its
  block, and recomputes nothing.
- A re-cut writes the contract **complete** in that slice: every bucket and every group of
  its trie under the new `b`, or all its slots for small. A complete form replaces what
  older slices and the base hold for it, so a cover may name a base and slices with an
  older cut of a contract, and the reader takes the newest complete form and what follows
  it.
- The follower re-cuts a contract when its form or `b` by the rule above differs from its
  current one by **4 bits or more** (16 times the size), when it passes `T` growing, or
  when a node above its cut stops being a branch (slots removed; the hash groups cannot say
  so). A contract that grows from 1 KB to 1 GB is then written complete about six times, a
  little over its own size once more in all. Below that threshold, slots added below a full
  bucket split it, as in the account trie.
- A contract that shrinks below `T` stays large until a re-cut for another reason.

The follower keeps each contract's current form and `b` with its storage, and its slot
entries' bytes, so the size rule costs nothing at each block. The rule's second half, every
node above the cut a branch, is not evaluated over a whole contract at every block, but as
follows (`src/state1/storage_diff.rs`), which is part of the rule: two builders over the same
blocks must agree on every re-cut. At the end of every block that changed a contract's
slots, with *the candidate* the `b` its size alone gives:

- On the path of every slot that came or went, the nodes above the cut are checked; if one
  is there and no branch, the contract is cut again by the whole rule (small if it is at
  most `T`).
- A candidate 4 bits or more below `b`: cut again likewise.
- A candidate 4 bits or more above `b`: the nodes between the two are checked, but only when
  the candidate passes the highest it was checked at before (kept with the form; at the base
  the candidate there). If the rule then gives `b` + 4 or more, the contract is cut again.
  A re-cut because a node above the cut is no branch keeps that highest candidate:
  otherwise one slot that comes and goes at a size boundary would have the contract written
  complete at every block. A re-cut for a smaller size starts again at its own candidate.
- A contract that loses its last slot is small. A contract that was small and passes `T` is
  cut by the whole rule.

## Records

Kinds 38 to 45, 48 and 49, new (state1 has 21 to 26, 30 and 35 to 37; checked against the other
datasets' kinds when this merges). Identifiers follow state1.md's rules; `<a>` is the
account key (the hashed address) and `<c>` a code hash, each as `0x` and 64 lower-case hex
digits; `<q>` a prefix as its bits' value in decimal; `<P>` a nibble path in lower-case hex.

| Object | Identifier | Payload |
|---|---|---|
| Companion of account bucket `b` (23-bit prefix) | `keccak256("eth:<chain>:state1:<S>:storage:companion:<b>")` | `CompanionRecord` (kind 38) |
| Companion below a split, account nibble path `P` | `keccak256("eth:<chain>:state1:<S>:storage:companion:<b>:<P>")` | kind 38 |
| Storage path, contract `a`, `(D − 1)`-nibble prefix `q` | `keccak256("eth:<chain>:state1:<S>:storage:<a>:path:<q>")` | `StoragePathRecord` (kind 39) |
| Storage bucket, contract `a`, `b`-bit prefix `q` | `keccak256("eth:<chain>:state1:<S>:storage:<a>:bucket:<q>")` | `StorageBucketRecord` (kind 40) |
| Storage node, contract `a`, slot-key path `P` | `keccak256("eth:<chain>:state1:<S>:storage:<a>:node:<P>")` | `StorageNodeRecord` (kind 41) |
| Code `c` | `keccak256("eth:<chain>:state1:code:<c>")` | `CodeRecord` (kind 42) |
| Small codes of slice `(k, h)`, root | `keccak256("eth:<chain>:state1:slice:<k>:<h>:8")` | `CodeTreeRecord` (kind 48) |
| Small codes of slice `(k, h)`, record `i` at height `t` below the root | `keccak256("eth:<chain>:state1:slice:<k>:<h>:8:<t>:<i>")` | kind 48 |
| Version with storage, state root `R` | `keccak256("eth:<chain>:state1:version:<R>")` | `VersionRecord` (kind 43, or 49 with the small codes in the slices) |
| Slice `(k, h)` section 7, chunk `i` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:7:<i>")` | `StorageSliceRecord` (kind 44) |
| Slice `(k, h)`, contract `a`, section `t`, chunk `i` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:storage:<a>:<t>:<i>")` | kind 44 |
| Below the cut of such a section-0 chunk, path `P` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:storage:<a>:0:<i>:<P>")` | `StorageSliceNodeRecord` (kind 45) |
| Below a split section-7 group, account path `P` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:7:<i>:<P>")` | kind 44 |
| Part `p ≥ 1` of a section-7 chunk in parts (*Chunk parts*) | `keccak256("eth:<chain>:state1:slice:<k>:<h>:7:<i>:part:<p>")` | kind 44 |
| Part `p ≥ 1` of a contract's chunk in parts | `keccak256("eth:<chain>:state1:slice:<k>:<h>:storage:<a>:<t>:<i>:part:<p>")` | kind 44 |

### `CompanionRecord` (kind 38)

| Field | Type | Meaning |
|---|---|---|
| `form` | u8 | 0 list, 1 split |
| for form 0: `count` | u16 | contracts listed |
| `contracts` | `count` entries | sorted by account key |
| for form 1: `mask` | u16 | the children that hold a companion record (below) |

An entry: the account key (32 bytes) and a form byte: **0 small**, then `count` (u16) and
the slot entries sorted by key; **1 large**, then `b` (u8). Every contract with storage
whose account key starts with the record's prefix is listed; a contract without storage is
not.

A base writes the companion of **every** account bucket, an empty list where no contract
has storage (about 7 %: 22.5 M contracts over 8.4 M buckets is about 2.7 a bucket), so a
reader never asks for one that is not there. A companion that does not fit one record is
**split** like a bucket (state1.md, *Split buckets*): form 1, and a record at each child
path that has contracts. The bucket's 23 bits end inside the sixth nibble, so the bucket's
own record has two children, its two 6-nibble paths (mask bits 0 and 1); a split record at
an `n`-nibble path has its children at `n + 1` nibbles. CREATE2 lets anyone grind an
address into a 23-bit prefix with about 2^23 hashes, so splits happen on purpose too; each
further level costs 16 times more, and a reader one fetch.

The companion is hashed into nothing: a reader checks a contract's slots against that
contract's own `storageRoot`, so a companion that lies about a contract, or leaves it out,
fails that read and no other.

### `StoragePathRecord`, `StorageBucketRecord`, `StorageNodeRecord` (kinds 39 to 41)

As `PathRecord`, `BucketRecord` and `NodeRecord` (state1.md), for one storage trie with no
crown:

- **Path** (39): the prefix (u32), then `D` groups of 16 references, the children of the
  branch nodes at depths 0 to `D − 1` on it (512 bytes each, at most 3,584 at `D` = 7).
- **Bucket** (40): the prefix (u32), `form` 0 with `count` (u16) and the slot entries
  below the prefix, or form 1 with the RLP of each of the bucket's top nodes (an empty
  string for an empty slot).
- **Node** (41): the path (one nibble a byte), `form` 0 with every slot below it, or form 1
  with the RLP of the node at it. A form-1 bucket or node has a node record at the path of
  each child referenced by hash, and so on down: the base's split rule.

Every bucket of the `2^b` prefixes is written, empty ones too, and every path record.

**Embedded nodes.** A node whose RLP is shorter than 32 bytes is embedded in its parent
instead of referenced by hash (state-on-swarm.md, *Open questions*). At and above the cut
there are none: `b` is at most 28, so every reference there is to a node at depth 7 or
less, and a leaf at depth 8 or less still carries at least 28 bytes of key, 32 with its
encoding. Below the cut they occur: a leaf at depth 9 or deeper with a one-byte value is 31
bytes. An embedded child **has no record** of its own and no bit in a mask: it is read from
its parent's RLP, which the reader has already checked. A reader that rebuilds a node from
slots embeds as the trie does. (The account readers refuse embedded references; the
storage reader accepts them below the cut and only there.)

### `CodeRecord` (kind 42)

| Field | Type | Meaning |
|---|---|---|
| `form` | u8 | 0 inline, 1 file |
| for form 0: `code` | bytes | the code, up to 4,088 bytes |
| for form 1: `length`, `chunks` | u32, then 32 bytes each | the code's length and the addresses of the content-addressed chunks holding it, 4,096 bytes each but the last |

Once small codes are packed, the follower and the backfill write one only for a code of more
than 255 bytes: a shorter one is in the slices (*Small codes*). The base at block 26,651,700 has one for every code.

Found by the code hash, the same identifier for every base. A reader checks `keccak256` of
the code against the account's `codeHash`. EIP-170 caps code at 24,576 bytes, at most six
chunks, so the record names them all and no Swarm file root is needed: a longer code is
one round trip more than an inline one.

Code outlives a batch: a contract deployed years ago keeps its code. Each **base re-uploads
every code record**, the same bytes under the same identifier (a record is a function of
the code alone), stamped on the new base's batch, with its data chunks. The follower
writes the code of contracts created during the generation on the generation's batch.
Nothing is ever written twice with different bytes.

### `VersionRecord` (kind 43 and kind 49)

Kind 35 with one more number per cover entry: `m` for section 7, after section 6's. 65
bytes an entry, so kind 43 holds at most 62 (kind 35 keeps 64; a cover is at most 42 at
`generation_bits` 20 outside a catch-up). A dataset that publishes storage writes kind 43
at the same identifier. **The account reader must accept kind 43 before the follower writes
one**: `vread` decodes both kinds and ignores section 7's `m` for an account read. The
follower switches to kind 43 only after a release whose reader does.

**Kind 49** has the bytes of kind 43 with one u64 more, right behind the header: `codes_from`,
the first block whose small codes are packed (*Small codes*). Every slice of the cover that
ends at that block or later has section 8; a code of an earlier block has a code record, as
every code has at kind 43. `codes_from` is above the generation's start and at most the
version's block; a decoder refuses any other, since kind 43 says that no code is packed. 62
cover entries still fit. The same rule holds: no follower writes kind 49 before a release
that reads it, and the other steps of *Both formats, and the switch*.

### `StorageSliceRecord` (kind 44) and `StorageSliceNodeRecord` (kind 45)

Kind 44 is the 5-byte header and a `part` byte: 0 a section-7 chunk and 1 a contract's own
section, each followed by its groups in ascending group key; 2 a record below a split
section-7 group, followed by the account path (one nibble a byte) and the entries of the
contracts below it; 3 a split record there, followed by the path and the u16 mask of its
children that hold a record. Kind 45 is kind 37 with slot entries in place of accounts.
Their content is under *Slices*.

**Chunk parts.** A chunk of section 7 or of a contract's own section whose groups do not fit
one record is written in parts, by the rule of state1-versions.md (*As built*, *Chunk
parts*) with 4,090 bytes of room a record instead of 4,091: part 0, at the chunk's own
identifier, is a `SliceMoreRecord` (kind 47) whose header is followed by the part byte (0 or
1, as kind 44's), then the part count, the first group key of each later part, and its own
groups; every later part is a kind-44 record. The `m` search is section 0's, first
fit or cheapest as the publisher is told. No storage slice was published before kind 47.

### Byte layout

The record codecs (`crates/format/src/state1/storage.rs`, PR 150) settle what the fields
above leave open. A decoder refuses every other encoding:

1. Every list of contracts, slots or changed children starts with a u16 count.
2. A section-7 group in a chunk: `prefix` (u32), then a form byte, 0 for a list of
   contracts and 1 for a split with its u16 mask, as the companion. Parts 2 and 3 of kind
   44 carry the account path as a u16-length nibble string, as kind 37, then the list or
   the mask.
3. Form 4 (large inline): `b`, the changed slots (count and entries; an empty value is a
   slot set to zero), then the changed children, each the parent's depth (u8, 0 to
   `D − 1`), its position (u32, the first `4 · depth` key bits), a u16 mask and one
   reference per mask bit, sorted by depth and position. The 2,048 bytes count everything
   after `b`, and the entry holds at least one change.
4. Form 1's `complete` flag is a byte, 0 or 1.
5. Split masks: a mainnet bucket's own split has children 0 and 1 only (its two 6-nibble
   paths, sixth nibbles `2t` and `2t + 1`), and a path below it lies inside the bucket; in
   the flat cut the bucket's split has a child per first nibble.
6. One encoding per state: an empty storage bucket is form 0 (base) or form 2 (slice) with
   no slot, never a split of empty nodes; a code record holds non-empty code.
7. A section-7 form 2 with no slot is a contract that lost all its storage (a large one
   re-cut to small, for one).
8. A list bucket holds at most **4,083 bytes** of slot entries, in the base and in slices
   (a complete bucket group in a kind-44 chunk carries one byte more than a base record),
   and the `m` search for a storage section counts 4,090 bytes of room a chunk.

Code is at most 24,576 bytes (EIP-170), and the decoder refuses longer code. The record has
room for 127 chunk addresses, so a fork that raises the limit (EIP-7907 is proposed for it)
needs only a reader release, before any writer publishes longer code.

## Slices

A slice keeps sections 0 and 3 to 6 as built. Storage adds **section 7**, cut into `m₇`
chunks on the account bucket's 23-bit prefix with section 0's placement rule and `m`
search. A group is the storage changes, in the slice, of the contracts below one account
bucket, one entry per contract that changed, sorted by account key:

- **0, small changes**: `count` and the changed slot entries, an empty value for a slot set
  to zero. Written when the contract was small at the slice's first block and still is at
  its last, with at least one slot at the first, and the changed entries take at most `T`
  bytes. The form follows from the two states alone, as in `slice.rs`.
- **2, small complete**: every slot at the slice's last block. Written for a small
  contract otherwise (created in the slice, re-cut to small, or more than `T` bytes of
  changes).
- **1, large**: `b` (u8), a `complete` flag (u8), and `m` (u32) for each of the
  contract's own sections 0 to `D`: section 0 its storage buckets (group key the `b`-bit
  prefix), section `t` from 1 to `D` its hash groups (group key the parent's
  `4(t − 1)`-bit position). These follow the account sections' forms and rules, with slot
  entries for accounts and no crown, in kind-44 records (`part` 1) and kind-45 records below
  the cut, where a node that has a record from before the slice, at the same path, is not
  written again, whatever changed above it, once the publisher is told so
  (state1-versions.md, *Below the cut*). `complete` is set in the
  slice of a re-cut: every bucket complete and every group
  of the trie, so no older slice or base record of it is needed. A bucket without a slot
  and a node that is not there have no group: absent from a complete contract means empty.
  A slice is complete when the contract's form or `b` differs between its two ends, whatever
  happened between them.
- **4, large inline**: `b` (u8), then the changed slot entries and the changed children
  (depth, position, mask and references) of the slice, when together they take at most
  2,048 bytes and every changed bucket would be a form-0 group (a list at the start that fits a
  record at the end): a bucket below the cut needs its nodes, so its contract takes form 1.
  A large contract that changes a few slots then costs no records of its own in that
  slice, and a reader no wave 2 for it. Without it, every slice that touches a large
  contract costs at least `D + 1` records however little changed.
- **3, gone**: the account was removed, and its storage with it.

A section-7 group that does not fit one record is split along the account key's nibbles,
as the companion is, with the kind-44 records of parts 2 and 3.

**The flat cut** (`bucket_bits` 0, bee-factory's chain): one companion for the whole state,
split, when full, along the account key from its first nibble; section 7 in one chunk, as
section 0. Unit tests alone cover storage there: the base's records as the tests build them
(`crates/verify/src/state1/sread.rs`), and the slice builder's section 7 read back
(`svtests.rs`). The end-to-end test reads accounts only, and `state1-storage-stage` stages
the mainnet cut only, so no base writer's records are read back yet.

Merges follow the account rules: the latest value wins per slot and per child reference,
a complete form replaces what came before, and a large contract's sections merge as account
sections do; a merge writes form 4 again when the merged changes still fit.

**Embedded children in slices.** A kind-45 record and a form-1 bucket group name only
children referenced by hash, as in the base.

The design's section 8 (storage hash entries) is now the large contracts' own sections 1
to `D`. The number is used for the small codes instead, whose root a reader finds without a
count, so a cover names none for it.

## Small codes

A code record costs a whole chunk however short its code is, and since EIP-7702 a
transaction can bring many: a list of authorizations gives one account each a code of 23
bytes (`0xef0100` and the target's address), and every new target is a new code. An
authorization to an account that exists costs 25,000 gas at most, so 1 M gas buys 40 chunks
(issue 229; `many_small_codes_in_a_block_cost_their_bytes` in
`src/state1/storage_follow_tests.rs` shows it). So a code of **1 to 255 bytes** is packed.

**What a slice holds.** Section 8 of a slice that ends at `codes_from` or later holds every
code of 1 to 255 bytes that a block of the slice, from `codes_from` on, gave an account and which that account has
at the block's end, each code once. An account may have lost the code again later in the
slice; it stays, so that a merge is the union of its halves, however the blocks are grouped.

**The tree.** The records of a section are a search tree over the code hashes:

| Field | Type | Meaning |
|---|---|---|
| `height` | u8 | 0 a leaf, 1 to 8 an index |
| for a leaf: `count` | u16 | codes |
| `codes` | `count` entries | a u8 length (1 to 255) and the code, in ascending order of the code's keccak256, which is not written |
| for an index: `first` | u32 | the number of its first child, one height lower |
| `count` | u16 | separators; the index has `count` + 1 children, numbered from `first` without a gap |
| `separators` | `count` entries | a u8 length (1 to 32) and that many bytes, ascending as byte strings |

A decoder refuses every other encoding, and a length of 0 in a leaf: that byte is reserved
for an entry that names a longer code (issue 230).

The writer fills each record before it begins the next, leaves first; a record is full when
the next entry would make it longer than 4,096 bytes. The separator between two children is
the shortest prefix of the first hash under the right one that the last hash under the left
one does not start with. The one record left at the top is the root, under its own
identifier; the others are numbered from 0 at their height. An index may have a single
child, the last of its height. Every slice with a section 8 has a root, an empty leaf when no
block brought a small code: a reader never asks for one that is not there.

**Whoever picks the codes gains nothing by grinding them.** The records are cut where they
are full, not at a prefix of the hash, so codes crowded into one range cost as much as any
others; and the identifiers name the slice, not a code. A leaf holds 170 delegations, so 1 M
gas buys a quarter of a chunk at a slice's first level.

**Reading.** At a version of kind 49, after the account is proven: the slices of
the cover that end at `codes_from` or later are searched side by side, their roots fetched in the account's own wave (their
names hang on the version alone). An index leads to the child whose range holds the code
hash. A code found is checked by its hash. If no slice has it, the code record is read; it is
fetched with the first records below the roots, since most codes are not in the slices. At
the base, and at a version of kind 35 or 43, the code record alone. Nothing proves that a
code is missing from a tree: a wrong tree ends as a record that is not there, never as a
wrong code.

**Why 255 bytes.** Measured on mainnet (2026-12-24): 4,096 blocks from 26,694,855 on gave
59,665 accounts a code, 51,056 of them a delegation, but only 4,344 distinct codes (176
delegations), about one a block. A packed code is written again at about half of the slices'
levels, a code record once, so packing pays below some 400 bytes. Records a block for these
blocks' codes, longer ones included, by the limit: 4.60 at 23 bytes, 4.46 at 128, **4.40 at
255**, 4.39 at 512, 4.41 at 1,024 and 5.15 at 4,088, against 3.64 with a record for each
code. So ordinary blocks cost 0.76 records more, 0.2 % of the 416 a block (*Cost*), nearly
all of it the roots of slices with little to hold. The curve is flat from 224 to 1,024, and
255 fits the length in a byte.

**The next base** (*planned*, with its builder) packs its small codes too, or every
delegation of a generation would get its chunk there: the same tree with the root
`keccak256("eth:<chain>:state1:<S>:codes")` and the other records
`keccak256("eth:<chain>:state1:<S>:codes:<t>:<i>")`, holding every code of 1 to 255 bytes of
the base's accounts, and no code record for them. Of the 3.03 M distinct codes at block
26,476,544 some 0.77 M have at most 255 bytes, 112 MB together: about 28,000 chunks
instead of 770,000. The kinds of that base's head and versions say so to a reader: new ones,
with the bytes of today's. The base at block 26,651,700 stays as it is.

**Versions of accounts only.** The versions published before storage (*The slices written
before storage*) name no code. A code that one of their blocks brought has a code record from the backfill,
which writes one for each until the codes are packed, and is read there too. If a backfill
packs the codes of such blocks, or the start that takes storage over from it does so with
the head blocks sent for accounts only, a small one is read only at a later version, one of
kind 49 whose cover holds the block's slice, and is missing at the versions before.

**Both formats, and the switch** (asked for by the owner, 2026-12-24). The kind of the version
record tells a reader which format a block has, so one reader serves both. The follower
writes the old one (kind 43, every code a record) until it is told to pack:

1. Release a reader that takes kinds 43 and 49 and knows 48 and 49 in a catalog: a release after
   webapp-v0.6.0. webapp-v0.6.0 reads their records, but takes a catalog entry that lists them
   for one it cannot read. The newer release comes first even while no catalog is
   published, so that a catalog can list the kinds later. webapp-v0.5.0 and older refuse a version of kind 49, account reads
   included.
2. Where a catalog is published ([catalog-feed.md](catalog-feed.md)), list every kind the
   follower will write in its state1 entry, 48 and 49 included, at least two days
   (*Settings* there) before the first such record, counted from when the update reads back: readers fetch the
   feed once a day. A reader that does not know them then sees that it needs a newer version.
   (The explorer says so too, but may go on reading the owner it shipped with, and fails on a
   kind it does not read.)
3. Start the follower once with `--pack-small-codes`. It packs from the first block above its
   finalized copy on and keeps that block as `codes_from` in the directory's `slices.json`,
   for good: a later start goes on so without the option. It refuses, and keeps nothing,
   where the slices are not at the copy's block or lack one its cover names.

Nothing stored before is written again and no backfill runs: the slices that end before
`codes_from` have no section 8, and the code records of their blocks stay and are read. A version that
was sent for a head block before the switch keeps its bytes, of kind 43; the codes of those
blocks have both a record and a place in a slice. A merged slice that holds blocks of both
times has a section 8 with the codes from `codes_from` on. The storage diffs and sidecars
written before the switch have no codes, and are read as such.

If the slices directory is lost after the switch and made again by a backfill, `codes_from`
is lost with it: the backfill writes a record for every code, and the follower goes on in the
old format. It refuses `--pack-small-codes` until the last block it sent with packed codes,
and the one after, are final (`packed_to` in `follow.json`): the head slices already sent
would otherwise get other codes under the same identifiers.

## Reading

After the version record, one round trip as for an account:

1. **Wave 1**, everything the address alone names: the account's records as today, the
   base's companion of the account's bucket, and the section-7 chunk of each cover slice.
   The account is proven as today. A small contract's slots are the companion's, updated by
   the section-7 entries oldest first, and the rebuilt root must equal the `storageRoot`.
2. **Wave 2**, for a large contract: the base's storage path and bucket records of the slot's
   prefix if the base's companion lists the contract as large with the `b` it has now (a
   contract that became large or was re-cut since has none there; its newest complete
   slice stands in, and the reader asks the base for nothing), and, from each slice whose section 7 names the contract in form 1, its chunk of
   each of the contract's sections (from the newest complete one on). Rebuild the top nodes from the merged bucket, the nodes above from
   the merged groups, the root, and compare. For code: *Small codes*, whose roots are in
   wave 1 when code is what is read, and the code record of the proven `codeHash`, for a code the slices do not have.

Wave 2 fetches only slices in which the contract changed in form 1. A token that changes every block
(USDT, `D` about 5) costs `D + 1` chunks a slice: about 60 for a cover of 10, beside wave
1's 66 with the companion and section 7, so some 130 chunks and 500 KB cold. Base records
and old slices never change and are cached; the next block's read fetches the version, its
crown and the newest slice's chunks.

## Writing

### The base

Built from the follower's storage database at the base block: once the storage job has
checked every root, it holds every contract's slots at block 26,573,507. The follower moves
it on, so the base build needs **a copy made before the follower starts**
(`storage-26573507.redb`, about 175 GB on the nuc, which has 768 GB free), or the follower
waits until the base is built.

- Per contract, in account key order: the form, `b`, and the records; then the companions,
  for all 8.4 M account buckets.
- Code: every distinct code hash once, the code from our own node; files for code over
  4,088 bytes.
- Resumable in steps of at most 8 hours (long-jobs.md): progress kept by account key, every
  record a function of the state alone, so a rerun writes the same bytes.
- Memory: one contract's slots at a time, but a contract of over 4 Mi slots is read from
  the database twice instead (`src/state1/storage_huge.rs`): once for its cut, once for its
  records a bucket at a time, its depth-`D` references spilled to `TMPDIR` (on disk, not a
  tmpfs: up to about 9 GB) for the path records. XEN (about 175 M slots) took some 50 GB
  in memory and was OOM-killed at 24 GB on devcon1 (2026-12-18, block 26,651,700);
  streamed, it staged in 5.5 minutes under 8 GB.
  The records are the in-memory ones, byte for byte (the tests compare both).
- Staged by `state1-storage-stage` (`storage.bin`) and `state1-code-stage`
  (`code-records.bin`, `code-chunks.bin`) into the account base's staging directory, and
  uploaded by `state1-upload-storage` once `state1-upload` has stored the base's origin: the
  code's chunks, the code records, the storage records, each group saved in
  `upload-storage.json`, then every object fetched back. They take the base's owner and
  batch; the batch must take them all, which the command checks first.

### The follower

The follower already applies each block's storage changes to its database and knows the
changed slots per contract. For a head block's slice it writes the section-7 groups and the
large contracts' sections from the database's view before and after the block, with
`slice::build`'s rules parametrised for a trie with no crown. The database is at the
finalized block, so a merge takes its two halves' storage changes from **storage
sidecars**, written beside the account sidecars (`src/state1/sidecar.rs`) for every slice a
later merge needs. It keeps each contract's form and `b`, re-cuts by the rule above, and
writes the codes the block brought: a record each, or, once it packs them, the small ones in
the slices (*Small codes*). It writes kind 43 versions once a released reader accepts them,
and a release names storage only once the storage base is stored.

As built (`state1-follow --storage-slices <dir>`): the blocks' storage diffs hold each
changed contract's form and changed slots before and after the block, so a slice's storage
part is made from its blocks' diffs and the storage at its last block, and a sidecar is a
diff over the slice's range (`src/state1/storage_slices.rs`). Form 3 (gone) is written for a
contract that holds no slot at the slice's end if one of its blocks removed the account
while it held slots, and left it none at the block's end. From
the switch on (`--pack-small-codes`) the diffs and sidecars hold the blocks' small codes too,
and a slice gets its section 8 from them. The codes that get records are stored before the
block's version; one of over 4,088 bytes with its chunks.

### The slices written before storage

A cover reaches back to `S + 1`, so the first kind-43 version names slices the account-only
follower wrote, which have no section 7. Their storage records have identifiers of their
own (`slice:<k>:<h>:7:…` and `…:storage:<a>:…`), so they can be added to those slices
later without touching a record already written. A **backfill job** does it: from the copy
of the database at the base block it replays storage block by block through every block the
follower has published (the changes from our own Erigon's traces, as the storage job reads
them), writing section 7, the contracts' sections and the storage sidecars of every slice
still in a cover, at the follower's own `m` choices. Resumable in steps of at most 8 hours,
each record a function of the chain and, once the chunk counts or the reuse of held nodes
are switched, of the directory's switch blocks (state1-versions.md, *Changing the search*).
The follower writes kind-43 versions only from
the first block after the backfill reaches it; the versions before stay kind 35, account
reads only, since `version:<R>` is written once.

As built, `ethswarm state1-storage-backfill --db <copy at the base block> --slices <dir>
--base <S> --to <n>`: it lists the forms at the base block, replays to `n` and writes the
slices of the cover of `n` only (a slice inside another is never read), with the codes
of the blocks. The switch: stop the account follower at its finalized block `n`, run the
backfill to that `n` (it goes on from an earlier run, so the bulk is done while the follower
runs), upload the backfill's export (`addr-upload`) to the follower's node and check it is
stored (a version is sent only after everything it names), then start the follower with the
backfill's database as `--storage` and its directory as `--storage-slices`. The blocks above
`n` it had published keep their versions. `--cheapest-chunk-counts` and
`--reuse-held-nodes` (state1-versions.md, *Changing the search*, *Changing the rule*) are
given to each of the two commands that is to use them: the follower does not take them from
the backfill. Only the block after the last one the backfill finished
stays with the backfill's rules, since it may have begun it. Once the follower has written
storage slices, a backfill refuses to go on in that directory. One begun by an older build
does not say whether a follower wrote from it: a backfill still goes on there, but takes no
switch it did not have. The form listing is one step of about 8 minutes on
mainnet that starts over if stopped.

**Lost slices** (issue 252). A follower keeps in `follow.json` (`handed`) the last block whose
storage slices went by the backfill's rules, and those; with its own two switches that says
how every storage slice it has published was made. If its slices directory is lost, make the
slices again in a new one, to the block its copy is at, with `state1-storage-backfill
--switches-of <the follower's --work directory>` in place of the two switches: the same bytes
under the same identifiers. A new directory made by other switches is refused before a slice
is sent; one that another follower already published from is not told apart, so never give a
follower another's. A follower that published storage by a build before this one, and whose directory
is lost before it ran this one, counts as one without switches, as those builds had none.

A contract cut differently at a slice's two ends is written whole from memory. Above 10
million slots the slice builder stops with the contract's name instead: its sections then
have to be streamed as the base's are, which is not built for slices. Any re-cut of a
contract with more slots than that at the slice's end meets this limit. On 2026-12-22 no
mainnet contract was near it: of the 1.05 M large ones, each has to grow at least fivefold
before a re-cut for size above it.

A merge also holds all of one contract's changes in memory, several times over. That is not
measured above level 15; the first slices of level 18 and level 20 after the base of
2026-12 end about 48 and 230 days after it.

## Cost

Chunks on Wasp are free; on Swarm's mainnet they are the postage question.

| Part | Chunks | Basis |
|---|---|---|
| Account base (today) | about 9.5 M | built |
| Companions | 8.4 M | one per account bucket, about 2.7 contracts each |
| Large contracts' buckets | about 32 to 45 M | most of the 1.69 B slots, a bucket a third to two thirds full |
| Large contracts' path records | about 2 to 10 M | a sixteenth, eighth or quarter of the buckets, by `b`'s place in its nibble |
| Code | about 7 M | 3.2 M distinct codes, 16.4 GB |
| Small codes in the slices | about 5,500 a day more than a record a code | 0.76 records a block (*Small codes*) |
| Storage slices | at least 2.1 M a day | measured on 362 mainnet blocks from 26,652,709 on (2026-12-22), form 4 up to 2,048 bytes: 416 records a block with the accounts' about 119. With 512 bytes the 362 blocks before took about 600. Merges up to level 9 only, so a lower bound |

So a full base is about **59 to 80 M chunks**, and the writes grow from about 0.96 M a day
(accounts) to about 3.0 M or more. On Wasp: about 330 GB for the base at most and 12 GB a
day or more, against 1.7 TB free on `/mnt/wasp`. On Swarm's mainnet that is a depth-27 base
throughout, so state1-versions.md's upper full-state figure (about 937 xBZZ per 14 days,
made for 2.6 M a day, so now a lower bound) applies, not its lower one.

**A subset** keeps the format and writes fewer contracts: the companion lists only those of
an allow-list (a token list), and a reader of a contract not listed gets "not published"
rather than a verified answer. The large tokens hold most of storage's bytes, so a token
list saves less than its length suggests; the counts per contract decide it.

## Measurements before the writers

From a copy of the nuc's database once the storage job is done (the job is not disturbed):

1. Slots per contract: the distribution, the share of contracts and slots that are small at
   `T` = 512, 1,024 and 2,048 bytes, and the 1,000 largest contracts.
2. Slot entry size: the mean value length.
3. Companion fill: contracts with storage per account bucket, and how many companions split
   at each `T`.
4. `b` per large contract by the rule above, with its buckets and path records, and how
   many need a smaller `b` for a non-branch node above the cut.
5. Re-cuts: counted by the follower from its start (it applies every block); the copy holds
   no history, so the 97,000 replayed blocks cannot be counted from it.
6. Large contracts changed per block and per slice level, with their `D` and how many fit
   form 4, from the traces of a sample of recent blocks on our own Erigon: this decides the
   slices' cost.

`T`, the split rates, the chunk counts and the subset's savings are then numbers, and this
document is updated with them before the writers.

## Out of this document

- **Which slot holds a balance.** A verified slot is a balance only if `p` is right. Two
  ways, each its own decision: a token list with each token's balance slot (a wrong `p`
  reads another proven slot), or an EVM in the browser running `balanceOf` over proven
  state (revm measured at about 400 KB gzip on top of today's 355 KB, loadable after the
  page is shown).
- **Storage at the base only** (no versions) is not proposed: the follower writes versions
  anyway, and a base-only read shows a value days old. Until the follower writes storage,
  the browser reads it at the base (`State1.storage()`, `.code()`), and the explorer shows
  ERC-20 balances at the base's block, labelled with that block (the owner's decision,
  2026-12-14, in the project chat: "yes on both", to base-block balances first and a
  fixed token list with a box for any token): an interim, not the design.

## Owner decisions

The answers are recorded here with their date, in writing; a merge alone is not one.

**Answered 2026-12-11** by the owner, in writing ("Yes. Go ahead", on the text as revised
after claude-review, 8971ed0, with the byte layout of 3f4da22): all five as recommended
below. The format as written; every contract; code now; the storage database copied at the
base block, for the storage base and the backfill; a collapse is a re-cut.

**Answered 2026-12-22** by the owner, in writing ("Approve changes", in the project's
conversation, on the text of PR 220 at e62b157): a storage chunk that does not fit one
record continues in parts (*Chunk parts*), form 0 holds at least one slot, a bucket absent
from a complete contract is empty, and the condition of form 4 as spelled out.

**Answered 2026-12-22** by the owner, in writing ("Approve", in the project's conversation,
on the text of PR 222 at ac7e3a2): when a block re-cuts a contract, as *The shape of
storage* spells out for the follower; when form 3 is written (*The follower*, "As built");
and form 4 up to 2,048 bytes instead of 512.

**Answered 2026-12-23** by the owner, in writing ("ok. do it", in the project's conversation,
on the text of PR 226 at 9edfaa7 and an explanation of it): a re-cut because a node above the
cut is no branch keeps the highest candidate, one for a smaller size starts again at its own
(*The shape of storage*).

**Directed 2026-12-24** by the owner, in writing ("Do pr239 and pr237 in the same way: client
reads both and then merge to the feature branch yourself", in the project's conversation,
after "Make the code read both. deploy that and then start uploading in the new format" and
"not immediately. when the funds are there to pay for the re-upload"): PR 237's rule for the
records a slice leaves out goes in beside the one before it, and a publisher keeps the older
one until the owner has it started with `--reuse-held-nodes` (state1-versions.md, *Below the
cut*).

**Asked for 2026-12-24 and 2026-12-25** by the owner, in writing, in the project's
conversation (issue 229, PR 238): a client that reads both formats, the old one written until
the owner has the switch made ("Make the code read both. deploy that and then start uploading
in the new format", "not immediately"), and the PR merged into the feature branch ("merge
them ON YOUR own to feature/state1-storage-versions"). **Answered 2026-12-25** by the
owner, in writing ("Yes to the 238 format", in the project's conversation, on the text of PR
238 at ecd04ca and a summary of it): *Small codes* as written: kind
48, the tree and its identifiers, the limit of 255 bytes, no code record for a small code of
a block from `codes_from` on, version kind 49 with that block, and the same tree in the next
base. Nothing is written in this format before `--pack-small-codes` is used.

1. **The format above**: two forms per contract (small inline in the companion, large cut
   at `b` bits), a contract's cut changed only by a re-cut written complete, code by hash
   and re-stamped at every base, kind 43 versions, section 7 with an inline form for small
   changes to large contracts, a backfill for the slices written before storage. Approve or
   change.
2. **Scope**: (a) every contract (recommended on Wasp, where postage is free), or (b) an
   allow-list first, such as a public token list's tokens.
3. **Code**: with storage now (recommended: about 7 M chunks a base), or later.
4. **The base's source**: copy the storage database at the base block (175 GB on the nuc,
   about an hour) before the follower starts (recommended; the backfill needs it too), or
   hold the follower until the storage base and the storage writers are done (days without
   versions).
5. **The collapse case**: a large contract whose top collapses is re-cut, written complete
   once (recommended, as above), or left unreadable at versions until a next base.
