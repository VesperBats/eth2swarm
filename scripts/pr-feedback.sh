#!/usr/bin/env bash
# What on a pull request still waits for its author's answer.
#
#   scripts/pr-feedback.sh <pr-number> [owner/repo]
#
# Prints the state of the `review` checks, then every review thread whose
# newest comment is not yours (a resolved one marked so), then every
# top-level comment and submitted review body by someone else, newest last,
# marking `new` those
# created or edited after your last top-level comment. A review summary
# marked `new`, or one you have not answered yet, gets its answer.
# `.claude/agent/workflow.md`, step 4, says when to run it.
#
# "You" is the login the session posts as (GraphQL `viewer`); where that is
# refused (an installation token), the PR's author. A reply the owner posts
# under that same login counts as yours: read the threads when the owner may
# have written in them. Reads the first 100 threads and the last 100
# comments and reviews, and warns when there are more.
set -euo pipefail

n=${1:?usage: scripts/pr-feedback.sh <pr-number> [owner/repo]}
repo=${2:-VesperBats/eth2swarm}
owner=${repo%/*}
name=${repo#*/}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# One GraphQL query, so every login is spelled the same way (a bot is
# `github-actions` here, `github-actions[bot]` in REST).
gh api graphql -F owner="$owner" -F name="$name" -F n="$n" -f query='
query($owner: String!, $name: String!, $n: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $n) {
      author { login }
      comments(last: 100) { totalCount nodes { author { login } createdAt updatedAt body } }
      reviews(last: 100) { totalCount nodes { author { login } submittedAt lastEditedAt body } }
      reviewThreads(first: 100) {
        totalCount
        nodes {
          isResolved isOutdated path line originalLine
          first: comments(first: 1) { nodes { databaseId } }
          last: comments(last: 1) { nodes { author { login } createdAt body } }
        }
      }
    }
  }
}' > "$tmp/pr.json"

me=$(gh api graphql -f query='{ viewer { login } }' --jq .data.viewer.login 2>/dev/null || true)
if [ -z "$me" ]; then
  me=$(jq -r '.data.repository.pullRequest.author.login // empty' "$tmp/pr.json")
fi
me=${me%"[bot]"}
: "${me:?could not tell which login the session posts as}"

jq -r '.data.repository.pullRequest
  | (.reviewThreads.totalCount, .comments.totalCount, .reviews.totalCount) as $c
  | select($c > 100)
  | "warning: more than 100 threads, comments or reviews; only 100 of each are shown"' "$tmp/pr.json" | sort -u >&2

echo "== review checks (as $me)"
# `gh pr checks` exits 8 while a check is pending and 1 when one failed;
# anything else, or no output at all, is an error of its own.
set +e
checks=$(gh pr checks "$n" -R "$repo" 2>"$tmp/checks.err")
rc=$?
set -e
if [ -z "$checks" ] && grep -qi 'no checks reported' "$tmp/checks.err"; then
  :
elif [ -z "$checks" ] && [ "$rc" -ne 0 ] && [ "$rc" -ne 8 ]; then
  echo "gh pr checks failed ($rc):" >&2
  cat "$tmp/checks.err" >&2
  exit 1
fi
grep -i review <<<"$checks" || echo "(no review check on the head yet)"

echo "== review threads whose newest comment is not yours"
jq -r --arg me "$me" '
  .data.repository.pullRequest.reviewThreads.nodes[]
  | .last.nodes[0] as $l
  | select(($l.author.login // "ghost") != $me)
  | "\(.first.nodes[0].databaseId) \(.path):\(.line // .originalLine)\(if .isResolved then " (resolved)" else "" end)\(if .isOutdated then " (outdated)" else "" end) last by \($l.author.login // "ghost") at \($l.createdAt): \($l.body | split("\n")[0] | .[0:70])"' "$tmp/pr.json"

echo "== top-level comments and review bodies by others (new = after your last top-level comment)"
jq -r --arg me "$me" '
  .data.repository.pullRequest as $pr
  | ([$pr.comments.nodes[] | {who: (.author.login // "ghost"), at: .createdAt, seen: ([.createdAt, .updatedAt] | max), body}]
     + [$pr.reviews.nodes[] | select((.body // "") != "")
        | {who: (.author.login // "ghost"), at: .submittedAt, seen: ([.submittedAt, .lastEditedAt // ""] | max), body}]) as $all
  | ([$all[] | select(.who == $me) | .at] | max // "") as $mine
  | $all | sort_by(.seen) | .[] | select(.who != $me)
  | "\(if .seen > $mine then "new " else "    " end)\(.seen) \(.who): \(.body | split("\n")[0] | .[0:70])"' "$tmp/pr.json"
