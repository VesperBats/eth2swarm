#!/usr/bin/env bash
# Load an explorer window of mainnet (blocks1, tx1, addr1, lc1; not state1) into bee-factory,
# so the readers (M7) and the app (M8) can be tried on real data at no cost.
#
# Usage:
#   scripts/bee-factory-week.sh export   # build the window into $DIR/export (no Bee needed)
#   scripts/bee-factory-week.sh upload [dataset...]  # buy bee-factory batches if needed,
#                                        # upload (all datasets, or the ones named), resumable
#   scripts/bee-factory-week.sh lc1      # after the export: lc1 alone, live, into the export
#                                        # (readers need fresh finality records); run
#                                        # `upload lc1` every few minutes beside it
#   scripts/bee-factory-week.sh check    # read the window back from READ_BEE (the queen)
#   scripts/bee-factory-week.sh status   # what is exported, uploaded, and the batches
#
# Every step picks up where it stopped: `follow` from its state file, `addr-upload` from the
# export's uploaded.json. Whether that meets .claude/agent/long-jobs.md is not checked, so a
# run that can take longer than 8 hours is put to the owner first (docs/bee-factory-week.md,
# *Loading it again*). bee-factory loses everything on a restart; `upload` notices that
# (the recorded batch is gone), buys a new batch per dataset on the new cluster and uploads
# every export again from the start. The export itself is kept and never rebuilt.
#
# It is the existing pipeline at another scale: `ethswarm follow --out`, then `addr-upload`.
#
# Settings (environment):
#   DIR        data directory (default ~/bf-week); the SOC key is $DIR/key (a test key)
#   ETHSWARM   the binary (default: target/release/ethswarm of this checkout)
#   RPC        execution node (default zbox geth, http://localhost:8561)
#   BEACON     beacon REST API (default zbox Nimbus, http://localhost:5054)
#   LODESTAR   where lc1 reads Lodestar's historical_summaries route, which Nimbus lacks
#              (default the public https://lodestar-mainnet.chainsafe.io)
#   BLOCKS_BEACON  where blocks1 reads the beacon blocks of every slot (default BEACON). A
#              public node can stand in, but publicnode.com answered most blocks in JSON
#              whatever Accept said (2026-12-05). What blocks1 builds from them is checked
#              against historical_summaries from BEACON's finalized state.
#   A local proxy on PROXY_PORT (default 5099) sends those two routes there, retrying 429
#   and 5xx answers (and a block in JSON: some publicnode backends ignore Accept; after the
#   last try the block comes from BEACON), and everything else to BEACON.
#   FROM, TO   the window (default: the five days 26526205..=26562204, ending on the last block
#              of beacon period 1928, so blocks1 ends the window with --end)
#   ANCHOR     lc1's anchor: the root of period 1924's first slot (15761408), the window's
#              first period
#   BLOCKS1_CODEC  how blocks1 stores bodies and receipts (docs/blocks1.md, *Compression*):
#              none or zstd; unset keeps the state's (none for a new window)
#   NOSYNC     1 (default) runs the export under eatmydata, so its fsyncs return at once:
#              under zbox's IO load each fsync takes 0.1-1 s, and the follower makes many per
#              block (0.08 blocks/s, 5 days of export). A stopped or crashed run still resumes
#              (the page cache keeps every write); only a crash of the whole machine can leave
#              the state behind the export: then delete $DIR/state and $DIR/export and start
#              again. 0 keeps every fsync.
#   BEE        bee-factory node to upload through (default worker 1 on the nuc)
#   CONCURRENCY  parallel uploads (default 4: the nuc runs other jobs)
#   READ_BEE, READ_ANCHOR  what `check` reads from (default the queen, :1733) and the lc1
#              anchor it starts at (period 1929: see the note there)
#   DEPTH_<dataset>, AMOUNT  bee-factory batch depth per dataset (defaults below: the rule
#              max(21, ceil(log2 chunks) + 2) on the five days' counts, but lc1 18 on
#              purpose: a few thousand chunks, 4 a bucket) and amount (2e10, about
#              9.6 days at bee-factory's price; worker 1 starts with 100 BZZ, these four take
#              about 47)
#
# Postage (.claude/agent/postage.md): `upload` buys batches only on a node whose GET /wallet
# reports chainID 1337 (bee-factory), always immutable, one per dataset. It refuses any other
# node.
set -euo pipefail

