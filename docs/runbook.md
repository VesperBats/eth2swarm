# Runbook: building, publishing and checking the address index

The exact commands, in order, from Erigon's archive node to an index on Swarm, plus the
checkpoint table Myotis bundles. Each step gives the **one-month** variant (an index from a
later block, for testing) and the **full** variant (from genesis). The design behind the
commands is in [address-index.md](address-index.md). The local Swarm is described in
[bee-factory-setup.md](bee-factory-setup.md). Every `ethswarm` flag here is in `ethswarm
<command> --help`, and those of `erigon-trace-export` in `erigon-trace-export -h`.

The paths and hosts are the nuc's ([README, *Ethereum mainnet nodes*](../README.md#ethereum-mainnet-nodes)):
- **Erigon, the main mainnet node,** is the v3.8.1 archive node at `http://127.0.0.1:8645`,
  with its datadir at `~/erigon-data/mainnet-archive`. Every command below that reads the
  chain passes it as `--rpc`: without the flag (or `ETH2SWARM_RPC`), a command reads from
  zbox, the built-in default. Every request to it (and to `--receipts-rpc` and state1-follow's nodes)
  fails after `--rpc-timeout` seconds (300, or `ETH2SWARM_RPC_TIMEOUT`) as a transport
  error, which the fetches retry: raise it for a call that takes longer on a busy node
  (issue 177). A connection must be made within 10 s. `checkpoint-table` keeps its own 120 s
  per request.
- **geth, the fallback and second opinion,** is zbox's, at `http://zbox.tail2ab6c8.ts.net:8561`,
  over Tailscale: the cross-check of the checkpoint table, the receipts before Byzantium,
  and the node to fall back to when Erigon is down or behind.
- **bee-factory** runs patched: API on 1733–1742, Anvil on 8546.

Replace them elsewhere.

## 0. Before anything

**Load rules on the nuc** (32 GB until the upgrade):
- **One heavy client on Erigon at a time.** Heavy means `trace_block`, the frame-index export,
  an import fetching blocks, or `addr-lookup --against-chain` (it fetches every block of its
  range again). A header-only `checkpoint-table` run is light.
- **Everything long runs in a memory-limited systemd unit or scope:** `MemoryHigh=3G
  MemoryMax=6G` for imports and exports. The worst case then kills the job, not Erigon:
  systemd-oomd once killed Erigon under combined load.
- **`--concurrency 4` and `--sort-memory-mb 128`** until the RAM upgrade. With 64 GB, measure
  8 and 16 before raising.
- **Disk:** a full run peaks at about 1.3 TB (the export directory, sort runs, the frame
  index). Check `df -h ~` first.
- **User units outlive a logout only with lingering on.** Without it, every `--user` unit
  below stops with the last session, and the backfill loses the slice it was building. On
  the nuc it is on (`loginctl show-user $USER -p Linger` says `Linger=yes`); elsewhere run
  `loginctl enable-linger $USER` once.
- **A failed unit keeps its name.** A unit that exited with an error, or was killed at
  `MemoryMax`, stays loaded as *failed*, and `systemd-run --unit` with the same name is
  refused. Read `systemctl --user status <unit>` and the log, then
  `systemctl --user reset-failed <unit>` before starting it again.

**Postage:** `.claude/agent/postage.md` governs every upload to a real Bee node and every
batch purchase. Ask before using a batch; propose a new one, never buy it yourself (a rolling-batch
manager within its approved settings aside, `postage.md` rule 3); use immutable batches only. bee-factory, which answers `GET /wallet` with `chainID` 1337, is
exempt from asking and proposing, but not from the last rule: immutable batches there too.

**Build the tools:**
```sh
# ethswarm (from the repository root)
systemd-run --user --scope -q -p MemoryHigh=4G -p MemoryMax=8G cargo build --release --locked -j 4
install -m 755 target/release/ethswarm ~/bin/ethswarm   # a new file, so a running unit keeps its own

# erigon-trace-export (Go 1.26+, gcc 10+; on the nuc /usr/local/go/bin/go and gcc-13)
cd tools/erigon-trace-export
CC=gcc-13 CXX=g++-13 /usr/local/go/bin/go build -o ~/bin/erigon-trace-export .
```

**A key for the index:** the SOC owner is the importer's key. One key is one index, and the
key must never have published another one.
```sh
mkdir -p ~/addr1-<name>/state
(umask 077; set -C; echo "0x$(openssl rand -hex 32)" > ~/addr1-<name>/key)
```
`set -C` makes the shell refuse to overwrite a key that is already there: a lost key can
never publish another head for its index. Keep a copy of `key` and `state` somewhere else.
Together they are the index's identity, and a lost state is restored, not started over.
Commands take it as `--key "$(cat key)"`, or via `ETH2SWARM_KEY`, which keeps it off the
process list.

## 1. Export Erigon's frame index (`TRACE`)

Erigon keeps an index of every call frame's addresses (`tracesfrom`, `tracesto`).
`erigon-trace-export` writes it as A1TR files, which the import reads instead of
`trace_block`; that is about 350 blocks/s against `trace_block`'s 1–2. Skip this step for an
index without traces: then `TRACE` is not detected at all.

```sh
FINAL=$(curl -s -X POST -H 'content-type: application/json' \
  --data '{"jsonrpc":"2.0","id":1,"method":"eth_getBlockByNumber","params":["finalized",false]}' \
  http://127.0.0.1:8645 | python3 -c 'import json,sys; print(int(json.load(sys.stdin)["result"]["number"],16))')

# One month (≈ 217,000 blocks: ~10 min, ~7 GB), into a directory of its own
systemd-run --user --scope -q -p MemoryHigh=3G -p MemoryMax=6G \
  ~/bin/erigon-trace-export --datadir ~/erigon-data/mainnet-archive \
  --from 26236928 --to "$FINAL" --out ~/erigon-data/a1tr/mainnet-month

# Full, from genesis (≈ 0.5–1 day in all, a few hundred GB), in ranges of 2,000,000 blocks:
# a run that stops loses its whole range (see below), so a range is the unit of retry. The
# loop is a unit of its own, so a dropped SSH session does not end it. $FINAL and $START are
# expanded now, \$FROM and \$TO when it runs.
systemd-run --user --unit a1tr-export -p MemoryHigh=3G -p MemoryMax=6G \
  --working-directory="$HOME" sh -c "for FROM in \$(seq ${START:-0} 2000000 $FINAL); do
    TO=\$(( FROM + 1999999 < $FINAL ? FROM + 1999999 : $FINAL ))
    ~/bin/erigon-trace-export --datadir ~/erigon-data/mainnet-archive \
      --from \$FROM --to \$TO --out ~/erigon-data/a1tr/mainnet >> ~/a1tr-export.log 2>&1 \
      || { echo \"range \$FROM..=\$TO failed: rerun with START=\$FROM\" >> ~/a1tr-export.log; exit 1; }
  done"
# After a failure: systemctl --user reset-failed a1tr-export, then START=<that FROM> and the
# same command. The finished ranges before it are kept.
```

- **Long jobs (`.claude/agent/long-jobs.md`):** the full export is not resumable yet. A
  finished range shows in the log (`wrote … blocks A-B`). Its files show it only when all of
  them are there and the directory held none of them before the run: a range that stops
  while it writes leaves its first files in place, and a rerun over the same range keeps the
  earlier run's files until it replaces them. The loop reads neither: after
  a failure START is read from the log and passed by hand. Every job must resume by
  itself (`long-jobs.md`), whatever its length, so no export, the month included, is
  started until it does.
- **Files:** one per 100,000 blocks (`--blocks-per-file`), named `trace-<first>-<last>.a1tr`,
  aligned to multiples of 100,000 and clipped to `--from`/`--to`.
- **A run stopped during its scan writes nothing.** The export first scans every index file
  of its range, which is most of the time, and writes its files only at the end; one stopped
  while it writes keeps the files it finished. A rerun of a range
  replaces its files; it does not skip them.
- **One directory per index.** The month's files have other boundaries than a full export's
  (`trace-0026236928-0026299999` against `trace-0026200000-0026299999`), and an export refuses
  a directory holding a file that overlaps its range with other boundaries.
- **Finality:** `--to` may not be above the datadir's finalized block, unless
  `--allow-unfinalized` is given.
- **A sort buffer** of 128 MB by default (`--sort-buffer-mb`), in `<out>/.tmp`.
- **One export per directory:** a second export into the same `--out` is refused while the first runs.
- **Check the files** against `trace_block` on a few ranges before importing. Edge cases are
  self-destructs, failed creations, and pre-Byzantium blocks (which need `--receipts-rpc`):
  ```sh
  ethswarm --rpc http://127.0.0.1:8645 trace-compare --trace-index ~/erigon-data/a1tr/mainnet-month \
    --from 26400000 --to 26400999
  ```
  An appearance only `trace_block` has is an error. One only the index has is listed: a
  failed internal creation, which the `TRACE` rule counts.

## 2. Build the index (`addr-import`)

The import fetches every block, with its receipts, from `--rpc`, and verifies them against
the header. It takes `TRACE` from the frame index and writes either straight to a Bee node or
to an **export directory** (`--out`) that `addr-upload` sends later. Use `--out` for anything
long: it needs no Bee node and no postage while it runs.

```sh
cd ~/addr1-<name>
# The target: every unit the frame index covers. LAST is the last block of the A1TR files
# (the export's --to); a unit is 64 blocks.
LAST=<the export's --to>
UNITS=$(( (LAST + 1) / 64 ))

# One month, from block 26,236,928 (a multiple of 64)
systemd-run --user --unit addr1-<name>-import -p MemoryHigh=3G -p MemoryMax=6G \
  --working-directory="$PWD" sh -c "ETH2SWARM_KEY=\$(cat key) exec ~/bin/ethswarm \
    --rpc http://127.0.0.1:8645 addr-import --state state --out export --init \
    --from-block 26236928 --units $UNITS --trace-index ~/erigon-data/a1tr/mainnet-month \
    --concurrency 4 --sort-memory-mb 128 >> import.log 2>&1"

# Full, from genesis: no --from-block. Receipts before Byzantium (block 4,370,000) come from
# geth, since Erigon 3 serves them without the state root their receiptsRoot covers.
systemd-run --user --unit addr1-full-import -p MemoryHigh=3G -p MemoryMax=6G \
  --working-directory="$PWD" sh -c "ETH2SWARM_KEY=\$(cat key) exec ~/bin/ethswarm \
    --rpc http://127.0.0.1:8645 --receipts-rpc http://zbox.tail2ab6c8.ts.net:8561 \
    addr-import --state state --out export --init --units $UNITS \
    --trace-index ~/erigon-data/a1tr/mainnet --concurrency 4 --sort-memory-mb 128 \
    >> import.log 2>&1"
```

`$UNITS` is expanded when the unit is started; `\$(cat key)` when it runs, so the key stays
off the command line systemd records.

- **`--init` only on the first run.** Later runs resume from `--state`, and pass the same
  `--out`. Leaving `--init` and `--from-block` in is harmless: with a state they are checked
  against it, not applied again. A failed unit needs `systemctl --user reset-failed` first
  (step 0).
- **`--units`:** with `--trace-index`, the files must cover every block from the index's
  start to `--units · 64 − 1`. The run refuses otherwise, naming the first uncovered block and
  the largest `--units` the files allow. Without `--units` the target is every finalized
  unit, which is usually past the export.
- **Timing:** about 35–40 blocks/s at concurrency 4 on today's nuc. A month takes about
  1 h 45 min. The full history takes about 4–8 days, likely less with 64 GB and a higher
  concurrency.
- **The backfill resumes per slice.** The state is saved after every slice, and the export
  committed up to its end. A run that stops, from a reboot, a kill or a failed block, loses
  only the slice it was building: the next run logs "continuing the backfill after its last
  finished slice" and truncates the export to that slice's end. A level-16 slice takes
  1 to 27 hours on the nuc. A state from an importer before per-slice progress has none, so
  its backfill still starts over once.
- **Within a slice, the fetch resumes from a checkpoint.** Every `--checkpoint-minutes`
  (60 by default) the importer records how far the slice's fetch got and keeps its sort runs:
  the next run logs "continuing the slice from its checkpoint" and loses at most that
  interval. It needs the same `--state` and `--sort-dir`. A stop during the slice's build,
  after the fetch, still starts the slice over: the checkpoint is removed when the build
  starts, so a stop there fetches the whole slice again. The build takes minutes to an hour
  for an export (not measured for a level-16 slice yet); with `--bee` it includes the uploads, so a backfill runs with `--out`.
- **Long jobs (`.claude/agent/long-jobs.md`):** the backfill resumes by itself, and
  during a slice's fetch a stop loses at most a checkpoint interval
  (`--checkpoint-minutes`, 1 to 480; 0 turns checkpoints off). A stop during a slice's
  build still loses the slice's whole fetch, since the checkpoint is removed when the build
  starts; with `--bee` the slice's uploads are redone and stamped again too. A level-16
  slice takes 1 to 27 hours, so the full history and the year of `docs/address-index.md`
  are not started until a slice's work is in steps of at most 8 hours (keeping the fetch
  through the build is the first change for that). The month is under 8 hours. The
  end-to-end test stops it right after a fetch checkpoint, between a slice's write and its
  save, and between slices. Still to test: a stop late in a checkpoint interval, a
  fetch-checkpoint stop with `--bee`, and a stop with `--bee` that continues into a next
  slice; still to measure: a level-16 build.
