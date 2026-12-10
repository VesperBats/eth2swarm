# state1 storage and code: contract storage and code on Swarm (format proposal)

**Status: proposal, for the owner's decision.** Nothing here is built yet. state1 publishes
the account trie: a base (state1.md) and, since PR 140, 143 and 146, a version at every
block (state1-versions.md). This document adds the two parts still *planned* there:

- the **storage tries**: the base's companion and storage records (state-on-swarm.md,
  *Base*) and the slices' storage sections (state1-versions.md, *Slices*);
- **contract code**, one record per code hash.

It fixes the formats, the rules that decide which form a contract takes, what a reader
fetches and checks, and how the base builder and the follower write them. *Owner
decisions*, at the end, lists what needs a yes before the writers are built.

The owner's decisions it builds on (2026-12-10): versions keyed by state root, one every
block; accounts first, storage later; the follower keeps its own storage tries (redb,
`src/state1/storage.rs`); the base at block 26,573,507; Wasp (simulated postage) first,
Swarm mainnet's postage as a separate question.

## What a reader gets

| Read | Proven by | Round trips after the header |
|---|---|---|
| A slot, or that it is zero | the storage trie rebuilt from the records equals the account's `storageRoot`, the account proven as today | 2 for a small contract, 3 for a large one |
| Code | `keccak256(code)` equals the account's `codeHash` | 3 for code up to 4,088 bytes, 4 for longer code (a Swarm file: its root chunk, then its data chunks) |

