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

## The head batch on mainnet (`scripts/mainnet/head-roll.py`)

Owner's decision, 2026-12-21 (`.claude/agent/postage.md`, rule 3, *Exception: the mainnet
head batch*). The mainnet head publisher (`e2s-mainnet-head` on devcon1) stamps its records
on one batch, `$DIR/batch-head` (on devcon1 `/data/e2s/eth2swarm-mainnet/batch-head`), which fills with each block's body and
receipts (about 0.66 M chunks a day uncompressed, about 0.22 M with zstd, on since 2026-12-24;
docs/mainnet-run.md), and with addr1's tip index once that is on (`ADDR_TIP=1`,
docs/address-index.md, *Tip index*: about 0.08 M more), and used to need the owner to buy
the next one in time. `head-roll.py` is a separate script, not `src/rolling.rs`: the head
reads its batch once at start, so a new batch means a restart, and its batches are larger
and longer-lived than a rolling batch may be.

- **When:** hourly (`e2s-head-roll.timer`). A new batch when the head batch's fullest
  bucket is at least 75 % full (96 of 128 at depth 23), it lives less than 2 days more, or
  the node does not know it and the lifetime it had when last seen (kept in the ledger) has
  run out. A node that is behind answers 404 too: a batch that should still live is mailed,
  not bought for, and so is one the script never saw alive.
