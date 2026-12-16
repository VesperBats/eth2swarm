#!/usr/bin/env bash
# Usage: check-batch.sh <bee url> <batch id>. Exits 0 only when the node is on Swarm mainnet
# (GET /wallet chainID 100, .claude/agent/postage.md) and the batch is usable and immutable.
set -euo pipefail
bee=$1 id=$2
chain=$(curl -sf -m 10 "$bee/wallet" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("chainID"))' 2>/dev/null || echo none)
[ "$chain" = 100 ] || { echo "$bee reports chain $chain, not Swarm mainnet's 100" >&2; exit 1; }
curl -sf -m 30 "$bee/stamps/$id" | python3 -c 'import json,sys
d=json.load(sys.stdin)
sys.exit(0 if d.get("usable") and d.get("immutableFlag") else 1)' 2>/dev/null ||
  { echo "batch $id is not usable and immutable on $bee" >&2; exit 1; }
