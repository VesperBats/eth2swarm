#!/usr/bin/env bash
# Publish the explorer's window on Swarm mainnet (M9): blocks1, tx1, addr1 and lc1 from the
# nuc, then the web app. The bee-factory twin is scripts/bee-factory-week.sh; this one never
# buys a batch (.claude/agent/postage.md): the owner buys each one and its ID goes into
# $DIR/batch-<dataset> by hand.
#
# Usage:
#   scripts/mainnet-week.sh export          # follow --out into $DIR/export (no Bee needed)
#   scripts/mainnet-week.sh plan [dataset]  # ethswarm stamps plan per export (depths)
#   scripts/mainnet-week.sh upload [dataset...]  # addr-upload with $DIR/batch-<dataset>,
#                                           # resumable from the export's uploaded.json
#   scripts/mainnet-week.sh lc1             # lc1 alone, live, after the export
#   scripts/mainnet-week.sh proxy           # the beacon proxy in the foreground (the unit
#                                           # e2s-mainnet-beacon-proxy runs this)
#   scripts/mainnet-week.sh status
#
# Settings (environment):
#   DIR        data directory (default ~/eth2swarm-mainnet); the SOC key is $DIR/key
#   RPC        execution node (default the nuc's Erigon archive, http://127.0.0.1:8645)
#   BEACON     beacon REST API (default zbox's Nimbus over Tailscale)
#   LODESTAR   Lodestar's historical_summaries route (default the public chainsafe node)
#   BLOCKS_BEACON  where blocks1 reads beacon blocks (default BEACON)
#   PROXY_PORT the local beacon proxy's port (default 5098), which sends those two routes on
#   FROM, TO   the window (default: from block 26570380, the first of beacon period 1930;
#              without TO it follows the finalized chain until stopped)
#   ANCHOR     lc1's anchor: the root of period 1929's first slot (15802368), so that lc1
#              writes period 1930's bootstrap, the app's anchor (blocks start at 1930)
#   END        1: end the window for good after TO (TO must be the last block of a
#              beacon period); 0 (default) stops after TO and a later run goes on
#   BEE        the mainnet Bee (default the nuc's bee-mainnet, http://127.0.0.1:1633)
#   CONCURRENCY  parallel uploads (default 8); the export fetches 8 blocks ahead
set -euo pipefail

