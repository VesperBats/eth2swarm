# Explorer M0: capacity and source check

Milestone M0 of the plan *One-week explorer dataset with a block follower*: before
`ethswarm follow` is built, measure how many chunks the bee-factory cluster really holds,
and confirm that the nuc's Erigon serves everything the follower asks for. Measured on the
nuc on 2026-12-02.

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

At the head one block's requests take 3 to 7 s in sequence against a 12 s slot, so a
follower keeps up with room to spare. A backfill of a week is an afternoon. Both share the
nuc's 8 cores with bee-factory: during the fill below the same check fell to 1.3 blocks per
second.

## How much the bee-factory cluster holds

`scripts/bee-factory-fill.py` filled a fresh bee-factory (Bee 2.8.3, five nodes) through
worker1 with 1 M chunks of random 4 MiB files per stage, plus 500 tracer chunks per stage and
500 pinned tracers before the first. After each stage it waited for pull sync to settle and
asked every node, with `HEAD /chunks`, which tracers it holds, and the queen whether it can
retrieve each one. One immutable depth-24 batch (`e3af053a…f285`, label m0-fill), stages 0–6
from 2026-12-02 21:33 to 2026-12-04 01:47 CET; stage 7 was cut off by a reboot. The raw
records are `stages.jsonl` and `run.log` in the run directory (`~/m0-fill` on the nuc).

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
radius 1 and keep only their half of the address space: each node's tracers drop from 500
to between 250 and 460 per stage group. The cluster as a whole lost nothing: after stage 6,
with every reserve at its 4,194,304 limit, the queen still retrieved every tracer of every
stage (4,000 of 4,000). Counted by the nodes' chunks within radius, the cluster then held
about 8.2 M distinct chunks, close to two reserves (8.39 M). Past that, radius 2 needs a
node in each of four neighbourhoods; whether five nodes cover them depends on their overlay
addresses, so the next stage could start to lose chunks. Nothing was seen evicted yet: the
run stopped before the cluster passed two reserves.

**Pinned chunks stay retrievable through the queen.** The 500 pinned tracers stayed on
worker1, the upload node (500 of 500 at every stage), while the other nodes dropped up to
half of them at radius 1. The queen retrieved all 500 every time.

**Throughput drops sharply once the reserves are full.** Below one reserve the cluster took
260–520 chunks per second. Above it, it took 36–81 chunks per second, and single 4 MiB
uploads took over five minutes often enough that the script now counts and skips them
(commit d25fc70); stage 7 ran at 19–49 chunks per second before the reboot. The week needs
about 45 chunks per second sustained, which a cluster past one reserve does not reliably
give. Stage 4 overlaps the nuc's swap-thrash freeze of 2026-12-03, and the Gnosis
import ran throughout, so part of the drop is the nuc's load; stage 6 (81 chunks/s, no
failures) is the cleanest figure above one reserve. These are random-data uploads through
`/bytes`, not the follower's Erigon-to-Bee path, which M1 measures.

**What the runs cannot do: survive a restart.** Each stage resumes after a crash of the
script, but not after a reboot: bee-factory's containers have no restart policy and Anvil
loses its chain on stop, so every start is an empty cluster with no batch. Passing two
reserves from scratch is about 9 M chunks, which at the rates above is more than a day.
The owner decided on 2026-12-05 to skip that run: M0 ends here, and eviction past two
reserves is a known limit, not a measured one.

## Reproduce

```sh
scripts/erigon-follower-check.py http://127.0.0.1:8645 50400 200 16          # at the head
scripts/erigon-follower-check.py http://127.0.0.1:8645 50400 200 16 window   # at the window start

# bee-factory only (the script refuses any node that does not report chain 1337):
bee-factory stop && bee-factory start --tag v2.8.3
curl -s -X POST -H 'immutable: true' -H 'label: m0-fill' localhost:1735/stamps/2000000000/24
scripts/bee-factory-fill.py run --dir <dir> --batch <id> --stages 10 --stage-chunks 1000000
```
