#!/usr/bin/env bash
# Uploads state1's nibble-0 part (resumes from state1/part0/upload.json).
set -euo pipefail
cd ~/eth2swarm-mainnet
exec env ETH2SWARM_KEY="$(tr -d '\n' < key)" ~/eth2swarm/target/release/ethswarm \
  --rpc http://127.0.0.1:8645 --bee http://127.0.0.1:1633 state1-upload state1/part0 \
  --batch "$(tr -d '\n' < batch-state1)" --concurrency 8
