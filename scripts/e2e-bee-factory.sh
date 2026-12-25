#!/usr/bin/env bash
# End-to-end test of the SOC block store against a running bee-factory stack.
#
#   bee-factory start --tag v2.8.3
#   scripts/e2e-bee-factory.sh
#
# Reads Ethereum mainnet blocks from the zbox node (override with ETH2SWARM_RPC), imports them
# via worker 1 (which holds the postage batch), then reads and verifies them through the queen
# (proves p2p retrieval), checks that bad inputs are rejected, exercises the address index
# (detection, slices, import with deferred merges and crash recovery, verification, and on a
# dev chain lookups checked against the chain), runs the explorer follower (`ethswarm
# follow`), and checks that the inspector
# (`ethswarm serve`) verifies a block too.
#
# Against the local Anvil chain instead (what the integration workflow does):
#   ETH2SWARM_RPC=http://localhost:8545 scripts/e2e-bee-factory.sh
#
# Bee API URLs default to bee-factory's ports; with the port patch
# (scripts/patch-bee-factory-ports.sh) pass the patched ones:
#   UPLOAD_BEE=http://localhost:1735 READ_BEE=http://localhost:1733 \
#     ETH2SWARM_RPC=http://localhost:8546 scripts/e2e-bee-factory.sh
set -euo pipefail
cd "$(dirname "$0")/.."

