# lc1 on Gnosis Chain, and postage records (spec)

Status: **built and run on bee-factory** (2026-12-09, PR 121): the record and its check
(`crates/format/src/lc1/postage.rs`), the publisher (`ethswarm follow --datasets lc1
--lc1-no-summaries --lc1-postage <batch>`), the reader check (`lc1-check --no-summaries
--postage <batch>`) and the app's verified funding read (`lc_check_postage`, `postage()` in
`crates/wasm/js/lc1.mjs`, the worker's `postage` op). The trie proofs and the balance
arithmetic are tested against the live contract (`testdata/lc1/postage-gnosis-49690831.json`),
the whole chain against the owner's Gnosis nodes (`testdata/lc1/gnosis`, *Tested*). On Swarm
mainnet from 2026-12-09 to 2026-12-17: the unit `e2s-gnosis-lc1` on the nuc (docs/mainnet-run.md, *What
runs*), read by the explorer's verified funding table from that day's release. Stopped since
2026-12-17 (no Gnosis node runs for it); the mainnet config has no `funding` section since
2026-12-21.

The explorer's funding table (docs/explorer-funding.md) shows how long each postage batch
is paid for and lets a visitor top one up. Its figures come from PostageStamp on Gnosis
Chain, read before this spec only through a JSON-RPC node the visitor chooses, unchecked.
This spec makes them verifiable without any RPC: lc1's light-client records for Gnosis Chain
(chain `100`), and once an hour a **postage record** that proves PostageStamp's storage for
the batches the explorer lists, at a finalized Gnosis block.

No Gnosis blocks, receipts or blocks1 records are needed: the finalized beacon header names
the execution block's hash, the record carries that block's header, and the header names
the state root the storage proofs end at.

## What a reader does

1. **Light client for chain 100.** As for mainnet (docs/lc1.md, steps 1 and 2): from an
   anchor `(period, root)` in the app's release, `bootstrap:<a>`, then `update:<p>` for each
   period up to the clock's. All under `eth:100:lc1:…`, signed by the publisher's key.
2. **Postage.** From the clock's epoch `E` and the interval `I` (*Interval*) it reads
   `postage:<e>` for `e = ⌊E / I⌋ · I`; if that is missing or does not verify, `e − I`, then
   `e − 2I`, after which it reports the publisher as behind. A record verifies when:
   - its finality update verifies against the light client, as a finality record does,
     and is attested in epoch `e` or later and not after the reader's clock (so an old
     proof cannot be put under a new interval);
   - the execution header in the record hashes to the block hash of the update's
     **finalized** header (and has its number, where the header names one);
   - the account proof reaches that header's `state_root` at `keccak256(contract)`, the
     contract is PostageStamp, and each slot's proof reaches the account's storage root.
