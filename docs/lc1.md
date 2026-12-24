# lc1: light-client records on Swarm (spec)

Status: **built** (`src/lc1/`, 2026-12-03): records, sources, verification, the publisher
as a dataset of `ethswarm follow --datasets lc1 --beacon <url> --lc1-anchor <root>`, and
`lc1-check`. Run by hand against bee-factory on 2026-12-04 (lc1 alone, mainnet from a
public Lodestar: updates 1,925 to 1,927, `summaries:1928` and `bootstrap:1928`, a finality
record each epoch, verified by `lc1-check`); not yet on a Bee node outside bee-factory, and
not a step of CI's end-to-end script. Milestone M6 of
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
   next sync. `lc1-check` allows one more epoch for the publisher's upload, and
   reports the update as overdue after that.
3. **Freshness.** It computes the current epoch `E` and reads `finality:<E − 1>`; if that is
   not there yet, `E − 2`, and so on for at most 8 epochs, after which it reports the
   publisher as behind (or finality as stalled, see *Publication*), showing the newest
   finalized header it has and its age. The record is signed by the committee of its
   signature slot, and its attested slot must be in epoch `e` or later and not after the
   reader's own clock: an old update put under a new epoch would show an old finalized
   header as the newest, so a record that fails this counts as missing. (The attested
   header is what the committee signs; the signature slot is not signed, and can be moved
   within its period and fork without the signature failing.) A
   record it cannot verify yet (signed in period `P` while it has no `update:<P − 1>`) is
   stepped back over like a missing one: the records of the last epochs of `P − 1` were
   signed by committee `P − 1`, so a reader stays current through the grace epoch, at
   most one epoch behind, and keeps the newest finalized header it verified.
4. **Closed periods.** When blocks1 needs a period proof, it reads `summaries:<p>` for the
   period `p` of the finalized header it verified in step 3 (not the clock's period, which
   finality reaches only a few epochs in). It checks the finality update inside and the
   branch from `historical_summaries` to that update's finalized `state_root`. The list's
   length says which periods are closed, up to `p − 1`: the reader asks blocks1 only for
   period records that exist.
5. **Head** (optional; docs/explorer-live.md, *Head blocks*). From the clock's slot `t` it
   reads `optimistic:<s>` for `s = t, t − 1, …`, at most 8 slots, and takes the first that
   verifies, without changing the light client (`Verifier::check_optimistic`,
   `lc_check_optimistic`, `lc1.mjs` `head()`):
   - its `signature_slot` is `s`, and `s` is not after the clock's slot;
   - it is checked with the committee of `s`'s period: the current one, or the next one the
     light client learned from `update:<P − 1>`; a slot of a period past those is stepped
     back over (the head pauses for some minutes at a period start, until that update is
     read);
   - at least two thirds of the 512 members signed;
   - its attested slot is before `s` and at most 8 slots before it. The signature slot is
     not signed (step 3), so this bounds how old a head an update relabelled with a newer
     slot can show;
   - the attested header's execution branch verifies, giving the execution block number and
     hash.
   A record that is missing or fails these is stepped back over; a record not signed by the
   owner at its address is an error, as in step 3. The records may be under another owner
   than the rest of `lc1` (`ethswarm head` runs under the live dataset's key): the app's
   configuration names it. **What it proves:** the newest head a sync-committee majority
   signed, not finality: a reorg may still replace it. Blocks between `F` and this head are
   shown as unfinalized, and only after the walk from it down to `F`'s hash (blocks1.md,
   *`TipRecord`*). A wrong or old record stalls the head at most 8 slots back, or as old as
   the bound above, and never passes a block that is not the head's chain as finalized.

Every identifier follows from the clock, the anchor, the chain's parameters and what the
reader has verified, so the reader never lists or probes, except the bounded steps back in
3 and 5, which absorb a publisher that is a little late. `summaries:<p>` exists whenever a
finality record with a finalized header in `p` does: the publisher writes it first
(*Publication*).

## Identifiers

`<chain>` is the execution chain ID as in the other datasets (`1` mainnet, `100` Gnosis).
Numbers are decimal. Every record is a SOC whose identifier is `keccak256` of the string,
owned by the publisher's key (the explorer's key for the first publisher).

