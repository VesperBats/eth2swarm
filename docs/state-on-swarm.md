# State on Swarm (design sketch, base built)

Status (2026-12-09): **the account trie's base is built**, as state1 (the PRs listed under
*What is built*, 2026-12-05/06); everything else here is **planned**. The base's
byte formats and identifiers are specified in [state1.md](state1.md), which is binding
where it differs from this sketch, and the slices are designed further in
[state1-versions.md](state1-versions.md) (for the owner's decision, nothing built). *What is
built* below says which part is which, and each section marks what is not built yet.
Figures are **estimates** unless marked *measured*. The measurements that would replace
them are listed under *Open questions*.

Ethereum's current state (accounts, storage slots, contract code) stored on Swarm, so that a
light client can read it without a full-node peer and check every value against a state
root it already holds. The intended reader is [Myotis](https://github.com/biafra23/myotis),
which reads state over devp2p snap today.

This builds on Myotis's research note
[state-on-swarm.md](https://github.com/biafra23/myotis/blob/a88a36f440845d928adc9a880d471d9c7f892206/docs/ideas/state-on-swarm.md)
(2026-11-05, "the note" below). The note measured what a block rewrites and proposed
*pages*: one Swarm chunk per interior trie node, found by the node's hash, which also
carries the node's leaf children. A *jump table* per published root returns the top four
levels in one fetch. This document proposes a different layout for the same job and
compares the two.

The design in one paragraph: the state is stored **flat**. Only the leaves (accounts and
slots) are kept, in **buckets** that each hold the leaves below a fixed key prefix, so a
bucket is a whole subtree of the trie. A reader rebuilds the subtree's hash from the
leaves and follows a short chain of sibling hashes up to the state root. Changes are
published as one **slice** per block, built from the block's access list (BAL, EIP-7928)
and merged pairwise like a binary counter, which gives the slices the shape of a Merkle
Mountain Range. A reader takes one base bucket plus a few buckets per live slice, merges
them, and checks the result against the state root from the beacon light client. A
complete state snapshot is about 15 times smaller than in the note's layout, and a read
takes two or three round trips instead of 5–8. The price is several times more bytes per
cold read.

## What is built

state1 is this design's dataset name (identifiers `eth:<chain>:state1:…`). What is built,
through PRs 78, 81, 84, 85, 87, 93, 104 and 105 (2026-12-05), with the app's handling of a
part in PR 106 (2026-12-06), is the **base of the account trie** at one block:

| Part | State | Where |
|---|---|---|
| Account-trie base: crown, path records, leaf buckets, split buckets holding their top nodes, with node records below | **built** | [state1.md](state1.md); `crates/format/src/state1/` (formats, trie), `crates/verify/src/state1/` (reader), `src/state1/base.rs` |
| Full-state dump from an Erigon archive over paged RPC, no node stopped (mainnet since 2026-12-09) | **built**; the whole-state check (a full dump through `state1-build`) is still to come | `ethswarm state1-dump-erigon`, `src/state1/erigon.rs` (PR 132) |
| Flat-state dump from a stopped geth (`geth snapshot dump`), resumable; no longer for mainnet | **built** | `ethswarm state1-dump`, `src/state1/dump.rs`; `state1-dump-dev` from `eth_getProof` on a dev chain |
| Build checked against the header's state root before anything past the bucket records is staged | **built** | `ethswarm state1-build` |
| Resumable upload, origin record last | **built** | `ethswarm state1-upload`, `src/state1/upload.rs` |
| A sixteenth of the base (one first nibble of the key) | **built** | `ethswarm state1-select`, *A part of the base* in state1.md |
| Reader: an account or its absence, proved against the state root | **built** | `ethswarm state-get account`, the step API `state1::step`, the wasm module and the explorer app |
| End-to-end test on bee-factory (flat cut only) | **built** | `scripts/e2e-bee-factory.sh` |
| On mainnet | **whole base with storage and code**, block 26,651,700, and account versions from 26,651,701 (2026-12-22); before, nibble 0 of block 26,573,507 | [mainnet-run.md](mainnet-run.md) |
| Slices, the mountain range, a version every block | **formats and reader built** (2026-12-10), the publisher planned; [state1-versions.md](state1-versions.md), *As built*, keyed by state root | `crates/format/src/state1/versions.rs`, `slice.rs`; `crates/verify/src/state1/vread.rs` |
| Storage tries and contract code | **format approved** 2026-12-11; codecs, the reader's slot and code proofs (base), the slices' storage builder, the slot read at a version, the follower's storage writer and its backfill built, run on mainnet blocks to disk only (2026-12-22); the base's storage and code are on mainnet (row *On mainnet*), no storage slice published yet: [state1-storage.md](state1-storage.md) | `crates/format/src/state1/storage.rs`, `sproof.rs`, `sslice.rs`; `crates/verify/src/state1/sread.rs`, `svread.rs` |
| Publisher that follows the chain (BALs or change sets), reorgs, handover | **planned** | — |
| Reads at the head through BALs | **planned** | — |

Where the built base departs from this sketch, the sections below say so: a split bucket
holds the trie's own nodes and node records lie below it (*Cutting the trie*); an entry
carries the whole 32-byte key; the base can sit at any block, not only on a 2^20 grid
(*Base*); and an origin record names the one base a dataset has (*Head record*). All of it
is SOCs under the publisher's one owner key; no feeds are used.

## Requirements

- **No publisher trust.** Nothing a reader accepts may rest on the publisher's word, its
  signature or its identity. Every value is checked against a commitment the consensus
  layer made. A publisher may only be able to withhold or delay.
- **What the reader needs.** Myotis reads three things, each pinned to one state root: an
  account, a storage slot, and code by its hash. It reads at the `finalized` root and at
  the head. A `latest` read must never be answered from an older root.
- **Swarm's rules**, as in the [address index](address-index.md):
  - A chunk holds at most 4,096 bytes and is paid for whole, full or not.
  - There are no queries. A reader can only ask for an address it computed itself.
  - Write once. An overwritten single-owner chunk (SOC) does not converge on one version.
  - Do not probe. A miss ends in a timeout, so every address a reader computes must exist.

## Trust

A reader accepts a value only after recomputing a keccak256 chain that ends in a hash it
already holds from the beacon light client. Everything fetched from Swarm is a hint.

| Fetched from Swarm | Accepted because |
|---|---|
| Account, or proof that it does not exist | the rebuilt trie root equals the block's state root |
| Storage slot, or proof that it is empty | the rebuilt storage root equals the `storageRoot` of the proven account |
| Contract code | `keccak256(code)` equals the `codeHash` of the proven account |
| Block access list (to reach the head) | `keccak256(BAL)` equals `block_access_list_hash` in a verified header |
| Base buckets, node records, slices, sibling hashes, head and origin records | not accepted on their own: they are inputs to the first two rows |

What follows from this:

- **A wrong hint cannot produce a wrong answer.** A forged leaf, a stale sibling hash, a
  slice left out of the head record or a faulty merge all change the recomputed root. The
  read then fails and falls back to another publisher or to snap.
- **Completeness is proven, not claimed.** The hash of a subtree commits to exactly the
  leaves below it. A reader that reproduces the hash knows it has all of them, so "this
  account does not exist" and "this slot is zero" are proven like any other value. (The
  address index cannot do this; a state trie can.)
- **The publisher signs nothing that matters.** The SOC signature and the postage stamp
  are Swarm's write and payment controls. The publisher's key decides where chunks are
  found, not whether they are right.
- **No publisher-made anchor.** A root over the slices (the Merkle Mountain Range's own
  root) would be the publisher's word, so no reader relies on one. See *Where the Merkle
  Mountain Range fits*.
- **What a publisher can still do:** withhold data, publish late, or publish garbage,
  which is detected. That is a liveness risk only.

The state roots come from headers the beacon light client vouches for: the finalized
block and the optimistic head, as Myotis's `ExecAnchor` holds them today.

## Layout

### Cutting the trie

A node's *depth* is the number of nibbles on its path, so the root is at depth 0. The
account trie is cut at fixed depths, which needs a branch node at every cut depth. On
mainnet every node down to depth 5 is a full branch node with 16 children: *measured* on
499 random paths, below. With about 26 accounts below every depth-6 node, a depth-5 node
that is not a branch is practically impossible. The cut for mainnet today:

| Tier | What it holds | How it changes |
|---|---|---|
| Crown | the hashes of all 256 nodes at depth 2 (8,192 bytes); the root follows from them | about 85 % of the hashes per block (the note counts about 220 of 256) |
| Upper | the 16 child hashes of a node at depth 2, and of a node at depth 3 | about 85 % of the depth-2 groups and 11 % of the depth-3 groups per block |
| Middle | the 16 child hashes of a node at depth 4 | a few hundred groups per block |
| Lower | the 16 child hashes of a node at depth 5 | a few hundred groups per block |
| Leaf bucket | the accounts below a 23-bit prefix: two neighbouring depth-6 subtrees, about 53 accounts | when one of its accounts changes |

A reader needs one group of 16 hashes per level on its key's path, four groups in all,
plus the crown and one leaf bucket.

Built as state1's **mainnet cut** (`bucket_bits` 23, `crown_depth` 2, `path_depth` 5): the
crown is three `CrownRecord`s, the four groups of a path are one `PathRecord` per 5-nibble
prefix, and a leaf bucket is a `BucketRecord` per 23-bit prefix. The builder checks that
every node down to depth 5 is a branch node and refuses a state that breaks it. A small
chain whose root's children are leaves (bee-factory's Anvil) takes the **flat cut**
instead: one bucket for the whole trie, no crown and no path records. The head record
names the cut, and a reader accepts exactly these two (state1.md, *The cut*).

**The depths are parameters of a chain and a generation**, and the head record names
them. Sepolia's account trie has full branch nodes down to depth 5 as well, but only
about 10 accounts below a depth-6 node (*measured*, below), so its buckets take a 22-bit
prefix. On mainnet a bucket holds about 53 accounts and a record takes about 80 with the
whole key in each entry (state1.md). For an even spread of keys that is about 0.02 % of
the buckets split today and about 12 % once the account count has grown by a third
(Poisson tails; this sketch first said 2 %, for 87 accounts a chunk). A later generation then cuts at 24 bits: every
base is written anew anyway. As built, a reader accepts only the 23-bit mainnet cut and
the flat cut; a 22- or 24-bit cut is a new cut in the format, *planned* with the chain or
generation that needs it.

**A bucket that does not fit in a chunk is split, not paged.** As built (state1.md,
*Split buckets*), its record then holds the RLP of the trie nodes at its top (the two
depth-6 nodes) in place of the leaves, and every child of a node held in a record is a
**node record** at the child's nibble path: a branch's children one nibble down, an
extension's child at the end of its nibbles. A node record holds the accounts below its
path if they fit, else the node itself, and so on down. The records follow the trie's own
paths, extension nodes included, so the rule needs no assumption about the shape below
the cut. (This sketch first proposed hash groups and sub-buckets with a longer prefix;
state1.md replaced them.) The reader learns of a split from the record it fetched, so it
never asks for one that may not exist, and pays one more fetch per extra level.

Paging, as in the address index, would keep such a bucket writable but would not bound
what a reader pays. A reader has to hold every leaf of the subtree it rebuilds, and anyone
can force an overflow: an address whose hash falls below a chosen 23-bit prefix costs
about 2^23 hashes and a transfer of 1 wei (21,000 gas). In a paged bucket, 10,000 such
accounts would add about 470 KB to every read below that prefix, and nobody could remove
them. In a split bucket they add two or three levels, because every further level costs
the attacker 16 times more hashes. The trie itself answers the same attack the same way,
with a longer path.

*Planned:* the same rule is to cover companion and storage buckets, where slot keys can be
ground through token transfers to chosen addresses. A bucket that overflows within a
generation is to be split in the slices too. This sketch had the slice carry the hash group
of the new level and slice buckets paged by key; state1-versions.md instead cuts each
slice section into ranges on group boundaries and takes an overflowing bucket below the
cut, with records along the trie's paths, as in the base (its *Slices*, *Below the cut*).

Accounts are stored in snap's slim form (an empty `storageRoot` or `codeHash` is left
out). As built, each entry carries the whole 32-byte key, not only the bytes the prefix
leaves, and a u8 length before the slim account. Interior trie nodes are stored nowhere,
except at and below a split bucket: the reader rebuilds them, inside an unsplit bucket from
the leaves, above it from the path record and the crown. A split bucket's record holds its
two depth-6 nodes in the mainnet cut (the root in the flat cut), and the node records below it hold further nodes where the accounts do not
fit one record.

