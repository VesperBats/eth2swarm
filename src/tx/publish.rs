//! Publishing tx1 block by block through a [`Sink`] (`docs/tx-index.md`, "Building and
//! publishing"): the follower's tx1 dataset.
//!
//! Every block's transactions go to an append-only entry log in the dataset's work
//! directory. When a unit of 64 blocks is complete, its slice is built from the log and
//! published (buckets and pages files, then the descriptor), and the head for it is returned
//! as a record to write ahead. A merge of a level at or above `defer_level` is deferred: the
//! unit's level-0 slice is published instead, the merge is listed as pending in the heads and
//! built from the log in the background, one at a time, as `addr-import` does, and not more
//! than [`MAX_PENDING_MERGES`] listed at a time. Merges never fetch blocks again.
//!
//! Work directory:
//! - `entries.bin`: 44-byte items `t ‖ block (u64) ‖ position (u32)`, in block order, from the
//!   index's first block on.
//! - `units.bin`: one 48-byte record per complete unit from the index's start: the log's
//!   length at the unit's end (u64), the hash of its last block, its timestamp (u64).
//! - `tx1.lock`: held while the index is open, one index per work directory.
//!
//! Sort runs go to `tx1-slice-*` directories in the sort directory, which `tx1-sort.lock`
//! holds for one index; runs a killed process left there are removed on open.
//!
//! The state ([`TxState`]) says how many units are complete; a resumed index truncates both
//! files to that and starts again at the next unit's first block, so a crash redoes at most
//! one unit. Merges still listed as pending are built again.

// The follower (M1's `crate::follow`) constructs the index; until it lands only the tests do.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use super::build::{Output, TxSliceBuilder};
use super::layout::{bucket_id, head_id, origin_id, slice_id};
use crate::addr::import::{MAX_PENDING_MERGES, Schedule, UnitWork, unit_work};
use crate::addr::layout::{HeadRecord, L_MAX, MAX_UNITS, UNIT_BLOCKS};
use crate::addr::slice::{SliceId, held, units};
use crate::addr::stamps::life_units;
use crate::sink::{Object, Sink, Writer};
use crate::sort::{CANCEL_EVERY, check};

const ENTRIES: &str = "entries.bin";
const UNITS: &str = "units.bin";
const LOCK: &str = "tx1.lock";
const SORT_LOCK: &str = "tx1-sort.lock";
const SORT_PREFIX: &str = "tx1-slice-";
const ITEM: usize = 44;
const UNIT_RECORD: usize = 48;

/// How the index is built.
#[derive(Debug, Clone)]
pub struct Options {
    pub chain_id: u64,
    /// Merges of this level and above are deferred (built in the background).
    pub defer_level: u8,
    /// Where sort runs go.
    pub sort_dir: PathBuf,
    /// Sort buffer per slice build.
    pub sort_buffer: usize,
}

/// The dataset's progress, saved in the follower's state file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxState {
    /// `S`: the first unit the index holds.
    pub first_unit: u64,
    /// Complete units logged and published, from `S` on: the head announces `S + done`.
    pub done: u64,
    /// Deferred merges.
    pub schedule: Schedule,
}

impl TxState {
    /// A new index from the unit of `from_block` (as addr1's in the follower: the window's
    /// datasets start at the same unit).
    pub fn new(from_block: u64) -> Self {
        Self {
            first_unit: from_block / UNIT_BLOCKS,
            done: 0,
            schedule: Schedule::default(),
        }
    }

    fn units(&self) -> u64 {
        self.first_unit + self.done
    }
}

/// One complete unit as `units.bin` records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UnitEnd {
    log_end: u64,
    hash: B256,
    timestamp: u64,
}

/// A write-ahead record: identifier and payload.
pub type Record = (B256, Vec<u8>);

