# Five days of the explorer on bee-factory

The reading side (the wasm readers, M7, and the app, M8) needs real data to be tried on, and
bee-factory holds it at no cost. On 2026-12-05 the owner chose five days of mainnet, every
dataset but state1 (state1's base alone is about 9.4 M chunks). This note says how the data
got there, how to load it again, and what reading it back found.

## The window

| | |
|---|---|
| Blocks | 26,526,205 to 26,562,204 (36,000, five days); blocks1 ended on the last block of beacon period 1928 (`follow --end`) |
| Datasets | blocks1, tx1, addr1 (no traces), lc1 |
| Owner | `0x471905dcad3bebc432c490d9308a60d2fcb85a66` (a test key, `~/bf-week/key` on zbox), chain 1 |
| lc1 anchor for readers | period 1929, block `0x980f1397ee8c616919d96ccc0735a83db33cb10f3a02f02c801531e21ed4f339` (slot 15,802,400); see *Findings*, 1 |
| Bee | bee-factory on the nuc (Bee 2.8.3, chain 1337), uploaded through worker 1 (`:1735`), read through the queen (`:1733`) |

Batches on bee-factory, immutable, amount 2·10¹⁰ (about 9.6 days there), one per dataset:

| Dataset | Batch | Depth | Chunks stamped |
|---|---|---|---|
| blocks1 | `f321642576532bec607cc3bd0a1b7b59896718b9e4c80b5d894cbee4ebbdb35c` | 24 | 2,957,712 listed, fullest bucket 76 of 256 |
| tx1 | `7212a094aaeaddaeb7572fa30206499421a1ed074f82a984921ea2859580bd6d` | 21 | 206,081, fullest bucket 14 of 32 |
| addr1 | `2ce3b23eea6bd77590f94b6a51d5be65fbf1d3415ced67062f1b49b1013b7256` | 22 | 658,018, fullest bucket 29 of 64 |
| lc1 | `faf7f44b487736555e2195e5b16080ebe9c753a6f32df3e95ef27f9a4e5792a9` | 18 | 148 at the end of the export, then about 260 a day |

"Listed" is `stamps plan`'s count as it was then, before issue 177: an upper bound that
counted a chunk listed again each time (*Findings*, 3); the fullest bucket is
Bee's `utilization` after the upload. Together about 3.8 M chunks, 106 a block: the cluster
held 4.06 M afterwards (0.26 M from earlier tests) at storage radius 0, inside one reserve
(4.19 M). The plan's estimate for five days was 4.9 M (blocks1 72, tx1 16, addr1 48 a block);
addr1 and tx1 came out at about 40 % of it, blocks1 at 114 %.

They die with the cluster: a bee-factory restart starts from an empty chain.

## Loading it again

```sh
scripts/bee-factory-week.sh export   # on zbox: follow --out from zbox geth + Nimbus
scripts/bee-factory-week.sh upload   # bee-factory only: batches, then addr-upload per dataset
```

Both steps pick up where they stopped. The export is kept in `~/bf-week/export` and never
rebuilt; after a bee-factory restart `upload` finds its batches gone, buys new ones and
uploads everything again from the start. A run that stopped before `addr-upload`'s first
save with a new batch starts over with it (`uploaded.json` decides, not the purchase), and
an export whose first start failed before `follow.json` was written starts again with
`--from`.

**Long jobs.** Whether these steps meet `.claude/agent/long-jobs.md` is not checked, and
is the owner's to sign off:

- *Export*: about four hours on zbox under `eatmydata` (`NOSYNC=1`), so under 8 hours
  there; with `NOSYNC=0` on the same disk it is days, and the rule applies. The run was
  stopped and resumed several times (to switch to `eatmydata`, and after script edits) and
  each resume went on from `follow.json`, but not at the place the rule asks for (just
  before a save), and what it did again was not measured.
- *Upload*: about 130 chunks a second through worker 1 of the nuc's bee-factory at 4, 8
  or 16 parallel uploads (sample: the whole run). blocks1 alone, 2.96 M chunks, is about
  6.3 hours; all four in one `upload`, 3.8 M chunks, about 8.1 hours, at the rule's line
  (the run took about seven, beside the export). `docs/runbook.md` (*4. Upload*) leaves
  `addr-upload`'s resume just before a save unchecked, so `upload` with all four datasets,
  or with blocks1 after a bee-factory restart and a slower node, is put to the owner before
  each start or resume; `upload <dataset>` one at a time stays under 8 hours on this node.
- This load was started on the owner's request for the five days, not as a sign-off that
  these runs meet the rule. lc1 has to keep publishing for a reader that uses the real clock
(*Findings*, 2): `follow --datasets lc1 --out` runs on in the same state directory, and
`upload lc1` sends what it adds.

**Times.** The export took about four hours (2 to 7 blocks a second, zbox busy with other
work); the upload, beside it and after it, about seven, at about 130 chunks a second whether
4, 8 or 16 uploads ran in parallel. At 8 the five Bee nodes took about 3.5 of the nuc's 8
cores, and the Gnosis import on the nuc slowed while they did.

## Reading it back

Everything is read through the queen (`:1733`), so every chunk crosses the cluster.

| Reader | What it read | Result |
|---|---|---|
| `lc1-check` (Rust) | anchor 1929 → finality record → summaries:1929 → bootstrap | verified, 1,171 closed periods |
| `crates/wasm/js/lc1.mjs` with the wasm module | `sync` and `checkSummaries` from anchor 1929 | verified |
| `explorer-check` (new, Rust) | lc1, then blocks1's end record through period 1928's record, then every 64th block (564: header by period record, body, receipts) and 4 transactions of each looked up in tx1 | verified: 161,739 transactions and receipts, 2,252 tx1 lookups over 6 slices |
| M7's JS readers (branch of M7 part 3, `blocks1.mjs`, `tx1.mjs`) | lc1 `sync`, `checkSummaries`, `Blocks1.trust` (ended), every 400th block, 2 transactions each through `Tx1.find` | verified: 90 blocks, 180 of 180 transactions found |
| `addr-verify`, `addr-lookup --against-chain` (Rust) | the newest head and a builder address's appearances | matches the chain |

`scripts/bee-factory-week.sh check` runs `explorer-check` and `addr-lookup --against-chain`
again.

## Findings

What did not work as a reader would expect, or cost more than it should. None needed a
change to a record format; 1, 2 and 4 need a decision.

1. **The follower's lc1 anchor is no reader anchor.** `follow --lc1-anchor` (here period
   1924) starts the publisher's light-client store and its `update:<p>` backfill, but the
   publisher writes `summaries` and `bootstrap` only for the period it runs in (1929). A
   reader started from 1924 fails at once: `lc1 bootstrap:1924 is not there`. The backfilled
   updates 1924 to 1928 are unreachable for a reader. As `docs/lc1.md` specifies, an app's
   anchor is a `summaries` pair; but the data could serve older anchors if the publisher
   also wrote `bootstrap:<anchor period>`, which it holds. **Open:** write it, or say in
   `docs/lc1.md` that only the run's own periods can anchor a reader.
