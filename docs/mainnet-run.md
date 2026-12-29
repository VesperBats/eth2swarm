# The explorer on Swarm mainnet (M9)

Started 2026-12-06 on the owner's go-ahead, from the nuc. This records what runs, what it
publishes and which batches it stamps with (`.claude/agent/postage.md`, rule 3).

## What is published

| | |
|---|---|
| Owner key | `0xf234bf24d08b794704a2ef11d60ffe967a904d16` (`~/eth2swarm-mainnet/key` on the nuc, mode 600) |
| Window | from block 26,570,380, the first block of beacon period 1930; follows the finalized chain, no end set (owner: follow as long as the batches are funded) |
| lc1 | anchored at period 1929's first slot (root `0x5bd86b4d…69a9`), so it writes period 1930's bootstrap; the app's anchor is period 1947, root `0x3cd00fa1…a6df`, since 2026-12-25 (config; in `webapp-v0.6.0`; before: 1943, `0xfeb7a724…bfc6`, from 2026-12-22, in `webapp-v0.4.0` and `webapp-v0.5.0`; 1930, `0x53b26278…2c18`, up to `webapp-v0.3.0`). The light client refuses an anchor more than 13 periods old, so a first visit needs a release with a newer one before period 1961 (2027-01-10, 17:22 Berlin); `webapp-v0.5.0`, anchored at period 1943, refuses a visit that starts from its anchor from period 1957 (2027-01-06, 04:09 Berlin) |
| Head | `ethswarm head`, optimistic and tip records under the same key |
| Compression | bodies and receipts with zstd ([blocks1.md](blocks1.md), *Compression*) since 2026-12-24 (issue 233): blocks1 from block 26,698,984, head's tip records from block 26,699,027. Older blocks stay uncompressed, since a record is never rewritten; readers handle both. The codec is kept in `state/follow.json` and `head/head.json`, so a restart needs no flag; a new state directory starts uncompressed. A new `head/` must start with `BLOCKS1_CODEC=zstd` (it puts recent tips again, which are out with zstd), and blocks1 under a new key should: in the unit, for the first start only (`run-head.sh` and `mainnet-week.sh export` pass it on; checkouts from before this line ignore it). **blocks1's state of this window, if it is ever rebuilt, must switch at the same block:** with the unit stopped, run `mainnet-week.sh export` by hand with `TO=26698983` and `BLOCKS1_CODEC` unset until it logs `export finished` and `state/follow.json` ends at that block, then start the unit with `BLOCKS1_CODEC=zstd` and no `TO`. Any other switch writes second versions of published records, and nothing refuses it |
| lc1 of Gnosis Chain | chain 100's lc1 records with hourly postage proofs of the eight batches of *Batches* (and the three they replaced), under the same key, from block 49,697,832; the release's `funding.proof.anchor` was period 3852, root `0x1271b27e…1461`, until the config dropped its funding section (2026-12-21; in releases from `webapp-v0.4.0` on) (*What runs*, `e2s-gnosis-lc1`) |
| state1 | since 2026-12-22 (`webapp-v0.4.0`): the whole base at block 26,651,700, all accounts with storage and code (9,502,712 account chunks, 71,258,446 storage and code objects), and account versions from block 26,651,701 on by `state1-follow`, both uploaded and run on devcon1 (user units `e2s-state1-mainnet-upload`, `e2s-state1-mainnet-follow` and `e2s-state1-mainnet-versions`, not in this repository yet) under a third key, `0xd942f11e5f5cb9aca57ac15a298e6d478a1cc457`; scripts, logs and upload state in issue 215 (on 2026-12-22 every chunk was pushed and the accounts fetched back; the fetch-back check of storage and code was still running). ETH balances are read a few blocks behind the head, token balances and ENS names at the base block (the follower publishes no storage changes) |
| state1, before | nibble 0 of the base at block 26,573,507 (state root `0xe88861ad…6cfd`, 593,463 records) under the owner key; its batch ran out on 2026-12-21. On Wasp only, all 16 nibbles of that base under `0x4d04fa246cee51055cd9bde8cf3def2c144b1ced`, with the nuc follower's versions. The config names neither any more (until 2026-12-22 it listed both, PR 169). Wasp also holds the base of block 26,651,700, without versions: there every balance is as of that block |
| App | ENS `ethOnSwarm.eth` → the feed manifest `8a7201176f051d2cbb84ab7eccf4d940c9d4b13949fe7fba9f14dd0360e0b251` (topic `eth2swarm-webapp`, the owner key); each release updates the feed |

