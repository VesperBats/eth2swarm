#!/usr/bin/env bash
# A release: build the app (wasm included) with explorer/configs/mainnet.json, and once, from
# that build, a bundle (`ethswarm site-bundle`, docs/wasp.md "Releases built once"): the
# site's chunks and one signed update of the webapp feed (ENS keeps the feed manifest,
# docs/mainnet-run.md), at the next index after the mainnet Bee's newest. The same bundle is
# uploaded to the mainnet Bee on the webapp batch and to Wasp on its webapp batch
# (`ethswarm site-upload`): both serve the same reference at the same index, and Wasp gets
# nothing from a Bee. Its files are in DIR (default ~/eth2swarm-mainnet): key, batch-webapp,
# batch-wasp-webapp, site/, releases/<version>-<commit>/ (the bundles), webapp-releases.log.
# A rerun of the same release uploads its bundle again (the resume); it is never rebuilt.
#
# --target wasp stages the same release on Wasp first (docs/wasp.md, "Staging webapp
# releases"): the same checks of the commit and its tag, then `ethswarm site-publish` uploads
# the site chunk by chunk and points the staging feed (its own key, topic
# eth2swarm-webapp-staging) at it. It never writes the production feed, and nothing comes
# from a Bee (docs/wasp.md: Wasp gets nothing from a Bee). Its files are in STAGING (default
# ~/eth2swarm-staging): key, batch-wasp, site/, webapp-releases.log.
set -euo pipefail
HERE=$(cd "$(dirname "$0")/../.." && pwd)
# A Wasp node and its batch: chain 1337 (Wasp's default), so a Bee on a real chain is refused,
# and the batch usable and immutable there.
check_wasp() { # <url> <batch>
  local chain
  chain=$(curl -sf -m 10 "$1/wallet" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("chainID"))' 2>/dev/null || echo none)
  case "$chain" in
    1337) ;;
    none) echo "$1 did not answer GET /wallet" >&2; exit 1 ;;
    *) echo "$1 reports chain $chain, not 1337: it is not Wasp" >&2; exit 1 ;;
  esac
  curl -sf -m 30 "$1/stamps/$2" | python3 -c 'import json,sys
d=json.load(sys.stdin)
sys.exit(0 if d.get("usable") and d.get("immutableFlag") else 1)' 2>/dev/null ||
    { echo "batch $2 is not usable and immutable on $1" >&2; exit 1; }
}
dest=mainnet
usage() { echo "usage: $0 [--target wasp|mainnet]" >&2; exit 1; }
case "${1:-}" in
  '') ;;
  --target=wasp|--target=mainnet) dest=${1#--target=}; shift ;;
  --target) case "${2:-}" in wasp|mainnet) dest=$2; shift 2 ;; *) echo "--target is wasp or mainnet" >&2; exit 1 ;; esac ;;
  *) usage ;;