**Storage tries** (*planned*, not specified) are to be cut the same way, each with its own bucket depth, because their
sizes differ by eight orders of magnitude. A small trie goes whole into a *companion
bucket*, which it shares with the other small tries below the same account-key prefix. A
large one gets leaf buckets at the depth that fills a chunk, and hash groups for every
level above. It has no crown: its root is the `storageRoot` in the account, which the
reader has already proven. The bucket depth of a contract is recorded beside its account
in the base.

**Code** (*planned*) is to be stored once per code hash, as in the note: the code itself if it fits in a
chunk, else a reference to a Swarm file. Built otherwise for short codes, once the follower
is told to: one of at most 255 bytes that a block after the base brings is packed with others into the block's slices
(state1-storage.md, *Small codes*).

### Base

A *generation* `g` starts with a base: the complete flat state at one finalized block
`S`. Every address is computed from the key alone. As built, every object is a SOC under
the publisher's owner key, its identifier the keccak256 of a name under
`eth:<chain>:state1:<S>:…` (state1.md, *Identifiers*):

| Object | Found by | Content | State |
|---|---|---|---|
| Leaf bucket (`BucketRecord`) | `S`, 23-bit key prefix | the accounts below the prefix, at block `S`; or, split, the two depth-6 nodes | built |
| Node record (`NodeRecord`) | `S`, nibble path | below a split bucket only: a trie node, or the accounts below it | built |
| Path chunk (`PathRecord`) | `S`, 5-nibble key prefix | the four hash groups on that path, at block `S` (2,048 bytes) | built |
| Crown (`CrownRecord` × 3) | `S`, part 0 to 2 | the 256 depth-2 hashes at block `S` (8,192 bytes in three chunks) | built |
| Companion bucket | generation, 23-bit key prefix | the whole storage of every small contract below the prefix | planned |
| Storage bucket, storage path chunk | generation, account hash, slot-key prefix | the same as the leaf bucket and path chunk, for one large storage trie | planned |
| Code | code hash | the code | planned |