- **An export's `committed` advances after every backfill slice,** not only at the end. An
  `addr-upload` started during the backfill therefore uploads, and stamps, the finished
  slices days before head 0 exists. That is safe (a client reads nothing without a head),
  but the batches are spent from then on.
- **Progress:** `tail -f import.log` shows one line per backfill slice, then one per head.
- **Without traces:** leave out `--trace-index` (and `--receipts-rpc` if the start is after
  Byzantium). `--traces` would read `trace_block` instead, which is exact for everything
  except a failed internal creation, but runs at 1–2 blocks/s.

## 3. Postage batches

```sh
# The node's batches: depth, fill of the fullest bucket, immutable or not, lifetime, which
# export uses which
ethswarm --bee http://localhost:1735 stamps --export ~/addr1-<name>/export

# What an export needs: the smallest depth with the fullest bucket at most half full, and with
# --days the cost and the command to buy it (immutable, labelled)
ethswarm --bee <bee> stamps plan ~/addr1-<name>/export --days 30 \
  --label "addr1 chain 1, owner <owner>, from <first block>"
```

- **The example:** the month index, followed to unit 413,417, stamps 852,615 chunks with a
  fullest bucket of 33, which calls for depth 23.
- **Lower batches:** with lower slices in the export, `plan` also sizes the permanent batch
  and a lower batch apart. A lower batch needs only its slices' lifetime plus `--grace-days`
  (default 7). Run `plan` again with those `--days` and its own `--label`.
