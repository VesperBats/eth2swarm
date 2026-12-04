#!/usr/bin/env bash
# Runs scripts/pr-feedback.sh against a stubbed `gh` and checks its output.
#
#   scripts/test-pr-feedback.sh
#
# Needs bash and jq; no network, no GitHub token. Not wired into CI (a change
# to `.github/workflows/` is the owner's); run it by hand after editing
# pr-feedback.sh.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
stub=$(mktemp -d)
trap 'rm -rf "$stub"' EXIT

cat > "$stub/gh" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *viewer*) echo me ;;
  "run list"*) cat <<'J'
[{"createdAt":"2026-01-01T09:00:00Z","headSha":"aaaaaaaa11","status":"completed","conclusion":"success","url":"u"}]
J
  ;;
  *) cat <<'J'
{"data":{"repository":{"pullRequest":{"author":{"login":"me"},"headRefName":"b","headRefOid":"bbbbbbbb22",
"comments":{"totalCount":101,"nodes":[
 {"author":{"login":"github-actions"},"createdAt":"2026-01-01T10:00:00Z","lastEditedAt":null,"body":"**Review of abc**\nx"},
 {"author":{"login":"me"},"createdAt":"2026-01-01T11:00:00Z","lastEditedAt":null,"body":"answer\n_by [Claude Code](https://claude.com/claude-code)_"},
 {"author":{"login":"owner"},"createdAt":"2026-01-01T12:00:00Z","lastEditedAt":null,"body":"question?\u001b[2J"},
 {"author":{"login":"me"},"createdAt":"2026-01-01T12:30:00Z","lastEditedAt":null,"body":"owner typed this"}]},
"reviews":{"totalCount":1,"nodes":[{"author":{"login":"github-actions"},"submittedAt":"2026-01-01T10:00:00Z","lastEditedAt":null,"body":""}]},
"reviewThreads":{"totalCount":3,"nodes":[
 {"isResolved":false,"isOutdated":false,"path":"a.rs","line":3,"originalLine":3,"first":{"nodes":[{"databaseId":1}]},"last":{"nodes":[{"author":{"login":"github-actions"},"createdAt":"2026-01-01T10:00:00Z","body":"finding"}]}},
 {"isResolved":true,"isOutdated":true,"path":"b.rs","line":null,"originalLine":null,"first":{"nodes":[{"databaseId":2}]},"last":{"nodes":[{"author":{"login":"owner"},"createdAt":"2026-01-01T13:00:00Z","body":"also fix X"}]}},
 {"isResolved":true,"isOutdated":false,"path":"c.rs","line":9,"originalLine":9,"first":{"nodes":[{"databaseId":3}]},"last":{"nodes":[{"author":{"login":"me"},"createdAt":"2026-01-01T11:30:00Z","body":"Accepted\nhttps://claude.com/claude-code"}]}}]}}}}}
J
  ;;
esac
STUB
chmod +x "$stub/gh"

if ! out=$(PATH="$stub:$PATH" "$here/pr-feedback.sh" 1 2>&1); then
  printf '%s\n' "pr-feedback.sh failed:" "$out"
  exit 1
fi
fail=0
expect() {
  if ! grep -qF -- "$1" <<<"$out"; then echo "missing: $1"; fail=1; fi
}
expect "2026-01-01T09:00:00Z read aaaaaaaa completed success u"
expect "101 top-level comments; only the last 100 are read"
expect "1 a.rs:3 last by github-actions"
expect "    2026-01-01T10:00:00Z github-actions: **Review of abc**"
expect "new 2026-01-01T12:00:00Z owner: question? [2J"
expect "new 2 b.rs (outdated) last by owner"
expect "2026-01-01T12:30:00Z top-level: owner typed this"
if grep -q $'\e' <<<"$out"; then echo "control character printed"; fail=1; fi
if grep -q "c.rs" <<<"$out"; then echo "a thread you answered is listed"; fail=1; fi
if [ "$fail" -ne 0 ]; then printf '%s\n' "--- output:" "$out"; exit 1; fi
echo "pr-feedback.sh: all checks passed"