HERE=$(cd "$(dirname "$0")/.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-mainnet}
ETHSWARM=${ETHSWARM:-$HERE/target/release/ethswarm}
RPC=${RPC:-http://127.0.0.1:8645}
BEACON=${BEACON:-http://zbox.tail2ab6c8.ts.net:5054}
LODESTAR=${LODESTAR:-https://lodestar-mainnet.chainsafe.io}
BLOCKS_BEACON=${BLOCKS_BEACON:-$BEACON}
PROXY_PORT=${PROXY_PORT:-5098}
FROM=${FROM:-26570380}
TO=${TO:-}
ANCHOR=${ANCHOR:-0x5bd86b4d08f525acc428d25125b6a4f35c4e00817ec13a35d854b59bc1d269a9}
BEE=${BEE:-http://127.0.0.1:1633}
CONCURRENCY=${CONCURRENCY:-8}
DATASETS=(blocks1 tx1 addr1 lc1)
UPLOAD_ORDER=(lc1 blocks1 tx1 addr1)
PROXY_PY=$HERE/scripts/mainnet/beacon-proxy.py
PROXY_UNIT=e2s-mainnet-beacon-proxy.service
# The unit runs `proxy` with no settings of its own: these defaults.
UNIT_DIR=$HOME/eth2swarm-mainnet UNIT_PORT=5098

log() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" | tee -a "$DIR/run.log" >&2; }
# Something listens on the port: a TCP connect only, so that a slow beacon node behind the
# proxy does not make a running proxy look dead.
proxy_answers() { timeout 3 bash -c "exec 3<>/dev/tcp/127.0.0.1/$PROXY_PORT" 2>/dev/null; }
proxy_up() {
  local conf="$PROXY_PORT $BEACON $LODESTAR $BLOCKS_BEACON" pid=""
  # Run by its own unit (enabled, or started by e2s-mainnet-follow's Wants=) for the unit's
  # directory and port: only wait until it answers (also between its restarts), and check
  # that it runs with these settings. Other directories or ports start a proxy of their own.
  local state="" here there have
  here=$(CDPATH='' cd -P "$DIR" 2>/dev/null && pwd -P) || here=""
  there=$(CDPATH='' cd -P "$UNIT_DIR" 2>/dev/null && pwd -P) || there=""
  if [ -n "$here" ] && [ "$here" = "$there" ] && [ "$PROXY_PORT" = "$UNIT_PORT" ]; then
    systemctl --user is-enabled --quiet "$PROXY_UNIT" 2>/dev/null && state=enabled
    case "$(systemctl --user show -p ActiveState --value "$PROXY_UNIT" 2>/dev/null)" in
      active|activating|reloading|deactivating) state=active ;;
    esac
  fi
  if [ -n "$state" ]; then
    # The unit writes proxy.conf once its proxy answers: wait for both.
    local active up end=$((SECONDS + 60))
    while [ "$SECONDS" -lt "$end" ]; do
      active=$(systemctl --user show -p ActiveState --value "$PROXY_UNIT" 2>/dev/null) || active=""
      have=$(cat "$DIR/proxy.conf" 2>/dev/null) || have=""
      up=0; proxy_answers && up=1
      [ "$have" = "$conf" ] && [ $up = 1 ] && return
      # A leftover proxy.conf may still be replaced: other settings fail only once it runs.
      [ -n "$have" ] && [ "$have" != "$conf" ] && [ "$active" = active ] && [ $up = 1 ] &&
        { log "$PROXY_UNIT runs with other settings than these ($DIR/proxy.conf): align them"; exit 1; }
      # Started only through Wants= and stopped for good: start a proxy of our own.
      [ "$state" = active ] && case "$active" in inactive|failed) ! systemctl --user is-enabled --quiet "$PROXY_UNIT" 2>/dev/null ;; *) false ;; esac &&
        { state=""; break; }
      sleep 1
    done
    if [ -n "$state" ]; then
      log "$PROXY_UNIT ($active) does not answer on port $PROXY_PORT with these settings (see $DIR/proxy.log, journalctl --user -u $PROXY_UNIT)"
      exit 1
    fi
  fi
  [ -f "$DIR/proxy.pid" ] && pid=$(cat "$DIR/proxy.pid")
  # The recorded pid only if it is still this proxy (after a reboot it may be anything).
  [ -n "$pid" ] && case "$(ps -o args= -p "$pid" 2>/dev/null)" in
    "python3 -I - $PROXY_PORT "*|"python3 -I "*"/beacon-proxy.py $PROXY_PORT "*) ;;
    *) pid="" ;;
  esac
  if [ -n "$pid" ]; then
    [ "$(cat "$DIR/proxy.conf" 2>/dev/null)" = "$conf" ] && return
    log "the beacon proxy runs with other settings: restarting it"; kill "$pid"; sleep 1
  fi
  if proxy_answers; then
    log "something else answers on port $PROXY_PORT: set PROXY_PORT"; exit 1
  fi
  python3 -I "$PROXY_PY" "$PROXY_PORT" "$BEACON" "$LODESTAR" "$BLOCKS_BEACON" >>"$DIR/proxy.log" 2>&1 &
  echo $! >"$DIR/proxy.pid"
  echo "$conf" >"$DIR/proxy.conf"
  for _ in $(seq 20); do proxy_answers && return; sleep 0.5; done
  log "the beacon proxy did not start (see $DIR/proxy.log)"; exit 1
}

key() { tr -d '\n' <"$DIR/key"; }

