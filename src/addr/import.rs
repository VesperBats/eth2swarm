//! `addr-import`: publishing the address index (`docs/address-index.md`, "Slices and covers"
//! and "Identifiers").
//!
//! The importer keeps its progress in a local state file. Swarm holds what clients read: the
//! slices, one head update per unit, and the origin (a copy of head update 0). Slices are
//! built from the chain with bounded memory (`build::SliceBuilder`, sort runs on disk), up to
//! `max_level`, and published as they are built.
//!
//! Heads and the origin are write-once, so they are written ahead: the next head is saved in
//! the state before it is uploaded, and a run that finds a prepared head uploads exactly that
//! record again (signatures are deterministic, so the SOC is byte-identical). Slices are
//! deterministic too and can be uploaded again after a crash.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use alloy::eips::BlockNumberOrTag;
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tracing::info;

use super::build::{Output, STREAM_FILE, SliceBuilder, is_slice_dir, is_slice_dir_name};
use super::detect::role;
use super::export::{self, ExportLog, ExportMeta};
use super::fetch::{Traces, fetch_appearances};
use super::io::write_atomic;
use super::layout::{
    HeadRecord, L_MAX, MAX_UNITS, UNIT_BLOCKS, bucket_id, first_block, head_id, held_first_block,
    last_block, origin_id, slice_id,
};
use super::slice::{SliceId, cover, held, held_level, new_slice, resolve_after, units};
use super::stamps::{self, Stamps};
use super::trace_index::TraceIndex;
use crate::sink::{Object, Sink};
use crate::swarm::{bee::Bee, soc};

/// Name of the state file in the state directory.
pub const STATE_FILE: &str = "addr-import.json";
/// A backfill slice's progress while its blocks are fetched ([`SliceCheckpoint`]), next to
/// [`STATE_FILE`].
pub const CHECKPOINT_FILE: &str = "addr-import-slice.json";

/// The [`SliceCheckpoint`] format: its runs are items of [`super::build`]'s layout, detected by
/// this build's rules. Bumped whenever either changes, so that no slice mixes runs of two.
pub const CHECKPOINT_VERSION: u32 = 1;

/// How far the fetch of a backfill slice got, written every `--checkpoint-minutes` while its
/// blocks are fetched (hours for a top-level slice): a run after a failure continues the slice
/// from `next_block` with the sort runs in `dir` instead of fetching it again from its start.
/// Removed when the slice's build starts (it reads the runs up): it covers the fetch only. It
/// holds only for the slice the backfill continues with; any other one is dropped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliceCheckpoint {
    /// [`CHECKPOINT_VERSION`] when written; any other is dropped.
    pub version: u32,
    pub slice: SliceId,
    /// The first block not yet in the runs.
    pub next_block: u64,
    /// The parent of the slice's first block, checked against the published one as before.
    pub first_parent: B256,
    /// Hash and timestamp of block `next_block - 1`: the parent the next block must name.
    pub last_hash: B256,
    pub last_timestamp: u64,
    /// The sort runs: the name of a directory in this run's sort directory, and the runs in it
    /// (file name and length in bytes, each checked on resume).
    pub dir: String,
    pub runs: Vec<(String, u64)>,
}

impl SliceCheckpoint {
    /// The checkpoint in state directory `dir`, if there is one. It only spares fetching
    /// blocks again: one that does not parse is dropped with a warning. A failed read stops
    /// the run (dropping the checkpoint then would throw its runs away over a passing error).
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(CHECKPOINT_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let cp: Self = match serde_json::from_slice(&bytes) {
            Ok(cp) => cp,
            Err(e) => {
                tracing::warn!("ignoring the slice checkpoint {}: {e}", path.display());
                return Ok(None);
            }
        };
        if cp.version != CHECKPOINT_VERSION {
            tracing::warn!(
                "ignoring the slice checkpoint {}: format {}, this build writes {}",
                path.display(),
                cp.version,
                CHECKPOINT_VERSION
            );
            return Ok(None);
        }
        Ok(Some(cp))
    }

    /// Written durably, like the state ([`write_atomic`]).
    fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Removes the checkpoint file `path` and its runs' directory `name` in the sort directory
/// `sort_dir` (only if it is one of the builder's).
fn drop_checkpoint(path: &Path, name: &str, sort_dir: &Path) -> Result<()> {
    // The file first: without it the runs are never resumed, and the next run's
    // sort-directory cleanup tries a directory left behind again (failing, it stops that run).
    remove_checkpoint(path)?;
    remove_runs(name, sort_dir)
}

/// Removes a checkpoint's runs' directory `name` in the sort directory `sort_dir` (only if it
/// is one of the builder's).
fn remove_runs(name: &str, sort_dir: &Path) -> Result<()> {
    let runs = sort_dir.join(name);
    // The name check first: a `name` with `/` or `..` whose last part looks like a slice
    // directory must not reach outside the sort directory.
    if is_slice_dir_name(name) && is_slice_dir(&runs) {
        std::fs::remove_dir_all(&runs).with_context(|| format!("removing {}", runs.display()))?;
    }
    Ok(())
}

/// Removes the checkpoint file `path`, if there is one.
fn remove_checkpoint(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

/// What publishing the unit that completes `n` units requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitWork {
    /// Build and upload this slice before the head.
    Build(SliceId),
    /// Build and upload the unit's level-0 slice before the head, list `merge` as pending in
    /// it, and build `merge` in the background.
    Defer { level0: SliceId, merge: SliceId },
}

/// The deferred merges the importer tracks: listed in heads until they are built, dropped
/// from the first head after that.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    /// Listed in the last published head.
    pub pending: Vec<SliceId>,
    /// Of those, the ones built and uploaded since.
    pub built: Vec<SliceId>,
}

/// The work for the unit that completes `n` units. Merges of level `defer_level` and above
/// are deferred.
pub fn unit_work(n: u64, defer_level: u8) -> UnitWork {
    let s = new_slice(n);
    if s.0 >= defer_level.max(1) {
        UnitWork::Defer {
            level0: (0, (n - 1) as u32),
            merge: s,
        }
    } else {
        UnitWork::Build(s)
    }
}

impl Schedule {
    /// Lists `merge` as pending (once, even if a resumed run defers it again).
    pub fn defer(&mut self, merge: SliceId) {
        if !self.pending.contains(&merge) {
            self.pending.push(merge);
        }
    }

    /// Records a built merge. Pending merges inside it are done too: once it is dropped from
    /// the heads, nothing reads them (a resumed run can have both listed).
    pub fn merge_done(&mut self, merge: SliceId) {
        let outer = units(merge);
        for s in &self.pending {
            let inner = units(*s);
            let inside = outer.start <= inner.start && inner.end <= outer.end;
            if inside && !self.built.contains(s) {
                self.built.push(*s);
            }
        }
    }

    /// The `pending` list of the next head: every listed merge not built yet, ordered as the
    /// head record requires. The built ones are dropped here.
    pub fn next_head_pending(&mut self) -> Vec<SliceId> {
        let built = std::mem::take(&mut self.built);
        self.pending.retain(|s| !built.contains(s));
        self.pending.sort_by_key(|s| (first_block(s.0, s.1), s.0));
        self.pending.clone()
    }

    /// Listed merges that still have to be built, in the order they were deferred (by their
    /// last unit; the list itself is in head order).
    pub fn unbuilt(&self) -> Vec<SliceId> {
        let mut out: Vec<SliceId> = self
            .pending
            .iter()
            .filter(|s| !self.built.contains(s))
            .copied()
            .collect();
        out.sort_by_key(|s| units(*s).end);
        out
    }
}

/// The importer's progress, kept in [`STATE_FILE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub chain_id: u64,
    pub owner: Address,
    pub roles: u8,
    /// The first unit the index covers (`S`, 0 from genesis), fixed by the first run.
    pub first_unit: u64,
    /// Units of head update 0 (`N0`); update `n` announces `N0 + n` units.
    pub n0: u64,
    /// Units of the last head known to be published.
    pub units: u64,
    pub schedule: Schedule,
    /// Hash of each published unit's last block, as far back as a later slice (a unit's or a
    /// merge's) can start: what that slice must continue or end with.
    pub unit_hashes: BTreeMap<u64, B256>,
    /// The next head, saved before it is uploaded (write-ahead): a run that finds it uploads
    /// exactly this record.
    pub prepared: Option<HeadRecord>,
    /// For an index exported to a directory (`--out`) instead of uploaded: the length of its
    /// log when this state was saved. A resumed run truncates the log to it.
    #[serde(default)]
    pub export_len: Option<u64>,
    /// A backfill of `n0` units from `first_unit` has started and not finished. Saved before
    /// its first upload, so that a run after a failure continues exactly that backfill
    /// ([`Self::backfill_progress`]): a slice the start falls into depends on the start, and
    /// its identifiers do not.
    #[serde(default)]
    pub backfilling: bool,
    /// How far that backfill got: a run after a failure continues after the last slice it
    /// finished instead of starting over. `None` in a state from before this was recorded
    /// (that backfill starts over) and outside a backfill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill_progress: Option<BackfillProgress>,
    /// Where the index's `TRACE` comes from ([`trace_source`]), fixed by the first run: slices
    /// from different sources (or from `trace_block` under the earlier `TRACE` rule, which
    /// left out failed creations) must not be mixed in one index.
    #[serde(default)]
    pub trace_source: Option<String>,
    /// For an index uploaded straight to Bee: every batch its records were stamped with, the
    /// permanent ones and the lower ones (`.claude/agent/postage.md`, rule 3). Empty in a
    /// state from before they were recorded, and for an export (its `addr-upload` records
    /// them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub batches: Vec<B256>,
}

