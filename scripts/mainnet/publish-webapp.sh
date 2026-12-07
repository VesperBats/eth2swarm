#!/usr/bin/env bash
# Rebuild the app with explorer/configs/mainnet.json, upload it on the webapp batch and point
# the webapp feed at it (ENS keeps the feed manifest 8a720117…b251).
set -euo pipefail
cd ~/eth2swarm
E2S_CONFIG=explorer/configs/mainnet.json explorer/build.sh ~/eth2swarm-mainnet/site
cd ~/eth2swarm-mainnet/site
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime='2026-12-06 00:00Z' --exclude=.e2s-explorer-build -cf ../site.tar index.html style.css src wasm
cd ~/eth2swarm-mainnet
B=$(cat batch-webapp)
ref=$(curl -s -X POST -H "swarm-postage-batch-id: $B" -H 'content-type: application/x-tar' -H 'swarm-collection: true' \
  -H 'swarm-index-document: index.html' -H 'swarm-pin: true' -H 'swarm-deferred-upload: false' \
  --data-binary @site.tar http://127.0.0.1:1633/bzz | python3 -c 'import json,sys;print(json.load(sys.stdin)["reference"])')
echo "build $ref"
ETH2SWARM_KEY=$(tr -d '\n' < key) node ~/eth2swarm/scripts/mainnet/feed-update.cjs "$B" "$ref"
echo "$(date -u +%FT%TZ) $ref" >> webapp-releases.log
