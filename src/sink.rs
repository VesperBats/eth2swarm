//! Where a dataset's objects go: a Bee node (the default), or an export directory (`--out`)
//! that `addr-upload` sends to a node later (`docs/explorer-follower-plan.md`, "Streaming by
//! default, disk as an option").
//!
//! Every dataset the follower publishes (blocks1, tx1, addr1, state1, lc1), and `addr-import`,
//! writes through a [`Sink`]. One sink serves one dataset: it holds that dataset's signer and
//! its batches (one batch set per index, `.claude/agent/postage.md`), or its own export log.
//! Both kinds receive the same objects in the same order, so an export uploaded later stores
//! byte for byte what streaming would have stored.
//!
//! # The contract
//!
//! * **Objects** ([`Object`]) are what Bee stores: a content-addressed chunk, a whole file
//!   (`POST /bytes`, no erasure coding), or a SOC the sink signs with the dataset's key.
//!   Deterministic objects (buckets, bodies, receipts, slices) may be published again after a
//!   crash: they come out byte-identical.
//! * **A [`Writer`]** publishes a group of objects that may be stored in any order among
//!   themselves (a slice's files and buckets, a block's body chunks), with bounded
//!   concurrency on a Bee node. [`Writer::finish`] returns once every one is stored (Bee) or
//!   appended to the log (export). A writer dropped unfinished stops its uploads on a Bee
//!   node, and says so in a warning.
//! * **[`Sink::put`]** publishes one object and returns once it is stored (or appended): a
//!   slice descriptor after its buckets, an object that names others.
//! * **[`Sink::put_record`]** publishes a write-ahead record (a head, an origin, an anchor, an
//!   `lc1` record) to the dataset's permanent batch, and returns once it is stored. In an
//!   export it is a [`export::HEAD`] record, a barrier for `addr-upload`. The caller saves
//!   the record in its state file *before* this call, and a resumed run publishes exactly the
//!   saved record again (signatures are deterministic), never a rebuilt one. A record is one
//!   SOC: its payload is at most [`RECORD_MAX`] bytes, so a larger one is a file put first
//!   and a record that names it.
//! * **Short-lived records and files** ([`Sink::put_record_short`], [`Sink::stamp_short`])
//!   go on the rolling batch of the moment (`crate::rolling`, Bee nodes only), which its
//!   ledger counts, not [`Stamps`]: they are needed for a while, and dropped when no rolling
//!   batch can take them, never holding up the dataset's other objects.
//! * **Order.** Streaming stores everything in the order the calls return. An export carries
//!   only one order to Swarm: everything appended before a record is stored before that
//!   record, because `addr-upload` sends the objects between two `HEAD` records
//!   concurrently. So a reader may rely on what a record names being there; it must not
//!   rely on what an object (a descriptor) names, nor on the order between datasets, whose
//!   logs are uploaded separately.
//! * **[`Sink::save`]** wraps every save of the caller's state file: an export's log is synced
//!   first and its length handed to the state, and only after the state is saved does
//!   `addr-upload` see that far ([`Saved`]).
//!
//! # Stamps and lifetimes
//!
//! A record's lifetime is counted in **units of 64 blocks** (`addr1`'s unit), `None` meaning
//! permanent. [`Sink::stamp`] turns a lifetime into a [`Stamp`]: on a Bee node the batch is
//! chosen once, when the call is made (the lower batch whose TTL covers the lifetime plus the
//! grace period, else the permanent one), so that all of one group's objects share a batch;
//! in an export it carries the lifetime into the log for `addr-upload` to match. A dataset
//! without lower batches stamps everything with `stamp(None)`.

use std::sync::{Arc, Mutex, MutexGuard};

use alloy::primitives::{Address, B256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, anyhow, bail, ensure};
use tokio::task::JoinSet;
use tracing::warn;

use crate::addr::export::{self, ExportLog};
use crate::addr::io::join_one;
use crate::addr::stamps::{Stamps, record_batches};
use crate::swarm::bee::Bee;
use crate::swarm::soc::{self, SignedSoc};

/// The largest record payload [`Sink::put_record`] takes: one SOC's.
pub const RECORD_MAX: usize = crate::swarm::bmt::CHUNK_SIZE;