/// The slices of an unfinished backfill published so far ([`State::backfill_progress`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillProgress {
    /// How many slices of the backfill's cover ([`backfill_slices`]) are published, from its
    /// first on.
    pub slices: usize,
    /// The last of them, checked against the cover on resume.
    pub last_slice: SliceId,
    /// Its last block: the parent the next slice must continue, and head 0's block.
    pub last_hash: B256,
    pub last_timestamp: u64,
}

/// The name a state records for a `TRACE` source: `None` without traces.
pub(crate) fn trace_source(traces: &Traces) -> Option<String> {
    match traces {
        Traces::Off => None,
        Traces::Rpc => Some("trace_block".into()),
        Traces::Index(_) => Some("index".into()),
    }
}

impl State {
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(STATE_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
                format!(
                    "reading {} (a state without `first_unit` was written before an index \
                     could start at a later block; its heads use the earlier format, so that \
                     index cannot be continued: start a new one under another key)",
                    path.display()
                )
            })?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Writes the state durably: a temporary file, synced, renamed over the old one, and the
    /// directory synced, so that after a crash or a power loss the file is either the old or
    /// the new state, and a head saved before its upload stays saved.
    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        write_atomic(&dir.join(STATE_FILE), &serde_json::to_vec_pretty(self)?)
    }

    /// The head update index of the last published head.
    pub fn head_index(&self) -> u64 {
        self.units - self.n0
    }

    /// Drops the unit hashes no later slice can need once `n` units are published: only the
    /// last unit of each slice of the cover of `[0, n)` (where the next slices start) and both
    /// ends of every pending merge are ever read.
    fn prune(&mut self, n: u64) {
        let mut keep: std::collections::BTreeSet<u64> =
            cover(n).iter().map(|s| units(*s).end - 1).collect();
        for s in &self.schedule.pending {
            let r = held(*s, self.first_unit);
            keep.insert(r.end - 1);
            if r.start > self.first_unit {
                keep.insert(r.start - 1);
            }
        }
        self.unit_hashes.retain(|u, _| keep.contains(u));
    }

    /// The hash a slice holding units from `start` on must continue: the published unit before
    /// it, or none for a slice that starts with the index.
    fn parent_of(&self, start: u64) -> Result<Option<B256>> {
        if start == self.first_unit {
            Ok(None)
        } else {
            self.unit_hash(start - 1).map(Some)
        }
    }

    fn unit_hash(&self, unit: u64) -> Result<B256> {
        self.unit_hashes
            .get(&unit)
            .copied()
            .with_context(|| format!("no published hash for unit {unit}"))
    }
}

/// Deferred merges listed as pending at a time, queued or running (they are built one at a
/// time). At this limit the importer waits for one to finish before deferring another.
pub(crate) const MAX_PENDING_MERGES: usize = 16;

