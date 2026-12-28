# Explorer follower: sink and dataset interfaces (M1)

Status: **draft, 2026-12-03**, for the M2 (blocks1), M3 (tx1) and M6 (lc1) work to build
against while M1 is written. Part of [explorer-follower-plan.md](explorer-follower-plan.md).
The sink is code (`src/sink.rs`, used by `addr-import` already); the dataset interface is
the shape the follower will call, and changes only with notice to those milestones.

## Chunk sink (`crate::sink`)

One `Sink` per dataset: it holds that dataset's signing key and either its own batches
(Bee, the default) or its own export log (`--out <dir>/<dataset>`). Both kinds take the
same objects in the same order, so an export uploaded later stores what streaming stores.

| Call | What it does |
|---|---|
| `sink.stamp(life).await -> Stamp` | Chooses the batch once for a group of objects (`life` in 64-block units, `None` permanent). Datasets without lower batches pass `None`. |
| `sink.writer(stamp) -> Writer` | A group stored in any order among itself, with bounded concurrency on Bee. |
| `writer.put(Object).await` | `Object::Chunk { address, wire }`, `Object::File { reference, data }` (`POST /bytes`, no erasure coding), `Object::Soc { identifier, payload }` (the sink signs). |
| `writer.finish().await` | Returns once every object of the group is stored (or appended). A writer dropped unfinished stops its uploads, with a warning. |
| `sink.put(Object, stamp).await` | One object, stored (or appended) when it returns. |
| `sink.put_record(identifier, payload).await` | A write-ahead record (head, origin, anchor, `lc1` record) on the permanent batch; in an export a `HEAD` record, a barrier for the uploader. One SOC: at most `sink::RECORD_MAX` (4,096) bytes. Save it in the state file **before** this call. |
| `sink.checkpoint() -> Saved`, `sink.commit(&saved)` | Around every save of the state file: an export's log is synced first and released to the uploader only after the state is saved. `sink.save(|saved| …)` does both for a single sink. |

Rules every dataset keeps:

- **Deterministic objects** (chunks, files, buckets, bodies, slices) may be put again after
  a crash; they must come out byte-identical.
- **Records** (anything whose content depends on timing: heads with a `pending` list, the
  best `lc1` update of a period) are built once, saved, then `put_record`; a resumed run puts
  the saved bytes again and never rebuilds them.
- **Inside a dataset**, objects before the objects that name them (buckets before
  descriptors); `writer.finish()` between the two.
- **Only a record is a barrier in both modes.** Streaming stores everything in the order the
  calls return. An export keeps one order when it is uploaded: everything appended before a
  record is stored before that record (`addr-upload` sends the objects between two `HEAD`
  records concurrently). So a reader may take a record as the promise that what it names
  exists, but not an object put with `sink.put`, and not the order between datasets (each
  has its own log, uploaded on its own).
- **A record is one SOC**, at most 4,096 bytes. A larger one (an `lc1` period update,
  blocks1's period proof) is a file put in `block` plus a record that names it. The follower
  checks the size when a `Prepared` is made, before it is written ahead, so an oversized
  record stops the run before it is saved.
- **Write-once records in an export**: a dataset built for `--out` gets no Bee node, so it
  cannot check that its key has not published the same records already. `addr-upload`
  checks the origin of addr1, tx1 and blocks1 before a fresh upload (`origin_of` in
  `src/addr/export.rs`): a dataset whose records are write-once (an origin, heads by index)
  adds its origin there in the PR that adds the dataset.
- **Batches**: one batch set per dataset, given with `--batch`/`--lower-batch` per dataset,
  never a node's first usable batch (on bee-factory alone a missing `--batch` takes it, for
  one dataset at most); a batch named for two datasets is refused; every batch immutable
  (`Stamps::open` refuses others).
  The follower's Bee sinks stop cleanly, naming the batch, once a batch's fullest bucket is
  `--max-fill` full (default 0.9), or has fewer than 16 chunks free (at most half a
  bucket, so a small batch stays usable), checked when a batch is chosen, at most every
  10 s. A large group (a deferred merge, one stamp for its whole upload) is checked once
  before it starts, so the check is best effort for it.

## Dataset (`crate::follow`)

The follower fetches each finalized block once, checks it against its header, and hands it
to every dataset in the fixed order blocks1, tx1, addr1, state1, lc1:

