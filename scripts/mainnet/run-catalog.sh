#!/usr/bin/env bash
# Publishes the catalog feed's next update if one is due (docs/catalog-feed.md, "The
# software"), from the files in DIR: key (mode 600, the feed's own), list.json, batch (the
# feed's batch ID) and state/ (every update written: back it up, the feed cannot go on
# without it). Safe to run daily: nothing is written while the newest update is current.
# With MAIL_TO set, a run that fails is mailed (MAIL_FROM, MAIL_CMD: as batch-alert.py).
# The feed's first run, by hand: run-catalog.sh --first
set -euo pipefail
HERE=$(cd "$(dirname "$0")/../.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-catalog}
BEE=${BEE:-http://127.0.0.1:1633}
CHECK_BEE=${CHECK_BEE:-https://api.gateway.ethswarm.org}
cd "$DIR"
failed() {
  [ -n "${MAIL_TO:-}" ] || return 0
  { echo "To: $MAIL_TO"
    [ -z "${MAIL_FROM:-}" ] || echo "From: $MAIL_FROM"
    printf 'Subject: [e2s catalog] no update written: the run failed\n\n'
    tail -c 4000 last-error
  } | ${MAIL_CMD:-sendmail -t -i}
}
trap failed ERR
ETH2SWARM_KEY="$(tr -d '\n' < key)" "$HERE/target/release/ethswarm" --bee "$BEE" \
  catalog publish list.json --state state --batch "$(tr -d '\n' < batch)" --check-bee "$CHECK_BEE" "$@" 2> >(tee last-error >&2)