The counts assume nothing is split. Every split level (a ground companion, a storage
bucket that overflows, a slice's chunk below the cut) adds one round trip, as a split
account bucket does today.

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
- **Large**, with **bucket bits** `b` (0 to 28): the trie is cut like the account trie. A
  **storage bucket** holds the slots below a `b`-bit prefix of the slot key; with
  `D = ⌈b/4⌉` the bucket's top is the `2^(4D − b)` nodes at depth `D` below the prefix
  (one node for `b` a multiple of 4; two in the account trie's 23 bits). A **storage path
  record** per `(D − 1)`-nibble prefix holds the child references of the branch nodes at
  depths 0 to `D − 1` on it. `b` = 0 is one bucket, the root its top, and no path record.

Slot entries: the slot key (32 bytes, hashed) and the value as a u8 length and the value
big-endian without leading zeros (1 to 32 bytes; a zero slot is not in the trie). An entry
takes 34 to 65 bytes, about 48 on average (state-on-swarm.md's estimate; *Measurements*),
so a record holds about 85.

**Choosing `b`.** The smallest `b` at which the slots below a `b`-bit prefix average at
most 56, so that a bucket's average lies between 28 and 56 and one overflows (Poisson, at
56 against about 85) in about 0.1 % of cases; then, if needed, smaller, until every node
at depths 0 to `D − 1` on every existing path is a branch node, since a path record
describes branch nodes only. The base builder reads every slot of a large contract anyway
to write its buckets, and checks the nodes above the cut in the same pass. (The nuc
database's cached subtrees, `storage::Sub`, are cut by their own rule, `depth_for`, and do
not give `b`.)

**The form and `b` are fixed for a generation.** A contract that is large at the base keeps
its `b` until the next base. A contract that becomes large during a generation (created,
or grown past `T`) gets its `b` from its slots at the **first block at whose end it is not
small**; it stays large, with that `b`, until the next base, even if it shrinks. The
follower keeps the `b` of every contract that became large in the generation, so every
slice that covers that block, merged or not, carries the same `b`, and a reader refuses a
cover whose slices name two different `b` for one contract. Slots added below a full bucket
split it, as in the account trie. Slots removed can, in theory, collapse a branch above
the cut; the hash groups cannot say so, so the rebuilt root differs and the read fails (no
wrong answer). The follower logs it, and the next base recomputes `b`. Collapsing a branch
at depth `D − 1` means removing all but one child's slots of a subtree that held some 16 ×
40, which only the contract itself can do; *Measurements* counts whether mainnet ever did.

## Records

Kinds 38 to 45, new (state1 has 21 to 26, 30 and 35 to 37; checked against the other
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
| Version with storage, state root `R` | `keccak256("eth:<chain>:state1:version:<R>")` | `VersionRecord` (kind 43) |
| Slice `(k, h)` section 7, chunk `i` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:7:<i>")` | `StorageSliceRecord` (kind 44) |
| Slice `(k, h)`, contract `a`, section `t`, chunk `i` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:storage:<a>:<t>:<i>")` | kind 44 |
| Below the cut of such a section-0 chunk, path `P` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:storage:<a>:0:<i>:<P>")` | `StorageSliceNodeRecord` (kind 45) |
| Below the cut of a section-7 group, account path `P` | `keccak256("eth:<chain>:state1:slice:<k>:<h>:7:<i>:<P>")` | kind 44 |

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
  each child, and so on down: the base's split rule.

Every bucket of the `2^b` prefixes is written, empty ones too, and every path record.

### `CodeRecord` (kind 42)

| Field | Type | Meaning |
|---|---|---|
| `form` | u8 | 0 inline, 1 file |
| for form 0: `code` | bytes | the code, up to 4,088 bytes |
| for form 1: `length`, `root` | u32, 32 bytes | the code's length and the Swarm reference of a file holding it |

Found by the code hash, the same identifier for every base. A reader checks `keccak256` of
the code against the account's `codeHash`. EIP-170 caps code at 24,576 bytes, so a file
is at most seven data chunks and a root.

Code outlives a batch: a contract deployed years ago keeps its code. Each **base re-uploads
every code record**, the same bytes under the same identifier (a record is a function of
the code alone), stamped on the new base's batch, with the file's chunks. The follower
writes the code of contracts created during the generation on the generation's batch.
Nothing is ever written twice with different bytes.

### `VersionRecord` (kind 43)

Kind 35 with one more number per cover entry: `m` for section 7, after section 6's. 65
bytes an entry, so kind 43 holds at most 62 (kind 35 keeps 64; a cover is at most 42 at
`generation_bits` 20 outside a catch-up). A dataset that publishes storage writes kind 43
at the same identifier. **The account reader must accept kind 43 before the follower writes
one**: `vread` decodes both kinds and ignores section 7's `m` for an account read. The
follower switches to kind 43 only after a release whose reader does.

### `StorageSliceRecord` (kind 44) and `StorageSliceNodeRecord` (kind 45)

Kind 44 is the 5-byte header, a `part` byte (0 section 7, 1 a contract's own section),
then groups in ascending group key; kind 45 is kind 37 with slot entries in place of
accounts. Their content is under *Slices*.

## Slices

A slice keeps sections 0 and 3 to 6 as built. Storage adds **section 7**, cut into `m₇`
chunks on the account bucket's 23-bit prefix with section 0's placement rule and `m`
search. A group is the storage changes, in the slice, of the contracts below one account
bucket, one entry per contract that changed, sorted by account key:

- **0, small changes**: `count` and the changed slot entries, an empty value for a slot set
  to zero. Written when the contract was small at the slice's first block and still is at
  its last, and the changes fit.
- **2, small complete**: every slot at the slice's last block. Written when the contract is
  small at the end and was not at the start (created in the slice) or its changes do not
  fit.
- **1, large**: `b` (u8) and `m` (u32) for each of the contract's own sections 0 to `D`:
  section 0 its storage buckets (group key the `b`-bit prefix), section `t` from 1 to `D`
  its hash groups (group key the parent's `4(t − 1)`-bit position). These follow the
  account sections' forms and rules, with slot entries for accounts and no crown, in
  kind-44 records (`part` 1) and kind-45 records below the cut. A slice in which the
  contract became large writes every bucket complete and every group of its tries, so no
  older slice of it is needed.
- **3, gone**: the account was removed, and its storage with it.

A section-7 group that does not fit one record is split along the account key's nibbles,
as the companion is.

Merges follow the account rules: the latest value wins per slot and per child reference,
a complete form replaces what came before, and a large contract's sections merge as account
sections do.

The design's section 8 (storage hash entries) is now the large contracts' own sections 1
to `D`, so a cover names no section 8.

## Reading

After the version record, one round trip as for an account:

1. **Wave 1**, everything the address alone names: the account's records as today, the
   base's companion of the account's bucket, and the section-7 chunk of each cover slice.
   The account is proven as today. A small contract's slots are the companion's, updated by
   the section-7 entries oldest first, and the rebuilt root must equal the `storageRoot`.
2. **Wave 2**, for a large contract: the base's storage path and bucket records of the slot's
   prefix, and, from each slice whose section 7 names the contract, its chunk of each of the
   contract's sections. Rebuild the top nodes from the merged bucket, the nodes above from
   the merged groups, the root, and compare. For code: the code record of the proven
   `codeHash`.

Wave 2 fetches only slices in which the contract changed. A token that changes every block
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

### The follower

The follower already applies each block's storage changes to its database and knows the
changed slots per contract. For a block's slice and for each merge it writes the section-7
groups and the large contracts' sections from the database's views before and after, with
`slice::build`'s rules parametrised for a trie with no crown, keeps the `b` of contracts
that became large, and writes the code of the block's created contracts. It writes kind 43
versions from the first block with storage records, once a released reader accepts them,
and a release names storage only once the storage base is stored.

## Cost

Chunks on Wasp are free; on Swarm's mainnet they are the postage question.

| Part | Chunks | Basis |
|---|---|---|
| Account base (today) | about 9.5 M | built |
| Companions | 8.4 M | one per account bucket, about 2.7 contracts each |
| Large contracts' buckets and paths | about 32 to 42 M | most of the 1.69 B slots, about 40 a bucket on average |
| Code | about 7 M | 3.2 M distinct codes, 16.4 GB |
| Storage slices | about 1.7 M a day | 913 slots a block at state1-versions.md's 4.0 merge factor, with hash groups |

So a full base is about **57 to 67 M chunks**, and the writes grow from about 0.96 M a day
(accounts) to about 2.6 M. On Wasp: about 250 GB for the base and 10 GB a day, against 1.7
TB free on `/mnt/wasp`. On Swarm's mainnet this is above state1-versions.md's full-state
figure (47 to 54 M chunks at its 2.8 KB a chunk; about 567 to 937 xBZZ per 14 days): about
a fifth more, from the half-full buckets that keep splits rare.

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
4. `b` per large contract by the rule above, and how many need a smaller `b` for a
   non-branch node above the cut.
5. Removals: in the 97,000 replayed blocks, any contract whose deletions would have
   collapsed a branch above its cut.

`T`, the split rates, the chunk counts and the subset's savings are then numbers, and this
document is updated with them before the writers.

## Out of this document

- **Which slot holds a balance.** A verified slot is a balance only if `p` is right. Two
  ways, each its own decision: a token list with each token's balance slot (a wrong `p`
  reads another proven slot), or an EVM in the browser running `balanceOf` over proven
  state (revm measured at about 400 KB gzip on top of today's 355 KB, loadable after the
  page is shown).
- **Storage at the base only** (no versions) is not proposed: the follower writes versions
  anyway, and a base-only read shows a value days old.

## Owner decisions

1. **The format above**: two forms per contract (small inline in the companion, large cut
   at `b` bits, fixed for a generation), code by hash and re-stamped at every base, kind 43
   versions, section 7. Approve or change.
2. **Scope**: (a) every contract (recommended on Wasp, where postage is free), or (b) an
   allow-list first, such as a public token list's tokens.
3. **Code**: with storage now (recommended: about 7 M chunks a base), or later.
4. **The base's source**: copy the storage database at the base block (175 GB on the nuc,
   about an hour) before the follower starts (recommended), or hold the follower until the
   storage base is built (a day or more without versions).
5. **The collapse case**: accept that a large contract whose top collapses cannot be read
   at versions until the next base (recommended; to be counted), or specify a re-cut now.
