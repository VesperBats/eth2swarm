# Address index (design)

Status: **implemented, and on `main` since 2026-11-21** (plan #8, final PR #39). A one-month
mainnet index runs on a local Swarm, a one-year one is being built, and none is on Swarm
mainnet yet: *Implementation and deployment* below. Design issue: #5.

An index from an **address** to the transactions it **appears in**, stored on Swarm next to
the [SOC block store](soc-block-store.md). A mobile wallet uses it to list an address's
history, newest first, and to pick up new transactions incrementally. It needs no bulk
download: TrueBlocks' Unchained Index asks a client to scan about 6 GB of bloom filters;
here a full-history lookup reads 13 buckets of about 3 KB at today's height (measured below).

The design in one paragraph: the chain is cut into **units** of 64 finalized blocks. Each
unit gets an immutable index **slice**. Neighbouring slices of equal length are merged
into one slice of twice the length, like a binary counter, up to a cap of 2^16 units
(about 1.6 years). Any prefix of the chain is therefore covered by a handful of slices:
13 at mainnet's current height, at most 22 until late 2027. Inside a slice, addresses
are hashed into **buckets** of about 2.8 KB, and each bucket is one SOC at a
deterministic identifier. A lookup reads one bucket per slice. Nothing is ever
overwritten: only a head feed advances. Large merges run in the background while clients
keep using the smaller slices they replace.

## Implementation and deployment

As of 2026-11-22. The operator's commands, in order, are in [runbook.md](runbook.md); the
mainnet nodes and their roles in the [README](../README.md#ethereum-mainnet-nodes).

**Implemented** (`src/addr/`, `ethswarm addr-*`):
- **Detection** (`detect.rs`, `ethswarm appearances`): every role of *Appearances*. Every
  block's body and receipts are checked against its header (`fetch.rs`). `TRACE` comes from
  Erigon's call-frame index (`tools/erigon-trace-export`, A1TR files, `--trace-index`) or
  from `trace_block` (`--traces`). Receipts before Byzantium come from a second node
  (`--receipts-rpc`), since Erigon 3 drops their state root. Gnosis Chain's blocks before
  the Merge (up to 25,349,536) are sealed by AuRa: their header carries the step and the
  signature (`auraStep`, `auraSeal`) where Ethereum's has `mixHash` and `nonce`, and is
  hashed with them (`chain::aura_header_hash`); the seal is asked for only when a header
  does not hash as Ethereum's.
- **Building** (`layout.rs`, `slice.rs`, `build.rs`): the record formats, the cover math,
  slices of every level up to `L_max` with bounded memory (*Building large slices*), and
  merges deferred to the background.
- **The importer** (`addr-import`): from genesis or a later block (`--from-block`),
  following the chain (`--follow`), straight to Bee or to an export directory (`--out`)
  that `addr-upload` sends later.
- **Postage** (*Lifetime*): batches grouped by lifetime (`--lower-batch`), immutable
  batches only, `--batch` required on every node but bee-factory (and with `--lower-batch`
  everywhere), a capacity check before an export's upload (`addr-upload`; an import
  straight to Bee has none and stops when Bee refuses a chunk), and every batch an index
  uses recorded. `stamps` and `stamps plan` list, size and price batches; nothing buys one
  (`.claude/agent/postage.md`).
- **Readers and checks:** `addr-verify` (a full read-back), `addr-lookup` (head discovery,
  incremental sync, `--against-chain`), and the inspector's *Address index* tab
  ([inspector.md](inspector.md)). `trace-compare` checks a frame index against
  `trace_block`, and `devnet-activity` generates test traffic on a dev chain. Reader
  conformance vectors
  (`testdata/addr1-reader-vectors.txt`) pin the format for other readers.
- **Measuring** (`addr-stats`): the *Measurements* below, with traces under the current
  rules.

**Not implemented:**
- **In the reader:** the page search of a paged bucket, stopping a lookup when the screen
  is full, and the time-based head estimate. Spill files are read whole up to 256 MB and
  page by page above it.
- **In the importer:** a backfill that resumes per slice (a stopped backfill starts over),
  and `--follow` with a frame index (a traced index is extended in steps instead).
- **Proofs of completeness:** a design sketch is proposed in PR #41 (open).
- **The tip index** (blocks not final yet, named by block hash), *Tip index (unfinalized
  blocks)* below: being built on `feature/tip-index`. Its records, identifiers and slice
  builder are there (`src/addr/tip.rs`, `src/addr/layout.rs`, with conformance vectors),
  and the importer `addr-tip` (`src/addr/tip_import.rs`); the reader is not yet.

**Readers outside this repository:**
- **Myotis** (VesperBats/myotis#908, merged 2026-11-21): the address history in its Rust
  engine.
  - **How it reads:** through an embedded Swarm light node (`ant`). It verifies each entry
    against verified chain data, deep blocks through a bundled checkpoint table (built here,
    `ethswarm checkpoint-table`; top block 26,457,537).
  - **Release status:** behind the off-by-default `swarm` feature, and in no release
    build yet. What a release needs is in Myotis's `rust/vendor/ant/VENDORED.md`.
  - **Which format revision:** its rules pin an earlier revision of this document;
    re-pinning it is Myotis's owner's call.
- **Punicus** (VesperBats/punicus#334, in progress): the account's *Activity* tab on
  desktop, as an endless list of verified entries, read through Myotis.

**Deployments:**

| Index | Importer key (SOC owner) | Blocks | `TRACE` | Where | State |
|---|---|---|---|---|---|
| One week (superseded) | `0x01229dbb4201bd5b2c93ce7c744af90600114b70` | a week before 2026-11-19 | no | the nuc, as an export (`~/addr1-export`, layout 1, 631 MB) | superseded by the month index; not uploaded again since bee-factory was wiped |
| One month | `0xefdb28e3Eac685FC0fFb8B61A2692FC671559e4b` | 26,236,928 → the tip | no: built without `--trace-index`, so that it can follow the tip | bee-factory on the nuc (local) | follows the tip, one unit about every 13 minutes; the export is about 2.3 GB after following it to 2026-11-22 (1.7 GB for the month itself) |
| One year | `0xb11B5F07FEb04076c21092A64eb827f418087241` | 23,838,784 → 26,468,607 | yes, from the frame index | the nuc, as an export | being built since 2026-11-22. Estimated by *Full history and cost*'s method (linear from 720 appearances per block at 22 M to 1,901 at 26.4 M, 2.30 chunks per 1000): ≈ 4.1 billion appearances, ≈ 9.5 M chunks. For a test upload to Swarm mainnet |
| From genesis | — | — | — | — | not built: the import takes several days, the backfill has to run uninterrupted, and it needs a Swarm-mainnet Bee node and the owner's batches |

- **bee-factory is not durable:** a reboot wipes its chain, so the month index is uploaded
  again after one (`addr-upload --from-start` with a new batch).
- **All the test indexes are chain 1** (mainnet). The month index is the data Myotis's and
  Punicus's end-to-end checks run against. Rebuilding it as it is deployed means the
  runbook's *Without traces* variant (step 2): `--follow` refuses `--trace-index`.

## Design constraints

These follow from how Swarm and the block store work; the discussion is in #5.

- **Write once.** Bee can replace a SOC that has a newer stamp, but stale copies stay in
  neighbourhood replicas and forwarding caches, and a reader cannot tell which version it
  got. Index chunks are therefore never updated in place.
- **Do not probe for chunks that may not exist.** A retrieval miss in Swarm ends in a
  timeout, not a fast "not found". Every identifier a client computes must exist, or the
  client must have a way to know it does not.
- **No chunk per address.** Mainnet has hundreds of millions of distinct addresses (4.4
  million in the last 16,384 blocks alone), most with a handful of appearances. A stamped
  4 KB chunk each would cost terabytes of postage for about 80 GB of data.
- **Some privacy.** An identifier derived from a single address tells the storer
  neighbourhood which address someone looks up. A bucket hides the address among the other
  addresses in it: about 180 in 64-block slices, 126 in 16,384-block slices (measured),
  fewer in top-level slices. Whoever sees a client's whole lookup (the Bee node or gateway
  the wallet uses) can intersect the hash ranges of the buckets it asks for across slices,
  which differ because `B` differs, and is left with a fraction of one bucket. This is much
  weaker than scanning every bloom filter; a wallet that cares runs its own Bee node or
  fetches decoy buckets.
- **Finalized blocks only.** Slices are immutable, so they must not contain blocks that can
  still be reorganized. A unit of 64 blocks is about two beacon-chain epochs. Units are not
  aligned to epochs, and a block is finalized up to about three epochs after it, so the
  index runs about 13–32 minutes behind the tip, plus the time to build and upload a small
  slice (large merges do not hold the head back, see *Writing*). The blocks after that are
  for the tip index, which names its slices by block hash (*Tip index (unfinalized
  blocks)*, being implemented).

## Appearances

An *appearance* is a pair (block, slot) at which an address occurs, with a set of roles.

`slot` is `0` for block-level appearances (fee recipient, withdrawal recipient, uncle
miner, reward author) and `txIndex + 1` for an appearance in a transaction.

`role` is a bit set:

| Bit | Name | Meaning |
|---|---|---|
| `0x01` | `FROM` | sender of the transaction |
| `0x02` | `TO` | recipient, or the contract the transaction created |
| `0x04` | `EMITTER` | address of a log the transaction emitted |
| `0x08` | `TOPIC` | address in a log topic (ERC-20/721/1155 `from`/`to`, …) |
| `0x10` | `WORD` | address-shaped 32-byte word in a transaction's input data or init code, in log data, or an EIP-7702 code address |
| `0x20` | `TRACE` | address in a call frame, creation or self-destruct (requires traces) |
| `0x40` | `BLOCK` | block-level: fee recipient, uncle miner, reward author, withdrawal recipient |
| `0x80` | `AUTH` | authority of an EIP-7702 authorization |

### Detection rules

Independent importers must produce identical slices (see *Verification*), so these rules
are normative. They are implemented in `src/addr/detect.rs` and checked by
`ethswarm appearances <block> [--traces]`.

The rules are a **superset of TrueBlocks'** (`trueblocks-chifra`, `pkg/uniq`, at
`ff9df4f`) **with three exceptions** (below): the same sources (traces, receipts,
withdrawals, miner) and the same word heuristic, plus log emitters, known token events
regardless of value, and EIP-7702 authorities. Every other appearance TrueBlocks' scraper
finds is found here too, which makes its published index a test oracle for this one once
the exceptions are filtered out: its transaction index `i` is slot `i + 1` here, and its
block-level pseudo-indexes 99995–99999 (withdrawal, rewards) are slot 0. The exceptions:

- TrueBlocks records a reward to a precompile address under a sentinel address; here it is
  ignored like every other address up to `0x…ffff`.
- TrueBlocks indexes the **genesis allocations** as block 0, from a per-chain `allocs.csv`.
  Genesis state is not in any block, so this detection does not see it; see *Open
  questions*.
- TrueBlocks also scans the **input and output of every trace** (internal calls, and the
  top-level call's return data) for address-shaped words. Here traces add only the addresses
  of the call frames themselves (`TRACE`): the set an archive node keeps an index of
  (Erigon 3's `tracesfrom` and `tracesto`, keyed by transaction), so a full history with
  traces can be imported from it in days instead of re-executing every block (owner
  decision, 2026-11-20). Compared block by block with `trace_block` over nine ranges from
  block 2,300,000 to the head, the index matches exactly except for failed creations, which
  the `TRACE` rule (below) counts (#8, part 12). An address that occurs only in trace data (a recipient a
  router passes on without calling it, an address a factory returns) is therefore not
  indexed. Unlike the other two, this exception cannot be filtered out of TrueBlocks' index
  by itself, which records no reason per appearance: telling such an appearance from a
  missed one needs the transaction's traces and the word scan this rule no longer makes.

- *Address-shaped* (TrueBlocks' "implicit address"): a 32-byte word whose first 12 bytes
  are zero, whose value is at least 2^104 (one of bytes 12–18 is non-zero, so an address
  may have up to six leading zero bytes), and whose last four bytes are not all zero
  (that is a round amount far more often than an address).
- *Words of* some data at offset `o`: the 32-byte windows at byte offsets `o + 32·k` that
  fit completely; a shorter remainder is ignored.
- **Addresses up to `0x…ffff`** (the zero address and the precompiles) are **never
  indexed**, in any role.
- `FROM`: the transaction's sender. `TO`: its `to`; for a contract creation the address
  `keccak256(rlp([sender, nonce]))[12..32]`, from the transaction's sender and nonce, whether
  the creation succeeded or not (the consensus receipt carries no contract address; the
  `contractAddress` of an RPC receipt is derived by the node). Failed transactions keep
  `FROM`, `TO` and their input `WORD`s; they have no logs.
- `EMITTER`: the `address` of every log of the transaction.
- `TOPIC`, known events: for a log whose `topic0` is the keccak256 of one of the signatures
  below, the listed topics are addresses, taken whatever their value (so vanity addresses
  like Seaport's, with seven leading zero bytes, are not lost):

  | Event signature | Address topics |
  |---|---|
  | `Transfer(address,address,uint256)` (ERC-20 and ERC-721) | 1, 2 |
  | `Approval(address,address,uint256)` | 1, 2 |
  | `ApprovalForAll(address,address,bool)` | 1, 2 |
  | `TransferSingle(address,address,address,uint256,uint256)` | 1, 2, 3 |
  | `TransferBatch(address,address,address,uint256[],uint256[])` | 1, 2, 3 |
  | `Deposit(address,uint256)`, `Withdrawal(address,uint256)` (WETH) | 1 |

  A listed topic whose first 12 bytes are not zero is not an address and is skipped.
- `TOPIC`, everything else: every address-shaped topic the known-event rule did not
  classify, `topic0` included (an anonymous event can carry an address there).
- `WORD`:
  - the words of the transaction's input at offset 4: after the selector of a call, and in
    the init code of a creation (as TrueBlocks does; init code mostly yields bytecode
    fragments that pass the heuristic, a known source of noise);
  - the words of every log's data at offset 0;
  - the code address of every EIP-7702 authorization, whatever its value.

  Traces add no words: the input and output of traces are not scanned, the top-level call's
  return data included (see the exceptions above).
- `AUTH`: the authority of an entry in the authorization list of a type-4 transaction. An
  entry counts if `y_parity ∈ {0, 1}`, `0 < r < n`, `0 < s ≤ n/2` (`n` the secp256k1 group
  order) and `ecrecover(keccak256(0x05 ‖ rlp([chain_id, address, nonce])), y_parity, r, s)`
  returns an address; that address is the authority. Chain ID and nonce are not checked, and
  it does not matter whether the authorization took effect (deciding that needs state).
  EIP-7702 skips invalid entries instead of rejecting the transaction, so this exact rule
  keeps importers on different libraries in agreement.
- `BLOCK` (slot 0): the header's beneficiary, the beneficiary of every uncle, the address of
  every withdrawal, and with traces the `author` of every `reward` trace.
- `TRACE` (*the `TRACE` rule*): the from and to of every call frame as it is entered, including the top-level one
  and delegate and static calls, whatever the frame's outcome. For a creation, to is the
  address it creates, also when the creation fails (reverts, runs out of gas, or fails
  before it executes); for a self-destruct, from is the destroyed contract and to its
  beneficiary (owner decision, 2026-11-20: a frame index records exactly this). Only
  importers with a tracing source set it; the slice's `roles` byte says which roles were
  detected. Two sources:
  - **An archive node's frame index** (`addr-import --trace-index <dir>`): A1TR files that
    `tools/erigon-trace-export` writes from Erigon's `tracesfrom`/`tracesto`. Exact for this
    rule. Every file must be for the chain imported, and every block's hash and
    transaction count must match the block fetched. Every transaction's top-level frame
    must be there: its sender and its recipient (the created address for a creation) are
    among the block's frames unless they are never indexed, which rules out a block whose
    records are missing or cut short. The files must cover every block from the index's
    first one to the run's target without a gap, checked before anything is fetched (the
    error names the first uncovered block, and the largest `--units` the files allow where a
    smaller `--units` would help);
    `--follow` is refused, since the files end where the export ended. Keep the files of
    blocks already imported: a merge reads its range again.
  - **Parity-style `trace_block`** (Erigon, Reth, Anvil; not geth, `--traces`): from every
    trace `action.from` and `action.to`, the created contract (`result.address` of a
    `create`), and for a `suicide` `action.address` and `action.refundAddress`; for a
    top-level creation also its target from the transaction (sender and nonce), since a
    failed creation's trace has no result. It misses the target of a failed *internal*
    creation (the trace has neither the nonce nor the salt), so it is exact only where no
    internal creation fails. `ethswarm trace-compare` lists where it and an index differ.

  Traces cannot be verified without re-executing the block, so an importer that reads
  `trace_block` checks the answer and **rejects the block** (publishes nothing for
  it, and stops) unless:
  - every trace has type `call`, `create`, `suicide` or `reward`, and this block's
    `blockHash`;
  - a `reward` names no transaction, and its `author` is the beneficiary of the block or
    of an uncle;
  - every other trace names an existing transaction by `transactionPosition` and
    `transactionHash`;
  - every transaction has exactly one root trace (empty `traceAddress`), which rules out
    an empty or partial answer.

  A trace of another type therefore stops the import instead of being skipped: skipping it
  is exactly how two importers would end up with different slices.

**Receipts before Byzantium.** An importer checks every block's receipts against the
header's `receiptsRoot`. A receipt before Byzantium (mainnet block 4,370,000) holds the
state root after its transaction instead of a status, and the root covers it. Erigon 3
answers such a receipt with a status and without that state root, so the check fails
from its answer alone. `--receipts-rpc <url>` reads those blocks' receipts from a node
that keeps the root, such as geth. Blocks, traces and every later receipt still come from
`--rpc` (the frame index from `--trace-index`), and both nodes must be on the same chain. The
node is set up once, when the first block before mainnet's Byzantium is to be fetched: a run
that reads only later blocks never contacts it, and on a chain without blocks before
Byzantium it is not contacted either (a warning says the option has no effect). Otherwise it
must answer within a connect timeout, in a few attempts, or the run stops at once. Without the option, the
failure says to pass it; from a `--receipts-rpc` node that drops the root too, it says that
node will not do.

A wallet that only wants transfers it took part in filters on `FROM | TO | TOPIC | TRACE |
BLOCK | AUTH`. `WORD` keeps the index close to TrueBlocks' (all but the words inside internal
calls) and gives spam filters something to work with. Under the current heuristic, with
traces, `WORD` alone is 0.4–8.9 % of all appearances per era, and traces alone add under
1 % (2016) to 12–18 % (since block 13,000,000) (*Measurements*).

The appearances of one address at one (block, slot) are merged into one entry whose role
is the OR of all roles.

## Parameters

Namespace `addr1` fixes these values. A change of any of them is a new namespace.

| Name | Value | Why |
|---|---|---|
| `U` (unit length) | 64 blocks | ≈ the finality delay; small units keep the index fresh |
| `L_max` (top level) | 16 | top slices of 2^16 units = 4,194,304 blocks are never merged again |
| bucket target `T` | 2816 bytes | average bucket payload; 1 bucket in 1,750 to 10,000 exceeds a chunk and is paged |
| spill threshold | 256 bytes | inline entries of one address above this go to a spill file |
| fingerprint | 8 bytes | collision handling below |

## Slices and covers

Slice `(L, i)` at level `L ≤ L_max` covers units `[i·2^L, (i+1)·2^L)`, that is blocks
`[i·2^L·U, (i+1)·2^L·U)`.

**Cover.** The cover of `[0, N)` units is every complete top-level slice, followed by one
slice for every set bit of `N` below `L_max`, from the highest bit down:

```text
start = 0
for j in 0 .. (N >> L_max):               # complete top-level slices, oldest first
    slice (L_max, j)
    start += 2^L_max
for L from L_max − 1 down to 0:
    if N has bit L set:
        slice (L, start >> L)              # covers units [start, start + 2^L)
        start += 2^L
```

Example (cap not reached): `N = 13 = 0b1101` → `(3, 0)` units 0–7, `(2, 2)` units 8–11,
`(0, 12)` unit 12.

```text
units 0 ──────────────────────────────────────▶ N
      [          (3,0)          ][   (2,2)  ][(0,12)]
newest-first: (0,12) → (2,2) → (3,0)      oldest-first: the reverse
```

Mainnet at block 26,428,827 is `N = 412,950` units: 6 top-level slices plus 7 lower ones,
13 in all. A cover never has more than `(N >> 16) + 16` slices: 22 until block 29,360,128
(about the end of 2027), and one more every 1.6 years after that.

Below `L_max`, every slice in a cover has an **even** index `i`: `start >> L` has bit 0
clear, because bit `L` of `start` is still unset when the slice is chosen. A lower slice
with an odd index would be complete at the same moment as its parent
`(L + 1, (i − 1) / 2)`, so it never appears in any cover and is never written. Top-level
slices are written for every index.

**Writing: one slice per unit.** When unit `N − 1` is complete and finalized, the cover of
`[0, N)` differs from the cover of `[0, N − 1)` by exactly one new slice: with
`L = min(trailing zero bits of N, L_max)`, it is `(L, (N >> L) − 1)`, covering units
`[N − 2^L, N)`. The importer writes that slice (buckets first, the `SliceRecord` last), then
publishes the head (below) with `N`. A lower level `L` gets a slice for one unit in
`2^(L+1)`. Over its life a block is uploaded about 9 times: in about half of levels 0–15,
and once at level 16.

**Building large slices.** A slice can only be written once it is complete: its records
group each address's entries from all of its blocks, and its bucket count depends on the
size of all its records. A top-level slice holds billions of appearances, and published
buckets carry fingerprints, not addresses, so a merge cannot be made from the slices it
replaces: it is built from the blocks again. The importer does that with bounded memory
(`src/addr/build.rs`), and the result is byte for byte the slice an in-memory build gives:

1. Each appearance becomes a 45-byte item `h[0..12] ‖ address ‖ block ‖ slot ‖ roles`,
   whose byte order is the order needed. Full sort buffers are sorted and written to disk as
   runs (`--sort-memory-mb`, 512 by default, in `--sort-dir`).
2. A merge of the runs yields each address's entries together, in hash order. Each address
   becomes its record (spill files are handed out as they are made), written to a spool.
   Only now is the total size known, and with it `B`.
3. One pass over the spool makes the buckets in order: `(h[0..4] · B) >> 32` never decreases
   along it, so a bucket's records are consecutive; they are ordered by (fingerprint,
   address), encoded, paged if needed, and published at once. The descriptor goes last.

Memory is the sort buffer, one bucket, and 32 bytes per bucket and per file of the slice;
temporary disk is about 45 bytes per appearance of the slice being built, plus its records.
A busy address does not add to it: its entries go into its spill file page by page as the
merge yields them, and a spill file above 1 MiB is chunked as it is written (the chunks of
Bee's tree for the whole file, its root last) and handed out chunk by chunk, so memory holds
one page and one path of the tree. A token contract in a top-level slice, tens of millions of
entries and several GB of spill file, takes no more memory than a quiet address. Such a file
is above the 256 MB a client reads whole: a client reads it page by page (*Client lookup*,
step 4). Measured on
synthetic data: 100 M appearances (about a week of mainnet) in one slice with a 64 MB buffer
peaked at 91 MiB and took 95 s, against about 10 GB in memory before.

**Large merges in the background.** The new slice cannot be prepared ahead (its buckets
depend on the last unit), and it can be large: about 72 K chunks at level 8, 1.1 M at level 12,
18 M at level 16 (extrapolated from the measurements). Publishing the head only after
such a slice is uploaded would leave the index hours or days behind. So the importer may
**defer** the merge:

1. It writes the level-0 slice `(0, N − 1)` of the last unit. This is the only case in which
   a slice with an odd index is written.
2. It publishes the head for `N` with `(L, (N >> L) − 1)` in its `pending` list.
3. It builds and uploads the merged slice in the background, and drops it from `pending`
   with the first head update after the slice is complete.

A client replaces every pending slice `(L, i)` in its cover by the slices it merges, all of
which exist: the cover of units `[i·2^L, (i+1)·2^L − 1)` (even indices, written when they
completed) followed by `(0, (i+1)·2^L − 1)` from step 1. That is `L + 1` slices, so a lookup
reads up to 16 more buckets while a top-level merge runs. If that expansion contains another
pending slice (a merge was deferred before the previous one finished), it is expanded the
same way.

The importer needs a sustained upload rate of only about 4.4 chunks per second
(≈ 11 M chunks per month at today's activity, see *Full history and cost*), but merges come
in bursts: a top-level merge at 200 chunks per second takes about a day. The block-store
importer in this repository uploads one chunk per request, sequentially; the index importer
must upload in parallel.

**Initial import (backfill).** Starting at `N0` complete units, the importer writes only
what a cover can still reference: the top-level slices `(L_max, j)` for `j < N0 >> L_max`
and the lower slices of the cover of `[0, N0)`. Every other lower slice of the past would be
dead on arrival and is skipped. Then it publishes head update 0 with `N0`, writes the same
record to the origin identifier (below), and from then on one slice and one head update per
unit.

**Starting at a later block.** An index need not start at genesis. It can cover the units
from `S` on, where `S` is the unit of a chosen block: a recent history is ready in hours
instead of weeks, and an importer without the old blocks (a node that expired them) can
still publish one. The slice grid stays the one from genesis, with the same identifiers,
covers and merges; only the slices that hold nothing are left out:

- A slice `(L, i)` exists only if it ends after `S`, and it holds the units
  `[max(i·2^L, S), (i+1)·2^L)`. Its `SliceRecord` says so in `first_block`
  (`max(i·2^L, S)·U`), and its entries' block deltas start from that block.
- Every head states `S` (as `first_block = S·U`), the same in every update; the origin
  does too. `N0 > S`.
- The backfill writes the slices of the cover of `[0, N0)` that end after `S`; every later
  unit and merge proceeds as above. The importer records `S` and `N0` before the first
  upload, and a backfill that fails is repeated with exactly those: the slice the start
  falls into depends on `S`, its identifiers do not, and they are written once. A merge the start falls into holds its units from `S`
  on, so it still holds exactly the entries of the slices it replaces.
- A client reads what an incremental sync from unit `S` would read: the slices of the
  resolved cover that end after `S`. It reports the blocks before `S·U` as **not covered**,
  never as empty, and it compares with the chain only from `S·U` on.
- The start is fixed for the life of the index. An earlier start cannot be added later (the
  slices around the old start are written and immutable): it is a new index under another
  key, which can run beside the first and replace it once it has caught up.

`S = 0` is an index from genesis; every rule above then reduces to the ones before.

**Exporting for a later upload.** The importer can write to a directory instead of a Bee
node (`addr-import --out <dir>`), on a machine that has the chain but no Bee node or no
fast link; `addr-upload <dir>` pushes the export through any Bee node and batch later. The
SOCs are signed at export time, and their addresses and the files' references are computed
locally, so the uploaded index is the one a direct import would have published; only the
postage stamps come from the upload.

- The export is one append-only log of records in upload order (`kind ‖ key ‖ life ‖ length ‖
  data`): files under their reference (a spill file above 1 MiB as its chunks, each in wire
  form under its address, the root last), slice descriptors and buckets as SOCs in wire form
  under their address, and heads (and the origin) the same way; `life` is how many more
  units the record must stay (layouts 2 and 3, *Lifetime*; permanent: all ones; layout 3 adds
  the chunk records, so a build that cannot upload them refuses the export up front). A head
  is a barrier:
  `addr-upload` sends the records between two heads in parallel, and a head only after
  everything before it, as the importer does with a Bee node.
- At every save of its state the importer syncs the log, records its length in the state,
  and only then lets the uploader read that far (a `committed` file). A run that resumes
  truncates the log to the length in its state and writes the records of the unfinished
  unit again, identically; the uploader never reads past what a resumed run keeps.
- `addr-upload` checks every record before sending it (a file against its reference, a SOC
  against its address and the export's owner) and every reference Bee returns. Before a
  fresh upload sends anything it reads the origin from Bee: if the key already published
  an index with another origin, the export is refused (the importer has no Bee node to ask).
  It keeps its progress in the directory (also within long stretches without a head, such
  as a backfill) and resumes there, also while the importer goes on appending. The progress
  is tied to its permanent batch: a resumed upload takes that batch, another one needs
  `--from-start`, which sends everything again. Lower batches can change between uploads; a
  resumed upload does not send again what went to a lower batch that has expired since
  (`--from-start` does).
- An export keeps the layout it started in when it is continued. One started before layout 3
  writes spill files whole, so an address whose spill file would exceed 256 MB stops it (start
  a new export); one started before layout 2 has no lifetimes either.
- Moving an export between machines while the importer runs: copy `committed` first and the
  log after it (every byte below `committed` is final), or stop the importer. Do not mirror
  with deletion (`rsync --delete`): `uploaded.json`, the upload's progress, lives in the
  directory too. The metadata names the export's layout version.
- A slice is written to the log record by record as it is built, so a deferred merge
  building in the background interleaves with the units and their heads. Its descriptor
  still comes before the head that drops it from `pending`, and no head makes a client read
  it before. But `addr-upload` can send part of a merge before its descriptor, and a run
  that stops while a merge is written (or just after, before the state records it as
  built) writes the whole merge again after the part it kept. The copies are identical;
  they cost disk in a log that is never pruned and a second upload, for a large merge
  gigabytes.
- The log is never pruned: the offsets in the state and in the progress are absolute. That
  is fine for an index of weeks or months; a long-running export would need rotation at a
  head, or a switch to direct upload once `addr-upload` has caught up (not implemented).
- An index that starts as an export stays one (every run passes the same `--out`), and an
  uploaded one cannot switch to an export: a head on Swarm must not reference slices that
  exist only in a directory.

**Incremental sync.** A client that has read everything up to unit `M` takes the cover of
`[0, N)` and reads only its slices that end after unit `M`. A slice that starts before `M`
is read whole and the entries before unit `M` are dropped. A client `d` units behind reads up
to `⌈log2(d + 1)⌉` such slices, each a descriptor and a bucket it has not seen (about 7 after
a day, 10 after a week, 12 after a month; about half that plus one on average). Results the
client keeps per block range stay valid, because a merged slice holds exactly the entries
of the slices it replaces.

**Lifetime.** A lower slice `(L, i)` is in the cover of the head while `N` is in
`[(i + 1)·2^L, (i + 2)·2^L)`, i.e. for `2^L·U` blocks, plus a grace period for clients that
still hold an older head, and longer while a pending merge's expansion uses it. Top-level
slices are permanent. Only the slices in the current cover (and expansions of pending
merges) must stay, and together they hold one copy of the history.

The lower levels are not small, though. On average the live lower slices hold half a
top-level slice of data (2^15 units), just before a top slice is written almost a whole one,
and postage stamps cannot be freed chunk by chunk: a batch pays for every chunk written into
it until the batch expires. The importer therefore stamps the lower levels separately from
the permanent top level, grouped by lifetime (level `L` lives `2^L·U` blocks; level 15 about
291 days) so that each batch expires soon after its slices are dead. A mutable batch does
not help here: it evicts the oldest stamps first, and the oldest live lower slices are the
long-lived ones. See *Full history and cost* for the size.

How the importer stamps (`addr-import` and `addr-upload`, `--batch` and `--lower-batch`):

- A slice `(L, i)` below `L_max` with an even `i` stays in the cover until it merges with
  `(L, i + 1)`: it is dead once the head reaches unit `(i + 2)·2^L`. Written while the head
  has `N` units, its records must live that unit minus `N` more units (a deferred merge is
  counted from its own end, the earliest head it can be written at), at 64 blocks of
  `--slot-secs` per unit (default 12 s, mainnet's slot: 768 s), plus a grace period
  (`--grace-days`, default 7, given to `addr-upload` for an export) for clients holding an
  older head and the cases below.
- An odd `i` is only ever written as the level-0 slice `(0, N − 1)` of a unit whose merge is
  deferred: it is read from head `N`, which lists the merge as pending, until the merge is
  uploaded. Its lifetime by the formula above (`(⌊i/2⌋ + 1)·2^(L+1)`, the unit it is written
  at) is zero: the grace period alone covers it, as it covers the rest of a pending merge's
  expansion from that unit on.
- Each lower slice goes to the `--lower-batch` with the smallest remaining TTL (`batchTTL`
  of `GET /stamps/{id}`, asked at most once a minute) that is at least that long, so the
  batch expires soon after the slice is dead. If none lives long enough, it goes to the
  permanent `--batch`, and the run says how many did. Top-level slices, heads and the origin
  always go to `--batch`.
- The importer never buys or tops up a batch. The operator keeps lower batches of staggered
  lifetimes (for example one bought every few weeks, each living somewhat longer than the
  longest-lived lower level written meanwhile); a slice that no lower batch outlives goes to
  the permanent batch and costs permanent storage. A lower batch Bee cannot tell about (it
  expired, or the request failed) is left out until the next refresh.
- The lifetime assumes the head keeps moving at `--slot-secs` per block. Four things keep a
  lower slice in use longer, and the grace period must cover them: the importer being stopped
  or behind (its last head still lists the slice); a deferred merge taking long to build (its
  expansion stays in use until it is uploaded); a backfill, whose slices are stamped as they
  are written but whose head 0 appears only once all of them are; and, for an export uploaded
  periodically, the time between two uploads (the head that drops a slice is uploaded up to
  one interval after it was written). Past the grace period the slice's batch
  can expire while a head still uses it; topping up that batch (or importing again) is the
  remedy.
- An export records each record's remaining lifetime in the log (layouts 2 and 3), so `addr-upload`
  chooses the batches; a layout-1 export (written before lifetimes) uploads as permanent, and
  `addr-upload` warns when it is given lower batches for one. A layout-1 export stays in
  layout 1 when it is continued: lifetimes need an export started by this build.
  The lifetime is counted from when the record was written, so an upload long after the
  export over-provisions rather than under-provisions.
- A batch fills up as well as expiring: a lower batch must be deep enough for what it is
  chosen for, or the upload fails when it is full. A batch of depth `d` holds 2^(d−16)
  chunks in each of its 65,536 buckets (a chunk address's first 16 bits), and it is full
  when its fullest bucket is: the depth follows that bucket, not the total.
- `addr-upload` refuses an upload its batches cannot take, before it sends anything. It
  counts every chunk the records still to upload stamp, per bucket of the batch each goes
  to as of now, and adds what that batch holds already (`GET /stamps/{id}/buckets`).
  - **One exception:** Bee stamps a chunk it stamped before with the same batch into the
    same slot. So when `uploaded.json` shows that every earlier upload sent everything to
    one batch, and that batch is used again with `--from-start` and no lower batch, the
    larger of the two counts is taken. That assumes the batch serves this index only. With
    lower batches, records move between batches from one upload to the next: a record's
    lifetime is fixed when it is written, while the batches' TTLs count down.
  - **In every other case the counts add up**, an upper bound for the batch choice as of
    the start. A chunk the export lists twice (a merge a stopped run wrote again), or one a
    stopped upload sent already, counts twice. `--no-capacity-check` uploads to a batch the
    check refuses by a few chunks.
  - **Not counted:** a record that moves to a longer lower batch while a long upload runs,
    as the TTLs count down.
  - **A lower batch not usable yet is refused** while records with a lifetime are still to
    be sent: the upload would start using it once Bee confirms it, uncounted.
  - **An import straight to Bee** cannot know its load in advance: Bee refuses the chunk
    once an immutable batch's bucket is full, and the run stops there.
- `--batch` is required unless the Bee node is bee-factory: the node whose `GET /wallet`
  reports chain 1337. There an upload without it takes the batch of the directory's
  earlier uploads, else the node's first usable immutable batch. On any other node no
  batch is taken by default: one batch per index is a choice, never a default.
- Every batch an index is stamped with is recorded, the permanent ones and the lower ones:
  by `addr-upload` in the export's `uploaded.json` (`batches`, kept across
  `--from-start`), and by `addr-import` without `--out` in its state (`batches`). Anyone
  holding a batch ID can top it up, and the batches an index needs to stay retrievable
  are the ones to top up.
- Every batch must be immutable: `addr-import`, `addr-upload` and `import` refuse a mutable
  batch, and one whose mutability Bee does not report. A full bucket of a mutable batch
  overwrites its oldest chunk, which loses write-once records without an error.
- **Choosing and sizing batches** (`.claude/agent/postage.md` for agents working here):
  - `ethswarm stamps [--export <dir>]... [--state <dir>]...` lists the node's batches. For
    each it shows the depth, the fullest bucket against capacity, whether it is immutable
    and usable, and the remaining lifetime, plus which of the given exports and importer
    states recorded it.
  - `ethswarm stamps plan <dir> [--days N]` counts every chunk an export's upload stamps,
    per bucket. It gives the smallest depth that keeps the fullest bucket at most
    `--max-fill` full (default half), for one batch taking everything, and for the
    permanent and lower records apart.
  - With `--days`, `plan` also prices that lifetime at the node's current storage price,
    and prints the command that buys such a batch (immutable, with a `--label`). Buying,
    topping up and diluting stay the operator's action: no command here does them.
  - Example: the mainnet month index of 2026-11-20 stamps 779,755 chunks with a fullest
    bucket of 32. That is depth 21 exactly full and 22 half full; it was uploaded to a
    depth-23 batch, which Bee then reported as 32/128. Followed to unit 413,417, it
    stamped 852,615 chunks with a fullest bucket of 33: depth 21 would now overflow and 22
    is over half full, so `stamps plan` now calls for 23 (it called for 22 at 32).

The cap is what keeps the history from being rewritten: without it, the whole history
would be merged into one new top slice every time `N` reaches a power of two, briefly
doubling the stored data.

## Identifiers

As in the block store (`src/layout.rs`), every SOC identifier is the keccak256 of an ASCII
string; `<chain>` is the decimal chain ID; all numbers in identifiers are decimal.

| Object | Identifier | Payload |
|---|---|---|
| Slice descriptor | `keccak256("eth:<chain>:addr1:slice:<L>:<i>")` | `SliceRecord` |
| Bucket | `keccak256("eth:<chain>:addr1:bucket:<L>:<i>:<k>")` | `BucketRecord` |
| Head (feed update `n`) | `keccak256(topic ‖ n as u64 BE)`, `topic = keccak256("eth:<chain>:addr1:head")` | `HeadRecord` |
| Origin | `keccak256("eth:<chain>:addr1:origin")` | `HeadRecord`: a copy of head update 0 |
| Spill file | Swarm file (`/bytes`), referenced from a bucket | spill pages |
| Bucket pages | Swarm file (`/bytes`), referenced from a paged bucket | bucket pages |

The head identifiers follow Bee's sequence-feed scheme, but the design does not rely on
Bee's feed lookup: that lookup finds the last update by asking for indices until one is
missing, so it always pays at least one retrieval timeout and grows with `n` (about 41,000
updates a year). Every unit gets exactly one head update, also while the importer catches
up after downtime, so `N − n` is constant: `N0`, which a client reads once from the origin
record. A client without a cached head starts from the origin like a returning one.

A client avoids asking for an update that does not exist yet (a miss is a timeout), and
bounds the misses it cannot avoid. It caches the last head it read, or the origin
(`n`, `N`, `last_block_timestamp`):

- **Best:** if the client knows the latest finalized block number `F` from elsewhere (a
  beacon light client, an RPC), the newest update that can exist is `⌊(F + 1) / U⌋ − N0` (update `n` announces
  `N0 + n` units).
  A miss then means the importer is behind.
- **Otherwise, from the time.** Twelve seconds is the slot time; a missed slot has no block,
  so time only gives an *upper* bound on the blocks produced. The client aims low: it does
  not ask for `n + 1` before `last_block_timestamp + 2·U·12 s` (one more unit, plus the
  finality delay), and after a longer pause it targets
  `n + ⌊0.95 · (elapsed seconds − U·12) / (U·12)⌋`, 5 % below the slot count.
- **On a miss** it halves the jump towards `n` and tries again, so a jump of `d` updates
  costs at most `log2(d)` misses. Once the jump is down to `n + 1`, further misses back off
  exponentially (2, 4, 8 … minutes, at most 30). The first update it does get gives the
  exact `units`, and with it the right index for the next step.

All of this runs in the background; the client keeps showing what it has.

- **Without a finalized block number or a clock it trusts** (the inspector): from the cached
  update `n` it probes `n + 1`, `n + 2`, `n + 4`, `n + 8` … until one misses, then bisects
  the last gap. A client one update behind pays two probes (one of them a miss), an up-to-date
  one a single miss; far behind, about `2·log2(d)` probes for `d` new updates, half of the
  bisection's probes misses. Bee answers a missing and an unretrievable chunk alike, so a
  transient failure can settle the search below the newest update; the next search starts
  from what it found and goes on from there.

Unlike the block store, the identifiers are **not** namespaced by a trust anchor: the index
grows incrementally. Each slice binds to the chain through the hash of its last block.

## Record formats

All records start with `MAGIC ‖ VERSION ‖ kind` as in `src/layout.rs` (`"E2S"`, `1`).
Integers are big-endian unless they are varints. A **varint** is unsigned LEB128 (7 bits
per byte, low group first, high bit set on all but the last byte), always in its shortest
form.

Encodings are canonical: the same appearances must give byte-identical records, spill files
and therefore Swarm references, or independent importers cannot be compared. Besides
shortest varints that means the orderings given below, greedy spill pages, zero padding, and
spill files uploaded with Bee's default chunker, unencrypted and without erasure coding
(redundancy level 0), since encryption and redundancy change the reference. Bee 2.8.3
erasure-codes `POST /bytes` unless the request sets `Swarm-Redundancy-Level: 0`, so the
importer sets it. With it, the reference can be computed before uploading
(`src/swarm/file.rs`, checked against Bee at every level boundary), which is how a bucket
names its spill and pages files.

`testdata/addr1-reader-vectors.txt` holds conformance vectors for independent readers: slices
built by the slice builder at the edges of these encodings (spill and pages files of several
pages, pages filled to the last byte, inline entries of exactly 256 bytes and of 257, a bucket
of exactly 4096 bytes inline and of 4097, paged, a spilled record in a paged bucket, a slice
of an index that starts inside it, a slice at mainnet height with block deltas of three
and four bytes, and a tip slice), with every bucket, every address's entries, read back from
those bytes, and an address each slice has no record of; then tip anchors (in the first unit,
at a unit's end, and with the most piece ends), a tip origin and the tip identifiers. A test
(`src/addr/vectors.rs`) fails when the builder's output changes, so a format change shows up
as a diff of that file.

### `SliceRecord` (kind 4), 111 bytes

| Field | Type | Meaning |
|---|---|---|
| header | 5 bytes | `"E2S" ‖ 0x01 ‖ 0x04` |
| `unit_blocks` | u32 | `U` (64) |
| `level` | u8 | `L` |
| `index` | u32 | `i` |
| `first_block` | u64 | the first block the slice holds: `i·2^L·U`, or `S·U` for the slice the start of an index from unit `S` falls into (*Starting at a later block*); always a unit boundary within the slice |
| `last_block` | u64 | `(i+1)·2^L·U − 1` |
| `last_block_hash` | 32 bytes | hash of `last_block` |
| `bucket_count` | u32 | number of buckets `B ≥ 1`; all of `0 … B−1` exist |
| `addresses` | u32 | distinct addresses in the slice |
| `appearances` | u64 | entries in the slice |
| `buckets_root` | 32 bytes | Merkle root over `keccak256(bucket payload)` for `k = 0 … B−1` |
| `roles` | u8 | the role bits the importer detects for this slice (e.g. no `TRACE` without a tracing source) |

`buckets_root` uses the accumulator's keccak256 tree (`src/accumulator.rs`, leaves
zero-padded to the next power of two). It is there for reproducibility: an auditor who
rebuilds a slice can compare it by this root alone. A client cannot check a bucket against
it (see *Verification*).

`B = max(1, ⌈(sum of address-record bytes) / T⌉)`, the records encoded with the 256-byte
spill threshold. A slice without appearances (possible on a dev chain) still has one, empty,
bucket.

### `BucketRecord` (kind 5)

| Field | Type | Meaning |
|---|---|---|
| header | 5 bytes | `"E2S" ‖ 0x01 ‖ 0x05` |
| `level` | u8 | `L` |
| `index` | u32 | `i` |
| `bucket` | u32 | `k` |
| `paged` | u8 | 0: the records follow; 1: they are in a pages file |
| `count` | u32 | number of address records |
| records | | if not paged: `count` address records, ascending by (fingerprint, address) |
| `pages` | u32 | if paged: number of pages |
| `pages_ref` | 32 bytes | if paged: Swarm reference of the bucket pages file |

Address `A` belongs to bucket `k = (u32(h[0..4]) · B) >> 32` and has fingerprint
`fp = h[4..12]`, where `h = keccak256` of the 20 address bytes, `u32` reads big-endian,
and `B` is the slice's `bucket_count`. The multiply-shift spreads addresses evenly over any
`B`, so `B` does not have to be a power of two and buckets average `T` bytes.

Address record:

| Field | Type | Meaning |
|---|---|---|
| `fp` | 8 bytes | fingerprint |
| `n_spill` | varint | `n << 1 | spilled`, where `n` is the number of entries |
| entries | | if not spilled: `n` entries, ascending by (block, slot) |
| `spill_ref` | 32 bytes | if spilled: Swarm reference of the spill file |

Entry: `varint(block_delta) ‖ varint(slot) ‖ role (u8)`. `block_delta` of the first entry
is relative to `first_block` of the slice (its `SliceRecord`'s, so a bucket is decoded with
its descriptor), then to the block of the previous entry (0 for another slot in the same
block).

An address whose inline entries would take more than 256 bytes is **spilled**: its record
holds only `n` and `spill_ref`, and its entries go to a spill file of their own.

Fingerprints are not unique: by chance two addresses in a bucket can share 64 bits of their
hash, and on purpose it takes a 96-bit collision of `h[0..12]` (about 2^48 hashes). Records
are therefore ordered by fingerprint and then by the 20 address bytes, which the importer
knows although the record does not carry them. A client reads every record with its
fingerprint, and verification (below) drops entries that are not about its address.

**Paged buckets.** A bucket whose inline payload, header included, would exceed 4096 bytes is
stored paged: the bucket SOC holds only the header, `count`, `pages` and `pages_ref`, and the
records go to a pages file. Pages are 4096 bytes, `count (u16) ‖ records`, filled greedily in
record order, zero-padded except the last; page `p` is the `p`-th data chunk of the file. A
client binary-searches the pages by the fingerprint of their first record, paying a path
through the file's tree per probe.

Paging is rare by chance (0.01–0.06 % of buckets at `T = 2816`, measured) but can be forced:
addresses that share `h[0..4]` share a bucket for every `B`, and 340 single-entry records
(12 bytes each) already overflow a chunk. Grinding 340 such values costs about 1.5 × 10^12
hashes, and a single transaction can put them on chain as `WORD`s. Paging keeps every slice
writable in that case, every bucket SOC a single chunk (which `src/swarm/soc.rs` requires),
and the cost to the affected addresses' lookups a few extra chunks. A per-slice salt in the
bucket hash would prevent the grinding, but it would also give a client's address a
different bucket set in every slice, so whoever sees the whole lookup could intersect them
down to the address itself.

### Spill file

A Swarm file made of 4096-byte **pages**. Page `p` is exactly the `p`-th data chunk of the
file, so a client fetches any page on its own:

| Field | Type | Meaning |
|---|---|---|
| `count` | u16 | entries in this page |
| `first_block` | u32 | block of the first entry |
| entries | | as in the bucket; the first `block_delta` is relative to `first_block` (so 0) |
| padding | | zero bytes to 4096, except in the last page, which has none |

Pages are filled greedily: an entry goes into the current page if it fits, else it starts
the next page. No page is empty.

The client learns the number of pages from the file's span (`⌈span / 4096⌉`), reads the
last page for the newest entries, and binary-searches pages by `first_block` for a block
range. `u32` block numbers last until block 2^32, more than 1600 years of 12-second slots.

### `HeadRecord` (kind 6), 70 + 5·p bytes

| Field | Type | Meaning |
|---|---|---|
| header | 5 bytes | `"E2S" ‖ 0x01 ‖ 0x06` |
| `first_block` | u64 | `S·U`, the first block the index covers (0 for an index from genesis); the same in every update and the origin, `S < N` |
| `units` | u64 | `N`, the number of complete units, at most 2^26 (spill pages store block numbers as u32) |
| `last_block` | u64 | `N·U − 1` |
| `last_block_hash` | 32 bytes | hash of `last_block` |
| `last_block_timestamp` | u64 | timestamp of `last_block` (seconds) |
| `pending_count` | u8 | `p`, the number of deferred merges |
| `pending` | `p` × (u8 level ‖ u32 index) | the deferred merged slices, strictly ascending by `(i·2^L, L)`, the grid's first unit and the level (for an index from unit `S`, not the unit the slice holds from): an outer merge deferred while an inner one is pending starts at the same unit; each ends after unit `S` |

## Client lookup

Newest first, for address `A`:

1. Read the head as described under *Identifiers* (from the cached head or the origin) → `S`,
   `N` and the pending merges.
2. Compute the cover of `[0, N)`, expand the pending slices, and take the slices that end
   after unit `S`, or after unit `M ≥ S` for an incremental sync. For `S > 0`, show the
   blocks before `S·U` as not covered.
3. For each slice, newest first: read the `SliceRecord` (immutable, cached forever), compute
   `k` and `fp`, read bucket `k`, and scan it for `fp` (records have variable length, so the
   2.8 KB are read front to back). For a paged bucket, binary-search its pages.
4. For a spilled address, walk the spill file's tree from its root chunk to the last page,
   then earlier pages as the user scrolls. (`ethswarm` reads a spill file of up to 256 MB
   whole; a larger one page by page, every page for a lookup, the newest pages in the
   inspector's spill view.) Each tree level is one chunk and one round
   trip: root and page for up to 128 pages, one intermediate level more up to 16,384 pages
   (≈ 16 million entries). A binary search over pages costs such a path per probe.
5. Stop when the screen is full; continue with older slices on demand.

Descriptors of all slices in the cover can be fetched in parallel, then all buckets in
parallel: two round trips for a cold lookup, one when the descriptors are cached.

Oldest first is the same in the opposite order.

## Verification

- **Most entries can be checked.** Fetch the header of the block from the block store
  (verified against the trust anchor), then the evidence for the role:
  - `FROM`, `TO`, `WORD` from the input or init code, `AUTH`: the transaction (sender and
    authorities by signature recovery; a created contract's address from sender and
    nonce).
  - `EMITTER`, `TOPIC`, log `WORD`: the receipt.
  - `BLOCK` (slot 0): the header itself (beneficiary) or the body (withdrawals, uncles),
    checked against the header's roots. A pre-merge reward `author` from a trace is the
    beneficiary of the block or an uncle, so the same evidence applies.
  - `TRACE`: cannot be checked from the block. Internal calls are not recorded in the
    transaction or the receipt; checking one needs re-execution with the state, or an
    execution proof. A client trusts the importer for these entries, or compares
    importers. Every other role, `WORD` included, comes from the transaction, the receipt
    or the header.
- **Checking one transaction is cheap only if the block store supports it.** Today's block
  store, like devp2p, delivers only whole bodies (164 KB on average at the tip), and the
  client recomputes `transactionsRoot` from all of them. To read one transaction, the block
  store must add receipts, a per-block table of transaction offsets in the body file, and
  the internal nodes of the transaction and receipt tries for proofs against
  `transactionsRoot` / `receiptsRoot`. The formats belong in `soc-block-store.md`; the
  sizes are under *Measurements*.
- **Completeness cannot be proved to the client.** A bucket is signed by the importer but
  says nothing verifiable about what it leaves out. Proving absence needs a commitment to
  "all addresses in this block" from a source the client already trusts, and block headers
  have none (`logsBloom` is lossy, nearly saturated on current blocks, and over the whole
  history about as large as TrueBlocks' blooms). What the design offers instead:
  - *Reproducibility.* Slices are deterministic: anyone with a node can rebuild one and
    compare `buckets_root`. TrueBlocks offers the same.
  - *Attribution.* A signed bucket that lacks an appearance the chain shows is permanent
    evidence against its owner.
  - *Independent importers.* If several parties build the index under their own keys, a
    client first compares their `SliceRecord`s for the slice. They must match in
    `bucket_count`, `roles`, `addresses`, `appearances` and `buckets_root`. Importers that detect different roles (one has
    traces, one has not) are not comparable. If the descriptors match, the client reads
    the same bucket `k` from each importer and compares the bucket payloads (or their
    keccak256). If they agree, the list is complete unless all of them omit the same
    entries. Comparing only `buckets_root` is not enough: a bucket carries no proof against
    that root, so a dishonest importer could copy an honest root and serve a different
    bucket. This costs one more descriptor and bucket per slice and importer, and it
    requires the detection rules and canonical encodings above to be followed exactly.
  - Real proofs need an index committed by the protocol itself, or zero-knowledge proofs
    that a slice was built correctly from the blocks. Neither is implemented; how they
    could be added, with a public commitment and fraud proofs as steps on the way, is in
    [completeness-proofs.md](completeness-proofs.md).
- **An index from a later block claims nothing before it.** Its head states the start, and
  every descriptor must start where that start makes it (`addr-verify` and `addr-lookup`
  check this). Importers with different starts are compared on the slices that hold the
  same units in both: those that begin at or after both starts.

## Tip index (unfinalized blocks)

Status: **being implemented** on `feature/tip-index`. The records, identifiers, the tip
grid (`src/addr/tip.rs`), the slice builder for tip slices (with conformance vectors) and
the importer `ethswarm addr-tip` (`src/addr/tip_import.rs`, *Writing*) are done; the reader
is not yet.

The finalized index runs about 13–32 minutes behind the chain (*Design constraints*). The
tip index covers the blocks after it, up to the newest block, so that a wallet shows a
transaction about half a minute after its block instead of half an hour later. It keeps the
constraints above: nothing is overwritten, entries are found by bucket, not by address,
and a client avoids asking for chunks that do not exist yet and bounds the misses it
cannot avoid, as it does for the head (*Identifiers*).

### Naming by block hash

The finalized index names a slice by its position (`L`, `i`), which is why its blocks must be
final: a slice built from a block that a reorg later replaces would keep that name forever.
A tip slice is named by the **hash of its last block** instead. A block hash fixes the
block and, through the parent hashes, every block before it, so a tip slice's content is
determined by its name and its role set, whatever happens to the chain later:

- after a reorg, the new canonical blocks have other hashes and get their own tip slices;
  nothing is replaced;
- the slices of orphaned blocks are never read again and expire with their batch.

Tip slices are aligned like the finalized ones, but on single blocks: tip slice `(L, h)`
covers the `2^L` blocks ending at the block with hash `h`, whose number `b` satisfies
`(b + 1) mod 2^L = 0`, for tip levels `0 ≤ L ≤ 6`. Level 6 is 64 blocks, one unit: the
tip index stops where the finalized index takes over.

The **role set** `<r>` (the `roles` byte, in decimal) is part of every tip identifier.
Built with another role set, the same blocks give other slices (with `TRACE`, more
entries), so a tip importer that changes its role set publishes under a new `<r>` and never
a second version of a slice that exists. Today's tip has `<r>` = 223 (`0xDF`, below).

| Object | Identifier | Payload |
|---|---|---|
| Tip origin | `keccak256("eth:<chain>:addr1:tip:<r>:origin")` | `TipOriginRecord` |
| Tip anchor | `keccak256("eth:<chain>:addr1:tip:<r>:<h>")` | `TipAnchorRecord` |
| Tip slice descriptor | `keccak256("eth:<chain>:addr1:tip:<r>:<L>:<h>")` | `SliceRecord` |
| Tip bucket | `keccak256("eth:<chain>:addr1:tip:<r>:<L>:<h>:<k>")` | `BucketRecord` |

`<h>` is the block hash as `0x` and 64 lowercase hex digits; the other numbers are decimal,
as in *Identifiers*.

- `SliceRecord` and `BucketRecord`: the finalized ones, unchanged, with `unit_blocks` = 1
  (a finalized slice has 64), `level` = `L`, `index` = `b >> L`,
  `first_block` = `b + 1 − 2^L`, `last_block` = `b`, `last_block_hash` = `h`,
  `roles` = `<r>`. Buckets, spill files and bucket pages as in a finalized slice of the
  same blocks, with `T` and the spill threshold unchanged. A reader tells a tip slice by
  `unit_blocks` = 1 and checks that `last_block_hash` is the hash it asked for.
- `TipAnchorRecord` (kind 7, one per block `b`): `"E2S" ‖ 0x01 ‖ 0x07`, `block` (u64,
  `b`), `hash` (32 bytes, `h`), `unit_end_hash` (32 bytes: the hash of block
  `U·⌊b/U⌋ − 1`, the last block of the previous unit; all zero for a block of the first
  unit, `b < U`, which has no previous unit), `count` (u8), then `count` hashes
  of 32 bytes: the last blocks of the pieces that cover `[U·⌊b/U⌋, b]` with tip levels
  0–6 (*Reading*, step 4), largest first, `b` itself excluded. A block's anchor is
  determined by `h`, so it stays write-once.
- `TipOriginRecord` (kind 8, written once): `"E2S" ‖ 0x01 ‖ 0x08`, `roles` (u8, `<r>`),
  `first_block` (u64: the first block with tip slices), `block_secs` (u32: the chain's
  slot time, for the client's `δ`).

A reader refuses, as the writer never writes:

- an anchor whose `unit_end_hash` is zero for `b ≥ U`, or non-zero for `b < U`, or whose
  `count` is not the number of pieces before `b` in its unit;
- an anchor or a tip slice that ends beyond block `2^32 − 1`: entries hold block numbers
  as u32 (a finalized slice is bounded there by its head, `units` ≤ 2^26);
- a tip origin with `roles` = 0, a `first_block` off a unit boundary or beyond
  `2^32 − 1`, or `block_secs` = 0.

### Writing

The importer follows the newest block (`latest`), not the finalized one, and publishes
**block by block, in order**: for block `b` it uploads the tip slices that end at `b`
(level 0, and every level `L ≤ 6` with `(b + 1) mod 2^L = 0`, each buckets first and
descriptor last, larger levels first), then `b`'s anchor, and only then starts on `b + 1`.
So when the anchor of `b` exists, every tip slice and anchor of `b` and of its ancestors
back to where the importer started exists too. A reader may rely on this.

On a reorg it does the same for each new canonical block from the common ancestor on; it
never deletes or rewrites anything. When it starts, restarts or falls behind, it first
builds the blocks from the published finalized head's `N·U` up to `latest` in the same
order, final blocks included: a client covers from that head, not from finality. It
writes the tip origin once, after the anchor of the first block it publishes, and stamps
that same origin again on each batch it moves to, so that the origin outlives the tip's
short-lived batches.

Each block is held by one tip slice per level, seven in all, plus its anchor, and the
finalized slices hold it again once it is final. A tip slice is needed until the published
finalized head covers its blocks, plus a **tip grace period** for the finalized importer
being stopped or behind. It can be shorter than the lower levels' `--grace-days`: a
client always reads the newest finalized head before it covers the rest with tip slices
(*Reading*), so a client holding an old head does not need old tip slices.

A tip slice needs only the block and its receipts (`eth_getBlockReceipts`), so any RPC
node can feed it: no archive node, no tracer and no frame index.

### Reading

The client needs one thing from a source it already trusts for the chain's head: the hash
of a recent block `t` (a beacon light client's optimistic header, signed by the sync
committee, or an RPC node). The hashes of the pieces' ends between the finalized head and
`t` come from the anchors.

1. Read the tip origin once per index and role set, and cache it. A miss means the index
   has no tip for that role set: the client stops here and shows the finalized index
   only. This costs one timeout, once.
2. Find the newest finalized head (*Identifiers*) and read the finalized index as before,
   up to block `N·U − 1`. The head's `last_block_hash` is the hash of block `N·U − 1`.
3. Take `t` at least `δ` old (`δ` covers the importer's build and upload time, about 30 s
   on Ethereum). Read `t`'s anchor: it names the piece ends inside `t`'s unit and the hash
   of the previous unit's last block. While that block is at or after `N·U`, it is the end
   of a level-6 piece; read its anchor in turn for the unit before. The chain of anchors
   must end at a `unit_end_hash` equal to the head's `last_block_hash`; if it does not,
   the importer's tip and its finalized head disagree, and the client shows no tip. With
   the head up to about 160 blocks behind, that is up to three anchors, one round trip
   each.
4. The pieces covering `[N·U, t]` are every complete unit as a level-6 slice and, in
   `t`'s unit, one slice for each set bit of the remaining length, highest first. Because
   the range starts on a unit boundary, every piece is aligned. Read their descriptors and
   buckets: at most two level-6 slices and six smaller ones, so 8 descriptors and
   8 buckets, in two parallel round trips, and more for a spilled address or a paged
   bucket, as in a finalized slice. Each new block then costs its anchor, one level-0
   descriptor and one bucket.
5. Show these entries as **unconfirmed**. When a head arrives whose `N` covers them, drop
   the tip entries up to the new `N·U − 1` and show the finalized ones instead. A reorg
   changes `t`'s hash, so the client follows other anchors and reads other tip slices.

The anchors are the importer's claim about the chain between the finalized head and `t`,
checked at both ends (the head's hash and `t` from the client's own source). An entry is
checked like a finalized one once the client has the block's header.

**Misses.** By the in-order rule, only `t`'s anchor can be missing when the tip is alive;
everything an anchor names exists. On a miss the client tries an older `t`, then backs off
as it does for the head (*Identifiers*). A tip that stays missing for minutes means the
tip importer is stopped or far behind; the client shows the finalized index until it
catches up. If finality stalls, the range grows by one level-6 slice and one anchor per
unit; an hour without finality adds about five of each.

### No `TRACE` in tip slices

Tip slices carry every role except `TRACE` (internal calls, creations and self-destructs);
their role set is `0xDF` (223). This is a decision, not a limitation of the tip:
`trace_block` keeps up with one block every 12 seconds. It is left out because wallets are
not expected to show what only traces find (Punicus is expected to stop showing `TRACE`
hits), and without it the tip importer works with any RPC node.

What a reader misses in the tip depends on its filter, because a tip entry lacks the
`TRACE` bit the finalized entry will have:

- **A filter without `TRACE`**, such as `FROM | TO | TOPIC | BLOCK | AUTH` (`0xCB`): the
  tip and the finalized index show the same entries. Only the roles grow once final.
- **A filter with `TRACE`**, such as the transfer filter of *Appearances*
  (`FROM | TO | TOPIC | TRACE | BLOCK | AUTH`, `0xEB`): an entry with
  `roles & filter == TRACE` is shown from a finalized slice and hidden in the tip. That is
  the `TRACE`-only entries, and also entries that are `WORD | TRACE` or
  `EMITTER | TRACE`. Example: a Safe payout names the recipient in the calldata of
  `execTransaction` (a `WORD`) and pays it in an internal call.
- **Internal ETH transfers** are among those: a withdrawal paid out by a contract, a
  multisig payout or a swap paying out ETH changes the recipient's balance, and the only
  role the wallet's filter keeps for it is `TRACE`. A wallet that drops `TRACE` does not
  show them at all, in the tip or after finality. Token transfers are not affected: they
  are `TOPIC` appearances, in the tip as well.

Under a filter with `TRACE`, the delayed entries show up once a finalized slice holds the
block with `TRACE`: about 13–32 minutes later for a finalized index built with traces that
follows the chain. No deployment does that today: `--follow` refuses `--trace-index`, and
the month index, the one deployment that follows the chain, has no `TRACE` at all.

Which filter wallets use (whether `TRACE` stays in the transfer filter of *Appearances*)
is the readers' decision; `addr-stats` reporting the share of entries with
`roles & 0xEB == TRACE` next to `TRACE` only would give it a number. Adding `TRACE` to the
tip later is a new role set (`<r>` = 255) with its own tip origin.

### Postage

Tip slices are dead within an hour, but a batch cannot release single chunks, and Bee
refuses a batch living a day or less. They therefore go to their own `--tip-batch`, never
to the permanent or the lower batches: one immutable batch bought per week, which takes
that week's tip slices and lives the week plus the tip grace period, about ten days with a
grace period of three. A mutable batch, which overwrites its oldest stamps, would fit the
tip's access pattern, but the project refuses mutable batches (`.claude/agent/postage.md`).

An estimate for Ethereum, not measured yet. Without `TRACE`-only entries (13.9 % of today's
sample, *Slice length*) a block has about 1,640 appearances. Tip level 6 is a 64-block
slice, measured at 3.17 chunks per 1000 appearances (*Measurements*); smaller tip levels
are sparser, down to level 0, where each one-block slice carries a descriptor, a rounded-up
bucket count and an address record for few entries: perhaps 6 chunks per block. All seven
levels and the anchor come to about 40 chunks per block, 290 K a day and 2.0 M per weekly
batch, a mean of about 31 per batch bucket. For a uniform hash the fullest bucket is then
near 57, under depth 23's half-full line of 64, but the estimate is not tight enough to
tell 23 from 24 (at 2.3 M chunks it sits on the line). At the price of 2026-12-02
(211,170 PLUR per chunk per Gnosis block) a ten-day batch costs about 31 BZZ at depth 23
and 61 BZZ at depth 24: **about 130–265 BZZ a month**, 5–10 % of the permanent and lower
batches. Depth 24 is the safe one to buy until `addr-stats` measures one-block slices.
Gnosis Chain has 2.4 times as many blocks a day, but far fewer appearances per block.

### Open points

- **`δ`.** How long after a block the client asks for its anchor; the importer's latency
  on mainnet is not measured yet.
- **Long non-finality.** Hours without finality make the anchor chain and the cover long;
  anchors that also name earlier unit ends, and tip levels above 6, would shorten them, at
  the cost of more writes.
- **Several importers.** Tip slices and anchors are as deterministic as finalized slices,
  so the comparison under *Verification* applies to them as well.
- **The wallet filter.** Whether `TRACE` stays in it (above).

## Measurements

The index tables below were measured on 2026-11-20 and 21 with `addr-stats`, under the
current detection rules and with traces. The block-store table (*Verification data*) is
older, see there. The source was nuc's Erigon v3.8.1 archive node (`--rpc`, `--traces`: `TRACE` from
`trace_block`), plus zbox's geth for receipts before Byzantium (`--receipts-rpc`). Every
block's receipts were checked against its header, and every slice was built with the real
encoder. `trace_block` misses the target of a failed internal creation (*Detection rules*), which the
frame index has. The difference is far below the precision of these tables.

**Reproducing them:** `ethswarm addr-stats --level L --at <block> [--at …] [--traces]`
builds every slice of levels `0..=L` in the level-`L` window around each block, and prints
one table per window:
- the per-level columns below: addresses, appearances, bytes per appearance, buckets,
  paged buckets, spilled addresses, chunks (every chunk of the spill and pages files
  included), chunks per 1000 appearances, and the largest bucket;
- each window's `WORD`, `TRACE` and `TRACE`-only shares.

A window is the aligned slice that contains the `--at` block; it does not start there. The
`Level 0` row of a `--level 5` window (2,048 blocks) gives a per-era row below, and
`--level 8` the slice-length table. The commands are in [runbook.md](runbook.md), step 7.
Two runs of the six later windows, one of them paused and resumed many times while Erigon
caught up, gave byte-identical tables.

**Sampled:**
- the 2,048 blocks of the level-5 window around each of 1M, 4M, …, 22M and 26.4M;
- the 16,384 blocks 26,394,624 to 26,411,007 (level 8).

The earlier figures (2026-11-16, throwaway scripts on zbox's geth, no traces, an older and
stricter heuristic) are in this file's history.

### Per era (64-block slices, `T = 2816`)

| Window around block | Txs / block | Appearances / block | `WORD` only | With `TRACE` | `TRACE` only | Addresses / slice | Bytes / appearance | Buckets / slice | Chunks / slice |
|---|---|---|---|---|---|---|---|---|---|
| 1,000,000 | 3.8 | 10.5 | 0.4 % | 80 % | 0.8 % | 234 | 6.20 | 1.7 | 3.8 |
| 4,000,000 | 58 | 141 | 3.6 % | 91 % | 4.4 % | 3,231 | 6.43 | 18 | 30 |
| 7,000,000 | 90 | 270 | 3.0 % | 82 % | 7.1 % | 7,061 | 6.88 | 39 | 56 |
| 10,000,000 | 132 | 468 | 4.2 % | 73 % | 9.8 % | 13,169 | 7.23 | 71 | 95 |
| 13,000,000 | 179 | 692 | 6.6 % | 85 % | 13.8 % | 14,618 | 6.51 | 83 | 137 |
| 16,000,000 | 129 | 540 | 3.9 % | 85 % | 13.7 % | 12,905 | 6.57 | 72 | 101 |
| 19,000,000 | 169 | 709 | 8.9 % | 80 % | 12.3 % | 16,626 | 6.63 | 93 | 136 |
| 22,000,000 | 136 | 720 | 3.4 % | 76 % | 15.0 % | 18,354 | 6.80 | 102 | 137 |
| 26,400,000 | 315 | 1,622 | 5.5 % | 76 % | 18.0 % | 30,495 | 6.28 | 188 | 314 |

- **With `TRACE`:** the share of appearances that traces find, alone or with another role.
- **`TRACE` only:** the share found by traces alone. Those are the internal transfers and
  calls an index without traces misses: under 1 % in 2016, 12–18 % from block 13,000,000
  on (13.9 % over the larger 16,384-block sample of today).
- **Bytes per appearance** include spill files.
- **Chunks per slice** count the slice record, buckets, pages and spill-file chunks.

### Slice length (16,384 blocks from 26,394,624, `T = 2816`)

1,900.6 appearances per block (280.6 transactions), `WORD` only 4.3 %, with `TRACE`
58.9 %, `TRACE` only 13.9 %. Per slice of each level, on average:

| Slice | Level | Addresses | Appearances | Bytes / appearance | Buckets | Spilled addresses | Chunks | Chunks / 1000 appearances | Paged buckets |
|---|---|---|---|---|---|---|---|---|---|
| 64 blocks | 0 | 50,175 | 121,636 | 7.33 | 281 | 92 | 386 | 3.17 | 0.014 % |
| 256 | 2 | 155,463 | 486,546 | 6.64 | 936 | 518 | 1,510 | 3.10 | 0.010 % |
| 1,024 | 4 | 485,966 | 1,946,184 | 6.11 | 3,175 | 1,865 | 5,411 | 2.78 | 0.018 % |
| 4,096 | 6 | 1,545,865 | 7,784,734 | 5.67 | 10,780 | 6,736 | 19,790 | 2.54 | 0.021 % |
| 16,384 | 8 | 4,414,354 | 31,138,936 | 5.16 | 34,906 | 25,544 | 71,759 | 2.30 | 0.057 % |

Longer slices are denser: the per-address overhead (fingerprint and count) is shared by more
entries. Top-level slices are 256 times longer than the longest one sampled, so the
full-history figures below, which use the 16,384-block values, should be on the high side.
The largest inline bucket, at 4,076–4,093 B on every level, nearly fills its chunk; fuller
ones were paged (the last column).

The two samples of today differ: the 2,048-block window at 26.4M has 1,622 appearances per
block and 76 % with `TRACE`, the 16,384-block window around it 1,901 and 59 %. The rest of
the larger window holds a burst of addresses without `TRACE` (about 53 K per 64-block slice,
probably event recipients). The rows below use the larger sample's 1,901, so they lean high:
it is not the steady state.

`T` was chosen from the earlier sample: `T = 3072` saved 4 % of the chunks but overflowed
0.4 % of the buckets of the longest slice; `T = 2560` cost 5 % more chunks than `T = 2816`.

### Full history and cost

| | Value |
|---|---|
| Appearances, genesis to block 26,460,000 (linear between the per-era samples up to 22,000,000, then to the 16,384-block sample's 1,901 per block at 26,400,000, in place of the 2,048-block window's 1,622) | ≈ 15.4 billion |
| One copy of the index (5.16 B and 2.30 chunks per 1000 appearances) | ≈ 80 GB, ≈ 35.5 M chunks |
| Growth at the current rate (1,901 appearances per block, 216,000 blocks a month) | ≈ 0.94 M chunks per month |
| Postage batch, as `stamps plan` sizes it (fullest bucket at most half full, `--max-fill 0.5`) | depth 27: the fullest bucket ≈ 31 % full today (≈ 645 of 2,048 chunks, for a uniform hash), half full at ≈ 58 M chunks: about 2 years of headroom |
| Postage batch, filled to Bee's effective volume (the fullest bucket about full) | depth 26: 55.7 M chunks effective, about 21 months; its fullest bucket is ≈ 63 % full today |
| Postage price on 2026-11-16 | 205,492 PLUR per chunk per Gnosis block (`lastPrice()` of the PostageStamp contract) |
| Monthly cost | depth 27: 2^27 × 205,492 × 518,400 blocks ≈ 1,430 BZZ ≈ $96; depth 26 half that, ≈ 715 BZZ ≈ $48, at $0.067 per BZZ |
| Lower levels, live | data of 2^15 units on average (≈ 2.1 M blocks × 1,901 × 3.0 per 1000 ≈ 12 M chunks), up to twice that just before a top slice is written |
| Lower levels, written | each block about 8 times: ≈ 10.4 M chunks per month (3.17 per 1000 at level 0) |
| Lower levels, postage | stamps cover written chunks until their batch expires; with batches grouped by lifetime, about 25–37 M slots at any time. Half full (`stamps plan`): depth 26 at the low end, 27 at the high end, ≈ 715–1,430 BZZ ≈ $48–96 per month. Filled to Bee's effective volume: one depth-25 batch (≈ 25.8 M effective) only just at the low end, two at the high end, ≈ $24–48. More if lifetimes are matched poorly |
| **Total** | **≈ $144–192 per month** as `stamps plan` sizes the batches, **≈ $72–96** filled to Bee's effective volume, at the prices of 2026-11-16 |

Postage prices and the BZZ exchange rate move; the chunk counts are what to recompute
against. Traces and the current rules raise the appearances by about 18 % over the earlier
estimate taken to the same block. Denser slices (more entries per address) take back part of that: the index is
about 11 % more chunks. A lower `L_max` makes the lower levels cheaper (they hold up to one top slice) and
cold lookups more expensive (one bucket per top slice): `L_max = 14` would cut the lower
levels to a quarter and need 25 top slices today instead of 6.

### Client

| Operation | Data |
|---|---|
| Cold full-history lookup, typical address (13 slices today, at most 22 until late 2027) | 13–22 buckets of ≈ 2.8 KB + as many 111-byte descriptors: ≈ 40–65 KB |
| Incremental sync, `d` units behind | up to `⌈log2(d + 1)⌉` new slices, each a descriptor and a bucket, in two round trips: after a day up to 7 (≈ 10–20 KB), after a month up to 12 |
| While a merge is pending | up to `L + 1` buckets instead of one for the pending slice (up to 17 for a top-level merge) |
| Spilled address | per slice, the path from the spill file's root to its last page (2–3 chunks) for the ≈ 1,000 newest entries |
| Storage on the phone | the results for its own addresses; descriptors are cached forever |

### Verification data (block store, per block)

Measured on 2026-11-16 against zbox's geth with throwaway scripts, not `addr-stats`: one
block in 5,000 over the whole chain for the body sizes, and 8 consecutive blocks in 100,000
for the receipt sizes.

| From block | Tx-trie inner nodes | Tx proof, avg / max | Body | Receipts |
|---|---|---|---|---|
| 1,000,000 | 0.1 KB | 126 B / 1.0 KB | 1.1 KB | 1.1 KB |
| 7,000,000 | 3.8 KB | 733 B / 1.2 KB | 19 KB | 44 KB |
| 13,000,000 | 6.7 KB | 860 B / 1.7 KB | 84 KB | 101 KB |
| 19,000,000 | 5.9 KB | 869 B / 1.6 KB | 154 KB | 106 KB |
| tip | 12.4 KB | 1.08 KB / 1.6 KB | 164 KB | 192 KB |

Trie sizes were computed from the trie shape (keys `rlp(index)`, 32-byte child references),
not from the node. Receipts are canonical RLP including the 256-byte logs bloom, which is
about 41 % of all receipt bytes and can be recomputed from the logs.

With offsets and trie nodes in the block store, checking one current transaction reads the
header SOC (≈ 1.5 KB), the body file's root chunk (≈ 1.3 KB), the one or two data chunks
holding the transaction, and one or two chunks of offsets and trie nodes: **≈ 11–23 KB**,
and about as much again for its receipt. Without them it reads the whole body, and the
receipts on top for log roles.

## Open questions

- **Relation source.** Without traces (`TRACE`) internal ETH transfers are missing. nuc now
  runs an Erigon v3.8.1 archive node, but `trace_block` manages only about 1–2 blocks/s
  there, most of a year for the whole history. Settled by Erigon's own index of call-frame
  addresses (#8, part 12): `tools/erigon-trace-export` writes it as A1TR files, which
  `addr-import --trace-index` reads. TrueBlocks' published index cannot be the source
  under the current rules: it holds the words of trace data, without marking them.
- **Where the blocks come from.** The index does not care: an entry is (block, slot). Since
  2025 execution clients can drop pre-merge bodies and receipts, and many nodes do, while
  post-merge history is still served over devp2p; eth/69 announces each peer's earliest available block, so a
  client can choose peers without probing. A split worth evaluating: pre-merge blocks
  (including receipts) on Swarm, post-merge **headers and their proofs** on Swarm (≈ 1.15
  chunks per block), post-merge bodies and receipts from devp2p, checked against those
  headers. devp2p delivers whole blocks only, so this suits a wallet that checks a
  transaction when it is opened. If post-merge history expiry follows, Swarm takes over
  block ranges as they leave the devp2p window.
- **Head of chain.** The index runs up to about 32 minutes behind. A wallet that needs "paid just
  now" uses RPC or a light client for the last blocks until the tip index (*Tip index
  (unfinalized blocks)*, being implemented) covers them.
- **Privacy default.** `T` sets the k-anonymity of a single bucket request, but a whole
  lookup can be intersected across slices (see *Design constraints*). A wallet may fetch
  decoy buckets or use its own Bee node; how much that buys is open.
- **Block store.** Receipts, transaction offsets and trie nodes (above); moving the header
  accumulator to a Merkle Mountain Range (the same doubling scheme) would remove the
  "extending the range changes the anchor" limitation.
- **Tracer-dependent edge cases.** `TRACE` is defined by an RPC format, not by the EVM, and
  tracers differ at the edges:
  - whether a call that fails before it executes (insufficient balance, the depth limit)
    gets a frame;
  - failed creations: settled by the rule (every frame at entry, owner decision
    2026-11-20). Erigon's index records the target whatever the outcome; `trace_block`
    names it only for a creation that succeeded, which is why a top-level creation's target
    is taken from the transaction and a failed internal creation needs the index;
  - frames of precompile calls (precompiles are below `0x…ffff` and never indexed, so
    this matters only where it changes another address's frame, such as a failed creation).

  Comparing Erigon's index with Erigon's `trace_block` (#8, part 12) showed where the two
  differ on one client: only failed creations. What Reth or Nethermind trace at the other
  edges (a call that fails before it executes) is still open; a frame tracer with an
  enter hook (Geth-style, which Erigon, Geth and Reth support) reproduces the rule on any
  of them.
- **Genesis allocations.** TrueBlocks indexes the prefunded addresses of the genesis
  state at block 0 (about 8,900 on mainnet). Adding them needs the allocation list as an
  input (it is not in any block), and a convention for its slots.
- **Adding traces later.** A slice's `roles` byte says what was detected; a slice rebuilt
  with traces would have to be published under a new namespace.