/// The tx1 index the follower publishes.
pub struct TxIndex {
    opts: Options,
    dir: PathBuf,
    state: TxState,
    log: BufWriter<File>,
    units_file: File,
    /// Ends of the complete units, from `S` on.
    ends: Vec<UnitEnd>,
    /// The next block expected.
    next: u64,
    /// The hash of the block before it, once known: the next block's parent.
    last_hash: Option<B256>,
    /// Set by a failed [`TxIndex::block`]: what it had done of the block is not undone, so
    /// the index refuses every further block and must be opened again from the saved state.
    failed: bool,
    merges: MergeQueue,
    /// `tx1.lock` and `tx1-sort.lock`, held while the index is open.
    _locks: [File; 2],
}

impl TxIndex {
    /// Opens the index in work directory `dir` with its saved state (none for a new index
    /// from `from_block`).
    pub fn open(
        opts: Options,
        dir: &Path,
        saved: Option<TxState>,
        from_block: u64,
    ) -> Result<Self> {
        ensure!(opts.defer_level <= L_MAX, "defer level above {L_MAX}");
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let lock = lock_file(&dir.join(LOCK), "work directory")?;
        let sort_lock = prepare_sort_dir(&opts.sort_dir)?;
        // A unit of an earlier index here may have its head and origin on Swarm already: a
        // new index would publish them again as second versions of write-once SOCs.
        let units_path = dir.join(UNITS);
        ensure!(
            saved.is_some() || !std::fs::metadata(&units_path).is_ok_and(|m| m.len() > 0),
            "{} holds units of an earlier tx1 index: open it with its saved state, or start a \
             new index in another work directory",
            units_path.display()
        );
        let state = saved.unwrap_or_else(|| TxState::new(from_block));
        let open = |name: &str| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join(name))
                .with_context(|| format!("opening {}", dir.join(name).display()))
        };
        let (entries, mut units_file) = (open(ENTRIES)?, open(UNITS)?);
        // The files' directory entries are durable before a state that counts on them is saved.
        File::open(dir)
            .and_then(|d| d.sync_all())
            .with_context(|| format!("syncing {}", dir.display()))?;
        // Keep what the saved state covers; a unit after it is redone.
        let units_len = state.done * UNIT_RECORD as u64;
        ensure!(
            units_file.metadata()?.len() >= units_len,
            "{} holds fewer units than the state's {}",
            dir.join(UNITS).display(),
            state.done
        );
        units_file.set_len(units_len)?;
        let mut raw = Vec::new();
        units_file.seek(SeekFrom::Start(0))?;
        units_file.read_to_end(&mut raw)?;
        let ends: Vec<UnitEnd> = raw
            .chunks(UNIT_RECORD)
            .map(|r| UnitEnd {
                log_end: u64::from_be_bytes(r[..8].try_into().unwrap()),
                hash: B256::from_slice(&r[8..40]),
                timestamp: u64::from_be_bytes(r[40..48].try_into().unwrap()),
            })
            .collect();
        let log_len = ends.last().map_or(0, |e| e.log_end);
        ensure!(
            entries.metadata()?.len() >= log_len,
            "{} is shorter than its units say",
            dir.join(ENTRIES).display()
        );
        entries.set_len(log_len)?;
        let mut log = BufWriter::with_capacity(1 << 20, entries);
        log.seek(SeekFrom::End(0))?;
        units_file.seek(SeekFrom::End(0))?;
        let merges = MergeQueue::new(state.schedule.unbuilt());
        Ok(Self {
            next: state.units() * UNIT_BLOCKS,
            last_hash: ends.last().map(|e| e.hash),
            failed: false,
            opts,
            dir: dir.to_path_buf(),
            state,
            log,
            units_file,
            ends,
            merges,
            _locks: [lock, sort_lock],
        })
    }

    pub fn state(&self) -> &TxState {
        &self.state
    }

    /// The first block the index still needs.
    pub fn resume_from(&self) -> u64 {
        self.state.units() * UNIT_BLOCKS
    }

    /// Takes block `number` (its hash, its parent's, its timestamp, and its transaction hashes
    /// in body order), each block once and in order from [`TxIndex::resume_from`]; blocks
    /// before the index's first unit are ignored. On the last block of a unit, publishes the
    /// unit's slice and returns the head (and on the first head the origin) to write ahead.
    /// After an error the index takes no more blocks: open it again from the saved state.
    pub async fn block(
        &mut self,
        number: u64,
        hash: B256,
        parent_hash: B256,
        timestamp: u64,
        txs: &[B256],
        sink: &Sink,
    ) -> Result<Vec<Record>> {
        ensure!(
            !self.failed,
            "tx1 failed on an earlier block: open it again from the saved state"
        );
        if number < self.state.first_unit * UNIT_BLOCKS {
            return Ok(Vec::new());
        }
        self.failed = true;
        let records = self
            .take_block(number, hash, parent_hash, timestamp, txs, sink)
            .await?;
        self.failed = false;
        Ok(records)
    }

    async fn take_block(
        &mut self,
        number: u64,
        hash: B256,
        parent_hash: B256,
        timestamp: u64,
        txs: &[B256],
        sink: &Sink,
    ) -> Result<Vec<Record>> {
        ensure!(
            number == self.next,
            "tx1 expected block {}, got {number}",
            self.next
        );
        if let Some(last) = self.last_hash {
            ensure!(
                parent_hash == last,
                "block {number}: parent {parent_hash} is not block {}'s hash {last}",
                number - 1
            );
        }
        for (position, t) in txs.iter().enumerate() {
            let mut item = [0u8; ITEM];
            item[..32].copy_from_slice(t.as_slice());
            item[32..40].copy_from_slice(&number.to_be_bytes());
            item[40..44].copy_from_slice(&u32::try_from(position)?.to_be_bytes());
            self.log.write_all(&item)?;
        }
        self.next += 1;
        self.last_hash = Some(hash);
        // A merge that failed fails the run here, at the next block.
        self.merges.collect(&mut self.state.schedule, false).await?;
        self.kick(sink)?;
        if !self.next.is_multiple_of(UNIT_BLOCKS) {
            return Ok(Vec::new());
        }
        self.unit_complete(hash, timestamp, sink).await
    }

    async fn unit_complete(
        &mut self,
        hash: B256,
        timestamp: u64,
        sink: &Sink,
    ) -> Result<Vec<Record>> {
        let n = self.next / UNIT_BLOCKS;
        ensure!(n <= MAX_UNITS, "tx1 beyond {MAX_UNITS} units");
        // The log is durable before anything is published from it.
        self.log.flush()?;
        self.log.get_ref().sync_data()?;
        let end = UnitEnd {
            log_end: self.log.get_ref().metadata()?.len(),
            hash,
            timestamp,
        };
        let mut rec = Vec::with_capacity(UNIT_RECORD);
        rec.extend(end.log_end.to_be_bytes());
        rec.extend_from_slice(hash.as_slice());
        rec.extend(timestamp.to_be_bytes());
        self.units_file.write_all(&rec)?;
        self.units_file.sync_data()?;
        self.ends.push(end);

        let (now, deferred) = match unit_work(n, self.opts.defer_level) {
            UnitWork::Build(s) => (s, None),
            UnitWork::Defer { level0, merge } => (level0, Some(merge)),
        };
        self.publish(now, n, sink).await?;
        if let Some(merge) = deferred {
            // Backpressure: not more than MAX_PENDING_MERGES listed at a time (a head lists
            // at most 255), as addr-import.
            while self.merges.len() >= MAX_PENDING_MERGES {
                self.kick(sink)?;
                self.merges.collect(&mut self.state.schedule, true).await?;
            }
            self.state.schedule.defer(merge);
            self.merges.queue.push_back(merge);
        }
        self.merges.collect(&mut self.state.schedule, false).await?;
        self.kick(sink)?;
        self.state.done += 1;

        let head = HeadRecord {
            first_unit: self.state.first_unit,
            units: n,
            last_block_hash: hash,
            last_block_timestamp: timestamp,
            pending: self.state.schedule.next_head_pending(),
        };
        let payload = head.encode();
        let update = n - (self.state.first_unit + 1);
        let mut out = vec![(head_id(self.opts.chain_id, update), payload.clone())];
        if update == 0 {
            out.push((origin_id(self.opts.chain_id), payload));
        }
        Ok(out)
    }

    /// On a clean stop: waits for every queued merge and returns nothing (their removal from
    /// the pending list goes into the next head).
    pub async fn finish(&mut self, sink: &Sink) -> Result<()> {
        ensure!(
            !self.failed,
            "tx1 failed on an earlier block: open it again from the saved state"
        );
        loop {
            self.kick(sink)?;
            if self.merges.running.is_empty() {
                return Ok(());
            }
            self.merges.collect(&mut self.state.schedule, true).await?;
        }
    }

    /// Starts the next deferred merge if none is running and its units are logged.
    fn kick(&mut self, sink: &Sink) -> Result<()> {
        if !self.merges.running.is_empty() {
            return Ok(());
        }
        let logged = self.state.first_unit + self.ends.len() as u64;
        if let Some(slice) = self.merges.next(&self.state.schedule, logged) {
            let (job, sink) = (self.job(slice)?, sink.clone());
            // Its own end is the earliest head it is read from: the longest lifetime it needs.
            self.merges.running.spawn(async move {
                job.publish(units(slice).end, &sink).await?;
                Ok(slice)
            });
        }
        Ok(())
    }

    /// What building `slice` needs: the part of the log its units cover.
    fn job(&self, slice: SliceId) -> Result<Job> {
        let (level, index) = slice;
        let r = held(slice, self.state.first_unit);
        ensure!(
            !r.is_empty(),
            "slice ({level}, {index}) ends before the index starts"
        );
        let (from, to) = (
            r.start - self.state.first_unit,
            r.end - self.state.first_unit,
        );
        ensure!(
            to as usize <= self.ends.len(),
            "slice ({level}, {index}) ends after the logged units"
        );
        let start = if from == 0 {
            0
        } else {
            self.ends[from as usize - 1].log_end
        };
        Ok(Job {
            opts: self.opts.clone(),
            entries: self.dir.join(ENTRIES),
            first_unit: self.state.first_unit,
            slice,
            start,
            end: self.ends[to as usize - 1],
        })
    }

    async fn publish(&self, slice: SliceId, head_units: u64, sink: &Sink) -> Result<()> {
        self.job(slice)?.publish(head_units, sink).await
    }
}