- **What:** immutable (the `immutable: true` header), depth 23, 9 days at the price
  of the purchase (`GET /chainstate`'s `currentPrice` × 155,520 blocks of 5 s), labelled
  `eth2swarm mainnet head #<n>`. At the price of 2026-12-09 (211,554 PLUR) that is about
  27.6 xBZZ.
- **Limits:** at most 40 xBZZ a purchase, at least 5 days between purchases (a refused one
  does not count, a lost one does), at most 160 xBZZ in a calendar month (UTC), 100 xBZZ always
  left in the wallet, after what unsettled top-ups of `batch-topup.py` (below) of the last 36 hours may still take is
  set aside (both proposed on 2026-12-29; 500 and nothing set aside before), and 0.001 xDAI for gas. A node on any chain but 100 buys nothing.
- **Ledger:** `$DIR/head-roll/ledger.json` (on devcon1 `/data/e2s/eth2swarm-mainnet/head-roll/ledger.json`), every purchase with number,
  label, batch ID, depth, amount, cost, time, reason and status: `pending` written before the
  node is asked, then `bought`, `installed`, `refused` (Bee answered 400 to 405 or 429:
  nothing spent), `unknown` (pending, and 40 minutes on neither a batch of its label nor the
  one batch no purchase or `batch-head` file names, of its depth, immutable, bought at or
  after its block and listed as `recovered` or unlabelled, as a node that learned of its
  purchase from the chain lists it: counted as spent, and still used if it shows up within 14
  days while no later purchase was made; if the wallet shows nothing was spent, the owner sets
  it to `refused`) or
  `failed` (the node reports it mutable). No purchase while one is pending, so a crash costs
  at most one batch more.
- **Switching:** once the node finds the new batch usable and immutable (waited for up to
  10 minutes, else in a later run), the old ID is written to the first free
  `batch-head.<n>`, the new one to `batch-head` (each atomically), and `e2s-mainnet-head`
  is restarted if it runs (`try-restart`); a restart that fails is tried again every hour,
  and no new batch is bought until it succeeds. The old batch expires with what it holds; `e2s-mainnet-batch-watch` and the
  alerts below keep watching it until its file is moved out.
- **Mail:** every purchase, refusal and error goes to `MAIL_TO`; the same refusal or error
  at most once a day, since the hourly run would repeat it. A mail the mail command refuses
  is kept (`unsent/`) and sent at a later run; a purchase does not wait for it. It never tops
  up or dilutes.
- **Installed by the owner from a copy** outside the units' checkout (`~/e2s-head-roll/`),
  with `DIR` the run directory, so a branch switch never changes what spends
  (docs/mainnet-run.md, *What runs*). Its explorer funding-table entry is marked `rolling`
  (`scripts/mainnet/gnosis-lc1/list.json`): no top-up is offered for a batch it replaces.

It runs as the owner's own unit, with no agent in the loop: the owner installs and enables
`e2s-head-roll.timer`, and agent sessions, which send no transaction that spends xBZZ, never
enable, start or run it (docs/mainnet-run.md, *What runs*).

The node's other batches are never bought by a script (five are topped up by one, below):
`e2s-mainnet-batch-watch` mails
(`scripts/mainnet/batch-alert.py`) when one lives less than 3 days more or has a bucket 90 %
full (at most once a day a batch), and a summary every morning (docs/mainnet-run.md, *What
runs*).

## The small batches' top-up (`scripts/mainnet/batch-topup.py`)

Asked for by the owner on 2026-12-29; its settings and the rule that allows it
(`.claude/agent/postage.md`, rule 3, *Exception: the small mainnet batches*) are proposed and
wait for the owner's yes. The batches of blocks1, state1, the backfills and the address
history are too dear for it (all of the node's batches together cost far more than the wallet
holds) and stay the owner's to top up, on the mail alerts above.

- **Which:** the batches these files in the run directory name, in this order of priority. A
  file that names a batch of another depth, a mutable one, one the node does not hold, or one
  another batch file names too (the head's, a replaced one's) is mailed and left alone; the
  others go on.

  | File | Depth | 15 days at 174,722 PLUR (2026-12-29) | Most a top-up may cost |
  |---|---|---|---|
  | `batch-webapp` | 18 | 1.19 xBZZ | 1.5625 xBZZ |
  | `batch-lc1` | 19 | 2.37 | 3.125 |
  | `batch-tx1` | 22 | 18.99 | 25 |
  | `batch-addr1` | 24 | 75.98 | 100 |
  | `batch-control1` | 21 | 9.50 | 12.5 |

- **When and how much:** daily (`e2s-batch-topup.timer`, 05:30 UTC). A batch that lives less
  than 10 days more is topped up by 15 days: `currentPrice` × 259,200 blocks of 5 s a chunk.
- **Limits:** the cap a top-up above, which is one price for all of them (about 230,000 PLUR;
  the highest noted in December 2026 was 211,554); 7 days between two top-ups of a batch; 300
  xBZZ in a calendar month (UTC), apart from the head's 160; in the wallet always
  100 xBZZ and the price of the next head batch (as head-roll would buy it at the current price,
  about 23 xBZZ), so that a top-up does not take what the head needs next, unless the price rises before; 0.001 xDAI for gas; chain 100 only. When the month, the wallet or the gas does not
  reach for one batch, those after it are refused too, though a cheaper one would fit: its
  money is the earlier one's.
- **Ledger:** `$DIR/topup/ledger.json` (not `batch-…`: `batch-watch.sh` reads those as batch
  files), every top-up with number, index, batch, depth, amount, cost, price, time, the
  batch's amount and lifetime before, transaction and status: `pending` written before the
  node is asked, `done` once the node shows it, `refused` (Bee answered 400 to 405 or 429,
  which it does only before it sends anything), `unknown` (not seen 40 minutes later: counted
  as spent, looked for 7 days more, and the batch waits its 7 days; if the wallet shows nothing
  was spent, the owner sets it to `refused`). It is never sent again to find out, and nothing
  is sent while one is pending.
- **Seen on the node:** in the batch's `amount`, or in what is left a chunk (lifetime × price),
  since Bee 2.8.3 may forget a top-up in `amount` over a restart. A node more than 120 blocks
  behind the chain's tip is not judged at all.
- **Beside head-roll:** both spend from one wallet, so
  - only one of them runs at a time: the top-up takes head-roll's lock for its run. It waits up
    to 45 minutes for a running head-roll; a head-roll that starts meanwhile does nothing, and
    its next hourly run goes on;
  - each sets aside what is under way: the `pending` and `unknown` entries of the last 36 hours
    in the other's ledger; the top-up its own of the last 7 days too. The next daily run settles
    a top-up, so 36 hours are enough for one that arrived late, and one lost top-up does not
    keep the head from being bought for longer than its two days ahead. Meanwhile the head may be refused money
    the wallet has; it tries again every hour. A transaction mined later than that could still
    take the wallet below 100 xBZZ;
  - without the other's ledger (not installed, or nothing sent yet) nothing is set aside, and
    head-roll logs that. A ledger that is there but cannot be read stops the spending and is
    mailed daily: head-roll refuses the purchase, the top-up run fails. Repair or restore the
    file: moved away, that script's limits (the month, the days between) start again.
- **Mail:** every top-up, refusal and error (the same refusal or error at most once a day); daily
  when the wallet above its 100 xBZZ pays less than 14 days of these five and the head (about
  136 xBZZ at the price above; all five top-ups and the next head batch come to about 131, so at
  any price a wallet that is not warned about can pay them all); weekly when a batch's fullest bucket reaches 75 % of where its
  publisher stops. That is a full bucket for webapp (nothing checks before it), lc1, tx1 and
  addr1 (`addr-upload` refuses what would overflow one), and for control1 `--max-fill`
  (`src/sink.rs`: at least 16 chunks free at depth 21, so 16 of 32). A top-up adds no room.
- **Installed by the owner from a copy** (`~/e2s-batch-topup/`), like head-roll, and under the
  same rule: no agent session enables, starts or runs it against a real node
  (docs/mainnet-run.md, *Installing the head auto-buy and the top-up*).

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