- **On bee-factory** blocks are 1 s, so pass `--block-secs 1`. On Swarm mainnet (Gnosis
  Chain) the default of 5 s is right.
- **Buying, topping up and diluting are the owner's.** `plan` prints the command and buys
  nothing. Bee refuses a balance of 24 hours or less, and `plan` refuses to print one.
- **Record every batch ID an index uses** in its PR or issue. The tools record them too:
  `addr-upload` in `export/uploaded.json`, `addr-import` without `--out` in its state.
  `stamps --export <dir> --state <dir>` lists them.

## 4. Upload

```sh
# To bee-factory (worker 1 holds the funds and the batches)
ethswarm --bee http://localhost:1735 addr-upload ~/addr1-<name>/export --batch <batch id> \
  --concurrency 8

# With lower batches for the short-lived slices
ethswarm --bee <bee> addr-upload ~/addr1-<name>/export --batch <permanent batch> \
  --lower-batch <batch> --lower-batch <batch> --concurrency 8
```

- **Resumable:** an upload resumes where the last one of the directory stopped.
  `--from-start` sends everything again, which another batch requires.
- **Long jobs (`.claude/agent/long-jobs.md`):** an upload resumes by itself from
  `uploaded.json`, on the batches the owner named for it, in a later conversation too.
  Where that record lives, which recorded batches a resume passes, and when a resume asks
  or is reported as failed instead, is rule 4 of `postage.md`. It saves at a head and
  every 2,048 records. The end-to-end test resumes only an upload that had finished; a
  resume after a stop just before a save is still to be tested.
