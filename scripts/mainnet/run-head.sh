#!/usr/bin/env bash
# Head blocks on mainnet (docs/explorer-live.md, Head blocks): resumes from head/head.json.
set -euo pipefail
cd ~/eth2swarm-mainnet
exec env ETH2SWARM_KEY="$(tr -d '\n' < key)" ~/eth2swarm/target/release/ethswarm \
  --rpc "${HEAD_RPC:-http://zbox.tail2ab6c8.ts.net:8561}" --bee http://127.0.0.1:1633 head --state head \
  --beacon http://zbox.tail2ab6c8.ts.net:5054 --batch "$(tr -d '\n' < batch-head)"
