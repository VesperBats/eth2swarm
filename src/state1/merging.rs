//! The merges above the head levels, made beside the follower (issue 144): the account and
//! storage slices that end at the finalized block are built on a thread of their own, while
//! the follower goes on publishing the blocks above it.
//!
//! The state at the merge's last block is what the working copy and the storage database
//! hold, so both stay at that block until the merge is done: no block is finalized meanwhile,
//! and the head grows. The records come back over a short channel and the follower sends
//! them itself, so there is one writer, and no version names a slice before it is stored.
//! [`Pace`] keeps them from crowding out the head's records on their way to the node.
//!
//! A stop loses nothing but time: nothing on disk says a merge is done until the follower
//! has everything of it ([`super::follow`], *Resuming*), and the next start makes it again,
//! byte for byte.

use super::follow::{HEAD_LEVELS, WorkCopy, fits, read_at};
use super::sidecar::{self, Sidecar};
use super::storage::Store;
use super::storage_slices::StorageMerge;
use super::work::{Buckets, Refs};
use alloy::primitives::B256;
use anyhow::{Context, Result, anyhow, bail, ensure};
use ethswarm_verify::state1::build::Entry;
use ethswarm_verify::state1::slice::{self, Rules};
use ethswarm_verify::state1::versions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Records built ahead of the follower's sending them.
const AHEAD: usize = 1024;

pub(super) fn side_path(dir: &Path, level: u8, last: u64) -> PathBuf {
    dir.join("sidecars").join(format!("{level}-{last}"))
}

/// What a merge is made from.
pub(super) struct Job<C> {
    /// The follower's directory.
    pub dir: PathBuf,
    /// At the merge's last block, and not written while it runs.
    pub copy: Arc<C>,
    /// The highest level that ends at that block.
    pub top: u8,
    /// The rules of the account slice.
    pub rules: Rules,
    /// Whether the account side is still to be done.
    pub accounts: bool,
    /// The storage side, if it is still to be done, and its database at that block.
    pub storage: Option<(StorageMerge, Arc<Store>)>,
}

/// A merge that is done, its records all handed over.
pub(super) struct Merged {
    pub top: u8,
    /// The top slice's chunk counts, if the account side was to be done.
    pub accounts: Option<[u32; 5]>,
    /// The storage side, for [`super::storage_slices::StorageSlices::complete`].
    pub storage: Option<(StorageMerge, Option<u32>)>,
}

enum Msg {
    Record(B256, Vec<u8>),
    Done(Box<Result<Merged>>),
}

/// The state at the merge's end, refusing to go on once the follower stops.
struct End<'a, C> {
    copy: &'a C,
    stop: &'a AtomicBool,
}

fn check(stop: &AtomicBool) -> Result<()> {
    ensure!(!stop.load(Ordering::Relaxed), "the merge was stopped");
    Ok(())
}

impl<C: WorkCopy> Buckets for End<'_, C> {
    fn get(&self, b: u32) -> Result<Vec<Entry>> {
        check(self.stop)?;
        Buckets::get(self.copy, b)
    }
}

impl<C: WorkCopy> Refs for End<'_, C> {
    fn get(&self, depth: u8, pos: u32) -> Result<B256> {
        check(self.stop)?;
        Refs::get(self.copy, depth, pos)
    }
}

impl<C: WorkCopy> Job<C> {
    fn run(self, stop: &AtomicBool, tx: &SyncSender<Msg>) -> Result<Merged> {
        let mut sink = |id, rec| {
            tx.send(Msg::Record(id, rec))
                .map_err(|_| anyhow!("the merge was stopped"))
        };
        let accounts = match self.accounts {
            true => Some(self.accounts(stop, &mut sink)?),
            false => None,
        };
        let storage = match self.storage {
            Some((merge, store)) => {
                let m7 = merge.run(&store.view(&[]), &|| check(stop), &mut sink)?;
                Some((merge, m7))
            }
            None => None,
        };
        Ok(Merged {
            top: self.top,
            accounts,
            storage,
        })
    }

    /// The account slices of the levels above the head's, up to the top one: each merged
    /// from its halves' sidecars and the copy. Returns the top one's chunk counts.
    fn accounts(
        &self,
        stop: &AtomicBool,
        sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
    ) -> Result<[u32; 5]> {
        let (n, hash) = self.copy.block();
        let (chain, cut, s) = (self.copy.chain(), self.copy.cut(), self.copy.base());
        let end = End {
            copy: &*self.copy,
            stop,
        };
        let mut counts = None;
        for level in HEAD_LEVELS + 1..=self.top {
            let half = 1u64 << (level - 1);
            let older = Sidecar::open(&side_path(&self.dir, level - 1, n - half), &|| check(stop))?;
            let newer = Sidecar::open(&side_path(&self.dir, level - 1, n), &|| check(stop))?;
            // Only the highest level's slice is sent (a lower one lies inside it, and no
            // cover reaches it).
            if level == self.top {
                let hashes = sidecar::merged_hashes(&older, &newer, &end)?;
                counts = Some(slice::build_streamed(
                    chain,
                    cut,
                    level,
                    &hash,
                    self.rules,
                    &mut || Ok(Box::new(sidecar::merged_buckets(&older, &newer, &end))),
                    &hashes,
                    sink,
                )?);
            }
            // A level's sidecar is kept where a merge above reads it ([`read_at`]). The top
            // level has no merge above it, so no sidecar; nor has a top slice that would be
            // the newer half of a merge that does not fit at this block (and never will):
            // only an older half is read later, by the merge 2^level blocks on.
            if level < versions::MAX_LEVEL && fits(read_at(level, n), s, level + 1) {
                sidecar::write_merged(&side_path(&self.dir, level, n), &older, &newer, &end, &end)?;
            }
        }
        counts.context("a merge at the head levels")
    }
}