- **`--batch` is required** on every node but bee-factory, even to resume.
- **Capacity check:** before sending anything, the upload counts its chunks per bucket of
  each batch and refuses a batch that cannot take them. `stamps plan` sizes one that can.
  Each chunk address counts once per batch (up to 16.8 million distinct chunks and 32 batches), and the
  counts add up, an upper bound as of the
  start. The one exception is `--from-start`
  into the single batch every earlier upload used, with no lower batch: there the chunks
  take their old slots. `--no-capacity-check` skips the check. A lower batch must be usable
  (confirmed by Bee) before the upload starts.
- **Origin check:** the upload checks the index's origin first, and refuses an export whose
  key already published another index.
- **Mainnet Swarm** takes the same command, with `--bee` pointed at a Bee node on Swarm
  mainnet: Gnosis Chain, a funded wallet, and batches the owner bought. Since 2026-12-06 the nuc's
  `bee-mainnet` is one, funded, and publishes the explorer (step 10); see
  [sepolia-notes.md](sepolia-notes.md) for running another. A month is about 1.7 GB of
  export and half an hour of upload on bee-factory (2.3 GB once it has followed the tip for
  two more days). Following grows it in steps, not at a rate: the log keeps every merged
  copy, and a high-level merge can add the whole index again.

## 5. Keep it current

