#!/usr/bin/env bash
# Sends what the follower added, every SLEEP seconds (default 30), for the datasets named (resumable:
# addr-upload goes on from each export's uploaded.json). Logs each batch's fill.
cd ~/eth2swarm-mainnet
while true; do
  ~/eth2swarm/scripts/mainnet-week.sh upload "$@" || echo "$(date -u +%FT%TZ) upload $* failed"
  for d in "$@"; do
    curl -s "http://127.0.0.1:1633/stamps/$(cat batch-$d)" | python3 -c 'import json,sys,time
d=json.load(sys.stdin); r=d["utilization"]/2**(d["depth"]-16)
print(time.strftime("%FT%TZ",time.gmtime()), sys.argv[1], "fill %.0f%%" % (100*r), "ttl %.1f d" % (d["batchTTL"]/86400), "WARN" if r>0.7 or d["batchTTL"]<3*86400 else "")' "$d"
  done
  sleep "${SLEEP:-30}"
done
