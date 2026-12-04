#!/usr/bin/env bash
# What on a pull request still waits for its author's answer.
#
#   scripts/pr-feedback.sh <pr-number> [owner/repo]
#
# Prints the state of the `review` checks, then every review thread whose
# newest comment is not the author's, then every top-level comment and
# submitted review body by someone else that is newer (created or edited)
# than the author's last top-level comment. Nothing listed under the last
# two headings means nothing waits for an answer. `.claude/agent/workflow.md`,
# step 4, says when to run it.
#
# "The author" is the login the session posts as (`gh api user`); where that
# endpoint is refused (an installation token), the PR's author. A reply the
# owner posts under that same login counts as the author's: read the threads
# when the owner may have written in them.
set -euo pipefail

n=${1:?usage: scripts/pr-feedback.sh <pr-number> [owner/repo]}
repo=${2:-VesperBats/eth2swarm}
api="repos/$repo"

me=$(gh api user --jq .login 2>/dev/null || true)
if [ -z "$me" ]; then
  me=$(gh pr view "$n" -R "$repo" --json author --jq .author.login)
fi
: "${me:?could not tell which login the session posts as}"

echo "== review checks (as $me)"
# `gh pr checks` exits non-zero while a check is pending or failing.
checks=$(gh pr checks "$n" -R "$repo" 2>/dev/null || true)
grep -i review <<<"$checks" || echo "(no review check on the head yet)"

echo "== review threads whose newest comment is not yours"
gh api "$api/pulls/$n/comments?per_page=100" --paginate --slurp | jq -r --arg me "$me" '
  add // []
  | group_by(.in_reply_to_id // .id)
  | .[]
  | (sort_by(.created_at)) as $t
  | select($t[-1].user.login != $me)
  | ($t[0]) as $root
  | "\($root.id) \($root.path):\($root.line // $root.original_line) last by \($t[-1].user.login) at \($t[-1].created_at): \($t[-1].body | split("\n")[0] | .[0:70])"'

echo "== top-level comments and review bodies newer than your last top-level comment"
issues=$(gh api "$api/issues/$n/comments?per_page=100" --paginate --slurp)
reviews=$(gh api "$api/pulls/$n/reviews?per_page=100" --paginate --slurp)
jq -rn --arg me "$me" --argjson i "$issues" --argjson r "$reviews" '
  ([$i | add // [] | .[] | {who: .user.login, at: ([.created_at, .updated_at] | max), body}]
   + [$r | add // [] | .[] | select((.body // "") != "") | {who: .user.login, at: .submitted_at, body}]) as $all
  | ([$all[] | select(.who == $me) | .at] | max // "") as $mine
  | $all[] | select(.who != $me and .at > $mine)
  | "\(.at) \(.who): \(.body | split("\n")[0] | .[0:70])"'