An index without `--trace-index` can follow the chain. One unit is 64 blocks, about 13
minutes, and is imported once it is finalized.

```sh
cd ~/addr1-<name>
systemd-run --user --unit addr1-<name>-follow -p MemoryHigh=3G -p MemoryMax=6G \
  --working-directory="$PWD" sh -c 'ETH2SWARM_KEY=$(cat key) exec ~/bin/ethswarm \
    --rpc http://127.0.0.1:8645 addr-import --state state --out export --follow \
    --concurrency 4 --sort-memory-mb 128 >> follow.log 2>&1'
systemd-run --user --unit addr1-<name>-upload -p MemoryHigh=1G -p MemoryMax=2G \
  --working-directory="$PWD" sh -c 'while true; do ~/bin/ethswarm --bee http://localhost:1735 \
    addr-upload export --batch <batch id> --concurrency 8 >> upload-follow.log 2>&1; \
    sleep 600; done'
```

`--follow` is refused with `--trace-index`: the files end where their export ended. A traced
index can be extended in steps instead:
1. Export the new blocks into the same directory, `--from <the previous --to + 1>`. A file
   boundary would leave a gap, and an earlier start overlaps a file with other boundaries.
2. Run `addr-import --units <new target>` with the same `--state`, `--out` and
   `--trace-index`. The files of blocks already imported must stay, since merges read them
   again.

## 6. Check

```sh
# The published index: every slice, bucket and spill file of the head (default: the origin)
# (checks each slice's last block hash and the head's timestamp against --rpc)
ethswarm --bee http://localhost:1733 --rpc http://127.0.0.1:8645 addr-verify --owner <owner> \
  --chain-id 1 [--units <n>]

# An address, newest first, from the queen (1733); the head it reads aims at --rpc's finalized
# block
ethswarm --bee http://localhost:1733 --rpc http://127.0.0.1:8645 addr-lookup <address> \
  --owner <owner> --chain-id 1 --limit 20

# The same, compared with the chain itself: every block of the range is detected again from
# --rpc (TRACE from the index's own frame-index directory, else trace_block). Check a recent
# window with --since <units − 1000> (64,000 blocks, ≈ 30 min at the import's rate; <units> is
# the head's, as the last "head published" line of the import log shows). The whole month
# takes about 1.5 h. From genesis it would refetch 26 M blocks, about a week, and need
# --receipts-rpc below Byzantium: do not.
ethswarm --bee http://localhost:1733 --rpc http://127.0.0.1:8645 addr-lookup <address> \
  --owner <owner> --chain-id 1 --limit 20 --since <units − 1000> \
  --against-chain --trace-index ~/erigon-data/a1tr/mainnet-month --concurrency 4

# The inspector: heads, slices, buckets and lookups in a browser. Name the nodes: the default
# list has the unpatched ports, which on the nuc are the standalone mainnet Bee (`bee-mainnet`), not bee-factory
ethswarm --rpc http://127.0.0.1:8645 serve --owner <owner> --node queen=http://localhost:1733 \
  --node worker1=http://localhost:1735 [--tailscale]
```

