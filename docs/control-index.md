# The control index `control1`: which contracts an address can act on

Status: **format, builder and readers built** (2026-12-26); nothing is published yet. The
first kind of control is the ownership of a Safe.

"Which Safes do I own?" has no answer in the other datasets:

- A Safe's owners are in its storage, not in its events: before version 1.3.0 its creation
  emits no event that names the first owners.
- [`addr1`](address-index.md) returns the transactions an address appears in, not contracts,
  and its scan of argument words does not find an owner that a contract wrote.
- [`state1`](state1.md) proves that an address owns a given Safe, but one has to know the Safe.

`control1` is the missing direction: from an address to the contracts it controls. The index
is a hint, as `addr1` is: it says where to look, and the reader proves each entry against
the chain's state (*Client lookup*).

Its entries are generic. An entry is a contract and a **kind** of control, so another kind
(*Kinds that may follow*) adds entries, not another dataset.

## The rules

**The key** is the address that controls: an account or a contract. Its entries are pairs
(contract, kind), sorted, each once. Nothing else is stored: a Safe's threshold, version and
other owners are read with the proof.

**Kinds and rules.** A kind is one byte (never 0); the rule by which it is detected has a
version (16 bits). The base and each head list the kinds they cover with their rules. Adding a
kind or changing a rule needs a new base. A reader leaves out entries of kinds it does not
know and says which kinds the index covers, so "nothing found" is not read as "controls
nothing".

| Kind | Name | Rule version | What it means |
|---|---|---|---|
| 1 | `safe-owner` | 1 | the address is an owner of the Safe |

**Finalized blocks only,** in units of 64 blocks, as `addr1`. Unit `u` is blocks `64·u` to
`64·u + 63`. An index "at `N` units" is of the state after block `64·N − 1`. What happens
between two unit ends does not show: only the state at unit ends counts.

**A base at `B` units** lists every pair that holds after block `64·B − 1`, and nothing else.

**Slices** are counted from their base: slice `(L, i)` covers the units `B + i·2^L` up to
`B + (i + 1)·2^L`. It lists each pair that holds at its last unit's end and whose current
uninterrupted run, seen at unit ends, began inside the slice. There are no removals: a pair
that ended stays in the base or in an older slice until the next base, and the reader's proof
drops it. An owner removed and added again is listed by the slice in which it came back.

