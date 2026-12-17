#!/usr/bin/env bash
# Assembles the explorer's static site (docs/explorer-app.md) into one directory, with
# every URL relative, so the same files work under eth.limo, `/bzz/<ref>/` and a dev
# server:
#
#   index.html
#   v/<version>/style.css  v/<version>/fonts/*  v/<version>/src/*.mjs
#   v/<version>/wasm/*.mjs (crates/wasm/js)  v/<version>/wasm/ethswarm_wasm.wasm
#   v/<version>/wasm/ethswarm_evm.wasm (the EVM, when built)
#   src/main.mjs: a shim for an index.html from before versioned URLs (below)
#
# <version> is the first 16 hex digits of the SHA-256 over every file under it, so each
# release's modules have URLs of their own. A Swarm feed or ENS name serves a release's
# files without cache headers, and a browser that kept an earlier `worker.mjs` beside a
# new `main.mjs` (same URL, different content) hung at "Connecting…" (2026-12-06): with
# versioned URLs a new index.html loads only the files of its own release.
#
# Usage: explorer/build.sh [out-dir]   (default target/explorer)
# E2S_CONFIG=<file.json> puts that trust config into index.html in place of the shipped
# one: a test build, such as explorer/configs/bee-factory.json (docs/explorer-app.md).
# E2S_VERSION=<x.y.z> names the release (publish-webapp.sh passes its webapp-v<x.y.z> tag); the
# commit is this checkout's HEAD, unless tracked files have changes or untracked files lie
# where this script copies from. Both go into index.html's e2s-release, which the page shows
# in its colophon, its settings and on its error page.
# Without them the page says it is a development build.
# Needs the wasm modules built first, each by a build of its own (the EVM's is optional):
#   cargo build --locked -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
#   cargo build --locked -p ethswarm-evm --target wasm32-unknown-unknown --profile wasm
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$repo/target/explorer}
wasm=${E2S_WASM:-$repo/target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm}
evm=${E2S_EVM_WASM:-$repo/target/wasm32-unknown-unknown/wasm/ethswarm_evm.wasm}

[ -f "$wasm" ] || { echo "no wasm module at $wasm: build it first (see the header)" >&2; exit 1; }

