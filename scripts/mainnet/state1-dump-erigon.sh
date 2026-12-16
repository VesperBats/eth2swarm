#!/bin/bash
# The full state of mainnet block BLOCK (default 26,476,544, the start of the 2^18
# generation, owner's choice of 2026-12-09) from the nuc's Erigon archive over paged RPC,
# with no node stopped (docs/state1.md, *Publishing*). Run by the user unit
# e2s-mainnet-state1-dump (systemd/). Each run of the binary is one step of 7.5 hours plus
# the unit in progress, resumed from <dir>/work/state.json; this loop starts the next step until the
# output starts with "finished", and stops with the binary's error on a failure, which
# the unit restarts a few times (StartLimitBurst) before it gives up. Nothing is uploaded.
# The unit runs this script from that same checkout.
#
# The binary is built from its own checkout (ETHSWARM, default ~/eth2swarm-erigon), not
# the shared /home/biafra/eth2swarm, so a build there does not change it between steps.
set -o pipefail
BLOCK=${BLOCK:-26476544}
DIR=${DIR:-$HOME/state1-full}
ETHSWARM=${ETHSWARM:-$HOME/eth2swarm-erigon/target/release/ethswarm}
RPC=${RPC:-http://127.0.0.1:8645}
mkdir -p "$DIR"
cd "$DIR" || exit 1
while true; do
  # The log's length before this step: a failure shows this step's lines only.
  from=$(($(cat dump.log 2>/dev/null | wc -c) + 1))
  out=$("$ETHSWARM" --rpc "$RPC" state1-dump-erigon --block "$BLOCK" --work work \
    --out dump.bin --hours 7.5 2>&1 | tee -a dump.log | tail -1) || { rc=$?; tail -c +"$from" dump.log | tail -n 20 >&2; exit $rc; }
  echo "$out" | grep -q "^finished" && exit 0
done
