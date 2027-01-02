# The catalog feed: how other apps find the datasets

Status: **built, no feed published yet** (specified on the owner's go-ahead of 2026-12-22,
built on that of 2026-12-24, both in the project thread). It defines the feed, its JSON file
and what a reader may trust it for. *The software* names what writes and reads it,
*Settings* what the owner chose for the feed that goes live.

## Why

The datasets on Swarm can be read by any app: a record's address follows from its
identifier and the owner's address, and most of what it holds is proved against the chain.
What an app cannot find out is **where to start**. The owners are written only in the config
inside each explorer release (`explorer/configs/mainnet.json`), so another app has to copy
them, and its copy breaks when one changes:

- A **new dataset of the same name takes a new owner key**: one key publishes one `state1`,
  one `blocks1` and so on per chain ([state1.md](state1.md) and [blocks1.md](blocks1.md),
  *Identifiers*). state1's owner changed that way on 2026-12-22, with a new base.
- A **new postage batch changes nothing for a reader**: the same records under the same key
  have the same addresses. But data on a batch that runs out is gone, and nothing tells an
  app when that is due.

The explorer's own entry point (`ethOnSwarm.eth`) is fixed, but it leads to a web page.

## What an app needs

| | From |
|---|---|
| Software that reads the records | the record formats in `docs/`; `crates/format`, `crates/verify` and `crates/wasm` (Apache-2.0, not published as packages yet) |
| Access to Swarm | a Bee node or a gateway |
| The chain ID, and each dataset's owner, range and record kinds | **the catalog** |
| How long the data is paid for | **the catalog** (a claim, *Trust*) |
| A recent light-client checkpoint | a source the app trusts, **not the catalog** (*Trust*) |
| A correct clock | the device ([verification-gaps.md](verification-gaps.md)) |

It needs no batch ID, no key and no RPC.

## The feed

One Swarm **sequence feed**, the kind the web app's releases use:

| | |
|---|---|
| Owner | a key of its own, used for nothing else |
| Topic | `keccak256("eth2swarm-catalog/1")`; the `1` is the major version (*Versions*) |
| Update `n`, from 0, no gaps | the single-owner chunk with identifier `keccak256(topic ‖ n)`, `n` as a big-endian u64; its payload is `timestamp (u64, big-endian, Unix seconds) ‖ reference (32 bytes)`; the timestamp is the file's `updated` |
| Reference | a Mantaray manifest with one file, `catalog.json`, also its index document |

An app ships the feed's **owner and topic** as constants. The feed manifest gives the same
file over plain HTTP, `GET /bzz/<feed manifest>/`, and an ENS name points to that manifest,
for people and as the way back if the key is lost. An app does not need ENS: resolving it
needs an RPC or a proof from chain state.

