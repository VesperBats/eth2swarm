# blocks1: blocks and receipts on Swarm (spec)

Status: **built** (2026-12-04): records, lean receipts, beacon branch checks, the publisher,
the reader, the period builder and blocks1 as a dataset of `ethswarm follow`; zstd files (*Compression*) 2026-12-07; Gloas slots (*Gloas*) 2026-12-28. Milestone M2 of the
[explorer plan](explorer-follower-plan.md). Figures are estimates unless marked *measured*.

blocks1 stores every block's header, body and receipts on Swarm, so that a client finds a
block by number and verifies it against the beacon chain, trusting nothing but a beacon
light client (`lc1`, M6) and the owner address of the publisher. It replaces the
[SOC block store](soc-block-store.md) for new data: that store anchors headers to a keccak
accumulator over a fixed range, which a follower cannot extend.

Every object is deterministic: its bytes follow from the chain and the publisher's key
alone, so a crashed run uploads byte-identical chunks again and no record's content can
change between two runs. The order still needs barriers: in an export only a record (the
sink's `put_record`, a `HEAD` record) is stored after everything appended before it
(`src/sink.rs`, *Order*). So the header, origin, group, period and end records are
**records in the sink's sense**: each is built as a `Prepared`, saved in the follower's state
and then `put_record`, as the plan's *Resume* says of origin records. The body, lean receipts,
group headers and period proofs files are objects, put before the record that names them.

**Chains.** The first version knows mainnet's beacon clock and forks, and Sepolia's, which
it is tested against (in Gloas since 2026-10-06). Gnosis Chain (5 s
slots, its own genesis and fork epochs, AuRa before its Merge) needs its own entry in the
reader's chain table; nothing in the format changes.

## What a block costs

| Object | Per block | Source |
|---|---|---|
| Header record (SOC) | 1 chunk | header RLP at Prague: 632–650 bytes, *measured* (soc-block-store.md) |
| Body file | about 42 chunks at the tip | 164 KB (address-index.md, *Verification data*) |
| Lean receipts file | about 29 chunks at the tip | 192 KB less the 41 % that is logs bloom |
| Group file, one per 64 blocks | about 0.17 chunks | 64 headers, about 41 KB |
| Period proofs file, one per 8,192 slots | about 0.25 chunks | 8 MiB per period |
| **Total** | **about 72.5 chunks** | the plan's 72, plus the group and period files |

With zstd (*Compression*, below) a body file is about 42 % of its size and a lean receipts
file about 26 %, *measured* over five days of mainnet blocks (2026-12-05): about 30 chunks per
block instead of 82 at that time's sizes, the header record, group and period files unchanged.

## Identifiers

As in the block store and addr1, a SOC identifier is the keccak256 of an ASCII string,
`<chain>` is the decimal chain ID and every number is decimal. The SOC address is
`keccak256(identifier ‖ owner)`, and a reader checks the SOC signature against the owner it
was given.

| Object | Identifier | Payload |
|---|---|---|
| Header of block `n` | `keccak256("eth:<chain>:blocks1:hdr:<n>")` | `HeaderRecord` (kind 11, or 28 with codecs) |
| Origin | `keccak256("eth:<chain>:blocks1:origin")` | `OriginRecord` (kind 12) |
| Group `g` (blocks `64g` to `64g + 63`) | `keccak256("eth:<chain>:blocks1:group:<g>")` | `GroupRecord` (kind 13) |
| Period `p` (slots `8192p` to `8192p + 8191`) | `keccak256("eth:<chain>:blocks1:period:<p>")` | `PeriodRecord` (kind 14) |
| End | `keccak256("eth:<chain>:blocks1:end")` | `EndRecord` (kind 15) |
| Tip of the block with hash `h` | `keccak256("eth:<chain>:blocks1:tip:<h>")`, `<h>` as `0x` and 64 lower-case hex digits | `TipRecord` (kind 27, or 29 with codecs): a block not final yet, verified by its hash (docs/explorer-live.md, *Head blocks*) |
| Body | Swarm file (`/bytes`), referenced from the header record | RLP body, as in the block store, stored as the record's codec says (*Compression*) |
| Lean receipts | Swarm file, referenced from the header record | *Lean receipts*, below, stored likewise |
| Group headers | Swarm file, referenced from the group record | the 64 header RLPs, concatenated |
| Period proofs | Swarm file, referenced from the period record | 8,192 entries of 1,024 bytes |

Record kinds 11 to 15 and 27 to 29 belong to blocks1 (the byte after `"E2S" ‖ 0x01` is shared by
every dataset: block store 1–3, addr1 4–6 and 7–8 for its tip index, tx1 9–10, `lc1` 16–20,
state1 21–26, `lc1`'s postage record 31 and fill record 34 (docs/lc1-postage.md), state1-versions 30
and 35–37, and the designed logs1 32–33).

Like addr1's, the identifiers are not namespaced by an anchor or a start block: one owner key
publishes one blocks1 dataset per chain. A new dataset takes a new key.

### No head record

blocks1 publishes one block at a time and in order (plan, *One follower, one order*): a
block's header record is the last object it writes for that block, and it is written only
after the header record of the block before. So header record `n` existing means every block
from the origin's first block to `n` is complete, and blocks1 needs no head feed of its own.

A reader learns the newest finalized block number `F` and its hash from its light client
(`lc1`) and asks for header `F`. A miss means the follower is behind, or has not yet
written the block lc1 has just named: `finality:<e>` names the block finalized at the
transition into `e + 1`, the moment blocks1's follower first sees it (lc1.md,
*Publication*). The reader then searches
back over the `lc1` finality records it can read (`newest_update`'s steps: `E − 2`, `E − 3`,
`E − 5`, …, then bisecting) for the newest `F_k` whose header record exists, as the explorer
plan's home page does (explorer-app-plan.md, *Home: the newest 10 blocks*). It never bisects
over block numbers: blocks1 may hold blocks above `F_k`, but none of them has a verified header
above it to walk from. If no finality record within reach names a block the dataset holds,
the follower has stopped: the reader reads the end record (*`EndRecord`*, and gap G1 of the
explorer plan) and starts from its last block.

