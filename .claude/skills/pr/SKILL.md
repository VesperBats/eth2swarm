---
name: pr
description: "Open the pull request for the current branch and drive it to 'ready to merge': internal review first, then the PR, the PR monitor, checking for claude-review comments yourself, replying to every comment on its own thread with a verdict, fixing on the PR's branch, CI green, reporting blockers at once, never merging into main. Use at step 3 of the Workflow in CLAUDE.md, and whenever you handle a review comment, a CI failure or a resumed turn on an open PR."
---

# Open the PR and drive it

A checklist for steps 2 to 5 of the Workflow. The binding text is in
`.claude/agent/workflow.md` and `.claude/agent/pull-requests.md` (and
`.claude/agent/multi-pr-plans.md` for a part PR): **read them in full now**
if this session has not yet. Where this list and those files differ, the
files win, and the difference is a bug to report to the owner.

## Before `gh pr create`

- [ ] The change is on the designated branch, in this session's own worktree.
- [ ] `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`
      and `cargo test --locked` pass on the head.
- [ ] Internal review: `/code-review medium <base>...HEAD` (or higher), run
      from this worktree, over the whole diff the PR will show. A run that
      returns nothing within seconds, or read only part of the diff, is run
      again. Findings are fixed or answered.
- [ ] The base is `main` for a single PR, `feature/<topic>` for a part.

## Opening

- [ ] Description in English: what and why; for a part, "Part k/n of
      `feature/<topic>`" and the parts to come; the checks run and what was
      not run; the internal review's level, range and findings; the batches
      used, if anything was uploaded; the session link as the last line.
- [ ] Right after `gh pr create`: `mcp__ccd_pr__set_monitor` (desktop app,
      `auto_fix` and `address_comments` true) or `subscribe_pr_activity`
      (cloud). Rename the session `PR#<n>: …` (desktop app).

## Until it is merged or closed

- [ ] Before a turn ends, and first in a turn that resumes the PR:
      `scripts/pr-feedback.sh <n>` (`workflow.md`, step 4). An unresolved
      thread it lists, an item it marks `new` by a person or the reviewer,
      a summary you never quoted, and a resolved thread you never answered
      or that was continued are answered in this turn.
- [ ] One reply per comment, on its own thread, with a verdict: *Accepted*
      (the commit), *Disputed* (the evidence) or *Deferred* (who decides; a
      rule change always is). The review's summary comment gets one
      top-level answer quoting its points. Never resolve a thread.
- [ ] Fixes go on the PR's own branch, reviewed with `/code-review` on
      the commits they add before the push (a merge of the base: only its
      conflict resolution).
- [ ] CI green, or the blocker stated.
- [ ] A blocker goes to the owner in the same turn: a refused push, merge or
      monitor, a review that posted nothing, a red fallback job, a red check
      that is not the PR's own.
- [ ] Never merge into `main`. A part PR into `feature/<topic>` is merged by
      you only on the owner's yes for that plan in this conversation and the
      conditions of `multi-pr-plans.md` step 3, among them a posted review
      with every comment answered. Otherwise report "ready to merge".
