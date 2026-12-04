# lc1: light-client records on Swarm (spec)

Status: **built up to the follower** (`src/lc1/`): records, sources, verification, the
publisher and `lc1-check`; publishing waits for M1's `ethswarm follow` (2026-12-03). Milestone M6 of
[explorer-follower-plan.md](explorer-follower-plan.md). Figures marked *measured* were
taken on 2026-12-03 from a public Lodestar v2.0.0 mainnet node; the rest are derived from
the consensus specs.

lc1 carries a browser from a trusted checkpoint to the newest finalized beacon header, and
gives it the `historical_summaries` that blocks1's period proofs are checked against. Every
record is untrusted input: the reader verifies each one against the sync committee it
already trusts, so a wrong record can stall a reader but never mislead it, and anyone may
publish a second copy under their own key.

## What a reader does with it

1. **Start.** On a first visit the app has an anchor from its HTML: a period `a` and a
   finalized beacon block root `r`. It reads `bootstrap:<a>` and checks that the header's
   `hash_tree_root` is `r` and the committee branch holds. A returning visit starts from
   the committee and finalized header it kept in IndexedDB instead.
2. **Walk the periods.** From the wall clock it computes the current period `P`. For every
   period `p` from its own up to `P − 1` it reads `update:<p>` and applies it: the update is
   signed by committee `p`, which it trusts, and names committee `p + 1`. `update:<P − 1>`
   is written one epoch after period `P − 1` ends, so during the first epoch of `P` it may
   not be there yet: the reader then stops the walk at `P − 2` and reads it again on its
   next sync.
3. **Freshness.** It computes the current epoch `E` and reads `finality:<E − 1>`; if that is
   not there yet, `E − 2`, and so on for at most 8 epochs, after which it reports the
   publisher as behind. The record is signed by the committee of its signature slot. A
   record it cannot verify yet (signed in period `P` while it has no `update:<P − 1>`) is
   stepped back over like a missing one: the records of the last epochs of `P − 1` were
   signed by committee `P − 1`, so a reader stays current through the grace epoch, at
   most one epoch behind, and keeps the newest finalized header it verified.
4. **Closed periods.** When blocks1 needs a period proof, it reads `summaries:<P>` (or the
   newest one it can verify), checks the finality update inside it, and the branch from
   `historical_summaries` to that update's finalized `state_root`. The list's length says
   which periods are closed: the reader asks blocks1 only for period records that exist.

Every identifier follows from the clock, the anchor and the chain's parameters, so the
reader never lists or probes, except the bounded step back in 3, which absorbs a
publisher that is a little late.

## Identifiers

`<chain>` is the execution chain ID as in the other datasets (`1` mainnet, `100` Gnosis).
Numbers are decimal. Every record is a SOC whose identifier is `keccak256` of the string,
owned by the publisher's key (the explorer's key for the first publisher).

| Record | Identifier | Kind | Holds | Written |
|---|---|---|---|---|
| Period update | `eth:<chain>:lc1:update:<p>` | 16 | the best `LightClientUpdate` whose attested header **and** signature slot are in period `p`, so that committee `p` alone verifies it | once, one epoch after period `p` ends |
| Finality update | `eth:<chain>:lc1:finality:<e>` | 17 | the newest `LightClientFinalityUpdate` once epoch `e` is over, signed in epoch `e` or later | once per epoch, after epoch `e` ends, **also when finality did not move** |
| Optimistic update | `eth:<chain>:lc1:optimistic:<s>` | 18 | the `LightClientOptimisticUpdate` with `signature_slot = s` | M10 (head following); reserved here |
| Summaries proof | `eth:<chain>:lc1:summaries:<p>` | 19 | a finality update whose finalized header is in period `p`, the `historical_summaries` of that header's state, and the branch | once, when finality first reaches period `p` |
| Bootstrap | `eth:<chain>:lc1:bootstrap:<p>` | 20 | `LightClientBootstrap` for the finalized header inside `summaries:<p>` | once, with `summaries:<p>` |