A path chunk repeats the upper groups of its neighbours. That costs about a million
half-full chunks, about a tenth of the accounts' base, and saves the reader three fetches.

Nothing in a base is ever rewritten. Its identifiers carry `S`'s number, not its hash, so a
base is built only after block `S` is final.

**Where `S` sits.** This sketch put `S` on a grid, a multiple of 2^20. The built head
record carries `generation_bits` and accepts 0, 16 or 20, with `S` a multiple of
`2^generation_bits`; 0 is a one-off base at any block. The explorer's week and the
mainnet run use 0 (owner's decision 6 of the [explorer plan](explorer-follower-plan.md),
2026-12-05): the mainnet base is at block 26,573,507, the block zbox's geth had finalized
when the dump ran ([mainnet-run.md](mainnet-run.md)). The generation length for a dataset
that follows the chain is **open**: state1-versions.md (2026-12-07) recommends 2^18 blocks
(about 36 days) and its `VersionRecord` allows 16, 18 or 20. A later run of
`scripts/state1-cost.py --generation-bits 13,14,15,16,17,18,19,20 --price 212020
--upload-rate 130` (2026-12-09: that day's postage price from the nuc's Bee, one day of
slack; per 30 days, where state1-versions.md quotes xBZZ per 14 days at the price of
2026-12-07) found 2^17 (about 18 days) cheapest for accounts only, about 345 xBZZ a month
with a new batch at most daily, with 2^16 and 2^18 within about 4 % of it and 2^20 about
16 % above. That run postdates state1-versions.md's recommendation, whose own table
already lists 2^16 at 167 xBZZ per 14 days against 169 for 2^18. The owner has not
decided. A length other than 0, 16 or 20 also needs the reader's check widened.