3. **Balances.** From the proven slots (*PostageStamp's storage*) it computes for each batch
   what `remainingBalance(id)` returns at that block, and `lastPrice()`. Days left are
   `remaining / lastPrice` blocks of 5 s, less the age of the proven block. A batch the
   record does not prove is an error (the publisher's list is out of date), not an expired
   batch.

**What it proves:** the contract's state at a block finalized by Gnosis Chain's sync
committee: about an hour and a few minutes old at most while the publisher keeps up, over
three hours when the reader steps back two intervals. The app counts the days left from
now, taking the blocks since the proven one off. A top-up after that block shows only
in the next record; the app may show "topped up, waiting for the next proof" from the
wallet's own receipt, marked unverified.

## Every epoch

Added 2026-12-09 at the owner's request: a top-up should show within minutes, not with the
next hourly record. With `--lc1-postage-every-epoch` the publisher also writes, for each
epoch `e` whose finality update comes with a proof at hand, `postage:<e>`: the same object
as an interval's record, checked the same way (attested in epoch `e` or later), keyed by
that epoch. The interval's record of `h = ⌊e / I⌋ · I` is written as before, and an epoch
`e = h` gets that one only, so keys never collide and each is written once (`last_postage`,
`last_fast` in the state).

The records of every epoch are short-lived: a reader wants the newest few, nobody the ones
of last week. They are stamped on **rolling batches** (docs/rolling-batches.md), small
immutable batches of a few days that the publisher buys itself, paid from its node's
wallet; the interval's records stay on the dataset's own batch. When a rolling batch
expires, its records go with it and readers fall back to the hourly ones.

A reader told so (`funding.proof.fast` in the release's config, `fast` in lc1.mjs
`postage()`) first reads `postage:<E − 1>`, `postage:<E − 2>`, … for the `fast` epochs
before the clock's epoch E (E itself has no record yet), all at once, and takes the newest
that verifies; then the interval keys as in *What a reader does*. With the
publisher keeping up, the newest record is two to three epochs old: Gnosis Chain finalizes
about two epochs back, 80 s each, so a top-up shows some three to four minutes after its
block.

## Identifiers and layout

A new kind in lc1's family, so that it shares the record layout, its inline-or-file rule and
the publisher's write-ahead:

| Record | Identifier | Kind | Holds | Written |
|---|---|---|---|---|
| Postage proof | `eth:<chain>:lc1:postage:<e>` | 31 | a `StorageProof` (below) | once per interval, `<e>` its first epoch, at the first epoch of the interval whose finalized block the publisher has a proof of |

The record's `fork_version` is the one of the finality update's attested slot (as for a
finality record), and its `key` is `e`. Naming a record by its interval's first epoch, not by
the interval's number, lets the interval change between runs without two intervals sharing
a name. Kinds 27 to 29 are blocks1's and 30 is reserved by
docs/state1-versions.md, so this takes 31.

**`StorageProof`**, integers big-endian:

| Field | Size | Meaning |
|---|---|---|
| `update_length` | 4 | length of the next field |
| `finality_update` | `update_length` | SSZ `LightClientFinalityUpdate` of the record's fork |
| `header_length` | 4 | length of the next field |
| `header` | `header_length` | RLP of the finalized execution block's header |
| `contract` | 20 | the contract whose storage is proven |
| `node_count` | 2 | trie nodes that follow, at most 4,096 |
| `nodes` | | each `length (2) ‖ RLP` |
| `account_path` | | `count (1) ‖ index (2) · count`: the account proof, root first |
| `slot_count` | 2 | slots that follow, at most 1,024 |
| `slots` | | each `slot (32) ‖ count (1) ‖ index (2) · count`: that slot's proof |

A path lists indices into `nodes` in the order `eth_getProof` returns its proof; a node
shared by several proofs is stored once (*measured*: 74 distinct nodes, 22.4 KB, against
34.1 KB for the proofs as served, for 17 slots). A path has at most 65 nodes. A slot whose
proof shows it absent has value 0.

**Size.** About 2 KB of finality update, 0.6 KB of header and 22 KB of nodes for the seven
batches the release lists: a file of 7 leaves and a root, 9 chunks with the SOC. A reader
fetches at most 1 MiB (`POSTAGE_MAX`).

## Fill records

Owner's decision, 2026-12-10 (PR 139): the funding table shows how full each batch is, as
nearly full buckets, not a percentage, from an hourly fill record the publisher signs (the
alternative, a snapshot in the release config, goes stale between releases). An immutable
batch takes no more chunks once **any one** of its buckets is full, however empty the others
are, so the figure is the fullest bucket's chunks of what a bucket holds (`2^(depth − bucket
depth)`, 64 for depth 22 with Bee's bucket depth 16), never an average or a percentage of the
batch.

Fill is not on chain: PostageStamp keeps no count of stamped chunks, the node that stamps
them does. So a fill record is the publisher's **word**, not a proof: its Bee node's
`GET /stamps` (`utilization`, the fullest bucket), signed with the publisher's key like
every record. The app says so beside the figures.

With `--lc1-postage-fill`, each time the publisher writes an interval's postage record
`postage:<h>` it also writes `fill:<h>` under the same key, from its `--bee` at that moment,
for the `--lc1-postage` batches that node lists (a batch it does not list, or lists with
figures the record cannot hold, is left out and logged). Written ahead with the postage
record, so once, like it. If the node cannot be read then, or lists none of the batches (a
`--bee` that does not own them), that interval has no fill record and the log says why; the
next one, an interval later (an hour by default), is tried again. No per-epoch fill records:
fill moves with uploads, not with the chain's clock.

| Record | Identifier | Kind | Holds |
|---|---|---|---|
| Fill | `eth:<chain>:lc1:fill:<h>` | 34 | a `Fill` (below), inline |

**`Fill`**, integers big-endian (`crates/format/src/lc1/fill.rs`):

| Field | Size | Meaning |
|---|---|---|
| `at` | 8 | unix seconds when the publisher's Bee node was asked (its figures are no older; it answers within 10 s or the record is not written) |
| `count` | 2 | batches that follow, at most 100 (so the object is always inline) |
| `batches` | 39 each | `id (32) ‖ depth (1) ‖ bucket_depth (1) ‖ immutable (1) ‖ utilization (4)` |

A reader refuses a bucket depth not below the depth, an immutable flag other than 0 or 1,
and more chunks than a bucket holds. The app (`fill()` in `crates/wasm/js/lc1.mjs`, the
worker's `fill` op) reads `fill:<h>` for the clock's interval and the two before it, checks
only that the SOC is the release's publisher's (`funding.proof.owner`; no light client is
needed), and shows each batch's fullest bucket, marking a batch full where this project's
streaming publishers stop by default (`FillCheck`) and nearly full from 70 % of its fullest
bucket (docs/explorer-funding.md, *Built*). Kind 34: 32 and 33 are reserved by the log index
(docs/log-index.md).

**Volume:** one chunk an hour, 24 a day, on the dataset's own batch.

## Batch lists

Owner's request, 2026-12-12 (project thread, after the tx1, addr1 and head batches were
replaced and the explorer still offered a top-up of the old head batch): the funding table
always shows the batches in use, even when they change, without a release.

**Writer.** `follow --lc1-postage-list <file>` names the batches to prove in a JSON file it
reads again every minute (`src/lc1/list.rs`), each with the dataset the table shows:

```json
{"batches": [
  {"dataset": "webapp", "batch": "e011be99…"},
  {"dataset": "head", "file": "batch-head"},
  {"dataset": "lc1 Gnosis per epoch", "ledger": "state/rolling-lc1.json"}
]}
```

An entry gives the ID itself (`batch`), a file holding it in hex (`file`, such as the
mainnet run's `batch-<index>`, rewritten by hand when the run switches batches), or a
rolling manager's ledger (`ledger`, docs/rolling-batches.md), standing for its current batch,
marked rolling. `"rolling": true` marks a `batch` or `file` entry as rolling. A file or
ledger that names no batch is left out with a warning; on a re-read, one the list in use
names keeps the last list for five re-reads (a file being rewritten), then is left out. A
list file that does not parse, or names a batch twice, keeps the last list (warned hourly),
and only the first read must succeed. To switch a batch by hand, write the new ID to a
temporary file and move it over `batch-<index>` (`echo <id> > batch-tx1.new && mv
batch-tx1.new batch-tx1`); a plain overwrite is covered too, by the hold. `--lc1-postage` batches the file does not name are proven besides, not listed (a
replaced batch a release still names). A changed list goes to the head proofs: heads proven
from then on prove it. Each `HeadProof` keeps the list it was proven for, so a record and
its list always agree, whatever changed since.

**Record.** With each interval's postage record `postage:<h>`, under the same key and from the
same head proof, a batch-list record lists exactly the listed batches that record proves.
Written ahead with it, so once. None for the per-epoch records: a reader takes the list of
the interval and passes over a newer record that does not prove it (below).

| Record | Identifier | Kind | Holds |
|---|---|---|---|
| Batch list | `eth:<chain>:lc1:batches:<h>` | 46 | a `BatchList` (below), inline |

**`BatchList`** (`crates/format/src/lc1/batches.rs`): `count (1)`, at most 48, then per batch
`id (32) ‖ flags (1) ‖ label_length (1) ‖ label`; flags bit 0 a rolling batch, the other bits
0; a label 1 to 40 bytes of ASCII letters, digits, space, `_`, `.`, `-`; an ID once. At most
3,553 bytes, so always inline. Kind 46: 35 to 45 are state1's (docs/state1-storage.md).

**Reader.** The app (`batchList()` in `crates/wasm/js/lc1.mjs`, the worker's `batches` op)
reads `batches:<h>` for the clock's interval and the two before it, checks only that the SOC
is the release's publisher's, and shows that list in place of the release's
`funding.batches`, which stays the fallback for a publisher that writes none (or none in the
last hours; the page says which). The balances are then read for those IDs:
`postage()` with `strict` false passes over a record that does not prove them all (a newer
one may prove a newer list) and fails only when none within reach does. Through an RPC the
same list is read. A rolling batch gets no top-up and no "needs a top-up" warning: its
publisher replaces it.

**Trust.** The list is the publisher's word, like a fill record: signed with the key of the
release's `funding.proof` owner, not proven. It could leave a batch out or name another one,
and so it decides which batches the page offers a top-up for; every balance it shows is still
proven. That is no new power where the proof owner is one of the release's own publishers
(`owners`; on mainnet the Gnosis writer ran, until 2026-12-17, under the owner key that also updates the webapp
feed). The app checks this: when `funding.proof.owner` is none of the release's `owners`, the
page names the key the list is signed with.

`lc1-check --postage-list` reads the newest list, prints it, and proves its batches as the
app does: a newer postage record that does not prove them all is passed over, `--postage`
batches stay strict, and a list newer than the record used is noted.

## Interval

`I` is the publisher's `--lc1-postage-interval`, in epochs; by default an hour of the
chain's clock in whole epochs, `⌊3600 / (SLOTS_PER_EPOCH · SECONDS_PER_SLOT)⌋`. Gnosis Chain:
16 slots of 5 s, `I = 45`. The interval holding epoch `E` starts at `⌊E / I⌋ · I`. The app's
release names `I` (`funding.proof.interval`, default the chain's hour), so a release must
follow a change of the publisher's interval; a reader with the old `I` steps back over the
missing names and finds no record.

Hourly, the owner's decision of 2026-12-09, with the interval kept configurable: 45 times
cheaper than every epoch (*Volume*) for figures that change by some 4 % of a day's rent an
hour. A top-up shows as verified with the next record, up to about an hour later.

## PostageStamp's storage

PostageStamp, `0x45a1502382541Cd610CC9068e88727426b696293` (storage-incentives v0.9.4),
checked against the live contract on 2026-12-09 (slot reads compared with its getters at
the same block):

| Slot | Holds |
|---|---|
| 1 | `_paused` (lowest byte), `bzzToken`, `minimumBucketDepth` |
| 5 | `totalOutPayment` |
| 9 | `lastPrice` (bits 0–63), `minimumValidityBlocks` (64–127), `lastUpdatedBlock` (128–191) |
| `keccak256(id ‖ 2)` | `owner` (bits 0–159), `depth` (160–167), `bucketDepth` (168–175), `immutableFlag` (176–183) |
| `keccak256(id ‖ 2) + 1` | `normalisedBalance` |

A record proves slots 1, 5 and 9, then the two slots of each batch, in the order the
publisher was given them. At the proven block `B`:

- `currentTotalOutPayment = totalOutPayment + lastPrice · (B − lastUpdatedBlock)`;
- `remaining(id) = normalisedBalance − currentTotalOutPayment`, 0 once that is not above
  it, which is `remainingBalance(id)`. An expired batch the contract removed has owner 0.

The test `proves_what_the_contract_answers` checks every figure against `lastPrice()`,
`currentTotalOutPayment()` and `remainingBalance(id)` called at the proven block.

## Publication

`ethswarm follow --rpc <Gnosis execution node> --beacon <Gnosis beacon node> --datasets lc1
--lc1-anchor <root> --lc1-no-summaries --lc1-postage <batch> …`, under lc1's rules
(docs/lc1.md, *Publication*), with two changes:

- **No summaries** (`--lc1-no-summaries`, fixed for the window and saved in its state): no
  `summaries:<p>` records. When finality first reaches period `p`, the bootstrap of that
  finalized block goes out as `bootstrap:<p>`, before any finality record that reaches
  `p`, so a release can still anchor at `(p, block)`. A reader cannot prove that block
  from the records (that is what the summaries did): a release compares it with a beacon
  node it trusts before it ships it, as for every anchor. `lc1-check --no-summaries` prints
  it as an anchor candidate.
- **Postage** (`--lc1-postage <batch>`, repeatable; the list may change between runs, so a
  new batch is in the next record): each epoch the publisher fetches the finality update
  anyway. When it has published no postage record of the epoch's interval yet, it takes
  the proof of the update's finalized execution block, builds the record, verifies it as a
  reader would, and publishes it after that epoch's finality record. A record it cannot
  make (no proof of that block at hand, or one that does not verify) is logged, not a
  failure: the next epoch of the interval names another block. An interval in which none
  works stays without a record, and a reader steps back past it.

**Head proofs.** An Erigon 3 node without commitment history answers `eth_getProof` only at
its newest block; at any other it fails with "witness root … does not match header root"
(the nuc's Gnosis Erigon 3.8.1, 2026-12-09). The publisher therefore asks for the proof of
every new head as it comes (one `eth_getProof` and one `debug_getRawHeader` per 5 s block),
checks that it reaches the header's state root, and keeps the last 256 blocks by hash
(about 21 minutes; finality is some 4 minutes behind the head). A head it missed only means
that block cannot be a record's. A node with commitment history (`--prune.include-
commitment-history`), or any other client, would work the same.

**Resume.** The record is written ahead with the rest of lc1's state (`last_postage`, the
last interval published), so a crash re-uploads the saved record, never a second one.

## Sources

On Swarm mainnet from 2026-12-12 to 2026-12-17: zbox's Gnosis geth (`:8562`, which serves `eth_getProof`
at its head and the `debug` namespace's `debug_getRawHeader`) and Nimbus (`:5053`), after the
nuc's Gnosis Erigon was shut down for good (docs/mainnet-run.md, `e2s-gnosis-lc1`). What
follows is the first setup, which the quirks below are about.

The owner's own nodes, no public RPC:

- **Execution:** the nuc's Gnosis Erigon (`127.0.0.1:8665`), with `eth_getProof` and
  `debug_getRawHeader`.
- **Beacon:** Erigon's embedded consensus client (Caplin) serves the light-client routes
  (`bootstrap`, `updates`, `finality_update`; found in the 3.8.1 binary), but only with
  `--beacon.api=beacon,config` set, which the nuc's Gnosis Erigon does not have
  (2026-12-09): turning it on is a restart of the owner's node, the owner's to approve.
  Turned on with the owner's OK on 2026-12-09 (`~/erigon-data/erigon-gnosis.sh` on the nuc,
  `--beacon.api=beacon,config --beacon.api.addr=127.0.0.1 --beacon.api.port=5657`).
  Caplin has no `historical_summaries` endpoint, hence `--lc1-no-summaries`. It answers
  `light_client/updates` in JSON whatever is asked for, which the publisher encodes to SSZ
  itself (`src/lc1/json_ssz.rs`, checked byte for byte against Caplin's SSZ of the same
  objects; the result is verified like any served object). After a restart it served no
  update of a period before it (an empty list), and for the period before the current one
  the current one's update (refused by the verifier: attested in the wrong period). So the
  anchor is recent, the publisher goes forward from there, and a Caplin restart in the
  middle of a period leaves that period's update to what it saw after the restart.
  Once the next period has begun, it answers `count=1` with the update of the period asked
  for and that of the next one (2026-12-09, period 3852): the publisher keeps the first
  `count` (`asked_for` in `src/lc1/source.rs`). When Caplin has the update of the period
  asked for, it comes first; the verifier checks each update's period, as for the lone
  next-period update after a restart.

## Anchor age

Gnosis's weak-subjectivity bound is three periods, some 34 hours: a strict light client
refuses a release's anchor a day and a half after it is cut. The explorer's Gnosis client
takes a bound of 135 periods instead, about 64 days (the owner, 2026-12-09: the postage
proofs serve a demo of at most two months; `GNOSIS_DEMO_BOUND` in the worker): it starts
from the release's anchor and walks every period update since, each checked against the
committee before it. Past 135 periods the settings say the release is too old for the demo.

What that gives up: a forged chain of updates from an old committee needs two thirds of
that committee's keys (from validators that have exited) and the publisher's key too, since
every record is checked as the lc1 owner's SOC. So the reader trusts the publisher not to
collude with holders of old committee keys, for committees up to 64 days old; nobody can do
that for the Ethereum mainnet client, whose bound stays.

What it costs: a first visit reads every update since the anchor, about two a day of age, one
file of some 27 KB each (with its SOC): two months are about 128 updates, 3.4 MB. Over an HTTP
node that is some seconds. In Freedom Browser, not connected, a site may read 512 KiB a
minute (`FREEDOM_BUDGET`), 19 updates: the walk then takes about 7 minutes, during which the
worker's one queue holds every other page's reads too (connected, 5 MiB a minute, about
one). The walk stores its progress every 8 updates, so a failed or interrupted one resumes,
and a returning visit reads only what is new. It runs when the settings open, with a
spinner. Possible later steps, not built: the walk's reads at a lower queue priority than a
page's, a progress line, and fetching the updates ahead in parallel on an HTTP node.

It needs every `update:<p>` since the anchor. The publisher writes them in order, so a miss
means it is behind or the node could not retrieve one; another node or a later try gets past.

## Running it

1. Anchor: the newest finalized root of the Gnosis beacon node
   (`/eth/v1/beacon/headers/finalized`), checked against a second source the owner trusts.
2. The writer, as a user unit that restarts and comes back after a reboot (`follow`
   resumes from `--state` by itself, any number of times; on mainnet
   `scripts/mainnet/gnosis-lc1/`, a `systemd-run` unit would not come back):
   `ethswarm follow --key … --rpc http://127.0.0.1:8665
   --beacon http://127.0.0.1:5657 --bee <node> --batch lc1=<batch> --state <dir>
   --datasets lc1 --slot-secs 5 --from <finalized block> --lc1-anchor <root>
   --lc1-no-summaries --lc1-postage <batch> … [--lc1-postage-fill]` (`--from` and
   `--lc1-anchor` only on the first run; `--lc1-postage-fill` needs `--bee` to be the node
   that owns the batches, *Fill records*). Batches under `.claude/agent/postage.md`.
3. The release's `funding.proof.anchor`: the period and block of a `bootstrap:<p>` record it
   published, which `lc1-check --no-summaries` prints as the anchor candidate; compare that
   block with the beacon node before shipping.
4. Check: `lc1-check --owner <writer's address> --beacon … --bee … --anchor <p>:<root>
   --no-summaries --postage <batch> …`.

After a Caplin restart the node serves no update of a period before it (*Sources*): a
writer more than a period behind then cannot walk forward and fails; it needs a new window
from a fresh anchor (a new `--state`), and the release a new anchor.

## Volume

Gnosis Chain, per day: 1,080 finality records (one chunk each), 24 postage records (about 9
chunks each, 216), and two period updates and bootstraps (about 9 chunks each): some 1,330
chunks a day, 490,000 a year; fill records add 24 chunks a day. A batch is full when its fullest bucket is: by
`.claude/agent/postage.md`'s rule, max(21, ⌈log₂(stamped chunks)⌉ + 2), depth 21 holds 2^19
= 524,288 chunks, about 13 months; four years (1.9 M chunks) is depth 23. Every epoch instead of
every hour would be some 9,700 postage chunks a day.

## Postage

Under `.claude/agent/postage.md`: bee-factory first; a batch for chain 100's lc1 records is
proposed to the owner, never bought by a session, and the export (`follow --out`) can be
uploaded later on it.

## Open points

1. Gloas: the light-client header then names the execution block's hash alone; the record's
   header still proves the number and state root, so nothing changes here, but lc1's own
   Gloas points apply (docs/lc1.md, open point 3).
2. The app (done in this change): a second light client (chain 100) in the worker beside
   mainnet's, its anchor in the release (`funding.proof`), and the funding table's figures
   from the newest postage record, with an RPC kept as an option the visitor turns on.
3. Gnosis's weak-subjectivity bound: decided, see *Anchor age*.

## Tested

On the nuc, 2026-12-09: `follow --datasets lc1 --lc1-no-summaries --lc1-postage <2 batches>
--lc1-postage-interval 3` from the Gnosis Erigon and Caplin to bee-factory (chain 1337),
then `lc1-check --no-summaries --postage … --postage-interval 3` read back the bootstrap,
the finality record and the postage record, and gave the two batches' remaining balance
(11.9 days, as the mainnet Bee node's `batchTTL`). The first proof came some four minutes
after the start, once finality had reached a block the head cache had seen.
