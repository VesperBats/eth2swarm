#!/usr/bin/env bash
# Assembles the explorer's static site (docs/explorer-app.md) into one directory, with
# every URL relative, so the same files work under eth.limo, `/bzz/<ref>/` and a dev
# server:
#
#   index.html  style.css  src/*.mjs  wasm/*.mjs (crates/wasm/js)  wasm/ethswarm_wasm.wasm
#
# Every module URL carries the build's hash as `?v=` (below), so a release never runs with
# an earlier one's files kept by the browser.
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
# Cache busting: every URL the page and its modules load carries `?v=<build>`, a hash of
# the whole site, so a browser that kept an earlier release's files (Bee serves them with
# no cache headers, and a feed's URL stays the same) never mixes them with this one's. The
# path is unchanged: Bee, the gateway and a dev server ignore the query.
python3 - "$out" <<'PY'
import hashlib, os, re, sys
out = sys.argv[1]
files = sorted(os.path.relpath(os.path.join(d, f), out) for d, _, fs in os.walk(out) for f in fs if f != ".e2s-explorer-build")
h = hashlib.sha256()
for f in files:
    h.update(f.encode() + b"\0" + open(os.path.join(out, f), "rb").read() + b"\0")
build = h.hexdigest()[:16]
# A relative URL of a module, the wasm file or the style sheet, in quotes.
pat = re.compile(r"""(['"])(\.\.?/[A-Za-z0-9_./-]+\.(?:mjs|wasm|css))\1""")
for f in files:
    if not f.endswith((".mjs", ".html")):
        continue
    p = os.path.join(out, f)
    text = open(p, encoding="utf-8").read()
    stamped, n = pat.subn(lambda m: f"{m.group(1)}{m.group(2)}?v={build}{m.group(1)}", text)
    if f == "index.html":
        assert n == 2, f"index.html: {n} URLs stamped, expected the style sheet and main.mjs"
    open(p, "w", encoding="utf-8").write(stamped)
# Every relative import or `new URL` left without the stamp would load an older release's
# file, or one module under two URLs; every stamped one must name a file of the site. The
# text is read whole, comments too: a quoted relative path in a comment must name a file
# of the site as well.
left = re.compile(r"""(?:from|import|new\s+URL)\s*\(?\s*[`'"]\.\.?/[^`'"?]+[`'"]""")
stamp = re.compile(r"""['"](\.\.?/[^'"?]+)\?v=""" + build + r"""['"]""")
for f in files:
    if not f.endswith((".mjs", ".html")):
        continue
    text = open(os.path.join(out, f), encoding="utf-8").read()
    if f.endswith(".mjs"):
        bad = left.findall(text)
        assert not bad, f"{f}: URLs without the build stamp: {bad}"
    for spec in stamp.findall(text):
        target = os.path.normpath(os.path.join(out, os.path.dirname(f), spec))
        assert os.path.isfile(target), f"{f}: {spec} names no file of the site"
print(f"build {build}")
PY
# Every built module parses (where Node is installed, as in CI).
if command -v node >/dev/null; then
  for m in "$out"/src/*.mjs "$out"/wasm/*.mjs; do node --check "$m"; done
fi
echo "explorer site in $out ($(du -sk "$out" | cut -f1) KiB)"