## Record formats

All records start with `"E2S" ‖ 0x01 ‖ kind` and use the block store's encoder
(`src/layout.rs`): big-endian integers, a hash as 32 bytes, a byte string as a u16 length and
the bytes. Decoders refuse trailing bytes, unknown anchor kinds and non-zero padding.

### `HeaderRecord` (kind 11)

| Field | Type | Meaning |
|---|---|---|
| `anchor` | u8 | the anchor kind (*Anchors*): 1 accumulator, 2 historical roots, 3 historical summaries |
| `header_rlp` | bytes | canonical RLP of the header; its keccak256 is the block hash |
| `body_ref` | 32 bytes | Swarm reference of the body file |
| `receipts_ref` | 32 bytes | Swarm reference of the lean receipts file |
| `accumulator_proof` | only for anchor 1 | *Before the Merge*, below |

**Kind 28** is the same record with a codec for each file (*Compression*): `anchor` and
`header_rlp` as above, then for the body and then for the receipts

| Field | Type | Meaning |
|---|---|---|
| `ref` | 32 bytes | Swarm reference of the file as stored |
| `codec` | u8 | 0 stored as it is, 1 zstd |
| `length` | u32, only for codec 1 | length of the decoded file, at most 64 MiB |

A record whose two files are both stored as they are is always kind 11, so a dataset that
compresses nothing writes the bytes it wrote before codecs, and a reader refuses a kind 28
without a codec other than 0. A reader that does not know kind 28 refuses the record (its
kind is not 11), so a dataset that compresses needs readers from this version on.

The anchor kind follows from the block number and the chain's fork schedule. The reader
computes it itself and refuses a record that names another, so a record cannot choose a
weaker proof. It is in the record so that a reader that only displays a block still knows
how it would be checked.

About 750 bytes at Prague: one chunk.

### `OriginRecord` (kind 12)

| Field | Type | Meaning |
|---|---|---|
| `first_block` | u64 | the first block the dataset holds, the same for the life of the dataset |
| `first_block_hash` | 32 bytes | its hash |

Written right after the first block's header record, so a reader that finds the origin also
finds that block. As with addr1, the first explorer covers a fixed
window: `first_block` never moves (a rolling window is M11). Groups and periods that start
before `first_block` are published from it: their files hold nothing for blocks before it
(below).

### `GroupRecord` (kind 13)

| Field | Type | Meaning |
|---|---|---|
| `first_block` | u64 | `max(64g, origin first_block)` |
| `count` | u8 | headers in the file: 64, fewer only in the first group |
| `headers_ref` | 32 bytes | Swarm reference of the concatenated header RLPs, oldest first |

Written right after the header record of the group's last block, so its existence implies
that block's. The headers are those of the header records; a reader checks that each one's
`parent_hash` is the hash of the one before it, and the last one's hash against a block it
has verified (*Reading a header*).

### `PeriodRecord` (kind 14)

| Field | Type | Meaning |
|---|---|---|
| `anchor` | u8 | 2 (historical roots) or 3 (historical summaries) |
| `period` | u64 | `p` |
| `first_block`, `last_block` | u64 | the first and last execution block of the period that blocks1 holds |
| `proofs_ref` | 32 bytes | Swarm reference of the period proofs file |
| `historical_root` | only for anchor 2 | *Between the Merge and Capella*, below |

Written once the last slot of period `p` is finalized, after the header record of
`last_block`. A reader knows which periods are closed from the length of the
`historical_summaries` it verified through `lc1` and never asks for one that is not.

**The proofs file** has 8,192 entries of 1,024 bytes, one per slot of the period, so the
entry for slot `s` starts at byte `1024 · (s mod 8192)` and lies in a single 4 KB chunk. An
entry is:

| Field | Size | Meaning |
|---|---|---|
| `beacon_block_root` | 32 bytes | root of the beacon block at slot `s` |
| `roots_branch` | 13 or 14 hashes | branch from `beacon_block_root` to the period's root (*Anchors*) |
| `execution_branch` | 11 to 14 hashes | branch from the execution block hash to `beacon_block_root`; in a Gloas slot from the hash of the execution block **before** the slot's own (*Gloas*) |
| padding | to 1,024 bytes | zeros |

