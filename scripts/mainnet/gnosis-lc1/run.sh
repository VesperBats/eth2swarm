#!/bin/sh
# The Gnosis lc1 writer with hourly postage proofs (docs/lc1-postage.md, *Running it*), on
# the nuc's mainnet Bee and the batch the owner bought on 2026-12-09 (docs/mainnet-run.md).
# Installed as ~/eth2swarm-gnosis/run.sh, run by e2s-gnosis-lc1.service (beside it here).
# Resumes from ./state; --from and --lc1-anchor are given only until ./state/follow.json exists
# (`follow` creates ./state and its lock before anything can fail).
# The binary is a copy of its own (./ethswarm, its commit in ./ethswarm.commit), so that a
# build in a release checkout never changes what runs here.
set -e
cd ~/eth2swarm-gnosis
batch=$(tr -d '\n' < batch-lc1)
~/eth2swarm/scripts/mainnet/check-batch.sh http://127.0.0.1:1633 "$batch"
first=""
[ -e state/follow.json ] || first="--from 49697832 --lc1-anchor 0x2dcda999567892ae76ca735c0529f8cce8a68430e72b3ef349e6677975bebaeb"
# The batches the explorer shows: list.json, installed beside this script, which the writer
# reads again every minute and publishes with each postage record (docs/lc1-postage.md,
# *Batch lists*). Its entries name the run's batch-<index> files, so a batch switch there
# shows within the hour, with no restart and no release. The batches replaced on 2026-12-12
# (tx1, addr1, head) are proven besides, unlisted, so that a release that still names them
# reads; take them out once no release does.
replaced="39afb52bb1fb00fdca9a947699e10d0ea082967346e3f0941e450df0ef903e1a 2bdaae500511be0f9208fe39d7660ae96c1f974941c7cf5713de68eb10866844 63e65b3af48109b10d94409463101f76c21bac0c4455bdc54c0f232a78026402"
P="--lc1-postage-list list.json"
for b in $replaced; do P="$P --lc1-postage $b"; done
# A shell assignment, so the key is never on a command line (/proc/<pid>/cmdline).
ETH2SWARM_KEY="$(tr -d '\n' < ~/eth2swarm-mainnet/key)" exec ./ethswarm follow \
  --rpc http://zbox.tail2ab6c8.ts.net:8562 --beacon http://zbox.tail2ab6c8.ts.net:5053 --bee http://127.0.0.1:1633 \
  --batch lc1="$batch" --state state --datasets lc1 --slot-secs 5 $first \
  --lc1-no-summaries $P --lc1-postage-interval 45
