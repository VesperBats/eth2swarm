#!/usr/bin/env bash
# Sends what the follower added, every SLEEP seconds (default 30), for the datasets named
# (resumable: addr-upload goes on from each export's uploaded.json), and logs each batch's
# fill and remaining days, WARN above 70 % or under 3 days, or when Bee does not know it.
HERE=$(cd "$(dirname "$0")/../.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-mainnet}
BEE=${BEE:-http://127.0.0.1:1633}
cd "$DIR"
while true; do
  "$HERE/scripts/mainnet-week.sh" upload "$@" || echo "$(date -u +%FT%TZ) upload $* failed"
  for d in "$@"; do
    curl -sf -m 30 "$BEE/stamps/$(cat batch-$d 2>/dev/null)" | python3 -c 'import json,sys,time
t=time.strftime("%FT%TZ",time.gmtime())
try:
    d=json.load(sys.stdin); r=d["utilization"]/2**(d["depth"]-16); ttl=d["batchTTL"]
except Exception:
    print(t, sys.argv[1], "batch unknown, expired or Bee not answering: WARN"); sys.exit()
print(t, sys.argv[1], "fill %.0f%%" % (100*r), "ttl %.1f d" % (ttl/86400), "WARN" if r>0.7 or ttl<3*86400 else "")' "$d"
  done
  sleep "${SLEEP:-30}"
done