/// Holds the state directory for one run: a second importer on the same directory would
/// write the same heads from a diverging state.
pub struct StateLock(#[allow(dead_code)] std::fs::File);

impl StateLock {
    pub fn acquire(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("addr-import.lock");
        let f =
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        f.try_lock().map_err(|_| {
            anyhow::anyhow!(
                "another addr-import holds {} (one importer per state directory)",
                path.display()
            )
        })?;
        Ok(Self(f))
    }
}

/// Test hook: `ETH2SWARM_ADDR_FAILPOINT=before-head-upload` or `after-head-upload` makes a run
/// stop around a head upload, `backfill-slice` after a backfill's next slice is saved,
/// `backfill-slice-unsaved` after it is written but before it is saved, and `slice-checkpoint`
/// after the first checkpoint of a slice that holds a run is written, as a crash would (used by
/// `scripts/e2e-bee-factory.sh`).
fn failpoint(name: &str) -> Result<()> {
    match std::env::var("ETH2SWARM_ADDR_FAILPOINT") {
        Ok(v) if v == name => bail!("failpoint {name}"),
        _ => Ok(()),
    }
}

pub struct ImportOptions {
    pub state_dir: PathBuf,
    /// Units to import up to; defaults to every finalized unit.
    pub units: Option<u64>,
    /// Keep importing newly finalized units (with deferred merges built meanwhile).
    pub follow: bool,
    /// A first run: start a new index. Without it, a missing state file is an error.
    pub init: bool,
    /// The first run's start: the index covers the unit of this block and every later one
    /// (default: from genesis). A later run must state the same unit or nothing.
    pub from_block: Option<u64>,
    pub traces: bool,
    /// `TRACE` from an archive node's frame index (A1TR files) instead of `trace_block`.
    pub trace_index: Option<PathBuf>,
    /// The permanent batch: top-level slices, heads, the origin (and everything without
    /// `lower_batches`).
    pub batch: Option<B256>,
    /// Batches for the lower slices, chosen by TTL ([`super::stamps`]).
    pub lower_batches: Vec<B256>,
    /// Days a lower batch must outlive the slices it stamps (default 7; for uploading only).
    pub grace_days: Option<u64>,
    /// Seconds per block of the chain, for lifetimes (default 12; for uploading only).
    pub slot_secs: Option<u64>,
    /// Write to this directory instead of uploading (`addr-upload` uploads it later).
    pub out: Option<PathBuf>,
    /// Merges of this level and above are built in the background.
    pub defer_level: u8,
    /// Highest slice level the importer builds (a cap on the work one slice may take).
    pub max_level: u8,
    pub concurrency: usize,
    /// Where slices keep their sort runs (default: `sort` in the state directory).
    pub sort_dir: Option<PathBuf>,
    /// Bytes of one sort buffer.
    pub sort_buffer: usize,
    /// How often a backfill slice saves how far its fetch got ([`SliceCheckpoint`]); `None`:
    /// never (a failure then fetches the slice again from its start).
    pub checkpoint_every: Option<std::time::Duration>,
}

/// What the importer needs to build and upload slices, cloned into background tasks.
#[derive(Clone)]
pub(crate) struct Ctx<P> {
    provider: P,
    sink: Sink,
    /// Whether [`Ctx::save`] writes the state (and commits an export): `addr-import`'s own
    /// state file. The follower saves the state of every dataset itself, so there it does not.
    persist: bool,
    chain_id: u64,
    /// The first unit the index covers.
    first_unit: u64,
    traces: Traces,
    max_level: u8,
    concurrency: usize,
    /// Where slices keep their sort runs while they are built.
    sort_dir: PathBuf,
    /// Held for the run: one importer per sort directory.
    _sort_lock: std::sync::Arc<std::fs::File>,
    /// Bytes of one sort buffer (a background merge and a unit can each hold one).
    sort_buffer: usize,
    /// Spill files above this many bytes are uploaded chunk by chunk as they are written.
    stream_file: usize,
    /// For backfill slices: the checkpoint file, continued from whatever the setting, and
    /// how often it is written (`None`: never).
    checkpoint_file: PathBuf,
    checkpoint_every: Option<std::time::Duration>,
}

/// Sets a build's cancel flag when dropped.
struct CancelOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The last block of a published slice.
struct Published {
    last_hash: B256,
    last_timestamp: u64,
}

impl<P: Provider + Clone + 'static> Ctx<P> {
    /// The context of an address index the follower publishes (`super::dataset`): its sink,
    /// and sort runs in `sort_dir` (created, locked and cleaned as `addr-import`'s). The
    /// follower saves the state itself, so [`Ctx::save`] does nothing here.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_follower(
        provider: P,
        sink: Sink,
        signer: &PrivateKeySigner,
        chain_id: u64,
        first_unit: u64,
        traces: Traces,
        concurrency: usize,
        sort_dir: PathBuf,
        sort_buffer: usize,
    ) -> Result<Self> {
        ensure!(
            sink.owner() == signer.address(),
            "the sink signs as {}, the index is {}'s",
            sink.owner(),
            signer.address()
        );
        let lock = prepare_sort_dir(&sort_dir, None)?;
        let stream_file = if sink.export_format()?.is_some_and(|f| f < 3) {
            usize::MAX
        } else {
            STREAM_FILE
        };
        Ok(Self {
            provider,
            sink,
            persist: false,
            chain_id,
            first_unit,
            traces,
            max_level: L_MAX,
            concurrency,
            sort_dir,
            _sort_lock: std::sync::Arc::new(lock),
            sort_buffer,
            stream_file,
            // No slice checkpoints (`backfill` checkpoints only with `persist`): the follower
            // backfills one unit, 64 blocks, which a checkpoint could not spare.
            checkpoint_file: PathBuf::new(),
            checkpoint_every: None,
        })
    }

    /// Builds slice `slice` and publishes it as it is built: its blocks go into a
    /// [`SliceBuilder`] (sort runs on disk under the sort directory), then every file and
    /// bucket goes to the sink as it is made, the descriptor last. With `parent`, the slice's
    /// first block must be its child; with `end`, its last block must be that one. Both are
    /// checked before anything is published. `head_units` is the head's unit count when the
    /// slice is written: with the slice's grid position, it fixes how long its records must
    /// live ([`stamps::life_units`]).
    ///
    /// A backfill slice (`checkpointed`) writes a [`SliceCheckpoint`] as its blocks are
    /// fetched, and continues from `resume`, one for this slice, instead of its first block.
    async fn publish(
        &self,
        slice: SliceId,
        parent: Option<B256>,
        end: Option<B256>,
        head_units: u64,
        checkpointed: bool,
        resume: Option<SliceCheckpoint>,
    ) -> Result<Published> {
        check_level(slice, self.first_unit, self.max_level)?;
        ensure!(
            !checkpointed || !self.checkpoint_file.as_os_str().is_empty(),
            "a checkpointed slice on a context without a checkpoint file"
        );
        let life = stamps::life_units(slice, head_units);
        let (level, index) = slice;
        let roles = role::mask(self.traces.detects());
        let (first, last) = (
            held_first_block(level, index, self.first_unit),
            last_block(level, index),
        );
        let path = &self.checkpoint_file;
        // Written only for a backfill slice, and only with an interval set.
        let every = self.checkpoint_every.filter(|_| checkpointed);
        // A checkpoint that cannot be continued (another slice, a first parent not the
        // published one, its runs gone or damaged) is dropped, and the slice is fetched from
        // its start: it only ever spares work.
        let mut resumed = None;
        if let Some(cp) = resume.filter(|_| checkpointed) {
            let usable = if cp.slice != slice || !(first + 1..=last).contains(&cp.next_block) {
                Err(anyhow::anyhow!(
                    "it is of slice {:?} at block {}, not of slice ({level}, {index}), blocks \
                     {first}..={last}",
                    cp.slice,
                    cp.next_block
                ))
            } else if parent.is_some_and(|p| p != cp.first_parent) {
                // Its blocks do not continue the published chain: a fresh fetch finds out at
                // the slice's first block instead of after the whole slice.
                Err(anyhow::anyhow!(
                    "its first parent {} is not the published {}",
                    cp.first_parent,
                    parent.unwrap_or_default()
                ))
            } else {
                SliceBuilder::resume(
                    slice,
                    self.first_unit,
                    roles,
                    &self.sort_dir,
                    self.sort_buffer,
                    &self.sort_dir.join(&cp.dir),
                    &cp.runs,
                )
            };
            match usable {
                Ok(b) => {
                    info!(
                        level,
                        index,
                        next_block = cp.next_block,
                        runs = cp.runs.len(),
                        "continuing the slice from its checkpoint"
                    );
                    resumed = Some((cp, b));
                }
                Err(e) => {
                    // The file first, then its runs, stopping now if either cannot go: the build
                    // would fail to remove the file alike after a fetch of hours, and runs left
                    // behind would stop the next run's cleanup (and take the disk the fetch
                    // needs).
                    remove_checkpoint(path).with_context(|| {
                        format!(
                            "dropping the unusable slice checkpoint ({e:#}): delete {}, then \
                             run again",
                            path.display()
                        )
                    })?;
                    remove_runs(&cp.dir, &self.sort_dir).with_context(|| {
                        format!(
                            "removing the runs of the dropped slice checkpoint ({e:#}): delete {}, \
                             then run again",
                            self.sort_dir.join(&cp.dir).display()
                        )
                    })?;
                    tracing::warn!(
                        "fetching slice ({level}, {index}) from its start, not from the \
                         checkpoint {}: {e:#} (its runs are looked for in this run's sort \
                         directory {}: one an earlier run left in another is not removed)",
                        path.display(),
                        self.sort_dir.display()
                    );
                }
            }
        }
        let (resume, builder) = match resumed {
            Some((cp, b)) => (Some(cp), b),
            None => (
                None,
                SliceBuilder::new(
                    slice,
                    self.first_unit,
                    roles,
                    &self.sort_dir,
                    self.sort_buffer,
                )?,
            ),
        };
        let mut builder = builder.with_stream_file(self.stream_file);
        // However publishing ends, a build still running stops at its next look.
        let _cancel = CancelOnDrop(builder.cancel_flag());
        let (mut first_parent, mut last_hash, mut last_timestamp) = match &resume {
            Some(cp) => (Some(cp.first_parent), cp.last_hash, cp.last_timestamp),
            None => (None, B256::ZERO, 0),
        };
        // The first block fetched after a checkpoint must continue the block it ends with
        // (the fetch checks every later one).
        let mut continues = resume.as_ref().map(|cp| cp.last_hash);
        let from = resume.as_ref().map_or(first, |cp| cp.next_block);
        let mut since = std::time::Instant::now();
        let mut broken = false;
        let fetched = fetch_appearances(
            &self.provider,
            from..=last,
            &self.traces,
            self.concurrency,
            |b| {
                if let Some(prev) = continues.take() {
                    broken = b.parent_hash != prev;
                    ensure!(
                        !broken,
                        "block {}: parent {} is not {prev}, where the checkpoint of slice \
                         ({level}, {index}) ends (reorg or another chain?)",
                        b.number,
                        b.parent_hash
                    );
                }
                if first_parent.is_none()
                    && let Some(expected) = parent
                {
                    // At the slice's first block, before any checkpoint holds it.
                    ensure!(
                        b.parent_hash == expected,
                        "slice ({level}, {index}): block {first}'s parent is {}, not the \
                         published {expected} (reorg or another chain?)",
                        b.parent_hash
                    );
                }
                first_parent.get_or_insert(b.parent_hash);
                last_hash = b.hash;
                last_timestamp = b.timestamp;
                b.appearances.iter().try_for_each(|a| {
                    if builder.push_spills() {
                        // Sorting and writing a full buffer takes seconds: off the runtime.
                        tokio::task::block_in_place(|| builder.push(a))
                    } else {
                        builder.push(a)
                    }
                })?;
                // Between blocks only: the runs then hold every block up to this one whole.
                if let Some(every) = every
                    && b.number < last
                    && since.elapsed() >= every
                {
                    let runs = tokio::task::block_in_place(|| {
                        let (dir, runs) = builder.checkpoint()?;
                        let dir = dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .context("a slice directory without a name")?
                            .to_owned();
                        let n = runs.len();
                        SliceCheckpoint {
                            version: CHECKPOINT_VERSION,
                            slice,
                            next_block: b.number + 1,
                            first_parent: first_parent.expect("set by this block"),
                            last_hash,
                            last_timestamp,
                            dir,
                            runs,
                        }
                        .save(path)
                        .map(|()| n)
                    })?;
                    info!(
                        level,
                        index,
                        next_block = b.number + 1,
                        runs,
                        "slice checkpoint"
                    );
                    // The first checkpoint that holds a run (a block without appearances, as a
                    // dev chain's genesis, leaves none).
                    if runs > 0 {
                        failpoint("slice-checkpoint")?;
                    }
                    since = std::time::Instant::now();
                }
                Ok(())
            },
        )
        .await;
        // Dropping the slice's checkpoint after `e`, which shows its blocks are not the
        // chain's: the next run starts the slice over. A failure to remove it must not hide
        // why, nor leave the next run to fail alike.
        let dropped = |e: anyhow::Error, dir: &str| match drop_checkpoint(path, dir, &self.sort_dir)
        {
            Ok(()) => e.context(format!(
                "the slice checkpoint {} was dropped: the next run fetches the slice from its \
                 start",
                path.display()
            )),
            Err(d) => e.context(format!(
                "the slice checkpoint {} or its runs {} could not be removed ({d:#}): delete \
                 both if they are still there (the next run starts the slice over only once the \
                 file is gone)",
                path.display(),
                self.sort_dir.join(dir).display()
            )),
        };
        match (fetched, &resume) {
            // The checkpoint's chain is not the node's.
            (Err(e), Some(cp)) if broken => return Err(dropped(e, &cp.dir)),
            (fetched, _) => fetched?,
        }
        // Not reached with a wrong first parent: the fetch checks it at the first block (before
        // any checkpoint holds it), and a resume refuses a checkpoint that holds another one.
        if let (Some(expected), Some(got)) = (parent, first_parent) {
            ensure!(
                got == expected,
                "slice ({level}, {index}): block {first}'s parent is {got}, not the published \
                 {expected} (a bug: it is checked at the first block)"
            );
        }
        // A merge passes `end`, and the follower's unit and one-unit backfill (its verified
        // block). None of them keeps a checkpoint: nothing to drop here.
        if let Some(end) = end {
            ensure!(
                last_hash == end,
                "slice ({level}, {index}) ends in block {last_hash}, not the expected {end} (the \
                 published one, or the block the follower verified)"
            );
        }

        // The build reads the runs up: from here a failure starts the slice over (for a Bee
        // node the build lasts as long as the slice's uploads; an export's is local).
        if checkpointed {
            remove_checkpoint(path)?;
        }
        // The build runs on a blocking thread and hands out files and buckets through a
        // channel; they are signed and sent here as they come.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Output>(256);
        let build = tokio::task::spawn_blocking(move || {
            builder.finish(last_hash, None, &mut |out| {
                tx.blocking_send(out)
                    .map_err(|_| anyhow::anyhow!("publishing stopped"))
            })
        });
        let mut writer = None;
        while let Some(out) = rx.recv().await {
            let w = match &mut writer {
                Some(w) => w,
                // The batch is chosen when the first record is ready to upload, after the
                // blocks are fetched (hours, for a large slice): its TTL is then as current
                // as it can be.
                None => writer.insert(self.sink.writer(self.sink.stamp(life).await?)),
            };
            w.put(match out {
                Output::File(reference, data) => Object::File { reference, data },
                Output::Chunk(address, wire) => Object::Chunk { address, wire },
                Output::Bucket(k, payload) => Object::Soc {
                    identifier: bucket_id(self.chain_id, level, index, k),
                    payload,
                },
            })
            .await?;
        }
        let built = build.await.context("slice build panicked")??;
        let stamp = match writer {
            Some(w) => {
                let stamp = w.stamp();
                w.finish().await?;
                stamp
            }
            None => self.sink.stamp(life).await?,
        };
        // The descriptor last: once it is there, the slice is complete.
        self.sink
            .put(
                Object::Soc {
                    identifier: slice_id(self.chain_id, level, index),
                    payload: built.record.encode(),
                },
                stamp,
            )
            .await?;
        Ok(Published {
            last_hash,
            last_timestamp,
        })
    }

    async fn publish_head(&self, n: u64, head: &HeadRecord) -> Result<()> {
        let payload = head.encode();
        self.sink
            .put_record(head_id(self.chain_id, n), payload.clone())
            .await?;
        if n == 0 {
            self.sink
                .put_record(origin_id(self.chain_id), payload)
                .await?;
        }
        Ok(())
    }

    /// Saves the state. For an export, the log is synced first and its length recorded in
    /// the state; only after the state is saved may the uploader read that far.
    fn save(&self, state: &mut State, dir: &Path) -> Result<()> {
        if !self.persist {
            return Ok(());
        }
        self.sink.save(|saved| {
            saved.record(&mut state.export_len, &mut state.batches);
            state.save(dir)
        })
    }

    /// Uploads the prepared head of `state`, if any, and records it as published.
    async fn publish_prepared(&self, state: &mut State, dir: &Path) -> Result<()> {
        let Some(head) = state.prepared.clone() else {
            return Ok(());
        };
        failpoint("before-head-upload")?;
        self.publish_head(head.units - state.n0, &head).await?;
        failpoint("after-head-upload")?;
        state.units = head.units;
        state.prepared = None;
        self.save(state, dir)?;
        info!(
            units = head.units,
            pending = head.pending.len(),
            "head published"
        );
        Ok(())
    }

    /// Builds and uploads a deferred merge. It must continue the published chain (`before`,
    /// the hash of the unit before it) and end on it (`end`, the hash of its last unit).
    async fn merge(&self, slice: SliceId, end: B256, before: Option<B256>) -> Result<SliceId> {
        // Built while the head moves on: its own end is the earliest head it is written at,
        // which makes the lifetime the longest it can need.
        let at = units(slice).end;
        self.publish(slice, before, Some(end), at, false, None)
            .await?;
        info!(level = slice.0, index = slice.1, "deferred merge uploaded");
        Ok(slice)
    }
}