Read from the queen (1733), not the node you uploaded through, so that a lookup also proves
the data reached the network.

## 7. Measure (`addr-stats`)

The tables in [address-index.md](address-index.md) (*Measurements*) come from:

```sh
# Per era: nine windows of 2,048 blocks (≈ 3–6 h with trace_block)
systemd-run --user --scope -q -p MemoryHigh=3G -p MemoryMax=6G \
  ~/bin/ethswarm addr-stats --rpc http://127.0.0.1:8645 \
  --receipts-rpc http://zbox.tail2ab6c8.ts.net:8561 --traces --concurrency 4 --level 5 \
  --at 1000000 --at 4000000 --at 7000000 --at 10000000 --at 13000000 \
  --at 16000000 --at 19000000 --at 22000000 --at 26400000 > level5.md 2> level5.log

# Slice lengths: 16,384 blocks
... addr-stats ... --level 8 --at 26400000 > level8.md 2> level8.log
```

Progress goes to the log every 30 s. A window before Byzantium needs `--receipts-rpc`.

**Long jobs (`.claude/agent/long-jobs.md`):** `addr-stats` keeps no state. It prints each
window's table when that window ends, but a rerun fetches every window again unless the
finished `--at` are left out by hand. It is not started until it resumes by itself.

## 8. The checkpoint table for Myotis

The hash of every 1024th block, from genesis up to a finalized block. Myotis bundles it as a
trust anchor (its `docs/ideas/deep-block-verification.md`, decision D1).
- **The walk:** every header is hashed here and linked by `parentHash` down to the genesis
  hash. None of the node's hashes is used.
- **The top:** pinned by a second source, `--top-hash` or `--cross-check`, before anything is
  written. A run with neither is refused.

```sh
mkdir -p ~/checkpoint-table && cd ~/checkpoint-table

# Full build (≈ 40 min; header-only, light on Erigon; resumes from <out>.work after a stop)
systemd-run --user --unit checkpoint-table -p MemoryHigh=2G -p MemoryMax=4G \
  --working-directory="$PWD" sh -c 'exec ~/bin/ethswarm --rpc http://127.0.0.1:8645 \
    checkpoint-table --out mainnet-1024.hashes --concurrency 8 \
    --cross-check http://zbox.tail2ab6c8.ts.net:8561 > table.out 2> table.log'

# Extend for a release (seconds to minutes): from the last entry up to the new finalized block
ethswarm --rpc http://127.0.0.1:8645 checkpoint-table --extend mainnet-1024.hashes \
  --out mainnet-1024.next.hashes --cross-check http://zbox.tail2ab6c8.ts.net:8561
```

**Output:** `<out>` is 32 bytes per entry, entry *i* the hash of block *i*·1024. `<out>.json`
is its sidecar: the top and what pinned it, the genesis, the table's keccak256, the source
client, and `extended_from` for an extended table.
- **Extending:** an extension must reproduce the old last entry and pass through the old top.
  `--out` must be another file; the old pair is never changed.
- **Handing it to Myotis:** give the table, its sidecar and its sha256 and keccak256 to
  Myotis's issue (VesperBats/myotis#899). There it becomes a pinned asset, checked against its
  keccak256 when loaded.

## 9. bee-factory