/// One object as Bee stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object {
    /// A content-addressed chunk in wire form (`span ‖ payload`), under its address.
    Chunk { address: B256, wire: Vec<u8> },
    /// A whole file as `POST /bytes` stores it without erasure coding, under its root
    /// reference (`swarm::file::file_reference`).
    File { reference: B256, data: Vec<u8> },
    /// A SOC under `identifier`, signed by the sink with the dataset's key.
    Soc { identifier: B256, payload: Vec<u8> },
}

/// Where an object goes: a batch chosen on a Bee node, or for an export the lifetime the log
/// records (units of 64 blocks, `None`: permanent). Opaque: only [`Sink::stamp`] makes one,
/// so every batch an object is stamped with was chosen, and counted, by the sink's
/// [`Stamps`]; and [`Sink::stamp_short`], whose rolling batch its ledger counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp(Kind);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Batch(B256),
    Life(Option<u64>),
}

/// What the caller records in its state when it saves ([`Sink::save`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    /// Streaming to a Bee node: every batch stamped so far (`.claude/agent/postage.md`, rule 3),
    /// to add to the state's list with [`record_batches`].
    Bee { batches: Vec<B256> },
    /// An export: the log's length, which a resumed run truncates the log to.
    Dir { export_len: u64 },
}

impl Saved {
    /// Records this save in a state that keeps an export length and a list of batches, as
    /// `addr-import`'s does.
    pub fn record(&self, export_len: &mut Option<u64>, batches: &mut Vec<B256>) {
        match self {
            Saved::Bee { batches: used } => record_batches(batches, used.iter().copied()),
            Saved::Dir { export_len: len } => *export_len = Some(*len),
        }
    }
}

enum Target {
    Bee {
        bee: Bee,
        stamps: Arc<Stamps>,
        fill: Option<FillCheck>,
    },
    Dir(Mutex<ExportLog>),
}

/// Stops publishing before a batch's fullest bucket fills (`docs/explorer-follower-plan.md`,
/// "A capacity check while streaming"): an immutable batch refuses the chunk that would
/// overflow a bucket, part way through a group. Bee's `/stamps/{id}` reports the fullest
/// bucket as `utilization`. A batch is asked when a group is stamped, at most every
/// [`FILL_EVERY`]; it must keep `1 - limit` of a bucket free and at least [`min_free`]
/// chunks, room for the groups stamped until the next look. Once a batch fails, every later
/// stamp on it fails too.
///
/// Best effort for a large group: the check runs when the group is stamped, so a deferred
/// merge (one stamp for its whole upload) that is larger than the room left can still
/// overflow a bucket part way, and the upload then fails there.
struct FillCheck {
    /// The share of a bucket at which publishing stops.
    limit: f64,
    /// When each batch last passed.
    passed: Mutex<std::collections::BTreeMap<B256, std::time::Instant>>,
    /// The batches that failed, with why.
    full: Mutex<std::collections::BTreeMap<B256, String>>,
}

/// How often one batch's fill is asked at most.
const FILL_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
/// Chunks a bucket must have free at least, whatever the limit: what the groups of
/// [`FILL_EVERY`] may add to one bucket (a block's or a slice's chunks spread over 65,536
/// buckets).
const MIN_FREE: u64 = 16;

/// A batch too full to stamp more: the clean stop of `--max-fill`. Retrying cannot help;
/// the owner names a new batch.
#[derive(Debug)]
pub struct BatchFull(String);

impl std::fmt::Display for BatchFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BatchFull {}

/// The floor of free chunks for a bucket of `cap`: [`MIN_FREE`], but at most half the
/// bucket, so that a small batch (bee-factory's depth 17, two chunks a bucket) stays usable
/// and `--max-fill` decides from depth 21 on (32 a bucket: 16 free is half).
pub(crate) fn min_free(cap: u64) -> u64 {
    MIN_FREE.min(cap / 2)
}

impl FillCheck {
    fn new(limit: f64) -> Self {
        Self {
            limit,
            passed: Mutex::new(Default::default()),
            full: Mutex::new(Default::default()),
        }
    }