/// The sort directory of this run: the importer's own [`export::SORT_DIR`] inside `--sort-dir`
/// (default: the state directory), locked for the run and emptied of the slice directories a
/// stopped run left there (a slice's runs are removed when it is built). Nothing else in
/// `--sort-dir` is touched.
fn sort_dir(opts: &ImportOptions, keep: Option<&Path>) -> Result<(PathBuf, std::fs::File)> {
    let dir = sort_dir_path(opts);
    let lock = prepare_sort_dir(&dir, keep)?;
    Ok((dir, lock))
}

fn sort_dir_path(opts: &ImportOptions) -> PathBuf {
    opts.sort_dir
        .as_ref()
        .unwrap_or(&opts.state_dir)
        .join(export::SORT_DIR)
}

/// Creates, locks and cleans the sort directory `dir` (see [`sort_dir`]), all but `keep`:
/// the runs of a slice's checkpoint.
pub(crate) fn prepare_sort_dir(dir: &Path, keep: Option<&Path>) -> Result<std::fs::File> {
    let dir = dir.to_path_buf();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("sort.lock");
    let lock =
        std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
    lock.try_lock().map_err(|_| {
        anyhow::anyhow!(
            "another addr-import uses the sort directory {} (one importer per sort directory)",
            dir.display()
        )
    })?;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        if is_slice_dir(&path) && Some(path.as_path()) != keep {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(lock)
}

/// A slice is built only up to `max_level`, measured by what it holds ([`held_level`]): the
/// slice a later start falls into holds less than its grid level. Memory is bounded at any
/// level; the cap bounds the time and the temporary disk one slice takes.
fn check_level(slice: SliceId, first_unit: u64, max_level: u8) -> Result<()> {
    let level = held_level(slice, first_unit);
    ensure!(
        level <= max_level,
        "slice ({}, {}) holds {} units (level {level}), above --max-level {max_level}",
        slice.0,
        slice.1,
        held(slice, first_unit).count()
    );
    Ok(())
}

/// Builds deferred merges one at a time, in the order they were deferred.
pub(crate) struct MergeWorker {
    queue: std::collections::VecDeque<SliceId>,
    running: tokio::task::JoinSet<Result<SliceId>>,
}

impl MergeWorker {
    pub(crate) fn new(queue: Vec<SliceId>) -> Self {
        Self {
            queue: queue.into(),
            running: tokio::task::JoinSet::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.queue.len() + self.running.len()
    }

    /// Starts the next queued merge if none is running.
    pub(crate) fn kick<P: Provider + Clone + 'static>(
        &mut self,
        ctx: &Ctx<P>,
        state: &State,
    ) -> Result<()> {
        if !self.running.is_empty() {
            return Ok(());
        }
        // Skip merges a finished one made obsolete.
        let unbuilt = state.schedule.unbuilt();
        let Some(slice) =
            std::iter::from_fn(|| self.queue.pop_front()).find(|s| unbuilt.contains(s))
        else {
            return Ok(());
        };
        let r = held(slice, state.first_unit);
        let end = state.unit_hash(r.end - 1)?;
        let before = state.parent_of(r.start)?;
        let ctx = ctx.clone();
        self.running
            .spawn(async move { ctx.merge(slice, end, before).await });
        Ok(())
    }

    /// Records a finished merge and starts the next. With `wait`, waits for one to finish.
    pub(crate) async fn collect<P: Provider + Clone + 'static>(
        &mut self,
        ctx: &Ctx<P>,
        state: &mut State,
        wait: bool,
    ) -> Result<()> {
        let done = if wait {
            self.running.join_next().await
        } else {
            self.running.try_join_next()
        };
        if let Some(done) = done {
            let slice = done.context("merge task panicked")??;
            state.schedule.merge_done(slice);
        }
        self.kick(ctx, state)
    }
}

/// Complete units of finalized blocks (the anvil and beacon "finalized" tag).
async fn finalized_units(provider: &impl Provider) -> Result<(u64, u64)> {
    let finalized = provider
        .get_block_by_number(BlockNumberOrTag::Finalized)
        .await
        .context("querying the finalized block")?
        .context("the node reports no finalized block")?
        .header
        .number;
    Ok(((finalized + 1) / UNIT_BLOCKS, finalized))
}

/// With `TRACE` from a frame index: refuses the run unless the files cover the blocks of
/// units `first_unit..units` without a gap, before anything is fetched (a block found
/// uncovered only when it is reached would end a backfill after days, and lose the slice it
/// was in). `done` units are imported already: a smaller `--units` cannot help those.
fn check_coverage(index: &TraceIndex, first_unit: u64, units: u64, done: u64) -> Result<()> {
    // Adjoining files as one run: a mainnet export has hundreds of files and few gaps.
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for r in index.ranges() {
        match runs.last_mut() {
            Some(last) if last.1.checked_add(1) == Some(*r.start()) => last.1 = *r.end(),
            _ => runs.push((*r.start(), *r.end())),
        }
    }
    let ranges: Vec<String> = runs.iter().map(|(a, b)| format!("{a}..={b}")).collect();
    info!(blocks = %ranges.join(", "), files = index.ranges().len(), "trace index");
    if units <= first_unit {
        // Nothing to read; `backfill_slices` refuses an empty backfill.
        return Ok(());
    }
    let (from, to) = (first_unit * UNIT_BLOCKS, units * UNIT_BLOCKS - 1);
    let Some(end) = index.covered_until(from) else {
        bail!(
            "the trace index does not cover block {from}, where the index starts (its files \
             cover {})",
            ranges.join(", ")
        );
    };
    if end >= to {
        return Ok(());
    }
    let allowed = (end + 1) / UNIT_BLOCKS;
    let hint = if allowed > first_unit && allowed >= done {
        format!(", or pass --units {allowed} (the most the files allow)")
    } else {
        String::new()
    };
    bail!(
        "this run reads blocks {from}..={to}, but the trace index covers them only up to block \
         {end}: block {} is not covered. Export the missing blocks{hint}; the files of blocks \
         already imported must stay, since merges read them again",
        end + 1
    )
}

/// How long `--follow` waits between looking for newly finalized units (one slot).
const FOLLOW_POLL: std::time::Duration = std::time::Duration::from_secs(12);

/// What a run did, for the summary line.
pub struct Summary {
    pub owner: Address,
    pub chain_id: u64,
    pub units: u64,
    pub head_index: u64,
    /// Slices and heads per batch this run stamped (empty for an export).
    pub batches: BTreeMap<B256, u64>,
    /// Lower slices that went to the permanent batch: no lower batch lived long enough.
    pub fell_back: u64,
}

