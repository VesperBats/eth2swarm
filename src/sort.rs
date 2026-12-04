//! External sort of fixed-size items whose byte order is the order wanted: full buffers are
//! sorted and written to disk as runs, and the runs are merged when read. The same scheme as
//! the address index's slice builder (`addr::build`), for items of any size `N`.
//!
//! Memory: the buffer while items come in (allocated once, at its full size); once the runs
//! are written, one read buffer per run. Disk: `N` bytes per item, twice that during a merge
//! round (a group is written before its inputs are removed).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result, ensure};

/// Runs merged at once; more are merged in rounds.
const FAN_IN: usize = 128;

/// Items between two looks at the cancel flag.
pub const CANCEL_EVERY: u64 = 1 << 16;

/// Fails once `cancel` is set.
pub fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "the build was cancelled");
    Ok(())
}

/// A directory of its own for one sort's runs, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(parent: &Path, label: &str) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = parent.join(format!(
            "{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // `create_dir`, not `create_dir_all`: a path that is already there is not ours.
        std::fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Items of `N` bytes pushed in any order, read back in ascending byte order.
pub struct ExternalSort<const N: usize> {
    buf: Vec<[u8; N]>,
    cap: usize,
    label: String,
    tmp_parent: PathBuf,
    tmp: Option<TempDir>,
    runs: Vec<PathBuf>,
    /// Items pushed: what reading back must give.
    pushed: u64,
    cancel: Arc<AtomicBool>,
}

impl<const N: usize> ExternalSort<N> {
    /// A sort whose buffer holds about `buffer_bytes`; runs go to a directory named after
    /// `label` under `tmp_parent`, created only when the items do not fit one buffer.
    pub fn new(
        label: &str,
        tmp_parent: &Path,
        buffer_bytes: usize,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            buf: Vec::new(),
            cap: (buffer_bytes / N).max(1),
            label: label.to_string(),
            tmp_parent: tmp_parent.to_path_buf(),
            tmp: None,
            runs: Vec::new(),
            pushed: 0,
            cancel,
        }
    }

    pub fn push(&mut self, item: [u8; N]) -> Result<()> {
        if self.buf.capacity() == 0 {
            // Allocated once at its full size: growing by doubling would end near twice the
            // buffer, with the old allocation held during the copy.
            self.buf.reserve_exact(self.cap);
        }
        self.buf.push(item);
        self.pushed += 1;
        if self.buf.len() >= self.cap {
            self.spill_run()?;
        }
        Ok(())
    }

    /// Sorts the buffer and writes it to disk as a run.
    fn spill_run(&mut self) -> Result<()> {
        self.buf.sort_unstable();
        if self.tmp.is_none() {
            self.tmp = Some(TempDir::new(&self.tmp_parent, &self.label)?);
        }
        let dir = &self.tmp.as_ref().expect("created above").0;
        let path = dir.join(format!("run-{}", self.runs.len()));
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&path)?);
        for item in &self.buf {
            w.write_all(item)?;
        }
        w.flush()?;
        self.runs.push(path);
        self.buf.clear();
        Ok(())
    }

    /// The items in ascending order: from the buffer if they fit it, else merged from the
    /// runs (the buffer is given back first).
    pub fn finish(mut self) -> Result<Sorted<N>> {
        if self.runs.is_empty() {
            self.buf.sort_unstable();
            return Ok(Sorted {
                source: Source::Memory(std::mem::take(&mut self.buf).into_iter()),
                _tmp: None,
                left: self.pushed,
            });
        }
        if !self.buf.is_empty() {
            self.spill_run()?;
        }
        self.buf = Vec::new();
        let tmp = self.tmp.take().expect("runs were written");
        let merge = Merge::open(&tmp.0, std::mem::take(&mut self.runs), &self.cancel)?;
        Ok(Sorted {
            source: Source::Runs(merge),
            _tmp: Some(tmp),
            left: self.pushed,
        })
    }
}

/// The sorted items. Dropping it removes the runs.
pub struct Sorted<const N: usize> {
    source: Source<N>,
    _tmp: Option<TempDir>,
    /// Items still to come: reading back gives exactly what was pushed, or fails.
    left: u64,
}

impl<const N: usize> Sorted<N> {
    pub fn next_item(&mut self) -> Result<Option<[u8; N]>> {
        let item = match &mut self.source {
            Source::Memory(it) => it.next(),
            Source::Runs(m) => m.next_item()?,
        };
        match item {
            Some(_) => {
                ensure!(self.left > 0, "the sort gave more items than were pushed");
                self.left -= 1;
            }
            None => ensure!(
                self.left == 0,
                "the sort lost {} of the items pushed",
                self.left
            ),
        }
        Ok(item)
    }
}

