#!/usr/bin/env bash
# What on a pull request still waits for its author's answer.
#
#   scripts/pr-feedback.sh <pr-number> [owner/repo]
#
# Prints the state of the `review` checks, then every unresolved review
# thread whose newest comment is not yours, then every top-level comment and
# submitted review body by someone else, newest last, marking `new` those
# created or edited after your last top-level comment. A thread listed, an
# item marked `new`, and a review summary you never quoted get an answer.
# Resolved threads whose newest comment is not yours come last, marked `new`
# when that comment is newer than your own last comment anywhere on the PR:
# GitHub does not say when a thread was resolved, so the script cannot tell
# one settled without a reply from one continued after it was resolved.
# `.claude/agent/workflow.md`, step 4, says when to run it.
#
# "You" is the login the session posts as (GraphQL `viewer`); where that is
# refused (an installation token), the PR's author. A reply the owner posts
# under that same login counts as yours: read the threads when the owner may
# have written in them. Reads the last 100 threads, comments and reviews,
# and warns, naming the list, when there are more.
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
      comments(last: 100) { totalCount nodes { author { login } createdAt lastEditedAt body } }
      reviews(last: 100) { totalCount nodes { author { login } submittedAt lastEditedAt body } }
      reviewThreads(last: 100) {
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

echo "== review checks (as $me)"
# `gh pr checks` exits 8 while a check is pending and 1 when one failed or
# when the PR has no checks at all ("no checks reported"). Any other exit
# with no output is an error of its own.
set +e
checks=$(gh pr checks "$n" -R "$repo" 2>"$tmp/checks.err")
rc=$?
set -e
if [ -z "$checks" ] && [ "$rc" -eq 1 ] && grep -qi 'no checks reported' "$tmp/checks.err"; then
  echo "(no checks reported on this PR: if none start, its merge commit runs no claude-review, see pull-requests.md)"
elif [ -z "$checks" ] && [ "$rc" -ne 0 ] && [ "$rc" -ne 8 ]; then
  echo "gh pr checks failed ($rc):" >&2
  cat "$tmp/checks.err" >&2
  exit 1
else
  grep -i review <<<"$checks" || echo "(no review check on the head yet)"
fi

jq -r --arg me "$me" '
  def who: (.author.login // "ghost") | sub("\\[bot\\]$"; "");
  def first_line: split("\n")[0] | .[0:70];
  .data.repository.pullRequest as $pr
  | ($pr.reviewThreads.nodes | map(.last.nodes[0] + {thread: .})) as $threads
  | ([$pr.comments.nodes[] | {who: who, at: .createdAt, seen: ([.createdAt, .lastEditedAt // ""] | max), body}]
     + [$pr.reviews.nodes[] | select((.body // "") != "")
        | {who: who, at: .submittedAt, seen: ([.submittedAt, .lastEditedAt // ""] | max), body}]) as $top
  | ([$top[] | select(.who == $me) | .at] | max // "") as $mine_top
  | ([($top[] | select(.who == $me) | .at), ($threads[] | select(who == $me) | .createdAt)] | max // "") as $mine_any
  | def thread_line($new):
      .thread as $t
      | "\(if $new and .createdAt > $mine_any then "new " else "" end)\($t.first.nodes[0].databaseId) \($t.path)\(($t.line // $t.originalLine) as $l | if $l then ":\($l)" else "" end)\(if $t.isOutdated then " (outdated)" else "" end) last by \(who) at \(.createdAt): \(.body | first_line)";
  ( [ {k: "warning", v: $pr.reviewThreads.totalCount, what: "review threads"},
      {k: "warning", v: $pr.comments.totalCount, what: "top-level comments"},
      {k: "warning", v: $pr.reviews.totalCount, what: "reviews"} ]
    | map(select(.v > 100)) | if length > 0 then "== warnings", (.[] | "\(.v) \(.what); only the last 100 are read") else empty end ),
  "== unresolved review threads whose newest comment is not yours",
  ($threads[] | select((.thread.isResolved | not) and who != $me) | thread_line(false)),
  "== top-level comments and review bodies by others (new = after your last top-level comment)",
  ($top | sort_by(.seen) | .[] | select(.who != $me)
     | "\(if .seen > $mine_top then "new " else "    " end)\(.seen) \(.who): \(.body | first_line)"),
  "== resolved review threads whose newest comment is not yours (new = after your last comment anywhere)",
  ($threads[] | select(.thread.isResolved and who != $me) | thread_line(true))
' "$tmp/pr.json"
