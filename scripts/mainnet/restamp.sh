#!/bin/bash
# Kept as run on the nuc from ~/eth2swarm-mainnet (docs/mainnet-run.md, *Batches*).
# 2026-12-12: tx1 and addr1 moved to their #2 batches (Dirk bought them); addr-upload only
# continues an export on the batch it started with, so both are uploaded again from the start.
# Re-running this without --from-start continues where it stopped (the progress then names the new batch).
set -u
cd ~/eth2swarm-mainnet
E=~/eth2swarm/target/release/ethswarm
for d in tx1 addr1; do
  b=$(tr -d '\n' < batch-$d)
  rec=$(python3 -c "import json;print(json.load(open('export/$d/uploaded.json')).get('batch') or '')" 2>/dev/null)
  fs=""; [ "$rec" != "0x$b" ] && fs="--from-start"
  echo "$(date -u +%FT%TZ) $d with $b $fs" >> restamp.log
  $E --bee http://127.0.0.1:1633 addr-upload export/$d --batch $b --concurrency 8 $fs >> restamp-$d.log 2>&1 || { echo "$(date -u +%FT%TZ) $d failed" >> restamp.log; exit 1; }
  echo "$(date -u +%FT%TZ) $d done" >> restamp.log
done