2. **A stopped lc1 makes the whole window unreadable within an hour.** Readers walk to a
   finality record within 8 epochs of the clock; with the publisher stopped there is none,
   and `lc1-check`, `sync()` and so every blocks1 and tx1 read fail. This window keeps a
   live lc1 beside it. `explorer-check --at <time>` reads as of a moment instead, for a
   frozen copy. **Open:** whether the app should offer such a mode for a frozen dataset.
3. **`stamps plan` and `addr-upload`'s capacity check overcount blocks1 by far.** A period
   proofs file holds a zero entry for every slot before the window's first block, so the
   window's first period lists one all-zero chunk about 1,200 times, and a missed slot adds
   one more each. `stamps plan` gave a fullest bucket of 1,761 (depth 28, 16 times the
   batch); Bee stamped the repeats into one slot, and the real fullest bucket was 76 of 256
   at depth 24. **Fixed** (issue 177): the check and `stamps plan` count each chunk address
   once per batch, and `upload` no longer passes `--no-capacity-check` for blocks1.
4. **The indexes and blocks1 cover different blocks.** addr1 and tx1 work in units of 64
   blocks: they start at 26,526,144, 61 blocks before blocks1 (M7's `Tx1.find` lists those
   as `outside`, as `docs/wasm-readers.md` says), and stop after the last full unit, 29
   blocks before blocks1 ends (26,562,176 to 26,562,204). A transaction in those 29 blocks
   is in blocks1 but `Tx1.find` answers `null`, "not in this window". **Open:** end the
   window on a unit boundary that is also a period boundary (rarely possible), publish a
   final partial unit, or let the app say "after the index's end" from the head's last block.
5. **No Rust reader of tx1 against Bee existed.** `src/tx/lookup.rs` has the pure steps;
   `explorer-check` adds the I/O (origin, newest head, cover, buckets, pages).
6. **An ended index's newest head is not where the clock aims.** `addr-lookup` aims at the
   head for today's finalized block, misses, and falls back to probing, with a note. Works,
   but each lookup on an ended window pays the misses. M7's `Tx1.head(n)` takes the trusted
   block instead and has no such cost.
7. **The export spent its time in fsync.** Under zbox's usual IO load each `fsync` takes
   0.1 to 1 s and the follower makes several per block: 0.08 blocks a second, five days of
   export. Under `eatmydata` 2 to 7 blocks a second, and zbox's IO pressure fell from 65 % to
   10 %. The script runs the export that way (a machine crash then means starting it again).
8. **publicnode.com's beacon API answers most blocks in JSON** whatever `Accept` says, which
   blocks1 rightly refuses. Beacon blocks come from zbox's Nimbus, which serves them in
   5 to 150 ms once the disk is not saturated.
9. **The upload rate is Bee's**, about 130 chunks a second at 4, 8 or 16 parallel uploads
   alike.
