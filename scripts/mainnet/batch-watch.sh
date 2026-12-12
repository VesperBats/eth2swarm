#!/usr/bin/env bash
# Every 10 minutes, the fill and lifetime of every batch the run uses ($DIR/batch-<index>),
# WARN above 70 % fill, under 3 days, or when Bee does not know the batch.
DIR=${DIR:-$HOME/eth2swarm-mainnet}
BEE=${BEE:-http://127.0.0.1:1633}
while true; do
  for f in "$DIR"/batch-*; do
    # batch-<index>.1: a batch that was replaced and is left to expire (docs/mainnet-run.md).
    case "${f##*/}" in *.json|*.json.*|batch-*.[0-9]*) continue ;; esac
    i=${f##*/batch-}
    curl -sf -m 30 "$BEE/stamps/$(tr -d '\n' < "$f")" | python3 -c 'import json,sys,time
t=time.strftime("%FT%TZ",time.gmtime())
try:
    d=json.load(sys.stdin); r=d["utilization"]/2**(d["depth"]-16); ttl=d["batchTTL"]
except Exception:
    print(t, sys.argv[1], "batch unknown, expired or Bee not answering: WARN"); sys.exit()
print(t, sys.argv[1], "fill %.0f%%" % (100*r), "ttl %.1f d" % (ttl/86400), "WARN" if r>0.7 or ttl<3*86400 else "")' "$i"
  done
  sleep "${SLEEP:-600}"
done