Both branch lengths follow from the slot's fork, which the reader knows; nothing in the entry
says them. A slot without an execution block that blocks1 holds (a missed slot, a slot before
the Merge or before the origin, a slot after the last block of an ended dataset, a Gloas slot
whose payload was not revealed) is all zeros.

A reader fetches the period record, then one leaf chunk of the proofs file and the
intermediate chunks above it: three chunk retrievals besides the record.

### `EndRecord` (kind 15)

| Field | Type | Meaning |
|---|---|---|
| `last_block` | u64 | the last block the dataset holds: the last execution block of period `last_period` |
| `last_block_hash` | 32 bytes | its hash |
| `last_period` | u64 | the period `last_block` ends |

Without it, a dataset whose follower has stopped becomes unreadable: a reader learns `F` only
from `lc1`'s recent finality records, and once those name blocks after the last one published
(or stop, if `lc1` stops too) no header record is within reach (explorer-app-plan.md, gap
G1). The end record names the last block, and that block is proven through its period's
record like any block of a closed period, so the dataset stays readable for as long as `lc1`
publishes the `historical_summaries` that cover it.

**A dataset ends on a period boundary.** It is told to stop for good with `--to` the last
block of a period and `--end` (*Ending a window*, below; not on a crash or a restart). It
then waits for the first block of the next period, builds the last period's proofs file and
record (*Publishing*, step 6), does not publish that block, and puts the end record after
the period record. It does not run on to the boundary by itself: a `--to` inside a period
ends nothing. Stopping takes up to one period (27 hours) and the time for that
period to be finalized; `lc1` keeps publishing meanwhile and after (the owner's decision 4
for the first explorer week, explorer-app-plan.md). Because the end record is a record put
after `period:<last_period>`, a reader that has read the end record knows that period record
exists, and needs no finality record of the last block: the light client's
`historical_summaries`, current or long after the end, prove it. (An earlier draft checked
the end record against `lc1`'s `finality:<e>` for the last block. That record is signed by
the sync committee of its own period, which a light client that has moved on, or a first
visit two weeks later, can no longer verify.)

### `TipRecord` (kind 27)

A block not final yet, published by `ethswarm head` (docs/explorer-live.md, *Head blocks*)
under `tip:<hash>`, named by its hash so that a reorg overwrites nothing.

| Field | Type | Meaning |
|---|---|---|
| `header_rlp` | bytes | canonical RLP of the header; its keccak256 is the hash in the identifier |
| `body_ref` | 32 bytes | Swarm reference of the body file |
| `receipts_ref` | 32 bytes | Swarm reference of the lean receipts file |

**Kind 29** is the tip record with a codec for each file, as kind 28 is the header record's:
`header_rlp`, then `ref`, `codec` and (codec 1) `length` for the body and then the receipts;
a tip record with neither file compressed is kind 27.

No anchor and no proof: a tip record is verified by its hash alone. **The reader** reads
`tip:<h>` only for a hash it already trusts (the block named by a verified optimistic update,
or the `parent_hash` of a tip it verified), refuses a record whose header RLP is not
canonical or does not hash to `h`, and checks body and receipts against the header's roots as
for a final block (*Reading a header*). **What it does not prove:** that the block is on the
chain. A tip record exists for every block the publisher saw, replaced ones included; only
the walk from a verified optimistic head down by parent hashes to the newest finalized block
`F`, whose hash must be reached, shows that the blocks walked are the chain's (`lc1.md`, reader
step 5). A walk that ends elsewhere shows nothing.

## Lean receipts

A block's receipts without their logs bloom, which is 41 % of the bytes and follows from the
logs. The file is the RLP list of the block's receipts in transaction order, each one

```text
rlp([tx_type, status_or_root, cumulative_gas_used, logs])
```

- `tx_type`: the EIP-2718 type as an integer, 0 for a legacy transaction.
- `status_or_root`, `cumulative_gas_used`, `logs`: the first, second and fourth items of the
  canonical receipt, copied as they are (a 32-byte post-state root before Byzantium, the
  status after it).

A block without transactions has the file `0xc0`.

The reader rebuilds each canonical receipt: the logs bloom of its logs (the 2,048-bit filter
of the Yellow Paper), then `rlp([status_or_root, cumulative_gas_used, bloom, logs])`, prefixed
with the type byte for a typed transaction. It then checks two things against the header: the
receipts trie root over the canonical receipts, keyed by `rlp(index)`, equals
`receipts_root`, and the OR of all blooms equals `logs_bloom`.

The encoding is canonical: an importer that follows it gives the same bytes, and a decoder
refuses a transaction type it does not know and an encoding that is not the shortest. A known
type the block's fork did not have yet fails the receipts root.

Out of scope: chains whose receipts carry more fields (OP stack deposit receipts). Gnosis
Chain's receipts are Ethereum's.

## Compression

A body or lean receipts file is stored as it is (codec 0) or as zstd frames (codec 1, RFC 8878).
The header or tip record says which, and for zstd the length of the decoded file
(*`HeaderRecord`*, kind 28). The header record itself stays uncompressed: it is what the beacon
chain anchors, one chunk either way. So are the group headers and period proofs files.