# The release: a version only as given and only with a commit, a commit only from a tree
# without tracked changes or untracked or ignored files where this script copies from, and
# with a trust config (E2S_CONFIG) the repository tracks. Checked before
# anything earlier is removed. The commit vouches for the tree, not for the wasm modules,
# which come from E2S_WASM, E2S_EVM_WASM or target/ (publish-webapp.sh builds both first).
version_name=${E2S_VERSION:-}
if [ -n "$version_name" ] && ! [[ $version_name =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "E2S_VERSION is not a version (x.y.z): $version_name" >&2
  exit 1
fi
commit=
if git -C "$repo" rev-parse --verify -q HEAD >/dev/null && git -C "$repo" diff --quiet HEAD 2>/dev/null \
  && [ -z "$(git -C "$repo" status --porcelain --untracked-files=normal --ignored -- explorer/src explorer/fonts crates/wasm/js 2>/dev/null)" ] \
  && { [ -z "${E2S_CONFIG:-}" ] || git -C "$repo" ls-files --error-unmatch -- "$(realpath --relative-to="$repo" "$E2S_CONFIG" 2>/dev/null)" >/dev/null 2>&1; }; then
  commit=$(git -C "$repo" rev-parse HEAD)
fi
[ -z "$version_name" ] || [ -n "$commit" ] ||
  { echo "E2S_VERSION=$version_name needs a clean tree: no tracked changes, no untracked files under explorer or crates/wasm/js" >&2; exit 1; }

# Only an earlier build, which this script marks, or an empty directory is replaced.
marker=.e2s-explorer-build
if [ -e "$out" ] && [ ! -f "$out/$marker" ] && [ -n "$(ls -A -- "$out" 2>/dev/null)" ]; then
  echo "$out is not empty and holds no earlier build: refusing to replace it" >&2
  exit 1
fi
rm -rf -- "$out"
stage="$out/v/.staging"
mkdir -p -- "$stage/src" "$stage/wasm"
touch -- "$out/$marker"
cp "$repo/explorer/index.html" "$out/"
cp "$repo/explorer/style.css" "$stage/"
# The fonts style.css loads (./fonts/), with their licenses (SIL OFL 1.1, which asks
# that the license go with the fonts).
mkdir -p -- "$stage/fonts"
cp "$repo"/explorer/fonts/*.woff2 "$repo"/explorer/fonts/*-OFL.txt "$stage/fonts/"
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
python3 - "$out/index.html" "$version_name" "$commit" <<'PY'
import json, re, sys
path, version, commit = sys.argv[1], sys.argv[2] or None, sys.argv[3] or None
page = open(path).read()
pat = re.compile(r'(<script type="application/json" id="e2s-release">)(.*?)(</script>)', re.S)
assert len(pat.findall(page)) == 1, "index.html holds no single e2s-release"
release = json.dumps({"version": version, "commit": commit})
page = pat.sub(lambda m: m.group(1) + release + m.group(3), page)
# The same line in the colophon, also for a page whose code does not load (main.mjs then
# only adds the link). As version.mjs's releaseText writes it.
text = ("Version " + version if version else "Development build") + (" · commit " + commit[:7] if commit else "") + "."
span = '<span id="e2s-version"></span>'
assert page.count(span) == 1, "index.html holds no single empty e2s-version"
page = page.replace(span, '<span id="e2s-version">' + text + '</span>')
open(path, "w").write(page)
PY
cp "$repo"/explorer/src/*.mjs "$stage/src/"
cp "$repo"/crates/wasm/js/*.mjs "$stage/wasm/"
cp "$wasm" "$stage/wasm/ethswarm_wasm.wasm"
# The EVM (docs/wasm-evm.md), loaded on the first token balance. A build without it ships
# no evm.mjs either, and its address pages read no token balances.
if [ -f "$evm" ]; then
  cp "$evm" "$stage/wasm/ethswarm_evm.wasm"
elif [ -n "${E2S_EVM_WASM:-}" ]; then
  echo "E2S_EVM_WASM names no file: $evm" >&2
  exit 1
else
  echo "no EVM module at $evm: this build reads no token balances" >&2
  rm -f -- "$stage/wasm/evm.mjs"
fi
# The content hash (the release's directory name, not its version): names and contents of
# every file of the release, in a fixed order.
version=$(cd "$stage" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -c1-16)
mv -- "$stage" "$out/v/$version"
# The entry of an index.html from before v/<version>/ (releases up to 2026-12-06), which
# has no fallback of its own: it loads the page once more, past the cache. A browser may
# show such a page for a long time (heuristic freshness, restored tabs, back and forward),
# so no date bounds it; dropping the shim is the owner's call, not before 2027-01-06.
mkdir -p -- "$out/src"
cat > "$out/src/main.mjs" <<'JS'
// Entry of an index.html from before versioned URLs (explorer/build.sh): load the page
// once more under a URL no cache holds, so the current index.html is read.
const u = new URL(location.href);
if (!u.searchParams.has('e2s-reload')) {
  u.searchParams.set('e2s-reload', String(Date.now()));
  location.replace(u.href);
} else {
  // Even that URL gave the old page: a cache in between keeps it. Without the parameter
  // the next reload tries once more.
  u.searchParams.delete('e2s-reload');
  history.replaceState(null, '', u.href);
  fetch(u.pathname + u.search, { cache: 'reload' }).catch(() => {});
  const view = document.getElementById('view');
  if (view) view.textContent = 'This is an old copy of the explorer, kept by a cache on the way: this browser\'s, or the node\'s that serves the site. Reload the page in a while, or clear this browser\'s cache for the site.';
  const node = document.getElementById('node');
  if (node) node.textContent = '';
}
JS
python3 - "$out/index.html" "$version" <<'PY'
import sys
path, version = sys.argv[1], sys.argv[2]
page = open(path).read()
for attr, ref in (('href', './style.css'), ('src', './src/main.mjs')):
    old = f'{attr}="{ref}"'
    assert page.count(old) == 1, f"index.html names {old} not once"
    page = page.replace(old, f'{attr}="./v/{version}/{ref[2:]}"')
open(path, "w").write(page)
PY
echo "explorer site in $out, content hash $version ($(du -sk "$out" | cut -f1) KiB)"
