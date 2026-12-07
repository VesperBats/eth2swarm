#!/usr/bin/env bash
# state1's mainnet dump (docs/state1.md, *Publishing*), run on zbox with sudo:
#   sudo ~biafra/e2s-state1/state1-dump-zbox.sh
# Picks S = zbox geth's finalized block (inside the explorer window, which starts at
# 26570380), stops geth-mainnet, dumps the accounts of S as user geth, starts geth again.
# A run that was killed before its trap ran (geth still stopped) resumes the same S; a dump
# that failed forgets S, and the next run starts a new dump at a new S.
set -euo pipefail
W=/home/biafra/e2s-state1
OUT=/data/state1-dump
BIN=$OUT/ethswarm
NOTE=/home/biafra/GETH-MAINNET-STOPPED.txt
rpc() { curl -s -m 10 -X POST -H 'content-type: application/json' --data "$1" http://127.0.0.1:8561; }
mkdir -p "$OUT"; chown geth:geth "$OUT"; install -o geth -g geth -m 755 "$W/ethswarm" "$BIN"
if [ ! -f "$OUT/S" ]; then
  systemctl is-active --quiet geth-mainnet || { echo "geth-mainnet is not running and no S was chosen"; exit 1; }
  json=$(rpc '{"jsonrpc":"2.0","id":1,"method":"eth_getBlockByNumber","params":["finalized",false]}')
  S=$(printf '%s' "$json" | python3 -c 'import json,sys;print(int(json.load(sys.stdin)["result"]["number"],16))')
  ROOT=$(printf '%s' "$json" | python3 -c 'import json,sys;print(json.load(sys.stdin)["result"]["stateRoot"])')
  [ "$S" -ge 26570380 ] || { echo "finalized block $S is before the window"; exit 1; }
  echo "$S $ROOT" > "$OUT/S"
  echo "S = $S, state root $ROOT"
fi
read -r S ROOT < "$OUT/S"
cat > "$NOTE" <<NOTE
geth-mainnet was stopped on $(date -u +%FT%TZ) by state1-dump-zbox.sh for eth2swarm's
state1 dump of block $S (docs/state1.md, Publishing). The script starts it again when
the dump is done. If it is not running, run: sudo $W/state1-dump-zbox.sh
NOTE
# geth comes back however the dump ends. A dump that failed forgets S: once geth has run
# again, S may have left its last 128 blocks, so the next run picks a new one.
done=0
trap 'systemctl start geth-mainnet; rm -f "$NOTE"; [ "$done" = 1 ] || rm -f "$OUT/S" "$OUT/dump-$S.bin" "$OUT/dump-$S.bin.state.json"' EXIT
systemctl stop geth-mainnet
sudo -u geth "$BIN" state1-dump --geth /usr/local/bin/geth-myotis --datadir /data/geth-mainnet \
  --block "$S" --out "$OUT/dump-$S.bin" --state-root "$ROOT" 2>&1 | tee -a "$OUT/dump.log"
done=1
chmod a+r "$OUT/dump-$S.bin"
echo "dump of block $S done: $OUT/dump-$S.bin; geth-mainnet started again"
