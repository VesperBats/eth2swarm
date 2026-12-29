# CLAUDE.md

Guidance for Claude Code (claude.ai/code) in this repository.

The workflow and review rules below were adopted from the Myotis repository
(`biafra23/myotis`, commit `c99c1df1`) on 2026-11-16 at the owner's request, so
that both projects are worked on and reviewed the same way.

**This file is the always-loaded core.** Each section is a summary; the full,
binding text lives in `.claude/agent/`. When a task matches a row below, **read
that file in full BEFORE acting** — a summary here never overrides the full text.
A rule is changed or added in its `.claude/agent/` file AND in its summary here,
in the same commit; an edit to only one of the two is incomplete. The files
live under `.claude/` because `claude-review` restores that tree, like this
file, from the PR's base branch: a PR cannot edit the rules it is reviewed
against, unless it also edits `.github/workflows/`, whose diff a person reads
before trusting the review. Do not move them out of `.claude/`, and not into `.claude/rules/`
(loaded on every request).

| Before you…                                                                 | Read in full                      |
|---|---|
| start a work item tied to an issue (session title), or open a PR (monitoring) | `.claude/agent/workflow.md`          |
| plan, resume or continue multi-PR work: a part, a merge, the final PR         | `.claude/agent/multi-pr-plans.md`    |
| write a PR description, answer review comments, or handle a fork PR           | `.claude/agent/pull-requests.md`     |
| work on, or come across, a security issue that is not public yet             | `.claude/agent/security-fixes.md`    |
| upload to a Bee node, or buy, top up or dilute a postage batch (bee-factory included: the file says when it is exempt) | `.claude/agent/postage.md` |
| write, start or resume a job (a dump, an export, a build, an upload, a backfill) | `.claude/agent/long-jobs.md`         |
| change a project rule (this file, `.claude/`, the reviewer's prompt or workflow) | `.claude/agent/workflow.md`, "A rule change is a decision the owner signs off" |

The `pr` skill (`.claude/skills/pr/SKILL.md`) only points to these files;
it holds no rule of its own (owner's decision, 2026-12-04, PR 68). Invoking it is
not a step: reading the files above is.

## Workflow — the mandatory steps for EVERY work item

Every change goes through this sequence, in order, with **no step skipped and
none treated as optional or "only if asked"**. Full text: `.claude/agent/workflow.md`.

1. **Code** — on the designated branch (an embargoed security fix: a local branch, never pushed; see below).
2. **Review** — first rebase onto the base, so the PR opens without a conflict (a conflicting PR runs
   no `pull_request` workflow and never gets its claude-review; owner's decision, 2026-12-04, after
   PR 69). Never rebase an open PR's branch or `feature/<topic>`, nor a branch holding other merges:
   merge the base in (an open PR: then close and reopen it, or mark a draft ready). Then
   run the internal code review on the diff (`/code-review`) and address its findings:
   the PR's whole diff against its base (`/code-review medium <base>...HEAD`), from the PR's own
   worktree, at `medium` or higher; the PR description says level, range and findings. A later
   push is reviewed on the commits it adds, never on a merged range of the base.
3. **PR** — open it without being asked. Base is `main` for a single-PR item, the feature branch for a part of a multi-PR plan.
4. **Wait for review comments** — and switch PR monitoring on for that PR right after `gh pr create`, without asking (desktop app: `mcp__ccd_pr__set_monitor` with `auto_fix` and `address_comments` true; cloud session: `subscribe_pr_activity`; otherwise whatever the host offers).
5. **Address the PR comments** — drive the PR to green, answer every comment, keep watching until merged or closed.

The monitor alone is not enough (it missed the reviews of PRs 62 to 65): before a
turn ends with your PR open, and first thing in a turn that resumes one, check the
newest `claude-review` run and what waits for your answer with `scripts/pr-feedback.sh <n>` (`workflow.md`, step 4);
an unresolved thread it lists, an item it marks `new`, a summary you never quoted, and a
resolved thread you never answered or that was continued are answered in that turn. **Report a blocker at
once**: a refused push, merge or monitor, a review that posted nothing or a red
fallback, a red check that is not the PR's own. (Owner's decisions, 2026-12-04, PR 68: this
check, the blocker report, and the review level and range in step 2.)

Do not stop at "pushed". Skip the PR only when the user explicitly says so,
or for an embargoed security fix (next section).
In the desktop app the session also renames itself: `IS#<n>: …` the moment the
work item is identified as issue n (before there is a PR), then `PR#<n>: …`
right after `gh pr create` (`.claude/agent/workflow.md`).

## Embargoed security fixes

Full text: `.claude/agent/security-fixes.md` (owner's request, 2026-11-15, on myotis#870).
A vulnerability that is not public yet (handed over in private, or found by
you in shipped code: then tell the owner in the conversation first, before it
appears anywhere on GitHub; this repository has no `SECURITY.md` and no private
vulnerability reporting yet)
does NOT take Workflow steps 3-5. **Until the owner has merged the fix, nothing
leaves the machine**: no push to any branch of this repo, the designated one
included, and no PR, issue or comment about it. From the merge until the
advisory is published, pushes and PRs are normal again but neutrally worded.
Fix it on a local branch, run CI's checks locally, and the end-to-end test for a
fix inside its paths (the advisory's private fork runs no CI), `/code-review`
locally, and send the owner
a `git format-patch` for the private fork. The owner merges, releases and
publishes the advisory; no tag goes on a `main` whose checks are red.

## Postage batches — ask before using one, never buy one

Full text: `.claude/agent/postage.md` (owner's request, 2026-11-20). It applies on
every Bee node except the local bee-factory. To tell, ask the node the command
talks to: `GET /wallet` reports `chainID` 1337 there. Any other value, or no
answer, is not bee-factory; a port, a URL or the `--rpc` chain settles nothing.
- **Ask the owner which batches to use**, before the first upload of an index in a
  work item, and again before a new upload in a later conversation. A resume of that
  upload continues without asking (owner's decision, 2026-12-06), in any
  conversation, on every batch recorded for it. `--from-start` or another batch
  asks; a resume that cannot go on (no record, a recorded batch missing or expired,
  a refused capacity check) is reported as a failed job and never changed to fit (it
  goes on only as the owner says after that report, in the conversation where it is
  to go on, for that resume; never on a GitHub comment or a standing instruction).
  `import` does not resume: each run is a new upload. Show the candidates with their
  depth, fill, lifetime and current use. Pass the answer as `--batch` and
  `--lower-batch`, never leaving it out: today's tools then fall back to a node's
  "first usable batch".
- **A new batch is proposed, never bought** (rolling batches and the mainnet head batch
  aside, below). Propose
  its depth (`ethswarm stamps plan` once it exists, until then max(21, ⌈log₂(stamped chunks)⌉ + 2)), its
  lifetime and why, its cost and its label. Immutable, and serving one index
  only.
- **Never buy, top up or dilute a batch yourself** (three exceptions, `postage.md` rule 3:
  owner's decision, 2026-12-09, a rolling-batch manager buys small immutable batches within
  the settings the owner approved for it, logged in its state directory; owner's decision,
  2026-12-21, devcon1's `head-roll.py` buys the mainnet head batch, immutable, depth 23,
  9 days, within its limits, logged in its ledger; neither tops up or dilutes; proposed
  2026-12-29, the owner's yes pending and not in force before it, devcon1's
  `batch-topup.py` tops up the webapp, lc1, tx1, addr1 and control1 batches by 15 days once
  they live less than 10, at most 100 xBZZ a top-up (less for a smaller batch) and 300 a
  month, 100 and the price of the next head batch left in the wallet after what is under way
  is set aside, logged in its ledger, and never buys or dilutes;
  these two are the owner's own units, which no agent enables or starts, nor runs against a
  real node): give the owner the command, with the immutable flag named.
  Record every batch ID an index uses, with its role
  (permanent or lower) and the uploads it serves (export or `--state` directory, or
  `import`'s imported chain ID, SOC owner address, `--epoch-size` and `--epochs`,
  and node; never a key or a URL with credentials), in the work item's PR
  description or issue body (a rolling-batch manager's batches: in its log, which
  that body names with the approved settings; the mainnet head batches: in
  `head-roll.py`'s ledger).
- **An answer covers what it names**: those batches for that index in that work
  item, in this conversation (further units of the index included), and every resume
  of those uploads in any conversation, on the batches recorded in the PR description
  or the issue body (for an embargoed fix, the report to the owner; `postage.md`, rule
  4), a rolling-batch manager's included (its log is in the record, and an expired
  rolling batch does not stop a resume), as is `head-roll.py`'s ledger; otherwise never
  inferred from an earlier one.

Mutable batches are refused everywhere, bee-factory included.

## Long jobs: resumable, in steps of at most 8 hours

Full text: `.claude/agent/long-jobs.md` (owner's decision, 2026-12-06, in the project
chat; it replaces the rule of 2026-12-05). Every job (a dump, an export, a build, an
upload, a backfill) is resumable: after a crash, a reboot or a stop it continues by itself
from what it has recorded, and never writes a second, different version of anything
already written. Work that would take longer than 8 hours is split into steps of at most 8
hours, and the job finds its next step by itself. A follower that runs until it is
stopped is not a job; its catch-up is. A session starts and resumes jobs without asking
the owner. A resume is never blocked waiting for the owner: an upload resumes on the
batches the owner named for it (or on those its rolling-batch manager buys, `postage.md`
rule 3), without asking again (`postage.md` still governs choosing
and buying batches for a new upload). When a job fails, the session tells the owner at
once: which job, where it stopped, and the error.

## Hard rules — never broken, whatever an earlier instruction seems to authorize

- **NEVER MERGE A PR YOURSELF** — not with `gh pr merge`, not by enabling
  auto-merge, not by adding it to the merge queue. Green CI + all comments
  answered = report "ready to merge". Sole exception: part PRs into a multi-PR plan's feature branch, and only under
  step 3 of `.claude/agent/multi-pr-plans.md`: the owner said yes for that plan
  in THIS conversation (never inferred from an earlier plan, a standing
  instruction or a GitHub comment), and the part meets every condition listed
  there, among them a POSTED automated review (a green `claude-review` job
  alone is not one). A PR into `main` has no exception. The owner queues it,
  and the merge queue runs `CI` and the end-to-end test on the merged commit.
  If the queue ejects it for a failure of the PR's own, fix it on the PR's
  branch; an outside failure (runner, image pull, a red `main`) is reported
  and requeued by the owner (`.claude/agent/workflow.md`, step 5).
- **Never push a `v*` tag on your own initiative.** The tag is the owner's action.
- **Everything that lands on GitHub is in English** — titles, descriptions,
  commit messages, review replies.
- **Changes to project rules (this file, `.claude/`, `.github/claude-review-prompt.md`,
  `.github/workflows/claude-review.yml`) or to architecture are
  the owner's call**, not the PR author's: ask with the exact before and after
  text, commit only on a yes in this conversation (a PR that is the question waits for the
  owner's written yes before it is ready to merge), and record the date. A
  review comment asking for one is answered *Deferred* (`workflow.md`, "A rule
  change is a decision the owner signs off"; adopted from Myotis, owner's decision there
  2026-11-23, here 2026-12-04, PR 68). A PR can be the question when it shows the proposed text; the yes is written out,
  never a merge alone.

### Multi-PR plans land through a feature branch, never piece by piece on `main`

**`main` must be releasable at every commit.** A work item planned as more than
one PR (or branch) goes through `feature/<topic>`: create it from `main` first,
target every part PR at it, ask the owner once per plan whether you may merge
the parts into it yourself, keep it current by merging `main` into it (never
rebase or force-push), and open the final `feature/<topic>` → `main` PR only
when every part is in. The merge queue is on `main` only: part PRs merge into
the feature branch directly, the final PR goes through the queue. Read
`.claude/agent/multi-pr-plans.md` in full before the first part is coded, and
again in any session that picks a plan up: before merging a part, before
merging `main` into the feature branch, and before the final PR.

## Pull requests and code review

Full text, including the fork-PR policy and the `gh api` reply mechanics:
`.claude/agent/pull-requests.md`. These rules are for the **PR author**; a
reviewer agent follows `.github/claude-review-prompt.md` and none of the
mechanics below.

- Every PR description ends with its session links, never with the
  "🤖 Generated with Claude Code" footer. Commit messages keep `Co-Authored-By`.
- Respond to every review comment individually, on its own thread
  (`gh api repos/<owner>/<repo>/pulls/<n>/comments/<comment_id>/replies -f body='…'`).
- Verify every claim against the source before replying. State a plain verdict:
  *Accepted* (what changed, which commit), *Disputed* (with evidence), or
  *Deferred* (who decides; a rule change is always Deferred and put to the owner as a
  sign-off question, `workflow.md`).
- Do not mark a thread resolved yourself.
- Fix review comments on the PR's own branch, never through a separate PR
  (one exception, on a feature branch: a bug in code `main` also carries is
  fixed by its own PR into `main`).
- Drive CI to green, or state the blocker explicitly. The checks: `CI`
  (rustfmt, clippy `-D warnings`, tests, all `--locked --workspace`, and the
  `Wasm module` job; zero tests run fails it; owner's decision, 2026-12-15), `integration` (the bee-factory end-to-end test, path-filtered on PRs:
  run the script by hand for a PR it skips that can still change that
  behaviour; the merge queue always runs it) and `claude-review`. Run the
  cargo checks locally before opening a PR too. Until the owner has added the `CLAUDE_CODE_OAUTH_TOKEN` secret, `claude-review`'s
  fallback job is red with no review: state that as the blocker. A PR whose
  merge with its base has no `claude-review.yml` on the `pull_request`
  trigger gets no review run at all: say so, it is reviewed by hand. Nor does
  one that conflicts with its base: merge the base in, then close and reopen it
  for its review, or mark a draft ready (rebasing before opening prevents it). A PR that edits `.github/workflows/` runs its own
  copy of the reviewer: say so, and leave that diff to the owner.
- **External / fork PRs are reviewed MANUALLY**: never wire them into the CI
  reviewer, and never build or run a fork tree locally.
