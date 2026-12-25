#!/usr/bin/env bash
# Publishes the catalog feed's next update if one is due (docs/catalog-feed.md, "The
# software"), from the files in DIR: key (mode 600, the feed's own), list.json, batch (the
# feed's batch ID) and state/ (every update written: back it up, the feed cannot go on
# without it). Safe to run daily: nothing is written while the newest update is current.
# The feed's first run, by hand: run-catalog.sh --first
set -euo pipefail
HERE=$(cd "$(dirname "$0")/../.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-catalog}
BEE=${BEE:-http://127.0.0.1:1633}
CHECK_BEE=${CHECK_BEE:-https://api.gateway.ethswarm.org}
cd "$DIR"
ETH2SWARM_KEY="$(tr -d '\n' < key)" exec "$HERE/target/release/ethswarm" --bee "$BEE" \
  catalog publish list.json --state state --batch "$(tr -d '\n' < batch)" --check-bee "$CHECK_BEE" "$@"
