# blocks1: blocks and receipts on Swarm (spec)

Status: **records, lean receipts and beacon branch checks built** (2026-12-04); the
publisher, the reader and the period builder follow in later parts. Milestone M2 of the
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

**Chains.** The first version knows mainnet's beacon clock and forks only. Gnosis Chain (5 s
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

## Identifiers

As in the block store and addr1, a SOC identifier is the keccak256 of an ASCII string,
`<chain>` is the decimal chain ID and every number is decimal. The SOC address is
`keccak256(identifier ‖ owner)`, and a reader checks the SOC signature against the owner it
was given.

| Object | Identifier | Payload |
|---|---|---|
| Header of block `n` | `keccak256("eth:<chain>:blocks1:hdr:<n>")` | `HeaderRecord` (kind 11) |
| Origin | `keccak256("eth:<chain>:blocks1:origin")` | `OriginRecord` (kind 12) |
| Group `g` (blocks `64g` to `64g + 63`) | `keccak256("eth:<chain>:blocks1:group:<g>")` | `GroupRecord` (kind 13) |
| Period `p` (slots `8192p` to `8192p + 8191`) | `keccak256("eth:<chain>:blocks1:period:<p>")` | `PeriodRecord` (kind 14) |
| End | `keccak256("eth:<chain>:blocks1:end")` | `EndRecord` (kind 15) |
| Body | Swarm file (`/bytes`), referenced from the header record | RLP body, as in the block store |
| Lean receipts | Swarm file, referenced from the header record | *Lean receipts*, below |
| Group headers | Swarm file, referenced from the group record | the 64 header RLPs, concatenated |
| Period proofs | Swarm file, referenced from the period record | 8,192 entries of 1,024 bytes |

Record kinds 11 to 15 belong to blocks1 (the byte after `"E2S" ‖ 0x01` is shared by every
dataset: block store 1–3, addr1 4–6 and 7–8 for its tip index, tx1 9–10, `lc1` 16–20).

Like addr1's, the identifiers are not namespaced by an anchor or a start block: one owner key
publishes one blocks1 dataset per chain. A new dataset takes a new key.

### No head record

blocks1 publishes one block at a time and in order (plan, *One follower, one order*): a
block's header record is the last object it writes for that block, and it is written only
after the header record of the block before. So header record `n` existing means every block
from the origin's first block to `n` is complete, and blocks1 needs no head feed of its own.

A reader learns the newest finalized block number `F` and its hash from its light client
(`lc1`) and asks for header `F`. A miss means the follower is behind. The reader then searches
back over the `lc1` finality records it can read (`newest_update`'s steps: `E − 2`, `E − 3`,
`E − 5`, …, then bisecting) for the newest `F_k` whose header record exists, as the explorer
plan's home page does (explorer-app-plan.md, *Home: the newest 10 blocks*). It never bisects
over block numbers: blocks1 may hold blocks above `F_k`, but none of them has a verified header
above it to walk from. If no finality record within reach names a block the dataset holds,
the follower has stopped: the reader reads the end record (*`EndRecord`*, and gap G1 of the
explorer plan).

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

Written before the first header record. As with addr1, the first explorer covers a fixed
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
| `execution_branch` | 11 to 14 hashes | branch from the execution block hash to `beacon_block_root` |
| padding | to 1,024 bytes | zeros |

Both branch lengths follow from the slot's fork, which the reader knows; nothing in the entry
says them. A slot without an execution block that blocks1 holds (a missed slot, a slot before
the Merge or before the origin, a Gloas slot whose payload was not revealed) is all zeros.

A reader fetches the period record, then one leaf chunk of the proofs file and the
intermediate chunks above it: three chunk retrievals besides the record.

### `EndRecord` (kind 15)

| Field | Type | Meaning |
|---|---|---|
| `last_block` | u64 | the last block the dataset holds |
| `last_block_hash` | 32 bytes | its hash |
| `finality_epoch` | u64 | the epoch `e` whose `lc1` record `finality:<e>` finalizes `last_block` |

Without it, a dataset whose follower has stopped becomes unreadable: a reader learns `F` only
from `lc1`'s recent finality records, and once those name blocks after the last one published
(or stop, if `lc1` stops too) no header record is within reach (explorer-app-plan.md, gap
G1). The end record names the last block and where its finality is proven, so the dataset
stays readable for as long as `lc1`'s records do.

Written once, when the follower stops for good (not on a crash or a restart), after the header
record of `last_block` and, if that block closes a group, the group record. The follower stops
at a finalized checkpoint: `last_block` is the execution block of the finalized header in
`finality:<e>`, the record `lc1` published for epoch `e`. A reader checks exactly that
(*Reading a header*), so the last block's hash comes from the light client, not from the
owner's word.

