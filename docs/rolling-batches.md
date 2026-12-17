# Rolling batches

Owner's decision, 2026-12-09 (`.claude/agent/postage.md`, rule 3, *Exception: rolling
batches*, PR 130). A job whose records are needed only for a while (lc1's per-epoch postage
records, docs/lc1-postage.md, *Every epoch*; later state1's short slices and the head's
records) stamps them on small, short-lived immutable batches that it buys by itself,
instead of on a large batch the owner bought for the dataset. When the current batch runs
low it buys the next, switches to it, and lets the old one expire with what it holds.

## What the manager does (`src/rolling.rs`)

- **Settings** the owner approves per job, each named on the command line: depth (17 to
  20, `--rolling-depth`), lifetime at purchase (days, at most 14, `--rolling-days`), label
  (`--rolling-label`). The lifetime is turned into blocks of the chain the node buys on,
  `--rolling-block-secs` (5, Gnosis Chain; 1 on bee-factory), never the followed chain's
  `--slot-secs`. The renewal margins have defaults: a new batch when the current one
  lives less than `--rolling-renew-days` (1) or its fullest bucket is `--rolling-renew-fill`
  (0.75) full.
- **Budget:** the node wallet (owner, 2026-12-09). It buys while the wallet holds the price
  and warns in its log once the wallet holds less than ten more purchases. Optional caps
  for 24 hours and the calendar month (UTC), and a floor the wallet keeps, exist for a job
  whose owner wants them (`--rolling-max-day`, `--rolling-max-month`, `--rolling-floor`).
- **Ledger:** `rolling-<dataset>.json` in the job's `--state` directory: the current batch,
  and every purchase with its number, label (`<label> #<n>`), batch ID, depth, amount,
  cost, time and status. The work item's PR description or issue body names this file.
- **Never waits:** the purchase runs in a task of its own; a new batch is switched to on a
  later call, once the node finds it usable. While no batch can take records, a
  short-lived record is dropped with a warning; the dataset's other records, and the
  other datasets, never wait for a purchase.
- **Resumable:** a purchase is recorded `pending` before the node is asked and `bought`
  after; answers that mean nothing was sent (400 to 405, 429) make it `refused`, which
  spends nothing and holds the next purchase back 10 minutes only. No purchase starts
  while one is pending. A run that finds a pending one looks for it among the node's
  batches: by its label, or as the one batch no purchase names, of its depth and lifetime,
  labelled `recovered` or not at all (a node that learns of a purchase from the chain
  alone), and bought at or after the block the node was at when asked. Not found within
  the request's 10 minutes and 15 more, it is `unknown`, counted as spent, never looked for
  again. A crash costs at most one batch more.
- **Block time:** the node's chain settles it: on Gnosis Chain (100) only 5 s is
  accepted, on bee-factory (1337) any, and on any other chain nothing is bought; checked
  at the first call and again at every purchase, before the block time is used.
- **A wallet that does not answer** (`GET /wallet` fails, a 4xx or a malformed answer
  included): the current batch is still used; the node is asked again at most once a
  minute, and no purchase starts until it answers (issue 177).
- **A node that cannot be asked** (transport, 5xx) says nothing of a batch: never a reason
  to buy, nor to give up a bought batch. A current batch found healthy in the last 10
  minutes is still used meanwhile. One the node answers "not usable" for over 15 minutes (from its
  purchase and from the first such answer of the run), or reports mutable, is `failed`.
- **Refusals:** a purchase the wallet (xBZZ, or under 0.001 xDAI for gas), a cap, a price
  of 0 or the gap refuses is no failure while the current batch still takes records (an
  hour left, two free chunks in its fullest bucket): the job warns and goes on. Once it
  does not, the short-lived records are dropped, with a warning each, until a batch can
  take them; the session reports that to the owner at once.
- **A guard:** never two purchases within `--rolling-min-gap-hours` (6, the least the rule allows):
  settings that do not fit, or a node that misreports its batches, cannot buy again and
  again. A refused purchase does not count.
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
price of 2026-12-09 (211,554 PLUR) a batch costs about 0.77 xBZZ. With the default
renewal a day before its end (and the 0.75 fill margin about as soon), a batch serves some
three days: about 0.26 xBZZ a day, about 8 a month. That is the `perDay` for the release.
Depth 17 and 18 renew within minutes or hours at that load, which the 6-hour gap turns into
dropped records: use 19 or 20.

## In the funding table

A rolling batch shows in the explorer's funding table through the Gnosis writer's batch list
(docs/lc1-postage.md, *Batch lists*): a `ledger` entry in its `--lc1-postage-list` file stands
for the ledger's current batch, marked rolling, so each new batch shows within the hour and
the page offers no top-up for it.

## Funding the wallet

The release's config names the wallet (`funding.wallet`: `address`, `label`, `perDay`).
The explorer's settings show its xBZZ and xDAI and the days it lasts at `perDay` (through
an RPC the visitor chose, or the visitor's connected wallet), and anyone can send it xBZZ
from their wallet: a plain token transfer to the node's wallet (owner's decision,
2026-12-09; docs/explorer-funding.md). That wallet is a hot key on the publisher's machine
and pays whatever the node buys: the page says so, and promises nothing more.