HERE=$(cd "$(dirname "$0")/.." && pwd)
DIR=${DIR:-$HOME/bf-week}
ETHSWARM=${ETHSWARM:-$HERE/target/release/ethswarm}
RPC=${RPC:-http://localhost:8561}
BEACON=${BEACON:-http://localhost:5054}
LODESTAR=${LODESTAR:-https://lodestar-mainnet.chainsafe.io}
BLOCKS_BEACON=${BLOCKS_BEACON:-$BEACON}
PROXY_PORT=${PROXY_PORT:-5099}
FROM=${FROM:-26526205}
TO=${TO:-26562204}
ANCHOR=${ANCHOR:-0x167caa4d06ad3e0387c6f4b3dbe3f995a789b00bce8f81707bd37757a2434463}
BEE=${BEE:-http://nuc.tail2ab6c8.ts.net:1735}
CONCURRENCY=${CONCURRENCY:-4}
READ_BEE=${READ_BEE:-http://nuc.tail2ab6c8.ts.net:1733}
# The anchor a reader starts from: the first period whose summaries and bootstrap the
# publisher wrote (not ANCHOR, whose period gets no bootstrap record).
READ_ANCHOR=${READ_ANCHOR:-1929:0x980f1397ee8c616919d96ccc0735a83db33cb10f3a02f02c801531e21ed4f339}
AMOUNT=${AMOUNT:-20000000000}
DEPTH_blocks1=${DEPTH_blocks1:-24}
DEPTH_tx1=${DEPTH_tx1:-21}
DEPTH_addr1=${DEPTH_addr1:-22}
DEPTH_lc1=${DEPTH_lc1:-18}
DATASETS=(blocks1 tx1 addr1 lc1)
# Uploaded smallest first, so the light client and the indexes are readable early.
UPLOAD_ORDER=(lc1 tx1 addr1 blocks1)

log() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" | tee -a "$DIR/run.log" >&2; }

proxy_up() {
  local conf="$PROXY_PORT $BEACON $LODESTAR $BLOCKS_BEACON" pid=""
  [ -f "$DIR/proxy.pid" ] && pid=$(cat "$DIR/proxy.pid")
  # The recorded pid only if it is still this proxy (after a reboot it may be anything).
  [ -n "$pid" ] && case "$(ps -o args= -p "$pid" 2>/dev/null)" in
    "python3 -I - $PROXY_PORT "*) ;;
    *) pid="" ;;
  esac
  if [ -n "$pid" ]; then
    [ "$(cat "$DIR/proxy.conf" 2>/dev/null)" = "$conf" ] && return
    log "the beacon proxy runs with other settings: restarting it"; kill "$pid"; sleep 1
  fi
  if curl -s -m 3 -o /dev/null "http://127.0.0.1:$PROXY_PORT/eth/v1/node/version"; then
    log "something else answers on port $PROXY_PORT: set PROXY_PORT"; exit 1
  fi
  python3 -I - "$PROXY_PORT" "$BEACON" "$LODESTAR" "$BLOCKS_BEACON" >>"$DIR/proxy.log" 2>&1 <<'PY' &
# Test-only beacon proxy: Lodestar's historical_summaries route and the beacon blocks from
# public nodes (retrying 429 and 5xx), everything else from the local beacon node.
import http.server, socketserver, sys, time, urllib.error, urllib.request
port, local, lodestar, blocks = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]
class H(http.server.BaseHTTPRequestHandler):
    def get(self, base, hdrs):
        try:
            r = urllib.request.urlopen(urllib.request.Request(base + self.path, headers=hdrs), timeout=180)
            return r.status, r.read(), r.headers
        except urllib.error.HTTPError as e:
            return e.code, e.read(), e.headers
        except Exception as e:  # transport failure
            return 502, str(e).encode(), {}
    def handle_one_request(self):
        try:
            super().handle_one_request()
        except (BrokenPipeError, ConnectionResetError):  # the client gave up
            pass
    def do_GET(self):
        if self.path.startswith("/eth/v1/lodestar/"):
            base = lodestar
        elif self.path.startswith("/eth/v2/beacon/blocks/") and self.path[22:].isdigit():
            base = blocks
        else:
            base = local
        hdrs = {k: v for k, v in self.headers.items() if k.lower() == "accept"}
        for wait in (0, 1, 2, 5, 10, 20, 30, 60):
            time.sleep(wait)
            code, body, rh = self.get(base, hdrs)
            if base == local:
                break
            # Some of a public node's backends answer a block in JSON whatever Accept says.
            ssz = base != blocks or code != 200 or (rh.get("content-type") or "").startswith("application/octet-stream")
            if code == 404 and base == blocks:  # a missed slot, or a backend that pruned it:
                code, body, rh = self.get(local, hdrs)  # the local node decides
                break
            if code != 429 and code < 500 and ssz:
                break
        else:
            if base == blocks and blocks != local:  # the local node
                code, body, rh = self.get(local, hdrs)
        self.send_response(code)
        for k in ("content-type", "eth-consensus-version"):
            if rh.get(k):
                self.send_header(k, rh.get(k))
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass
class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
S(("127.0.0.1", port), H).serve_forever()
PY
  echo $! >"$DIR/proxy.pid"
  echo "$conf" >"$DIR/proxy.conf"
  for _ in $(seq 20); do
    curl -s -m 3 -o /dev/null "http://127.0.0.1:$PROXY_PORT/eth/v1/node/version" && return
    sleep 0.5
  done
  log "the beacon proxy did not start (see $DIR/proxy.log)"; exit 1
}

key() { tr -d '\n' <"$DIR/key"; }

do_export() {
  [ -f "$DIR/key" ] || { (umask 077; echo "0x$(openssl rand -hex 32)" >"$DIR/key"); log "new test key in $DIR/key"; }
  proxy_up
  local first=()
  # The state file, not the directory: `follow` creates the directory (and its lock) before
  # anything can fail, and writes follow.json only once every dataset has opened.
  [ -e "$DIR/state/follow.json" ] || first=(--from "$FROM" --lc1-anchor "$ANCHOR")
  log "export ${DATASETS[*]} $FROM..=$TO into $DIR/export"
  local wrap=() codec=()
  [ -n "${BLOCKS1_CODEC:-}" ] && codec=(--blocks1-codec "$BLOCKS1_CODEC")
  # Under eatmydata the writes sit in the page cache: put them on disk however the run
  # ends (Ctrl-C, a failure), before a resume or `lc1` builds on them.
  [ "${NOSYNC:-1}" = 1 ] && { wrap=(eatmydata); trap sync EXIT; }
  ETH2SWARM_KEY=$(key) "${wrap[@]}" "$ETHSWARM" --rpc "$RPC" follow \
    --state "$DIR/state" --out "$DIR/export" \
    --datasets "$(IFS=,; echo "${DATASETS[*]}")" "${first[@]}" "${codec[@]}" --to "$TO" --end \
    --beacon "http://127.0.0.1:$PROXY_PORT" 2>&1 | tee -a "$DIR/export.log"
  log "export finished"
}

# The chain the node buys batches on: 1337 only on bee-factory.
chain_of() { curl -s -m 10 "$1/wallet" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("chainID"))' 2>/dev/null || echo none; }

# 0: usable and immutable on $BEE; 1: the node answered, and it is not (404, unusable,
# mutable); 2: no answer, or not one this can read.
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

buy_batch() { # dataset depth -> batch id, immutable, on bee-factory only
  local answer id chain
  # Asked again right before the purchase: an upload runs for hours before blocks1's.
  chain=$(chain_of "$BEE")
  [ "$chain" = 1337 ] || { log "$BEE reports chain $chain, not bee-factory's 1337: refusing to buy"; exit 1; }
  answer=$(curl -s -m 600 -X POST -H 'immutable: true' "$BEE/stamps/$AMOUNT/$2?label=bf-week-$1") ||
    { log "buying a batch for $1 failed: no answer from $BEE"; exit 1; }
  id=$(printf '%s' "$answer" | python3 -c 'import json,sys; print(json.load(sys.stdin)["batchID"])' 2>/dev/null) ||
    { log "buying a batch for $1 failed: $answer"; exit 1; }
  [ -n "$id" ] || { log "buying a batch for $1 failed: $answer"; exit 1; }
  for _ in $(seq 120); do batch_state "$id" && break; sleep 5; done
  batch_state "$id" || { log "batch $id for $1 never became usable"; exit 1; }
  echo "$id"
}

do_upload() {
  local chain; chain=$(chain_of "$BEE")
  [ "$chain" = 1337 ] || { log "$BEE reports chain $chain, not bee-factory's 1337: refusing to buy or upload"; exit 1; }
  local order=("${UPLOAD_ORDER[@]}")
  [ $# -gt 0 ] && order=("$@")
  for d in "${order[@]}"; do
    local ex="$DIR/export/$d" rec="$DIR/batch-$d" id="" fresh=()
    [ -d "$ex" ] || { log "no export for $d yet"; continue; }
    [ -f "$rec" ] && id=$(cat "$rec")
    local state=1
    if [ -n "$id" ]; then
      batch_state "$id" && state=0 || state=$?
      [ $state = 2 ] && { log "$BEE does not answer for batch $id of $d: try again later"; exit 1; }
    fi
    if [ $state != 0 ]; then
      local depth_var="DEPTH_$d"; local depth=${!depth_var}
      [ -n "$id" ] && log "batch $id of $d is gone (bee-factory restarted?): new batch, upload from the start"
      id=$(buy_batch "$d" "$depth") || exit 1
      echo "$id" >"$rec"; fresh=(--from-start)
      log "bought immutable batch $id (depth $depth, amount $AMOUNT) for $d on $BEE"
    fi
    # addr-upload's own record decides: until its first save, uploaded.json still names the
    # batch before this one, and a run that stopped there must start over with this one.
    # Only when that batch is gone: a live one means batch-$d was changed by hand.
    if [ ${#fresh[@]} = 0 ] && [ -e "$ex/uploaded.json" ]; then
      local recorded
      recorded=$(python3 -c 'import json,sys
b=json.load(open(sys.argv[1])).get("batch") or ""
print(b[2:] if b.startswith("0x") else b)' "$ex/uploaded.json") ||
        { log "cannot read $ex/uploaded.json"; exit 1; }
      if [ -n "$recorded" ] && [ "$recorded" != "${id#0x}" ]; then
        local rs=0; batch_state "$recorded" || rs=$?
        case $rs in
          1) log "$d was uploaded with batch $recorded, which is gone: from the start with $id"
             fresh=(--from-start) ;;
          0) log "$d was uploaded with live batch $recorded, $rec names $id: fix $rec"; exit 1 ;;
          *) log "$BEE does not answer for batch $recorded of $d: try again later"; exit 1 ;;
        esac
      fi
    fi
    log "upload $d with batch $id"
    # blocks1's capacity check fails: a period proofs file holds a zero entry for every slot
    # before the window's first block, so one all-zero chunk is listed about 1,200 times per
    # such period, and the check counts each listing (`stamps plan`: fullest bucket 1,279 of
    # 356,540 chunks). Bee stamps a chunk it already stamped with the batch into its old slot.
    local nocheck=()
    [ "$d" = blocks1 ] && nocheck=(--no-capacity-check)
    "$ETHSWARM" --bee "$BEE" addr-upload "$ex" --batch "$id" --concurrency "$CONCURRENCY" "${fresh[@]}" "${nocheck[@]}" \
      2>&1 | tee -a "$DIR/upload-$d.log"
    log "upload of $d finished"
  done
}

do_lc1() {
  proxy_up
  log "lc1 alone, live, into $DIR/export/lc1"
  # Not under eatmydata (NOSYNC is for the export): lc1 steps once a slot and runs for
  # days, and each step rewrites follow.json, the state all four datasets share.
  ETH2SWARM_KEY=$(key) "$ETHSWARM" --rpc "$RPC" follow --state "$DIR/state" \
    --out "$DIR/export" --datasets lc1 --beacon "http://127.0.0.1:$PROXY_PORT" 2>&1 |
    tee -a "$DIR/lc1-live.log"
}

do_check() {
  local owner
  owner=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["owner"])' "$DIR/state/follow.json")
  log "check: lc1, blocks1 and tx1 from $READ_BEE"
  "$ETHSWARM" --bee "$READ_BEE" explorer-check --owner "$owner" --anchor "$READ_ANCHOR" \
    --beacon "$BEACON" 2>&1 | tee -a "$DIR/check.log"
  log "check: addr1"
  "$ETHSWARM" --rpc "$RPC" --bee "$READ_BEE" addr-lookup 0x4838B106FCe9647Bdf1E7877BF73cE8B0BAD5f97 \
    --owner "$owner" --limit 3 --against-chain 2>&1 | tee -a "$DIR/check.log"
}

do_status() {
  for d in "${DATASETS[@]}"; do
    printf '%s: export %s, batch %s\n' "$d" "$(du -sh "$DIR/export/$d" 2>/dev/null | cut -f1)" "$(cat "$DIR/batch-$d" 2>/dev/null || echo none)"
  done
  "$ETHSWARM" --bee "$BEE" stamps 2>/dev/null || true
}

mkdir -p "$DIR"
case "${1:-}" in
  export) do_export ;;
  upload) shift; do_upload "$@" ;;
  lc1) do_lc1 ;;
  check) do_check ;;
  status) do_status ;;
  *) sed -n '2,/^# It is the existing/p' "$0" | sed '$d'; exit 2 ;;
esac