```sh
node ~/tools/bee-factory-patched/dist/cli.js start --tag v2.8.3   # the patched ports
curl -s localhost:1733/status | python3 -m json.tool                # beeMode full, 4 peers
curl -s localhost:1735/wallet | python3 -c 'import json,sys; print(json.load(sys.stdin)["chainID"])'   # 1337
```

**bee-factory is not durable: a reboot wipes its chain and every chunk.** After one:
1. Start it again.
2. Re-upload each export with `addr-upload <export> --from-start --batch <a batch of the new
   chain>`; the old batch IDs are gone.
3. Restart the follow and upload units of step 5.
4. Read the queen's peer id again (`curl localhost:1733/addresses`) for anything that dials
   it, such as Myotis's Swarm node.

## 10. The explorer on Swarm mainnet

What runs, the key, the feed and the batches: [mainnet-run.md](mainnet-run.md). Against
`.claude/agent/long-jobs.md`, none of its jobs is checked yet. Their user units restart them
by themselves (`Restart=always` or `on-failure`), so whether that is acceptable for each is
put to the owner in the PR that adds this step (PR 112); the answer and its date go here.
Signed off by the owner on 2026-12-15 in the project thread ("3 a-e -> yes", asked after
claude-review of PR 174): the follower's catch-up and the upload rounds as below; the state1
upload with a saved group of 4,096 records as its step (no `--hours`); the stepped jobs
(`state1-dump-erigon`, `state1-storage`, `state1-code-stage`, `state1-storage-stage`) stopping
only between units, with `--hours` 7.5 by default (and in `state1-dump-erigon.sh`) so that a
step and the unit in progress stay inside 8 hours; and `bee-factory-week.sh` with `NOSYNC=1`
starting over after a machine crash (bee-factory loses its chain at a reboot anyway).

- **The follower's catch-up** (`scripts/mainnet-week.sh export`): resumes from its state
  directory; on this window a catch-up was minutes (3,096 blocks in about 22 minutes on the
  nuc). Not checked: an interrupt just before a save.
- **The upload rounds** (`scripts/mainnet/upload-loop.sh`): each resumes from the export's
  `uploaded.json`; the first blocks1 round (980 MB) took about 18 minutes. Not checked as
  above.
- **The state1 upload** (`state1-upload`; nibble 0, 593,463 records, on 2026-12-06/07, the whole base of block 26,651,700,
  9,502,712 records, since 2026-12-20, issue 215): resumes from
  `upload.json` (docs/state1.md). The end-to-end test stops it once in each phase and resumes
  it on the flat cut (state1.md, *Running it*); not covered is the mainnet cut's step from one
  staged file to the next. Estimate from the nibble-0 run on the nuc's Bee: 593,463 records in about
  8 hours (2026-12-06/07, with an RPC outage in between), so one saved group of 4,096
  records is about 3 minutes, and a stop loses about that.
- **The state1 storage and code upload** (on Wasp first, on mainnet since 2026-12-20; `state1-upload-storage`,
  beside a base whose `state1-upload` is done; PR 167, 2026-12-14): resumes from
  `upload-storage.json`, a group of 4,096 objects at a time. Its unit test stops it after a
  saved group in each phase (stored, fetched back) against an in-process Wasp and resumes it
  to the end. A stop loses one group; the batch's capacity is checked before the first group
  only (a resume could not fail it), so a restart reads nothing again. It has no `--hours`: whether a saved group counts as a step of
  `.claude/agent/long-jobs.md` was the owner's to sign off, as for `state1-upload`
  (docs/state1.md, *Running it*): signed off on 2026-12-15 in the project thread, at 00:39
  ("That's fine", on this unit and a restart that read every staged file again) and at 00:41
  ("The resume granularity is fine"). Since 4e29db1 (the same day) a restart reads nothing
  again: the cost of a stop went down, the unit stayed the same. Not checked yet: an interrupt on a real base, and its
  rate (to be measured on the full base's run on Wasp).

## Open, as of 2026-11-22

- **`--follow` with a frame index** (an export that keeps up, and an import that re-reads
  its files).
- **A Bee node on Swarm mainnet,** and its funding, for publishing the full index: the
  nuc's `bee-mainnet` since 2026-12-06 (step 10).