The file and the manifest are plain chunk trees, without erasure coding: a reader refuses
others (their root chunk's span is not a size it takes).

The feed is not the only possible one. Anyone who publishes these datasets can publish a
catalog of the same form under their own key, and an app can ship several.

## `catalog.json`

UTF-8 JSON, at most 64 KiB: a reader refuses a larger file, or a larger manifest node, by the
span of its root chunk, before it reads below it, and through `/bzz` stops at 64 KiB. An
example with the coordinates of `webapp-v0.4.0` (2026-12-22); `paidUntil` is what the batches'
balances on Gnosis Chain gave that day:

```json
{
  "schema": 1,
  "updated": "2026-12-22T16:00:00Z",
  "movedTo": null,
  "datasets": [
    {
      "dataset": "lc1", "chain": 1,
      "owner": "0xf234bf24d08b794704a2ef11d60ffe967a904d16",
      "status": "live",
      "firstPeriod": 1053,
      "kinds": [16, 17, 19, 20],
      "paidUntil": "2027-02-04",
      "batches": ["f372e245cd3f8bcb62273a97e6bdaadf8cb380c86af585c7cfe520708c43e094"]
    },
    {
      "dataset": "blocks1", "chain": 1,
      "owner": "0xf234bf24d08b794704a2ef11d60ffe967a904d16",
      "status": "live",
      "first": 26570380, "last": null,
      "kinds": [11, 12, 13, 14, 15],
      "paidUntil": "2027-01-21",
      "batches": ["ded6e51d55d00ef6bb5dd7b2e6bbaf7bbc2f17f3206b684404a4108ebdc88445"]
    },
    {
      "dataset": "tx1", "chain": 1,
      "owner": "0xf234bf24d08b794704a2ef11d60ffe967a904d16",
      "status": "live",
      "first": 26570368, "last": null,
      "kinds": [6, 9, 10],
      "paidUntil": "2027-01-21",
      "batches": ["968935ec9806b2794c78d67623226b953d48279ee5c52c0d143a331349ff9c37"]
    },
    {
      "dataset": "addr1", "chain": 1,
      "owner": "0xf234bf24d08b794704a2ef11d60ffe967a904d16",
      "status": "live",
      "first": 26570368, "last": null,
      "kinds": [4, 5, 6],
      "paidUntil": "2027-01-21",
      "batches": ["d213e797858e2982516e4da5604695b651ee004b3b57b27d1e3c11ffe21b3464"]
    },
    {
      "dataset": "head", "chain": 1,
      "owner": "0xf234bf24d08b794704a2ef11d60ffe967a904d16",
      "status": "live",
      "kinds": [18, 27],
      "rolling": true
    },
    {
      "dataset": "state1", "chain": 1,
      "owner": "0xd942f11e5f5cb9aca57ac15a298e6d478a1cc457",
      "status": "live",
      "base": 26651700, "last": null,
      "versions": { "accounts": true, "storage": false },
      "kinds": [21, 22, 23, 24, 25, 26, 30, 35, 36, 37, 38, 39, 40, 41, 42, 47],
      "paidUntil": "2027-02-04",
      "batches": [
        "65f1b9356df6d2bf6b325c3f2728a3c576340b89da9cb2b5ec64c6d2f405dfc1",
        "bc017e96aa2c55be3f21d406fd196a1246419fa8ba1a016a7d21a5a7f38b9295"
      ]
    }
  ]
}
```

### Top level

| Field | Meaning |
|---|---|
| `schema` | the major version, equal to the topic's. A reader refuses any other |
| `updated` | when this file was made: UTC to the second, as `2026-12-22T16:00:00Z` |
| `movedTo` | null, or `{"owner", "topic"}` of the feed that replaces this one (*Versions*); `topic` is the string, `eth2swarm-catalog/2`, not its hash |
| `datasets` | the entries, below, a preferred one before its equals |

### An entry

| Field | Meaning |
|---|---|
| `dataset` | the name in the records' identifiers (`eth:<chain>:<dataset>:…`), or `head`: the newest blocks, `lc1`'s optimistic records and `blocks1`'s tip records under one owner ([explorer-live.md](explorer-live.md), *Head blocks*); or `addr1-tip`: `addr1`'s tip index ([address-index.md](address-index.md), *Tip index*), an entry of its own under the head's owner, so that a reader without the index still takes the head's |
| `chain` | the chain ID in the identifiers |
| `owner` | the address that signs the records: `0x` and 40 hex digits, written in lower case; a reader ignores case |
| `status` | `live`: grows with the chain. `ended`: complete, no longer grows. `retiring`: replaced by another entry and not extended; readable until `paidUntil` |
| `first`, `last` | blocks1, tx1, addr1: the first and last block covered; `last` null while it grows. tx1 and addr1 start at a 64-block unit, so up to 63 blocks before blocks1. control1: the first and last block it says who controls what at, both the last of a 64-block unit; `first` is its first base's |
| `firstPeriod` | lc1: the oldest sync-committee period with an update record |
| `base`, `last`, `versions` | state1: the base's block, the last block with a version (null while it grows; `base` if none), and whether accounts and storage are followed after it. Without storage versions, storage is as of `base` |
| `kinds` | every record kind a reader can meet in it, now or when it ends (blocks1's 15). A reader that does not know one of them skips the entry and says it needs a newer version |
| `paidUntil` | `YYYY-MM-DD`, the UTC day on which the first of its permanent batches runs out at the storage price when the file was made; an estimate |
| `rolling` | true: short-lived batches, replaced as they fill; no `paidUntil`, and old records disappear |
| `batches` | optional: the permanent batches, each 64 lower-case hex digits without `0x`, for whoever wants to check them on Gnosis Chain or top them up (*Trust*) |

A dataset may have several entries: blocks1 in segments (an ended part and a live one), or an
old and a new state1 base. Which one a reader takes, `live` before `ended` before `retiring`
where several fit, and the first listed among equals:

- **a block `n`** (blocks1): the entry whose range holds `n`;
- **a transaction hash** (tx1): one entry after the other; it is missing only when all miss;
- **an address** (addr1): all entries, their results joined and each transaction kept once
  ([explorer-live.md](explorer-live.md), *What the app changes*);
- **the contracts an address controls** (control1, [control-index.md](control-index.md)): the
  `live` entry only; an older one says who controlled what then;
- **state at block `n`** (state1): the entry with the newest `base` at or below `n` whose
  `last`, if any, is at or above `n`; for the newest state, the `live` entry with the newest `base`;
- **`lc1`**: an entry whose `firstPeriod` is at or below the period of the app's checkpoint or
  saved state;
- **`head`** and **`addr1-tip`**: the `live` entry only. An `addr1-tip` of another owner than
  the head's in use is not read: its anchors are of the blocks that head names.

A reader that cannot read a dataset's `live` entry (it lists a kind the reader does not know)
may take the `retiring` entry it replaces in its place, the head's included, for as long as
that one's batch lasts. The explorer does so if it reaches at least as far as every `ended`
entry. It takes no `retiring` entry past its `paidUntil`.

Where an entry and the dataset's own origin record disagree, the origin record counts.

An entry is removed before its data runs out; earlier feed updates keep the history for as
long as their batch lives.

## Trust

The catalog says where to look, never what is true. Whoever holds its key, or a gateway that
serves another file to an app that does not check the feed's signature, can:

- **hide data**, or name an owner that publishes nothing or an old state;
- **name another index publisher**, whose tx1, addr1 or control1 leaves entries out or adds what
  cannot be checked (`TRACE` entries; [verification-gaps.md](verification-gaps.md));
- **name batches of their own**, so that whoever tops them up pays for someone else's storage.
  An app that offers a top-up takes batch IDs only from a catalog whose signature it checked,
  and shows them as the publisher's claim.

They **cannot forge** a block, a transaction, a receipt, an account or a balance: those are
proved against a header the light client verified, whoever signed the record.

That holds only while the light client's checkpoint comes from elsewhere. A forged checkpoint
names a sync committee of the attacker's own, and everything after it verifies. So the
catalog holds none: an app ships one or asks the user, as the explorer does, or asks sources
it trusts.

The light client refuses a checkpoint more than 13 periods old on mainnet (about 14.8 days;
[wasm-verifier.md](wasm-verifier.md)), so an app that ships one needs a release every two
weeks, or a saved light-client state, or another trusted source. The catalog does not solve
that, on purpose.

`paidUntil`, `status` and the ranges are the publisher's claims. A batch's balance can be
checked on Gnosis Chain; that a dataset's data is really on the batches named cannot.

## Reading it

1. Find the newest update: probe the feed's indexes upwards from the last one known. Through
   a gateway, check the chunk's signature against the shipped owner, then every chunk of the
   manifest and the file against its address. With one's own Bee node, `/bzz` does that.
2. Refuse an update older than the newest seen before: keep that index (through `/bzz`, its
   `updated`) and the file. A node that withholds a newer update cannot be told from there
   being none. The index belongs to one feed (owner and topic): one reached through `movedTo`
   starts at 0 again.
3. Refuse another `schema` or a file that does not parse. Ignore unknown fields, and skip an
   entry whose `dataset` or `status` is unknown; the rest of the file stands.
4. If no update can be read, go on with the kept file, else with a copy shipped in the app.
5. Read it again once a day. Read it also when a dataset's records are not found, but at most
   once an hour, since single misses are routine (a skipped slot, a hash tx1 does not hold).

## Versions

There are three, each with its own job:

| What | Where | Changes when |
|---|---|---|
| Record format | the version byte and the kind in each record (`"E2S" ‖ 0x01 ‖ kind`) | a record's bytes change; a new form is a new kind, listed in `kinds` |
| Dataset | the number in its name (`blocks1`) | its identifiers or layout change; the new one is an entry of its own |
| Catalog | the topic and `schema` | a field is removed or changes its meaning |

New optional fields, dataset names and `status` values do not change the catalog's version
(*Reading it*, step 3). A new major version is a new feed (`eth2swarm-catalog/2`); the old one
is kept up for a while beside it, and its last update names the new one in `movedTo`. A reader
follows `movedTo` only to a topic whose version it knows, and only one step, so while an old
feed is kept up, its newest update names the current feed, not one replaced since. A planned
change of key works the same way. For a stolen key it does not help (the thief can write
`movedTo` too): the ENS name is pointed at a new feed, and apps ship the new owner.

## Publishing

An update is written:

- **before** a new dataset or base replaces another: both are listed, the old one
  `retiring`, for the overlap of *Settings*;
- when a batch is bought, topped up or replaced, so that `paidUntil` stays right;
- when a dataset ends;
- at least two days before the first record of a new kind in an entry, counted from when the
  update reads back, since readers fetch the feed once a day. A new dataset needs no notice:
  its entry is added once its records are there;
- otherwise weekly (unless the key is kept off the host, *Settings*), so that an old `updated` shows a publisher that stopped.

The publisher reads each origin record and each batch before it lists them, and refuses an
entry it cannot read back.

**One version of each update, and no gap.** Before it puts update `n`, the publisher saves its
index and its exact bytes: the chunks of the file and the manifest, and the signed update.
After a crash or a failed put it puts those same bytes again, and it makes update `n + 1`,
with a later `updated`, only once `n` reads back through another node or a gateway (its own
node answers from its store, whether or not the chunks reached the network). It never relies
on the node to say which index is the newest: Bee answers a chunk it cannot reach as a missing
one, and a second version of an index would split the readers (`publish` in
`src/site_publish.rs`, which for that reason writes a feed only on a test stack).

An update is a handful of chunks. The feed has an immutable batch of its own, which outlives
every dataset's: when it runs out, all apps lose the way in. A reader without a saved index
starts at update 0, so the batch is topped up, or every update from 0 on is stamped again on
its successor before it runs out. The batch is proposed to and bought by the owner
(`.claude/agent/postage.md`).

A test stack (Wasp, bee-factory) has a catalog under another key, never this one.

## The recovery manifest

The recovery manifest was proposed on 2026-12-21 in the project thread, to rebuild the publisher's setup from
Swarm and the chain. The chain gives a batch's ID, depth and balance, but not which dataset it
serves. This catalog is the public part of that manifest: datasets, owners, bases and
batches. What only the publisher needs to run again (hosts, paths, where keys are kept) is
not public and never goes into the catalog; it is a separate, private file.

## Settings

Confirmed by the owner on 2026-12-24, but for the batch, which is proposed when it is to be
bought, and the notice of a new record kind, confirmed on 2026-12-26 and on 2026-12-28 limited
to a new kind in an entry. None changes the format. Also confirmed on 2026-12-28: `addr1-tip`
is an entry of its own, and the rules for it, for readers (*An entry*) and for the publisher
(*Publishing*, *The software*).

| Setting | Value |
|---|---|
| ENS name | a subname of the explorer's, `data.ethonswarm.eth`, its content hash set once to the feed manifest, after the first update is live |
| Key | a new one, on the host that runs the mainnet uploads, in a file of its own, with a copy in the owner's password manager; updates are automatic, weekly at least. The alternative, a key kept off that host and used by hand, was not taken: then there is no weekly update, and an old `updated` says nothing about the publisher. A stolen key cannot be taken back from the apps that ship it |
| Overlap when a base or dataset is replaced | 14 days, or until the old batch runs out if that is earlier |
| Overlap of two catalog versions | 90 days |
| Notice of a new record kind in an entry | listed in `kinds` at least 2 days before its first record. Readers fetch the feed once a day, so that leaves a day for reads that fail |
| Batch | proposed: immutable, depth 18 (4 chunks a bucket; at 17 a third chunk in a bucket could block the next update), below the floor of 21 that `postage.md` sets where `ethswarm stamps plan` has not counted the load, a year: about 33 xBZZ at the price of 2026-12-22. An intent only: the full proposal (rule 2 there), with the counted load, follows when it is to be bought |

## The software

**`ethswarm catalog`** (`src/catalog/`) builds, checks and writes it. Its input is a *list*: a
JSON file of the form above with `movedTo` and `datasets` only. `schema` and `updated` are
its own, and `paidUntil` comes from the batches, so a list that gives one of them is refused, as is
any field, dataset or status it does not know, a `live` range with a `last` or another
without one, and a permanent dataset without batches.

```bash
ethswarm --bee <node> catalog build list.json --check-bee <other node or gateway>
ETH2SWARM_KEY=… ethswarm --bee <node> catalog publish list.json --state <dir> \
  --batch <the feed's batch> --check-bee <other node or gateway> [--first]
ethswarm --bee <node> catalog show <owner>
ethswarm catalog feed <owner>
ethswarm --bee <node> catalog restamp --state <dir> --batch <new batch> --check-bee <…>
```

- `build` prints the file and writes nothing to Swarm. What it checks for each entry, read
  through `--check-bee` with every signature verified: blocks1's origin, its header record
  at `last` and, once ended, its end record; tx1's and addr1's origin and the head that
  ends at `last`; control1's likewise; lc1's update of `firstPeriod`, and that the period before is not there;
  state1's origin and its base's head; an optimistic record of the head's last 64 slots, and for
  `addr1-tip` the anchor of a block one of them names, with a bucket. An `addr1-tip` is listed
  only as `live`, beside its owner's live `head`; while the index is out for longer than those
  slots, its entry comes off the list, or no update is written. Every record read must be of a
  kind in `kinds`, but for the head's optimistic records that `addr1-tip` is checked by: its
  own `kinds` are 7 and 8. It does not check a state1's `last` or `versions`, nor that `kinds`
  is complete. The batches must be known to `--bee`; `paidUntil` is the day the first runs out.
  A batch that has run out stops the run, so an entry is taken off the list, or moved to
  another batch, before then.
- `publish` does the same and writes an update when it is due: the list changed, a
  `paidUntil` moved by two days or more, or the newest is a week old (less half a day). So it can run
  daily from a timer. It holds to *Publishing*: the exact bytes are saved in `--state`
  before the first is put, the content reads back before the feed names it, and an update
  left unfinished is put again as it was before anything else. `--first` starts a feed;
  without it an empty directory is refused, so a lost one cannot start a second version.
  **The state directory must be backed up**: the feed cannot be continued without it. The
  directory belongs to one owner and one chain of the node's (a test stack's feed cannot be
  carried on on mainnet). `--check-bee` must be another node, but on a test stack.
- `feed` prints the feed manifest's reference and the ENS content hash, from the owner's
  address or, without one, the key in `ETH2SWARM_KEY`; `restamp` puts every
  update again on a new batch, before the old one runs out. `publish` writes nothing while
  an earlier update is not on its batch.

`scripts/mainnet/run-catalog.sh` runs `publish` on the files of one directory (`key`,
`list.json`, `batch`, `state/`), daily from `e2s-catalog.timer` once both are installed. A run that
fails is mailed to `MAIL_TO` (`~/.config/e2s/mail.env`); the feed's batch is among those
`e2s-mainnet-batch-watch` mails about ([mainnet-run.md](mainnet-run.md)).

**`crates/format`** (`catalog`, `feed`, `manifest`) holds the checks without I/O, and
**`crates/wasm/js/catalog.mjs`** the reader over them ([wasm-readers.md](wasm-readers.md),
*The catalog*): the newest update, the kept copy, `movedTo`, and which entry to take.

**The explorer** reads it when its config names the feed's owner (`catalog`) and takes the
owners from it ([explorer-app.md](explorer-app.md), *The catalog*); the ones in its config
are the shipped copy, and its anchor stays in the release. No shipped config names one yet.

Not built: packages other apps could install, and a page that shows the catalog.
