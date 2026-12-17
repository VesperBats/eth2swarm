#!/usr/bin/env bash
# A release: build the app (wasm included) with explorer/configs/mainnet.json, upload it on
# the webapp batch, and point the webapp feed at it (ENS keeps the feed manifest,
# docs/mainnet-run.md).
set -euo pipefail
HERE=$(cd "$(dirname "$0")/../.." && pwd)
DIR=${DIR:-$HOME/eth2swarm-mainnet}
BEE=${BEE:-http://127.0.0.1:1633}
B=$(tr -d '\n' < "$DIR/batch-webapp")
"$HERE/scripts/mainnet/check-batch.sh" "$BEE" "$B"
# Resolved before anything is uploaded, so a missing bee-js costs no stamps.
# The same lookup as feed-update.cjs: from scripts/mainnet/, not the caller's directory.
node -e "require(require.resolve(process.env.BEE_JS || '@ethersphere/bee-js', {paths: ['$HERE/scripts/mainnet']}))" 2>/dev/null ||
  { echo "bee-js not found: set BEE_JS to its package directory" >&2; exit 1; }
cd "$HERE"
# A release is traceable to its commit: no uncommitted change to tracked files, and no
# untracked file where the build reads (build.sh copies every module it finds; cargo
# compiles what a module names). Not covered: ignored files, a .cargo/config.toml above this
# checkout or in ~/.cargo, and RUSTFLAGS or the like in the environment.
git diff --quiet HEAD || { echo "uncommitted changes in $HERE: commit first" >&2; exit 1; }
untracked=$(git status --porcelain --untracked-files=normal -- explorer crates Cargo.toml Cargo.lock .cargo 'rust-toolchain*')
[ -z "$untracked" ] ||
  { printf 'untracked files where the build reads, in %s: commit or remove them first\n%s\n' "$HERE" "$untracked" >&2; exit 1; }
commit=$(git rev-parse HEAD)
# A release is a version: a webapp-v<x.y.z> tag on this commit, which is on main. The tag is the
# owner's (CLAUDE.md); the page shows it in its colophon, its settings and on its error
# page (explorer/src/version.mjs). Both are checked on GitHub itself, the repository the
# page links the commit to, whatever this checkout's origin is.
github=https://github.com/VesperBats/eth2swarm
tag=$(git tag --points-at HEAD | grep -E '^webapp-v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -1 || true)
[ -n "$tag" ] || { echo "HEAD ($commit) has no webapp-v<x.y.z> tag: the owner tags the release first" >&2; exit 1; }
# The owner's tag, as GitHub has it: on this commit there too.
refs=$(git ls-remote --tags "$github" "refs/tags/$tag" "refs/tags/$tag^{}") ||
  { echo "could not read tag $tag from GitHub" >&2; exit 1; }
remote=$(printf '%s\n' "$refs" | awk '{print $1}' | tail -1)
[ "$remote" = "$commit" ] || { echo "tag $tag on GitHub names ${remote:-nothing}, not $commit: the owner pushes or fixes the tag first" >&2; exit 1; }
git fetch -q "$github" main || { echo "could not fetch main from GitHub to check $tag is on it" >&2; exit 1; }
git merge-base --is-ancestor HEAD FETCH_HEAD || { echo "$tag ($commit) is not on GitHub's main: a release is built from main" >&2; exit 1; }
version=${tag#webapp-v}
nice -n 19 cargo build --locked -j 3 -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
# The EVM (docs/wasm-evm.md), a build of its own: build.sh ships whatever module target/
# holds, so it is built from this commit too.
nice -n 19 cargo build --locked -j 3 -p ethswarm-evm --target wasm32-unknown-unknown --profile wasm
# The two modules just built, named: nothing inherited (E2S_WASM, E2S_EVM_WASM,
# CARGO_TARGET_DIR) decides what ships.
target=$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')
E2S_CONFIG=explorer/configs/mainnet.json E2S_VERSION="$version" \
  E2S_WASM="$target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm" \
  E2S_EVM_WASM="$target/wasm32-unknown-unknown/wasm/ethswarm_evm.wasm" \
  explorer/build.sh "$DIR/site"
cd "$DIR/site"
# The members are named: a top-level entry build.sh adds later fails here, never left out.
[ "$(ls -A | grep -vx .e2s-explorer-build | sort | tr '\n' ' ')" = "index.html src v " ] ||
  { echo "$DIR/site holds $(ls -A | tr '\n' ' '), not index.html src v: update the tar list" >&2; exit 1; }
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime='2026-12-06 00:00Z' --exclude=.e2s-explorer-build \
  -cf "$DIR/site.tar" index.html src v
ref=$(curl -sf -X POST -H "swarm-postage-batch-id: $B" -H 'content-type: application/x-tar' -H 'swarm-collection: true' \
  -H 'swarm-index-document: index.html' -H 'swarm-pin: true' -H 'swarm-deferred-upload: false' \
  --data-binary @"$DIR/site.tar" "$BEE/bzz" | python3 -c 'import json,sys;print(json.load(sys.stdin)["reference"])')
echo "build $ref"
ETH2SWARM_KEY=$(tr -d '\n' < "$DIR/key") node "$HERE/scripts/mainnet/feed-update.cjs" "$BEE" "$B" "$ref"
bee_js=$(node -p "require(require.resolve((process.env.BEE_JS || '@ethersphere/bee-js') + '/package.json', {paths: ['$HERE/scripts/mainnet']})).version" 2>/dev/null || echo unknown)
echo "$(date -u +%FT%TZ) $ref version $version commit $commit bee-js $bee_js" >> "$DIR/webapp-releases.log"
