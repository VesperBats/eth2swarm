# Workflow — the mandatory steps, in full

> Adopted from the Myotis repository (`biafra23/myotis`, `.claude/agent/workflow.md`
> at commit `c99c1df1`) on 2026-11-16 at the owner's request, with what is
> specific to that repository (its builds, releases and artifact workflows)
> removed. The owner rulings cited with a date were made there and
> carry over; `myotis#<n>` is an issue or PR of that repository.
> `CLAUDE.md` (the always-loaded core) keeps a summary and points here.
> "Next section" in this text means `multi-pr-plans.md`; "the rules below" / "PR-description rules" mean `pull-requests.md`.

## Workflow — the mandatory steps for EVERY work item

Every change to this repository goes through this sequence, in order, with **no
step skipped and none treated as optional or "only if asked"**:

1. **Code** — make the change on the designated branch (an embargoed security
   fix: a local branch, never pushed; `security-fixes.md`).
2. **Review** — first **rebase onto the base** (owner's decision,
   2026-12-04, after PR 69): `git fetch origin && git rebase origin/main`
   (or `origin/feature/<topic>` for a part), so the PR opens without a conflict and the review reads
   the tree the PR will show. GitHub runs no `pull_request` workflow while
   a PR conflicts with its base, and a later push is no event
   `claude-review` runs on, so a PR opened with a conflict never gets its
   review. Only a branch that is no PR's head yet is rebased (`git push
   --force-with-lease` if it was pushed before), never `feature/<topic>`.
   A branch that holds merges of anything but its base gets the base
   merged in instead, since a rebase would replay those commits as its
   own. An open PR's branch is never rebased: if it conflicts, merge the
   base in, then close and reopen it for its review, or for a draft mark
   it ready, which starts the review (`claude-review` skips drafts). If
   the base moves again before the PR opens, rebase and review again.
   Then run the internal code review on the diff (the `code-review`
   skill / `/code-review`) and address what it finds before going further.
   It reviews **the whole diff the PR will show**, against the PR's base
   (`/code-review medium <base>...HEAD`, the base being `origin/main` or
   `origin/feature/<topic>`), run **from the PR's own worktree**, never from
   a checkout other sessions share, whose working tree holds their changes.
   At level `medium` or higher: `low` returned "(none)" within seconds on
   whole milestones, and once over another session's files (PRs 62 to 64,
   2026-12-04), which is no review. A run with no result, or one that read
   only part of the diff, is run again on the rest. A later push to an open
   PR is reviewed before the push, at the same level, on the commits it
   adds (`<previous head>..HEAD`). When those include a merge of the base,
   the base's commits are not yours to review: review your own commits on
   their own and the merge's conflict resolution (`git show --remerge-diff
   <merge>`), never the merged range. The PR
   description says the level, the range and what the review found (owner's
   decision, 2026-12-04, PR 68: the internal review comes before the PR,
   every time, at this level and on this range).
3. **PR** — open a pull request. This is the default next step after review, not
   a separate request the user has to make. (Follow the PR-description rules
   below: English, the session link as the last line.) Its base is `main` for a
   single-PR work item, and the feature branch for a part of a multi-PR plan
   (next section).
4. **Wait for review comments** — and make sure they REACH you. In the desktop
   app, immediately after `gh pr create` returns, switch the app's PR monitor
   on for that PR: `mcp__ccd_pr__set_monitor` with the PR's URL, `auto_fix:
   true`, `address_comments: true`. It is PER PR and OFF by default — the app
   has no global switch — so a PR opened without this call never wakes the
   session for its review comments or CI failures, and the owner ends up
   typing "please address the comment" for each one (owner ruling,
   2026-10-09, after a day of exactly that; a memory note had not made it
   stick, which is why it is here, in the step every PR goes through).
   **In a claude.ai/code cloud session**, the same moment calls
   `subscribe_pr_activity` (owner, repo, PR number) — that IS the session's
   Auto-fix switch, and it is per PR and off by default there too. Do it
   **without asking and without telling the owner to flip Auto-fix in the
   UI**: this paragraph is the owner's standing, explicit request to turn on
   auto-fix for EVERY PR a session opens in this repo (owner ruling,
   2026-11-10, myotis#745, after cloud sessions began stopping at "PR created" and
   asking for the toggle). If the result says another Claude session already
   watches the PR, this session gets no events: say so in the report, naming
   that session, instead of reporting this session as watching it. Any other
   host: use whatever it offers to watch a PR. Then wait
   for CI + review feedback; do not consider the task done at "pushed".
   **The monitor is not enough on its own** (owner's decision, 2026-12-04,
   PR 68). On 2026-12-04 it delivered no
   event for the `claude-review` comments of PRs 62 to 65: three sessions
   found them by hand, minutes late, and two had already ended their turn.
   So, before any turn ends while one of your PRs is open, and first thing
   in any turn that resumes one, look for yourself:
   ```bash
   scripts/pr-feedback.sh <n>
   ```
   It prints the newest `claude-review` runs for the PR with the commit
   each one read and the jobs of any that did not succeed (the review runs when the PR is opened or reopened,
   never on a push, so its check is not on a later head), every unresolved
   review thread whose newest comment is not yours, and every top-level
   comment or submitted review body by someone else, marking `new` those
   created or edited after your last top-level comment. The reviewer's
   summary is among them; it gets one top-level answer quoting each of its
   points (`pull-requests.md`), so a summary you never quoted waits for
   you, as does any item marked `new` (a question from the owner too). A
   reply by anyone else, the reviewer included, answers nothing. Sessions
   here post under the owner's own login, and the script cannot tell the
   two apart: every comment under that login counts as yours. Its last
   section lists every one without the Claude Code footer or a session
   link (and the three newest with one); one you did not write is the
   owner's and waits for you, and a question asked before it has lost its
   `new` mark.
   Resolved threads whose newest comment is not yours are listed before that,
   marked `new` when that comment is newer than your own last comment:
   answer one you never answered or that was continued after it was
   resolved (GitHub does not say when it was resolved). If anything waits
   for you, step 5 starts now, in this turn. If the newest run for the PR
   is still in progress, the turn may end, saying so: the next wake,
   whatever it is, begins with the script. A run that completed but posted neither inline
   comments nor a summary, or one whose `Fallback review` job is red, is a
   blocker (below).
5. **Address the PR comments** — drive the PR to green and answer every review
   comment per the rules below, then keep watching until it is merged or closed.
   **MERGING IS THE OWNER'S ACTION — NEVER MERGE A PR YOURSELF** (owner ruling,
   2026-08-31), no matter what earlier instructions seem to authorize. Green CI +
   all comments answered = report "ready to merge" and keep watching; the merge
   itself is the owner's. The one exception is a part PR into a multi-PR plan's
   feature branch, and only when the owner said yes to the question in step 3
   of the next section for that plan; a PR into `main` has no exception.
   A PR into `main` lands through the merge queue (owner's request,
   2026-11-25, as in Myotis): adding it to the queue ("Merge when ready", or
   `gh pr merge` while the queue is on) is the owner's merge, never yours.
   The queue runs `CI` and the bee-factory end-to-end test on the commit
   `main` will become, with every PR queued ahead of it, the e2e test
   whatever the PR touches. If it takes the PR out of the queue, find the
   run: the removal event on the PR's timeline links it, or `gh run list
   --event merge_group` (the queue's runs are on
   `gh-readonly-queue/main/pr-<n>-…`, not on the PR's head, whose checks stay
   green). Then decide from that run whether the failure is the PR's own,
   alone or together with the entries queued ahead of it. It is not when a
   check never reported (a starved runner, a timeout), when the stack failed
   outside the tree (an image pull, bee-factory not starting, Docker Hub
   limits: what `integration.yml`'s weekly run is there to catch), or when
   `main` fails the same check without this PR. Then say so, with the run,
   and ask the owner to queue it again; where `main` itself is broken, its
   fix is a separate PR into `main` first, never a commit on this PR. Only
   a failure that is the PR's own makes you merge `main` into the branch
   (the queue built the PR on top of the entries ahead of it), fix it there,
   and report it ready again. For the final PR of a multi-PR plan that
   merge and its fix follow `multi-pr-plans.md` step 4.

**Report a blocker at once** (owner's decision, 2026-12-04, PR 68). When a step of
this workflow cannot be done, tell the owner in the same turn, naming the
step and what they can do about it, and carry on with what does not depend
on it. Blockers include: a permission check that refuses a push, a
`gh pr merge` into a feature branch, or a PR monitor; a `claude-review` that
ended without posting, or whose fallback job is red; a red check that is not
the PR's own; a PR monitor that reports another session watching the PR.
Never leave one for the owner to find in the PR.

Short form: **code → review → PR → wait for review comments → address them.**
Do not stop at "pushed" and do not ask whether to open the PR or run the review —
they are part of the work item. The only time to skip the PR is when the user
explicitly says not to open one.
An embargoed security fix (a vulnerability that is not public yet) takes
`security-fixes.md` instead of steps 3 to 5: no PR and no push before the
owner has merged the fix.

### The session title carries the issue and the PR number

The session renames ITSELF (`mcp__ccd_session_mgmt__set_session_title`,
`session_id: "self"`) at two moments, without being asked, keeping the rest of
its title (owner's request, 2026-10-09):

- `IS#<n>: <title>` the moment the work item is identified as issue n — the
  user names it, or the task is to fix it. Several issues: the one the PR will
  close.
