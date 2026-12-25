//! `ethswarm state1-follow`: the follower ([`super::follow`]) over our own nodes
//! ([`super::rpc_source`]), writing through a sink: a Bee node, or an export directory
//! (`--out`). It runs until stopped; a stop anywhere resumes from the working directory.

use super::disk::Disk;
use super::follow::{Follower, Out};
use super::merging::Pace;
use super::rpc_source::RpcSource;
use super::storage_slices::StorageSlices;
use crate::sink::{Object, Saved, Sink};
use alloy::primitives::B256;
use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Records sent in one group.
const GROUP: usize = 256;

/// [`Out`] over a sink: records gathered into groups, each stored before [`Out::flush`]
/// returns.
pub struct SinkOut {
    rt: tokio::runtime::Handle,
    sink: Sink,
    buf: Vec<Object>,
    /// Where an export's committed length is kept, for [`crate::addr::export::ExportLog::open`]
    /// on a resume.
    export_len: std::path::PathBuf,
    pub sent: u64,
}

impl SinkOut {
    pub fn new(rt: tokio::runtime::Handle, sink: Sink, work: &Path) -> Self {
        Self {
            rt,
            sink,
            buf: vec![],
            export_len: work.join("export.len"),
            sent: 0,
        }
    }
}

impl SinkOut {
    fn push(&mut self, object: Object) -> Result<()> {
        self.buf.push(object);
        if self.buf.len() >= GROUP {
            self.flush()?;
        }
        Ok(())
    }

    /// The sink's save: an export's length kept, then what is stored released to its
    /// reader; on a Bee node every batch stamped so far (postage.md, rule 3).
    fn save(&self) -> Result<()> {
        let path = &self.export_len;
        self.sink.save(|saved| match saved {
            Saved::Dir { export_len } => {
                crate::addr::io::write_atomic(path, export_len.to_string().as_bytes())
            }
            Saved::Bee { batches } => {
                let p = path.with_file_name("batches.json");
                // Only a missing file starts empty: the batches recorded are never lost.
                let mut all: Vec<B256> = match std::fs::read(&p) {
                    Ok(b) => serde_json::from_slice(&b)
                        .map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
                    Err(e) => return Err(e.into()),
                };
                crate::addr::stamps::record_batches(&mut all, batches);
                crate::addr::io::write_atomic(&p, &serde_json::to_vec(&all)?)
            }
        })
    }
}

impl Out for SinkOut {
    fn put(&mut self, id: B256, record: Vec<u8>) -> Result<()> {
        self.push(Object::Soc {
            identifier: id,
            payload: record,
        })
    }

    fn put_chunk(&mut self, address: B256, wire: Vec<u8>) -> Result<()> {
        self.push(Object::Chunk { address, wire })
    }

    fn put_record(&mut self, id: B256, record: Vec<u8>) -> Result<()> {
        self.flush()?;
        let sink = self.sink.clone();
        self.rt
            .block_on(async move { sink.put_record(id, record).await })?;
        self.sent += 1;
        self.save()
    }

    fn flush(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let records = std::mem::take(&mut self.buf);
        let n = records.len() as u64;
        let sink = self.sink.clone();
        self.rt.block_on(async move {
            let mut w = sink.writer(sink.stamp(None).await?);
            for object in records {
                w.put(object).await?;
            }
            w.finish().await
        })?;
        self.save()?;
        self.sent += n;
        Ok(())
    }
}

/// The format changes a start asks for. Each is kept in the directories, for good.
pub struct Switches {
    /// [`Follower::pack_codes`]
    pub pack_codes: bool,
    /// [`Follower::take_cheapest_counts`]
    pub cheapest_counts: bool,
    /// [`Follower::reuse_held_nodes`]
    pub reuse_held_nodes: bool,
}

/// Follows until `stop` is set, polling the source every two seconds when it has nothing
/// new, after the `switches` asked for. A merge's records are sent at `merge_rate` a second
/// beside the head (0: as fast as they are made).
#[allow(clippy::too_many_arguments)]
pub fn run(
    dir: &Path,
    copy: Disk,
    storage: Option<StorageSlices>,
    mut src: RpcSource,
    out: &mut SinkOut,
    switches: Switches,
    merge_rate: u32,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let mut f = Follower::open(dir, copy, storage, out)?;
    f.pace = Pace::new(merge_rate);
    if switches.pack_codes {
        f.pack_codes()?;
    }
    if switches.cheapest_counts {
        f.take_cheapest_counts()?;
    }
    if switches.reuse_held_nodes {
        f.reuse_held_nodes()?;
    }
    let mut report = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if !f.step(&mut src, out)? {
            std::thread::sleep(Duration::from_secs(2));
        }
        if report.elapsed() >= Duration::from_secs(60) {
            let (tip, _) = f.tip();
            eprintln!(
                "state1 follow: head {tip}, finalized {}, {} records sent",
                f.copy.state.block, out.sent
            );
            if let Some((last, sent, took)) = f.merging() {
                eprintln!(
                    "state1 follow: merging the slices up to block {last} for {} s, {sent} of \
                     their records sent",
                    took.as_secs()
                );
            }
            report = Instant::now();
        }
    }
    out.flush()
}