    async fn check(&self, bee: &Bee, batch: B256) -> Result<()> {
        if let Some(why) = self
            .full
            .lock()
            .map_err(|_| anyhow!("poisoned"))?
            .get(&batch)
        {
            return Err(BatchFull(why.clone()).into());
        }
        let recent = self
            .passed
            .lock()
            .map_err(|_| anyhow!("poisoned"))?
            .get(&batch)
            .is_some_and(|t| t.elapsed() < FILL_EVERY);
        if recent {
            return Ok(());
        }
        let info = bee
            .batch(&batch)
            .await?
            .with_context(|| format!("Bee no longer knows batch {batch}"))?;
        let cap = info.bucket_capacity();
        let free = ((cap as f64 * (1.0 - self.limit)).ceil() as u64).max(min_free(cap));
        if info.utilization.saturating_add(free) > cap {
            let why = format!(
                "batch {batch} ({}) has a bucket with {} of {cap} chunks: less than {free} \
                 free (--max-fill {}). Publishing stopped cleanly before the batch overflows; \
                 name a new batch for this dataset (`ethswarm stamps plan`) and resume",
                if info.label.is_empty() {
                    "no label"
                } else {
                    &info.label
                },
                info.utilization,
                self.limit
            );
            self.full
                .lock()
                .map_err(|_| anyhow!("poisoned"))?
                .insert(batch, why.clone());
            return Err(BatchFull(why).into());
        }
        self.passed
            .lock()
            .map_err(|_| anyhow!("poisoned"))?
            .insert(batch, std::time::Instant::now());
        Ok(())
    }
}

/// One dataset's sink. Cheap to clone: background tasks (a deferred merge) share it.
#[derive(Clone)]
pub struct Sink {
    target: Arc<Target>,
    signer: PrivateKeySigner,
    /// Objects one [`Writer`] has in flight on a Bee node.
    concurrency: usize,
    /// Short-lived records' batches ([`Sink::with_rolling`]).
    rolling: Option<Arc<crate::rolling::Rolling>>,
}

impl Sink {
    /// Streams to `bee`, stamping with `stamps` (the dataset's own batches, opened and checked
    /// to be immutable by [`Stamps::open`]).
    pub fn bee(
        bee: Bee,
        stamps: Arc<Stamps>,
        signer: PrivateKeySigner,
        concurrency: usize,
    ) -> Self {
        Self {
            target: Arc::new(Target::Bee {
                bee,
                stamps,
                fill: None,
            }),
            signer,
            concurrency: concurrency.max(1),
            rolling: None,
        }
    }

    /// [`Sink::bee`] that stops (an error naming the batch) once a batch's fullest bucket is
    /// `limit` full (0 to 1), checked when a group is stamped ([`FillCheck`]).
    pub fn bee_with_fill_limit(
        bee: Bee,
        stamps: Arc<Stamps>,
        signer: PrivateKeySigner,
        concurrency: usize,
        limit: f64,
    ) -> Self {
        Self {
            target: Arc::new(Target::Bee {
                bee,
                stamps,
                fill: Some(FillCheck::new(limit)),
            }),
            signer,
            concurrency: concurrency.max(1),
            rolling: None,
        }
    }

    /// Appends to an export log ([`ExportLog::open`]).
    pub fn dir(log: ExportLog, signer: PrivateKeySigner) -> Self {
        Self {
            target: Arc::new(Target::Dir(Mutex::new(log))),
            signer,
            concurrency: 1,
            rolling: None,
        }
    }

    /// Stamps short-lived records ([`Sink::stamp_short`], [`Sink::put_record_short`]) with
    /// rolling batches (`crate::rolling`) instead of the dataset's own. Bee nodes only.
    pub fn with_rolling(mut self, rolling: Arc<crate::rolling::Rolling>) -> Result<Self> {
        ensure!(
            !self.is_export(),
            "rolling batches are bought on a Bee node; an export has none"
        );
        self.rolling = Some(rolling);
        Ok(self)
    }