/// Imports up to the target unit count (or, with `follow`, keeps importing), resuming from the
/// state directory. A run returns only after the merges it started are built.
pub async fn run<P>(
    provider: &P,
    bee: &Bee,
    signer: &PrivateKeySigner,
    opts: ImportOptions,
) -> Result<Summary>
where
    P: Provider + Clone + 'static,
{
    ensure!(
        opts.max_level <= L_MAX && opts.defer_level <= L_MAX,
        "levels above {L_MAX}"
    );
    ensure!(
        !(opts.follow && opts.units.is_some()),
        "--follow imports every finalized unit; it cannot be combined with --units"
    );
    let dir = &opts.state_dir;
    let _lock = StateLock::acquire(dir)?;
    let chain_id = provider.get_chain_id().await.context("querying chain id")?;
    let target_now = |complete: u64, finalized: u64| -> Result<u64> {
        let target = opts.units.unwrap_or(complete);
        ensure!(
            target <= complete,
            "{target} units requested, but only {complete} are finalized (block {finalized})"
        );
        ensure!(
            target <= MAX_UNITS,
            "{target} units exceed the format's {MAX_UNITS}"
        );
        Ok(target)
    };
    let (complete, finalized) = finalized_units(provider).await?;
    let mut target = target_now(complete, finalized)?;
    ensure!(
        !(opts.traces && opts.trace_index.is_some()),
        "--traces and --trace-index are two sources of TRACE: pass one"
    );
    ensure!(
        !(opts.follow && opts.trace_index.is_some()),
        "--follow cannot take TRACE from --trace-index: the files end where their export \
         ended, and the next finalized unit would stop the run"
    );
    let traces = match &opts.trace_index {
        Some(d) => Traces::Index(std::sync::Arc::new(TraceIndex::open(d, chain_id)?)),
        None => Traces::rpc(opts.traces),
    };
    let roles = role::mask(traces.detects());
    let existing = State::load(dir)?;
    ensure!(
        existing.is_some() || opts.init,
        "no importer state in {}: pass --init to start a new index (only for a key that has \
         never published one), or point --state at the existing state",
        dir.display()
    );
    // Everything that can refuse the run is checked before the sink is opened: opening an
    // export creates it, or truncates it to the state.
    let requested = opts.from_block.map(|b| b / UNIT_BLOCKS);
    let first_unit = match &existing {
        Some(s) => {
            ensure!(
                s.chain_id == chain_id && s.owner == signer.address() && s.roles == roles,
                "the state in {} is for chain {}, owner {}, roles {:#04x}; this run is for \
                 chain {chain_id}, owner {}, roles {roles:#04x}",
                dir.display(),
                s.chain_id,
                s.owner,
                s.roles,
                signer.address()
            );
            // A state from before the source was recorded, with TRACE: `trace_block` under the
            // earlier rule.
            let had = s.trace_source.clone().or_else(|| {
                (s.roles & role::TRACE != 0).then(|| "trace_block (the earlier TRACE rule)".into())
            });
            ensure!(
                had == trace_source(&traces),
                "the index in {} takes TRACE from {}; this run from {}: one index keeps one \
                 source (and one TRACE rule)",
                dir.display(),
                had.as_deref().unwrap_or("nowhere (no traces)"),
                trace_source(&traces)
                    .as_deref()
                    .unwrap_or("nowhere (no traces)")
            );
            ensure!(
                requested.is_none_or(|u| u == s.first_unit),
                "the index in {} starts at block {}; --from-block cannot move it",
                dir.display(),
                s.first_unit * UNIT_BLOCKS
            );
            s.first_unit
        }
        None => {
            let first_unit = requested.unwrap_or(0);
            backfill_slices(target, first_unit, opts.max_level)?;
            first_unit
        }
    };
    if matches!(traces, Traces::Rpc) && existing.is_none() {
        tracing::warn!(
            "TRACE from trace_block misses the target of a failed internal creation, so this \
             index is not exact under the TRACE rule; a frame index (--trace-index) is"
        );
    }
    if let Traces::Index(index) = &traces {
        // Every block the run can read: the backfill's (or a resumed one's), the new units',
        // and the ranges merges read again, all from the first unit on.
        let done = existing.as_ref().map_or(0, |s| s.units.max(s.n0));
        check_coverage(index, first_unit, target.max(done), done)?;
    }
    // A checkpoint holds only for the slice an unfinished backfill continues with; any other
    // one is dropped, with a warning (its runs go with the sort directory's cleanup). Its runs
    // are looked for in this run's sort directory, by name: there `publish` checks them.
    let checkpoint_file = dir.join(CHECKPOINT_FILE);
    let checkpoint = match SliceCheckpoint::load(dir)
        .with_context(|| format!("reading the slice checkpoint in {}", dir.display()))?
    {
        // None there, or one `load` warned it ignores (damaged, another format).
        None => {
            remove_checkpoint(&checkpoint_file)?;
            None
        }
        Some(cp) => {
            let next = match &existing {
                Some(s) if s.backfilling => {
                    let done = s.backfill_progress.as_ref().map_or(0, |p| p.slices);
                    backfill_slices(s.n0, s.first_unit, opts.max_level)
                        .context("the backfill's slices (is --max-level the one it started with?)")?
                        .get(done)
                        .copied()
                }
                _ => None,
            };
            let why = if next != Some(cp.slice) {
                Some(format!("the backfill continues with {next:?}"))
            } else if !is_slice_dir_name(&cp.dir) {
                Some(format!("{:?} is not a slice directory's name", cp.dir))
            } else {
                None
            };
            match why {
                None => Some(cp),
                Some(why) => {
                    tracing::warn!(
                        "dropping the slice checkpoint {} of slice {:?}: {why}",
                        checkpoint_file.display(),
                        cp.slice
                    );
                    remove_checkpoint(&checkpoint_file)?;
                    None
                }
            }
        }
    };
    let keep = checkpoint
        .as_ref()
        .map(|c| sort_dir_path(&opts).join(&c.dir));
    let (sort_dir, sort_lock) = sort_dir(&opts, keep.as_deref())?;
    let sink = match (&opts.out, existing.as_ref().map(|s| s.export_len)) {
        (Some(out), None | Some(Some(_))) => {
            ensure!(
                opts.batch.is_none()
                    && opts.lower_batches.is_empty()
                    && opts.grace_days.is_none()
                    && opts.slot_secs.is_none(),
                "--batch, --lower-batch, --grace-days and --slot-secs are for uploading; an \
                 export takes them at addr-upload"
            );
            let meta = ExportMeta::new(chain_id, signer.address());
            let resume = existing.as_ref().and_then(|s| s.export_len);
            Sink::dir(ExportLog::open(out, &meta, resume)?, signer.clone())
        }
        (None, None | Some(None)) => {
            let permanent = match opts.batch {
                Some(b) => b,
                None => {
                    // With lower batches, the node's "first usable batch" may well be a short
                    // one: the permanent records must not land there by accident.
                    ensure!(
                        opts.lower_batches.is_empty(),
                        "--lower-batch needs the permanent batch named with --batch"
                    );
                    bee.default_batch("addr-import without --out needs --batch")
                        .await?
                }
            };
            Sink::bee(
                bee.clone(),
                std::sync::Arc::new(
                    Stamps::open(
                        bee.clone(),
                        permanent,
                        opts.lower_batches.clone(),
                        opts.grace_days.unwrap_or(stamps::GRACE_DAYS),
                        opts.slot_secs.unwrap_or(stamps::SLOT_SECS),
                    )
                    .await?,
                ),
                signer.clone(),
                opts.concurrency,
            )
        }
        (Some(_), Some(None)) => bail!(
            "the index in {} uploads to a Bee node; it cannot switch to --out",
            dir.display()
        ),
        (None, Some(Some(_))) => bail!(
            "the index in {} is exported to a directory: pass its --out (and upload it with \
             addr-upload)",
            dir.display()
        ),
    };
    let stream_file = match (&sink, std::env::var("ETH2SWARM_ADDR_STREAM_FILE_BYTES")) {
        // An export started before layout 3 has no chunk records: its spill files stay whole
        // (and stay within MAX_FILE).
        (sink, _) if sink.export_format()?.is_some_and(|f| f < 3) => usize::MAX,
        // Test hook: a small value makes a dev chain's busy address go through the chunked
        // path (`scripts/e2e-bee-factory.sh`).
        (_, Ok(v)) => v
            .parse()
            .with_context(|| format!("ETH2SWARM_ADDR_STREAM_FILE_BYTES={v}"))?,
        (_, Err(_)) => STREAM_FILE,
    };
    let ctx = Ctx {
        provider: provider.clone(),
        sink,
        persist: true,
        chain_id,
        first_unit,
        traces,
        max_level: opts.max_level,
        concurrency: opts.concurrency,
        sort_dir,
        _sort_lock: std::sync::Arc::new(sort_lock),
        // Test hook: a tiny buffer makes even a dev chain's slices take many runs and merge
        // rounds (`scripts/e2e-bee-factory.sh`).
        sort_buffer: match std::env::var("ETH2SWARM_ADDR_SORT_BUFFER_BYTES") {
            Ok(v) => v
                .parse()
                .with_context(|| format!("ETH2SWARM_ADDR_SORT_BUFFER_BYTES={v}"))?,
            Err(_) => opts.sort_buffer,
        },
        stream_file,
        checkpoint_file,
        // Test hook: `ETH2SWARM_ADDR_CHECKPOINT_EVERY_BLOCK=1` writes a checkpoint after every
        // block (`scripts/e2e-bee-factory.sh`, with the `slice-checkpoint` failpoint).
        checkpoint_every: opts.checkpoint_every.map(|every| {
            match std::env::var("ETH2SWARM_ADDR_CHECKPOINT_EVERY_BLOCK") {
                Ok(v) if v == "1" => std::time::Duration::ZERO,
                _ => every,
            }
        }),
    };

    let mut state = match existing {
        Some(s) => {
            if s.backfilling {
                // With progress, `backfill` says where it continues instead.
                if s.backfill_progress.is_none() {
                    info!(
                        units = s.n0,
                        first_block = s.first_unit * UNIT_BLOCKS,
                        "resuming the unfinished backfill as it started"
                    );
                }
                backfill(&ctx, s.n0, roles, dir, Some(s), checkpoint, None).await?
            } else {
                s
            }
        }
        None if ctx.sink.is_export() => {
            // Nothing to check against here: addr-upload reads the origin before it sends
            // anything of a new export, and refuses if the key published another index.
            tracing::warn!(
                "exporting a new index for owner {} on chain {chain_id}; addr-upload checks that \
                 this key has not published another one",
                signer.address()
            );
            backfill(&ctx, target, roles, dir, None, None, None).await?
        }
        None => {
            // An origin under this key means an index exists.
            refuse_published_origin(bee, chain_id, signer.address()).await?;
            backfill(&ctx, target, roles, dir, None, None, None).await?
        }
    };
    // A head saved but perhaps not uploaded (the previous run stopped in between).
    ctx.publish_prepared(&mut state, dir).await?;
    info!(
        units = state.units,
        target,
        head = state.head_index(),
        "address index"
    );

    // Merges listed as pending but not built (a previous run stopped): build them again, in
    // the order they were deferred.
    let mut merges = MergeWorker::new(state.schedule.unbuilt());
    merges.kick(&ctx, &state)?;

    loop {
        for n in state.units + 1..=target {
            import_unit(&ctx, &mut state, &mut merges, n, &opts).await?;
        }
        if !opts.follow {
            break;
        }
        merges.collect(&ctx, &mut state, false).await?;
        ctx.save(&mut state, dir)?;
        tokio::time::sleep(FOLLOW_POLL).await;
        let (complete, finalized) = finalized_units(provider).await?;
        target = target_now(complete, finalized)?;
    }

    // Let the merges finish. They stay listed until the next run's first head.
    while merges.len() > 0 {
        merges.collect(&ctx, &mut state, true).await?;
        ctx.save(&mut state, dir)?;
    }
    let (batches, fell_back) = ctx.sink.usage();
    Ok(Summary {
        owner: signer.address(),
        chain_id,
        units: state.units,
        head_index: state.head_index(),
        batches,
        fell_back,
    })
}