A head at `N` units on base `B` reads the base and the slices of the binary representation
of `N − B` (`cover` in `addr1`'s terms: at most one per level). Together they list every pair
that holds at `N`: a pair that began before `B` is in the base, and one that began after it is
in the slice its run began in, since it still holds at that slice's end.

**Every record follows from the chain and `B`,** not from when or in which steps the
publisher ran, but for the contracts a base says it leaves out (*The first state*). A
stopped run so writes the same bytes again, and another publisher can check a base.

**A new base** comes every 3,375 units (30 days) unless the publisher says otherwise. It
drops what has ended and keeps the slices few. It is written whole before the first head that
names it. Its slices start anew, so every identifier but the head's names the base.

### Kind 1: owner of a Safe

A Safe is a small proxy contract; its storage has the same layout in every version from 1.0.0
to 1.5.0:

| Slot | Holds |
|---|---|
| 0 | the singleton: the contract whose code the proxy runs |
| 2 | `owners`, a mapping used as a linked list: `owners[0x1]` is the first owner, `owners[a]` the one after `a`, the last points back to `0x1`. The slot of `owners[a]` is `keccak256(a ‖ 2)`, both as 32 bytes |
| 3 | the number of owners |
| 4 | the threshold |
| 5 | the nonce |

The rule, version 1:

1. The whole word in slot 0 is the address of a **listed singleton**. The list is the mainnet
   part of [safe-global/safe-deployments](https://github.com/safe-global/safe-deployments)
   (decided by the owner on 2026-12-21; read again on 2026-12-26), `SINGLETONS` in
   `crates/verify/src/control1/safe.rs`: 1.0.0, 1.1.1, 1.2.0, and two each of 1.3.0 (canonical
   and EIP-155), 1.3.0 L2, and one each of 1.4.1, 1.4.1 L2, 1.5.0 and 1.5.0 L2.
2. The list is walked from `owners[0x1]` until it points back to `0x1`. Every address on it is
   an owner.
3. A list that is none gives no entry: `owners[0x1]` is zero (a proxy nobody has set up), a
   value is no address or zero, an owner comes twice, or there are more than 4,096.

What follows from it:

- **A Safe on an unlisted singleton is not covered** (a fork, a copy deployed by someone
  else). If it is upgraded to a listed one, it is from that unit on; upgraded away, no more.
- **The storage does not show the code.** Any contract, or an account with delegated code
  (EIP-7702), can hold a listed singleton's address in slot 0 and a list in slot 2. It then
  has entries, and the proof confirms them, although it is no Safe. The reader's answer
  therefore includes the proven code hash.
- **Modules and guards are not looked at.** A module can act without the owners.

### Indirect control

An entry says who controls a contract directly. If a Safe owns a Safe, the reader looks up
the first one's address too. The reader here does not do that by itself. One that does needs a
limit on the depth, and must remember the addresses it has seen: Safes can own each other in a
circle.

## Identifiers

The keccak256 of an ASCII string, as for the other datasets; `<chain>` is the decimal chain
ID, `<B>` the base's units.

| Record | Identifier |
|---|---|
| base descriptor | `eth:<chain>:control1:<B>:base` |
| base bucket `k` | `eth:<chain>:control1:<B>:base:bucket:<k>` |
| slice descriptor | `eth:<chain>:control1:<B>:slice:<L>:<i>` |
| slice bucket `k` | `eth:<chain>:control1:<B>:slice:<L>:<i>:bucket:<k>` |
| head update `n` | the feed update `n` of topic `keccak256("eth:<chain>:control1:head")`: `keccak256(topic ‖ n as u64 big-endian)`, as `addr1`'s |
| origin | `eth:<chain>:control1:origin` |

Head update `n` is the head of `N0 + n` units, `N0` from the origin. The origin is a copy of
head update 0, whose base is at its own units.

## Records

Integers are big-endian; `varint` is LEB128, as in `addr1`. Every SOC payload starts with
`"E2S" ‖ 0x01 ‖ kind`. The record kinds are 50 to 52. An encoding is canonical: a decoder
refuses what an encoder would not write.

**Kinds list:** `count (u8)`, then per kind `kind (u8) ‖ rule (u16)`, ascending by kind, at
least one.

**Descriptor of a base or slice (record kind 50)**

| Field | Type | |
|---|---|---|
| `unit_blocks` | u32 | 64 |
| `base` | u32 | `B`, at least 1 |
| `level`, `index` | u8, u32 | the slice; `255, 0` for the base itself |
| `last_block` | u64 | the last block whose state it is of |
| `last_block_hash` | 32 bytes | |
| `bucket_count` | u32 | at least 1 |
| `controllers` | u64 | controller records in its buckets |
| `entries` | u64 | their entries |
| `unresolved` | u64 | base only: contracts with controllers it leaves out (*The first state*); 0 in a slice |
| kinds | list | the head's |
| `buckets_root` | 32 bytes | Merkle root over `keccak256(bucket payload)`, as `addr1`'s |

**Bucket (record kind 51):** `base (u32) ‖ level (u8) ‖ index (u32) ‖ bucket (u32) ‖ paged
(u8)`, then

- `paged` 0: `count (u32)` and the controller records, ascending by fingerprint;
- `paged` 1: `count (u32) ‖ pages (u32) ‖ pages_ref (32 bytes)`, the Swarm reference of a file
  with the records, when the inline payload would exceed 4,096 bytes. The file is of pages of
  4,096 bytes (the last one shorter): `count (u16)` and as many records as fit, then zeros.

**Controller record:** `fingerprint (8 bytes) ‖ varint(count · 2 + spilled)`, then

- `spilled` 0, up to 12 entries: the entries, `contract (20 bytes) ‖ kind (u8)`, ascending;
- `spilled` 1, more than 12: the Swarm reference (32 bytes) of a spill file, in pages of 4,096
  bytes of `count (u16)` and 194 entries. Every page but the last is zero-padded to 4,096 bytes;
  the last one ends with its last entry.
  Page `p` so has the entries `194·p` to `194·p + 193`: one page is read without the others.

Bucket and fingerprint come from `h = keccak256(address)` exactly as in `addr1`: the bucket
is `(u32(h[0..4]) · bucket_count) >> 32`, the fingerprint `h[4..12]`. Two addresses can share a
fingerprint; the proof tells them apart. The bucket count aims at 2,816 bytes a bucket.

**Head and origin (record kind 52):** `unit_blocks (u32) ‖ base (u32) ‖ units (u32) ‖
last_block (u64) ‖ last_block_hash (32 bytes) ‖ last_block_timestamp (u64) ‖ kinds`.

`testdata/control1-reader-vectors.txt` has parts at the edges of the format, heads with the
parts each reads, and Safes' slots with what they prove, for readers in other languages.

## Building

### The first state

The builder keeps a local state (`control1.redb`): each contract of a covered kind, its
controllers, and for each pair the unit its run began in. `ethswarm control seed` begins it
from state1's **storage database** ([state1-storage.md](state1-storage.md)), which holds
every contract's slots at one block:

1. **Scan.** Slot 0 of every contract is read; where it names a listed singleton, the list
   of owners is walked.
2. **Addresses.** The database has a contract's address only as `keccak256(address)`. The
   addresses come from the `ProxyCreation` logs of the Safe factories: the proxy is the first
   word of the data up to 1.3.0, the first indexed topic from 1.4.1 on. Both forms are read,
   whoever emitted them, and an address counts only if it hashes to a contract found. An
   untrusted log can so cost time, nothing else.
3. **What is left.** A Safe deployed without a listed form of that event has no address yet.
   `--addresses <file>` tries a list, `--walk-accounts` looks through all accounts of an Erigon
   node (`debug_accountRange`, a page at a time). While a contract with controllers is without
   an address, the run ends with an error that counts them, unless
   `--accept-unresolved <n>` allows that many. The base then says in `unresolved` how many it
   leaves out. The follower learns such an address when a block changes the contract; the pairs
   it had are then in the next base.

Each step keeps its place: a stopped run goes on, and one stops by itself after `--hours`
(7.5), with an error status, so that whatever starts it starts it again. The place in the logs
and in the account walk only moves forward; a higher `--pass` number begins both once more,
after a run with a wrong `--logs-from` or against a node without the old logs.

**The database must be a copy, never the one a running follower uses.** Opening it takes its
lock and can write to it. It is read once, for the scan, and not needed afterwards.

### Following

For each finalized block the follower reads the storage changes from
`debug_traceBlockByHash` with the `prestateTracer` in diff mode, as state1's follower does.
At the end of a unit it reads again, by `eth_getStorageAt` at the unit's last block, the
contracts whose changes can matter: a write to slot 0 that names a listed singleton for a
contract it does not know; for one it knows, a write to slot 0 or to a slot of the owner
list, or its deletion. A Safe's ordinary transaction changes only its nonce and costs no
read.

It first catches up from the seed's block without publishing, in runs of at most `--hours`. The
first base is of the last finalized unit then. From there on each unit is published as one
slice (or a base) and a head. The pairs that began since the slice's first unit are all in the
state, so a slice is written in one go, never merged from smaller ones.

The state and the decision of what to publish are saved in one transaction, the records put
after it: files and buckets, the descriptor, then the head, and with the first head the
origin last. The state moves on only when they are put. A run stopped anywhere puts the same
records again.

**Batches.** Bases, heads and the origin go to `--batch`, which must last for good. A base
older than the newest is read by heads before it only. A slice of a level below the top is
dead once its sibling completes, and can go to a `--lower-batch` that outlives it, as
`addr1`'s ([address-index.md](address-index.md), *Slices and covers*).

## Client lookup

1. Read the origin, then the newest head at or below the finalized block, as for `addr1`.
2. For the head's parts, the slices of `cover(N − B)` and the base, read each descriptor.
   Refuse one whose kinds differ from the head's.
3. Read the address's bucket in each part, for a paged one the pages by binary search, and
   take the records with the address's fingerprint. Read spill pages only as they are shown.
4. Join the entries, each once. Leave out unknown kinds, and say so.
5. **Prove each entry** with state1 against the state root of a verified header. For a Safe:
   slot 0 names a listed singleton, and `owners[address]`, the number of owners and the
   threshold are not zero. (`owners[0x1]` is set in
   every Safe: neither `0x1` nor the zero address is an owner.) The same proof gives the
   threshold and the number of owners.

The answer of step 5 is one of three: **owner**, **not an owner** (removed since the
base, a fingerprint shared with another address, or a false entry), or **could not be proven**
(a record of state1 is missing or wrong). The last one must not be shown as the second.

The proof is best made at the newest block with state, not at the head's: that also catches
an owner removed since. An owner added since is in the next head, about 15 minutes after its
block and once that is final.

`ethswarm control lookup` does steps 1 to 4, and with `--check` asks an RPC node instead of
state1. In the browser `crates/wasm/js/control1.mjs` does all five
([wasm-readers.md](wasm-readers.md), *control1*).

## What a reader has to trust

- **A missing entry does not show.** The publisher signs the records, and no proof says that
  an address controls nothing else. An importer that leaves out a Safe is caught only by one
  that builds the same base: its descriptor has another `buckets_root`.
- **Contracts of other kinds, and Safes on unlisted singletons, are not there** by the rules.
  Neither are the `unresolved` ones, which the base counts.
- **An entry does not mean that the owner agreed.** Anyone can create a Safe that names a
  stranger as an owner, and a page that lists it may be what a deceiver wants: such a Safe can
  look like one of the user's own and wait for a deposit. An app should not present a Safe as
  the user's because it is listed here.
- **A wrong entry costs a read, no more:** the proof refutes it. It asks what the Safe's own
  `isOwner` asks, a link in slot 2, and that the count and the threshold are not zero; it does
  not walk the list. In a Safe that is the same. A contract that only looks like one can have a
  link outside of its list: then the index rule gives no entry, but a publisher who adds one
  is not refuted.

## Cost

Measured with `ethswarm control stats --state <dir>`, which builds a base in memory from the
state and counts its chunks. `--since <unit>` does the same for a slice from that unit on.

Before a state exists there is only an estimate. In a sample of the chain's logs (400 ranges
of 100 blocks from 7.0 to 26.7 million, read on 2026-12-26) the creation events come to about
920,000 (95 % interval 0.5 to 1.5 million: a few ranges hold most of them). Not each is of a
listed Safe. The 238 Safes created in 1,122 blocks before block 26,716,544, all on a listed
singleton, have 1.35 owners on average; with that there are 1.2 million pairs. An address with one Safe takes 30 bytes, each further Safe 21, so
that is at most 36 MB, or about 13,000 bucket chunks for a base (7,000 to 21,000 over the
interval). The state after `control seed` gives the real number.

**Sizing the batches.** A base and all heads and slices on a batch of their own:

- Bases: twelve a year at the default interval, so about 160,000 chunks by the estimate above.
  Each writes under new identifiers, and an old one is dead weight on an immutable batch until
  it expires.
- Heads: one chunk per unit, 41,000 a year.
- Slices: a new one per unit; a small one is a descriptor, a bucket and nothing else.

Then export the first base and the units after it with `control follow --out <dir>`, and let
`ethswarm stamps plan` size the batch from the export. Do that on a **copy of the state
directory**: a state that has written an export refuses a node from then on (*Commands*). Or keep
that state on the export, and upload it with `addr-upload`. A batch is proposed to the owner,
never bought by a session (`.claude/agent/postage.md`). `control follow` stops once a batch's fullest bucket reaches
`--max-fill` (0.9).

**A trial** (2026-12-26, an export, nothing uploaded): a state seeded with 191 of those Safes at
block 26,716,321 and followed for 222 blocks from the nuc's Erigon found the 47 Safes created
in them. All 322 entries of the base and the slice after it were read again from the chain. It
took 1.2 s a block through an SSH tunnel; beside the node it should be faster (not measured).

## Commands

```bash
# Once: the state, from a copy of the storage database.
ethswarm --rpc <node> control seed --storage-copy <copy> --state <dir>
ethswarm control stats --state <dir>

# The first base and what follows, into an export (no postage), up to a unit.
ETH2SWARM_KEY=… ethswarm --rpc <node> control follow --state <dir> --out <export> --to-unit <n>
ethswarm --rpc <node> control verify --out <export> --sample 1000
ethswarm --rpc <node> control lookup <address> --out <export> --check

# Or on a node, following the chain.
ETH2SWARM_KEY=… ethswarm --bee <bee> --rpc <node> control follow --state <dir> \
  --batch <permanent> --lower-batch <short-lived>
ethswarm --bee <bee> --rpc <node> control lookup <address> --owner <publisher>
```

`control follow` needs a node that traces the blocks from the seed's on, and has the state at
each unit's end. `control verify` reads every bucket and file of a head, checks the counts,
roots and orders, compares each part's last block with the node's, and with `--sample n` reads
the contract of every `n`-th entry from the node at that part's last block.

From its first record on, a state belongs to one publisher and one target: it refuses another key, and a node after an
export or the other way round.

## Kinds that may follow

None is detected yet. What each would need:

- **Single owner** (`owner()`, OpenZeppelin's `Ownable`): the slot differs from contract to
  contract, so candidates come from `OwnershipTransferred` logs, and the proof runs `owner()`
  over proven state. An owner set without the event is missed, and an event can lie.
- **Proxy admin** (EIP-1967): a fixed slot, `keccak256("eip1967.proxy.admin") − 1`. Often the
  admin is a `ProxyAdmin` contract with an owner of its own: a chain to follow
  (*Indirect control*). Proxies that upgrade themselves (UUPS) have no admin slot.
- **Roles** (`AccessControl`): members in a mapping per role, known from events only.
- **Other multisigs and smart accounts**, each with a storage layout of its own.

## Open points

1. **Rebase interval.** 30 days is a guess at the balance between a base's chunks and
   entries that have ended. The number of refuted entries a lookup meets is to be measured.
2. **The list of singletons** changes with new Safe releases. Each change is a new rule
   version and a new base; the publisher must watch the releases.
3. **Newest blocks.** An owner added in the last 15 to 25 minutes is not listed. Tip records,
   as `addr1` has, would close that gap.
4. **Hosts.** Seeding needs a copy of the storage database (about 180 GB on mainnet at the
   end of 2026) and an RPC node with old logs; following needs one with traces.