*Planned:* the next generation's base is to be produced by the top merge of the slices
(below), not by a second state dump. Until slices exist, every base comes from a dump.

### Slices

*Planned, nothing built.* [state1-versions.md](state1-versions.md) (2026-12-07) fills this
section in for the account trie: its sections, how they are cut into chunks, their
identifiers and the overflow rule. Where the two differ, it is the later design.

A slice holds what changed over a range of blocks, as of the range's last block:

- **Leaf entries:** key and new value of every account and slot that changed. A slot set
  to zero and an account removed from the trie are entries with an empty value.
- **Hash entries:** for every hash group that changed, its changed members: key prefix and
  new child reference.
- **The crown** at the range's last block.

Entries are bucketed by key range, in sections that follow the tiers above, so that a
reader fetches at most one bucket per tier: one or two buckets from a slice of a few
blocks, up to four from a slice of months. A group is never split across buckets.

A reader that merges the base with the slices up to block `N`, newest first and latest
value wins, holds the leaf bucket and the four hash groups exactly as they are at `N`.

Hash entries are what make this cheap. A changed branch node is about 360 bytes on
average, but it differs from its predecessor in one child. The entry that says so is
about 36 bytes.

### The mountain range

*Planned, nothing built.*

The slice of one block is a leaf. Two neighbouring slices of equal length are merged into
one of twice the length, latest value wins, exactly like the slices of the address
index. Slices are aligned to absolute block numbers and belong to no generation. The live
slices are the peaks of a Merkle Mountain Range over the blocks since `S`, and the
*cover* of `(S, N]` has one slice for every set bit of `N − S`: at most 20 within a
generation of 2^20 blocks (146 days), 10 on average.

Large merges run in the background while readers keep using the slices they replace (the
`pending` mechanism of the address index).

**Handover.** When the last block of a generation is final, the top slice, of all 2^20
blocks, is merged with the base into the base of the next generation, at `S + 2^20`.
Uploading it takes days: 3 at 200 chunks a second, 19 at 30. Until it is complete,
head records keep naming the old base, and the cover is the top slice plus the slices
after it: up to 21, and more buckets per read than the estimates below assume. The
first head record after that names the new base and drops the top slice. The slices
after it stay as they are.

A slice's address contains the hash of its last block. A slice built on a block that is
later reorganized away is therefore simply never asked for again. Slices can be
published before their blocks are final.

### Head record

One record per published block, found by the **block hash**: it lists the generation,
its cut depths and the cover (level, index, last block hash and bucket counts of each
live slice, and the pending merges). A reader that holds a verified header fetches the
record for its hash and can then compute every other address.

The record is a hint like the rest. A record that names the wrong slices leads to a read
that fails.

**As built** (state1.md, *`HeadRecord`*), the head record is found by the block hash and
names the block, `S`, `generation_bits` and the cut's three depths; its `cover` must be 0,
since there are no slices, and the base's one head is the head of `S` itself. Beside it
the base writes an **origin record**, found by the chain alone, which names `S` and its
hash: the one base a dataset has, so a reader knows which header to verify first. The
origin is written last, so a reader that finds it may rely on the rest. A key publishes
one base, and a new base takes a new key.

*Planned:* for a dataset that follows the chain, state1-versions.md replaces the head
record with a `VersionRecord` found by the **state root**, which names the cover, and adds
a `ReadyRecord` per slot that names the newest stored version, so that a reader never
probes (*Open questions*).

## Reading

An account at block `N`, whose state root `R` the reader holds:

