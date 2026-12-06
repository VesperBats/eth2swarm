# Long jobs — resumable, in steps of at most 8 hours

> The owner's decision of 2026-12-06, in the project chat; it replaces the rule of
> 2026-12-05. `CLAUDE.md` (the always-loaded core) keeps a summary and points here.

Every job (a dump, an export, a build, an upload, a backfill) is resumable: after a crash,
a reboot or a stop it continues by itself from what it has recorded, and never writes a
second, different version of anything already written. Work that would take longer than
8 hours is split into steps of at most 8 hours, and the job finds its next step by itself.

A session starts and resumes jobs without asking the owner, and is never blocked waiting
for the owner. When a job fails, it tells the owner at once: which job, where it stopped,
and the error.