Contenthash: `0xe40101fa011b20` followed by the feed manifest (EIP-1577: Swarm, manifest, keccak-256).

How other apps are to find these datasets: [catalog-feed.md](catalog-feed.md) (built, no feed published yet).

## Departures from the plan

Both from the owner's instructions in the project thread on 2026-12-06:

- **A window with no end.** The owner asked for the window to start at the last beacon
  period ("Start at the last period: 1930", no five days of backfill) and to follow "as long
  as it is funded". blocks1 therefore has no last block, and state1's base cannot sit there
  as decision 6 of [explorer-follower-plan.md](explorer-follower-plan.md) and
  [state1.md](state1.md), *Publishing*, assume: it is the block zbox's geth had finalized
  when the dump ran (26,573,507), inside the window, and balances were as of that block (until 2026-12-22; now *state1* above).
- **One nibble, not the whole base** (until 2026-12-22, when the config moved to the whole base
  of block 26,651,700; what follows describes the time before). The owner asked to "upload the state1 nibble last":
  a sixteenth of the base (state1.md, *A part of the base*), about 0.6 M chunks at depth 22
  instead of 9.4 M at depth 25. On mainnet Swarm the app shows a balance for addresses in
  nibble 0 only; on Wasp, which holds the whole base under the second key, for every
  address (2026-12-14, PR 169). What that key can do: it cannot make the page show a
  wrong balance (every record is proved against the state root of a verified header), but
  on a node that has an origin record signed by it, its base is read first, and its records
  are what an address outside nibble 0 is read from. A record of it that does not verify
  hands the read on to the nibble where the nibble holds the address, and is shown as an
  error only for the addresses the whole base alone holds.

## Batches (all immutable, bought by the owner)

| Index | Batch | Depth | Lifetime at purchase |
|---|---|---|---|
| webapp and its feed (since 2026-12-21) | `21ff25cb23817e216ba19a063240132020990ac4e38b150ed31e6fa96f8f659e` | 18 | 30 days |
| lc1 | `f372e245cd3f8bcb62273a97e6bdaadf8cb380c86af585c7cfe520708c43e094` | 19 | 14 days, topped up by about 30.7 days on 2026-12-21 |
| blocks1 (since 2026-12-21) | `ded6e51d55d00ef6bb5dd7b2e6bbaf7bbc2f17f3206b684404a4108ebdc88445` | 25 | 30 days |
| tx1 (since 2026-12-21) | `968935ec9806b2794c78d67623226b953d48279ee5c52c0d143a331349ff9c37` | 22 | 30 days |
| addr1 (since 2026-12-21) | `d213e797858e2982516e4da5604695b651ee004b3b57b27d1e3c11ffe21b3464` | 24 | 30 days |
| head (since 2026-12-21 12:28 UTC) | `5a7da63e258a7277436a44cd7831e751ee34d6096b66d11fd94ebae3e6197e86` | 23 | 9 days |
| state1 nibble 0 (ran out 2026-12-21, not replaced) | `e738451d4dfea6eada462bc9d2bdf63b94e91ea6c749dc8b7bdfeb9cdd5da301` | 22 | 14 days |
| state1 whole base, block 26,651,700 (bought 2026-12-20, issue 215) | `65f1b9356df6d2bf6b325c3f2728a3c576340b89da9cb2b5ec64c6d2f405dfc1` | 27 | 45 days |
| state1 versions from block 26,651,701 (bought 2026-12-20, issue 215) | `bc017e96aa2c55be3f21d406fd196a1246419fa8ba1a016a7d21a5a7f38b9295` | 26 | 45 days |
| lc1 of Gnosis Chain, with the postage proofs (demo, bought 2026-12-09; permanent role, `--state ~/eth2swarm-gnosis/state`, mainnet Bee) | `3fab2fe6024704809635a537f02c8e7e82a9a2a84a843c6e26b72891ba13acc0` | 21 | 70 days |