**Writing.** A dataset compresses with zstd level 3 (level 19 saved 3 % more at 70 times
the time; a trained dictionary was not worth it, measurement of 2026-12-05). The publisher's
zstd (the `zstd` crate, libzstd 1.6.0) is pinned, so that a rerun and a resumed run write the
same chunks; a test fixes the output for one mainnet body, so that a bump that changes it is
a format decision. The publisher decodes each file again with the readers' decoder before it
stores it. `--blocks1-codec none|zstd` of `ethswarm follow` and `ethswarm head` chooses, kept in
their state; without it a run keeps the state's, and a new state has none. A switch takes
effect from the next block: no record of it is out yet (*Resume*). Readers handle either
codec record by record, so a dataset may switch; it never rewrites what it published.

**Reading.** The reader verifies the stored file against its Swarm reference as before (the
chunk tree proves the stored bytes), then decodes it: refused unless it decodes to exactly
`length` bytes and no frame declares a window above `length` rounded up to a power of two
(at least 1 KiB, so at most 64 MiB). A frame of that size needs no larger window, and libzstd
writes none when it knows the input's size (the publisher's own decode check holds it to
this); the bound keeps a reader's memory at about twice `length`. The length
is known before the file is read, for a read budget, and bounds a decompression bomb. What it
decodes is then checked against the header as before (`transactions_root`, `ommers_hash`,
`withdrawals_root`, the receipts root and logs bloom): the codec moves no trust. Before
any transaction or receipt is built, a file listing more of them than the block can hold
(its `gas_used` over 10,500, the least a transaction adds net of a refund, or for receipts
the checked body's count; the 10,500 is checked at every fork, since a fork that lowers
the intrinsic cost or raises the refund cap would make it refuse real blocks) is refused: a lean
receipt of 5 bytes would otherwise take some 300 bytes of memory with its bloom. The
browser's module decodes with ruzstd, a pure-Rust decoder.

## Anchors

A header is verified by one of three anchors, by era. The explorer's week uses only the
third; the first two are specified here and built when a window reaches back (plan, M2).

| Kind | Era (mainnet) | Anchor the reader trusts | Proof |
|---|---|---|---|
| 1 accumulator | blocks 0 to 15,537,393 | the root of Portal's historical hashes accumulator, a constant in the reader | in the header record |
| 2 historical roots | the Merge (15,537,394) to the last block before Capella, periods 573 to 757 | the root of the frozen `historical_roots` list, a constant in the reader | period record and entry |
| 3 historical summaries | Capella (slot 6,209,536, period 758) onwards | `historical_summaries` of a finalized beacon state, verified through `lc1` | period record and entry |

**The slot of a block** follows from its header: `s = (timestamp − genesis_time) / 12` on
mainnet. The reader refuses a timestamp that is not on a slot boundary. Period `p = s / 8192`.

### Historical summaries (kind 3)

`historical_summaries[p − 758].block_summary_root` is the hash tree root of the period's
`block_roots`, a `Vector[Root, 8192]`. So:

- `roots_branch` is 13 hashes, from `beacon_block_root` at generalized index `8192 + (s mod
  8192)` to `block_summary_root`.
- `execution_branch` goes from the block hash to `beacon_block_root`, through
  `BeaconBlock.body` (generalized index 12 in the block) and the body's execution payload:

| Fork at slot `s` | Path in the body | Index in the body | Length in the body | Index in `BeaconBlock` | Branch length |
|---|---|---|---|---|---|
| Bellatrix, Capella | `execution_payload.block_hash` | 412 | 8 | 3,228 | 11 |
| Deneb, Electra, Fulu | `execution_payload.block_hash` | 812 | 9 | 6,444 | 12 |
| Gloas | `signed_execution_payload_bid.message.parent_block_hash` | 2,856 | 11 | 25,384 | 14 |

The body indices of Deneb and Gloas are Myotis's (`EXECUTION_BLOCK_HASH_GINDEX_DENEB`,
`EXECUTION_BLOCK_HASH_GINDEX_GLOAS` in `myotis-consensus/src/spec.rs`); the others are
computed from the containers. The Gloas index is the consensus specs'
`EXECUTION_BLOCK_HASH_GINDEX_GLOAS` (v1.7.3, `specs/gloas/light-client/sync-protocol.md`) and
names the bid's **parent** block hash: it proves the execution block before slot `s`'s, not
slot `s`'s own (*Gloas*, below). Every row is checked against real beacon blocks of its fork
(`src/blocks1/ssz.rs`: one mainnet block per fork up to Fulu, five Sepolia blocks of Gloas).

### Gloas

Mainnet: epoch 505,600, slot 16,179,200, 2027-01-26 14:40:23 UTC, the first slot of period
1,975 (consensus-specs v1.7.3). Sepolia since 2026-10-06 (epoch 353,024, period 1,379).