1. Fetch the head record for `N`'s block hash.
2. In one parallel wave, fetch the base path chunk and leaf bucket, the crown of the
   newest slice (the base's, if the cover is empty), and from every slice in the cover
   the buckets its key falls in.
3. Merge, newest first: the leaf entries into the leaf bucket, the hash entries into the
   four groups.
4. Rebuild the bucket's subtrees from the leaves, put their hashes into the lowest group,
   hash that group's branch node, and so on up through the crown to the root.
5. If the result equals `R`, the account, or its absence, is proven. If not, the read has
   failed and nothing is returned.

That is two round trips: the head record, then the wave.

**As built,** with no slices, the read is state1.md's *Reading an account*: the origin
record (then header `S`, verified through blocks1, whose state root is `R`), the head
record for `S`'s hash, and one wave of the three crown records, the path record of the
key's first 20 bits and the bucket record of its first 23 bits. Below a split bucket the
reader walks its key's path through the node records, one fetch per level, each node
checked against the reference its parent holds. It rebuilds up through the path record
and the crown, and the result must equal `R`. A cold read is seven records when no split
is in the way; the crown, path and bucket records never change, so a reader caches them.
The wasm module and the explorer app read this way, through the step API `state1::step`.
`ethswarm state-get account` runs the same steps, but takes header `S` from `--rpc` and
checks its hash against the origin's (state1.md, *Running it*): its `R` rests on that
node, not on blocks1.

*Planned:* storage slots and code.

A storage slot repeats steps 2–5 inside the storage trie and compares with the account's
`storageRoot`. That is a third round trip, unless the reader has cached the contract's
bucket depth. In a slice, a contract's slot entries follow its account entry, so for a
small trie they are usually in a bucket the reader already has. Code is one fetch, or a
file.

Buckets of old slices never change, so a reader keeps them. A repeat read of the same key
one block later fetches only the newest slice's buckets.

### What a read reveals

Whoever serves a chunk learns its address, and the addresses are computed from the key:

- A base leaf bucket hides an account among the others below its prefix: about 53 on
  mainnet, fewer in a split bucket.
- A slice bucket covers a wider key range, the wider the smaller the slice.
- The address of a storage bucket of a large trie contains the account hash, so it names
  the contract, and its prefix narrows the slot.

A storer neighbourhood sees one of these. The Bee node or gateway a reader uses sees all
of them and can intersect them down to one base bucket. That is less than a snap request
shows a peer (the exact key), and more than a head read from BALs shows (nothing). A
reader that cares runs its own Bee node, as with the address index.

### Reads at the head

*Planned, nothing built.*

Publishing lags the chain by the time it takes to upload a slice, and a reader must not
probe for a head record that may not exist yet. So a head read takes two steps:

1. Read the key from Swarm at a block a few below the head, verified against that
   block's root.
2. Apply the block access lists from there to the head, each checked against its header.
   A BAL carries the new balance, nonce, code and slot values, so the value at the head
   follows without another proof.

Myotis's follower already does step 2, starting from a snap proof. Starting from Swarm it
needs a few BALs, if publishing keeps within a few blocks of the head. Starting from the
finalized root, as in the note, it needs 64–96 of them, 6–9 MiB.

Before Amsterdam there are no BALs, so nothing carries a Swarm read up to the head.
`latest` reads then stay on snap. Swarm serves `finalized` reads and reads pinned to a
block that is already published.

## Publishing

**As built, the base only** (state1.md, *Publishing*):

- `state1-dump-erigon`: since 2026-12-09 the source for mainnet, as no node that feeds
  Swarm may be stopped (owner's rule): the accounts, storage and code at `S` from the nuc's
  Erigon archive over paged RPC, storage roots rebuilt, resumable, into the same dump file
  (state1.md, *Publishing*). Checked on samples against geth; the first full dump has not
  been through the build yet.
- `state1-dump`: a complete flat dump of the account trie at `S`, from `geth snapshot
  dump` of block `S` on a stopped geth (zbox's, for mainnet: stopped for about 40
  minutes), in key order and resumable. On a dev chain, `state1-dump-dev` reads the
  accounts through `eth_getProof`. (Issue 52's plan named a helper over Erigon's
  database; geth's own dump was chosen instead, owner's decision 2026-12-05,
  explorer-state-options.md, *The flat-state source*.)
- `state1-build`: the bucket records, split where needed, the path records and the crown,
  staged in files. The root they rebuild must equal header `S`'s state root before
  anything past the bucket pass is staged (the flat cut: before anything is written); a
  mismatch stops it.
- `state1-select --nibble <n>`, optional: a sixteenth of the done build, for a node that
  cannot hold all of it. Every record is the whole base's, so a key in the part is proved
  exactly as in the whole. Mainnet ran nibble 0 only until 2026-12-22; an app that reads a part names
  the nibble in its configuration and shows no balance outside it.
- `state1-upload` of the base or the part: through the chunk sink to a Bee node in a
  fixed order, buckets and node records, path records, crown, head, and the origin last.
  Before the origin it fetches every record back and sends one that cannot be fetched
  again. Every record is deterministic, so a resumed upload rewrites byte-identical
  chunks. It locks the staged base, so no part is selected from it while it runs.

`state1-dump-erigon`, `state1-dump`, the build's bucket pass and the upload resume after a stop (state1.md,
*Running it*); a stopped `state1-dump-dev`, the build's pass after the buckets and a
stopped select are run again whole. The rest of this section, the
publisher that follows the chain, is *planned*.

From Amsterdam on, the publisher needs neither an execution client's database nor an EVM:

1. Follow headers and BALs over devp2p (eth/71 or snap/2).
2. Apply each BAL's new values to its own copy of the leaf buckets, and remove the
   accounts the protocol removes (a BAL carries values, not removals).
3. Recompute the hashes of the touched buckets and of every group above them.
4. Compare the resulting root with the header's state root. Equality proves that the
   slice is right. This step also yields the new storage roots, which a BAL does not
   carry.
5. Upload the block's slice, then the head record, then any merge that is due.

The publisher's working data is the layout itself: the flat buckets and the hash groups.
A second publisher, or an auditor, can rebuild any slice from one BAL and any merge
from its two halves. That is a way to find a broken publisher early. Readers do not
depend on it.

Before Amsterdam the changed keys come from a tracing node (`debug_traceBlockByNumber`,
prestate tracer in diff mode), as in the note's churn script.

The first base needs the complete flat state at one block, from a node's snapshot. Every
later base comes out of the top merge.

## Where the Merkle Mountain Range fits

- **It fits the time axis.** It gives the slices their shape: which ones exist, how any
  range since the base is covered by a logarithmic number of them, and how a reader that
  is `d` blocks behind catches up with `⌈log2(d + 1)⌉` slices. It also makes history a
  retention choice (see *Options*).
- **Its root is not a trust anchor.** An MMR root is a commitment by whoever built it. The
  consensus layer commits to three things here, and readers use only those:
  - the state root in every header;
  - the BAL hash in every header, from Amsterdam on;
  - the beacon chain's own accumulators (`historical_summaries`), for the header of an
    old block.
- **It cannot commit to the state itself.** An MMR over state writes cannot prove that a
  value is the latest one, which needs a proof that no later write exists. The trie root
  proves exactly that.

So the state root verifies, the BAL feeds the publisher and carries reads to the head,
and the mountain range arranges the slices.

## Numbers

### Measured

The account trie, sampled on 2026-11-17 at mainnet blocks 26,435,419 and following,
on the geth 1.17.7 full node the README names as the default `--rpc`:
`scripts/trie-shape.py` asks `eth_getProof` for random addresses, each of which returns
the nodes on the path of a random key (500 requests, one timed out).

| Depth | Paths with a branch node there | Occupied child slots, mean | Node size, mean |
|---|---|---|---|
| 0–5 | 499 of 499 | 16.00 of 16 (every node full) | 532 B |
| 6 | 499 of 499 | 12.92 | 433 B |
| 7 | 230 | 2.61 | 103 B |
| 8 | 6 | 2.00 | 83 B |

- A path has 7–10 nodes, 7.9 on average, 3.7 KB. (These are proofs of absence; the note
  measured 8.9 nodes for existing accounts.)
- 12.92 of 16 slots occupied at depth 6 means about 1.65 accounts per slot: about 26
  accounts below a depth-6 node and about 440 M in all, in line with the 430 M below.
- 209 paths ended at the leaf of a neighbouring account, which gives a sample of real
  accounts: 49 have code, 11 have storage. In slim form they take 4–68 bytes, 16.1 on
  average, against 107 bytes for the full leaf node.

The same script on Sepolia, on 2026-11-17 at blocks 12,155,236 and following, through a
public RPC endpoint, 300 paths:

| Depth | Paths with a branch node there | Occupied child slots, mean | Node size, mean |
|---|---|---|---|
| 0–5 | 300 of 300 | 16.00 of 16 (every node full) | 532 B |
| 6 | 300 of 300 | 7.20 | 250 B |
| 7 | 33 | 2.15 | 88 B |

- 7.20 of 16 slots occupied means about 0.6 accounts per slot: about 10 accounts below a
  depth-6 node and about 160 M in all.
- 98 paths ended at an account leaf: 60 have code, 12 have storage; 29.9 bytes in slim
  form on average.

The built base's nibble 0 on mainnet, at block 26,573,507 (state root `0xe88861ad…6cfd`,
2026-12-06/07; [mainnet-run.md](mainnet-run.md)): a sixteenth of the key space.