- `PR#<n>: <title>` right after `gh pr create` returns the number. The PR prefix
  REPLACES the issue prefix — the PR is the later, more specific handle, and
  the issue number is in the PR body. A multi-PR plan carries the part PR
  currently being driven; the earlier parts are the other PRs based on
  `feature/<topic>` (next section).

Why: the desktop app shows one session per sidebar row, and the owner finds a
row by the number of its GitHub thread. A title the owner typed makes the app
ask them to approve the rename (an app-generated one is replaced silently) —
ask anyway, that is the point. Bypass-permissions mode renames without asking;
an unattended session (scheduled, remote-triggered) is declined — a decline is
fine, say so in the report, do not retry. A subagent cannot rename the session
it runs in; the main session does it. Outside the desktop app (a plain `claude`
terminal, CI) there is no session title and this rule is inapplicable.

## A job that runs longer than 8 hours must resume

Owner's decision, 2026-12-05 (said in the project chat; signed off on PR 82:
pending). A job that can run longer than 8 hours on the machine it will run on,
with its full input (a dump, an upload, a backfill, an index build, a long
measurement), must be resumable: after a crash, a reboot or a stop, it continues
from where it stopped instead of starting over.

- It keeps its progress in a state file, replaced atomically (written to a
  temporary file, synced, renamed) after each unit of work it has finished, so
  at most one unit is redone; on resume it checks the state file against the
  output already written.
