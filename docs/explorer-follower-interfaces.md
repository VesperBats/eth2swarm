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
| `writer.finish().await` | Returns once every object of the group is stored (or appended). What comes after, comes after them. |
| `sink.put(Object, stamp).await` | One object, stored when it returns (a descriptor after its buckets). |
| `sink.put_record(identifier, payload).await` | A write-ahead record (head, origin, anchor, `lc1` record) on the permanent batch; in an export a `HEAD` record, a barrier for the uploader. Save it in the state file **before** this call. |
| `sink.checkpoint() -> Saved`, `sink.commit(&saved)` | Around every save of the state file: an export's log is synced first and released to the uploader only after the state is saved. `sink.save(|saved| …)` does both for a single sink. |

Rules every dataset keeps:

- **Deterministic objects** (chunks, files, buckets, bodies, slices) may be put again after
  a crash; they must come out byte-identical.
- **Records** (anything whose content depends on timing: heads with a `pending` list, the
  best `lc1` update of a period) are built once, saved, then `put_record`; a resumed run puts
  the saved bytes again and never rebuilds them.
- **Inside a dataset**, objects before the objects that name them (buckets before
  descriptors); `writer.finish()` between the two.
- **Batches**: one batch set per dataset, given with `--batch`/`--lower-batch` per dataset,
  never a node's first usable batch; every batch immutable (`Stamps::open` refuses others).
  The Bee sink will also stop cleanly before a batch's fullest bucket fills (M1, next part).

## Dataset (`crate::follow`, coming in M1)

The follower fetches each finalized block once, checks it against its header, and hands it
to every dataset in the fixed order blocks1, tx1, addr1, state1, lc1:

```rust
/// One finalized execution block, checked against its header (hash, transactions root,
/// receipts root) before any dataset sees it.
pub struct Block {
    pub number: u64,
    pub hash: B256,
    pub header: alloy::rpc::types::Header,       // `eth_getBlockByNumber`, full
    pub transactions: Vec<alloy::rpc::types::Transaction>,
    pub receipts: Vec<alloy::rpc::types::TransactionReceipt>, // `eth_getBlockReceipts`
    // addr1's traces and state1's change sets are added by M4 and M5.
}

/// A record to write ahead: built, saved in the follower's state, then `put_record`.
pub struct Prepared {
    pub identifier: B256,
    pub payload: Vec<u8>,
}

pub trait Dataset: Send {
    /// "blocks1", "tx1", …: its section of the state file and its export subdirectory.
    fn name(&self) -> &'static str;
    /// Publishes the deterministic objects `block` adds, through `sink`, and returns the
    /// records to write ahead for it (often none: tx1 and addr1 publish per 64-block unit).
    /// All its objects must be stored when the future resolves.
    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>>;
    /// The dataset's own progress, saved in the follower's state file with the records it
    /// returned, and handed back to its constructor on resume.
    fn state(&self) -> serde_json::Value;
}
```

A period-driven dataset (lc1, blocks1's period proof records) decides inside `block` whether
the block closes a period or advances finality, and reads its beacon node itself.

Per block the follower runs:

1. every dataset's `block`, in order (its objects are stored when each returns);
2. `checkpoint` on every sink, then saves the state: the block number, each dataset's
   `state()`, and every returned record, as prepared; then `commit` on every sink;
3. `put_record` for each prepared record, in dataset order;
4. saves the state again with the block done and no record prepared.

A resumed run first puts every prepared record of the state, unchanged, then continues with
the next block. So a crash redoes at most one block's deterministic objects.

## Record kinds

Agreed between the sessions, 2026-12-03, for the one-byte kind each dataset's records
carry: block store 1–3, addr1 4–8, tx1 9–10, blocks1 11–15, lc1 16–20.
