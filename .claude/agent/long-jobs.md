# Long jobs — resumable, in steps of at most 8 hours

> The owner's decision of 2026-12-06, in the project chat; it replaces the rule of
> 2026-12-05. `CLAUDE.md` (the always-loaded core) keeps a summary and points here.

Every job (a dump, an export, a build, an upload, a backfill) is resumable: after a crash,
a reboot or a stop it continues by itself from what it has recorded, and never writes a
second, different version of anything already written. Work that would take longer than
8 hours is split into steps of at most 8 hours, and the job finds its next step by itself.
A follower that runs until it is stopped is not a job; its catch-up is.

A session starts and resumes jobs without asking the owner. A resume is never blocked
waiting for the owner: an upload resumes on the batches the owner named for it (or on
those its rolling-batch manager buys, `postage.md` rule 3), without asking again (`postage.md` still governs choosing and buying batches for a new upload).
When a job fails, the session tells the owner at once: which job, where it stopped, and
the error.