Kinds share the byte space of the other datasets: block store 1–3, addr1 4–6 (7 and 8
reserved by addr1's tip-index design), tx1 and blocks1 below 16.

**Changes from the plan's table.** The plan names finality and summaries records by slot.
A finalized slot is not computable from the clock (finality can stall, and the checkpoint
block may sit before a skipped epoch start), so a reader would have to probe. Here finality
records are named by the clock epoch at which they were taken, written every epoch whether
or not finality moved; summaries records by period, each self-contained. Bootstrap records
are new: they let the app's anchor be a `(period, root)` pair that a Swarm read resolves,
without a beacon node.

## Record layout

Every payload starts with the common header of the other datasets and a fixed lc1 part.
Integers are big-endian, as in addr1.

| Offset | Field | Size | Meaning |
|---|---|---|---|
| 0 | header | 5 | `"E2S" ‖ 0x01 ‖ kind` |
| 5 | `key` | 8 | the `<p>`, `<e>` or `<s>` of the identifier; a reader rejects a record whose key differs from the one it asked for |
| 13 | `fork_version` | 4 | the chain's fork version the SSZ object is encoded for (mainnet Electra `05000000`, Fulu `06000000`) |
| 17 | `storage` | 1 | `0` inline, `1` file |
| 18 | `length` | 4 | length of the object in bytes |
| 22 | object | `length` or 32 | inline: the object; file: the reference of a Swarm file (`/bytes`, unencrypted, no erasure coding) holding it |

A SOC carries at most 4,096 bytes, so an object of up to 4,074 bytes is inline and a larger
one is a file. The publisher must inline whatever fits; a reader accepts either. *Measured*
sizes on mainnet under Fulu: a finality update is 2,104 bytes (inline, one chunk), a period
update about 26,800 (a file of 7 leaves and a root, 9 chunks with the SOC). A bootstrap,
which carries one committee as an update does, is about the same size. For a file the
reader checks `length` against the span of the root chunk.

**The object** is the SSZ of the beacon API type for kinds 16, 17, 18 and 20, for the fork
that `fork_version` names. Kind 19 has no beacon API type and is defined here:

| Field | Size | Meaning |
|---|---|---|
| `update_length` | 4 | length of the next field |
| `finality_update` | `update_length` | SSZ `LightClientFinalityUpdate`, its finalized header in period `p` |
| `depth` | 1 | branch depth, from the state's field count: 5 for Capella to Deneb, 6 from Electra; 5 to 8 are valid, for later forks that add fields |
| `branch` | 32 · `depth` | the Merkle branch from `hash_tree_root(historical_summaries)` to the finalized header's `state_root`, at the field index of `historical_summaries` (27), Capella to Fulu |
| `count` | 4 | entries |
| `summaries` | 64 · `count` | `block_summary_root ‖ state_summary_root` per entry |

Entry `i` covers period `capella_period + i` (mainnet: 758, Gnosis: 1,267; both forks
begin on a period boundary). A state in period `p` holds entries up to period `p − 1`, so
`count = p − capella_period`, which a reader checks. On mainnet today that is 1,169 entries,
77,121 bytes with a Fulu finality update: a file of 19 leaves and a root, 21 chunks with the SOC
(*measured*).

## Publication

The follower (`ethswarm follow --datasets lc1`, M1's command) runs the lc1 dataset on its own
clock, not per execution block:

- **Every epoch:** once epoch `e` is over, it fetches the newest finality update and
  publishes `finality:<e>`. The update must be signed in epoch `e` or later; an older one
  means the beacon node is behind, and nothing is written for `e`. An epoch the follower
  missed (stopped, or its node behind) stays without a record: a reader steps back past it.
- **On the first finality update whose finalized header is in period `p`:** `summaries:<p>`
  and `bootstrap:<p>`, from that update's finalized header. The app's anchor for a release
  is such a pair, `(p, block)`.
- **One epoch after period `p` ends:** `update:<p>` from `updates?start_period=p&count=1`.
  The best update is final once no signature slot of period `p` is left, and the epoch of
  margin lets late attestations in.

**The publisher verifies before it publishes.** A record is write-once: a bad one stays
under its identifier for the life of the batch, and readers would stall on it. The
follower keeps its own light-client store (the same verifier the reader uses) from the
anchor it is started with, and publishes only what that store accepts. A record it cannot
verify is logged and retried, never written.

**Records are written ahead** (plan, *Resume*): built, verified, saved in the state file,
uploaded, then marked published. A resumed run re-uploads exactly the saved record,
because the best update depends on what the beacon node served.

**Backfill.** The follower is started with a trusted block root, the finalized
epoch-boundary block it verifies everything from, and publishes `update:<p>` for every
period from that block's on. It cannot verify an update older than its anchor, so the
anchor sets how far back the dataset reaches. A reader only walks from an anchor within the
weak-subjectivity bound (13 periods on mainnet), so the proposal is an anchor 16 periods
before the run. Before Capella the light-client header has no
execution part and Myotis's verifier (`LcFork::PreGloas` starts at Capella) does not read
it, so the earliest useful period is Capella's (mainnet 758): about 1,170 periods, some
10,500 chunks. Lodestar served every period since Altair (period 290) on 2026-12-03
(*measured*), so the plan's "since Altair" is possible but buys nothing a reader can use.
The anchor's own bootstrap is not published (`bootstrap:<p>` is the one of
`summaries:<p>`'s block). Finality, summaries and bootstrap records are not backfilled: each new one supersedes the
last.

**Volume.** Mainnet: 225 finality records a day (one chunk each), one summaries and one
bootstrap record and one period update per period (21 + 9 + 9, about 40 chunks every 27
hours), about 260 chunks a day, 95,000 a year. Gnosis, with 16-slot epochs of 5 s: 1,080 finality records
a day. The plan's batch (depth 21, 2.1 M slots) holds a mainnet year with room.

## Sources

The records are self-verifying, so the source needs to be available, not trusted:

- **Light-client objects:** the standard beacon API, `/eth/v1/beacon/light_client/`
  `updates`, `finality_update` and `bootstrap/{root}`, as SSZ (`Accept:
  application/octet-stream`; the `Eth-Consensus-Version` header names the fork). Any
  consensus client serves these for recent periods; Lodestar also served old ones.
- **`historical_summaries` with a branch:** no standard endpoint exists. Lodestar's
  `/eth/v1/lodestar/states/{state_id}/historical_summaries` returns the list, the state's
  slot and the branch (*measured*: 1,169 entries and a 6-node branch for a Fulu state).
  The alternative is to download the finalized state (`/eth/v2/debug/beacon/states`, about
  250–300 MB on mainnet, once a period) and merkleize it in the follower, which needs every
  fork's `BeaconState` schema. Proposed: Lodestar, with the state download left for later.

This narrows owner decision 4 of the plan (`roost` or the nuc's consensus client): roost
relays light-client objects but not state proofs, so the summaries need a Lodestar node.
Owner's decision, 2026-12-03: a public Lodestar, since nothing it serves is trusted.

## Verifying: Myotis's light-client core

The reader check (`ethswarm lc1-check`) and the follower's own verification both use
`myotis-consensus` (Myotis's `LightClientProcessor`: bootstrap, period updates, finality
updates), as the wasm app will in M7. It is a git dependency of this repository, pinned to
a commit of Myotis's `main` (owner's decision, 2026-12-03), and brings `blst` (C and
assembly, built with `portable`) into CI's build. Writing a second verifier here instead
would duplicate exactly the code the browser runs.

Light-client objects change their wire shape at Gloas (fixed-size, with longer branches),
and the bytes do not say which shape they are in. The verifier decodes in both and keeps
the one whose header slot belongs to that shape's forks.

`lc1-check --anchor <period>:<root>` walks bootstrap → period updates → the newest
finality record, then checks `summaries:<P>`, printing each step. Against bee-factory it is
the end-to-end test of the dataset.

## Postage

One batch for lc1 (plan, *Postage*): immutable, depth 21, long-lived. Asked for and
recorded under `.claude/agent/postage.md` before any upload outside bee-factory.

## Code layout

Each step is a PR into the explorer's integration branch:

1. This spec.
2. `src/lc1/record.rs`: identifiers, the record layout above, encode and decode, conformance
   vectors. Pure, no I/O.
3. `src/lc1/source.rs`: the beacon API client and Lodestar's summaries endpoint.
4. `src/lc1/verify.rs`: the `myotis-consensus` dependency and the verifier.
5. `src/lc1/publish.rs` and `src/lc1/read.rs`: what is due when, verified, as records to
   write ahead; and `lc1-check`.
6. The lc1 dataset in `ethswarm follow` on M1's sinks, after M1.

## Open points

1. The backfill's start: an anchor 16 periods before the run (proposed), not Altair.
2. Gnosis: the same records with its parameters (16-slot epochs, Capella at period 1,267);
   Myotis supports Gnosis's light client, but no Gnosis Lodestar source has been checked.
3. Gloas: its `BeaconState` is a progressive container (EIP-7688), so the branch of a
   Gloas state does not follow from field index 27 and a depth. The summaries record of a
   Gloas state needs its generalized index specified first; until then the publisher
   writes none for a finalized header in Gloas, and a reader refuses one.
4. lc1 acts when the follower hands it a block. Finalized blocks stop while finality
   stalls, and so would lc1's finality records; a clock of lc1's own is the fix if that
   matters before head following (M10).
