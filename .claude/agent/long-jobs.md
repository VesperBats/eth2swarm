# Long jobs — a job that runs longer than 8 hours must resume

> The owner's decision of 2026-12-05 (said in the project chat; signed off on PR 82:
> pending). `CLAUDE.md` (the always-loaded core) keeps a summary and points here.

**Scope.** A job that ends, and can run longer than 8 hours on the machine it will run on,
with its full input: a dump, an upload, a backfill, an index build, a long measurement. A
service that runs until it is stopped (a follower, a follow loop) is not a job here while it
follows; its backfill or catch-up before that, when it can run longer than 8 hours, is. A job
must be resumable: after a crash, a reboot or a stop, it finds its place by itself and
continues from there, and a stop loses at most 8 hours of wall-clock time (each worker at
most its unit in progress). A start point a person reads from a log and passes by hand is
not a resume.

- **What is finished is recorded.** Either a state file, replaced atomically (written to
  a temporary file, synced, renamed) after each unit of work, or output that itself shows
  what is finished (a finished range file, the last record written), which the resume
  reads. On resume the job checks that record against the data it describes (the output
  it truncates to, or the input it continues from), and that the output it keeps is whole
  (no record cut off, no range with only some of its files).
- **A unit is bounded.** No unit runs longer than 8 hours, so no stop costs more. With
  parallel work, at most the units in progress are redone, one per worker.
- **A resume never writes a second version of anything already written, and ends where
  an uninterrupted run ends.** What it writes again is byte-identical; a record whose
  content depends on when it is built (a head, an origin) is saved in the state before it
  is written, then written again unchanged. Its finished output is an uninterrupted run's,
  apart from such records and from copies a redone unit writes again (an export log may
  list one twice). Re-stamping a redone unit's chunks is fine; a measurement keeps its
  finished units and redoes only the interrupted one.
- **Its resume is checked.** Its design says how it resumes, and a test or a manual check
  interrupts it once and resumes it before its first long run. That holds until the resume
  code changes; the work item's PR or issue says which check and how it went. For an
  upload that check runs on bee-factory, or on batches the owner approved under
  `postage.md`.
- **Uploads follow `postage.md`** on resume like on start: a later conversation asks for
  the batches again before it continues.
- **A job that does not meet this** is split into steps that are each short enough to run
  again (under 8 hours), with the finished ones recorded as above, or put to the owner
  before each start or resume. The owner's answer covers that run, in that conversation,
  like a batch answer under `postage.md`.

Whether a job the runbook describes meets this is said in `docs/runbook.md`, at its step,
with the conditions it depends on (flags, a check still to do). A session checks those
conditions before it relies on the verdict. A change that says a job now meets this is put
to the owner in its PR, with the evidence, like a change to this file.
