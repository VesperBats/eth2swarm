#!/usr/bin/env bash
# Uploads state1's nibble-0 part (resumes from $DIR/state1/part0/upload.json).
set -euo pipefail
HERE=$(cd "$(dirname "$0")/../.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-mainnet}
BEE=${BEE:-http://127.0.0.1:1633}
cd "$DIR"
batch=$(tr -d '\n' < batch-state1)
"$HERE/scripts/mainnet/check-batch.sh" "$BEE" "$batch"
# A shell assignment, so the key is never on a command line (/proc/<pid>/cmdline).
ETH2SWARM_KEY="$(tr -d '\n' < key)" exec "$HERE/target/release/ethswarm" \
  --rpc "${RPC:-http://127.0.0.1:8645}" --bee "$BEE" state1-upload state1/part0 \
  --batch "$batch" --concurrency 8