/// Refuses a new index for `owner` on `chain_id` if Bee holds an origin under that key: a
/// second backfill would write another origin and other heads under the same write-once
/// identifiers. A miss (a 404, or Bee 2.8.3's 500 "read chunk failed", which a failed
/// retrieval also answers) lets the index start, so only finding the origin is conclusive;
/// any other error (the node down, a refusal) fails the start. Any SOC of this owner there
/// counts, also one that no longer decodes (an earlier format).
pub(crate) async fn refuse_published_origin(
    bee: &Bee,
    chain_id: u64,
    owner: Address,
) -> Result<()> {
    refuse_published(bee, "an index", origin_id(chain_id), chain_id, owner).await
}

/// The units an origin was published at: addr1's and tx1's record, or control1's.
fn origin_units(payload: &[u8]) -> Result<u64> {
    HeadRecord::decode(payload).map(|o| o.units).or_else(|e| {
        match crate::control1::read::origin(payload) {
            Ok(o) => Ok(o.units as u64),
            Err(_) => Err(e),
        }
    })
}

/// [`refuse_published_origin`] for any of the explorer's indexes that writes an origin and
/// heads (addr1, tx1, control1): `origin` is its origin's identifier, `index` names it in messages ("an
/// index" for addr1, as before).
pub(crate) async fn refuse_published(
    bee: &Bee,
    index: &str,
    origin: B256,
    chain_id: u64,
    owner: Address,
) -> Result<()> {
    let address = soc::soc_address(&origin, &owner);
    let found = bee.get_chunk_if_any(&address).await.with_context(|| {
        format!("looking for a published origin of owner {owner} before starting {index}")
    })?;
    match found {
        Some(raw) => {
            let what = match soc::verify(&raw, &address, &owner).and_then(|p| origin_units(&p)) {
                Ok(units) => format!("origin at {units} units"),
                Err(e) => format!("an origin this version cannot read: {e:#}"),
            };
            bail!(
                "owner {owner} already published {index} on chain {chain_id} ({what}); restore \
                 its state directory instead of starting over, or use another key"
            )
        }
        None => {
            tracing::warn!(
                "no origin of {index} found for owner {owner} on chain {chain_id}, starting a \
                 new index (a 404, or Bee's 500 \"read chunk failed\")"
            );
            Ok(())
        }
    }
}

/// Publishes the unit that completes `n` units: its slice (or level-0 slice and a deferred
/// merge), then its head, written ahead.
async fn import_unit<P: Provider + Clone + 'static>(
    ctx: &Ctx<P>,
    state: &mut State,
    merges: &mut MergeWorker,
    n: u64,
    opts: &ImportOptions,
) -> Result<()> {
    prepare_unit(
        ctx,
        state,
        merges,
        n,
        None,
        opts.defer_level,
        opts.max_level,
    )
    .await?;
    ctx.save(state, &opts.state_dir)?;
    ctx.publish_prepared(state, &opts.state_dir).await
}

/// Publishes the slices of the unit that completes `n` units (or its level-0 slice, with
/// the merge deferred) and prepares its head in `state.prepared`, unsaved and unpublished:
/// `addr-import` saves and publishes it next, the follower writes it ahead with the other
/// datasets' records. With `end`, the unit's last block must be that one (the follower's
/// verified block, issue 177), checked before anything is published.
pub(crate) async fn prepare_unit<P: Provider + Clone + 'static>(
    ctx: &Ctx<P>,
    state: &mut State,
    merges: &mut MergeWorker,
    n: u64,
    end: Option<B256>,
    defer_level: u8,
    max_level: u8,
) -> Result<()> {
    merges.collect(ctx, state, false).await?;
    let (now, deferred) = match unit_work(n, defer_level) {
        UnitWork::Build(s) => (s, None),
        UnitWork::Defer { level0, merge } => (level0, Some(merge)),
    };
    // A merge listed as pending must be buildable: fail before a head lists it.
    for s in [Some(now), deferred].into_iter().flatten() {
        check_level(s, state.first_unit, max_level)
            .with_context(|| format!("publishing unit {}", n - 1))?;
    }
    let parent = state.parent_of(held(now, state.first_unit).start)?;
    let f = ctx.publish(now, parent, end, n, false, None).await?;
    state.unit_hashes.insert(n - 1, f.last_hash);
    if let Some(merge) = deferred {
        // Backpressure: not more than MAX_PENDING_MERGES listed at a time.
        while merges.len() >= MAX_PENDING_MERGES {
            merges.collect(ctx, state, true).await?;
        }
        state.schedule.defer(merge);
        merges.queue.push_back(merge);
        merges.kick(ctx, state)?;
    }
    state.prepared = Some(HeadRecord {
        first_unit: state.first_unit,
        units: n,
        last_block_hash: f.last_hash,
        last_block_timestamp: f.last_timestamp,
        pending: state.schedule.next_head_pending(),
    });
    state.prune(n);
    Ok(())
}

/// The slices a backfill of `target` units from `first_unit` writes: what a client reads for
/// head update 0, the cover's slices after the start. Refused if there is nothing to import
/// or a slice is above `max_level`.
pub(crate) fn backfill_slices(target: u64, first_unit: u64, max_level: u8) -> Result<Vec<SliceId>> {
    ensure!(
        target > first_unit,
        "nothing to import: {target} complete units, the index starts at unit {first_unit} \
         (block {})",
        first_unit * UNIT_BLOCKS
    );
    let slices = resolve_after(first_unit, target, &[]);
    for s in &slices {
        check_level(*s, first_unit, max_level)
            .with_context(|| format!("backfilling {target} units"))?;
    }
    Ok(slices)
}

/// Where a resumed backfill continues: the index in its cover `slices` after the last slice
/// `progress` says is done. Refused unless that slice is where the cover has it, and the
/// state's `unit_hashes` hold the same last block for it (a damaged or edited state is caught
/// before the next slice is fetched, not after).
fn resume_at(
    slices: &[SliceId],
    progress: &BackfillProgress,
    unit_hashes: &BTreeMap<u64, B256>,
) -> Result<usize> {
    let p = progress;
    ensure!(
        (1..=slices.len()).contains(&p.slices) && slices[p.slices - 1] == p.last_slice,
        "the state's backfill finished {} slices up to {:?}, which is not where its cover of \
         {} slices has one",
        p.slices,
        p.last_slice,
        slices.len()
    );
    let unit = units(p.last_slice).end - 1;
    ensure!(
        unit_hashes.get(&unit) == Some(&p.last_hash),
        "the state's backfill ends slice {:?} in block {}, its unit hashes say {:?} for unit \
         {unit}",
        p.last_slice,
        p.last_hash,
        unit_hashes.get(&unit)
    );
    Ok(p.slices)
}

