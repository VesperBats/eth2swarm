#!/usr/bin/env bash
# Head blocks on mainnet (docs/explorer-live.md, Head blocks): resumes from $DIR/head/head.json.
# Blocks from zbox's geth (HEAD_RPC): the nuc's Erigon stalled under IO load (docs/mainnet-run.md).
# BLOCKS1_CODEC (none or zstd) switches how bodies and receipts are stored from this start on;
# unset keeps the codec in head.json (none for a new state).
# ADDR_TIP=1 also publishes addr1's tip index (docs/address-index.md, Tip index), on the same batch;
# 0 or unset does not.
set -euo pipefail
case ${ADDR_TIP:-0} in 0) tip= ;; 1) tip=--addr-tip ;; *) echo "ADDR_TIP is ${ADDR_TIP}, not 0 or 1" >&2; exit 1 ;; esac
HERE=$(cd "$(dirname "$0")/../.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-mainnet}
BEE=${BEE:-http://127.0.0.1:1633}
cd "$DIR"
batch=$(tr -d '\n' < batch-head)
"$HERE/scripts/mainnet/check-batch.sh" "$BEE" "$batch"
# A shell assignment, so the key is never on a command line (/proc/<pid>/cmdline).
ETH2SWARM_KEY="$(tr -d '\n' < key)" exec "$HERE/target/release/ethswarm" \
  --rpc "${HEAD_RPC:-http://zbox.tail2ab6c8.ts.net:8561}" --bee "$BEE" head --state head \
  --beacon "${BEACON:-http://zbox.tail2ab6c8.ts.net:5054}" --batch "$batch" \
  ${BLOCKS1_CODEC:+--blocks1-codec "$BLOCKS1_CODEC"} $tip