# SOC owner key: Anvil dev account #0 — a public Foundry test key, only for the dev stack.
KEY=0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80
OWNER=0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266
EPOCH_SIZE=${EPOCH_SIZE:-64}
EPOCHS=${EPOCHS:-4}
# Worker 1 holds the postage batch; reading through the queen proves p2p retrieval.
UPLOAD_BEE=${UPLOAD_BEE:-http://localhost:1635}
READ_BEE=${READ_BEE:-http://localhost:1633}
INSPECTOR_ADDR=${INSPECTOR_ADDR:-127.0.0.1:8099}

export ETH2SWARM_RPC=${ETH2SWARM_RPC:-http://zbox.tail2ab6c8.ts.net:8561}
export RUST_LOG=${RUST_LOG:-warn}
cargo build -q --locked
BIN=target/debug/ethswarm
LAST=$((EPOCH_SIZE * EPOCHS - 1))
# The address-index steps read blocks 0..=319 (five units), which must be finalized: the
# Anvil node finalizes 64 blocks behind its tip. They may lie beyond the imported range.
NEED=$((LAST > 383 ? LAST : 383))

# A freshly started Anvil chain may not have the blocks yet (1 block per second). A
# failed `tip` call is retried; output that has no numeric tip fails at once. This loop
# is the first RPC access, so the chain ID is taken from its last output, not from a
# separate, unretried call.
TIP=-1
for ((i = 0; i < 600; i++)); do
  if TIP_OUT=$($BIN tip 2>&1); then
    TIP=$(printf '%s\n' "$TIP_OUT" | awk '/Tip:/ {sub("#", "", $2); print $2}')
    [[ "$TIP" =~ ^[0-9]+$ ]] || { echo "FAIL: no chain tip in: $TIP_OUT"; exit 1; }
    [ "$TIP" -ge "$NEED" ] && break
  fi
  [ "$i" -eq 0 ] && echo "== waiting for block #$NEED (tip #$TIP)"
  sleep 1
done
[ "$TIP" -ge "$NEED" ] || { echo "FAIL: chain tip #$TIP never reached #$NEED"; exit 1; }
CHAIN_ID=$(printf '%s\n' "$TIP_OUT" | awk '/Chain ID:/ {print $3}')
[[ "$CHAIN_ID" =~ ^[0-9]+$ ]] || { echo "FAIL: no chain ID in: $TIP_OUT"; exit 1; }

# The script stamps uploads and buys batches on $UPLOAD_BEE: only bee-factory is exempt from
# the postage rule, and only a node whose GET /wallet reports chainID 1337 is bee-factory
# (.claude/agent/postage.md). A port says nothing: on the nuc the defaults are mainnet's.
UPLOAD_CHAIN=$(curl -sf "$UPLOAD_BEE/wallet" | python3 -c 'import json, sys; print(json.load(sys.stdin)["chainID"])') || UPLOAD_CHAIN="no answer"
[ "$UPLOAD_CHAIN" = 1337 ] || { echo "FAIL: $UPLOAD_BEE is not bee-factory (GET /wallet chainID: $UPLOAD_CHAIN); point UPLOAD_BEE at a bee-factory node"; exit 1; }

echo "== import $EPOCHS epochs × $EPOCH_SIZE blocks via $UPLOAD_BEE"
OUT=$($BIN --bee "$UPLOAD_BEE" import --key "$KEY" --epoch-size "$EPOCH_SIZE" --epochs "$EPOCHS")
echo "$OUT"
ANCHOR=$(echo "$OUT" | awk '/Trust anchor:/ {print $3}')

client() { $BIN --bee "$READ_BEE" "$@" --owner "$OWNER" --chain-id "$CHAIN_ID" --anchor "$ANCHOR"; }

echo "== verify blocks via $READ_BEE"
for n in 0 3 $((LAST / 2)) "$LAST"; do client get "$n"; done

echo "== verify every epoch via $READ_BEE"
for ((k = 0; k < EPOCHS; k++)); do client verify-epoch "$k"; done

expect_fail() {
  local what=$1; shift
  if "$@" >/dev/null 2>&1; then echo "FAIL: $what was accepted"; exit 1; fi
  echo "ok: $what rejected"
}

echo "== negative tests"
BAD=0x$(printf '11%.0s' {1..32})
expect_fail "wrong anchor" $BIN --bee "$READ_BEE" get 3 --owner "$OWNER" \
  --chain-id "$CHAIN_ID" --anchor "$BAD"
expect_fail "wrong owner" $BIN --bee "$READ_BEE" get 3 \
  --owner 0x70997970C51812dc3A010C7d01b50e0d17dc79C8 --chain-id "$CHAIN_ID" --anchor "$ANCHOR"
expect_fail "block outside accumulator" client get $((LAST + 1))

echo "== address appearances (docs/address-index.md, detection rules)"
# The first imported block with a transaction; with traces if the RPC serves trace_block
# (Anvil, Erigon, Reth; not geth). The block, receipts and traces are verified on the way.
TX_BLOCK=
TRACE_FLAG=()
for ((n = 0; n <= LAST; n++)); do
  TXS=$($BIN block "$n" | awk '/Txs:/ {print $2}')
  [[ "$TXS" =~ ^[0-9]+$ ]] || { echo "FAIL: no transaction count for block $n"; exit 1; }
  if [ "$TXS" -gt 0 ]; then TX_BLOCK=$n; break; fi
done
if [ -z "$TX_BLOCK" ]; then
  echo "skip: no transaction in blocks 0..$LAST"
else
  $BIN appearances "$TX_BLOCK" --traces >/dev/null 2>&1 && TRACE_FLAG=(--traces)
  APPS=$($BIN appearances "$TX_BLOCK" "${TRACE_FLAG[@]}") \
    || { echo "FAIL: appearances of block $TX_BLOCK"; exit 1; }
  echo "$APPS" | tail -1
  echo "$APPS" | grep -Eq '[[:space:]]from(\||$)' \
    || { echo "FAIL: block $TX_BLOCK has a transaction but no FROM appearance"; exit 1; }
  if [ ${#TRACE_FLAG[@]} -gt 0 ]; then
    echo "$APPS" | grep -q 'trace' \
      || { echo "FAIL: block $TX_BLOCK traced, but no TRACE appearance"; exit 1; }
  fi
  echo "ok: appearances of block $TX_BLOCK${TRACE_FLAG:+ (with traces)}"
fi

echo "== address-index slice (0, 0) built twice: identical buckets root"
slice_root() { $BIN addr-slice 0 0 "${TRACE_FLAG[@]}" | awk '/buckets root:/ {print $3}'; }
ROOT_A=$(slice_root) && ROOT_B=$(slice_root) || { echo "FAIL: addr-slice 0 0"; exit 1; }
[[ "$ROOT_A" =~ ^0x[0-9a-f]{64}$ ]] || { echo "FAIL: no buckets root from addr-slice: $ROOT_A"; exit 1; }
[ "$ROOT_A" = "$ROOT_B" ] || { echo "FAIL: addr-slice 0 0 gave $ROOT_A, then $ROOT_B"; exit 1; }
echo "ok: slice (0, 0) buckets root $ROOT_A"

echo "== address-index sizes (addr-stats) of the level-1 window at block 0"
STATS=$($BIN addr-stats --level 1 --at 0 "${TRACE_FLAG[@]}") || { echo "FAIL: addr-stats"; exit 1; }
ROWS=$(printf '%s\n' "$STATS" | grep -cE '^\| [01] \|' || true)
[ "$ROWS" = 2 ] || { echo "FAIL: addr-stats printed $ROWS level rows, expected 2:"; echo "$STATS"; exit 1; }
echo "ok: addr-stats"

echo "== address index: import, resume with deferred merges, verify via $READ_BEE"
# A fresh key per run: the origin and the heads are write-once SOCs, and a rerun against the
# same stack must not collide with an earlier run's.
ADDR_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
ADDR_STATE=$(mktemp -d)
addr_import() {
  $BIN --bee "$UPLOAD_BEE" addr-import --key "$ADDR_KEY" --state "$ADDR_STATE" \
    --defer-level 1 "${TRACE_FLAG[@]}" "$@"
}
addr_verify() {
  $BIN --bee "$READ_BEE" addr-verify --owner "$ADDR_OWNER" --chain-id "$CHAIN_ID" --units "$1"
}
OUT=$(addr_import --units 2 --init) || { echo "FAIL: addr-import (backfill)"; echo "$OUT"; exit 1; }
ADDR_OWNER=$(echo "$OUT" | awk '/^Address index of owner/ {print $5}')
[[ "$ADDR_OWNER" =~ ^0x[0-9a-fA-F]{40}$ ]] || { echo "FAIL: no owner in: $OUT"; exit 1; }
# Another first run under the same key, from an empty state directory, must be refused: it
# would write a second origin.
OTHER_STATE=$(mktemp -d)
if $BIN --bee "$UPLOAD_BEE" addr-import --key "$ADDR_KEY" --state "$OTHER_STATE" --init \
    --units 2 >/dev/null 2>&1; then
  echo "FAIL: a second --init under the same key was accepted"; exit 1
fi
rm -rf "$OTHER_STATE"
echo "ok: a second backfill under the same key is refused"
# Unit 4 completes slice (2, 0), which is deferred: head 4 lists it as pending.
addr_import --units 4 >/dev/null || { echo "FAIL: addr-import (resume to 4 units)"; exit 1; }
for u in 2 3 4; do
  OUT=$(addr_verify "$u") || { echo "FAIL: addr-verify --units $u"; echo "$OUT"; exit 1; }
  echo "$OUT" | tail -1
done
echo "$OUT" | grep -q 'pending \[(2, 0)\]' \
  || { echo "FAIL: head 4 does not list the deferred merge (2, 0)"; exit 1; }
# A client reading head 4 expands the pending merge; its result must match the chain.
$BIN --bee "$READ_BEE" addr-lookup "$OWNER" --owner "$ADDR_OWNER" --chain-id "$CHAIN_ID" \
  --units 4 --limit 0 --against-chain >/dev/null \
  || { echo "FAIL: addr-lookup against head 4 (pending (2, 0)) differs from the chain"; exit 1; }
echo "ok: a lookup through the pending merge's expansion matches the chain"
# Unit 5, with two crashes: one between saving head 5 and uploading it, one after the upload
# but before the state records it. Each next run must publish exactly the prepared head (the
# second one uploads an identical SOC again). Head 5 drops the built merge (2, 0).
for fp in before-head-upload after-head-upload; do
  if ETH2SWARM_ADDR_FAILPOINT=$fp addr_import --units 5 >/dev/null 2>&1; then
    echo "FAIL: failpoint $fp did not stop the run"; exit 1
  fi
done
addr_import --units 5 >/dev/null || { echo "FAIL: addr-import (resume to 5 units after crashes)"; exit 1; }
echo "ok: head 5 published after a crash before and one after its upload"
OUT=$(addr_verify 5) || { echo "FAIL: addr-verify --units 5"; echo "$OUT"; exit 1; }
echo "$OUT" | tail -1
PUBLISHED=$(echo "$OUT" | awk '/slice \(2, 0\)/ {print $NF}')
LOCAL=$($BIN addr-slice 2 0 "${TRACE_FLAG[@]}" | awk '/buckets root:/ {print $3}')
[ -n "$PUBLISHED" ] && [ "$PUBLISHED" = "$LOCAL" ] \
  || { echo "FAIL: published (2, 0) root '$PUBLISHED', local build '$LOCAL'"; exit 1; }
rm -rf "$ADDR_STATE"
echo "ok: address index published, resumed, merged and verified (slice (2, 0) root $LOCAL)"

echo "== address index from block 64: a backfill stopped and resumed, a deferred merge the start falls into"
LM_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
LM_STATE=$(mktemp -d)
lm_import() {
  $BIN --bee "$UPLOAD_BEE" addr-import --key "$LM_KEY" --state "$LM_STATE" \
    --defer-level 1 "${TRACE_FLAG[@]}" "$@"
}
lm_verify() {
  $BIN --bee "$READ_BEE" addr-verify --owner "$LM_OWNER" --chain-id "$CHAIN_ID" --units "$1"
}
# The backfill stops inside its first and only slice (written, not saved): the next run,
# without --from-block, must start the same backfill again from block 64, not another from
# genesis. It stops after that slice is saved, and the run after it publishes head 0 and the
# origin from the saved slice. Continuing after a slice is checked with an export below.
if ETH2SWARM_ADDR_FAILPOINT=backfill-slice-unsaved lm_import --init --from-block 64 --units 2 >/dev/null 2>&1; then
  echo "FAIL: failpoint backfill-slice-unsaved did not stop the backfill"; exit 1
fi
OUT=$(ETH2SWARM_ADDR_FAILPOINT=backfill-slice RUST_LOG=info lm_import --init --units 2 2>&1 | sed 's/\x1b\[[0-9;]*m//g') || true
echo "$OUT" | grep -q "resuming the unfinished backfill as it started.*first_block=64" \
  || { echo "FAIL: the backfill stopped in its first slice did not start again from block 64: $OUT"; exit 1; }
echo "$OUT" | grep -q "failpoint backfill-slice" \
  || { echo "FAIL: failpoint backfill-slice did not stop the backfill: $OUT"; exit 1; }
OUT=$(lm_import --init --units 2) || { echo "FAIL: resuming the stopped backfill"; echo "$OUT"; exit 1; }
LM_OWNER=$(echo "$OUT" | awk '/^Address index of owner/ {print $5}')
# Unit 4 defers (2, 0), which holds units 1..4 here and is built with no parent; unit 5's
# head drops it.
lm_import --units 4 >/dev/null || { echo "FAIL: late index to 4 units"; exit 1; }
for u in 2 3 4; do
  OUT=$(lm_verify "$u") || { echo "FAIL: addr-verify of the late index, --units $u"; echo "$OUT"; exit 1; }
  echo "$OUT" | tail -1 | grep -q "from block 64 " || { echo "FAIL: the late index does not start at block 64: $OUT"; exit 1; }
done
echo "$OUT" | grep -q 'pending \[(2, 0)\]' || { echo "FAIL: head 4 of the late index does not list (2, 0)"; exit 1; }
$BIN --bee "$READ_BEE" addr-lookup "$OWNER" --owner "$LM_OWNER" --chain-id "$CHAIN_ID" \
  --units 4 --limit 0 --against-chain >/dev/null \
  || { echo "FAIL: a lookup in the late index through the pending merge differs from the chain"; exit 1; }
lm_import --units 5 >/dev/null || { echo "FAIL: late index to 5 units"; exit 1; }
OUT=$(lm_verify 5) || { echo "FAIL: addr-verify of the late index, --units 5"; echo "$OUT"; exit 1; }
echo "$OUT" | tail -1
echo "$OUT" | grep -q 'pending \[\]' || { echo "FAIL: head 5 of the late index still lists a merge"; exit 1; }
$BIN --bee "$READ_BEE" addr-lookup "$OWNER" --owner "$LM_OWNER" --chain-id "$CHAIN_ID" \
  --units 5 --limit 0 --against-chain >/dev/null \
  || { echo "FAIL: a lookup in the late index through the merged (2, 0) differs from the chain"; exit 1; }
rm -rf "$LM_STATE"
echo "ok: the index from block 64 resumed its stopped backfill with its start, deferred and built (2, 0) from unit 1, and matches the chain"

echo "== address index exported to a directory (--out) without a Bee node, uploaded later (addr-upload)"
EXP_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
EXP_STATE=$(mktemp -d)
EXP_DIR=$(mktemp -d)/export
# No Bee node: the export must not need one (port 9 refuses connections).
# A sort buffer of four appearances: every slice is built from many runs on disk, merged in
# rounds, and must still match the in-memory build (slice (2, 0) below).
exp_import() {
  ETH2SWARM_ADDR_SORT_BUFFER_BYTES=180 $BIN --bee http://127.0.0.1:9 addr-import --key "$EXP_KEY" --state "$EXP_STATE" \
    --out "$EXP_DIR" --defer-level 1 "${TRACE_FLAG[@]}" "$@"
}
exp_upload() { $BIN --bee "$UPLOAD_BEE" addr-upload "$EXP_DIR" "$@"; }
OUT=$(exp_import --units 2 --init) || { echo "FAIL: addr-import --out (backfill)"; echo "$OUT"; exit 1; }
EXP_OWNER=$(echo "$OUT" | awk '/^Address index of owner/ {print $5}')
# Crashes around head 3 (in an export: before and after it is written to the log): the next
# run truncates the log to its state and writes the same records again.
for fp in before-head-upload after-head-upload; do
  if ETH2SWARM_ADDR_FAILPOINT=$fp exp_import --units 3 >/dev/null 2>&1; then
    echo "FAIL: failpoint $fp did not stop the export"; exit 1
  fi
done
exp_import --units 4 >/dev/null || { echo "FAIL: addr-import --out (resume to 4 units)"; exit 1; }
# An exported index cannot continue as an uploaded one.
if OUT=$($BIN --bee "$UPLOAD_BEE" addr-import --key "$EXP_KEY" --state "$EXP_STATE" --units 4 \
  "${TRACE_FLAG[@]}" 2>&1); then
  echo "FAIL: an exported index continued without --out"; exit 1
fi
echo "$OUT" | grep -q "exported to a directory" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
OUT=$(exp_upload) || { echo "FAIL: addr-upload"; echo "$OUT"; exit 1; }
echo "$OUT"
for u in 2 3 4; do
  OUT=$($BIN --bee "$READ_BEE" addr-verify --owner "$EXP_OWNER" --chain-id "$CHAIN_ID" --units "$u") \
    || { echo "FAIL: addr-verify of the uploaded export, --units $u"; echo "$OUT"; exit 1; }
done
# Nothing new: a second upload resumes at the end and sends nothing.
exp_upload | grep -q ": 0 files, 0 chunks of large files, 0 SOCs, 0 heads" || { echo "FAIL: a repeated upload sent records again"; exit 1; }
# Another batch does not resume what the first one stamped.
if OUT=$(exp_upload --batch 0x$(printf '01%.0s' {1..32}) 2>&1); then
  echo "FAIL: an upload with another batch resumed the progress of the first"; exit 1
fi
echo "$OUT" | grep -q -- "--from-start" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
# --from-start sends everything again (identical records, the origin check passes on our own
# origin).
OUT=$(exp_upload --from-start) || { echo "FAIL: addr-upload --from-start"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q ", 4 heads" || { echo "FAIL: --from-start did not send every head again: $OUT"; exit 1; }
# `stamps` names the batch the export was uploaded with; `stamps plan` reads the export and
# the node's real /chainstate (bee-factory's chain runs 1 s blocks).
EXP_BATCH=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["batch"])' "$EXP_DIR/uploaded.json")
OUT=$($BIN --bee "$UPLOAD_BEE" stamps --export "$EXP_DIR") || { echo "FAIL: stamps"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -A1 "^${EXP_BATCH}" | grep -q "used by the export $EXP_DIR" \
  || { echo "FAIL: stamps does not name $EXP_BATCH for the export: $OUT"; exit 1; }
OUT=$($BIN --bee "$UPLOAD_BEE" stamps plan "$EXP_DIR" --days 2 --block-secs 1 --label e2e) \
  || { echo "FAIL: stamps plan"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q "one batch for everything, depth 1[7-9]" && echo "$OUT" | grep -q "immutable: true" \
  || { echo "FAIL: stamps plan priced no batch: $OUT"; exit 1; }
echo "ok: stamps names the export's batch; stamps plan sizes and prices one"
# Another key's export cannot be uploaded over this index: a second export under the same key
# from genesis with another start is refused at its origin.
DUP_STATE=$(mktemp -d); DUP_DIR=$(mktemp -d)/export
$BIN --bee http://127.0.0.1:9 addr-import --key "$EXP_KEY" --state "$DUP_STATE" --out "$DUP_DIR" \
  --init --from-block 64 --units 3 "${TRACE_FLAG[@]}" >/dev/null || { echo "FAIL: second export"; exit 1; }
if OUT=$($BIN --bee "$UPLOAD_BEE" addr-upload "$DUP_DIR" 2>&1); then
  echo "FAIL: an export under a key with another published index was uploaded"; exit 1
fi
echo "$OUT" | grep -q "already published an index" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
rm -rf "$DUP_STATE" "$(dirname "$DUP_DIR")"
# More units, uploaded incrementally; the merged slice (2, 0) is the one built directly.
exp_import --units 5 >/dev/null || { echo "FAIL: addr-import --out (5 units)"; exit 1; }
OUT=$(exp_upload) || { echo "FAIL: addr-upload (incremental)"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q ", 1 heads" || { echo "FAIL: the incremental upload did not send exactly head 5: $OUT"; exit 1; }
OUT=$($BIN --bee "$READ_BEE" addr-verify --owner "$EXP_OWNER" --chain-id "$CHAIN_ID" --units 5) \
  || { echo "FAIL: addr-verify of the uploaded export, --units 5"; echo "$OUT"; exit 1; }
EXPORTED=$(echo "$OUT" | awk '/slice \(2, 0\)/ {print $NF}')
[ "$EXPORTED" = "$LOCAL" ] || { echo "FAIL: exported (2, 0) root '$EXPORTED', local build '$LOCAL'"; exit 1; }
rm -rf "$EXP_STATE" "$(dirname "$EXP_DIR")"
# One directory for state, export and sort runs works too (a new export there is fresh).
ONE_DIR=$(mktemp -d)
ETH2SWARM_ADDR_SORT_BUFFER_BYTES=180 $BIN --bee http://127.0.0.1:9 addr-import \
  --key 0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n') --state "$ONE_DIR" --out "$ONE_DIR" \
  --init --units 2 "${TRACE_FLAG[@]}" >/dev/null \
  || { echo "FAIL: an export into its own state directory"; exit 1; }
rm -rf "$ONE_DIR"
echo "ok: an index exported without a Bee node, through two crashes, uploads, resumes its upload and verifies (slice (2, 0) root $EXPORTED)"

echo "== an exported backfill stopped after each slice continues there and writes the same log"
# 5 units (all the script waits to be final): a backfill of two slices, (2, 0) and (0, 4).
# The same key exports them once without a stop, and once stopped inside the first slice
# (before any progress is saved: the export starts over from 0), after each slice, and with
# the records of a slice cut off mid-way: the logs must be byte for byte the same.
BF_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
BF_ROOT=$(mktemp -d)
bf_import() {
  $BIN --bee http://127.0.0.1:9 addr-import --key "$BF_KEY" --state "$BF_ROOT/$1-state" \
    --out "$BF_ROOT/$1-out" --units 5 "${TRACE_FLAG[@]}" "${@:2}"
}
bf_import whole --init >/dev/null || { echo "FAIL: backfill export without a stop"; exit 1; }
if ETH2SWARM_ADDR_FAILPOINT=backfill-slice-unsaved bf_import stopped --init >/dev/null 2>&1; then
  echo "FAIL: failpoint backfill-slice-unsaved did not stop the exported backfill"; exit 1
fi
bf_log() { RUST_LOG=info bf_import stopped "$@" 2>&1 | sed 's/\x1b\[[0-9;]*m//g'; }
OUT=$(ETH2SWARM_ADDR_FAILPOINT=backfill-slice bf_log --init) || true
echo "$OUT" | grep -q "resuming the unfinished backfill as it started" \
  || { echo "FAIL: the backfill stopped in its first slice did not start over: $OUT"; exit 1; }
echo "$OUT" | grep -q "truncating the export to the importer's state.* to=0" \
  || { echo "FAIL: the backfill stopped in its first slice kept its records: $OUT"; exit 1; }
echo "$OUT" | grep -q "failpoint backfill-slice" \
  || { echo "FAIL: failpoint backfill-slice did not stop the exported backfill: $OUT"; exit 1; }
# What a stop in the middle of (0, 4) leaves: records after the last saved slice.
head -c 1500 /dev/urandom >> "$BF_ROOT/stopped-out/addr1.log"
OUT=$(ETH2SWARM_ADDR_FAILPOINT=backfill-slice bf_log) || true
echo "$OUT" | grep -q "failpoint backfill-slice" \
  || { echo "FAIL: failpoint backfill-slice did not stop the resumed backfill: $OUT"; exit 1; }
echo "$OUT" | grep -q "truncating the export" \
  || { echo "FAIL: the resumed backfill kept records after its last saved slice: $OUT"; exit 1; }
echo "$OUT" | grep -q "continuing the backfill after its last finished slice.*done=1" \
  || { echo "FAIL: the resumed backfill did not continue after its first slice: $OUT"; exit 1; }
OUT=$(bf_log) || { echo "FAIL: finishing the stopped backfill"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q "continuing the backfill.*done=2" \
  || { echo "FAIL: the backfill did not continue after its second slice: $OUT"; exit 1; }
cmp "$BF_ROOT/whole-out/addr1.log" "$BF_ROOT/stopped-out/addr1.log" \
  || { echo "FAIL: the resumed backfill's export differs from the one never stopped"; exit 1; }
rm -rf "$BF_ROOT"
echo "ok: the exported backfill started over from inside its first slice, continued after each finished slice and wrote the same log"

echo "== a backfill slice stopped after a checkpoint continues from it and writes the same log"
# A checkpoint after every block, a tiny sort buffer (runs on disk on both sides of it), and
# a stop right after the first checkpoint of slice (2, 0): the next run continues that slice
# from its checkpoint, and the log matches one written without a stop.
CP_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
CP_ROOT=$(mktemp -d)
cp_import() {
  ETH2SWARM_ADDR_SORT_BUFFER_BYTES=180 $BIN --bee http://127.0.0.1:9 addr-import --key "$CP_KEY" \
    --state "$CP_ROOT/$1-state" --out "$CP_ROOT/$1-out" --units 5 "${TRACE_FLAG[@]}" "${@:2}"
}
cp_import whole --init >/dev/null || { echo "FAIL: backfill export without checkpoints"; exit 1; }
cp_log() {
  ETH2SWARM_ADDR_CHECKPOINT_EVERY_BLOCK=1 RUST_LOG=info cp_import stopped "$@" 2>&1 \
    | sed 's/\x1b\[[0-9;]*m//g'
}
# (Here-strings, not `echo | grep -q`: grep's early exit is a SIGPIPE under pipefail.)
OUT=$(ETH2SWARM_ADDR_FAILPOINT=slice-checkpoint cp_log --init) || true
grep -q "failpoint slice-checkpoint" <<<"$OUT" \
  || { echo "FAIL: failpoint slice-checkpoint did not stop the backfill: $OUT"; exit 1; }
[ -f "$CP_ROOT/stopped-state/addr-import-slice.json" ] \
  || { echo "FAIL: the stopped backfill left no slice checkpoint"; exit 1; }
# The block the stop's checkpoint continues from (the failpoint fires at the first one that
# holds a run, not necessarily after block 0).
CP_NEXT=$(sed -n 's/.*slice checkpoint.*next_block=\([0-9]*\).*/\1/p' <<<"$OUT" | tail -1)
[ -n "$CP_NEXT" ] || { echo "FAIL: the stopped backfill logged no slice checkpoint: $OUT"; exit 1; }
OUT=$(cp_log) || { echo "FAIL: finishing the backfill from its checkpoint"; echo "$OUT"; exit 1; }
grep -q "continuing the slice from its checkpoint.*next_block=$CP_NEXT .*runs=[1-9]" <<<"$OUT" \
  || { echo "FAIL: the backfill did not continue slice (2, 0) from its checkpoint at block $CP_NEXT: $OUT"; exit 1; }
[ ! -e "$CP_ROOT/stopped-state/addr-import-slice.json" ] \
  || { echo "FAIL: a finished backfill left its slice checkpoint"; exit 1; }
cmp "$CP_ROOT/whole-out/addr1.log" "$CP_ROOT/stopped-out/addr1.log" \
  || { echo "FAIL: the backfill continued from a checkpoint differs from the one never stopped"; exit 1; }
# A checkpoint whose runs are gone is dropped: the slice is fetched from its start instead,
# and the kept directory goes.
cp_lost() {
  ETH2SWARM_ADDR_CHECKPOINT_EVERY_BLOCK=1 RUST_LOG=info cp_import lost "$@" 2>&1 \
    | sed 's/\x1b\[[0-9;]*m//g'
}
OUT=$(ETH2SWARM_ADDR_FAILPOINT=slice-checkpoint cp_lost --init) || true
grep -q "failpoint slice-checkpoint" <<<"$OUT" \
  || { echo "FAIL: failpoint slice-checkpoint did not stop the second backfill: $OUT"; exit 1; }
# The directory the checkpoint names, in the sort directory (the file is pretty-printed JSON,
# one field per line). The failpoint fires only at a checkpoint that lists a run: run-0.
CP_FILE="$CP_ROOT/lost-state/addr-import-slice.json"
[ -f "$CP_FILE" ] || { echo "FAIL: the second backfill left no slice checkpoint"; exit 1; }
CP_NAME=$(sed -n 's/^ *"dir": "\(slice-[0-9-]*\)",\{0,1\}$/\1/p' "$CP_FILE" || true)
CP_DIR="$CP_ROOT/lost-state/ethswarm-sort/$CP_NAME"
[ -n "$CP_NAME" ] && [ -d "$CP_DIR" ] && grep -q '"run-0"' "$CP_FILE" \
  || { echo "FAIL: the first checkpoint names no kept directory with run-0 ('$CP_NAME')"; exit 1; }
rm -f "$CP_DIR/run-0"
OUT=$(cp_lost) || { echo "FAIL: a backfill whose checkpoint lost its runs"; echo "$OUT"; exit 1; }
grep -q "fetching slice (2, 0) from its start, not from the checkpoint" <<<"$OUT" \
  || { echo "FAIL: a checkpoint that lost its runs was not dropped: $OUT"; exit 1; }
[ ! -e "$CP_DIR" ] \
  || { echo "FAIL: the dropped checkpoint's directory was left behind"; exit 1; }
cmp "$CP_ROOT/whole-out/addr1.log" "$CP_ROOT/lost-out/addr1.log" \
  || { echo "FAIL: the backfill that dropped its checkpoint differs from the one never stopped"; exit 1; }
rm -rf "$CP_ROOT"
echo "ok: the backfill continued slice (2, 0) from its checkpoint, dropped one that lost its runs, and wrote the same log both times"

if [ "$CHAIN_ID" = 1337 ] || [ "$CHAIN_ID" = 31337 ]; then
  echo "== address index with traffic: devnet-activity, import, lookups checked against the chain"
  # Public Foundry dev keys #0 (sender) and #2 (EIP-7702 authority), dev chains only.
  AUTH_KEY=0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a
  AUTHORITY=0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC
  BUSY=0x$(od -An -tx1 -N20 /dev/urandom | tr -d ' \n')
  # Start right after a unit boundary, so that the activity (about seven blocks at one block
  # per second) stays inside one unit: the import then ends with that unit, and the wait for
  # its finality is at most about two units.
  for ((i = 0; i < 120; i++)); do
    T=$($BIN tip 2>/dev/null | awk '/Tip:/ {sub("#", "", $2); print $2}') || true
    [[ "$T" =~ ^[0-9]+$ ]] && [ $((T % 64)) -le 40 ] && break
    sleep 1
  done
  # 1,400 transfers: the busy address's spill file has two pages (a page holds 1,363 entries
  # of 3 bytes), so it can be streamed and read page by page below.
  ACT=$($BIN devnet-activity --key "$KEY" --authority-key "$AUTH_KEY" --busy "$BUSY" \
    --transfers 1400) || { echo "FAIL: devnet-activity"; exit 1; }
  echo "$ACT"
  EMITTER=$(echo "$ACT" | awk '{for (i = 1; i < NF; i++) if ($i == "emitter") print $(i + 1)}' | tr -d ,)
  echo "$ACT" | grep -q 'authority 0x' || { echo "FAIL: the chain did not take the EIP-7702 transaction"; exit 1; }
  FAILED=$(echo "$ACT" | awk '{for (i = 1; i < NF; i++) if ($i == "failed" && $(i + 1) == "creation") print $(i + 2)}')
  [[ "$FAILED" =~ ^0x[0-9a-fA-F]{40}$ ]] || { echo "FAIL: no failed creation in: $ACT"; exit 1; }
  ACT_RANGE=$(echo "$ACT" | awk '{print $4}' | tr -d :)
  ACT_FIRST=${ACT_RANGE%%..=*}
  ACT_LAST=${ACT_RANGE##*..=}
  [[ "$ACT_FIRST" =~ ^[0-9]+$ && "$ACT_LAST" =~ ^[0-9]+$ ]] || { echo "FAIL: no block range in: $ACT"; exit 1; }
  # Import up to the end of the smallest aligned slice that holds all of the activity, so that
  # one slice holds every entry of the busy address and it spills deterministically.
  U1=$((ACT_FIRST / 64)); U2=$((ACT_LAST / 64)); L=0
  while [ $((U1 >> L)) -ne $((U2 >> L)) ]; do L=$((L + 1)); done
  ACT_UNITS=$((((U2 >> L) + 1) << L))
  # Anvil finalizes 64 blocks behind its tip.
  WANT=$((ACT_UNITS * 64 - 1 + 64))
  for ((i = 0; i < 900; i++)); do
    T=$($BIN tip 2>/dev/null | awk '/Tip:/ {sub("#", "", $2); print $2}') || true
    [[ "$T" =~ ^[0-9]+$ ]] && [ "$T" -ge "$WANT" ] && break
    sleep 1
  done
  [ "${T:-0}" -ge "$WANT" ] || { echo "FAIL: tip never reached #$WANT"; exit 1; }
  ACT_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
  ACT_STATE=$(mktemp -d)
  # The backfill covers the whole dev chain from genesis; its blocks are nearly empty, so
  # even large slices are quick to build here (--max-level 16, every level), only slower on an
  # old stack. Every spill file is streamed: uploaded chunk by chunk as it is
  # written, as a busy address of a top-level slice is.
  OUT=$(ETH2SWARM_ADDR_STREAM_FILE_BYTES=1 $BIN --bee "$UPLOAD_BEE" addr-import --key "$ACT_KEY" --state "$ACT_STATE" --init \
    --units "$ACT_UNITS" --max-level 16 "${TRACE_FLAG[@]}") \
    || { echo "FAIL: addr-import $ACT_UNITS units"; exit 1; }
  ACT_OWNER=$(echo "$OUT" | awk '/^Address index of owner/ {print $5}')
  OUT=$($BIN --bee "$READ_BEE" addr-verify --owner "$ACT_OWNER" --chain-id "$CHAIN_ID" \
    --units "$ACT_UNITS") || { echo "FAIL: addr-verify"; echo "$OUT"; exit 1; }
  echo "$OUT" | tail -1
  lookup() {
    $BIN --bee "$READ_BEE" addr-lookup "$1" --owner "$ACT_OWNER" --chain-id "$CHAIN_ID" \
      --units "$ACT_UNITS" --limit 0 "${@:2}"
  }
  count() { awk '/appearances in the index/ {print $2}'; }
  # Checked against the chain from the activity's first unit on: re-detecting the whole chain
  # would grow with its age (the authority key has appearances from earlier runs too).
  for A in "$BUSY" "$EMITTER" "$AUTHORITY" "$FAILED" 0x9999999999999999999999999999999999999999; do
    OUT=$(lookup "$A" --since "$U1" --against-chain) \
      || { echo "FAIL: addr-lookup $A"; echo "$OUT"; exit 1; }
    echo "$OUT" | head -1
    case "$A" in
      "$BUSY") N=$(echo "$OUT" | count); BUSY_OUT=$OUT ;;
      "$AUTHORITY")
        NEWEST=$($BIN --bee "$READ_BEE" addr-lookup "$A" --owner "$ACT_OWNER" \
          --chain-id "$CHAIN_ID" --units "$ACT_UNITS" --since "$U1" --limit 1)
        echo "$NEWEST" | head -1 | grep -qw auth \
          || { echo "FAIL: the authority's newest entry has no AUTH role: $NEWEST"; exit 1; } ;;
      "$FAILED")
        # A reverted top-level creation: its target is TO, and with traces also TRACE.
        ENTRY=$($BIN --bee "$READ_BEE" addr-lookup "$A" --owner "$ACT_OWNER" \
          --chain-id "$CHAIN_ID" --units "$ACT_UNITS" --since "$U1" --limit 1)
        ENTRY=$(echo "$ENTRY" | head -1)
        echo "$ENTRY" | grep -qw to \
          || { echo "FAIL: the failed creation's target has no TO role: $ENTRY"; exit 1; }
        if [ ${#TRACE_FLAG[@]} -gt 0 ]; then
          echo "$ENTRY" | grep -qw trace \
            || { echo "FAIL: the failed creation's target has no TRACE role: $ENTRY"; exit 1; }
        fi ;;
    esac
  done
  [ "${N:-0}" -ge 1400 ] || { echo "FAIL: busy address has ${N:-0} appearances, expected >= 1400"; exit 1; }
  BUSY_FILES=$(echo "$BUSY_OUT" | head -1 | awk '{for (i = 1; i < NF; i++) if ($(i + 1) == "files") print $i}')
  [ "${BUSY_FILES:-0}" -ge 1 ] || { echo "FAIL: the busy address did not spill: $BUSY_OUT"; exit 1; }
  # The full lookup of the (fresh) busy address finds exactly what the incremental one did.
  FULL=$(lookup "$BUSY" | count)
  [ "$FULL" = "$N" ] || { echo "FAIL: the full lookup found $FULL entries, --since $U1 found $N"; exit 1; }
  # Read page by page through the chunk tree, as a spill file above the whole-file limit is
  # (a test limit of one page): the same entries, matching the chain; and the whole index
  # verifies that way too.
  OUT=$(ETH2SWARM_ADDR_WHOLE_FILE_BYTES=4096 lookup "$BUSY" --since "$U1" --against-chain) \
    || { echo "FAIL: addr-lookup of the busy address page by page"; echo "$OUT"; exit 1; }
  PAGED=$(echo "$OUT" | count)
  [ "$PAGED" = "$N" ] || { echo "FAIL: page by page the busy address has $PAGED entries, not $N"; exit 1; }
  ETH2SWARM_ADDR_WHOLE_FILE_BYTES=4096 $BIN --bee "$READ_BEE" addr-verify --owner "$ACT_OWNER" \
    --chain-id "$CHAIN_ID" --units "$ACT_UNITS" >/dev/null \
    || { echo "FAIL: addr-verify reading spill files page by page"; exit 1; }
  # The sender has appearances before and after unit U1: the incremental lookup must read
  # fewer slices than the full one and match the chain from U1 on.
  slices_read() { awk '/appearances in the index/ {for (i = 1; i < NF; i++) if ($(i + 1) == "slices,") print $i}'; }
  FULL_SLICES=$(lookup "$OWNER" | slices_read)
  OUT=$(lookup "$OWNER" --since "$U1" --against-chain) \
    || { echo "FAIL: incremental lookup of the sender"; echo "$OUT"; exit 1; }
  SINCE_SLICES=$(echo "$OUT" | slices_read)
  if [ "${FULL_SLICES:-0}" -gt 1 ] && [ "${SINCE_SLICES:-0}" -ge "$FULL_SLICES" ]; then
    echo "FAIL: --since $U1 read $SINCE_SLICES slices, the full lookup $FULL_SLICES"; exit 1
  fi
  # Head discovery (no --units): the newest head of this index is the one for ACT_UNITS.
  FOUND_UNITS=$($BIN --bee "$READ_BEE" addr-lookup "$BUSY" --owner "$ACT_OWNER" \
    --chain-id "$CHAIN_ID" --limit 0 2>/dev/null | sed -n 's/.*(\([0-9]*\) units.*/\1/p')
  [ "$FOUND_UNITS" = "$ACT_UNITS" ] \
    || { echo "FAIL: head discovery found $FOUND_UNITS units, the index has $ACT_UNITS"; exit 1; }
  rm -rf "$ACT_STATE"
  echo "ok: busy address ($N appearances, $BUSY_FILES spill file), emitter, authority, a failed creation's target and an unrelated address match the chain since unit $U1; the full lookup agrees; the sender's incremental lookup reads $SINCE_SLICES of $FULL_SLICES slices; head discovery finds $ACT_UNITS units"

  echo "== address index from a later block (--from-block): import, verify, lookups checked against the chain"
  # Start one unit into the newest slice of the cover (at most unit U1) that is longer than one
  # unit, so that the index's start falls inside it: that slice then holds its units from the
  # start on. Without such a slice the start is unit U1 itself.
  # The cover of ACT_UNITS units is one slice per set bit (a dev chain is shorter than one
  # top-level slice of 2^16 units).
  [ "$ACT_UNITS" -lt 65536 ] || { echo "FAIL: dev chain of $ACT_UNITS units, longer than expected"; exit 1; }
  S=$U1; START=0
  for ((LV = 15; LV >= 0; LV--)); do
    [ $(((ACT_UNITS >> LV) & 1)) = 1 ] || continue
    if [ "$LV" -ge 1 ] && [ "$START" -lt "$U1" ]; then S=$((START + 1)); fi
    START=$((START + (1 << LV)))
  done
  LATE_FROM=$((S * 64 + 10))
  LATE_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
  LATE_STATE=$(mktemp -d)
  LATE_DIR=$(mktemp -d)/export
  # Exported and uploaded later: this index has spill files, streamed into the log as their
  # chunks (records of kind CHUNK), so they take that path too.
  OUT=$(ETH2SWARM_ADDR_SORT_BUFFER_BYTES=180 ETH2SWARM_ADDR_STREAM_FILE_BYTES=1 $BIN --bee http://127.0.0.1:9 addr-import --key "$LATE_KEY" --state "$LATE_STATE" --init \
    --from-block "$LATE_FROM" --units "$ACT_UNITS" --max-level 16 --out "$LATE_DIR" "${TRACE_FLAG[@]}") \
    || { echo "FAIL: addr-import --from-block $LATE_FROM --out"; exit 1; }
  LATE_OWNER=$(echo "$OUT" | awk '/^Address index of owner/ {print $5}')
  OUT=$($BIN --bee "$UPLOAD_BEE" addr-upload "$LATE_DIR") || { echo "FAIL: addr-upload of the late index"; echo "$OUT"; exit 1; }
  echo "$OUT"
  echo "$OUT" | grep -q " 0 chunks of large files" && { echo "FAIL: the late index exported no streamed spill file: $OUT"; exit 1; }
  OUT=$($BIN --bee "$READ_BEE" addr-verify --owner "$LATE_OWNER" --chain-id "$CHAIN_ID" \
    --units "$ACT_UNITS") || { echo "FAIL: addr-verify of the late index"; echo "$OUT"; exit 1; }
  echo "$OUT" | tail -1
  echo "$OUT" | tail -1 | grep -q "from block $((S * 64)) " \
    || { echo "FAIL: the late index does not start at block $((S * 64)): $OUT"; exit 1; }
  late_lookup() {
    $BIN --bee "$READ_BEE" addr-lookup "$1" --owner "$LATE_OWNER" --chain-id "$CHAIN_ID" \
      --units "$ACT_UNITS" --limit 0 "${@:2}"
  }
  # Without --since: the whole late index, checked against the chain from its start. The
  # sender has appearances before the start, which the late index must not hold.
  for A in "$BUSY" "$OWNER"; do
    OUT=$(late_lookup "$A" --against-chain) \
      || { echo "FAIL: addr-lookup $A in the late index"; echo "$OUT"; exit 1; }
    echo "$OUT" | grep -q "The index starts at block $((S * 64))" \
      || { echo "FAIL: the lookup does not report the late start: $OUT"; exit 1; }
  done
  LATE_N=$(late_lookup "$BUSY" | count)
  [ "$LATE_N" = "$N" ] || { echo "FAIL: the late index has $LATE_N busy entries, the full one $N"; exit 1; }
  LATE_SENDER=$(late_lookup "$OWNER" | count)
  SINCE_SENDER=$(lookup "$OWNER" --since "$S" | count)
  [ "$LATE_SENDER" = "$SINCE_SENDER" ] \
    || { echo "FAIL: the late index has $LATE_SENDER sender entries, the full one $SINCE_SENDER since unit $S"; exit 1; }
  # The start is fixed: a later run cannot move it.
  if OUT=$($BIN --bee "$UPLOAD_BEE" addr-import --key "$LATE_KEY" --state "$LATE_STATE" \
    --out "$LATE_DIR" --from-block 0 --units "$ACT_UNITS" "${TRACE_FLAG[@]}" 2>&1); then
    echo "FAIL: addr-import moved the start of an existing index"; exit 1
  fi
  echo "$OUT" | grep -q "cannot move it" \
    || { echo "FAIL: moving the start failed for another reason: $OUT"; exit 1; }
  rm -rf "$LATE_STATE" "$(dirname "$LATE_DIR")"
  echo "ok: the index from block $((S * 64)) verifies, holds the busy address's $N entries and the sender's $LATE_SENDER since its start, matches the chain from there, and keeps its start"
fi

echo "== explorer follower (ethswarm follow): addr1 equals addr-import's, through stops, restarts and streaming"
# Blocks 64..=191 (units 1 and 2). The follower's addr1 export must be the export addr-import
# writes unit by unit (`--init --from-block 64 --units 2`, then `--units 3`), byte for byte:
# straight through, and after a stop on either side of sending its records (written ahead in
# follow.json), restarted with the same command line.
FW_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
FW_ROOT=$(mktemp -d)
fw() {
  $BIN --bee http://127.0.0.1:9 follow --key "$FW_KEY" --state "$FW_ROOT/$1-state" \
    --out "$FW_ROOT/$1-out" --datasets addr1 --to 191 "${TRACE_FLAG[@]}" "${@:2}"
}
for u in 2 3; do
  $BIN --bee http://127.0.0.1:9 addr-import --key "$FW_KEY" --state "$FW_ROOT/ai-state" \
    --out "$FW_ROOT/ai-out" "${TRACE_FLAG[@]}" --units "$u" \
    $([ "$u" = 2 ] && echo --init --from-block 64) >/dev/null \
    || { echo "FAIL: addr-import --out to $u units (the follower's reference)"; exit 1; }
done
fw_same() {
  for f in addr1.log committed addr1-export.json; do
    cmp -s "$FW_ROOT/ai-out/$f" "$FW_ROOT/$1-out/addr1/$f" \
      || { echo "FAIL: the follower's addr1 export ($1) differs from addr-import's in $f"; exit 1; }
  done
}
OUT=$(fw straight --from 64) || { echo "FAIL: follow --out"; echo "$OUT"; exit 1; }
fw_same straight
for fp in before-records after-records; do
  if ETH2SWARM_FOLLOW_FAILPOINT=$fp fw stopped --from 64 >/dev/null 2>&1; then
    echo "FAIL: failpoint $fp did not stop the follower"; exit 1
  fi
done
fw stopped --from 64 >/dev/null || { echo "FAIL: follow, restarted with the same --from"; exit 1; }
fw_same stopped
# Without --from it continues too; another --from would start another window: refused.
fw stopped >/dev/null || { echo "FAIL: follow, restarted without --from"; exit 1; }
if OUT=$(fw stopped --from 128 2>&1); then
  echo "FAIL: a follower state accepted another --from"; exit 1
fi
echo "$OUT" | grep -q "window from block 64" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
fw_same stopped
echo "ok: the follower's addr1 export equals addr-import's, straight and through two stops"
# Streamed to Bee with bee-factory's batch (the fill check passes its small buckets), then
# read back through the queen: the index verifies from block 64.
FW_STATE=$(mktemp -d)
OUT=$($BIN --bee "$UPLOAD_BEE" follow --key "$FW_KEY" --state "$FW_STATE" --datasets addr1 \
  --from 64 --to 191 "${TRACE_FLAG[@]}") || { echo "FAIL: follow to $UPLOAD_BEE"; echo "$OUT"; exit 1; }
FW_OWNER=$(echo "$OUT" | awk '/^Follower of owner/ {print $4}')
OUT=$($BIN --bee "$READ_BEE" addr-verify --owner "$FW_OWNER" --chain-id "$CHAIN_ID" --units 3) \
  || { echo "FAIL: addr-verify of the followed index"; echo "$OUT"; exit 1; }
echo "$OUT" | tail -1 | grep -q "from block 64 " || { echo "FAIL: the followed index does not start at block 64: $OUT"; exit 1; }
rm -rf "$FW_ROOT" "$FW_STATE"
echo "ok: the follower streamed addr1 to Bee, and the index verifies through $READ_BEE"

echo "== explorer follower: tx1 from inside a unit, beside addr1, and its origin guards"
# tx1 from block 64 and from block 84, inside unit 1: the lead-in fetches blocks 64..=83
# itself, so the two exports are equal. Then tx1 and addr1 in one window: each export equals
# the one its dataset writes alone. Exports only, no Bee node.
TX_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
TX_ROOT=$(mktemp -d)
tx() {
  $BIN --bee http://127.0.0.1:9 follow --key "$TX_KEY" --state "$TX_ROOT/$1-state" \
    --out "$TX_ROOT/$1-out" --to 191 "${@:2}"
}
tx_same() {
  for f in "$TX_ROOT/$1-out/$3"/*; do
    cmp -s "$f" "$TX_ROOT/$2-out/$3/$(basename "$f")" \
      || { echo "FAIL: the $3 export of $2 differs from $1's in $(basename "$f")"; exit 1; }
  done
}
OUT=$(tx unit --datasets tx1 --from 64 2>&1) || { echo "FAIL: follow tx1 from 64"; echo "$OUT"; exit 1; }
OUT=$(tx inside --datasets tx1 --from 84 2>&1) || { echo "FAIL: follow tx1 from 84"; echo "$OUT"; exit 1; }
tx_same unit inside tx1
OUT=$(tx both --datasets tx1,addr1 --from 64 "${TRACE_FLAG[@]}" 2>&1) \
  || { echo "FAIL: follow tx1,addr1"; echo "$OUT"; exit 1; }
tx_same unit both tx1
OUT=$(tx addr --datasets addr1 --from 64 "${TRACE_FLAG[@]}" 2>&1) \
  || { echo "FAIL: follow addr1 (tx1's neighbour)"; echo "$OUT"; exit 1; }
tx_same addr both addr1
echo "ok: tx1 from inside a unit equals tx1 from its start, and tx1 beside addr1 equals each alone"
# Streamed to Bee, then two refusals under the same key: a new tx1 index on Bee (its origin
# is there), and the upload of a tx1 export of another window (another origin).
OUT=$($BIN --bee "$UPLOAD_BEE" follow --key "$TX_KEY" --state "$TX_ROOT/bee-state" --datasets tx1 \
  --from 64 --to 191 2>&1) || { echo "FAIL: follow tx1 to $UPLOAD_BEE"; echo "$OUT"; exit 1; }
if OUT=$($BIN --bee "$UPLOAD_BEE" follow --key "$TX_KEY" --state "$TX_ROOT/bee2-state" \
  --datasets tx1 --from 128 --to 191 2>&1); then
  echo "FAIL: a second tx1 index under the same key was started on Bee"; exit 1
fi
echo "$OUT" | grep -q "already published a tx1 index" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
OUT=$(tx other --datasets tx1 --from 128 2>&1) || { echo "FAIL: follow tx1 from 128"; echo "$OUT"; exit 1; }
if OUT=$($BIN --bee "$UPLOAD_BEE" addr-upload "$TX_ROOT/other-out/tx1" 2>&1); then
  echo "FAIL: addr-upload sent a tx1 export with another origin"; exit 1
fi
echo "$OUT" | grep -q "with another origin" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
rm -rf "$TX_ROOT"
echo "ok: tx1 streamed to Bee; a second tx1 index and another window's tx1 export under its key are refused"

echo "== postage batches by lifetime: lower slices go to the batch that expires soonest after them"
# Two lower batches on the upload node: one at the minimum validity (about 17,500 s on
# bee-factory) and a long one. A dev chain is short, so --slot-secs 78 stretches a unit to
# 4,992 s. With no grace period, the backfill of 4 units writes (2, 0), which lives 4 more
# units (19,968 s: the long batch); units 5 and 6 write (0, 4) and (1, 2), which live 1 and
# 2 units (the short one); heads and the origin go to the permanent batch.
buy_batch() {
  # Immutable by name, never by Bee's default (.claude/agent/postage.md: a purchase command
  # names the immutable flag).
  curl -sf -X POST -H 'immutable: true' "$UPLOAD_BEE/stamps/$1/17" \
    | python3 -c 'import json, sys; print("0x" + json.load(sys.stdin)["batchID"])'
}
batch_info() {
  # Bee does not know a batch until its purchase is confirmed: "False 0" until then.
  curl -sf "$UPLOAD_BEE/stamps/${1#0x}" 2>/dev/null \
    | python3 -c 'import json, sys; d = json.load(sys.stdin); print(d["usable"], d["batchTTL"])' 2>/dev/null \
    || echo "False 0"
}
PERM=0x$(curl -sf "$UPLOAD_BEE/stamps" \
  | python3 -c 'import json, sys; print(next(s["batchID"] for s in json.load(sys.stdin)["stamps"] if s["usable"]))')
SHORT=$(buy_batch 420000000) || { echo "FAIL: buying a short batch"; exit 1; }
LONG=$(buy_batch 5000000000) || { echo "FAIL: buying a long batch"; exit 1; }
USABLE=""
for i in $(seq 1 60); do
  if [ "$(batch_info "$SHORT" | cut -d' ' -f1)" = True ] && [ "$(batch_info "$LONG" | cut -d' ' -f1)" = True ]; then
    USABLE=1; break
  fi
  sleep 2
done
[ -n "$USABLE" ] || { echo "FAIL: the bought batches $SHORT and $LONG are not usable after 120 s"; exit 1; }
read -r _ SHORT_TTL <<<"$(batch_info "$SHORT")"
read -r _ LONG_TTL <<<"$(batch_info "$LONG")"
[ "$SHORT_TTL" -gt 9984 ] && [ "$SHORT_TTL" -lt 19968 ] && [ "$LONG_TTL" -gt 19968 ] \
  || { echo "FAIL: batch TTLs $SHORT_TTL and $LONG_TTL do not bracket the slices' 9,984 and 19,968 s"; exit 1; }
LT_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
LT_STATE=$(mktemp -d)
lt_import() {
  $BIN --bee "$UPLOAD_BEE" addr-import --key "$LT_KEY" --state "$LT_STATE" --batch "$PERM" \
    --lower-batch "$SHORT" --lower-batch "$LONG" --grace-days 0 --slot-secs 78 "${TRACE_FLAG[@]}" "$@"
}
# The batches a JSON file records under "batches", lower-case, sorted, as one line.
recorded() {
  python3 -c 'import json, sys; print(" ".join(sorted(b.lower() for b in json.load(open(sys.argv[1])).get("batches", []))))' "$1"
}
EXPECT_BATCHES=$(printf '%s\n' "$PERM" "$SHORT" "$LONG" | tr 'A-F' 'a-f' | sort | tr '\n' ' ' | sed 's/ $//')
# "<batch>: <count>" per batch the run stamped, sorted, as one line.
stamped() {
  awk -v p="$PERM" -v s="$SHORT" -v l="$LONG" '$1 == "batch" {
      b = tolower($2); sub(":", "", b)
      n = (b == tolower(p)) ? "permanent" : (b == tolower(s)) ? "short" : (b == tolower(l)) ? "long" : b
      print n "=" $3 }
    /went to the permanent batch/ { print "fell_back=" $1 }' | sort | tr '\n' ' '
}
OUT=$(lt_import --init --units 4) || { echo "FAIL: addr-import with lower batches"; echo "$OUT"; exit 1; }
LT_OWNER=$(echo "$OUT" | awk '/^Address index of owner/ {print $5}')
GOT=$(echo "$OUT" | stamped)
[ "$GOT" = "long=1 permanent=2 " ] \
  || { echo "FAIL: the backfill stamped '$GOT', expected (2, 0) long, head 0 and the origin permanent"; echo "$OUT"; exit 1; }
OUT=$(lt_import --units 6) || { echo "FAIL: addr-import 6 units with lower batches"; echo "$OUT"; exit 1; }
GOT=$(echo "$OUT" | stamped)
[ "$GOT" = "permanent=2 short=2 " ] \
  || { echo "FAIL: units 5 and 6 stamped '$GOT', expected two short-lived slices and two heads"; echo "$OUT"; exit 1; }
$BIN --bee "$READ_BEE" addr-verify --owner "$LT_OWNER" --chain-id "$CHAIN_ID" --units 6 >/dev/null \
  || { echo "FAIL: addr-verify of the index stamped by lifetime"; exit 1; }
# The state records every batch the index was stamped with (.claude/agent/postage.md, rule 3),
# and `stamps --state` names them.
GOT=$(recorded "$LT_STATE/addr-import.json")
[ "$GOT" = "$EXPECT_BATCHES" ] \
  || { echo "FAIL: the state records the batches '$GOT', expected '$EXPECT_BATCHES'"; exit 1; }
OUT=$($BIN --bee "$UPLOAD_BEE" stamps --state "$LT_STATE") || { echo "FAIL: stamps --state"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -A1 "^${SHORT}" | grep -q "used by the index state $LT_STATE" \
  || { echo "FAIL: stamps --state does not name the lower batch $SHORT: $OUT"; exit 1; }
# The same through an export: the log carries each record's lifetime, addr-upload chooses.
LT_EXP_STATE=$(mktemp -d)
LT_EXP=$(mktemp -d)/export
LT_EXP_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
for u in "--init --units 4" "--units 6"; do
  # shellcheck disable=SC2086
  $BIN --bee http://127.0.0.1:9 addr-import --key "$LT_EXP_KEY" --state "$LT_EXP_STATE" \
    --out "$LT_EXP" $u "${TRACE_FLAG[@]}" >/dev/null \
    || { echo "FAIL: addr-import --out ($u) for the lifetime upload"; exit 1; }
done
OUT=$($BIN --bee "$UPLOAD_BEE" addr-upload "$LT_EXP" --batch "$PERM" --lower-batch "$SHORT" \
  --lower-batch "$LONG" --grace-days 0 --slot-secs 78) \
  || { echo "FAIL: addr-upload with lower batches"; echo "$OUT"; exit 1; }
GOT=$(echo "$OUT" | stamped)
case "$GOT" in
  "long="[1-9]*" permanent=4 short="[1-9]*" ") ;;
  *) echo "FAIL: the export's upload stamped '$GOT', expected (2, 0) long, units 5 and 6 short, four heads permanent"; echo "$OUT"; exit 1 ;;
esac
GOT=$(recorded "$LT_EXP/uploaded.json")
[ "$GOT" = "$EXPECT_BATCHES" ] \
  || { echo "FAIL: uploaded.json records the batches '$GOT', expected '$EXPECT_BATCHES'"; exit 1; }
rm -rf "$LT_STATE" "$LT_EXP_STATE" "$(dirname "$LT_EXP")"
echo "ok: lower slices stamped by lifetime (short batch TTL ${SHORT_TTL} s, long ${LONG_TTL} s), directly and through an export; heads and the origin on the permanent batch; every batch recorded"

echo "== inspector (ethswarm serve) verifies a block via $READ_BEE"
# INSPECTOR_ADDR is an IP:port (a socket address, not a host name). Refuse a port that
# is already taken: the checks would otherwise talk to whatever holds it.
if curl -s -o /dev/null "http://$INSPECTOR_ADDR/"; then
  echo "FAIL: something already listens on $INSPECTOR_ADDR; set INSPECTOR_ADDR to a free IP:port"
  exit 1
fi
SERVE_LOG=$(mktemp)
$BIN serve --listen "$INSPECTOR_ADDR" --node "read=$READ_BEE" >"$SERVE_LOG" 2>&1 &
SERVE_PID=$!
trap 'kill "$SERVE_PID" 2>/dev/null || true; rm -f "$SERVE_LOG"' EXIT
serve_fail() { echo "FAIL: $1"; echo "-- ethswarm serve output:"; cat "$SERVE_LOG"; exit 1; }
for ((i = 0; i < 50; i++)); do
  curl -sf "http://$INSPECTOR_ADDR/api/config" >/dev/null && break
  kill -0 "$SERVE_PID" 2>/dev/null || serve_fail "ethswarm serve exited"
  sleep 0.2
done
curl -sf "http://$INSPECTOR_ADDR/api/config" >/dev/null || serve_fail "inspector not ready on $INSPECTOR_ADDR"
BLOCK=$((LAST / 2))
RESULT=$(curl -s "http://$INSPECTOR_ADDR/api/block?node=read&owner=$OWNER&chain=$CHAIN_ID&anchor=$ANCHOR&n=$BLOCK") \
  || serve_fail "inspector request for block $BLOCK failed"
VERIFIED=$(printf '%s' "$RESULT" | python3 -c 'import json, sys; print(json.load(sys.stdin).get("verified"))')
[ "$VERIFIED" = True ] || { echo "FAIL: inspector did not verify block $BLOCK: $RESULT"; exit 1; }
echo "ok: inspector verified block $BLOCK"
FOREIGN=$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: evil.example' "http://$INSPECTOR_ADDR/api/config")
[ "$FOREIGN" = 403 ] || { echo "FAIL: inspector answered a foreign Host header with $FOREIGN"; exit 1; }
echo "ok: inspector rejected a foreign Host header"
if [ -n "${ACT_OWNER:-}" ]; then
  # The Address index tab's lookup finds what addr-lookup found for the busy address, and
  # the newest head by probing.
  RESULT=$(curl -s "http://$INSPECTOR_ADDR/api/addr/lookup?node=read&owner=$ACT_OWNER&chain=$CHAIN_ID&address=$BUSY") \
    || serve_fail "inspector address lookup failed"
  GOT=$(printf '%s' "$RESULT" | python3 -c 'import json, sys; d = json.load(sys.stdin); print(d.get("error") or "%s %s" % (d["lookup"]["count"], d["index"]["head"]["units"]))')
  [ "$GOT" = "$N $ACT_UNITS" ] || { echo "FAIL: inspector address lookup gave '$GOT', expected '$N $ACT_UNITS'"; exit 1; }
  echo "ok: inspector's address-index lookup found the busy address's $N entries at head $ACT_UNITS"
  # The slice, bucket and spill views along the busy address's path: the one slice that
  # holds all its entries, its bucket, its record and the spill file.
  jget() { python3 -c "import json, sys; d = json.load(sys.stdin); e = d.get('error'); print('ERROR ' + e if e else $1)"; }
  api() { curl -s "http://$INSPECTOR_ADDR/api/addr/$1?node=read&owner=$ACT_OWNER&chain=$CHAIN_ID&units=$ACT_UNITS&address=$BUSY&$2"; }
  REF=""
  for S in $(printf '%s' "$RESULT" | jget "' '.join('%d:%d' % tuple(s) for s in d['index']['slices'])"); do
    SL=${S%:*} SI=${S#*:}
    K=$(api slice "level=$SL&index=$SI" | jget "d['addressBucket']")
    REC=$(api bucket "level=$SL&index=$SI&k=$K" \
      | jget "' '.join(str(r.get('spillRef')) + ' ' + str(r['entries']) for r in (d['pagedRecords'] if d['bucket']['paged'] else d['bucket']['records']) if r['match'])")
    case "$REC" in ERROR*) echo "FAIL: inspector bucket $K of slice ($SL, $SI): $REC"; exit 1 ;; esac
    [ -n "$REC" ] || continue
    read -r REF CNT <<<"$REC"
    break
  done
  [ "${CNT:-}" = "$N" ] && [ "${REF#0x}" != "$REF" ] \
    || { echo "FAIL: the busy address's record in bucket $K of slice ($SL, $SI): '$REC'"; exit 1; }
  GOT=$(api spill "level=$SL&index=$SI&ref=$REF&count=$CNT&limit=3" | jget "'%s %s %s' % (d['count'], d['shown'], d['entries'][0]['block'] >= d['entries'][-1]['block'])")
  [ "$GOT" = "$N 3 True" ] || { echo "FAIL: inspector spill view gave '$GOT', expected '$N 3 True'"; exit 1; }
  echo "ok: inspector's slice ($SL, $SI), bucket $K and spill views lead to the busy address's $N entries, newest first"
  # Example addresses: the dev accounts, counted from the buckets alone. Account #0 ($OWNER)
  # sent the traffic: its count is what the full lookup at the same head finds.
  EX=$(curl -s "http://$INSPECTOR_ADDR/api/addr/examples?node=read&owner=$ACT_OWNER&chain=$CHAIN_ID" \
    | python3 -c 'import json, sys; d = json.load(sys.stdin); print(d.get("error") or "%s %s" % (d["examples"][0]["address"].lower(), d["examples"][0]["entries"]))')
  WANT_EX=$(lookup "$OWNER" | count)
  [ "$EX" = "$(echo "$OWNER" | tr 'A-F' 'a-f') $WANT_EX" ] \
    || { echo "FAIL: inspector examples gave '$EX' for dev account #0, the lookup finds $WANT_EX"; exit 1; }
  echo "ok: inspector's example addresses count $WANT_EX entries for dev account #0, as the lookup does"
fi
if [ -n "${LM_OWNER:-}" ]; then
  # Head probing across several updates (the index from block 64: updates 0-3, 5 units):
  # stepping up, a miss, bisecting; the second lookup starts from the head the first found.
  for want in "5 3 from update 0" "5 3 from update 3"; do
    GOT=$(curl -s "http://$INSPECTOR_ADDR/api/addr/lookup?node=read&owner=$LM_OWNER&chain=$CHAIN_ID" \
      | python3 -c 'import json, re, sys; d = json.load(sys.stdin)["index"]; print(d["head"]["units"], d["headUpdate"], re.search(r"from update \d+", d["headFound"]).group(0))')
    [ "$GOT" = "$want" ] || { echo "FAIL: inspector head probing gave '$GOT', expected '$want'"; exit 1; }
  done
  echo "ok: inspector's head probing found update 3 of the index from block 64, then again from its cache"
fi

echo "== state1: a flat-cut base of the dev chain, built, uploaded through four stops, and read back"
# bee-factory cannot hold the mainnet cut (docs/state1.md, *Testing the mainnet cut*): this
# publishes the flat cut of Anvil's whole account trie at the tip and proves every account.
case "$CHAIN_ID" in
1337 | 31337)
  ST=$(mktemp -d)
  rpc() {
    curl -s -X POST -H 'content-type: application/json' \
      --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":$2}" "$ETH2SWARM_RPC"
  }
  bn() { rpc eth_blockNumber '[]' | python3 -c 'import json, sys; print(int(json.load(sys.stdin)["result"], 16))'; }
  # 150 funded accounts more, so the one bucket does not fit a record and splits into node
  # records: several groups, and a walk below a split on every read.
  for i in $(seq 1 150); do
    R=$(rpc anvil_setBalance "[\"0x$(printf '%040x' $((0x5a000 + i)))\", \"0x$(printf '%x' $((i * 1000)))\"]")
    echo "$R" | grep -q '"error"' && { echo "FAIL: anvil_setBalance: $R"; exit 1; }
  done
  FUNDED=$(bn)
  for ((i = 0; i < 30; i++)); do [ "$(bn)" -gt $((FUNDED + 1)) ] && break; sleep 1; done
  [ "$(bn)" -gt $((FUNDED + 1)) ] || { echo "FAIL: no block mined after the funding (tip $FUNDED)"; exit 1; }
  S=$(bn)
  # Every account Anvil holds now (anvil_dumpState: gzipped JSON, or plain in older Anvils).
  # Those created after the block come back empty and are left out; the build proves the
  # rest whole.
  accounts() {
    rpc anvil_dumpState '[]' | python3 -c '
import gzip, json, sys
raw = bytes.fromhex(json.load(sys.stdin)["result"][2:])
try:
    raw = gzip.decompress(raw)
except OSError:
    pass
for a in json.loads(raw)["accounts"]:
    print(a)'
  }
  accounts >"$ST/addresses"
  [ -s "$ST/addresses" ] || { echo "FAIL: anvil_dumpState listed no account"; exit 1; }
  read -r S_HASH S_ROOT < <(rpc eth_getBlockByNumber "[\"$(printf '0x%x' "$S")\", false]" \
    | python3 -c 'import json, sys; b = json.load(sys.stdin)["result"]; print(b["hash"], b["stateRoot"])')
  OUT=$($BIN state1-dump-dev --addresses "$ST/addresses" --block "$S" --out "$ST/dump.bin") \
    || { echo "FAIL: state1-dump-dev"; echo "$OUT"; exit 1; }
  N_ACCOUNTS=$(echo "$OUT" | awk '/^dumped/ {print $2}')
  OUT=$($BIN state1-build --dump "$ST/dump.bin" --out "$ST/base" --chain-id "$CHAIN_ID" \
    --block "$S" --block-hash "$S_HASH" --state-root "$S_ROOT" --flat) \
    || { echo "FAIL: state1-build of block $S"; echo "$OUT"; exit 1; }
  echo "$OUT"
  N_RECORDS=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["records"])' "$ST/base/build.json")
  # Groups of 2: at least three groups, so a stop falls inside buckets.bin with records left.
  [ "$N_RECORDS" -gt 4 ] || { echo "FAIL: $N_RECORDS records: the bucket did not split, no stop falls inside buckets.bin"; exit 1; }
  # A base built for another hash is refused before anything is sent.
  WRONG=$(mktemp -d)
  $BIN state1-build --dump "$ST/dump.bin" --out "$WRONG" --chain-id "$CHAIN_ID" --block "$S" \
    --block-hash 0x$(printf '11%.0s' {1..32}) --state-root "$S_ROOT" --flat >/dev/null \
    || { echo "FAIL: state1-build with another hash"; exit 1; }
  ST_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
  if OUT=$($BIN --bee "$UPLOAD_BEE" state1-upload "$WRONG" --key "$ST_KEY" 2>&1); then
    echo "FAIL: a base built for another block hash was uploaded"; exit 1
  fi
  echo "$OUT" | grep -q "the base was built for" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
  [ ! -e "$WRONG/upload.json" ] || { echo "FAIL: the refused upload saved a state"; exit 1; }
  rm -rf "$WRONG"
  # A stop at each phase. The run that stops in the check also finds its first record
  # missing (ETH2SWARM_STATE1_MISS), and sends it again.
  up() { ETH2SWARM_STATE1_GROUP=2 $BIN --bee "$UPLOAD_BEE" state1-upload "$ST/base" --key "$ST_KEY" "$@"; }
  for fp in stored-group head checked-group origin; do
    miss=0; [ "$fp" = checked-group ] && miss=1
    if OUT=$(ETH2SWARM_STATE1_MISS=$miss ETH2SWARM_STATE1_FAILPOINT=$fp up 2>&1); then
      echo "FAIL: failpoint $fp did not stop the upload: $OUT"; exit 1
    fi
    echo "$OUT" | grep -q "failpoint $fp" || { echo "FAIL: the upload stopped elsewhere than $fp: $OUT"; exit 1; }
    [ "$miss" = 0 ] || echo "$OUT" | grep -q "not found, sending it again" \
      || { echo "FAIL: a record missing at its fetch-back was not sent again: $OUT"; exit 1; }
  done
  OUT=$(up) || { echo "FAIL: resuming state1-upload"; echo "$OUT"; exit 1; }
  echo "$OUT"
  ST_OWNER=$(echo "$OUT" | awk '/uploaded under owner/ {print $9}')
  # The counts an uninterrupted upload ends with: every staged record once, all fetched back.
  echo "$OUT" | grep -q ": $((N_RECORDS + 2)) records, $((N_RECORDS + 1)) fetched back" \
    || { echo "FAIL: the resumed upload's counts, expected $((N_RECORDS + 2)) records: $OUT"; exit 1; }
  OUT=$(up 2>&1) || { echo "FAIL: a finished upload run again"; echo "$OUT"; exit 1; }
  echo "$OUT" | grep -q "already uploaded" || { echo "FAIL: a finished upload did not say so: $OUT"; exit 1; }
  # Another base under the same key is refused before anything is sent: its origin would
  # take the same SOC address.
  S2=$(bn)
  accounts >"$ST/addresses2"
  $BIN state1-dump-dev --addresses "$ST/addresses2" --block "$S2" --out "$ST/dump2.bin" >/dev/null \
    || { echo "FAIL: state1-dump-dev of block $S2"; exit 1; }
  read -r S2_HASH S2_ROOT < <(rpc eth_getBlockByNumber "[\"$(printf '0x%x' "$S2")\", false]" \
    | python3 -c 'import json, sys; b = json.load(sys.stdin)["result"]; print(b["hash"], b["stateRoot"])')
  $BIN state1-build --dump "$ST/dump2.bin" --out "$ST/base2" --chain-id "$CHAIN_ID" --block "$S2" \
    --block-hash "$S2_HASH" --state-root "$S2_ROOT" --flat >/dev/null \
    || { echo "FAIL: state1-build of block $S2"; exit 1; }
  if OUT=$($BIN --bee "$UPLOAD_BEE" state1-upload "$ST/base2" --key "$ST_KEY" 2>&1); then
    echo "FAIL: a second state1 base was uploaded under the same key"; exit 1
  fi
  echo "$OUT" | grep -q "already published a state1 base" || { echo "FAIL: unexpected refusal: $OUT"; exit 1; }
  # Every account of the dump, read through the queen against the header's state root, and
  # one that is not there proved absent.
  n=0
  while read -r A; do
    GOT=$($BIN --bee "$READ_BEE" state-get account "$A" --owner "$ST_OWNER" --chain-id "$CHAIN_ID") \
      || { echo "FAIL: state-get account $A"; echo "$GOT"; exit 1; }
    BAL=$(echo "$GOT" | awk '/^account/ {print $6}')
    WANT=$(rpc eth_getBalance "[\"$A\", \"$(printf '0x%x' "$S")\"]" | python3 -c 'import json, sys; print(int(json.load(sys.stdin)["result"], 16))')
    if echo "$GOT" | grep -q "absent (proved)"; then
      [ "$WANT" = 0 ] || { echo "FAIL: $A proved absent, its balance at $S is $WANT"; exit 1; }
    else
      [ "$BAL" = "$WANT" ] || { echo "FAIL: $A has balance $BAL in state1, $WANT at block $S"; exit 1; }
      n=$((n + 1))
    fi
  done <"$ST/addresses"
  [ "$n" = "$N_ACCOUNTS" ] || { echo "FAIL: $n accounts read, the dump has $N_ACCOUNTS"; exit 1; }
  GOT=$($BIN --bee "$READ_BEE" state-get account 0x$(printf '5a%.0s' {1..20}) --owner "$ST_OWNER" --chain-id "$CHAIN_ID") \
    || { echo "FAIL: state-get of an absent account"; echo "$GOT"; exit 1; }
  echo "$GOT" | grep -q "absent (proved)" || { echo "FAIL: an unknown account was not proved absent: $GOT"; exit 1; }
  # Changed records, each copy of the base under a key of its own, over which a read must
  # be refused (issue 52, part 7): one child reference in the bucket's root node, so the records
  # rebuild another root; and a head that names another block than the origin.
  tampered() { # <name> <staged file> <python that changes the file at sys.argv[1]>
    local T K OUT
    T=$(mktemp -d)
    cp -r "$ST/base/." "$T/"
    rm -f "$T/upload.json" "$T/upload.lock"
    python3 -c "$3" "$T/$2" || { echo "FAIL: changing $2 for $1"; rm -rf "$T"; exit 1; }
    K=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
    OUT=$($BIN --bee "$UPLOAD_BEE" state1-upload "$T" --key "$K" 2>&1) \
      || { echo "FAIL: uploading the base with $1"; echo "$OUT"; rm -rf "$T"; exit 1; }
    TAMPERED_OWNER=$(echo "$OUT" | awk '/uploaded under owner/ {print $9}')
    [ -n "$TAMPERED_OWNER" ] || { echo "FAIL: no owner in the upload's output: $OUT"; rm -rf "$T"; exit 1; }
    rm -rf "$T"
  }
  refused() { # <name> <what the refusal says>
    local A OUT
    A=$(head -n 1 "$ST/addresses")
    if OUT=$($BIN --bee "$READ_BEE" state-get account "$A" --owner "$TAMPERED_OWNER" --chain-id "$CHAIN_ID" 2>&1); then
      echo "FAIL: a read over $1 was accepted: $OUT"; exit 1
    fi
    echo "$OUT" | grep -q "$2" || { echo "FAIL: a read over $1 failed elsewhere than expected: $OUT"; exit 1; }
  }
  tampered "a changed root node" buckets.bin '
import sys
b = bytearray(open(sys.argv[1], "rb").read())
i = 0
while i < len(b):
    n, p = int.from_bytes(b[i + 32:i + 34], "big"), i + 34
    # The bucket record (kind 25) in the split form: the root node (its u16 length at byte
    # 10, the node from byte 12), a branch: a long RLP list, 0xf8 or 0xf9 and one or two
    # length bytes. Its first hashed child (0xa0 and 32 bytes) gets one bit flipped.
    if b[p + 4] == 25 and b[p + 9] == 1:
        end = p + 12 + int.from_bytes(b[p + 10:p + 12], "big")
        if b[p + 12] not in (0xf8, 0xf9):
            sys.exit("the root node is not a branch")
        j = b.index(0xa0, p + 13 + b[p + 12] - 0xf7, end)
        b[j + 1] ^= 1
        open(sys.argv[1], "wb").write(b)
        sys.exit(0)
    i = p + n
sys.exit("no split bucket record")'
  refused "a changed root node" "rebuild root"
  tampered "a head of another block" head.bin '
import sys
b = bytearray(open(sys.argv[1], "rb").read())
# The head record after its identifier and length: the block (u64 from byte 5) one higher.
b[34 + 5:34 + 13] = (int.from_bytes(b[34 + 5:34 + 13], "big") + 1).to_bytes(8, "big")
open(sys.argv[1], "wb").write(b)'
  refused "a head of another block" "head of block"
  rm -rf "$ST"
  echo "ok: state1's flat cut of block $S ($N_ACCOUNTS accounts) uploaded through stops at every phase, every account read back against the state root, a changed root node and a head of another block refused"
  ;;
*) echo "skip: state1's end-to-end test needs a dev chain (chain $CHAIN_ID)" ;;
esac

echo "== site-publish: a manifest built on the client, served by Bee by reference and by feed"
# docs/wasp.md, "Publishing a site": the chunks and the manifest go through POST /chunks and the
# feed update through POST /soc; Bee's /bzz must read the manifest as its own (index document,
# Content-Type) and resolve the feed to the site. A fresh key and site per run.
SITE=$(mktemp -d)
mkdir -p "$SITE/v/1"
printf '<html>site %s</html>' "$(od -An -tx1 -N8 /dev/urandom | tr -d ' \n')" > "$SITE/index.html"
head -c 9000 /dev/urandom > "$SITE/v/1/m.wasm"
: > "$SITE/.e2s-explorer-build"
SITE_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
site_publish() { ETH2SWARM_KEY=$SITE_KEY $BIN --bee "$UPLOAD_BEE" site-publish "$SITE" --feed-topic e2e-site "$@"; }
DRY=$(site_publish --dry-run) || { echo "FAIL: site-publish --dry-run"; echo "$DRY"; exit 1; }
OUT=$(site_publish --batch "$PERM") || { echo "FAIL: site-publish"; echo "$OUT"; exit 1; }
SITE_REF=$(echo "$OUT" | awk '/^site / {print $2}' | sed 's/^0x//')
SITE_FEED=$(echo "$OUT" | awk '/^feed manifest / {print $3}' | tr -d ':' | sed 's/^0x//')
[ -n "$SITE_REF" ] && [ -n "$SITE_FEED" ] || { echo "FAIL: no references in: $OUT"; exit 1; }
echo "$OUT" | grep -q "update 0 written" || { echo "FAIL: the first run wrote no update 0: $OUT"; exit 1; }
[ "$(echo "$DRY" | awk '/^site / {print $2}' | sed 's/^0x//')" = "$SITE_REF" ] \
  && [ "$(echo "$DRY" | awk '/^feed manifest / {print $3}' | sed 's/^0x//')" = "$SITE_FEED" ] \
  || { echo "FAIL: --dry-run gives other references: $DRY / $OUT"; exit 1; }
# Read through the queen: p2p retrieval, and the feed lookup may need a moment.
bzz_ok() { # <path> <expected file>
  local i
  for i in $(seq 1 30); do
    if curl -sf -m 20 -o "$SITE.got" -D "$SITE.hdr" "$READ_BEE/bzz/$1" && cmp -s "$SITE.got" "$2"; then return 0; fi
    sleep 2
  done
  echo "FAIL: $READ_BEE/bzz/$1 does not serve $2"; exit 1
}
bzz_ok "$SITE_REF/" "$SITE/index.html"
grep -qi '^content-type: text/html' "$SITE.hdr" || { echo "FAIL: the index document's type: $(cat "$SITE.hdr")"; exit 1; }
bzz_ok "$SITE_REF/v/1/m.wasm" "$SITE/v/1/m.wasm"
grep -qi '^content-type: application/wasm' "$SITE.hdr" || { echo "FAIL: the wasm module's type: $(cat "$SITE.hdr")"; exit 1; }
bzz_ok "$SITE_FEED/" "$SITE/index.html"
bzz_ok "$SITE_FEED/v/1/m.wasm" "$SITE/v/1/m.wasm"
if curl -sf -m 20 -o /dev/null "$READ_BEE/bzz/$SITE_REF/.e2s-explorer-build"; then
  echo "FAIL: the marker file was published"; exit 1
fi
# A rerun is a resume: no second update.
OUT=$(site_publish --batch "$PERM") || { echo "FAIL: site-publish again"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q "update 0 already names the site" || { echo "FAIL: the rerun wrote an update: $OUT"; exit 1; }
rm -rf "$SITE" "$SITE.got" "$SITE.hdr"
echo "ok: site-publish's manifest read by Bee (index document, types, a nested path) and its feed resolved by Bee; a rerun writes no update"

echo "== catalog: the feed that says where the datasets are, checked, published, read through $READ_BEE"
# docs/catalog-feed.md, "The software": the address index from block 64 above (ended at block 319) listed.
CAT=$(mktemp -d)
CAT_KEY=0x$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
cat_list() { # <last block> <first block>
  cat > "$CAT/list.json" <<JSON
{"movedTo": null, "datasets": [{"dataset": "addr1", "chain": $CHAIN_ID, "owner": "$LM_OWNER", "status": "ended",
  "first": $2, "last": $1, "kinds": [4, 5, 6], "batches": ["${PERM#0x}"]}]}
JSON
}
cat_publish() {
  ETH2SWARM_KEY=$CAT_KEY $BIN --bee "$UPLOAD_BEE" catalog publish "$CAT/list.json" --state "$CAT/state" \
    --batch "$PERM" --check-bee "$READ_BEE" --confirm-wait 120 "$@"
}
cat_list 319 0
expect_fail "a catalog entry with another first block" cat_publish --first
cat_list 383 64
expect_fail "a catalog entry with a last block it does not have" cat_publish --first
cat_list 319 64
$BIN --bee "$UPLOAD_BEE" catalog build "$CAT/list.json" --check-bee "$READ_BEE" --out "$CAT/built.json" \
  || { echo "FAIL: catalog build"; exit 1; }
grep -q '"paidUntil": "20' "$CAT/built.json" || { echo "FAIL: no paidUntil: $(cat "$CAT/built.json")"; exit 1; }
expect_fail "a first update without --first" cat_publish
OUT=$(cat_publish --first) || { echo "FAIL: catalog publish"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q "^update 0 written" || { echo "FAIL: no update 0: $OUT"; exit 1; }
CAT_OWNER=$(echo "$OUT" | awk '/^feed owner / {print $3}' | tr -d ,)
CAT_FEED=$(echo "$OUT" | awk '/^feed manifest / {print $3}')
[ "$($BIN catalog feed "$CAT_OWNER" | awk '/^feed manifest / {print $3}')" = "$CAT_FEED" ] \
  || { echo "FAIL: catalog feed gives another manifest"; exit 1; }
OUT=$(cat_publish) || { echo "FAIL: catalog publish again"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q "^update 0 is current" || { echo "FAIL: the rerun wrote an update: $OUT"; exit 1; }
# The first update as Bee resolves the feed, and as the tool reads it.
SITE="$CAT/got"
python3 - "$CAT/state/update-000000.json" "$CAT/update0.json" <<'PY'
import json, sys
open(sys.argv[2], "w").write(json.load(open(sys.argv[1]))["file"])
PY
bzz_ok "$CAT_FEED/" "$CAT/update0.json"
grep -qi '^content-type: application/json' "$SITE.hdr" || { echo "FAIL: the catalog's type: $(cat "$SITE.hdr")"; exit 1; }
OUT=$($BIN --bee "$READ_BEE" catalog show "$CAT_OWNER") || { echo "FAIL: catalog show does not read"; exit 1; }
grep -q '"last": 319' <<<"$OUT" || { echo "FAIL: catalog show"; exit 1; }
# Another list is another update.
sed -i 's/"ended"/"retiring"/' "$CAT/list.json"
OUT=$(cat_publish) || { echo "FAIL: the second catalog update"; echo "$OUT"; exit 1; }
echo "$OUT" | grep -q "^update 1 written" || { echo "FAIL: no update 1: $OUT"; exit 1; }
OUT=$($BIN --bee "$READ_BEE" catalog show "$CAT_OWNER") || { echo "FAIL: catalog show does not read"; exit 1; }
grep -q '"retiring"' <<<"$OUT" || { echo "FAIL: catalog show after update 1"; exit 1; }
rm -rf "$CAT"
echo "ok: the catalog refuses entries its records contradict, writes each update once, and reads back through Bee's feed lookup and the tool"

echo "== all checks passed (anchor $ANCHOR)"