- A resumed run produces the same result as one uninterrupted run: the same
  content and addresses (root references, index files, records). Re-stamping a
  redone unit's chunks is fine; a measurement keeps its finished units and redoes
  only the interrupted one.
- Its design says how it resumes, and before the long run a test or a manual
  check interrupts it once and resumes it. For an upload that check runs on
  bee-factory, or on batches the owner approved under `postage.md`.
- Resuming an upload follows `postage.md` like starting one: a later
  conversation asks for the batches again before it continues.
- A job that cannot be resumed is split into resumable steps, or put to the
  owner before it starts.

## A rule change is a decision the owner signs off

Adopted from the Myotis repository (owner's decision here, 2026-12-04,
PR 68, which also widened its scope to all of `.claude/` and the reviewer's
prompt and workflow; owner's decision there, 2026-11-23, made after a rule about who tags changed
without the owner deciding it: it came in as the fix of a review finding,
myotis#485). It covers the project rules (`CLAUDE.md`, everything under
`.claude/`, `.github/claude-review-prompt.md`,
`.github/workflows/claude-review.yml`) and architecture.

1. **Ask.** Put each rule change to the owner as an explicit question
   (`AskUserQuestion` where the host has it; elsewhere a question in the chat,
   and stop until it is answered). It shows the exact before and after text
   and why, including when a review asked for it. An unattended session
   (scheduled, remote-triggered) does not commit the change: it reports the
   proposed before/after text to the owner as the question, and stops there.
   A pull request can be that question (owner's decision, 2026-12-04, PR
   68), when its description shows the proposed text and why; the owner's
   yes is then written out, in the conversation or as a comment on the PR.
   A merge alone is no yes.
2. **Commit only on a yes in THIS conversation**, never inferred from a
   standing instruction, an earlier release, a review comment or a merged PR.
   A PR that is the question carries the proposed commits before the yes;
   then the yes is the owner's own, written in the conversation or on the
   PR, and the PR waits for it (and for its record, step 3) before it is
   ready to merge.
   An answer that changes the text is asked again with that text.
3. **Record it.** The rule says `(owner's decision, <date>)`; the commit
   message and the PR description say the owner signed off, and when.

It covers new, removed and reworded rules, and every "clarification" that
fills a gap (naming an actor the rule left unnamed is one). Only a verbatim
move needs no question; the PR says it is verbatim. A reference that a rename
in the same PR forces (the old path no longer exists) needs no question
either; the PR lists each one. A review comment proposing
a rule change is answered *Deferred* and becomes such a question; it is never
applied first.

**When in doubt who decides, ask.** If it is unclear whether a decision or an
action is the owner's or the agent's (a rule that names no actor, two rules
that seem to disagree, a case no rule covers), ask the owner before acting.
Do not fill the gap with the author's judgment, a reviewer's suggestion or
what an earlier session did. When the answer is a lasting rule, it becomes a
rule change under this section.
