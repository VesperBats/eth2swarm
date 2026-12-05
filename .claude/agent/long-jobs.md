# Long jobs — a job that runs longer than 8 hours must resume

> The owner's decision of 2026-12-05 (said in the project chat; signed off on PR 82:
> pending). `CLAUDE.md` (the always-loaded core) keeps a summary and points here.

**Scope.** A job that can run longer than 8 hours on the machine it will run on, with its
full input: a dump, an upload, a backfill, an index build, a long measurement. It must be
resumable: after a crash, a reboot or a stop, it continues from where it stopped, and a
stop loses at most 8 hours of work.

- **What is finished is recorded.** Either a state file, replaced atomically (written to
  a temporary file, synced, renamed) after each unit of work, or output that itself shows
  what is finished (a finished range file, the last record written), which the resume
  reads. On resume the job checks that record against the output already written.
- **A unit is bounded.** No unit runs longer than 8 hours, so no stop costs more. With
  parallel work, at most the units in progress are redone, one per worker.
- **A resume never writes a second version of anything already written.** What it writes
  again is byte-identical; a record whose content depends on when it is built (a head, an
  origin) is saved in the state before it is written, then written again unchanged.
  Re-stamping a redone unit's chunks is fine; a measurement keeps its finished units and
  redoes only the interrupted one.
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
  that are short enough to run again, but the finished ranges are recorded only in a log
  line, so a reboot loses the place. It does not meet the rule: the next session to start
  it puts it to the owner, or first makes the loop skip finished ranges.
- Step 2, the full `addr-import` backfill: resumes by slice, but a level-16 slice takes 1
  to 27 hours on the nuc. It does not meet the unit bound: the next session to start it
  puts it to the owner.
- Step 4, `addr-upload`: meets it (`uploaded.json`, saved at least every 2,048 records).

The rule binds a multi-PR plan's feature branch once `main` is merged into it
(`multi-pr-plans.md`, step 4); until then its part PRs follow it as the owner asked.
