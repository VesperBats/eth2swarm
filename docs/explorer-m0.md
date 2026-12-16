# Explorer M0: capacity and source check

Milestone M0 of the plan *One-week explorer dataset with a block follower*: before
`ethswarm follow` is built, measure how many chunks the bee-factory cluster really holds,
and confirm that the nuc's Erigon serves everything the follower asks for. Measured on the
nuc: the Erigon check on 2026-12-02, the bee-factory fill from 2026-12-02 to 2026-12-04.

## Erigon serves what the follower needs

`scripts/erigon-follower-check.py` asks Erigon 3.8.1 (`http://127.0.0.1:8645`) for every
request the follower makes, at the finalized head and one week (50,400 blocks) back:

| Request | Dataset | Head | One week back |
|---|---|---|---|
| `eth_getBlockByNumber`, full transactions | blocks1, tx1, addr1 | served | served |
| `eth_getBlockReceipts` | blocks1, addr1 | served, one per transaction | served, one per transaction |
| `trace_block` | addr1 `TRACE` | served | served |
| `debug_traceBlockByNumber`, `prestateTracer` in diff mode | state1 before Amsterdam | served, one result per transaction | served, one result per transaction |
| `debug_getModifiedAccountsByNumber` | state1 (cross-check) | served | served |
| `finalized` / `safe` tags | which blocks to follow | finalized 86 to 91 blocks behind latest (about 18 minutes) | |

Header hashes and roots are not checked by the script: the Rust fetch path
(`src/addr/fetch.rs`) verifies them on every block it fetches.

**Finding: per-transaction prestate diffs miss block-level writes.** Every sampled block
changed three accounts that no transaction's diff names: the EIP-4788 beacon-roots
contract, the EIP-2935 block-hash contract, and a withdrawal recipient that sent no
transaction in the block. EIP-7002 and EIP-7251 dequeues will show up the same way when
their queues are not empty. A state1 slice built only from `debug_traceBlockByNumber` would
therefore not reproduce the header's state root. The follower must add them itself, or
take the changed accounts from `debug_getModifiedAccountsByNumber` and their values from
`eth_getProof`:

- withdrawals: from the block body, checked by `withdrawalsRoot`;
- EIP-4788: the slots `timestamp % 8191` and `timestamp % 8191 + 8191`, from the header;
- EIP-2935: the slot `(number - 1) % 8191`, set to `parentHash`;
- EIP-7002 and EIP-7251: the queue contracts' storage, which needs the node (or the
  requests in the block).

The state plan's root comparison (`docs/state-on-swarm.md`, *Publishing*, step 4) catches
any such omission. It has to be in place from the first state1 slice.

**Throughput** (all five requests per block, 16 in flight, while the nuc was otherwise idle):

| Where | Blocks per second | A week of blocks | Slowest request |
|---|---|---|---|
| Below the finalized head | 4.6 | 3.0 h | `debug_traceBlockByNumber`, median 1.75 s |
| From the window start up | 2.2 | 6.4 h | `debug_getModifiedAccountsByNumber`, median 4.9 s |

At the head the script's summary line gave 3 to 7 s per block against a 12 s slot. That
line sums the mean latencies taken with 16 blocks in flight and leaves out `trace_block`, so
it is no sequential time: it errs on the slow side for the requests it covers, and says
nothing about `trace_block`, which addr1's `TRACE` needs. The follower keeping up at the
head is likely but not shown here; `check_block` times one block's requests one after the
other, and a re-run reads that figure off. A backfill of a week is an afternoon. Both share the
nuc's 8 cores with bee-factory: during the fill below the same check fell to 1.3 blocks per
second.

## How much the bee-factory cluster holds

`scripts/bee-factory-fill.py` filled a fresh bee-factory (Bee 2.8.3, five nodes) through
worker1 with 1 M chunks of random 4 MiB files per stage, plus 500 tracer chunks per stage and
500 pinned tracers before the first. After each stage it waited for pull sync to settle and
asked every node, with `HEAD /chunks`, which tracers it holds, and the queen whether it can
retrieve each one. One immutable depth-24 batch (`e3af053a…f285`, unlabelled: the label went in a header,
which Bee ignores), stages 0–6
from 2026-12-02 21:33 to 2026-12-04 01:47 CET; stage 7 was cut off by a reboot. The raw
records are [`explorer-m0/stages.jsonl`](explorer-m0/stages.jsonl) (one line per stage) and
`run.log` in the run directory (`~/m0-fill` on the nuc). The batch was bought with amount
2,000,000,000 (TTL 83,309 s at the start) and topped up once between the restart in stage 2
and the one in stage 4: the TTL went from 66,779 s to 134,257 s, so it never ran low during
stages 0–6.

| Stage | Uploaded, total | Node reserves | Radius | Upload rate | Tracers the queen retrieves |
|---|---|---|---|---|---|
| 0 | 1.00 M | 1.00 M each, all nodes alike | 0 | 520 chunks/s | all |
| 1 | 2.00 M | 2.01 M each | 0 | 264 chunks/s | all |
| 2 | 3.00 M | 3.01 M each | 0 | 289 chunks/s | all |
| 3 | 4.00 M | 4.01 M each | 0 | 282 chunks/s | all |
| 4 | ≥ 4.90 M | 4.19 M each (full) | 1 | 36 chunks/s, 103 of 969 files failed | all |
| 5 | ≥ 5.86 M | 4.19 M each | 1 | 52 chunks/s, 34 files failed | all |
| 6 | ≥ 6.87 M | 4.19 M each, 3.99–4.09 M within radius | 1 | 81 chunks/s | all |

"≥": stage 4's uploads were interrupted twice and started again with new random data, so
more chunks went in than the count shows. Stage 6's settle hit the script's one-hour limit
with pull sync still running.