| Record | Identifier | Kind | Holds | Written |
|---|---|---|---|---|
| Period update | `eth:<chain>:lc1:update:<p>` | 16 | the best `LightClientUpdate` whose attested header **and** signature slot are in period `p`, so that committee `p` alone verifies it | once, one epoch after period `p` ends |
| Finality update | `eth:<chain>:lc1:finality:<e>` | 17 | the newest `LightClientFinalityUpdate` once epoch `e` is over, attested in epoch `e` or later (normally in `e + 1`, with the finality of the transition into it) | once per epoch, after epoch `e` ends (up to half an epoch after, waiting for that update: *Publication*), also when finality did not move, if the source signs anew (open point 4) |
| Optimistic update | `eth:<chain>:lc1:optimistic:<s>` | 18 | the `LightClientOptimisticUpdate` with `signature_slot = s` | every slot the source serves a newer one, by `ethswarm head` (docs/explorer-live.md), which may run under another key than the other records |
| Summaries proof | `eth:<chain>:lc1:summaries:<p>` | 19 | a finality update whose finalized header is in period `p`, the `historical_summaries` of that header's state, and the branch | once, when finality first reaches period `p` |
| Bootstrap | `eth:<chain>:lc1:bootstrap:<p>` | 20 | `LightClientBootstrap` for the finalized header inside `summaries:<p>` | once, with `summaries:<p>` |

Kinds share the byte space of the other datasets: block store 1–3, addr1 4–6 (7 and 8
reserved by addr1's tip-index design), tx1 and blocks1 below 16, state1 21–26 (and 30 and
35–37 for state1-versions), and
blocks1's tip record 27 and its records with codecs 28 and 29. Kind 31 is lc1's postage record ([lc1-postage.md](lc1-postage.md)); 32 and 33 are reserved by the log index's design ([log-index.md](log-index.md)); 34 is lc1's fill record (lc1-postage.md, *Fill records*).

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
clock, not per execution block: on each finalized block and on the follower's tick while it
waits for one (once a slot), at most once a slot. Finality stalling stops the blocks but not
the tick. lc1 reads no execution blocks, so it can run alone: `--datasets lc1` on the window's
state directory goes on with lc1's saved state. The follower checks only that the other
datasets have no saved record left to publish; that they reached the window's end is the
operator's to see. It then fetches no blocks and only ticks (a backfill: 16 periods per
12 s poll), retrying a failed tick a slot later instead of stopping. A tick that
published nothing and was held up counts as failed too: a period update or a finality
record (with its summaries and bootstrap) that could not be had, the beacon node down or
its answer unusable, or a host clock behind the chain's (an update attested after the
local slot is refused). Failed ticks in a row end the run once they have lasted an hour,
timeouts included, on the process's monotonic clock, which stands still while the host is
suspended (the hour is proposed, the owner's to settle). A
finality update that is served but not new enough (a finality stall, or a source that keeps
its update while the finalized header stands still: open point 4), or a finality record
waiting for its epoch's new finality (below), is no failure: the run goes on and publishes the period updates that come due. A record that cannot
be published, or a dataset that cannot put itself back, ends the run at once. Running alone
is the owner's decision of 2026-12-04: lc1 keeps publishing after the explorer week, about
260 chunks a day. Due at the clock slot:

- **Every epoch:** once epoch `e` is over, it fetches the newest finality update and
  publishes `finality:<e>`. The update must be attested in epoch `e` or later (the
  attested slot is the signed one, see step 3 of the reader); an older one means the
  beacon node is behind, and nothing is written for `e`. An epoch the follower missed
  (stopped, or its node behind) stays without a record: a reader steps back past it.
  Finality moves only at an epoch transition, and only an update attested after the
  transition into `e + 1` carries that transition's finality (on mainnet about two slots
  into `e + 1`, measured on 2026-12-18). So `finality:<e>` waits for an update attested in
  `e + 1`, at most half an epoch (16 slots, 3.2 minutes, on mainnet); after that, a stall
  or a source that replaces its update only when finality moves (open point 4), it takes
  the newest update attested in `e`. It does not wait in the first epoch of a period
  while its store lacks that period's committee (`update:<P − 1>` is due an epoch later):
  the newer update could not be verified there. An update signed by that committee is
  not taken then (no record can be verified), so `finality:<e>` of a period's last epoch
  is written only if an update signed in the old period is served in time, as before
  2026-12-18. Neither the wait nor such an update is a failed tick. Before 2026-12-18 the record took the update served
  at the transition itself, attested in `e` with the finality of an epoch earlier, so the
  newest finalized header readers saw was one epoch older than the chain's (about 22
  minutes behind the head on average, now about 16). That record names the block finalized
  at the transition into `e + 1`, the moment the execution node's `finalized` tag moves and
  blocks1's follower first sees it, so for a while after it is written blocks1 may not have
  that block's header yet (before, it had an epoch more). A reader of both then finds header
  `F` missing and steps back (blocks1.md, *No head record*); the explorer shows that head as
  blocks1 behind until its next look, once a clock epoch. How long the gap lasts on
  mainnet is to be measured after the publisher runs with this change.