    /// The stamp for short-lived objects: the rolling batch of the moment, or an error when
    /// none can take records now (never waits for a purchase).
    pub async fn stamp_short(&self) -> Result<Stamp> {
        let r = self
            .rolling
            .as_ref()
            .context("a short-lived record without rolling batches")?;
        Ok(Stamp(Kind::Batch(r.batch().await?)))
    }

    /// [`Sink::put_record`] for a short-lived record: on the rolling batch of the moment.
    pub async fn put_record_short(&self, identifier: B256, payload: Vec<u8>) -> Result<()> {
        ensure!(
            payload.len() <= RECORD_MAX,
            "a record of {} bytes, more than one SOC holds ({RECORD_MAX})",
            payload.len()
        );
        let Stamp(Kind::Batch(batch)) = self.stamp_short().await? else {
            bail!("a rolling stamp without a batch");
        };
        let soc = soc::sign(&self.signer, identifier, payload)?;
        match &*self.target {
            Target::Bee { bee, .. } => upload_soc(bee, batch, self.owner(), soc).await,
            Target::Dir(_) => bail!("rolling batches on an export"),
        }
    }

    /// The key the sink signs SOCs with.
    pub fn owner(&self) -> Address {
        self.signer.address()
    }

    /// Whether this sink writes an export rather than uploading.
    pub fn is_export(&self) -> bool {
        matches!(*self.target, Target::Dir(_))
    }

    /// For an export, the layout its log is written in.
    pub fn export_format(&self) -> Result<Option<u32>> {
        match &*self.target {
            Target::Bee { .. } => Ok(None),
            Target::Dir(log) => Ok(Some(lock(log)?.format())),
        }
    }

    /// The batches stamped so far with the number of stamp choices each, and how many lower
    /// records fell back to the permanent batch (empty and 0 for an export).
    pub fn usage(&self) -> (std::collections::BTreeMap<B256, u64>, u64) {
        match &*self.target {
            Target::Bee { stamps, .. } => (stamps.used(), stamps.fell_back()),
            Target::Dir(_) => (Default::default(), 0),
        }
    }

    /// The stamp for objects that must live `life` more units (`None`: permanently). On a Bee
    /// node the batch is chosen now and stays chosen for every object given this stamp.
    pub async fn stamp(&self, life: Option<u64>) -> Result<Stamp> {
        match &*self.target {
            Target::Bee { bee, stamps, fill } => {
                let batch = stamps.batch_for(life).await?;
                if let Some(f) = fill {
                    f.check(bee, batch).await?;
                }
                Ok(Stamp(Kind::Batch(batch)))
            }
            Target::Dir(_) => Ok(Stamp(Kind::Life(life))),
        }
    }

    /// A group of objects stored in any order among themselves, all with `stamp`.
    pub fn writer(&self, stamp: Stamp) -> Writer {
        Writer {
            sink: self.clone(),
            stamp,
            running: JoinSet::new(),
        }
    }

    /// Publishes one object; returns once it is stored (or appended).
    pub async fn put(&self, object: Object, stamp: Stamp) -> Result<()> {
        let mut w = self.writer(stamp);
        w.put(object).await?;
        w.finish().await
    }

    /// Publishes a write-ahead record (a head, an origin, an anchor): a SOC on the permanent
    /// batch, in an export a [`export::HEAD`] record. Returns once it is stored. Save the
    /// record in the state file before calling this.
    pub async fn put_record(&self, identifier: B256, payload: Vec<u8>) -> Result<()> {
        ensure!(
            payload.len() <= RECORD_MAX,
            "a record of {} bytes, more than one SOC holds ({RECORD_MAX})",
            payload.len()
        );
        let soc = soc::sign(&self.signer, identifier, payload)?;
        match &*self.target {
            // No fill check: a record is one chunk, and a saved one must go out before the
            // follower goes on, however full the batch is.
            Target::Bee { bee, stamps, .. } => {
                let batch = stamps.batch_for(None).await?;
                upload_soc(bee, batch, self.owner(), soc).await
            }
            Target::Dir(log) => lock(log)?.append_soc(export::HEAD, &self.owner(), None, &soc),
        }
    }

