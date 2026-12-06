# Long jobs — a job that runs longer than 8 hours must resume

> The owner's decision of 2026-12-05 (said in the project chat; signed off on PR 82
> on 2026-12-05, in writing in the project chat after its merge). The worst-place check
> and the split job's own restart point: the owner's written yes of 2026-12-05 in the
> project chat, to the questions the last review of PR 82 raised (the worst place is now
> sought within each phase). The check in each phase, the estimate from a measured rate,
> split jobs held to every bullet, and the batch wording: the owner's written yes of
> 2026-12-05 in the project chat, to the proposals of PR 92's review. The wording of
> commit ace45f8, with the internal review's fixes (what a phase is, the worst place within
> each phase, what a stop loses) and the journal as the default: the owner's written yes
> of 2026-12-05 in the project chat, asked on PR 97. Every change after ace45f8, made in
> answer to PR 97's reviews (among them the journal as a record, what a unit and a stop's
> loss are, the slowest sample, when the check and the estimate are made again, an
> upload's rate, the design's reason for a longer unit, the note on how a resume went, a
> split job's check per kind of step), and the node an upload's estimate is measured
> against: the owner's written yes of 2026-12-05 in the project chat, to the text of
> a088497 and the node, asked on PR 97. No start or resume is put to the owner first: the
> owner's decision of 2026-12-06, in the project chat.
> `CLAUDE.md` (the always-loaded core) keeps a summary and points here.

**Scope.** A job that ends, and can run longer than 8 hours on the machine it will run on,
with its full input: a dump, an upload, a backfill, an index build, a long measurement. A
service that runs until it is stopped (a follower, a follow loop) is not a job here while
it follows; its backfill or catch-up before that, when it can run longer than 8 hours, is.
A job must be resumable: after a crash, a reboot or a stop, it finds its place by itself
and continues from there, and a stop loses at most 8 hours of wall-clock time (each worker
at most what it did since the last record that survives the stop). A start point a person
or a session reads from a log and passes by hand is not a resume. A phase is a stretch of
the job with its own resume behaviour (a fetch, a build, an upload), whether it records
anything or not; a unit is the work between one record and the next. What a stop loses is
everything the resume does again: the work since the last record that survives the stop,
which includes earlier work a phase throws away (a build that removes the fetch's
checkpoint loses the fetch too). The 8-hour limit applies to that loss, phase by phase.

- **What is finished is recorded.** Either a state file, replaced atomically (written to
  a temporary file, synced, renamed) after each unit of work, or output that itself shows
  what is finished (a finished range file, the last record written), which the resume
  reads. On resume the job checks that record against the data it describes (the output
  it truncates to, or the input it continues from), and that the output it keeps is whole
  (no record cut off, no range with only some of its files).
- **A unit is bounded.** The default is a journal: the job records its progress regularly,
  every few minutes where that is cheap, as one of the records above (an appended journal
  is such a record: checked against the data, its last entry whole, and not part of the
  output the next bullet compares), and a stop loses only what came after the last record
  it keeps. A unit longer than a few minutes is for a phase where recording partway is
  costly (an in-memory build); the design says why. No stop loses more than 8 hours,
  counted from the last record that survives it. With parallel work, each worker loses at
  most its own work since its last surviving record.
- **A resume never writes a second version of anything already written, and ends where
  an uninterrupted run ends.** What it writes again is byte-identical; a record whose
  content depends on when it is built (a head, an origin) is saved in the state before it
  is written, then written again unchanged. Its finished output is an uninterrupted run's,
  apart from such records and from copies a redone unit writes again (an export log may
  list one twice). Re-stamping a redone unit's chunks is fine; a measurement keeps its
  finished units and redoes only the interrupted one.
- **Its resume is checked in each phase.** Its design says, for each phase of the job,
  what is recorded and the most a stop there loses. Before its first long run, a test or a
  manual check interrupts it once in each phase, where a stop there loses most (just
  before its next record, or late in a phase that records nothing), resumes it, and shows
  what the resumed run did again; that must be no more than the design says. The loss in
  hours is estimated, not timed to the minute: measure the rate on a sample of the work
  (blocks, chunks, records) where it is slowest, on the machine the job runs on, and
  extrapolate to the most a stop redoes. For an upload the rate is that of the node it
  talks to. The check is made again when the resume code changes; the estimate when the
  machine it was measured on changes, for an upload when the node changes, or for an input
  whose slowest stretch may be slower than the one sampled (another chain, a later range,
  a higher slice level). The work item's PR or issue says which check, where it
  interrupted, what was redone, how it went (where it ended, and that its output is an
  uninterrupted run's), and the estimate with its sample, machine and, for an upload,
  node. For an upload that check runs on bee-factory, or on batches the owner approved
  under `postage.md`.
- **Uploads follow `postage.md`** on resume like on start: a later conversation asks for
  the batches again before it continues.
- **A job that does not meet this** is made to meet it, or split into steps that are each
  short enough to run again (under 8 hours), before its long run. A session starts and
  resumes a job without putting the run to the owner first; an upload still asks for its
  batches under `postage.md` (owner's decision, 2026-12-06). A split job is a resumable job whose units are its steps: it finds its next step from the
  record by itself, every bullet above applies to it (its check interrupts each phase of
  each kind of step), and a change saying it meets this is put to the owner, as below. A
  split whose next step a person or a session picks by hand is not such a split.

Whether a job the runbook describes meets this is said in `docs/runbook.md`, at its step,
with the conditions it depends on (flags, a check still to do). A session checks those
conditions before it relies on the verdict. A change that says a job now meets this is put
to the owner in its PR, with the evidence, like a change to this file.
