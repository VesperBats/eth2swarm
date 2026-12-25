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
ended() {
  local code=$?
  [ "$code" -ne 0 ] && [ -n "${MAIL_TO:-}" ] || return 0
  # Never the error itself: it stays in the journal.
  { echo "To: $MAIL_TO"
    [ -z "${MAIL_FROM:-}" ] || echo "From: $MAIL_FROM"
    printf 'Subject: [e2s catalog] the run failed (exit %s)\n\n' "$code"
    if [ -n "${INVOCATION_ID:-}" ]; then echo "Why: journalctl --user -u e2s-catalog -n 50 on $(uname -n)"
    else echo "Why: on the terminal it was run from, on $(uname -n)"; fi
  } | ${MAIL_CMD:-sendmail -t -i} || true
}
trap ended EXIT
cd "$DIR"
ETH2SWARM_KEY="$(tr -d '\n' < key)" "$HERE/target/release/ethswarm" --bee "$BEE" \
  catalog publish list.json --state state --batch "$(tr -d '\n' < batch)" --check-bee "$CHECK_BEE" "$@"