| Records | Nibble 0 | Whole base (×16, estimate) |
|---|---|---|
| Bucket records | 524,288 (2^19) | 8.4 M (2^23) |
| Node records, below split buckets | 3,634 | about 58,000 |
| Path records | 65,536 (2^16) | 1.0 M (2^20) |
| Crown records | 3 | 3 |
| Head and origin | 2 | 2 |
| **Total** | **593,463** | **about 9.5 M** (state1.md: about 9.4 M, with 50,000 node records; its rows also sum to about 9.49 M) |

- The node records are about 0.6 % of the part. Times 16 that is somewhat more than
  state1.md's estimate of about 50,000 for the whole base (some 1,800 split buckets for an
  even spread of keys), which expected more where contracts with long slim accounts
  cluster; one nibble need not be typical of the other fifteen.
- The store phase ran at about **108 chunks a second** on the nuc's Bee node, beside the
  explorer's other uploads: 589,362 chunks (one record is one chunk) stored in 5,437
  seconds from the process's start (state1-versions.md), a progress line of the unit's
  log, not its total, and before the RPC outage, which came during the fetch-back. The log ends with all 593,463 records
  stored and 593,462 fetched back, every one but the origin, which is written last. The
  whole run, fetch-back and an RPC outage included, took about 8 hours
  ([runbook.md](runbook.md)).