```rust
/// One finalized execution block (`addr::fetch::FullBlock`): the header re-hashes to the
/// block hash the node reports (AuRa seal included on Gnosis), the body matches the header's
/// transactions, ommers and withdrawals roots, and the receipts match `receiptsRoot` and the
/// transactions one by one.
pub struct Block {
    pub block: chain::VerifiedBlock, // hash, consensus `Header`, `Body` (TxEnvelope), aura
    pub receipts: Vec<alloy::rpc::types::TransactionReceipt>,
    // addr1's traces are fetched by addr1 (M4); state1's base comes from a state dump (M5).
}

/// A record to write ahead: built, saved in the follower's state, then `put_record`.
/// `Prepared::new(identifier, payload) -> Result<Prepared>` refuses a payload over
/// `sink::RECORD_MAX`.
pub struct Prepared {
    pub identifier: B256,
    pub payload: Vec<u8>,
}

pub trait Dataset: Send {
    /// "blocks1", "tx1", …: its section of the state file and its export subdirectory.
    fn name(&self) -> &'static str;
    /// The first block it still needs. A per-unit dataset (tx1, addr1) that stopped inside a
    /// unit returns the unit's first block, so it sees the whole unit again; the follower
    /// fetches from the smallest over all datasets, never before the window's first block,
    /// and hands a block only to the datasets that still need it. A new window that starts
    /// inside a unit: the dataset fetches that unit's earlier blocks itself (addr1's
    /// backfill, tx1's lead-in). `u64::MAX` once it has ended for good (blocks1's end
    /// record): the follower stops when every dataset of the window has ended.
    fn resume_from(&self) -> u64;
    /// Publishes the deterministic objects `block` adds, through `sink`, and returns the
    /// records to write ahead for it (often none: tx1 and addr1 publish per 64-block unit).
    /// Its objects must be stored when the future resolves, except a background merge's,
    /// which the dataset tracks itself (in its `pending` lists) and whose failure it returns
    /// from the next call.
    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>>;
    /// On a clean stop (the end of a bounded run, Ctrl-C): waits for its background merges
    /// and returns any records they make due. A crash or a kill abandons them instead, and
    /// the resumed dataset builds every merge still listed as pending again, as
    /// `addr-import` does.
    fn finish<'a>(&'a mut self, sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>>;
    /// The dataset's own progress, saved in the follower's state file with the records it
    /// returned, and handed back to its constructor on resume.
    fn state(&self) -> serde_json::Value;
    /// Called once per poll while the follower waits for the next finalized block: records
    /// that come due without a block (an `lc1` update while finality stalls). Saved and
    /// published like a block's. Defaults to none.
    fn tick<'a>(&'a mut self, sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>>;
    /// Whether it reads the execution blocks. Defaults to yes. A run whose datasets all say
    /// no (lc1 alone, after the other datasets stop) fetches no blocks, only ticks, and
    /// retries a failed tick a slot later (an hour of failures in a row stops it). Saying no
    /// commits the dataset to leaving itself as it was when its `tick` fails.
    fn needs_blocks(&self) -> bool;
    /// Why its last tick published nothing although what it tried failed, for a dataset
    /// that logs such failures instead of returning them (lc1: a beacon node down, or its answer unusable).
    /// A clock-only run counts such a tick as failed. Defaults to `None`.
    fn stalled(&self) -> Option<String>;
}
```

A window's datasets are fixed, with one exception (M6, owner's decision of 2026-12-04):
`--datasets lc1` may go on alone on the window's state directory. The follower checks only
that the other datasets have no saved record left to publish (that they reached the
window's end is the operator's to see). Their part of the state is kept unchanged.

Each dataset is constructed (`follow::open_dataset`) from an `OpenDataset`: the provider,
the Bee node (`None` for an export), the beacon node of `--beacon` (one flag for every
dataset that reads the consensus layer), chain id, signer, the window's first block, the
block the window ends after for good (`--to` with `--end`, for a dataset that ends there in
its `finish`: blocks1's end record), the follower's Ctrl-C flag (a dataset may cut its
`finish` short on it: blocks1 abandons its end, before or during it), its saved
`state()` (or none, for a new index), and a work directory of its own, `<state dir>/<name>/`, for whatever it keeps between blocks (tx1's
entry log for its merges) and for its sort runs. (`follow` has no `--sort-dir` and no
sort-buffer flag yet: addr1 sorts in its work directory with `addr-import`'s defaults, a
512 MiB buffer and merges from level 6 in the background; M4 makes them flags.)

A period-driven dataset (lc1, blocks1's period proof records) decides inside `block` whether
the block closes a period or advances finality, and reads its beacon node itself.

Per block the follower runs:

1. every dataset's `block`, in order (its objects are stored when each returns);
2. `checkpoint` on every sink, then saves the state: the block number, each dataset's
   `state()`, and every returned record, as prepared; then `commit` on every sink;
3. `put_record` for each prepared record, in dataset order;
4. saves the state again with the block done and no record prepared.

A resumed run first puts every prepared record of the state, unchanged, then continues from
the smallest `resume_from()`. So a crash redoes at most one block's deterministic objects,
or for a per-unit dataset (tx1, addr1) the objects of the unit it stopped in.

## Record kinds

Agreed between the sessions, 2026-12-03, for the one-byte kind each dataset's records
carry: block store 1–3, addr1 4–8, tx1 9–10, blocks1 11–15, lc1 16–20, state1 21–26
(added 2026-12-05, [state1.md](state1.md)), and blocks1's tip record 27 (added 2026-12-05,
[explorer-live.md](explorer-live.md)), and blocks1's header and tip records with codecs, 28
and 29 (added 2026-12-07, [blocks1.md](blocks1.md), *Compression*). control1 has 50–52
(added 2026-12-26, [control-index.md](control-index.md)).