/// Takes `path` as a lock file for as long as the returned file is open.
fn lock_file(path: &Path, what: &str) -> Result<File> {
    let f = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    f.try_lock().map_err(|_| {
        anyhow::anyhow!(
            "another tx1 index holds {} (one index per {what})",
            path.display()
        )
    })?;
    Ok(f)
}

/// Creates and locks the sort directory and removes the runs a killed index left there: only
/// what the builder makes, `tx1-slice-<level>-<index>-<pid>-<n>` directories.
fn prepare_sort_dir(dir: &Path) -> Result<File> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let lock = lock_file(&dir.join(SORT_LOCK), "sort directory")?;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let ours = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(SORT_PREFIX))
            .is_some_and(|rest| {
                let parts: Vec<&str> = rest.split('-').collect();
                parts.len() == 4 && parts.iter().all(|p| p.parse::<u64>().is_ok())
            });
        if ours && path.is_dir() && !path.is_symlink() {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(lock)
}

/// Building one slice from the log: what a background merge takes with it.
struct Job {
    opts: Options,
    entries: PathBuf,
    first_unit: u64,
    slice: SliceId,
    /// The log's length before the slice's first unit.
    start: u64,
    /// The slice's last unit.
    end: UnitEnd,
}

/// Sets a build's cancel flag when dropped: however publishing ends (an error, or the merge
/// task aborted with its queue), the build on the blocking thread stops at its next look.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Job {
    /// Builds `slice` from the log and publishes it: pages files and buckets, then the
    /// descriptor. `head_units` is the head it is first read from, for its lifetime.
    async fn publish(&self, head_units: u64, sink: &Sink) -> Result<()> {
        let slice = self.slice;
        let (level, index) = slice;
        let (start, end) = (self.start, self.end);
        let len = end.log_end - start;
        ensure!(
            len.is_multiple_of(ITEM as u64),
            "slice ({level}, {index}): {len} bytes of log are not whole entries"
        );
        let mut builder = TxSliceBuilder::new(
            slice,
            self.first_unit,
            &self.opts.sort_dir,
            self.opts.sort_buffer,
        )?;
        let cancel = builder.cancel_flag();
        let _cancel = CancelOnDrop(cancel.clone());
        let path = self.entries.clone();
        let chain_id = self.opts.chain_id;

        // Reading the log, sorting and building run on a blocking thread; files and buckets
        // come back through a channel and are signed and sent here as they come.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Output>(256);
        let build = tokio::task::spawn_blocking(move || {
            let mut f = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
            f.seek(SeekFrom::Start(start))?;
            let mut r = BufReader::with_capacity(1 << 20, f.take(len));
            let mut item = [0u8; ITEM];
            // Exactly the slice's entries: a log shorter than its units say is an error, not
            // a smaller slice (its records are written once).
            for n in 0..len / ITEM as u64 {
                if n.is_multiple_of(CANCEL_EVERY) {
                    check(&cancel)?;
                }
                r.read_exact(&mut item).with_context(|| {
                    format!("reading entry {n} of slice ({level}, {index}) from the log")
                })?;
                builder.push(
                    &B256::from_slice(&item[..32]),
                    u64::from_be_bytes(item[32..40].try_into().unwrap()),
                    u32::from_be_bytes(item[40..44].try_into().unwrap()),
                )?;
            }
            builder.finish(end.hash, None, &mut |out| {
                tx.blocking_send(out)
                    .map_err(|_| anyhow::anyhow!("publishing stopped"))
            })
        });
        // The batch is chosen at the first output, not before the read and the sort (hours,
        // for a large merge): its TTL is then as current as it can be, as addr-import's.
        let life = life_units(slice, head_units);
        let mut writer: Option<Writer> = None;
        while let Some(out) = rx.recv().await {
            if writer.is_none() {
                writer = Some(sink.writer(sink.stamp(life).await?));
            }
            let writer = writer.as_mut().expect("set above");
            writer
                .put(match out {
                    Output::File(reference, data) => Object::File { reference, data },
                    Output::Bucket(k, payload) => Object::Soc {
                        identifier: bucket_id(chain_id, level, index, k),
                        payload,
                    },
                })
                .await?;
        }
        let built = build.await.context("slice build panicked")??;
        let stamp = match writer {
            Some(writer) => {
                let stamp = writer.stamp();
                writer.finish().await?;
                stamp
            }
            None => sink.stamp(life).await?,
        };
        // The descriptor last: once it is there, the slice is complete.
        sink.put(
            Object::Soc {
                identifier: slice_id(chain_id, level, index),
                payload: built.record.encode(),
            },
            stamp,
        )
        .await
    }
}