esac
[ $# -eq 0 ] || usage
if [ "$dest" = wasp ]; then
  DIR=${STAGING:-$HOME/eth2swarm-staging}
  BEE=${BEE:-https://zbox.tail2ab6c8.ts.net:1833}
  [ -s "$DIR/key" ] || { echo "no staging key in $DIR/key (docs/wasp.md, \"Staging webapp releases\")" >&2; exit 1; }
  [ -s "$DIR/batch-wasp" ] || { echo "no Wasp batch in $DIR/batch-wasp (docs/wasp.md, \"Staging webapp releases\")" >&2; exit 1; }
  B=$(tr -d '\n' < "$DIR/batch-wasp")
  # Staging is for Wasp: the node must report chain 1337 (Wasp's default; bee-factory's too),
  # so a Bee on a real chain is refused and this target never stamps on a real batch
  # (site-publish refuses to write a feed elsewhere too). The batch must be one the node
  # knows, usable and immutable (site-publish checks it again before uploading).
  check_wasp "$BEE" "$B"
else
  DIR=${DIR:-$HOME/eth2swarm-mainnet}
  BEE=${BEE:-http://127.0.0.1:1633}
  WASP=${WASP:-https://zbox.tail2ab6c8.ts.net:1833}
  for f in key batch-webapp batch-wasp-webapp; do
    [ -s "$DIR/$f" ] || { echo "no $f in $DIR (docs/mainnet-run.md, the release)" >&2; exit 1; }
  done
  B=$(tr -d '\n' < "$DIR/batch-webapp")
  WB=$(tr -d '\n' < "$DIR/batch-wasp-webapp")
  # Both nodes before anything is built or uploaded: the mainnet Bee (chain 100, the batch
  # usable and immutable) and Wasp.
  "$HERE/scripts/mainnet/check-batch.sh" "$BEE" "$B"
  check_wasp "$WASP" "$WB"
fi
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
<<<<<<< HEAD
# The CLI of this commit too, since what builds and uploads the release is part of it. In a
# target directory of its own: target/release/ethswarm may be what a checkout's units run.
cli_target="$target/release-cli"
nice -n 19 cargo build --locked -j 3 --release -p ethswarm --target-dir "$cli_target"
=======
# Staging: the CLI of this commit too, since what uploads the release is part of it. In a
# target directory of its own in this checkout: target/release/ethswarm may be what the
# checkout's units run, and a shared CARGO_TARGET_DIR may hold another checkout's build.
cli_target="$HERE/target/release-cli"
[ "$dest" = mainnet ] || nice -n 19 cargo build --locked -j 3 --release -p ethswarm --target-dir "$cli_target"
>>>>>>> claude/wasp-site-publish
E2S_CONFIG=explorer/configs/mainnet.json E2S_VERSION="$version" \
  E2S_WASM="$target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm" \
  E2S_EVM_WASM="$target/wasm32-unknown-unknown/wasm/ethswarm_evm.wasm" \
  explorer/build.sh "$DIR/site"
cd "$DIR/site"
# The members are named: a top-level entry build.sh adds later fails here, never left out.
[ "$(ls -A | grep -vx .e2s-explorer-build | sort | tr '\n' ' ')" = "index.html src v " ] ||
  { echo "$DIR/site holds $(ls -A | tr '\n' ' '), not index.html src v: update this list (what a release ships)" >&2; exit 1; }
if [ "$dest" = wasp ]; then
  # A failed run is logged too, with what it printed (the site's reference, say): its chunks
  # or its feed update may be on the node already. Rerunning it is the resume.
  st=0
  errf=$(mktemp)
  trap 'rm -f "$errf"' EXIT
  out=$(ETH2SWARM_KEY=$(tr -d '\n' < "$DIR/key") "$cli_target/release/ethswarm" --bee "$BEE" site-publish . \
    --batch "$B" --feed-topic eth2swarm-webapp-staging 2>"$errf") || st=$?
  # Its stderr after it ends: a tee would race the reading below.
  cat "$errf" >&2
  printf '%s\n' "$out"
  # The error's top line (anyhow's "Error: ..."), else its last.
  why=$(grep -m 1 '^Error:' "$errf" || tail -n 1 "$errf")
  if [ "$st" -eq 0 ]; then res=ok; else res="FAILED (exit $st: $why)"; fi
  echo "$(date -u +%FT%TZ) $res $(printf '%s' "$out" | tr '\n' ' ') version $version commit $commit bee $BEE" >> "$DIR/webapp-releases.log"
  exit "$st"
fi
# A failed step is logged with the error's top line (anyhow's "Error: ..."), else its last.
errf=$(mktemp)
trap 'rm -f "$errf"' EXIT
log() { echo "$(date -u +%FT%TZ) $*" >> "$DIR/webapp-releases.log"; }
run() { # <what> <command...>: its stdout in $out
  local st=0
  out=$("${@:2}" 2>"$errf") || st=$?
  cat "$errf" >&2
  printf '%s\n' "$out"
  if [ "$st" -ne 0 ]; then
    log "FAILED $1 (exit $st: $(grep -m 1 '^Error:' "$errf" || tail -n 1 "$errf")) version $version commit $commit"
    exit "$st"
  fi
}
cli="$cli_target/release/ethswarm"
REL=$DIR/releases/$version-${commit:0:12}
# A bundle is finished by its release.json; an unfinished one site-bundle builds again.
if [ ! -e "$REL/release.json" ]; then
  # The newest index already used: the log's last, and every earlier bundle's (built, maybe
  # never uploaded). The mainnet Bee must see at least it, or the bundle would sign a second
  # version of an index. Older log lines have none (the bee-js releases before this procedure).
  mkdir -p "$DIR/releases"
  after=$( {
    grep -o ' feed-index [0-9]*' "$DIR/webapp-releases.log" 2>/dev/null | awk '{print $2}' || true
    for m in "$DIR"/releases/*/release.json; do
      if [ -e "$m" ]; then
        python3 -c 'import json,sys; f=json.load(open(sys.argv[1]))["feed"]; print(f["index"]) if f else None' "$m"
      fi
    done
  } | sort -n | tail -n 1)
  # The key in the environment of the CLI only, never on a command line; a Wasp write token
  # never goes to the Bee.
  bundle() (
    unset ETH2SWARM_BEE_TOKEN
    ETH2SWARM_KEY=$(tr -d '\n' < "$DIR/key")
    export ETH2SWARM_KEY
    exec "$cli" --bee "$BEE" site-bundle . --out "$REL" --feed-topic eth2swarm-webapp \
      ${after:+--feed-after "$after"}
  )
  run bundle bundle
fi
meta() { # <key>...: a value of the bundle's release.json
  python3 -c 'import json,sys
d = json.load(open(sys.argv[1]))
for k in sys.argv[2:]: d = d[k]
print(d)' "$REL/release.json" "$@"
}
ref=$(meta site); index=$(meta feed index); manifest=$(meta feed manifest)
echo "bundle $REL: site $ref, feed update $index"
# Both nodes take the bundle (no other update at its index, none missing before it) before it
# goes to either: a release reaches both or neither.
run check-mainnet env -u ETH2SWARM_BEE_TOKEN "$cli" --bee "$BEE" site-upload "$REL" --batch "$B" --check
run check-wasp "$cli" --bee "$WASP" site-upload "$REL" --batch "$WB" --check
run mainnet env -u ETH2SWARM_BEE_TOKEN "$cli" --bee "$BEE" site-upload "$REL" --batch "$B" --pin
log "$ref mainnet feed-index $index manifest $manifest version $version commit $commit bee $BEE"
run wasp "$cli" --bee "$WASP" site-upload "$REL" --batch "$WB"
log "$ref wasp feed-index $index manifest $manifest version $version commit $commit bee $WASP"