enum Source<const N: usize> {
    Memory(std::vec::IntoIter<[u8; N]>),
    Runs(Merge<N>),
}

fn read_item<const N: usize>(r: &mut BufReader<File>) -> Result<Option<[u8; N]>> {
    let mut item = [0u8; N];
    match r.read_exact(&mut item) {
        Ok(()) => Ok(Some(item)),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A k-way merge of sorted runs.
struct Merge<const N: usize> {
    readers: Vec<BufReader<File>>,
    heap: BinaryHeap<Reverse<([u8; N], usize)>>,
    paths: Vec<PathBuf>,
}

impl<const N: usize> Merge<N> {
    /// Merges `runs`, first in rounds of [`FAN_IN`] into new runs in `dir` if there are more.
    fn open(dir: &Path, mut runs: Vec<PathBuf>, cancel: &AtomicBool) -> Result<Self> {
        let mut round = 0;
        while runs.len() > FAN_IN {
            let mut next = Vec::new();
            for (i, group) in runs.chunks(FAN_IN).enumerate() {
                let path = dir.join(format!("merge-{round}-{i}"));
                let mut m = Self::of(group)?;
                let mut w = BufWriter::with_capacity(1 << 20, File::create(&path)?);
                let mut n = 0u64;
                while let Some(item) = m.next_item()? {
                    w.write_all(&item)?;
                    n += 1;
                    if n.is_multiple_of(CANCEL_EVERY) {
                        check(cancel)?;
                    }
                }
                w.flush()?;
                m.remove()?;
                next.push(path);
            }
            runs = next;
            round += 1;
        }
        Self::of(&runs)
    }

    fn of(runs: &[PathBuf]) -> Result<Self> {
        let mut readers = Vec::with_capacity(runs.len());
        let mut heap = BinaryHeap::with_capacity(runs.len());
        for (i, path) in runs.iter().enumerate() {
            let f = File::open(path)?;
            // A run is whole items: one cut inside an item would read as a clean end.
            let len = f.metadata()?.len();
            ensure!(
                len.is_multiple_of(N as u64),
                "sort run {} of {len} bytes is not whole {N}-byte items",
                path.display()
            );
            let mut r = BufReader::with_capacity(1 << 16, f);
            if let Some(item) = read_item::<N>(&mut r)? {
                heap.push(Reverse((item, i)));
            }
            readers.push(r);
        }
        Ok(Self {
            readers,
            heap,
            paths: runs.to_vec(),
        })
    }

    /// Closes the runs and removes them.
    fn remove(self) -> Result<()> {
        drop(self.readers);
        for p in &self.paths {
            std::fs::remove_file(p).with_context(|| format!("removing {}", p.display()))?;
        }
        Ok(())
    }

    fn next_item(&mut self) -> Result<Option<[u8; N]>> {
        let Some(Reverse((item, i))) = self.heap.pop() else {
            return Ok(None);
        };
        if let Some(next) = read_item::<N>(&mut self.readers[i])? {
            self.heap.push(Reverse((next, i)));
        }
        Ok(Some(item))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted<const N: usize>(items: &[[u8; N]], buffer_bytes: usize) -> Vec<[u8; N]> {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut s =
            ExternalSort::<N>::new("sort-test", &std::env::temp_dir(), buffer_bytes, cancel);
        for i in items {
            s.push(*i).unwrap();
        }
        let mut out = Vec::new();
        let mut r = s.finish().unwrap();
        while let Some(i) = r.next_item().unwrap() {
            out.push(i);
        }
        out
    }

    #[test]
    fn runs_and_rounds_sort_like_memory() {
        // A pseudo-random sequence with repeats.
        let items: Vec<[u8; 3]> = (0u32..5000)
            .map(|i| {
                let x = i.wrapping_mul(2_654_435_761) >> 8;
                [(x >> 16) as u8, (x >> 8) as u8, (x % 7) as u8]
            })
            .collect();
        let mut want = items.clone();
        want.sort();
        assert_eq!(sorted(&items, 1 << 20), want, "one buffer");
        assert_eq!(sorted(&items, 30), want, "runs of 10, merged in rounds");
        assert!(sorted::<3>(&[], 30).is_empty());
    }
}