/// Deferred merges, built one at a time in the order they were deferred.
struct MergeQueue {
    queue: VecDeque<SliceId>,
    running: JoinSet<Result<SliceId>>,
}

impl MergeQueue {
    fn new(queue: Vec<SliceId>) -> Self {
        Self {
            queue: queue.into(),
            running: JoinSet::new(),
        }
    }

    /// Merges listed as pending: queued or running.
    fn len(&self) -> usize {
        self.queue.len() + self.running.len()
    }

    /// Takes the next queued merge to build, if its units are logged; drops merges a finished
    /// one made obsolete.
    fn next(&mut self, schedule: &Schedule, logged: u64) -> Option<SliceId> {
        let unbuilt = schedule.unbuilt();
        while let Some(&slice) = self.queue.front() {
            if !unbuilt.contains(&slice) {
                self.queue.pop_front();
                continue;
            }
            if units(slice).end > logged {
                return None;
            }
            return self.queue.pop_front();
        }
        None
    }

    /// Records a finished merge. With `wait`, waits for the running one.
    async fn collect(&mut self, schedule: &mut Schedule, wait: bool) -> Result<()> {
        let done = if wait {
            self.running.join_next().await
        } else {
            self.running.try_join_next()
        };
        if let Some(done) = done {
            schedule.merge_done(done.context("merge task panicked")??);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use alloy::primitives::keccak256;
    use alloy::signers::local::PrivateKeySigner;

    use super::*;
    use crate::addr::export::{self, ExportLog, ExportMeta, Records};
    use crate::tx::build::build_slice;
    use crate::tx::layout::TxSliceRecord;
    use crate::tx::lookup::{find, slices};

    const CHAIN: u64 = 31337;

    fn block_hash(n: u64) -> B256 {
        keccak256(format!("block-{n}"))
    }

    fn txs_of(n: u64) -> Vec<B256> {
        (0..(n % 7) * 3)
            .map(|p| keccak256(format!("tx-{n}-{p}")))
            .collect()
    }

    fn opts(dir: &Path, defer_level: u8) -> Options {
        Options {
            chain_id: CHAIN,
            defer_level,
            sort_dir: dir.to_path_buf(),
            // Small: merges sort through runs on disk.
            sort_buffer: 44 * 50,
        }
    }

    fn sink(dir: &Path) -> Sink {
        let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
        let meta = ExportMeta::new(CHAIN, signer.address());
        Sink::dir(ExportLog::open(dir, &meta, None).unwrap(), signer)
    }

    /// Every SOC of the export by identifier, and the heads (SOCs of HEAD records) in order.
    fn read_export(dir: &Path, sink: &Sink) -> (HashMap<B256, Vec<u8>>, Vec<HeadRecord>) {
        let saved = sink.checkpoint().unwrap();
        sink.commit(&saved).unwrap();
        let crate::sink::Saved::Dir { export_len } = saved else {
            unreachable!()
        };
        let mut r = Records::open(dir, export::FORMAT, 0, export_len).unwrap();
        let (mut socs, mut heads) = (HashMap::new(), Vec::new());
        while let Some(rec) = r.next_record().unwrap() {
            if rec.kind == export::SOC || rec.kind == export::HEAD {
                let soc = crate::swarm::soc::parse(&rec.data).unwrap();
                if rec.kind == export::HEAD && soc.identifier != origin_id(CHAIN) {
                    heads.push(HeadRecord::decode(&soc.payload).unwrap());
                }
                // A SOC is write-once: readers see the first payload, so a repeat must be the
                // same bytes. Heads are left out: `feed` puts a rebuilt head where the follower
                // would put the saved one.
                if rec.kind == export::SOC
                    && let Some(first) = socs.get(&soc.identifier)
                {
                    assert_eq!(
                        first, &soc.payload,
                        "{} published twice with different bytes",
                        soc.identifier
                    );
                    continue;
                }
                socs.insert(soc.identifier, soc.payload);
            }
        }
        (socs, heads)
    }

    /// Feeds blocks `from..to` and publishes the records it returns, as the follower would.
    async fn feed(index: &mut TxIndex, sink: &Sink, blocks: std::ops::Range<u64>) {
        for n in blocks {
            for (id, payload) in index
                .block(
                    n,
                    block_hash(n),
                    block_hash(n.wrapping_sub(1)),
                    n * 12,
                    &txs_of(n),
                    sink,
                )
                .await
                .unwrap()
            {
                sink.put_record(id, payload).await.unwrap();
            }
        }
    }

    /// The last head's cover holds every transaction of the index, in slices equal to the
    /// ones built in memory.
    fn check_index(socs: &HashMap<B256, Vec<u8>>, head: &HeadRecord) {
        let s = head.first_unit;
        for slice in slices(head) {
            let (level, index) = slice;
            let desc = TxSliceRecord::decode(&socs[&slice_id(CHAIN, level, index)]).unwrap();
            let r = held(slice, s);
            let all: Vec<(B256, u64, u32)> = (r.start * UNIT_BLOCKS..r.end * UNIT_BLOCKS)
                .flat_map(|b| {
                    txs_of(b)
                        .into_iter()
                        .enumerate()
                        .map(move |(p, t)| (t, b, p as u32))
                })
                .collect();
            let want = build_slice(slice, s, &all, block_hash(r.end * UNIT_BLOCKS - 1)).unwrap();
            assert_eq!(desc, want.record, "slice {slice:?}");
            let buckets: Vec<Vec<u8>> = (0..desc.bucket_count)
                .map(|k| socs[&bucket_id(CHAIN, level, index, k)].clone())
                .collect();
            assert_eq!(buckets, want.buckets, "slice {slice:?}");
            for (t, b, p) in &all {
                assert!(
                    find(&desc, &buckets, &want.files, t)
                        .unwrap()
                        .contains(&(*b, *p))
                );
            }
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tx1-publish-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn publishes_units_merges_and_heads() {
        let root = tmp("run");
        let (work, out) = (root.join("work"), root.join("out"));
        std::fs::create_dir_all(&out).unwrap();
        let sink = sink(&out);
        // From block 330: the index starts at unit 5; defer merges from level 2.
        let mut index = TxIndex::open(opts(&root, 2), &work, None, 330).unwrap();
        assert_eq!(index.resume_from(), 320);
        feed(&mut index, &sink, 300..320 + 64 * 27).await;
        index.finish(&sink).await.unwrap();
        let (socs, heads) = read_export(&out, &sink);
        assert_eq!(heads.len(), 27);
        assert_eq!(heads[0].units, 6);
        assert_eq!(socs[&origin_id(CHAIN)], heads[0].encode());
        assert!(
            heads.iter().any(|h| !h.pending.is_empty()),
            "no merge was deferred"
        );
        for (i, h) in heads.iter().enumerate() {
            assert_eq!(h.first_unit, 5);
            assert_eq!(h.units, 6 + i as u64);
            assert_eq!(h.last_block_hash, block_hash(h.units * UNIT_BLOCKS - 1));
        }
        // Every merge is built by now: the cover without its pending list is complete.
        let last = HeadRecord {
            pending: vec![],
            ..heads.last().unwrap().clone()
        };
        check_index(&socs, &last);
        check_index(&socs, heads.last().unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_broken_chain_stops_the_index_until_it_is_opened_again() {
        let root = tmp("chain");
        let (work, out) = (root.join("work"), root.join("out"));
        std::fs::create_dir_all(&out).unwrap();
        let sink = sink(&out);
        let mut index = TxIndex::open(opts(&root, 3), &work, None, 0).unwrap();
        feed(&mut index, &sink, 0..64).await;
        let saved = index.state().clone();
        feed(&mut index, &sink, 64..70).await;
        // Block 70 from another fork.
        let err = index
            .block(70, block_hash(70), B256::repeat_byte(1), 0, &[], &sink)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("parent"), "{err}");
        let err = index
            .block(70, block_hash(70), block_hash(69), 0, &[], &sink)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("open it again"), "{err}");
        // A block fed twice is an error too, not skipped.
        drop(index);
        let mut index = TxIndex::open(opts(&root, 3), &work, Some(saved), 0).unwrap();
        feed(&mut index, &sink, 64..70).await;
        assert!(
            index
                .block(65, block_hash(65), block_hash(64), 0, &[], &sink)
                .await
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_index_per_work_and_sort_directory() {
        let root = tmp("lock");
        let index = TxIndex::open(opts(&root, 3), &root.join("work"), None, 0).unwrap();
        let err = TxIndex::open(opts(&root, 3), &root.join("work"), None, 0)
            .err()
            .unwrap();
        assert!(err.to_string().contains("work directory"), "{err}");
        let err = TxIndex::open(opts(&root, 3), &root.join("work2"), None, 0)
            .err()
            .unwrap();
        assert!(err.to_string().contains("sort directory"), "{err}");
        drop(index);
        // Runs a killed index left are removed; anything else stays.
        let (stale, other) = (root.join("tx1-slice-3-1-999-0"), root.join("tx1-slice-x"));
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let _index = TxIndex::open(opts(&root, 3), &root.join("work"), None, 0).unwrap();
        assert!(!stale.exists() && other.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_index_refuses_units_of_an_earlier_one() {
        let root = tmp("earlier");
        let (work, out) = (root.join("work"), root.join("out"));
        std::fs::create_dir_all(&out).unwrap();
        let sink = sink(&out);
        let mut index = TxIndex::open(opts(&root, 3), &work, None, 0).unwrap();
        // An unfinished first unit published nothing: a new index may start over.
        feed(&mut index, &sink, 0..30).await;
        drop(index);
        let mut index = TxIndex::open(opts(&root, 3), &work, None, 0).unwrap();
        feed(&mut index, &sink, 0..64).await;
        drop(index);
        let err = TxIndex::open(opts(&root, 3), &work, None, 0).err().unwrap();
        assert!(err.to_string().contains("earlier tx1 index"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_log_shorter_than_its_units_publishes_nothing() {
        let root = tmp("short");
        let (work, out) = (root.join("work"), root.join("out"));
        std::fs::create_dir_all(&out).unwrap();
        let sink = sink(&out);
        let mut index = TxIndex::open(opts(&root, 3), &work, None, 0).unwrap();
        feed(&mut index, &sink, 0..64).await;
        let job = index.job((0, 0)).unwrap();
        // Cut the log under the slice's last entries.
        let log = work.join(ENTRIES);
        let len = std::fs::metadata(&log).unwrap().len();
        assert!(len > ITEM as u64);
        let export_len = |s: &Sink| match s.checkpoint().unwrap() {
            crate::sink::Saved::Dir { export_len } => export_len,
            other => panic!("{other:?}"),
        };
        let before = export_len(&sink);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&log)
            .unwrap()
            .set_len(len - ITEM as u64)
            .unwrap();
        let err = job.publish(1, &sink).await.unwrap_err();
        assert!(format!("{err:#}").contains("from the log"), "{err:#}");
        assert_eq!(export_len(&sink), before, "records were appended");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resumed_index_redoes_the_unit_and_publishes_the_same() {
        let root = tmp("resume");
        let (work, out) = (root.join("work"), root.join("out"));
        std::fs::create_dir_all(&out).unwrap();
        let sink = sink(&out);
        let mut index = TxIndex::open(opts(&root, 3), &work, None, 0).unwrap();
        feed(&mut index, &sink, 0..64 * 8).await;
        let saved = index.state().clone();
        // Unit 9 published, half a unit more, then a crash before unit 9's state was saved:
        // the resumed index puts unit 9's buckets and descriptor again, which must be the same.
        feed(&mut index, &sink, 64 * 8..64 * 9 + 30).await;
        drop(index);
        let mut index = TxIndex::open(opts(&root, 3), &work, Some(saved), 0).unwrap();
        assert_eq!(index.resume_from(), 64 * 8);
        feed(&mut index, &sink, 64 * 8..64 * 20).await;
        index.finish(&sink).await.unwrap();
        let (socs, heads) = read_export(&out, &sink);
        // Unit 9's head twice.
        assert_eq!(heads.len(), 21);
        assert_eq!(heads.last().unwrap().units, 20);
        let last = HeadRecord {
            pending: vec![],
            ..heads.last().unwrap().clone()
        };
        check_index(&socs, &last);
        let _ = std::fs::remove_dir_all(&root);
    }
}