    /// Saves the caller's state: `save` gets what to record ([`Saved`]) and writes the state
    /// file durably. For an export the log is synced before, and released to `addr-upload`
    /// only after `save` succeeded. A state file shared by several sinks (the follower's)
    /// calls [`Sink::checkpoint`] on each, saves, then [`Sink::commit`] on each.
    pub fn save(&self, save: impl FnOnce(Saved) -> Result<()>) -> Result<()> {
        let saved = self.checkpoint()?;
        save(saved.clone())?;
        self.commit(&saved)
    }

    /// Makes everything published so far durable and says what the state must record: for
    /// an export, its log is flushed and synced and its length returned.
    pub fn checkpoint(&self) -> Result<Saved> {
        match &*self.target {
            Target::Bee { stamps, .. } => Ok(Saved::Bee {
                batches: stamps.used().into_keys().collect(),
            }),
            Target::Dir(log) => Ok(Saved::Dir {
                export_len: lock(log)?.checkpoint()?,
            }),
        }
    }

    /// After the state recording `saved` is on disk: lets `addr-upload` read an export up to
    /// it. Nothing to do on a Bee node.
    pub fn commit(&self, saved: &Saved) -> Result<()> {
        match (&*self.target, saved) {
            (Target::Dir(log), Saved::Dir { export_len }) => lock(log)?.commit(*export_len),
            (Target::Bee { .. }, Saved::Bee { .. }) => Ok(()),
            _ => bail!("a checkpoint of another kind of sink"),
        }
    }
}

/// A group of objects in flight ([`Sink::writer`]). Dropping it unfinished stops its uploads
/// on a Bee node, with a warning: only [`Writer::finish`] says they were stored.
pub struct Writer {
    sink: Sink,
    stamp: Stamp,
    running: JoinSet<Result<()>>,
}

impl Writer {
    /// The stamp every object of the group gets.
    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// Publishes `object`. On a Bee node it starts the upload and returns, waiting first if
    /// the sink's concurrency is taken; in an export it is appended before this returns.
    pub async fn put(&mut self, object: Object) -> Result<()> {
        let owner = self.sink.owner();
        match (&*self.sink.target, self.stamp.0) {
            (Target::Dir(log), Kind::Life(life)) => {
                let mut log = lock(log)?;
                match object {
                    Object::File { reference, data } => {
                        log.append(export::FILE, &reference, life, &data)
                    }
                    Object::Chunk { address, wire } => {
                        // A reader of an earlier layout refuses the record, and the export
                        // would be unreadable from there on.
                        ensure!(
                            log.format() >= 3,
                            "an export in layout {} has no chunk records (layout 3 and later)",
                            log.format()
                        );
                        log.append(export::CHUNK, &address, life, &wire)
                    }
                    Object::Soc {
                        identifier,
                        payload,
                    } => {
                        let soc = soc::sign(&self.sink.signer, identifier, payload)?;
                        log.append_soc(export::SOC, &owner, life, &soc)
                    }
                }
            }
            (Target::Dir(_), Kind::Batch(_)) => bail!("a Bee node's stamp, given to an export"),
            (Target::Bee { .. }, Kind::Life(_)) => {
                bail!("a stamp for an export, given to a Bee node's sink")
            }
            (Target::Bee { bee, stamps, .. }, Kind::Batch(batch)) => {
                // A stamp of another dataset's sink: its batch would serve two indexes and
                // go unrecorded here (`.claude/agent/postage.md`).
                ensure!(
                    stamps.holds(&batch)
                        || self
                            .sink
                            .rolling
                            .as_ref()
                            .is_some_and(|r| r.is_ours(&batch)),
                    "batch {batch} is not one of this dataset's batches"
                );
                if self.running.len() >= self.sink.concurrency {
                    join_one(&mut self.running).await?;
                }
                let bee = bee.clone();
                match object {
                    Object::File { reference, data } => self.running.spawn(async move {
                        let got = bee.upload_file(&batch, data).await?;
                        ensure!(
                            got == reference,
                            "Bee stored a file under {got}, it was published as {reference}"
                        );
                        Ok(())
                    }),
                    Object::Chunk { address, wire } => self.running.spawn(async move {
                        let got = bee.upload_chunk(&batch, wire).await?;
                        ensure!(
                            got == address,
                            "Bee stored a chunk under {got}, it hashes to {address}"
                        );
                        Ok(())
                    }),
                    Object::Soc {
                        identifier,
                        payload,
                    } => {
                        let soc = soc::sign(&self.sink.signer, identifier, payload)?;
                        self.running
                            .spawn(async move { upload_soc(&bee, batch, owner, soc).await })
                    }
                };
                Ok(())
            }
        }
    }