# The proxy in the foreground, for e2s-mainnet-beacon-proxy (Restart=always), so that it
# comes back by itself after a kill instead of waiting for the follower's next start. The
# unit runs it with the defaults ($UNIT_DIR, $UNIT_PORT).
do_proxy() {
  local conf="$PROXY_PORT $BEACON $LODESTAR $BLOCKS_BEACON" pid="" child=""
  [ -f "$DIR/proxy.pid" ] && pid=$(cat "$DIR/proxy.pid")
  # One started by proxy_up before the unit existed holds the port: hand it over (a job
  # using it, such as a manual `lc1`, sees the proxy gone for the seconds in between).
  [ -n "$pid" ] && case "$(ps -o args= -p "$pid" 2>/dev/null)" in
    "python3 -I - $PROXY_PORT "*|"python3 -I "*"/beacon-proxy.py $PROXY_PORT "*)
      log "stopping the beacon proxy $pid that proxy_up started: the unit runs it now"
      rm -f "$DIR/proxy.conf"  # no caller may trust it in between
      kill "$pid" 2>/dev/null || true
      for _ in $(seq 20); do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
      case "$(ps -o args= -p "$pid" 2>/dev/null)" in  # still that proxy, not a reused pid
        "python3 -I - $PROXY_PORT "*|"python3 -I "*"/beacon-proxy.py $PROXY_PORT "*) kill -9 "$pid" 2>/dev/null || true ;;
      esac ;;
  esac
  for _ in $(seq 20); do proxy_answers || break; sleep 0.5; done
  # Another proxy (this unit's, run twice) answers: leave it and its proxy.conf alone.
  proxy_answers && { log "something else answers on port $PROXY_PORT: not starting the proxy"; exit 1; }
  rm -f "$DIR/proxy.pid" "$DIR/proxy.conf"
  # proxy.conf says the unit's proxy runs: only while this process's child answers.
  trap 'rm -f "$DIR/proxy.conf"; [ -n "$child" ] && kill "$child" 2>/dev/null || true' EXIT
  trap 'exit 0' TERM INT
  python3 -I "$PROXY_PY" "$PROXY_PORT" "$BEACON" "$LODESTAR" "$BLOCKS_BEACON" >>"$DIR/proxy.log" 2>&1 &
  child=$!
  for _ in $(seq 20); do kill -0 "$child" 2>/dev/null && proxy_answers && break; sleep 0.5; done
  kill -0 "$child" 2>/dev/null && proxy_answers ||
    { log "the beacon proxy did not start (see $DIR/proxy.log)"; exit 1; }
  echo "$conf" >"$DIR/proxy.conf"
  local rc=0; wait "$child" || rc=$?
  log "the beacon proxy exited ($rc)"; exit 1
}