- The part is on one immutable depth-22 batch. A whole base is sized at depth 25 by the
  half-full rule (state1.md) or 24 at 90 % fill (state1-versions.md).

Inputs taken from the note (measured there on 2026-11-05, or cited from ethPandaOps):

| | Mainnet |
|---|---|
| Accounts / storage slots | 430 M / 1.69 B |
| Account-trie / storage-trie nodes | 597 M (73 GB) / 2.29 B (247 GB) |
| Distinct contract codes | 3.2 M, 16.4 GB, about 7 M chunks |
| Changed per block | 494 accounts, 913 slots |
| New trie nodes per block | 7,397 (account trie 3,122, storage tries 4,275), 2.5 MiB |
| Distinct accounts changed per 32 blocks | about 8,300 |
| BAL size per block, compressed | about 92 KiB |
| Swarm's unique capacity | about 4.3 B chunks |

The head header of the same node (block 26,435,321) has no `block_access_list_hash`:
Amsterdam is not live on mainnet.

### Estimates

**Base.**

| Part | Derivation | Chunks |
|---|---|---|
| Account buckets | 2^23 buckets of about 53 accounts, about 49 bytes each as built (32 of key, 1 of length, 16 of account): 2.6 KB | 8.4 M |
| Account node records | below split buckets; 3,634 measured in nibble 0 | about 0.06 M |
| Account path chunks | 16^5 | 1.0 M |
| Storage and companion buckets | 1.69 B slots × about 48 bytes, at 2.8 KB per chunk; more if the small tries pack badly | about 29–35 M |
| Storage path chunks | one hash per bucket and level above it | about 2–3 M |
| Code | from the note | 7 M |
| **Total** | | **about 45–55 M** |

That is a little over 1 % of Swarm. The slot size and the split between small and large
storage tries are guesses. The account rows are what state1 builds: about 9.5 M chunks,
extrapolated from nibble 0 (*measured*, above). Since 2026-12-22 the whole base of block 26,651,700 is on mainnet Swarm (9,502,712 account chunks).

The slice and upload figures below are for the planned slices. state1-versions.md
recomputes them for its own layout, accounts only and with storage, and prices them.

**One block's slice.**

| Part | Derivation | Size |
|---|---|---|
| Account entries | 494 × about 60 bytes | 30 KB |
| Slot entries | 913 × about 50 bytes | 46 KB |
| Account-trie hash entries | about 1,940 changed nodes below the crown × 35 bytes | 68 KB |
| Storage-trie hash entries | very rough: about 1,500 × 40 bytes | 60 KB |
| Crown | | 8 KB |
| **Total** | | **about 210 KB, 85 chunks** |

The chunk count assumes the address index's bucket target of 2.8 KB (76 chunks) and a
partly filled last bucket in each section.

**Upload.** 85 chunks per block are 0.61 M chunks a day at the leaves. Above them the
publisher writes what the address index writes: only the slice a cover gains, so a block
is rewritten in about half of the levels, not in all of them. Merged slices also shrink
where writes repeat. How much is not measured for this layout. The note's nearest
figures are for 32 blocks: the distinct changed accounts are about 52 % of the per-block
changes summed, the new trie nodes 57 %. Assuming slices shrink to about half at 32
blocks, a fifth at one day and a twentieth at a generation, the merges add about 3.3
times the leaves. With every block's own slice uploaded first, the total is **about
2.6 M chunks a day**, 30 a second (extrapolated from 362 mainnet blocks on 2026-12-22: about 3.0 M or more,
[state1-storage.md](state1-storage.md), *Cost*). [state1-versions.md](state1-versions.md) (2026-12-07)
computes the same rule with measured slice sizes: about 3.4 times the leaves for the
account trie, 4.0 with storage. The base adds 45–55 M chunks once per generation, in
a burst (see *Handover*). Only the cover is live, so old slices expire, in postage
batches grouped by lifetime as in the address index.

**Read.**

| Read | Chunks | Round trips |
|---|---|---|
| Account, nothing cached | about 30 on average, up to about 60 (roughly 60–130 KB) | 2: the head record, then one wave |
| Slot in a large storage trie, nothing cached | about as much again | 1 more |
| Slot in a small storage trie | the companion bucket, and few slice buckets beyond the account's | 1 more |
| Same key again, `d` blocks later | the buckets of up to `⌈log2(d + 1)⌉` new slices | 2 |

A slice costs 2 buckets up to roughly 2,000 blocks, 3 up to roughly 64,000 and 4 above
(the limits move with how much merged slices shrink). The average assumes that half of the
20 levels are present. The base adds a path chunk and a leaf bucket, the crown three
chunks. The byte figures assume about 2 KB per chunk: buckets with leaf entries near
2.8 KB, buckets with only hash groups about 1 KB. All of them assume buckets that are
not split.

### Compared with the note's layout