Replaced on 2026-12-21, all run out (issue 215): webapp
`e011be99da6843a86b1d3d3d7ba568ed600fd1781c020b91b92df2ab986cd759` (depth 18), blocks1
`fcf80226297f34c919f464a7908ae3ab4a3c265e57bd2ed787e463bd0b078871` (23), tx1
`a25db92d9f512c6cdc1a0c308ddc90ece70f8259512fb7b11b303dcfbef4a972` (21), addr1
`2fb42a43ed88c9eebce237c55870ee116222b223de6f5fa54bfaefc402e5907e` (22), head
`9950cb114cc08eae35a3da413f2d199cd4201475b4512e0ef9d7d767722c1923` (23). The webapp's, blocks1's, tx1's and
addr1's data is uploaded again from the start onto the new batches by the user unit
`e2s-mainnet-reupload` on devcon1 (not in this repository; log
`/data/e2s/eth2swarm-mainnet/reupload-20261221/reupload.log`). The Gnosis writer stopped on
2026-12-17, so it proved only the batches of before.

Replaced on 2026-12-12 09:15 UTC and left to expire with what they hold (`batch-<index>.1`
on the nuc): tx1 `39afb52bb1fb00fdca9a947699e10d0ea082967346e3f0941e450df0ef903e1a` (depth
20), addr1 `2bdaae500511be0f9208fe39d7660ae96c1f974941c7cf5713de68eb10866844` (21), head
`63e65b3af48109b10d94409463101f76c21bac0c4455bdc54c0f232a78026402` (22, runs out on
2026-12-14). No new data goes to them. The old head batch holds only short-lived head
records and needs no top-up. tx1's and addr1's exports are uploaded again, from the start,
onto the new batches by `scripts/mainnet/restamp.sh` (run once from
`~/eth2swarm-mainnet` with `e2s-mainnet-upload` stopped, which takes the same exports' lock;
log `restamp.log`, progress in `export/<index>/uploaded.json`, resumed by running it again;
start the unit again once both have finished): tx1 finished 2026-12-12 10:54 UTC, addr1 was still running at
13:30 UTC. Until addr1's has finished, the old addr1 batch alone holds the window's first
addr1 records: it must not run out before then (8.7 days left on 2026-12-12).
`e2s-mainnet-batch-watch` keeps watching the replaced batches (`batch-<index>.1`), so their
WARNs (the old head's under 3 days) are expected; once a re-upload has finished, move that
index's `.1` files out of `~/eth2swarm-mainnet` (say to `retired/`) and the watch stops.
The Gnosis writer kept proving them, so that a release that still named them read; once a
release without a `funding` section (2026-12-21) is live, no release names them and its
`replaced` list can be emptied.

The mainnet config, `explorer/configs/mainnet.json`, has no `funding` section since
2026-12-21 (owner's decision), and neither has a release built from it from then on (the
first is `webapp-v0.4.0`, published 2026-12-22): the hourly postage proofs it verified balances
from stopped on 2026-12-17 with the Gnosis node they were read from, so such a release shows
no batch funding, offers no top-up and has no "Disconnect" for a wallet an earlier release
connected (remove the site in the wallet itself). The
section's code stays in the app (`explorer/src/funding.mjs`, [explorer-funding.md](explorer-funding.md))
and comes back with a `funding` entry in `explorer/configs/mainnet.json`; the batch table
above, the `batch-<index>` files and the PR that switched a batch are the record of the
batches meanwhile. What follows applies again once it does: `funding.batches` was a copy
of this table, verified from the Gnosis writer's postage records (`funding.proof`), and the
writer's signed batch list (`--lc1-postage-list`, [lc1-postage.md](lc1-postage.md), *Batch
lists*) replaced it once read.