    /// Waits until every object of the group is stored (or appended).
    pub async fn finish(mut self) -> Result<()> {
        while !self.running.is_empty() {
            join_one(&mut self.running).await?;
        }
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.running.is_empty() {
            warn!(
                "{} upload(s) stopped: a writer was dropped before finish() (an error, or a \
                 missing finish)",
                self.running.len()
            );
        }
    }
}

async fn upload_soc(bee: &Bee, batch: B256, owner: Address, soc: SignedSoc) -> Result<()> {
    let address = soc::soc_address(&soc.identifier, &owner);
    let got = bee.upload_soc(&batch, &owner, &soc).await?;
    ensure!(
        got == address,
        "Bee stored a SOC under {got}, its address is {address}"
    );
    Ok(())
}

fn lock(log: &Mutex<ExportLog>) -> Result<MutexGuard<'_, ExportLog>> {
    log.lock().map_err(|_| anyhow!("an export write panicked"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> PrivateKeySigner {
        PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap()
    }

    fn records(dir: &std::path::Path) -> Vec<export::Record> {
        let committed: u64 = std::fs::read_to_string(dir.join("committed"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut r = export::Records::open(dir, export::FORMAT, 0, committed).unwrap();
        std::iter::from_fn(|| r.next_record().unwrap()).collect()
    }

    #[tokio::test]
    async fn an_export_holds_the_objects_in_order_with_their_kinds() {
        let tmp = tempdir();
        let s = signer();
        let meta = export::ExportMeta::new(1, s.address());
        let sink = Sink::dir(ExportLog::open(&tmp, &meta, None).unwrap(), s.clone());
        let stamp = sink.stamp(Some(5)).await.unwrap();
        assert_eq!(stamp, Stamp(Kind::Life(Some(5))));
        let data = b"hello".to_vec();
        let reference = crate::swarm::file::file_reference(&data);
        let mut w = sink.writer(stamp);
        w.put(Object::File {
            reference,
            data: data.clone(),
        })
        .await
        .unwrap();
        w.put(Object::Soc {
            identifier: B256::repeat_byte(1),
            payload: vec![1, 2, 3],
        })
        .await
        .unwrap();
        w.finish().await.unwrap();
        sink.put_record(B256::repeat_byte(2), vec![9])
            .await
            .unwrap();
        let mut saved = None;
        sink.save(|s| {
            saved = Some(s);
            Ok(())
        })
        .unwrap();
        let got = records(&tmp);
        assert_eq!(
            got.iter().map(|r| (r.kind, r.life)).collect::<Vec<_>>(),
            [
                (export::FILE, Some(5)),
                (export::SOC, Some(5)),
                (export::HEAD, None)
            ]
        );
        assert_eq!(got[0].key, reference);
        assert_eq!(
            got[1].key,
            soc::soc_address(&B256::repeat_byte(1), &s.address())
        );
        let end = got
            .last()
            .map(|r| r.offset + 1 + 32 + 8 + 4 + r.data.len() as u64);
        assert_eq!(
            saved,
            Some(Saved::Dir {
                export_len: end.unwrap()
            })
        );
    }

    #[tokio::test]
    async fn an_export_refuses_a_batch() {
        let tmp = tempdir();
        let s = signer();
        let meta = export::ExportMeta::new(1, s.address());
        let sink = Sink::dir(ExportLog::open(&tmp, &meta, None).unwrap(), s);
        let err = sink
            .put(
                Object::Soc {
                    identifier: B256::ZERO,
                    payload: vec![],
                },
                Stamp(Kind::Batch(B256::ZERO)),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("given to an export"), "{err:#}");
    }

    #[tokio::test]
    async fn an_export_before_layout_3_refuses_a_chunk() {
        let tmp = tempdir();
        let s = signer();
        let mut meta = export::ExportMeta::new(1, s.address());
        meta.format = 2;
        let sink = Sink::dir(ExportLog::open(&tmp, &meta, None).unwrap(), s);
        let stamp = sink.stamp(None).await.unwrap();
        let wire = crate::swarm::file::chunk_wire(1, &[7]);
        let address = crate::swarm::bmt::cac_address(1, &[7]);
        let err = sink
            .put(Object::Chunk { address, wire }, stamp)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("layout 2"), "{err:#}");
        // Nothing was appended.
        sink.save(|_| Ok(())).unwrap();
        assert!(records(&tmp).is_empty());
    }

    /// A Bee stub answering each connection with the next of `bodies` as `GET /stamps/{id}`.
    fn stamps_stub(bodies: Vec<String>) -> Bee {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for body in bodies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Bee::new(url.parse().unwrap()).unwrap()
    }

    fn batch_json(utilization: u64) -> String {
        // Depth 22 in 2^16 buckets: 64 chunks a bucket.
        format!(
            r#"{{"batchID":"{}","usable":true,"batchTTL":86400,"immutableFlag":true,"depth":22,"bucketDepth":16,"utilization":{utilization},"label":"test"}}"#,
            alloy::hex::encode(B256::repeat_byte(3))
        )
    }

    #[tokio::test]
    async fn the_fill_check_keeps_room_and_stays_failed() {
        let batch = B256::repeat_byte(3);
        // 64 a bucket at --max-fill 0.9: at least 16 free (MIN_FREE), so 48 passes, 49 not.
        let bee = stamps_stub(vec![batch_json(48)]);
        FillCheck::new(0.9).check(&bee, batch).await.unwrap();
        let bee = stamps_stub(vec![batch_json(49)]);
        let check = FillCheck::new(0.9);
        let err = check.check(&bee, batch).await.unwrap_err().to_string();
        assert!(
            err.contains("49 of 64") && err.contains("less than 16"),
            "{err}"
        );
        // Not asked again (the stub has no second answer): the batch stays full.
        let again = check.check(&bee, batch).await.unwrap_err();
        assert!(
            again.is::<BatchFull>(),
            "a clean stop, not a hitch: {again:#}"
        );
        assert_eq!(again.to_string(), err);
        // A lower limit asks for more room: 1 - 0.5 of 64 is 32 free.
        let bee = stamps_stub(vec![batch_json(33)]);
        assert!(FillCheck::new(0.5).check(&bee, batch).await.is_err());
    }

    #[tokio::test]
    async fn a_small_batch_keeps_at_most_half_a_bucket_free() {
        assert_eq!(
            [17, 20, 21, 22].map(|d| min_free(1 << (d - 16))),
            [1, 8, 16, 16]
        );
        let batch = B256::repeat_byte(3);
        // Depth 17: two chunks a bucket, one must stay free, at --max-fill 0.9 as at 1.
        let small = |utilization: u64| {
            format!(
                r#"{{"batchID":"{}","usable":true,"batchTTL":86400,"immutableFlag":true,"depth":17,"bucketDepth":16,"utilization":{utilization},"label":"test"}}"#,
                alloy::hex::encode(batch)
            )
        };
        let bee = stamps_stub(vec![small(1)]);
        FillCheck::new(0.9).check(&bee, batch).await.unwrap();
        let bee = stamps_stub(vec![small(2)]);
        assert!(FillCheck::new(1.0).check(&bee, batch).await.is_err());
    }

    const BATCH_OK: &str = r#"{"usable":true,"batchTTL":100000,"immutableFlag":true}"#;

    /// A Bee sink on `batch` alone, whose node answers `uploads` after opening the batch.
    async fn bee_sink(batch: B256, uploads: Vec<Option<&'static str>>) -> Sink {
        let mut answers = vec![Some(BATCH_OK)];
        answers.extend(uploads);
        let bee = Bee::new(crate::addr::stamps::tests::serve(answers))
            .unwrap()
            .with_retries(1);
        let stamps = Stamps::open(bee.clone(), batch, vec![], 0, 12)
            .await
            .unwrap();
        Sink::bee(bee, Arc::new(stamps), signer(), 2)
    }

    /// An upload's answer naming `reference`.
    fn stored(reference: B256) -> Option<&'static str> {
        Some(format!(r#"{{"reference":"{}"}}"#, alloy::hex::encode(reference)).leak())
    }

    fn chunk(byte: u8) -> Object {
        Object::Chunk {
            address: crate::swarm::bmt::cac_address(1, &[byte]),
            wire: crate::swarm::file::chunk_wire(1, &[byte]),
        }
    }

    #[tokio::test]
    async fn a_bee_sink_refuses_another_datasets_stamp_and_an_export_stamp() {
        let a = bee_sink(B256::repeat_byte(1), vec![]).await;
        // Its node answers nothing after the batch: a request would fail differently.
        let b = bee_sink(B256::repeat_byte(2), vec![]).await;
        let foreign = a.stamp(None).await.unwrap();
        let err = b.put(chunk(7), foreign).await.unwrap_err().to_string();
        assert!(err.contains("not one of this dataset's batches"), "{err}");
        let err = b
            .put(chunk(7), Stamp(Kind::Life(None)))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("given to a Bee node's sink"), "{err}");
        // Neither refusal counted b's batch as used.
        assert_eq!(b.checkpoint().unwrap(), Saved::Bee { batches: vec![] });
    }

    #[tokio::test]
    async fn a_bee_sink_checks_the_address_bee_stored_under() {
        let Object::Chunk { address, .. } = chunk(7) else {
            unreachable!()
        };
        let soc_address = soc::soc_address(&B256::repeat_byte(5), &signer().address());
        let sink = bee_sink(
            B256::repeat_byte(1),
            vec![
                stored(address),
                stored(B256::repeat_byte(0xee)),
                stored(soc_address),
                stored(B256::repeat_byte(0xee)),
            ],
        )
        .await;
        let stamp = sink.stamp(None).await.unwrap();
        sink.put(chunk(7), stamp).await.unwrap();
        let err = sink.put(chunk(8), stamp).await.unwrap_err().to_string();
        assert!(err.contains("Bee stored a chunk under"), "{err}");
        sink.put_record(B256::repeat_byte(5), vec![1])
            .await
            .unwrap();
        let err = sink
            .put_record(B256::repeat_byte(6), vec![1])
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Bee stored a SOC under"), "{err}");
    }

    #[tokio::test]
    async fn a_bee_sinks_checkpoint_records_the_batches_it_stamped() {
        let batch = B256::repeat_byte(1);
        let sink = bee_sink(batch, vec![]).await;
        assert_eq!(sink.checkpoint().unwrap(), Saved::Bee { batches: vec![] });
        sink.stamp(Some(3)).await.unwrap();
        let saved = sink.checkpoint().unwrap();
        assert_eq!(
            saved,
            Saved::Bee {
                batches: vec![batch]
            }
        );
        let (mut len, mut batches) = (None, vec![B256::repeat_byte(9)]);
        saved.record(&mut len, &mut batches);
        assert_eq!((len, batches), (None, vec![batch, B256::repeat_byte(9)]));
        sink.commit(&saved).unwrap();
    }

    #[tokio::test]
    async fn a_record_larger_than_a_soc_is_refused_before_anything_is_written() {
        let tmp = tempdir();
        let s = signer();
        let meta = export::ExportMeta::new(1, s.address());
        let sink = Sink::dir(ExportLog::open(&tmp, &meta, None).unwrap(), s);
        let err = sink
            .put_record(B256::ZERO, vec![0; RECORD_MAX + 1])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("more than one SOC"), "{err:#}");
        sink.put_record(B256::ZERO, vec![0; RECORD_MAX])
            .await
            .unwrap();
        sink.save(|_| Ok(())).unwrap();
        assert_eq!(records(&tmp).len(), 1);
    }

    /// A temporary directory, removed when dropped (also when a test fails).
    struct TempDir(std::path::PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tempdir() -> TempDir {
        let d = std::env::temp_dir().join(format!(
            "ethswarm-sink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }
}