- **On the first finality update whose finalized header is in period `p`:** `summaries:<p>`
  and `bootstrap:<p>`, from that update's finalized header, **before** any `finality:<e>`
  record whose finalized header is in `p`. If the summaries cannot be had yet, that
  epoch's finality record waits with them. The app's anchor for a release is such a pair,
  `(p, block)`.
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

**Backfill.** Period updates go 16 to a step, so the follower saves between batches. The follower is started with a trusted block root, the finalized
epoch-boundary block it verifies everything from, and publishes `update:<p>` for every
period from that block's on. It cannot verify an update older than its anchor, so the
anchor sets how far back the follower reaches; older periods are added by `lc1-backfill`
(*Backfill before the anchor*, below). A reader only walks from an anchor within the
weak-subjectivity bound (13 periods on mainnet), so the proposal is an anchor 16 periods
before the run. A first run (no state directory) writing to a Bee node refuses to start
when its key already has one of these there: `update:<p>` of the anchor's period (written
by a key that published from an older anchor past it), the two newest due updates (a key
publishing up to now), and `summaries:<p>` of the anchor's period and of the three newest (a
key publishing now from an anchor in one of them, before its first update is due). The
records are write-once, so a lost state directory is restored, never started over. Bee
2.8.3 answers a chunk it does not have, and one it cannot reach, with 500 `read chunk
failed` (bee-factory, 2026-12-04); the guard takes that as a miss, so a record Bee cannot
reach does not stop the run. A key that stopped more than two periods ago, short of the
anchor, is not found. An export run is
not checked. Before Capella the light-client header has no
execution part, and Myotis's verifier (pinned at `8a28636c`) reads the execution payload
header in its Deneb shape only (17 fields; Capella's has 15): a Capella bootstrap or update
fails its execution branch (measured 2026-12-17 on periods 758 and 900). So the earliest
period the verifier, and so the reader, can use is Deneb's (mainnet 1,053, epoch 269,568);
Capella's 758 to 1,052 need Myotis to read Capella's header first. From 1,053, about 880
periods, some 7,900 chunks. Lodestar served every period since Altair (period 290) on
2026-12-03 (*measured*), so the plan's "since Altair" is possible but buys nothing a reader
can use. The anchor's own bootstrap is not published (`bootstrap:<p>` is the one of
`summaries:<p>`'s block). Finality, summaries and bootstrap records are not backfilled: each new one supersedes the
last.

**Backfill before the anchor** (`ethswarm lc1-backfill`; owner's decision, 2026-12-17, in the
project chat: collect every older mainnet update still to be had and put it on Swarm, lc1
only, on lc1's own batch). A publisher started from a later
anchor writes nothing before it; its earlier periods are added afterwards, `update:<p>` only,
under the same key, by a separate command that writes no other kind of record and nothing
from the publisher's anchor period on (that update is the publisher's, already written):

1. **Stage.** Updates go into a staging directory, `updates/<p>.ssz`, beside
   `bootstrap/<root>.ssz` for the two blocks below; `--beacon` fetches what is missing, 16
   periods per request, a second apart, and never fetches a file again.
2. **Verify, all before writing.** A store starts from the bootstrap of `--anchor
   <p>:<root>`, an epoch-boundary block whose root the operator trusts, and applies the
   update of every period up to the one before `--trust <p>:<root>`, the publisher's own
   trusted block: its writer's own anchor, never a later block, since the publisher's records
   start at that period. The committee it reaches must be the one in that block's bootstrap.
   A missing or refused update, or another committee, writes nothing.
3. **Write.** Each record is looked up under the key first: byte-identical, it is skipped;
   another payload stops the run before anything is written (records are write-once). An
   upload also refuses a record that is there, identical, but was not written from this
   staging directory: another writer has part of the range (the publisher, if `--trust` is
   past its anchor), and a record of it the node cannot reach next time would be written
   again from a stage whose best update may differ (`--adopt-present` takes such records
   once the operator checked). Then
   the batch's buckets must hold the new chunks (`--max-fill`). Each record's payload is
   saved in the staging directory (`written/`) before its upload, and a later run from a stage
   whose update has changed since is refused even where the node cannot see the record; a
   record the first lookup missed is looked for again, with the node's full retries, before
   the first write, so a conflict it finds writes nothing. The file goes
   first, the SOC last, so a run stopped halfway is simply run again. Without `--upload` it is a dry run that
   reports what it would write.

What this proves, and what it does not. Sync-committee signatures carry trust forward only:
the committee chain reaching the publisher's trusted committee shows the updates are one
consistent chain, but a source could have made up a whole chain of committees whose last
update names the real one. The past is as trusted as `--anchor`'s root. That root is proven
against the publisher's own `summaries:<p>` record: its `block_summary_root` for the anchor's
period is the hash tree root of that period's `block_roots`, which the beacon state of the
next period's first slot holds (an era file has it). The root at the anchor's slot in that
vector must be `--anchor`'s. Then every committee after it is the canonical one under the
same two-thirds-honest assumption the reader already makes. Mainnet, 2026-12-17: the anchor
`1053:0xa471c762…62fe` was proven so against `summaries:1930`, with the state of era file
`mainnet-01054-b0075cb6.era`, and periods 1,053 to 1,928 verified up to the writer's anchor
`1929:0x5bd86b4d…69a9`; nothing is uploaded yet. The command does not do the era check
itself: it is done once per anchor, by hand. A reader uses these records only from an older
anchor of its own; the app's anchor (period 1,930) is unchanged.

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
finality record, then checks `summaries:<p>` for its finalized header's period, printing
each step. Against bee-factory it is
the end-to-end test of the dataset.

## Postage

One batch for lc1 (plan, *Postage*): immutable, depth 21, long-lived. Asked for and
recorded under `.claude/agent/postage.md` before any upload outside bee-factory.

## Code layout

Each step is a PR into the explorer's integration branch:

1. This spec.
2. `src/lc1/record.rs` (since M7 in `crates/verify`, now `crates/format/src/lc1/record.rs`, shared with the wasm module): identifiers, the record layout above, encode and decode, conformance
   vectors. Pure, no I/O.
3. `src/lc1/source.rs`: the beacon API client and Lodestar's summaries endpoint.
4. `src/lc1/verify.rs` (since M7 `crates/verify/src/lc1/verify.rs`): the `myotis-consensus` dependency and the verifier.
5. `src/lc1/publish.rs` and `src/lc1/read.rs`: what is due when, verified, as records to
   write ahead; and `lc1-check`.
6. The lc1 dataset in `ethswarm follow` on M1's sinks, after M1.

## Open points

1. The backfill's start: an anchor 16 periods before the run (proposed), not Altair.
2. Gnosis: the same records with its parameters (16-slot epochs, Capella at period 1,267);
   Myotis supports Gnosis's light client. Without a Lodestar source, a run publishes no
   summaries records (`--lc1-no-summaries`), and postage records prove PostageStamp's
   balances: [lc1-postage.md](lc1-postage.md).
3. Gloas: its `BeaconState` is a progressive container (EIP-7688), so the branch of a
   Gloas state does not follow from field index 27 and a depth. The summaries record of a
   Gloas state needs its generalized index specified first; until then the publisher
   writes none for a finalized header in Gloas, and a reader refuses one.
4. Finality records during a stall. A record needs an update signed in its epoch or later.
   A source that signs a new finality update each slot while finality does not move (as
   the light-client spec's server does) keeps them coming, carrying the stalled finalized
   header, so a reader can tell a stall from a dead publisher. A source that replaces its
   finality update only when the finalized header moves gives none, and a reader then
   sees "stalled or behind". Not yet observed for Lodestar during a real stall; the
   Lodestar node on 2026-12-03 served one update for 5 minutes between two finality steps,
   which fits either.