/// First run: publishes the slices of the cover of `[0, target)` that hold units from the
/// index's start on (every other past slice would never be read), then head update 0 and the
/// origin, written ahead like every head. The start and `target` are saved before the first
/// upload, and the state again after every slice (for an export, this commits its log up to
/// the slice's end). A run after a failure passes the saved state as `resumed`: it keeps the
/// start, `target` and `batches`, and continues after the last slice it finished
/// ([`State::backfill_progress`]); records of a slice it stopped in are written again. A
/// `checkpoint` of that slice spares fetching its blocks again up to where it was written.
/// With `end`, the last slice's last block (block `target · 64 − 1`) must be that one (the
/// follower's verified block, issue 177), checked before that slice is published (earlier
/// slices of a longer cover are not; the follower's is one slice). Such a backfill keeps no
/// checkpoint and does not resume.
pub(crate) async fn backfill<P: Provider + Clone + 'static>(
    ctx: &Ctx<P>,
    target: u64,
    roles: u8,
    dir: &Path,
    resumed: Option<State>,
    mut checkpoint: Option<SliceCheckpoint>,
    end: Option<B256>,
) -> Result<State> {
    let slices = backfill_slices(target, ctx.first_unit, ctx.max_level)?;
    let count = slices.len();
    // `publish` does not drop a slice checkpoint when it refuses the end, so a backfill tied
    // to an end must neither checkpoint nor resume (the follower's does neither).
    ensure!(
        end.is_none() || (!ctx.persist && resumed.is_none()),
        "a backfill tied to an end block keeps no checkpoint and does not resume"
    );
    let fresh = |batches| State {
        chain_id: ctx.chain_id,
        owner: ctx.sink.owner(),
        roles,
        first_unit: ctx.first_unit,
        n0: target,
        units: target,
        schedule: Schedule::default(),
        unit_hashes: BTreeMap::new(),
        prepared: None,
        export_len: None,
        backfilling: true,
        backfill_progress: None,
        trace_source: trace_source(&ctx.traces),
        batches,
    };
    let mut state = match resumed {
        Some(s) => match &s.backfill_progress {
            Some(p) => {
                resume_at(&slices, p, &s.unit_hashes)
                    .with_context(|| format!("resuming the backfill of {target} units"))?;
                info!(
                    units = target,
                    first_block = ctx.first_unit * UNIT_BLOCKS,
                    done = p.slices,
                    of = slices.len(),
                    level = p.last_slice.0,
                    index = p.last_slice.1,
                    "continuing the backfill after its last finished slice"
                );
                s
            }
            None => fresh(s.batches),
        },
        None => fresh(Vec::new()),
    };
    ctx.save(&mut state, dir)?;
    let (done, mut last) = match &state.backfill_progress {
        Some(p) => (
            p.slices,
            Some(Published {
                last_hash: p.last_hash,
                last_timestamp: p.last_timestamp,
            }),
        ),
        None => (0, None),
    };
    for (i, s) in slices.into_iter().enumerate().skip(done) {
        info!(level = s.0, index = s.1, "backfill");
        let parent = last.as_ref().map(|l| l.last_hash);
        let resume = checkpoint.take().filter(|cp| cp.slice == s);
        // Checkpointed only where the state is saved here: the follower saves its own.
        let end = end.filter(|_| i + 1 == count);
        let f = ctx
            .publish(s, parent, end, target, ctx.persist, resume)
            .await?;
        failpoint("backfill-slice-unsaved")?;
        state.unit_hashes.insert(units(s).end - 1, f.last_hash);
        state.backfill_progress = Some(BackfillProgress {
            slices: i + 1,
            last_slice: s,
            last_hash: f.last_hash,
            last_timestamp: f.last_timestamp,
        });
        // The slice survives a failure: with a Bee node, the batches it was stamped with are
        // recorded; an export's log is synced and committed up to its end.
        ctx.save(&mut state, dir)?;
        failpoint("backfill-slice")?;
        last = Some(f);
    }
    let last = last.expect("a cover of at least one unit");
    state.prepared = Some(HeadRecord {
        first_unit: ctx.first_unit,
        units: target,
        last_block_hash: last.last_hash,
        last_block_timestamp: last.last_timestamp,
        pending: Vec::new(),
    });
    state.backfilling = false;
    state.backfill_progress = None;
    // From here on the origin's N0 is fixed: a later run publishes this head, never another.
    ctx.save(&mut state, dir)?;
    info!(
        units = target,
        first_block = ctx.first_unit * UNIT_BLOCKS,
        "backfill uploaded; publishing head 0 and the origin"
    );
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn a_trace_index_must_cover_the_run() {
        use super::super::trace_index::tests::write;
        // Not `a1tr-coverage-<pid>`: trace_index's own coverage test uses that, in parallel.
        let dir = std::env::temp_dir().join(format!("a1tr-import-coverage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Units 2..10 in two adjoining files (blocks 128..=639), then a gap.
        write(&dir, 1, 128, 383, &[(B256::ZERO, 0); 256], &[]);
        write(&dir, 1, 384, 639, &[(B256::ZERO, 0); 256], &[]);
        write(&dir, 1, 700, 767, &[(B256::ZERO, 0); 68], &[]);
        let idx = TraceIndex::open(&dir, 1).unwrap();
        let err = |first, units, done| {
            format!(
                "{:#}",
                check_coverage(&idx, first, units, done).unwrap_err()
            )
        };
        assert!(check_coverage(&idx, 2, 10, 0).is_ok());
        assert!(check_coverage(&idx, 4, 10, 7).is_ok());
        let e = err(2, 12, 0);
        assert!(
            e.contains("block 640 is not covered") && e.contains("--units 10"),
            "{e}"
        );
        // Imported past the coverage already: a smaller --units cannot help.
        let e = err(2, 12, 11);
        assert!(e.contains("block 640") && !e.contains("--units"), "{e}");
        let e = err(1, 5, 0);
        assert!(e.contains("does not cover block 64"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_runs_of_a_checkpoint_survive_the_sort_directory_cleanup() {
        let dir = std::env::temp_dir().join(format!("addr-sort-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (kept, stale) = (dir.join("slice-16-8-77-0"), dir.join("slice-16-7-77-0"));
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::create_dir_all(&stale).unwrap();
        drop(prepare_sort_dir(&dir, Some(&kept)).unwrap());
        assert!(kept.is_dir() && !stale.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dropped_checkpoint_takes_its_runs_and_nothing_outside_the_sort_directory() {
        let dir = std::env::temp_dir().join(format!("addr-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (sort, outside) = (dir.join("ethswarm-sort"), dir.join("slice-1-2-3-4"));
        let runs = sort.join("slice-16-8-77-0");
        std::fs::create_dir_all(&runs).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(runs.join("run-0"), [0u8; 45]).unwrap();
        let file = dir.join(CHECKPOINT_FILE);
        std::fs::write(&file, b"{}").unwrap();
        drop_checkpoint(&file, "slice-16-8-77-0", &sort).unwrap();
        assert!(!file.exists() && !runs.exists());
        // A name that leaves the sort directory removes the file only.
        std::fs::write(&file, b"{}").unwrap();
        drop_checkpoint(&file, "../slice-1-2-3-4", &sort).unwrap();
        assert!(!file.exists() && outside.is_dir());
        // No file and no directory: nothing to do.
        drop_checkpoint(&file, "slice-16-8-77-0", &sort).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slice_checkpoint_round_trips() {
        let dir = std::env::temp_dir().join(format!("addr-checkpoint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(SliceCheckpoint::load(&dir).unwrap(), None);
        let cp = SliceCheckpoint {
            version: CHECKPOINT_VERSION,
            slice: (16, 8),
            next_block: 33_708_000,
            first_parent: B256::with_last_byte(1),
            last_hash: B256::with_last_byte(2),
            last_timestamp: 1_700_000_000,
            dir: "slice-16-8-77-0".into(),
            runs: vec![("run-0".into(), 4500), ("run-1".into(), 90)],
        };
        let path = dir.join(CHECKPOINT_FILE);
        cp.save(&path).unwrap();
        assert_eq!(SliceCheckpoint::load(&dir).unwrap(), Some(cp.clone()));
        // Another format's runs are not taken.
        SliceCheckpoint {
            version: CHECKPOINT_VERSION + 1,
            ..cp
        }
        .save(&path)
        .unwrap();
        assert_eq!(SliceCheckpoint::load(&dir).unwrap(), None);
        remove_checkpoint(&path).unwrap();
        remove_checkpoint(&path).unwrap();
        // A damaged file is no checkpoint, not an error.
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(SliceCheckpoint::load(&dir).unwrap(), None);
        remove_checkpoint(&path).unwrap();
        // A file that cannot be read stops the run: its runs are not thrown away.
        std::fs::create_dir(&path).unwrap();
        assert!(SliceCheckpoint::load(&dir).is_err());
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(SliceCheckpoint::load(&dir).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_sort_directory_is_locked_and_only_our_leftovers_go() {
        let dir = std::env::temp_dir().join(format!("addr-sort-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("slice-3-7-123-0")).unwrap();
        std::fs::create_dir_all(dir.join("slice-mine")).unwrap();
        std::fs::write(dir.join("slice-1-2-3-4.txt"), "a file").unwrap();
        let lock = prepare_sort_dir(&dir, None).unwrap();
        assert!(
            !dir.join("slice-3-7-123-0").exists(),
            "a stopped run's slice"
        );
        assert!(dir.join("slice-mine").exists() && dir.join("slice-1-2-3-4.txt").exists());
        assert!(prepare_sort_dir(&dir, None).is_err(), "a second importer");
        drop(lock);
        assert!(prepare_sort_dir(&dir, None).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unit_work_defers_from_the_given_level() {
        assert_eq!(unit_work(13, 2), UnitWork::Build((0, 12)));
        assert_eq!(unit_work(14, 2), UnitWork::Build((1, 6)));
        assert_eq!(
            unit_work(16, 2),
            UnitWork::Defer {
                level0: (0, 15),
                merge: (4, 0)
            }
        );
        // Deferring a merge that is already listed lists it once.
        let mut sched = Schedule::default();
        sched.defer((4, 0));
        sched.defer((4, 0));
        assert_eq!(sched.next_head_pending(), vec![(4, 0)]);
        // Level 0 is never deferred, whatever the threshold.
        assert_eq!(unit_work(3, 0), UnitWork::Build((0, 2)));
    }

    /// Simulates the importer: every head must only reference slices that are written, every
    /// pending list must encode, and every merge must eventually leave the heads. Also for an
    /// index that starts after genesis, whose backfill writes only the slices after its start.
    #[test]
    fn every_head_references_written_slices() {
        for (first_unit, defer_level, delay) in [0u64, 2, 5, 37]
            .into_iter()
            .flat_map(|f| [1u8, 2, 3, 5].map(move |d| (f, d)))
            .flat_map(|(f, d)| [0u64, 1, 2, 5, 17].map(move |x| (f, d, x)))
        {
            let n0 = first_unit + 3;
            let mut written: BTreeSet<SliceId> =
                resolve_after(first_unit, n0, &[]).into_iter().collect();
            let mut schedule = Schedule::default();
            // (finishes after unit, slice)
            let mut running: Vec<(u64, SliceId)> = Vec::new();
            for n in n0 + 1..=first_unit + 300 {
                running.retain(|(at, s)| {
                    if *at <= n {
                        written.insert(*s);
                        schedule.merge_done(*s);
                        false
                    } else {
                        true
                    }
                });
                match unit_work(n, defer_level) {
                    UnitWork::Build(s) => {
                        written.insert(s);
                    }
                    UnitWork::Defer { level0, merge } => {
                        written.insert(level0);
                        schedule.defer(merge);
                        // Bigger merges take longer.
                        running.push((n + delay * merge.0 as u64, merge));
                    }
                }
                let pending = schedule.next_head_pending();
                let head = HeadRecord {
                    first_unit,
                    units: n,
                    last_block_hash: B256::ZERO,
                    last_block_timestamp: 0,
                    pending: pending.clone(),
                };
                assert_eq!(HeadRecord::decode(&head.encode()).unwrap(), head);
                for s in resolve_after(first_unit, n, &pending) {
                    assert!(
                        written.contains(&s),
                        "start {first_unit}, defer {defer_level}, delay {delay}: head {n} \
                             reads {s:?}, not written (pending {pending:?})"
                    );
                }
            }
            // Once everything finished, the next head lists nothing.
            for (_, s) in running.drain(..) {
                schedule.merge_done(s);
            }
            assert!(schedule.next_head_pending().is_empty());
        }
    }

    #[test]
    fn state_roundtrip_and_pruning() {
        let dir = std::env::temp_dir().join(format!("addr-import-test-{}", std::process::id()));
        let mut s = State {
            chain_id: 1337,
            owner: Address::repeat_byte(1),
            roles: 0xdf,
            first_unit: 0,
            n0: 5,
            units: 9,
            schedule: Schedule {
                pending: vec![(1, 4)],
                built: vec![],
            },
            unit_hashes: BTreeMap::new(),
            prepared: Some(HeadRecord {
                first_unit: 0,
                units: 10,
                last_block_hash: B256::repeat_byte(2),
                last_block_timestamp: 1_800_000_000,
                pending: vec![(1, 4)],
            }),
            export_len: None,
            backfilling: false,
            backfill_progress: None,
            trace_source: None,
            batches: vec![B256::repeat_byte(3)],
        };
        s.save(&dir).unwrap();
        assert_eq!(State::load(&dir).unwrap(), Some(s.clone()));
        assert_eq!(s.head_index(), 4);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(State::load(&dir).unwrap(), None);

        // After 13 units (cover (3, 0), (2, 2), (0, 12)), only the cover's last units are
        // kept: 7, 11 and 12. Where the next slices start, they continue from these.
        s.schedule = Schedule::default();
        for u in 0..13 {
            s.unit_hashes.insert(u, B256::repeat_byte(u as u8));
        }
        s.prune(13);
        assert_eq!(
            s.unit_hashes.keys().copied().collect::<Vec<_>>(),
            vec![7, 11, 12]
        );
        // Every slice the importer builds next starts right after a kept unit.
        for n in 14..40 {
            let start = units(new_slice(n)).start;
            assert!(
                start == 0 || s.unit_hashes.contains_key(&(start - 1)),
                "unit {}: no hash for unit {}",
                n - 1,
                start - 1
            );
            s.unit_hashes.insert(n - 1, B256::ZERO);
            s.prune(n);
        }

        // A top-level merge still pending after its boundary keeps both of its ends.
        let top = 1u64 << L_MAX;
        let mut s2 = s.clone();
        s2.unit_hashes = (top - 2..2 * top + 100).map(|u| (u, B256::ZERO)).collect();
        s2.schedule.defer((L_MAX, 1)); // units top..2·top, due at unit 2·top − 1
        s2.prune(2 * top + 100);
        assert!(s2.unit_hash(top - 1).is_ok(), "the unit before the merge");
        assert!(s2.unit_hash(2 * top - 1).is_ok(), "the merge's last unit");
        assert!(s2.unit_hash(top - 2).is_err());

        // An index from unit 5: a slice that starts with the index continues nothing; every
        // other slice continues a kept unit.
        let mut s3 = State {
            first_unit: 5,
            schedule: Schedule::default(),
            unit_hashes: (5..13).map(|u| (u, B256::ZERO)).collect(),
            ..s.clone()
        };
        assert_eq!(s3.parent_of(5).unwrap(), None);
        s3.prune(13);
        for n in 14..80 {
            let start = held(new_slice(n), 5).start;
            assert!(s3.parent_of(start).is_ok(), "unit {}: no parent", n - 1);
            s3.unit_hashes.insert(n - 1, B256::ZERO);
            s3.prune(n);
        }
        // A pending merge the start falls into keeps its last unit, and nothing before it.
        s3.schedule.defer((7, 0)); // units 0..128, held from 5
        s3.unit_hashes = (4..130).map(|u| (u, B256::ZERO)).collect();
        s3.prune(130);
        assert!(s3.unit_hash(127).is_ok());
        assert!(s3.unit_hash(4).is_err());
    }

    #[test]
    fn backfill_progress_is_saved_and_an_older_state_has_none() {
        let dir = std::env::temp_dir().join(format!("addr-progress-test-{}", std::process::id()));
        let mut s = State {
            chain_id: 100,
            owner: Address::repeat_byte(1),
            roles: 0xff,
            first_unit: 0,
            n0: 773_817,
            units: 773_817,
            schedule: Schedule::default(),
            unit_hashes: BTreeMap::new(),
            prepared: None,
            export_len: Some(46_890_741_812),
            backfilling: true,
            backfill_progress: Some(BackfillProgress {
                slices: 10,
                last_slice: (16, 9),
                last_hash: B256::repeat_byte(4),
                last_timestamp: 1_700_000_000,
            }),
            trace_source: Some("index".into()),
            batches: vec![],
        };
        s.save(&dir).unwrap();
        assert_eq!(State::load(&dir).unwrap(), Some(s.clone()));

        // A state written before progress was recorded loads without it: that backfill
        // starts over, as it did then. Outside a backfill the field is not written.
        s.backfill_progress = None;
        s.save(&dir).unwrap();
        let json = std::fs::read_to_string(dir.join(STATE_FILE)).unwrap();
        assert!(!json.contains("backfill_progress"), "{json}");
        assert_eq!(State::load(&dir).unwrap(), Some(s));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_resumed_backfill_continues_only_after_a_slice_of_its_cover() {
        // The full Gnosis export: 773,817 units from genesis, level 16 at most.
        let slices = backfill_slices(773_817, 0, 16).unwrap();
        assert_eq!(&slices[..2], &[(16, 0), (16, 1)]);
        let at = |n: usize, last: SliceId, hash: B256, hashes: &[(u64, B256)]| {
            let p = BackfillProgress {
                slices: n,
                last_slice: last,
                last_hash: hash,
                last_timestamp: 0,
            };
            resume_at(&slices, &p, &hashes.iter().copied().collect())
        };
        let h = B256::repeat_byte(7);
        let end = |s: SliceId| units(s).end - 1;
        // The two ends: after the first slice, and after the last (only head 0 is left).
        assert_eq!(at(1, (16, 0), h, &[(end((16, 0)), h)]).unwrap(), 1);
        let last = *slices.last().unwrap();
        assert_eq!(
            at(slices.len(), last, h, &[(end(last), h)]).unwrap(),
            slices.len()
        );
        // Refused: nothing done, past the cover, another slice, a hash the units disagree on
        // or do not have.
        assert!(at(0, (16, 0), h, &[(end((16, 0)), h)]).is_err());
        assert!(at(slices.len() + 1, last, h, &[(end(last), h)]).is_err());
        assert!(at(2, (16, 0), h, &[(end((16, 0)), h)]).is_err());
        assert!(at(1, (16, 0), h, &[(end((16, 0)), B256::ZERO)]).is_err());
        assert!(at(1, (16, 0), h, &[]).is_err());
    }
}
