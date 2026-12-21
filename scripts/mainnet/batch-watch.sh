#!/usr/bin/env bash
# Every 10 minutes, the fill and lifetime of every batch the run uses ($DIR/batch-<index>),
# WARN above 70 % fill, under 3 days, or when Bee does not know the batch. With MAIL_TO set
# (the unit's ~/.config/e2s/mail.env), batch-alert.py then mails about every batch of the
# node under 3 days or 90 % full (once a day a batch) and a daily summary.
HERE=$(cd "$(dirname "$0")" && pwd)
DIR=${DIR:-$HOME/eth2swarm-mainnet}
BEE=${BEE:-http://127.0.0.1:1633}
while true; do
  for f in "$DIR"/batch-*; do
    case "$f" in *.json) continue ;; esac
    i=${f##*/batch-}
    curl -sf -m 30 "$BEE/stamps/$(tr -d '\n' < "$f")" | python3 -c 'import json,sys,time
t=time.strftime("%FT%TZ",time.gmtime())
try:
    d=json.load(sys.stdin); r=d["utilization"]/2**(d["depth"]-16); ttl=d["batchTTL"]
except Exception:
    print(t, sys.argv[1], "batch unknown, expired or Bee not answering: WARN"); sys.exit()
print(t, sys.argv[1], "fill %.0f%%" % (100*r), "ttl %.1f d" % (ttl/86400), "WARN" if r>0.7 or ttl<3*86400 else "")' "$i"
  done
  [ -z "${MAIL_TO:-}" ] || DIR="$DIR" BEE="$BEE" python3 "$HERE/batch-alert.py" || true
  sleep "${SLEEP:-600}"
done
