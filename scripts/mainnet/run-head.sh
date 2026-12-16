#!/usr/bin/env bash
# Head blocks on mainnet (docs/explorer-live.md, Head blocks): resumes from $DIR/head/head.json.
# Blocks from zbox's geth (HEAD_RPC): the nuc's Erigon stalled under IO load (docs/mainnet-run.md).
set -euo pipefail
HERE=$(cd "$(dirname "$0")/../.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-mainnet}
BEE=${BEE:-http://127.0.0.1:1633}
cd "$DIR"
batch=$(tr -d '\n' < batch-head)
"$HERE/scripts/mainnet/check-batch.sh" "$BEE" "$batch"
# A shell assignment, so the key is never on a command line (/proc/<pid>/cmdline).
ETH2SWARM_KEY="$(tr -d '\n' < key)" exec "$HERE/target/release/ethswarm" \
  --rpc "${HEAD_RPC:-http://zbox.tail2ab6c8.ts.net:8561}" --bee "$BEE" head --state head \
  --beacon "${BEACON:-http://zbox.tail2ab6c8.ts.net:5054}" --batch "$batch"
