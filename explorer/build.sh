#!/usr/bin/env bash
# Assembles the explorer's static site (docs/explorer-app.md) into one directory, with
# every URL relative, so the same files work under eth.limo, `/bzz/<ref>/` and a dev
# server:
#
#   index.html  style.css  src/*.mjs  wasm/{e2s,lc1}.mjs  wasm/ethswarm_wasm.wasm
#
# Usage: explorer/build.sh [out-dir]   (default target/explorer)
# Needs the wasm module built first:
#   cargo build --locked -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$repo/target/explorer}
wasm=${E2S_WASM:-$repo/target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm}

[ -f "$wasm" ] || { echo "no wasm module at $wasm: build it first (see the header)" >&2; exit 1; }

# Only an earlier build, which this script marks, or an empty directory is replaced.
marker=.e2s-explorer-build
if [ -e "$out" ] && [ ! -f "$out/$marker" ] && [ -n "$(ls -A -- "$out" 2>/dev/null)" ]; then
  echo "$out is not empty and holds no earlier build: refusing to replace it" >&2
  exit 1
fi
rm -rf -- "$out"
mkdir -p -- "$out/src" "$out/wasm"
touch -- "$out/$marker"
cp "$repo/explorer/index.html" "$repo/explorer/style.css" "$out/"
cp "$repo"/explorer/src/*.mjs "$out/src/"
cp "$repo/crates/wasm/js/e2s.mjs" "$repo/crates/wasm/js/lc1.mjs" "$out/wasm/"
cp "$wasm" "$out/wasm/ethswarm_wasm.wasm"
echo "explorer site in $out ($(du -sk "$out" | cut -f1) KiB)"