**The problem.** With ePBS (EIP-7732) a beacon block holds no payload. It holds a builder's
signed bid, which commits to a payload by `block_hash`; the builder reveals the payload
later in the slot, or never. So a canonical beacon block whose bid names hash `h` does not
show that `h` is a block of the execution chain. The beacon chain decides that one block
later (`process_parent_execution_payload`): the next beacon block's bid either builds on
`h` (`bid.parent_block_hash == h`: the parent was *full*, and only then are its requests
applied and `state.latest_block_hash` set to `h`) or on the block before it (the parent was
*empty*: `h` is never part of the chain, and no later block can build on it, since every
bid's `parent_block_hash` must be `state.latest_block_hash`).

**The rule** (owner's brief of 2026-12-28: chosen by the implementing session, reviewed with
its PR). *An execution block is canonical when a canonical beacon block's bid names it
as its parent.* It is the rule the consensus specs give their own light client: a Gloas
`LightClientHeader` carries `execution_block_hash`, the bid's `parent_block_hash`, proven at
index 2,856 of the body. In blocks1:

- **The entry of a Gloas slot proves the block before the slot's own.** Let block `n + 1`
  be the execution block of slot `u`. The entry of slot `u` holds the root of the beacon
  block of slot `u`, its `roots_branch`, and the 14 hashes from that block's
  `bid.parent_block_hash` to its root. It verifies against `hash(n)`.
- **A Gloas block `n` is therefore proven by the entry of block `n + 1`'s slot**, never by
  its own slot's. The reader finds that slot from header record `n + 1` (its timestamp). That
  record is not trusted for it: whatever slot it names, the entry there must prove
  `hash(n)` under the period's `block_summary_root`, and any canonical beacon block that
  names `hash(n)` as its bid's parent proves the same thing. The reader still refuses a
  record `n + 1` that does not name `hash(n)` as its parent or lies in no later slot.
- **A block before Gloas keeps its own slot's entry**, the last one before the fork
  included (the first Gloas entry proves it a second time, which nobody reads).
- **Entries stay where the dataset's blocks are**: a proofs file has an entry at the slot of
  every block the dataset holds and nowhere else, as before, and each file is built from its
  own period's beacon blocks alone.

**The candidates compared** (consensus-specs v1.7.3, `specs/gloas/beacon-chain.md`):

| | (a) the next bid's parent hash | (b) payload availability in the state |
|---|---|---|
| What is proven | a canonical beacon block has `bid.parent_block_hash == h` | `bid.block_hash == h` in the beacon block of the slot, and bit `slot mod 8192` of `state.execution_payload_availability` in some later state |
| When it becomes true | when the next beacon block is processed | at the same moment: `apply_parent_execution_payload` sets the bit and `latest_block_hash` together |
| Anchor | `block_summary_root`, which lc1's summaries records give already | `state_summary_root` (not in lc1's records today), then a state root, then a branch through the state |
| What the publisher reads | the period's beacon blocks, as before | a state per period at least (a few hundred MB on mainnet, from an archive node for older periods), hashed whole as a progressive container to build the branch |
| Proof size | 1 + 13 + 14 hashes, the entry as it is | block root + 13 + 16 (the bid's `block_hash`) + state root + 13 + the state branch: two entries' worth |
| Same as | the specs' light client and Myotis's (`EXECUTION_BLOCK_HASH_GINDEX_GLOAS`) | nothing else in the project |

Both say the same thing, since the bit is set by the very step that accepts the next bid's
parent. (a) needs nothing new from lc1 or the beacon node and fits the entry, so blocks1
takes (a). (b) has one more weakness: the bit vector is a ring of 8,192 slots, and the bit
of a slot is cleared again 8,191 slots later (`process_slot`), so no single state holds a
whole period's final bits.

**Empty slots.** A slot without a beacon block has no bid; its entry is zeros, as before.
The next beacon block's bid still names the last revealed payload, so the block before the
gap is proven by the entry of the next execution block's slot, however many slots later.

**Withheld payloads.** A beacon block whose payload never came (or came too late for the
next proposer) leaves a slot with a beacon block and no execution block: the dataset holds
no block there, and the entry is zeros. Its bid's `block_hash` is in no entry and verifies
nowhere: the following bids build on the block before it. Nothing ties that hash to a
payload, so it may be any value, the hash of an older block included. Seen on Sepolia at slot
11,890,371 (2026-12-28): the bids of slots 11,890,371 and 11,890,372 both build on the
payload of slot 11,890,370 (`testdata/blocks1/beacon-sepolia-*.ssz`, and the tests on
them). The period builder looks at a bid only in the beacon block of a slot where the
dataset holds a block (a revealed payload's timestamp is its slot's; a bid names no block
number), and refuses a period in which that bid does not commit to the held block or does
not build on the block the dataset holds before it. Bids of other slots are ignored,
whatever they name.

**The last block of a period.** Whether the payload of a period's last block was revealed
is decided by a beacon block of the next period, so nothing under that period's
`block_summary_root` can show it: this holds for (a) and (b) alike. With the rule above it
needs no special case: the block's proof is the entry of the next block's slot, which is in
the next period's file. Until that period's record is out, the reader walks to it from the
finalized block (*Reading a header*, step 4), one step past the boundary. The first block of
a Gloas period likewise proves the last block of the period before, so the period builder
is given that block's hash.

**What it costs.** A reader that verifies a Gloas block by its period reads one more
record, header `n + 1` (one chunk; an explorer listing blocks has it already). Nothing
else moves: the entry size, the records and the order of publication are unchanged, and a
reader from before this version refuses Gloas entries as it did.

**Not built: ending a dataset in Gloas.** An ended dataset's last block `L` is the last
block of a period, and its proof would be the entry of block `L + 1`'s slot, in a period the
ended dataset never publishes. So `--end` is refused after a Gloas block (*Open points*, 1).

**A fork after Gloas** that a beacon node schedules and this build has no layout for stops
blocks1 at the period boundary before it, as Gloas itself did until now.

### Between the Merge and Capella (kind 2)

`historical_roots[p]` is the hash tree root of `HistoricalBatch(block_roots, state_roots)`.
`roots_branch` is then 14 hashes: the 13 above and the root of `state_roots`. The list is
frozen at Capella (758 entries on mainnet), so the reader holds its hash tree root as a
constant, and the period record carries `historical_root` as `historical_roots[p]` and its
branch to that root (a `List[Root, 2^24]`: 24 hashes and the length).

Periods 0 to 572 hold no execution block. The Merge's own period, 573, holds both; its
entries before the Merge slot are zeros.

### Before the Merge (kind 1)

Before the Merge a header has no beacon block. blocks1 uses Portal's historical hashes
accumulator (the frozen pre-Merge accumulator): epochs of 8,192 header records
`(block_hash, total_difficulty)`, an SSZ list of epoch roots, and a root that Portal's
clients carry as a constant. The header record's `accumulator_proof` is then

| Field | Type | Meaning |
|---|---|---|
| `total_difficulty` | 32 bytes | the block's total difficulty, part of the leaf |
| `epoch_branch` | 15 hashes | from the leaf to its epoch root |
| `master_branch` | 12 hashes | from the epoch root to the accumulator root |

The exact containers and lengths are Portal's and are taken from its specification when this
kind is built; the numbers here are its current ones and only size the record (about 1.6 KB).
Portal's accumulator is preferred to the block store's own: anyone can check its root against
an independent source, and it does not depend on which range was imported.

An AuRa chain (Gnosis before its Merge) has neither: its pre-Merge blocks are out of scope,
as they are for the block store.

## Reading a header

To verify block `n` the reader needs the owner address, its chain's fork schedule and, for
kind 3, a verified `historical_summaries` and a verified finalized execution header from
`lc1`.

1. Refuse `n` below the origin's `first_block` (no record was written there). Read header
   record `n`, check the SOC, decode it, and compute the block hash `h`. Refuse
   the record unless the header's own `number` is `n`: on the period path nothing else ties
   the record to `n`, since the canonical header of another block of the same period would
   pass every check below (group and period records get the same check against the index
   they were fetched for).
2. Compute the anchor kind from `n` and the header's timestamp, and refuse a record that names
   another.
3. **Kind 3, period closed** (`p − 758 < len(historical_summaries)`) **and its record known
   to exist:** read period record `p`, check `first_block ≤ n ≤ last_block`, read the entry
   of slot `s`, refuse an all-zero entry, and check the execution branch from `h` and the
   roots branch to `historical_summaries[p − 758].block_summary_root`.
   **A Gloas block** (slot `s` in Gloas) takes the entry of the next block instead
   (*Gloas*): the trusted block itself is verified already; for any other, read header
   record `n + 1` (it exists: `n` is below the trusted block), refuse it unless it is block
   `n + 1`, names `h` as its parent and lies in a later slot `u`, and let `p` be the period
   of `u`. If that period is closed and its record known to exist, read it, check
   `first_block ≤ n + 1 ≤ last_block`, and check the entry of slot `u` from `h` as above. If
   its record is not known to exist (`n` is the last block of the newest period whose
   record is), walk (step 4).
   The reader knows `period:<p>` exists, without a probe, when it has read a header record of
   a later period (its `F_k` lies after `p`) or an end record with `last_period ≥ p`: blocks1
   puts the period record before `hdr:<first block of p + 1>` and before the end record, and
   within one dataset a record is a barrier in both modes (`src/sink.rs`, *Order*). Being
   closed for the light client is not enough: `lc1` publishes `summaries` on its own clock, and
   an export keeps no order between datasets, so the list can call `p` closed before its
   record is out. A period that is closed but not known to exist is read as open (step 4).
   One whose record is known to exist but that the reader's `historical_summaries` do not
   list yet is not walked either (the walk would cross closed periods): the reader updates
   its summaries and tries again.
   Once known to exist, a missing period record is a failure, as `lc1.md` (step 4) and the
   plan say: the reader never probes for one.
4. **Kind 3, period open** (or closed without its record known, step 3): walk parent hashes
   from the newest finalized execution header the light client verified that the dataset
   holds (`F_k`, with its hash, from *No head record*). Each step back from a block it has verified:
   - if the block before is in a group `g` whose last block `64g + 63` the walk has already
     passed (the group record is put before `hdr:<64g + 64>`, so it exists; no probe), read
     the group file, check the chain of `parent_hash` inside it and that its last header is
     the parent of the block the walk stands on, and jump to its first header;
   - else read the header record of the parent and check its hash.

   A reader may keep the headers this walk verified against one `F_k` (a whole group file
   once its last header is tied to the chain) and start a later walk against the same `F_k` from the nearest of them above `n` instead:
   each is verified already. Headers verified against another `F_k` are not used, so a newer
   `F_k` walks again.

   The walk never crosses into a period whose record is known to exist: from there it takes
   step 3 (in Gloas it takes one step into it, to that period's last block, whose proof is
   in the next period's file). So it covers at most the period of `F_k`: the record of the period before is out
   before `hdr:<F_k>` (*Publishing*, step 6), so that period takes step 3. That is at most
   about 128 group files and 126 header records, and usually far fewer: an explorer shows
   recent blocks most.

   **An ended dataset.** When the header record of `F` is missing and no finality record
   within reach names a block the dataset holds, the reader reads the end record and checks
   its SOC. `period:<last_period>` is then known to exist: the reader verifies `last_block`
   through it as in step 3 (once its `historical_summaries` list `last_period`; until then
   the end record is not usable yet and the reader tries again later), and refuses the end
   record unless the period record ends at `last_block` and the verified hash is
   `last_block_hash`. Every block of the dataset then lies in a period whose record is known
   to exist, and block numbers after `last_block` are reported as beyond the dataset.
5. **Kinds 1 and 2:** as in 3, with the accumulator constant or the `historical_roots`
   constant as the anchor.

Then, as the page needs them:

- **Body:** read the body file, decode it as its record says (*Compression*), and check it against `transactions_root`, `ommers_hash` and
  `withdrawals_root` (`chain::check_body`).
- **Receipts:** read the lean receipts, decode them likewise, and check them as under *Lean receipts*.

A verified header, and with it its hash, can be cached for good: blocks1 holds finalized
blocks only.

## Publishing

For each new finalized block `n`, in the follower's order (plan, *One follower, one order*):

1. Fetch the block and its receipts from Erigon and check them against the header (the
   follower does this once for every dataset).
2. Upload the body file and the lean receipts file (objects, in any order), each stored
   with the dataset's codec (*Compression*).
3. Upload header record `n` (`put_record`), after both.
4. For the dataset's first block: upload the origin record (`put_record`), right after its
   header record.
5. If `n` is the last block of a group: upload the group file, then the group record
   (`put_record`).
6. When `n` is the first block of period `p + 1` (the last slot of `p` is then finalized):
   before step 3, build every entry of period `p`'s proofs file from the beacon node, upload
   the file, then the period record (`put_record`). The build reads every beacon block of
   the period and holds the block for that long (minutes, once every 27 hours). Nothing
   orders this against `lc1`'s `summaries` records; the reader does not need it to
   (*Reading a header*, step 3).

When the follower stops for good (`--to` a period's last block, with `--end`), blocks1 ends
on that period boundary (*`EndRecord`*): with the first block of the next period in hand it
does step 6 for the last period, publishes nothing of that block, and puts the end record
(`put_record`). The period record is planned only with that later block in
hand, never earlier: it is permanent, and a block of the period published after it could
never be proven by it.

**Beacon source.** Step 6 needs every beacon block of the period by slot (the beacon API's
`/eth/v2/beacon/blocks/<slot>`, SSZ, 16 at a time), hashed into the branches above. That
means hash tree roots of every fork's `BeaconBlockBody`, from a schema per fork
(`src/blocks1/ssz.rs`, the owner's choice of 2026-12-03 over an existing crate or Myotis's
`myotis-consensus` grown to full block bodies), checked against one mainnet block of each
fork. The beacon node is the follower's `--beacon`, which blocks1 needs: any client, since
blocks1 reads `historical_summaries` out of the finalized state's SSZ
(`/eth/v2/debug/beacon/states/finalized`, about 340 MB on mainnet at the end of 2026, once a
period; a Gloas state too, its layout checked against a Sepolia state of 2026-12-28), not
from Lodestar's own endpoint (owner, 2026-12-04: the zbox Nimbus stays, Roost
depends on it). blocks1 trusts `--beacon` for that state's `block_summary_root`s, as it
would trust Lodestar's endpoint; verifying them through a light-client header, as `lc1`
does, is an open point (5 below). This holds for blocks1 alone: `lc1` still reads its
summaries records from Lodestar's route through the same `--beacon`, so a follower with both
needs a node that serves it, until lc1 reads the state too. The follower checks each beacon
block's `execution_payload.block_hash` against the hash of the block it published there
(read back from the execution node, the last one checked against the state; in Gloas the
bid's `block_hash`, and its `parent_block_hash` against the block published before it), and the
period's `block_roots` against the finalized state's `block_summary_root`, before it writes
anything. The state may lag the block that closes the period by a few epochs; the follower
waits for it (an hour at most, then it stops and a restart tries again). It waits as long
for a node that does not answer the chain spec it reads again at a period close; at start-up
such a node fails the run at once.

At start-up the follower checks blocks1's table of the chain (`BeaconEras`: genesis time,
slot length, Capella's period, each fork's first slot) against the beacon node's
`/eth/v1/config/spec` and `/eth/v1/beacon/genesis`, and reads the finalized state once, so
that a node answering it in a form blocks1 cannot read (not SSZ, a fork it has no layout
for, a 404 from a node that says it is synced and so has no debug API, or a 4xx such as 401
or 406 that waiting does not change) is refused before anything is published; a node still
syncing is only warned about. At a period close the same answers stop the run, except a 404,
which is waited for; errors of the finalized header are always waited for. It asks for the
small finalized header first and for the state only once that header has reached the slot
whose state holds the period's summary. A fork blocks1 does not hash yet (any after
Gloas) that the node schedules is not refused: blocks1 stops at the period boundary
before it (it takes no block of the period the fork starts in; the window cannot be ended
there yet, since that boundary's last block is a Gloas block: open point 1). The schedule is read again at every period
close, so a node upgraded under a running follower is seen. A node that does not schedule
Gloas at all (a release from before it was scheduled) is taken with a warning while the fork
is still ahead, and refused from the fork's first slot on; one that schedules it elsewhere
is refused at once. An ended blocks1 reads no beacon
node and needs no `--beacon`.

**Ending a window.** The stop for good is asked for explicitly: `--to` names the last block
and `--end` says the window ends there (a bounded run without `--end` is only a stop, so that
catching up in chunks never ends the dataset by chance). After publishing that block, blocks1
waits for block `--to + 1` to be finalized. If that block is in a later period, blocks1 does
step 6 for the last period and puts the end record. If not, `--to` is not a period's last
block: blocks1 publishes nothing of the end and stays resumable, and the run fails (after the
other datasets have finished) naming the first slot of the next period, so that a run with a
later `--to` ends it. So does `--end` with a `--to` that blocks1 has published past. Ctrl-C, before
or during the end, cuts it short: blocks1 fails unchanged, the other datasets still finish,
and a run with the same `--to` and `--end` ends it. An ended dataset is handed no
more blocks.

The period's last block is not known ahead (slots can be missed), so ending a live window is
three steps: stop, look the block up (the one before the first block at or after the next
period's first slot), and run again with `--to` it and `--end`. When block `--to + 1` is
finalized already at start-up, a `--to` off a boundary is refused then, before anything is
published; otherwise it is found out only at the end of the run, and the next boundary is up
to a period (27 hours of every dataset's data and postage) later.

**Write-once.** A new blocks1 streamed to Bee is refused when the key's origin record exists
already; an export is checked the same way by `addr-upload` before its first upload.

**Resume.** The state file keeps the origin; the last block published, with its hash and
period; the headers of the open group; the first block and the slots of the blocks the
dataset holds in the last block's period (where its proofs file has entries); the last period
whose record is out; whether the dataset has ended; and its codec. Whether it is ending is not kept: it
is the run's stop for good, asked for again by a resumed run (the follower's `--to` and
`--end`). The
state after a block is saved only once all of its objects are stored. Everything is
deterministic, so a resumed run starts at the block after the last saved one and uploads
any object of that block again unchanged; an ended dataset publishes nothing.

**Postage.** One batch for blocks1, as for every dataset (plan, *Postage*): 2^24 slots for a
week. The origin, group, period and end records go to it too.

## Open points

1. **Gloas: what is left** (the rule is built, *Gloas* above).
   - **Ending a dataset after a Gloas block** is refused (`--to` with `--end`), by the
     follower at start-up (once the block after `--to` or the finalized block is a Gloas
     block) and before it waits, and by a reader of an end record that names one. Nothing
     of the end is published then, the last period's record included: a window stopped in
     Gloas has no record for its last period. The last
     block `L` of a period is proven by the first block of the next period, whose record an
     ended dataset does not publish. Two ways, the owner's choice: the end waits for the
     next period to close too and publishes its record with the one entry that proves `L`
     (27 hours more, and the end record must say where that entry is); or the end record
     names `L − 1`, the last block its own periods prove, and `L` stays in the window
     without a period proof. A dataset can still be ended on the last boundary before the
     fork (period 1,974 on mainnet), whose record needs a Gloas state's summaries, which
     are read.
   - **The reader's trusted block.** In Gloas the light client's finalized header names an
     execution block by hash only (the bid's parent), no number, and blocks1 finds a header
     by number. `Reader::trusted` and the browser's `trust()` still take `(number, hash)`:
     the browser's refuses a Gloas finality record. A way from the hash to the number is
     needed (the reader knows the slot it lies before, and header records are in block
     order), with lc1's Gloas summaries (`docs/lc1.md`), before the explorer reads past
     the fork.
   - **Amsterdam's block access lists** (EIP-7928) are not stored: the header commits to
     them (`block_access_list_hash`), the body file is unchanged. A dataset of its own, later.
   - **`MIN_TX_GAS`** (10,500) bounds the transactions a body may list. It must be checked
     against Amsterdam's final gas rules before the fork: an intrinsic cost below 21,000 or a
     larger refund cap would make readers refuse real blocks.
2. **A single transaction without the whole body.** Reading one transaction verified reads the
   whole body (about 42 chunks at the tip), and one receipt the whole receipts file. Offsets
   and trie nodes would bring that to about 11–23 KB each (address-index.md, *Verification
   data*) at some chunks per block more. Not in the first explorer; it fits in a later
   version of the header record.
3. **Older eras** (kinds 1 and 2) are specified, not built.
4. **Portal's containers** for kind 1 are taken from its specification when built; the
   lengths above are sizing only.
5. **The summaries' trust.** blocks1 takes each period's `block_summary_root` from
   `--beacon`'s finalized state as is. Checking it against a light-client header, as lc1
   does, would let any node serve it.
