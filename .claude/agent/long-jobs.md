# Long jobs — a job that runs longer than 8 hours must resume

> The owner's decision of 2026-12-05 (said in the project chat; signed off on PR 82:
> pending). `CLAUDE.md` (the always-loaded core) keeps a summary and points here.

**Scope.** A job that can run longer than 8 hours on the machine it will run on, with its
full input: a dump, an upload, a backfill, an index build, a long measurement. It must be
resumable: after a crash, a reboot or a stop, it continues from where it stopped, and a
stop loses at most 8 hours of wall-clock time (each worker at most its unit in progress).

- **What is finished is recorded.** Either a state file, replaced atomically (written to
  a temporary file, synced, renamed) after each unit of work, or output that itself shows
  what is finished (a finished range file, the last record written), which the resume
  reads. On resume the job checks that record against the output already written.
- **A unit is bounded.** No unit runs longer than 8 hours, so no stop costs more. With
  parallel work, at most the units in progress are redone, one per worker.
- **A resume never writes a second version of anything already written, and ends where
  an uninterrupted run ends.** What it writes again is byte-identical; a record whose
  content depends on when it is built (a head, an origin) is saved in the state before it
  is written, then written again unchanged. Its finished output is an uninterrupted run's,
  apart from such records and from copies a redone unit writes again (an export log may
  list one twice). Re-stamping a redone unit's chunks is fine; a measurement keeps its
  finished units and redoes only the interrupted one.
- **It is checked once.** Its design says how it resumes, and before the long run a test
  or a manual check interrupts it once and resumes it. The work item's PR or issue says
  which, and how it went. For an upload that check runs on bee-factory, or on batches the
  owner approved under `postage.md`.
- **Uploads follow `postage.md`** on resume like on start: a later conversation asks for
  the batches again before it continues.
- **A job that does not meet this** is split into steps that are each short enough to run
  again (under 8 hours), with the finished ones recorded as above, or put to the owner
  before it starts.

**Jobs that predate the rule** (`docs/runbook.md`, as of 2026-12-05):
- Step 1, the full `erigon-trace-export` (0.5 to 1 day): split into 2,000,000-block ranges
  that are short enough to run again, but nothing records the finished ones: the loop logs
  only a range that fails, and a reboot or a kill logs nothing, so only the range files on
  disk show the place. It does not meet the rule: the next session to start or resume it
  puts it to the owner, or first makes the loop skip the ranges whose files are complete.
- Step 2, the full `addr-import` backfill: resumes by slice, but a level-16 slice takes 1
  to 27 hours on the nuc. It does not meet the unit bound: the next session to start or
  resume it puts it to the owner.
- Step 4, `addr-upload`: meets it (`uploaded.json`, saved at least every 2,048 records).

On a multi-PR plan's feature branch the file arrives when `main` is merged into it
(`multi-pr-plans.md`, step 4). The rule binds the branch's part PRs before that too: the
owner's decision of 2026-12-05 was made for M5's dump and upload on such a branch.
