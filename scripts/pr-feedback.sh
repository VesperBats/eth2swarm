#!/usr/bin/env bash
# What on a pull request still waits for its author's answer.
#
#   scripts/pr-feedback.sh <pr-number> [owner/repo]
#
# Prints the newest `claude-review` runs for this PR (each with the commit
# it read: a push starts no review) and the jobs of any that did not
# succeed, then every unresolved review thread whose newest comment is not
# yours, then every top-level comment and submitted review body by someone
# else, newest last, marking `new` those created or edited after your last
# top-level comment. A thread listed, an item marked `new`, and a review
# summary you never quoted get an answer. Resolved threads whose newest
# comment is not yours come next, marked `new` when that comment is newer
# than your own last comment anywhere on the PR: GitHub does not say when a
# thread was resolved, so the script cannot tell one settled without a reply
# from one continued after it was resolved.
# `.claude/agent/workflow.md`, step 4, says when to run it.
#
# "You" is the login the session posts as (GraphQL `viewer`); where that is
# refused (an installation token), the PR's author. Here sessions post under
# the owner's own login. When some of your comments carry a Claude Code
# marker (a "[Claude Code](https://claude.com/claude-code)" footer or a
# session link), only those count as yours for the `new` marks, and the
# last section lists every unmarked comment under your login newer than
# your last marked one: perhaps the owner's. Reads the last 100 threads,
# comments and reviews, and warns, naming the list, when there are more.
# Needs `gh` and `jq`; `scripts/test-pr-feedback.sh` runs it against a
# stubbed `gh`.
set -euo pipefail

command -v jq >/dev/null || { echo "pr-feedback.sh needs jq, which is not installed" >&2; exit 1; }

n=${1:?usage: scripts/pr-feedback.sh <pr-number> [owner/repo]}
repo=${2:-VesperBats/eth2swarm}
api="repos/$repo"
owner=${repo%/*}
name=${repo#*/}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# One GraphQL query, so every login is spelled the same way (a bot is
# `github-actions` here, `github-actions[bot]` in REST).
gh api graphql -f owner="$owner" -f name="$name" -F n="$n" -f query='
query($owner: String!, $name: String!, $n: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $n) {
      author { login }
      headRefName headRefOid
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

echo "== claude-review runs for this PR (as $me; head $(jq -r '.data.repository.pullRequest.headRefOid[0:8]' "$tmp/pr.json"))"
# The review runs on opened, reopened and ready_for_review, never on a push,
# so its check sits on the commit it read, not on the head: read the runs.
branch=$(jq -r '.data.repository.pullRequest.headRefName' "$tmp/pr.json")
gh api "$api/actions/workflows/claude-review.yml/runs?event=pull_request&per_page=20" \
  -f branch="$branch" -X GET > "$tmp/runs.json"
# GitHub fills a run's pull_requests only for a PR from this repository;
# a fork PR's runs are not tied to it (and a fork PR gets no review here).
jq -r --argjson n "$n" '
  [.workflow_runs[] | select(any(.pull_requests[]; .number == $n))] as $mine
  | if ($mine | length) > 0 then $mine[0:3][] | "\(.created_at) read \(.head_sha[0:8]) \(.status) \(.conclusion // "-") \(.id) \(.html_url)"
    elif (.workflow_runs | length) > 0 then "(runs on this branch, none tied to this PR: a fork PR, or one opened again from a reused branch)"
    else "(no claude-review run for this PR: see pull-requests.md, a merge commit without the workflow gets none)" end' "$tmp/runs.json"
# The jobs of a run that has not succeeded, finished or not, so a red
# `Fallback review` shows by name.
for id in $(jq -r --argjson n "$n" '[.workflow_runs[] | select(any(.pull_requests[]; .number == $n))] | .[0:3][]
             | select(.conclusion != "success" and .conclusion != "skipped") | .id' "$tmp/runs.json"); do
  gh api "$api/actions/runs/$id/jobs" --jq '.jobs[] | "  run \(.run_id) job \(.name): \(.conclusion // .status)"' \
    || echo "  run $id: its jobs could not be read"
done

jq -r --arg me "$me" '
  def who: (.author.login // "ghost") | sub("\\[bot\\]$"; "");
  def first_line: split("\n")[0] | gsub("[[:cntrl:]]"; " ") | .[0:70];
  def marked: (.body // "") | test("\\[Claude Code\\]\\(https://claude\\.com/claude-code\\)|claude://claude\\.ai/|https://claude\\.ai/code/session_");
  .data.repository.pullRequest as $pr
  | ($pr.reviewThreads.nodes | map(.last.nodes[0] + {thread: .})) as $threads
  | ([$pr.comments.nodes[] | {who: who, at: .createdAt, seen: ([.createdAt, .lastEditedAt // ""] | max), body}]
     + [$pr.reviews.nodes[] | select((.body // "") != "")
        | {who: who, at: .submittedAt, seen: ([.submittedAt, .lastEditedAt // ""] | max), body}]) as $top
  | ([($top[] | select(.who == $me) | {at, marked: marked, where: "top-level", body}),
      ($pr.reviewThreads.nodes[] | .last.nodes[0] as $l | select(($l | who) == $me)
         | {at: $l.createdAt, marked: ($l | marked), where: "\(.first.nodes[0].databaseId) \(.path)", body: $l.body})]
     | sort_by(.at)) as $own_all
  # With any marked comment, only marked ones are yours: an unmarked one
  # under your login may be from the owner and must not hide what came before.
  | (if any($own_all[]; .marked) then [$own_all[] | select(.marked)] else $own_all end) as $own
  | ([$own[] | select(.where == "top-level") | .at] | max // "") as $mine_top
  | ([$own[] | .at] | max // "") as $mine_any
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
  ($threads[] | select(.thread.isResolved and who != $me) | thread_line(true)),
  "== unmarked comments under your login after your last marked one (perhaps the owner)",
  (if any($own_all[]; .marked) then
     ([$own_all[] | select(.marked) | .at] | max) as $last
     | $own_all[] | select((.marked | not) and .at > $last) | "\(.at) \(.where): \(.body | first_line)"
   else "(none of your comments carries a marker: the script cannot tell yours from those of the owner)" end)
' "$tmp/pr.json"