do_export() {
  [ -f "$DIR/key" ] || { log "no key in $DIR/key"; exit 1; }
  proxy_up
  local first=() end=() to=()
  [ -n "$TO" ] && to=(--to "$TO")
  [ "${END:-0}" = 1 ] && end=(--end)
  [ -e "$DIR/state/follow.json" ] || first=(--from "$FROM" --lc1-anchor "$ANCHOR")
  if [ ${#first[@]} -gt 0 ]; then log "export ${DATASETS[*]} from $FROM to ${TO:-live} into $DIR/export"
  else log "export ${DATASETS[*]}: resuming from $DIR/state to ${TO:-live}"; fi
  # Outlive the stop's SIGTERM: bash, the unit's main process, waits for the follower, and
  # systemd sends no second SIGTERM (its final-sigterm, which the follower would take as
  # "stop at once") while it lives. The follower gets the unit's SIGTERM itself; one that
  # came before it was started is passed on once it is (a caught signal is reset in the
  # children, so the follower takes its own). tee ignores SIGTERM and SIGINT, so the clean
  # stop is still logged (an ignored signal stays ignored across exec). From a terminal: the
  # follower, a background job, starts with SIGINT ignored until it has opened its datasets,
  # so a Ctrl-C before that is not seen; press it again, or stop it with kill (SIGTERM).
  local k sets stopped=0 pid='' rc=0
  k=$(key); sets=$(IFS=,; echo "${DATASETS[*]}")
  trap 'stopped=1' TERM INT
  [ "$stopped" = 0 ] || { trap - TERM INT; log "export stopped before it started"; return; }
  ETH2SWARM_KEY=$k "$ETHSWARM" --rpc "$RPC" follow \
    --state "$DIR/state" --out "$DIR/export" --traces \
    --datasets "$sets" "${first[@]}" "${to[@]}" "${end[@]}" \
    --beacon "http://127.0.0.1:$PROXY_PORT" --concurrency 8 \
    > >(trap '' TERM INT; exec tee -a "$DIR/export.log") 2>&1 &
  pid=$!
  [ "$stopped" = 0 ] || kill -TERM "$pid" 2>/dev/null || true
  # `wait` returns early when a trapped signal comes: wait again while the follower runs.
  while :; do
    wait "$pid" && rc=0 || rc=$?
    kill -0 "$pid" 2>/dev/null || break
  done
  # The follower's own status (a `wait` cut short by the trap gave 128 + the signal).
  wait "$pid" && rc=0 || rc=$?
  trap - TERM INT
  if [ "$stopped" = 1 ] && { [ "$rc" = 0 ] || [ "$rc" = 130 ] || [ "$rc" = 143 ]; }; then
    log "export ended after a stop signal (status $rc)"
  elif [ "$rc" != 0 ]; then log "export ended with status $rc"; exit "$rc"
  else log "export finished"; fi
}

do_plan() {
  local list=("${DATASETS[@]}"); [ $# -gt 0 ] && list=("$@")
  for d in "${list[@]}"; do
    log "stamps plan $d"
    "$ETHSWARM" --bee "$BEE" stamps plan "$DIR/export/$d" 2>&1 | tee -a "$DIR/plan-$d.log"
  done
}

# The chain the node buys batches on: 100 is Gnosis, Swarm mainnet.
chain_of() { curl -s -m 10 "$1/wallet" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("chainID"))' 2>/dev/null || echo none; }

# 0: usable and immutable; 1: not (gone, unusable, mutable); 2: no answer.
batch_state() {
  local out code
  out=$(curl -s -m 30 -w '\n%{http_code}' "$BEE/stamps/$1") || return 2
  code=${out##*$'\n'}
  case "$code" in
    404|400) return 1 ;;
    200) printf '%s' "${out%$'\n'*}" | python3 -c 'import json,sys
try: d=json.load(sys.stdin); ok=d.get("usable") and d.get("immutableFlag")
except Exception: sys.exit(2)
sys.exit(0 if ok else 1)' 2>/dev/null
         local r=$?; [ $r -le 1 ] && return $r; return 2 ;;
    *) return 2 ;;
  esac
}

do_upload() {
  local chain; chain=$(chain_of "$BEE")
  [ "$chain" = 100 ] || { log "$BEE reports chain $chain, not Swarm mainnet's 100"; exit 1; }
  local order=("${UPLOAD_ORDER[@]}")
  [ $# -gt 0 ] && order=("$@")
  # One dataset that cannot upload (a full or expired batch) does not hold up the others;
  # the run still fails at the end.
  local failed=0
  for d in "${order[@]}"; do
    local ex="$DIR/export/$d" rec="$DIR/batch-$d" id
    [ -d "$ex" ] || { log "no export for $d yet"; continue; }
    [ -f "$rec" ] || { log "no batch for $d: the owner buys it, its ID goes into $rec"; failed=1; continue; }
    id=$(tr -d '\n' <"$rec")
    local st=0; batch_state "$id" || st=$?
    case $st in
      0) ;;
      1) log "batch $id of $d is not usable and immutable on $BEE"; failed=1; continue ;;
      *) log "$BEE does not answer for batch $id of $d: try again later"; failed=1; continue ;;
    esac
    log "upload $d with batch $id"
    # blocks1: the period proofs' all-zero chunk is listed once per slot before the window
    # (scripts/bee-factory-week.sh), so the capacity check over-counts; stamps plan sizes it.
    local nocheck=()
    [ "$d" = blocks1 ] && nocheck=(--no-capacity-check)
    if "$ETHSWARM" --bee "$BEE" addr-upload "$ex" --batch "$id" --concurrency "$CONCURRENCY" "${nocheck[@]}" \
      2>&1 | tee -a "$DIR/upload-$d.log"; then
      log "upload of $d finished"
    else
      log "upload of $d failed (see $DIR/upload-$d.log)"; failed=1
    fi
  done
  return $failed
}

do_lc1() {
  proxy_up
  log "lc1 alone, live, into $DIR/export/lc1"
  ETH2SWARM_KEY=$(key) "$ETHSWARM" --rpc "$RPC" follow --state "$DIR/state" \
    --out "$DIR/export" --datasets lc1 --beacon "http://127.0.0.1:$PROXY_PORT" 2>&1 |
    tee -a "$DIR/lc1-live.log"
}

do_status() {
  for d in "${DATASETS[@]}"; do
    printf '%s: export %s, batch %s\n' "$d" "$(du -sh "$DIR/export/$d" 2>/dev/null | cut -f1)" "$(cat "$DIR/batch-$d" 2>/dev/null || echo none)"
  done
}

mkdir -p "$DIR"
case "${1:-}" in
  export) do_export ;;
  plan) shift; do_plan "$@" ;;
  upload) shift; do_upload "$@" ;;
  lc1) do_lc1 ;;
  proxy) do_proxy ;;
  status) do_status ;;
  *) sed -n '2,/^set -euo/p' "$0" | sed '$d'; exit 2 ;;
esac
