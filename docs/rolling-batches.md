# Rolling batches

Owner's decision, 2026-12-09 (`.claude/agent/postage.md`, rule 3, *Exception: rolling
batches*). A job whose records are needed only for a while (lc1's per-epoch postage
records, docs/lc1-postage.md, *Every epoch*; later state1's short slices and the head's
records) stamps them on small, short-lived immutable batches that it buys by itself,
instead of on a large batch the owner bought for the dataset. When the current batch runs
low it buys the next, switches to it, and lets the old one expire with what it holds.

## What the manager does (`src/rolling.rs`)

- **Settings** the owner approves per job: depth (17 to 20), lifetime at purchase (days, at
  most 14), label. The renewal margins have defaults: a new batch when the current one
  lives less than `--rolling-renew-days` (1) or its fullest bucket is `--rolling-renew-fill`
  (0.75) full.
- **Budget:** the node wallet (owner, 2026-12-09). It buys while the wallet holds the price
  and warns in its log once the wallet holds less than ten more purchases. Optional caps
  for 24 hours and the calendar month (UTC), and a floor the wallet keeps, exist for a job
  whose owner wants them (`--rolling-max-day`, `--rolling-max-month`, `--rolling-floor`).
- **Ledger:** `rolling-<dataset>.json` in the job's `--state` directory: the current batch,
  and every purchase with its number, label (`<label> #<n>`), batch ID, depth, amount,
  cost, time and status. The work item's PR or issue names this file.
- **Resumable:** a purchase is recorded `pending` before the node is asked and `bought`
  after. A run that finds a pending one looks its label up among the node's batches:
  found, bought; not found, `unknown`, counted as spent, never asked for again. A crash
  costs at most one batch more.
- **Refusals:** a purchase the wallet or a cap refuses is no failure while the current
  batch still takes records (an hour left, two free chunks in its fullest bucket): the job
  warns and goes on. Once it does not, the job fails and says why.
- **A guard:** never two purchases within `--rolling-min-gap-hours` (6): settings that do
  not fit, or a node that misreports its batches, cannot buy again and again. A purchase it
  holds back is a refusal like the others.
- It never tops up or dilutes. Every batch is immutable; a node that reports one as mutable
  is an error.

## Using it

```
ethswarm follow … --datasets lc1 --lc1-postage <batch>… \
  --lc1-postage-every-epoch --rolling-depth 19 --rolling-days 4 \
  --rolling-label "eth2swarm lc1 gnosis postage rolling"
```

## Sizing (Gnosis postage proofs, 2026-12-09)

A record of every epoch is about ten chunks (the postage object and its SOC), 1,080 epochs a
day: some 10,000 chunks a day. A depth 17 batch has buckets of 2 chunks and would fill a bucket in
hours; depth 19 has 8 per bucket, room for about five days. At 4 days a batch and the
price of 2026-12-09 (211,554 PLUR) a batch costs about 0.77 xBZZ: about 0.19 xBZZ a day,
about 6 a month.

## Funding the wallet

The release's config names the wallet (`funding.wallet`: `address`, `label`, `perDay`).
The explorer's settings show its xBZZ and xDAI and the days it lasts at `perDay` (through
an RPC the visitor chose, or the visitor's connected wallet), and anyone can send it xBZZ
from their wallet: a plain token transfer to the node.