**Capacity: about two reserves, not one.** Up to 4.19 M chunks the radius stays 0 and every
node holds every chunk, as the plan expects. When the reserves fill, all five nodes move to
radius 1 and keep only their half of the address space. The queen's and worker2's counts
of the older tracer groups fall toward half as each node drops the chunks outside its radius
(the queen holds 384–389 of 500 at stage 4 and 246–275 at stage 6); a node drops such
leftovers gradually, so the newest group is still whole on worker2 at stages 5 and 6. The other nodes' counts include copies the probe
itself leaves: retrieving a tracer through the queen leaves it on the nodes it passes, so
worker1, worker3 and worker4 hold more of the old groups at each later stage (stage0: 386,
407, 446 on worker1 at stages 4, 5, 6). The queen and worker2, whose counts only fall, are
the clean ones. The cluster as a whole lost nothing: after stage 6, with every reserve at
its 4,194,304 limit, the queen still retrieved every tracer of every stage (4,000 of 4,000),
and the queen's and worker2's counts add up to 507 or more in every group, which fits the
two halves covering every tracer though it does not prove it. The nodes' chunks within
radius say which nodes shared a half: at stage 5 four nodes agree to within
two chunks and worker2 stands apart, so after stage 6 the cluster held 4,087,044 + 4,088,525
= 8.18 M distinct chunks, close to two reserves (8.39 M). Nothing left the cluster: the run
stopped before it passed two reserves.

**Radius 2 would lose half the address space.** The overlays of a bee-factory start on
2026-12-04 (`GET /addresses`; the nodes' keys come with the images, and they match the
four-against-worker2 split the run's records show):

| Node | Overlay | First bits |
|---|---|---|
| queen | `039d4f0a…` | 00 |
| worker1 | `1b5c6f08…` | 00 |
| worker2 | `85e31466…` | 10 |
| worker3 | `184ffc0c…` | 00 |
| worker4 | `002b2036…` | 00 |

At radius 1, worker2 alone holds the `1` half and the other four the `0` half. At radius 2
the neighbourhoods `01` and `11` have no node, so unless Bee holds the radius back for an
empty neighbourhood (not tested), a third reserve's worth of data does not fit: the cluster's
capacity is about two reserves, and past it chunks start to go.

**Pinning keeps the chunks on the upload node; retrieval of a chunk that only the pin
holds was not tested.** The 500 pinned tracers stayed on worker1, the upload node (500 of
500 at every stage). At stage 4, before any probe had fetched a tracer (the queen held them
all until then), worker1 held 500 of 500 pinned tracers but 386 of the 500 unpinned ones
from the same stage. The
queen retrieved all 500 every time, but so it did every unpinned tracer: nothing had left
the reserves, so every pinned chunk was still in the reserves of its half, and the case the
plan leaves open (no reserve holds the chunk any more) did not occur. A later run testing it
needs a control group of tracers that the probe does not retrieve until the end: a copy the
probe left on another node would otherwise answer for the pin.

**Throughput drops sharply once the reserves are full.** Below one reserve the cluster took
260–520 chunks per second. Above it, it took 36–81 chunks per second, and single 4 MiB
uploads took over five minutes often enough that the script now counts and skips them
(commit d25fc70); stage 7 ran at 19–49 chunks per second before the reboot (an upper bound:
`run.log`'s progress line counts a failed file as uploaded). The week needs
about 45 chunks per second sustained, which a cluster past one reserve does not reliably
give. Stage 4 overlaps the nuc's swap-thrash freeze of 2026-12-03, and the Gnosis
import ran throughout, so part of the drop is the nuc's load; stage 6 (81 chunks/s, no
failures) is the cleanest figure above one reserve. These are random-data uploads through
`/bytes`, not the follower's Erigon-to-Bee path.

**What the runs cannot do: survive a restart.** Each stage resumes after a crash of the
script, but not after a reboot: bee-factory's containers have no restart policy and Anvil
loses its chain on stop, so every start is an empty cluster with no batch. Passing two
reserves from scratch is about 9 M chunks, which at the rates above is more than a day.
The owner decided on 2026-12-05 to skip that run: M0 ends here.

**Not measured by M0:**

- eviction past two reserves (above);
- whether a chunk that only a pin holds can still be retrieved through the queen;
- the follower's Erigon → Bee rate in chunks per second, which the plan names for M0: no
  milestone measures it yet, and which one should is the owner's call;
- tx1 figures: `docs/tx-index.md` now leaves them to M9.

## Reproduce

```sh
# a heavy client (docs/runbook.md, step 0): only while Erigon's heavy-client slot is free
scripts/erigon-follower-check.py http://127.0.0.1:8645 50400 200 16          # at the head
scripts/erigon-follower-check.py http://127.0.0.1:8645 50400 200 16 window   # at the window start

# bee-factory only (the script refuses any node that does not report chain 1337):
bee-factory stop && bee-factory start --tag v2.8.3
curl -s localhost:1735/wallet                     # must say "chainID": 1337 before any purchase
# about 4.2e-5 s of TTL per unit of amount on bee-factory (2e9 gave 83,309 s): 8e9 is
# about 93 h, enough for 10 stages at the rates above; the script refuses to start a stage while
# the TTL is below twice the longest recorded stage or two hours, whichever is longer (the
# script's docstring gives the rule for a resumed stage that only settles and probes)
curl -s -X POST -H 'immutable: true' 'localhost:1735/stamps/8000000000/24?label=m0-fill'
# a new --dir for every bee-factory start: the script refuses a DIR filled with another batch
scripts/bee-factory-fill.py run --dir <dir> --batch <id> --stages 10 --stage-chunks 1000000
```
