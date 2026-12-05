#!/usr/bin/env bash
# Assembles the explorer's static site (docs/explorer-app.md) into one directory, with
# every URL relative, so the same files work under eth.limo, `/bzz/<ref>/` and a dev
# server:
#
#   index.html  style.css  src/*.mjs  wasm/*.mjs (crates/wasm/js)  wasm/ethswarm_wasm.wasm
#
# Usage: explorer/build.sh [out-dir]   (default target/explorer)
# E2S_CONFIG=<file.json> puts that trust config into index.html in place of the shipped
# one: a test build, such as explorer/configs/bee-factory.json (docs/explorer-app.md).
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
if [ -n "${E2S_CONFIG:-}" ]; then
  python3 - "$E2S_CONFIG" "$out/index.html" <<'PY'
import json, re, sys
# `<` as its JSON escape, so no string in the config can end the script element.
config = json.dumps(json.load(open(sys.argv[1])), indent=2).replace("<", "\\u003c")
page = open(sys.argv[2]).read()
pat = re.compile(r'(<script type="application/json" id="e2s-config">)(.*?)(</script>)', re.S)
assert len(pat.findall(page)) == 1, "index.html holds no single e2s-config"
open(sys.argv[2], "w").write(pat.sub(lambda m: m.group(1) + "\n" + config + "\n" + m.group(3), page))
PY
fi
cp "$repo"/explorer/src/*.mjs "$out/src/"
cp "$repo"/crates/wasm/js/*.mjs "$out/wasm/"
cp "$wasm" "$out/wasm/ethswarm_wasm.wasm"
echo "explorer site in $out ($(du -sk "$out" | cut -f1) KiB)"