| | Pages by node hash (the note) | Leaf buckets and slices (this document) |
|---|---|---|
| Verified against | state root | state root |
| Base snapshot | 0.76 B chunks, 18 % of Swarm | about 45–55 M chunks, a little over 1 % (the published one: 80.8 M, about 1.9 %) |
| Upload | 24.7 M chunks a day (per epoch) | about 2.6 M chunks a day (per block); 3.0 M or more from 362 mainnet blocks |
| Stored over time | grows with every published root that is kept | one base plus the live slices; the rest expires |
| Account read, cold | about 5 fetches, one after another | about 30 chunks in 2 round trips |
| ERC-20 balance, cold | about 8 fetches, one after another | about 60 chunks in 3 round trips |
| Keys ground into one subtree | the path grows by a node per 16-fold attacker effort | the same, with split buckets: one fetch per extra level |
| Historical state | every published root that is kept | none, unless old bases and inner slices are kept (see *Options*) |
| Publisher needs | a node with proofs or a full trie copy | headers and BALs, from Amsterdam on |

This layout spends reader bandwidth to save network capacity and round trips.
A cold `eth_call` that touches 50 keys fetches about 1,500–3,000 chunks. That is
10–20 s of the free allowance the note measured (about 140 chunks a second), against a
few hundred chunks for pages. Whether the trade is right depends on the per-chunk latency
and on how much a reader keeps cached, both unmeasured.

## Options

- **Fewer slices per read.** Merging four or eight slices at a time, or keeping one slice
  per level and rewriting it as it grows, shortens the cover and raises the upload. A
  shorter generation does the same. These are parameters, to be set from measurements.
- **Historical state.** As described, nothing older than the live cover can be read: an
  old base expires with the slices it belonged to. A read at an old block `X` needs the
  base of `X`'s generation and the cover of `(S, X]`, which is the set of peaks as they
  were at `X`. Keeping every base, and every slice above a chosen length instead of only
  the current peaks, keeps the state readable at that granularity: every epoch, every
  day. The cost is one base per generation (45–55 M chunks every 146 days, about 3 % of
  Swarm a year) plus the kept slices, at most 0.3 M chunks a day for each level kept. The
  old header must then be verified through the beacon chain's accumulators, which is the
  [block store](soc-block-store.md)'s job; proofs for it can be stored on Swarm as hints.
- **BAL archive.** Storing the BALs themselves costs about 23 chunks per block, 60 M a
  year, and keeps slices rebuildable after execution peers have dropped them. How long
  peers keep BALs is not checked here.

## Open questions

- **Storage tries with irregular shapes.** The top of the account trie is always full
  branch nodes, so fixed depths work. A storage trie can have an extension node or a
  single leaf across a tier boundary, and slots can be deleted. The layout needs a rule
  for such tries: per-trie depths that follow the actual shape, or hash entries that carry
  an extension's path. Until that rule exists the design covers the account trie only.
- **Removed accounts.** The BAL-driven publisher has to derive which accounts a block
  removed (an account left empty, a contract created and destroyed in one transaction)
  from the protocol's rules. A mistake shows as a root mismatch in its own check, so it
  stops the publisher but cannot mislead a reader.
- **Embedded nodes.** A child shorter than 32 bytes is embedded in its parent, not
  referenced by hash. It occurs in storage tries only. Hash entries must carry the child
  reference exactly as the parent holds it. (Account-trie nodes are never shorter than 32
  bytes; state1's reader refuses an embedded reference there.)
- **Finding the newest published block without probing.** The reader asks for the head
  record of a block a few below the head. How many depends on the upload lag. A record
  found by block number would be overwritten on a reorg, which the write-once rule
  forbids. The built base sidesteps it with one origin record per dataset;
  state1-versions.md proposes a `ReadyRecord` per slot naming the newest stored version
  (*planned*, for the owner's decision).
- **Reader cost.** A cold `eth_call` is far more expensive than with pages (above).
  Fewer slices per read, a warm cache and BAL following for watched accounts reduce it;
  by how much is open.
- **Split buckets.** Settled and built for the base of the account trie
  ([state1.md](state1.md), 2026-12-05): a split bucket holds the trie's own nodes, node
  records hold what lies below, and a reader pays one record per extra level. A slice
  writes the nodes that the state before it does not hold (state1-versions.md, *As built*, *Below the cut*), and
  storage tries follow the same rule (state1-storage.md, *Slices*).
- **Generation length.** 2^16 to 2^20 blocks; see *Base*. The owner's decision.
- **Measure before building:**
  1. Entry sizes and bucket fill, from a full flat-state dump: accounts, slots, and the
     size distribution of storage tries. The account dump exists (`state1-dump` of block
     26,573,507) and nibble 0's record counts are above; slots and storage tries are not
     measured.
  2. How much merged slices shrink at 2^5 … 2^20 blocks, and the share of the state that
     changes within one generation. Both set the upload and the size of the live slices.
     state1-versions.md fits the distinct written accounts up to a week (`494 · n^0.84`);
     longer ranges are extrapolated.
  3. Upload throughput, and how soon a pushed chunk can be fetched from another node. This
     decides how close to the head Swarm can serve. Throughput was measured once, 108
     chunks a second (above); the fetch delay is not measured.
  4. Per-chunk latency and miss rate from a phone, as in the note.
- **Proof of concept on Sepolia**, as the note proposes: Amsterdam is live there, so the
  BAL-driven publisher and the head reads can be tried end to end.