For the batches up to 2026-12-21: depths from `ethswarm stamps plan` on the export of the first 3,096 blocks (blocks1:
242,086 chunks, fullest bucket 46), with room for the window to grow; blocks1's batch is
expected to fill in about ten days of following. tx1's and addr1's first batches were
nearly full on 2026-12-12 (fullest bucket 14 of 16 and 29 of 32): their second batches are
one depth deeper and take the whole history again (the re-upload above) and what follows; the head's second batch is
one deeper too. The head batch takes each block's body
and receipts once more, about 0.53 M chunks a day by
the estimate from the start of the run. Measured on 768 recent blocks on 2026-12-23 (issue
233), at about 7,150 blocks a day: about 0.66 M uncompressed (92 chunks a block), about
0.22 M with zstd (31 a block), which is on since 2026-12-24.

## What runs (user units, `scripts/mainnet/systemd/`; on the nuc, now on devcon1)

- `e2s-mainnet-follow`: `scripts/mainnet-week.sh export`, `follow --out` from the nuc's
  Erigon (addr1 with `--traces`) and zbox's Nimbus; resumes from its state directory.
- `e2s-mainnet-beacon-proxy` (added 2026-12-11; not installed yet, until the switch-over
  below): `scripts/mainnet-week.sh proxy`, the beacon proxy on 127.0.0.1:5098
  (`scripts/mainnet/beacon-proxy.py`: Lodestar's historical_summaries for lc1 from the
  public node, everything else, beacon blocks by slot included unless `BLOCKS_BEACON` is set, from
  zbox's Nimbus). Before, the follower started the proxy in the background, outside any
  unit, so a proxy killed on its own stopped lc1 until the follower's next start.
  The unit runs the proxy with the script's defaults. While it runs or is enabled, `export`
  and `lc1` on the default `DIR` and port only wait for it (60 s) and check its settings
  (`$DIR/proxy.conf`): one with other `BEACON`, `LODESTAR` or `BLOCKS_BEACON` fails with
  "runs with other settings", and a manual `export` or `lc1` fails while an enabled unit
  is stopped (start it first). The follower's `Wants=` starts the unit on every follower
  start: to keep the proxy down, stop the follower too, or mask the unit. A second run next
  to the follower needs its own `DIR` (state and export) and its own `PROXY_PORT`.
  Switching over: install both units, `systemctl --user daemon-reload`, `systemctl --user
  enable --now e2s-mainnet-beacon-proxy` (it stops the proxy the follower started and takes
  the port over; lc1 and blocks1 retry the seconds in between). Then watch `journalctl
  --user -f -u e2s-mainnet-beacon-proxy -u e2s-mainnet-follow` through a restart of the
  proxy unit, a `kill` of its python child and a restart of the follower.
- `e2s-mainnet-lc1-upload`, `e2s-mainnet-upload`: `scripts/mainnet/upload-loop.sh`, which
  runs `addr-upload` every 30 s (resuming from each export's `uploaded.json`) and logs each
  batch's fill and remaining days, with `WARN` above 70 % or under 3 days.
- `e2s-mainnet-head`: `scripts/mainnet/run-head.sh`, blocks from zbox's geth (the nuc's
  Erigon stalled under IO load), beacon updates from zbox's Nimbus; `e2s-mainnet-head-watch`
  restarts it after 3 minutes without a published slot. `ADDR_TIP=1` in the unit makes it publish
  addr1's tip index too ([address-index.md](address-index.md), *Tip index*), from a checkout whose
  `run-head.sh` and build know it; not on yet (2026-12-26). The explorer's config names the index
  (`addrTip`) only after that, and after a look at how long blocks take: the time from a
  slot's start to its `head: published` line, with and without the switch, while the index is filled (after each new head batch too) and where a
  group of 8 blocks ends. The dry run of 2026-12-26 kept its uploads in memory.
  On devcon1 it runs from the follower's checkout `~/e2s-mainnet-lc1` since 2026-12-24
  (drop-in `e2s-mainnet-head.service.d/build.conf`): the build in `~/e2s-mainnet` is from
  before zstd and must not run on this state again: it would store tip records uncompressed
  and drop the codec from `head/head.json`. If it did ([explorer-live.md](explorer-live.md),
  *Codec*): point the unit at the newer build, without `BLOCKS1_CODEC`, and `daemon-reload`;
  `systemctl --user kill --kill-whom=main -s SIGINT e2s-mainnet-head` (the old build stops
  cleanly only on SIGINT; the unit then starts the newer one by itself); once it has
  published a block, one restart with `BLOCKS1_CODEC=zstd` in the unit (from a checkout whose
  `run-head.sh` knows it: an older one ignores it silently), which logs `tip records' files change codec`.
- `e2s-mainnet-batch-watch`: `scripts/mainnet/batch-watch.sh`, every 10 minutes the fill and
  remaining days of every batch in `~/eth2swarm-mainnet` (`journalctl --user -u
  e2s-mainnet-batch-watch | grep WARN`), replaced ones (`batch-<index>.1`, *Batches*) included
  until their files are moved out.
  With `~/.config/e2s/mail.env` in place (`MAIL_TO`, optional `MAIL_FROM` and `MAIL_CMD`,
  default `sendmail -t -i`, msmtp-mta's; kept out of the repository), each round also runs
  `scripts/mainnet/batch-alert.py`: a mail when a batch on the node lives less than 3 days
  more or has a bucket 90 % full (at most once a day a batch; the head batch only past
  head-roll's own thresholds, under a day or 90 %, and replaced `batch-head.<n>` ones never),
  or a `batch-<index>` file names a batch the node does not hold (a replaced
  `batch-<index>.<n>` that expired is no alert), or head-roll has not run for 3 hours,
  and from 08:00 Berlin a daily summary of every batch, the wallet and the head purchases of
  the month (`batch-alert.py --summary` sends one now). State in `$DIR/alerts/`.
- `e2s-head-roll.timer` (on devcon1, owner's decision 2026-12-21): hourly,
  `scripts/mainnet/head-roll.py` buys the next head batch and switches `e2s-mainnet-head` to
  it ([rolling-batches.md](rolling-batches.md), *The head batch on mainnet*). From its first
  purchase on, the head's batches are recorded in its ledger, not in *Batches* above. It
  spends xBZZ with no agent in the loop: **the owner installs, enables and updates it**.
  Agent sessions send no transaction that spends xBZZ: they run the script only through its
  tests against a fake Bee (`python3 scripts/mainnet/test_head_roll.py`), never against a
  real node, `DRY_RUN=1` included, and only read its ledger, `last-run` and journal.
  Installing: *Installing the head auto-buy and the top-up*, below. The unit sets
  `DIR=/data/e2s/eth2swarm-mainnet`, the run directory of `e2s-mainnet-head` on devcon1
  (`~/eth2swarm-mainnet` does not exist there); the ledger is `$DIR/head-roll/ledger.json`.
  `scripts/mainnet/gnosis-lc1/list.json` marks the head batch `rolling`, so a funding table,
  where one is shown, offers no top-up for it.
  The alerts ride on `e2s-mainnet-batch-watch`, which on devcon1 runs from the checkout
  `~/e2s-mainnet` (as `e2s-mainnet-head` did until 2026-12-24), with `DIR=/data/e2s/eth2swarm-mainnet` set in its
  installed unit: they reach it only when the owner updates that checkout to a `main` that
  has this change and restarts the unit (the owner's call, as every deployment there).
  A failing run is mailed by the script; one that cannot start at all (a missing copy) shows
  in the batch watch: an alert when `$DIR/head-roll/last-run` is 3 hours old, and its time in
  the daily summary.
- `e2s-batch-topup.timer` (on devcon1; proposed 2026-12-29, not installed): daily,
  `scripts/mainnet/batch-topup.py` tops up the webapp, lc1, tx1, addr1 and control1 batches by
  15 days once they live less than 10 more ([rolling-batches.md](rolling-batches.md), *The
  small batches' top-up*). As for head-roll: **the owner installs, enables and updates it**
  from a copy, and agent sessions run it only through its tests against a fake Bee (`python3
  scripts/mainnet/test_batch_topup.py`). If it stops running, the batch watch still mails
  about each batch under 3 days.
- `e2s-gnosis-lc1` (since 2026-12-09; stopped since 2026-12-17, no Gnosis node runs for it): the Gnosis lc1 writer of
  [lc1-postage.md](lc1-postage.md), *Running it*. Its script and unit are in
  `scripts/mainnet/gnosis-lc1/`, installed by copying: `run.sh` to `~/eth2swarm-gnosis/`, the
  unit to `~/.config/systemd/user/` (`systemctl --user enable --now e2s-gnosis-lc1`:
  `Restart=always`, and it comes back after a reboot like the others). Unlike them it runs
  from `~/eth2swarm-gnosis`, not from the units' checkout, with a binary of its own
  (`~/eth2swarm-gnosis/ethswarm`, its commit in `ethswarm.commit` beside it), so no build
  elsewhere changes what it runs; replacing that binary and restarting the unit is how it
  is updated. Its batches come from `list.json` beside it (`--lc1-postage-list`, the run's
  `batch-<index>` files and the Gnosis batch; going live with the first binary that has it),
  besides the replaced ones in `run.sh`. `follow --datasets lc1 --lc1-no-summaries` from zbox's Gnosis geth (RPC
  `zbox.tail2ab6c8.ts.net:8562`) and Nimbus (beacon API `:5053`) since 2026-12-12, when the
  nuc's Gnosis Erigon (RPC 8665, Caplin 5657) was shut down for good, to the mainnet Bee, under the webapp's
  owner key (passed as `ETH2SWARM_KEY`, never on the command line), on the Gnosis demo
  batch after `check-batch.sh`; it proves the eight batches of the table above every 45
  epochs (an hour), and the three they replaced on 2026-12-12, which an expired batch does
  not harm (it shows as expired), until the writer's list is changed again. Window from block 49,697,832, writer anchor (`--lc1-anchor`)
  `0x2dcda999567892ae76ca735c0529f8cce8a68430e72b3ef349e6677975bebaeb` (slot 31,563,328,
  checked against `rpc-gbc.gnosischain.com`). That is not the release's
  `funding.proof.anchor` (until 2026-12-21), which was the block of the first `bootstrap:<p>` record it
  published (period 3852, `0x1271b27e…1461`; lc1-postage.md, *Running it*, step 3). The
  batch is watched by `e2s-mainnet-batch-watch` through
  `~/eth2swarm-mainnet/batch-gnosis-lc1`; whether records still go out is not watched yet
  (`journalctl --user -u e2s-gnosis-lc1`). With Caplin, a writer more than a period behind
  after a Caplin restart could not walk forward (lc1-postage.md, *Running it*); how zbox's
  Nimbus serves past periods' updates is not tested yet.
- `e2s-mainnet-state1` (one-shot, finished 2026-12-07): `state1-upload` of the nibble.
- The state1 dump ran on zbox through `scripts/mainnet/state1-dump-zbox.sh` (sudo, geth
  stopped for about 40 minutes).
- `e2s-mainnet-state1-dump` (since 2026-12-09, no upload): `scripts/mainnet/state1-dump-erigon.sh`,
  the full state of block 26,476,544 from the nuc's Erigon over paged RPC into
  `~/state1-full`, step after step until it is finished; a failure that repeats 3 times in
  3 hours leaves it failed. It runs the script and binary of its own checkout
  `~/eth2swarm-erigon` (PR 132's branch, built there at the commit `git -C ~/eth2swarm-erigon
  log -1` names), not the shared one, so a build in the shared checkout does not change it
  between steps.
- A release: `scripts/mainnet/publish-webapp.sh` builds the wasm module and the app with
  `explorer/configs/mainnet.json`, uploads it on the webapp batch and updates the feed
  (`feed-update.cjs`, bee-js from `BEE_JS`; on the nuc
  `~/tools/bee-factory-patched/node_modules/@ethersphere/bee-js`). Each release is logged in
  `$DIR/webapp-releases.log` (`DIR` defaults to `~/eth2swarm-mainnet`); build it from a checkout of its own (such as
  `~/eth2swarm-release`), never by switching the branch of the units' checkout. Releases are
  published on devcon1 now, with `DIR=/data/e2s/eth2swarm-mainnet` and Node and bee-js from
  `~/tools` there (`BEE_JS` naming that bee-js package): `webapp-v0.1.0` was published that
  way. A release
  is a version (owner's decision, 2026-12-17): the script builds only a commit on `main`
  that carries a `webapp-v<x.y.z>` tag, which the owner sets (webapp-only, apart from the `ethswarm` tool's own version), and the page shows "Version x.y.z ·
  commit abc1234" in its colophon, its settings and on its error page, so a report names
  the release (`explorer/src/version.mjs`). The tag must be on GitHub, pointing at the
  commit built. The log records the version too. `publish-webapp.sh --target wasp` stages the
  same release on Wasp first, on a staging feed of its own key and topic, never the production
  feed ([wasp.md](wasp.md), *Staging webapp releases*). Wasp gets nothing from a Bee (owner's
  decision, 2026-12-17): a release is no longer copied to Wasp with `bzz-copy`. Every script that stamps checks first that the
  node reports chain 100 (`publish-webapp.sh --target wasp`: chain 1337, Wasp's or bee-factory's) and the
  batch is usable and immutable: `check-batch.sh` in
  `scripts/mainnet/`, `chain_of` and `batch_state` in `mainnet-week.sh upload`.

The units start at boot without a login (`loginctl enable-linger` is on for biafra). Those
of `scripts/mainnet/systemd/` run the scripts and `target/release/ethswarm` of the checkout
`/home/biafra/eth2swarm`, so a
build or branch switch there goes live at their next restart. On devcon1 the installed units
name their own checkouts: `~/e2s-mainnet-lc1` for the follower with the beacon proxy
it starts (the proxy's own unit is not installed there), the lc1 upload and, since
2026-12-24, the head; `~/e2s-mainnet` for the other uploads, the batch watch and the head
watch (`e2s-head-roll` runs its own copy, above). A build in `~/e2s-mainnet-lc1` so goes live
on the head too, at any restart: the head watch's, head-roll's or systemd's own. Restarting a stamping unit is
a resume and goes on, without asking, on the batches recorded for it; running
`publish-webapp.sh` is a new upload and in a later conversation first asks the owner for the
batches again (`postage.md`, rule 4).

The stopped Gnosis node was the writer's source only. On 2026-12-20, the mainnet Bee on
devcon1 read Gnosis from its local `myotis-rpcd` (127.0.0.1:8566), not from zbox (a host
note of that day, not checked from this repository). Before the move to devcon1 it was as
follows, and *What runs* still names the nuc and zbox from that time.

Bee (`bee-mainnet`) read Gnosis from the nuc's Gnosis Erigon from 2026-12-07, when zbox
was offline, until that node was shut down on 2026-12-12; then from zbox's Gnosis
geth (`blockchain-rpc-endpoint: http://100.108.254.12:8562` in `~/bee-mainnet/bee.yaml`), so
a zbox outage also cut Bee off from the chain (new batches, top-ups, expiry). Everything above depends on zbox
(its Nimbus for beacon data, the Gnosis writer on its Gnosis geth and Nimbus too); after that outage
the follower and the head publisher recovered by themselves once zbox's Nimbus and geth had
caught up.

## Installing the head auto-buy and the top-up

The owner's steps, on devcon1, in this order: mail first, since both scripts refuse to start
without `MAIL_TO`, then head-roll, then the top-up. Nothing here is for an agent session.

1. **Mail.** As of 2026-12-25 devcon1 had no `sendmail` and no `~/.config/e2s/mail.env`. On
   Debian or Ubuntu:

   ```bash
   sudo apt install msmtp-mta
   ```

   `~/.msmtprc`, written with an editor so that the password stays out of the shell history:

   ```
   defaults
   auth on
   tls on
   tls_trust_file /etc/ssl/certs/ca-certificates.crt
   account default
   host <SMTP host>
   port 587
   from <sender address>
   user <SMTP user>
   password <SMTP password>
   ```

   and `~/.config/e2s/mail.env` (`mkdir -p ~/.config/e2s`):

   ```
   MAIL_TO=<your address>
   MAIL_FROM=<sender address>
   ```

   Then a test, which must arrive before going on:

   ```bash
   chmod 600 ~/.msmtprc ~/.config/e2s/mail.env
   (set -a; . ~/.config/e2s/mail.env; printf 'To: %s\nFrom: %s\nSubject: e2s mail test\n\nIt works.\n' "$MAIL_TO" "$MAIL_FROM" | sendmail -t -i)
   ```

   The batch watch's own alerts (every other batch) use the same file, read when its unit
   starts: `systemctl --user restart e2s-mainnet-batch-watch`. They need its installed unit to
   name `mail.env` (`systemctl --user cat e2s-mainnet-batch-watch`) and its checkout to have
   `batch-alert.py`; neither was checked on devcon1.

2. **The copies**, from `main` on GitHub once it has both scripts (`~/e2s-mainnet`'s own origin
   is a local clone). This changes no checkout; an update is the same again:

   ```bash
   (
     set -e
     cd ~/e2s-mainnet
     git fetch https://github.com/VesperBats/eth2swarm.git main
     C=$(git rev-parse FETCH_HEAD)
     mkdir -p ~/e2s-head-roll ~/e2s-batch-topup ~/.config/systemd/user
     for s in head-roll batch-topup; do
       git show "${C}:scripts/mainnet/$s.py" > ~/e2s-$s/$s.py.new
       chmod +x ~/e2s-$s/$s.py.new
       for u in service timer; do
         git show "${C}:scripts/mainnet/systemd/e2s-$s.$u" > ~/e2s-$s/e2s-$s.$u.new
         mv ~/e2s-$s/e2s-$s.$u.new ~/.config/systemd/user/e2s-$s.$u
       done
       mv ~/e2s-$s/$s.py.new ~/e2s-$s/$s.py
       echo "$C" > ~/e2s-$s/$s.commit
     done
     grep -n '^FLOOR' ~/e2s-head-roll/head-roll.py ~/e2s-batch-topup/batch-topup.py
     echo "installed $C"
   )
   systemctl --user daemon-reload
   ```

   It must end with `installed <commit>`, and both `FLOOR` lines must say 100; a step that fails
   ends it there.

3. **head-roll**: a dry run (reads the node and logs what it would do; writes, mails, buys and
   restarts nothing), then the timer:

   ```bash
   (set -a; . ~/.config/e2s/mail.env; DIR=/data/e2s/eth2swarm-mainnet DRY_RUN=1 ~/e2s-head-roll/head-roll.py)
   systemctl --user enable --now e2s-head-roll.timer
   ```

4. **The top-up**, the same way. The dry run names each of the five batches with its fill and
   days left, and what it would top up:

   ```bash
   (set -a; . ~/.config/e2s/mail.env; DIR=/data/e2s/eth2swarm-mainnet DRY_RUN=1 ~/e2s-batch-topup/batch-topup.py)
   systemctl --user enable --now e2s-batch-topup.timer
   ```

5. **Check**: `systemctl --user list-timers 'e2s-*'`, `journalctl --user -u e2s-head-roll -u
   e2s-batch-topup`, and `last-run` in `$DIR/head-roll/` and `$DIR/topup/`. To stop one:
   `systemctl --user disable --now e2s-batch-topup.timer` (or `e2s-head-roll.timer`).

## Known issues

- Feed-resolved files carry no cache headers: after a release, a browser that loaded the
  previous one may combine an old `worker.mjs` with the new `main.mjs` and hang at
  "Connecting…" until a hard reload. Fixed by versioned module URLs (`v/<version>/`), the
  layout of every release since 2026-12-09.
- Whether these jobs meet `.claude/agent/long-jobs.md` is not checked; `docs/runbook.md`,
  step 10, says so per job, and each resumes from its own record (the follower's state,
  `uploaded.json`, `head.json`, `upload.json`).