/// A merge under way. Dropped, it stops within a moment, and the drop waits for that: the
/// thread writes no file after it.
pub(super) struct Merging {
    /// The block it ends at.
    pub last: u64,
    /// Whether its account side is under way: the slices it replaces are then still named.
    pub accounts: bool,
    /// Records sent so far.
    pub sent: u64,
    pub started: Instant,
    rx: Option<Receiver<Msg>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Merging {
    pub fn start<C: WorkCopy>(job: Job<C>) -> Result<Self> {
        let (tx, rx) = sync_channel(AHEAD);
        let stop = Arc::new(AtomicBool::new(false));
        let (last, accounts, stopped) = (job.copy.block().0, job.accounts, stop.clone());
        let thread = std::thread::Builder::new()
            .name("state1-merge".into())
            .spawn(move || {
                // The job's hold on the copy and the database ends before the follower hears
                // that it is done.
                let done = job.run(&stopped, &tx);
                let _ = tx.send(Msg::Done(Box::new(done)));
            })
            .context("starting the merge's thread")?;
        Ok(Self {
            last,
            accounts,
            sent: 0,
            started: Instant::now(),
            rx: Some(rx),
            stop,
            thread: Some(thread),
        })
    }

    /// Hands the records that come before `until` to `put`, no faster than `pace` lets
    /// them if there is one, and returns the merge once it is done.
    pub fn pump(
        &mut self,
        until: Instant,
        mut pace: Option<&mut Pace>,
        put: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
    ) -> Result<Option<Merged>> {
        let rx = self.rx.as_ref().context("a merge that is over")?;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let wait = pace.as_mut().map_or(Duration::ZERO, |p| p.wait());
            if !wait.is_zero() {
                std::thread::sleep(wait.min(left));
                continue;
            }
            match rx.recv_timeout(left) {
                Ok(Msg::Record(id, rec)) => {
                    put(id, rec)?;
                    if let Some(p) = &mut pace {
                        p.sent();
                    }
                    self.sent += 1;
                }
                Ok(Msg::Done(merged)) => {
                    return merged
                        .with_context(|| format!("the merge at block {}", self.last))
                        .map(Some);
                }
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("the merge at block {} ended without a result", self.last)
                }
            }
        }
    }
}

impl Drop for Merging {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // A send that waits for room fails now.
        self.rx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// How fast a merge's records are sent: `rate` a second on average, and what a long head
/// step held back within the last [`Pace::BURST`] made up for.
pub struct Pace {
    rate: Option<f64>,
    credit: f64,
    at: Instant,
}

impl Pace {
    const BURST: f64 = 10.0;

    /// `rate` records a second; 0: as fast as they come.
    pub fn new(rate: u32) -> Self {
        Self {
            rate: (rate > 0).then_some(f64::from(rate)),
            credit: 0.0,
            at: Instant::now(),
        }
    }

    /// Lets no record through, for the tests: a merge that waits.
    #[cfg(test)]
    pub fn held() -> Self {
        Self {
            rate: Some(1e-6),
            ..Self::new(0)
        }
    }

    /// How long until the next record may be sent.
    fn wait(&mut self) -> Duration {
        let Some(rate) = self.rate else {
            return Duration::ZERO;
        };
        let now = Instant::now();
        let gained = now.duration_since(self.at).as_secs_f64() * rate;
        self.credit = (self.credit + gained).min(rate * Self::BURST);
        self.at = now;
        if self.credit >= 1.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((1.0 - self.credit) / rate)
        }
    }

    fn sent(&mut self) {
        self.credit -= 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pace_holds_its_rate_and_makes_up_for_a_pause_but_not_a_long_one() {
        let mut p = Pace::new(0);
        assert_eq!(p.wait(), Duration::ZERO);
        let mut p = Pace::new(100);
        let send_all = |p: &mut Pace| {
            let mut n = 0;
            while p.wait().is_zero() {
                p.sent();
                n += 1;
            }
            n
        };
        p.at = Instant::now();
        assert!(send_all(&mut p) <= 1);
        assert!(p.wait() <= Duration::from_millis(10));
        // Two seconds held back are made up for, an hour not beyond the burst.
        p.at = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
        assert!((200..=210).contains(&send_all(&mut p)));
        p.credit = 0.0;
        p.at = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        assert!((1000..=1010).contains(&send_all(&mut p)));
    }
}
