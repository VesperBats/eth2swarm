#!/bin/sh
# The Gnosis lc1 writer with hourly postage proofs (docs/lc1-postage.md, *Running it*), on
# the nuc's mainnet Bee and the batch the owner bought on 2026-12-09 (docs/mainnet-run.md).
# Installed as ~/eth2swarm-gnosis/run.sh, run by e2s-gnosis-lc1.service (beside it here).
# Resumes from ./state; --from and --lc1-anchor are given only while ./state is empty.
# The binary is a copy of its own (./ethswarm, its commit in ./ethswarm.commit), so that a
# build in a release checkout never changes what runs here.
set -e
cd ~/eth2swarm-gnosis
batch=$(tr -d '\n' < batch-lc1)
~/eth2swarm/scripts/mainnet/check-batch.sh http://127.0.0.1:1633 "$batch"
first=""
[ -n "$(ls -A state 2>/dev/null)" ] || first="--from 49697832 --lc1-anchor 0x2dcda999567892ae76ca735c0529f8cce8a68430e72b3ef349e6677975bebaeb"
# The batches the release lists (docs/mainnet-run.md, *Batches*), and those they replaced on
# 2026-12-12 (tx1, addr1, head), kept proven so that a release that still names them reads
# (once expired, they show as expired).
listed="e011be99da6843a86b1d3d3d7ba568ed600fd1781c020b91b92df2ab986cd759 f372e245cd3f8bcb62273a97e6bdaadf8cb380c86af585c7cfe520708c43e094 fcf80226297f34c919f464a7908ae3ab4a3c265e57bd2ed787e463bd0b078871 a25db92d9f512c6cdc1a0c308ddc90ece70f8259512fb7b11b303dcfbef4a972 2fb42a43ed88c9eebce237c55870ee116222b223de6f5fa54bfaefc402e5907e 9950cb114cc08eae35a3da413f2d199cd4201475b4512e0ef9d7d767722c1923 e738451d4dfea6eada462bc9d2bdf63b94e91ea6c749dc8b7bdfeb9cdd5da301 3fab2fe6024704809635a537f02c8e7e82a9a2a84a843c6e26b72891ba13acc0"
replaced="39afb52bb1fb00fdca9a947699e10d0ea082967346e3f0941e450df0ef903e1a 2bdaae500511be0f9208fe39d7660ae96c1f974941c7cf5713de68eb10866844 63e65b3af48109b10d94409463101f76c21bac0c4455bdc54c0f232a78026402"
P=""
for b in $listed $replaced; do P="$P --lc1-postage $b"; done
# A shell assignment, so the key is never on a command line (/proc/<pid>/cmdline).
ETH2SWARM_KEY="$(tr -d '\n' < ~/eth2swarm-mainnet/key)" exec ./ethswarm follow \
  --rpc http://zbox.tail2ab6c8.ts.net:8562 --beacon http://zbox.tail2ab6c8.ts.net:5053 --bee http://127.0.0.1:1633 \
  --batch lc1="$batch" --state state --datasets lc1 --slot-secs 5 $first \
  --lc1-no-summaries $P --lc1-postage-interval 45
