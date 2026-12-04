---
name: pr
description: "For the PR author, not for a reviewer agent: where the rules are for opening a pull request and driving it to 'ready to merge' (internal review, the PR, watching it, answering every review comment, CI, blockers, never merging into main). Use at step 2 of the Workflow in CLAUDE.md, before the rebase and the internal review, and whenever you handle a review comment, a CI failure or a resumed turn on an open PR. Not for an embargoed security fix."
---

# Open the PR and drive it

Pointers only (owner's decision, 2026-12-04, PR 68): the binding text is
in the files named here. **Read them in
full now** if this session has not yet; this file repeats none of their
rules, so it cannot drift from them.

- **An embargoed security fix** (a vulnerability that is not public yet)
  takes `.claude/agent/security-fixes.md` instead: no push and no PR before
  the owner has merged it, and neutral wording until the advisory is out.
  Stop reading here.
- **A reviewer agent** (`claude-review`, or a session asked to review a PR)
  follows `.github/claude-review-prompt.md`, not this file.
- Steps 2 to 5, the internal review, watching the PR and when to run
  `scripts/pr-feedback.sh <n>`: `.claude/agent/workflow.md`.
- The description, replying to review comments, the checks, never merging:
  `.claude/agent/pull-requests.md`.
- A part of a multi-PR plan, its base and who merges it:
  `.claude/agent/multi-pr-plans.md`.
- Uploads and postage batches: `.claude/agent/postage.md`.