The week's last period is still open when the follower stops. If `lc1` keeps publishing after
the end (the owner's decision for the first explorer week), blocks1 also writes period record
`p` of `last_block` once period `p` is finalized, with `last_block` as its last block; until
then a reader walks parent hashes from the end record.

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
computed from the containers. Myotis's Gloas index names the bid's **parent** block hash:
it proves an earlier slot's payload, not slot `s`'s, which is what a light client can show to
be canonical (below). The period builder (part 3) checks every row against a real beacon
block of its fork before it relies on it.

**Gloas** (not on mainnet yet: on Sepolia since 2026-10-06, Hoodi planned for 2026-12-15).
With ePBS a beacon block commits to a builder's bid, not to a revealed payload, so a bid's
block hash alone does not show that the block became canonical. Before Gloas reaches
mainnet, blocks1 needs a rule for that: for example that the reader also checks the next
block, whose `parent_hash` names it (the row above proves exactly that parent hash), or a branch to the payload availability the beacon state
records. Until then the follower refuses Gloas slots rather than publish a weaker proof, and a
reader refuses a Gloas entry from any publisher.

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

1. Read header record `n`, check the SOC, decode it, and compute the block hash `h`. Refuse
   the record unless the header's own `number` is `n`: on the period path nothing else ties
   the record to `n`, since the canonical header of another block of the same period would
   pass every check below (group and period records get the same check against the index
   they were fetched for).
2. Compute the anchor kind from `n` and the header's timestamp, and refuse a record that names
   another.
3. **Kind 3, period closed** (`p − 758 < len(historical_summaries)`): read period record `p`,
   check `first_block ≤ n ≤ last_block`, read the entry of slot `s`, refuse an all-zero
   entry, and check the execution branch from `h` and the roots branch to
   `historical_summaries[p − 758].block_summary_root`.
   The record exists whenever the period is closed for the reader: the follower builds it
   when it is handed the first block of period `p + 1`, before that block's header record and
   before `lc1` handles the block, so before `lc1` publishes the first `summaries` record that
   lists period `p` (*Publishing*). A missing period record is a failure, as `lc1.md`
   (step 4) and the plan say: the reader never probes for one.
4. **Kind 3, period open:** walk parent hashes from the newest finalized execution header the
   light client verified (`F`, with its hash). Each step back from a block it has verified:
   - if the block before is in a group `g` whose last block `64g + 63` the walk has already
     passed (the group record is put before `hdr:<64g + 64>`, so it exists; no probe), read
     the group file, check the chain of `parent_hash` inside it and that its last header is
     the parent of the block the walk stands on, and jump to its first header;
   - else read the header record of the parent and check its hash.

   An open period is at most 8,192 slots, so the walk reads at most about 128 group files
   and 63 header records, and usually far fewer: an explorer shows recent blocks most.

   **An ended dataset.** When the header record of `F` is missing and no finality record
   within reach names a block the dataset holds, the reader reads the end record, checks its
   SOC, and reads `finality:<finality_epoch>` from `lc1` by name. It refuses the end record
   unless that record's finalized execution block number and hash are `last_block` and
   `last_block_hash`; it then walks from `last_block` as from `F`, and reports block numbers
   after `last_block` as beyond the dataset.
5. **Kinds 1 and 2:** as in 3, with the accumulator constant or the `historical_roots`
   constant as the anchor.

Then, as the page needs them:

- **Body:** read the body file and check it against `transactions_root`, `ommers_hash` and
  `withdrawals_root` (`chain::check_body`).
- **Receipts:** read the lean receipts and check them as under *Lean receipts*.

A verified header, and with it its hash, can be cached for good: blocks1 holds finalized
blocks only.

## Publishing

For each new finalized block `n`, in the follower's order (plan, *One follower, one order*):

1. Fetch the block and its receipts from Erigon and check them against the header
   (`chain::fetch_verified_block`, the receipts check of `addr::fetch`).
2. Upload the body file and the lean receipts file (chunks, leaves first).
3. Upload header record `n` (`put_record`).
4. If `n` is the last block of a group: upload the group file, then the group record
   (`put_record`).
5. When `n` is the first block of period `p + 1` (the last slot of `p` is then finalized):
   before step 3, build every entry of period `p`'s proofs file from the beacon node, upload
   the file, then the period record. blocks1 is handed each block before `lc1`, so the period
   record is out before `lc1`'s first `summaries` record that lists period `p`. The build
   reads every beacon block of the period and holds the block for that long (minutes, once
   every 27 hours).

When the follower stops for good: publish up to the finalized checkpoint block of `lc1`'s
last finality record `finality:<e>` and stop there, then upload the end record (`EndRecord`).

**Beacon source.** Step 5 needs every beacon block of the period by slot (the beacon API's
`/eth/v2/beacon/blocks/<slot>`, SSZ), hashed into the branches above. That means hash tree
roots of every fork's `BeaconBlockBody`. The choice of SSZ code (an existing crate, or
Myotis's `myotis-consensus` grown to full block bodies) is made in the code PR; the beacon node
itself is the plan's owner decision 4. The follower checks each beacon block's
`execution_payload.block_hash` against the header it published for that slot, and the
period's `block_roots` against the finalized state's, before it writes anything.

**Resume.** The state file keeps the last block published, the last group and the last
period. Everything is deterministic, so a resumed run starts at the block after the last
saved one and uploads any object of that block again unchanged.

**Postage.** One batch for blocks1, as for every dataset (plan, *Postage*): 2^24 slots for a
week. The origin, group and period records go to it too.

## Open points

1. **Gloas** (above): the rule that a bid's block was revealed, before Gloas reaches mainnet.
2. **A single transaction without the whole body.** Reading one transaction verified reads the
   whole body (about 42 chunks at the tip), and one receipt the whole receipts file. Offsets
   and trie nodes would bring that to about 11–23 KB each (address-index.md, *Verification
   data*) at some chunks per block more. Not in the first explorer; it fits in a later
   version of the header record.
3. **Older eras** (kinds 1 and 2) are specified, not built.
4. **Portal's containers** for kind 1 are taken from its specification when built; the
   lengths above are sizing only.
