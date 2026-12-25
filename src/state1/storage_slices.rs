//! The storage side of the slices (docs/state1-storage.md, *Slices*), shared by the follower
//! ([`super::follow`]) and the backfill of the blocks before it: section 7 and the contract
//! sections of every aligned slice, from the blocks' storage diffs
//! ([`super::storage_diff`]) and the storage database at the slice's last block.
//!
//! It follows the account side's rules: slices of levels 0 to [`HEAD_LEVELS`] are built from
//! the blocks' diffs, those above merged from their halves when their last block is final.
//! A diff file is a slice's start state beside its end, so a merge needs no more than its
//! halves' files. Of the finalized blocks the last `2^HEAD_LEVELS` diffs are kept.
//!
//! In its directory: `diffs/<block>`, `sidecars/<level>-<last>`, and `slices.json`, the
//! finalized slices a cover may name with their section-7 chunk counts.

use super::follow::{HEAD_LEVELS, fits, read_at};
use super::merging::side_path;
use super::sidecar::Check;
use super::storage_backfill::in_cover;
use super::storage_diff::{self as sd, ContractDiff, DiffFile, StorageDiff, Stream};
use crate::addr::export::DirLock;
use crate::addr::io::write_atomic;
use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use ethswarm_verify::state1::records::Cut;
use ethswarm_verify::state1::sslice::{EndState, Entry, Form, SliceOf, contract_change, section7};
use ethswarm_verify::state1::storage::{
    Place, Section7Body, decode_section7_below, key_prefix, section7_below_record,
};
use ethswarm_verify::state1::trie::nibbles;
use ethswarm_verify::state1::versions::MAX_LEVEL;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// Where the records go.
pub type Sink<'a> = dyn FnMut(B256, Vec<u8>) -> Result<()> + 'a;

/// A stored slice: its last block's hash and its section 7's chunk count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Built {
    pub level: u8,
    pub last: u64,
    pub hash: B256,
    pub m7: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    chain: u64,
    /// The base block, `S`.
    base: u64,
    /// The final block whose slices are all stored, and its hash.
    merged: u64,
    hash: Option<B256>,
    /// The stored slices up to it that no stored slice above holds.
    slices: Vec<Built>,
}

pub struct StorageSlices {
    dir: PathBuf,
    state: State,
    /// The last finalized blocks' diffs, oldest first, at most `2^HEAD_LEVELS`.
    window: VecDeque<(u64, StorageDiff)>,
    _lock: DirLock,
}

/// The highest level whose slice ends at `n` after the base `s`.
pub(super) fn top_level(n: u64, s: u64) -> Option<u8> {
    (0..=MAX_LEVEL).take_while(|l| fits(n, s, *l)).last()
}

impl StorageSlices {
    /// Opens the directory for base block `base` of `chain`, new or resumed.
    pub fn open(dir: &Path, chain: u64, base: u64) -> Result<Self> {
        // The follower's working copy names its files alike.
        ensure!(
            !["follow.json", "work.json"]
                .iter()
                .any(|f| dir.join(f).exists()),
            "{} is a follower's working directory: the storage slices need their own",
            dir.display()
        );
        for d in ["diffs", "sidecars"] {
            std::fs::create_dir_all(dir.join(d))?;
        }
        let lock = DirLock::acquire(dir, "slices.lock", "state1-follow or backfill")?;
        let path = dir.join("slices.json");
        let state: State = match std::fs::read(&path) {
            Ok(b) => {
                serde_json::from_slice(&b).with_context(|| format!("reading {}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                chain,
                base,
                merged: base,
                hash: None,
                slices: vec![],
            },
            Err(e) => return Err(e.into()),
        };
        ensure!(
            (state.chain, state.base) == (chain, base),
            "{} is of chain {}, base block {}",
            path.display(),
            state.chain,
            state.base
        );
        let mut window = VecDeque::new();
        let low = state.merged.saturating_sub(1 << HEAD_LEVELS).max(base);
        for n in low + 1..=state.merged {
            window.push_back((n, sd::read(&dir.join("diffs").join(n.to_string()))?));
        }
        // A spool a stop left; none is written before this returns.
        for e in std::fs::read_dir(dir)?.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("entries")
                && name.ends_with(".tmp")
                && let Err(err) = std::fs::remove_file(e.path())
            {
                tracing::warn!(
                    "state1 storage: {} could not be removed: {err}",
                    e.path().display()
                );
            }
        }
        let s = Self {
            dir: dir.to_path_buf(),
            state,
            window,
            _lock: lock,
        };
        s.prune()?;
        Ok(s)
    }

    /// The final block whose slices are all stored, and its hash (none at the base).
    pub fn merged(&self) -> (u64, Option<B256>) {
        (self.state.merged, self.state.hash)
    }

    /// The section-7 chunk count of a stored finalized slice.
    pub fn m7(&self, level: u8, last: u64, hash: &B256) -> Option<u32> {
        self.state
            .slices
            .iter()
            .find(|b| (b.level, b.last, b.hash) == (level, last, *hash))
            .map(|b| b.m7)
    }

    /// The first slice in the cover of block `to`, among those up to [`Self::merged`], that
    /// is not stored, as (level, last block): a backfill to a later block leaves out those
    /// that its own cover does not name.
    pub fn missing(&self, to: u64) -> Option<(u8, u64)> {
        let s = self.state.base;
        let stored: std::collections::BTreeSet<_> = self
            .state
            .slices
            .iter()
            .map(|b| (b.level, b.last))
            .collect();
        (s + 1..=self.state.merged.min(to))
            .filter_map(|n| Some((top_level(n, s)?, n)))
            .find(|(level, n)| in_cover(*level, *n, s, to) && !stored.contains(&(*level, *n)))
    }

    fn diff_path(&self, n: u64) -> PathBuf {
        self.dir.join("diffs").join(n.to_string())
    }

    fn side_path(&self, level: u8, last: u64) -> PathBuf {
        side_path(&self.dir, level, last)
    }

    /// Keeps the diff of block `n`, about to be final: called before the storage database
    /// takes the block, whose start state is gone after it.
    pub fn keep(&self, n: u64, diff: &StorageDiff) -> Result<()> {
        sd::write(&self.diff_path(n), sd::stream(diff))
    }

    /// The diff kept for block `n`.
    pub fn kept(&self, n: u64) -> Result<StorageDiff> {
        sd::read(&self.diff_path(n))
    }

    /// The slice of `level` that ends at block `last` (`hash`), from its blocks' diffs: the
    /// finalized ones here, and `head`, the blocks above them, oldest first. `end` is the
    /// storage at `last`. Returns its section 7's chunk count.
    #[allow(clippy::too_many_arguments)]
    pub fn slice(
        &self,
        cut: Cut,
        level: u8,
        last: u64,
        hash: &B256,
        head: &[(u64, &StorageDiff)],
        end: &dyn EndState,
        sink: &mut Sink,
    ) -> Result<u32> {
        let first = last + 1 - (1 << level);
        let range: Vec<(u64, &StorageDiff)> = self
            .window
            .iter()
            .map(|(n, d)| (*n, d))
            .chain(head.iter().copied())
            .filter(|(n, _)| (first..=last).contains(n))
            .collect();
        ensure!(
            range.iter().map(|(n, _)| *n).eq(first..=last),
            "state1 storage: diffs missing among blocks {first} to {last}"
        );
        let diff = sd::union(range.into_iter().map(|(_, d)| d));
        let of = SliceOf {
            chain: self.state.chain,
            cut,
            level,
            hash,
        };
        build(&self.dir, of, sd::stream(&diff), end, sink)
    }

    /// Block `n` (`hash`) is final, its diff kept ([`Self::keep`]) and in the storage
    /// database, which `end` reads: the slices that end at it are merged, and stored
    /// (`flush` returns once every record is) where `emit` says so of the highest one. The
    /// follower stores all of those above the head levels; it stored the lower ones at the
    /// head (`lower`, their chunk count).
    #[allow(clippy::too_many_arguments)]
    pub fn finalize(
        &mut self,
        cut: Cut,
        n: u64,
        hash: B256,
        lower: Option<u32>,
        emit: impl Fn(u8) -> bool,
        end: &dyn EndState,
        sink: &mut Sink,
        flush: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let merge = self.begin(cut, n, hash, emit)?;
        let m7 = match merge.top {
            Some(level) if merge.emit && level <= HEAD_LEVELS && lower.is_none() => {
                Some(self.slice(cut, level, n, &hash, &[], end, sink)?)
            }
            Some(level) if level <= HEAD_LEVELS => lower,
            _ => merge.run(end, &|| Ok(()), sink)?,
        };
        flush()?;
        self.complete(&merge, m7)
    }

    /// The first part of [`Self::finalize`]: takes block `n`'s diff among the kept ones and
    /// returns the merge of the slices that end there, which needs no more of `self` than its
    /// files. Head slices can be built ([`Self::slice`]) while it runs; what it makes counts
    /// from [`Self::complete`] on, and after a stop before that it is made again.
    pub fn begin(
        &mut self,
        cut: Cut,
        n: u64,
        hash: B256,
        emit: impl Fn(u8) -> bool,
    ) -> Result<StorageMerge> {
        ensure!(
            n == self.state.merged + 1,
            "state1 storage: block {n} after block {}",
            self.state.merged
        );
        let s = self.state.base;
        self.window.push_back((n, self.kept(n)?));
        let low = n.saturating_sub(1 << HEAD_LEVELS);
        self.window.retain(|(b, _)| *b > low);
        let k0 = 1u64 << HEAD_LEVELS;
        if fits(n, s, HEAD_LEVELS) && fits(read_at(HEAD_LEVELS, n), s, HEAD_LEVELS + 1) {
            let diff = sd::union(
                self.window
                    .iter()
                    .filter(|(b, _)| *b > n - k0)
                    .map(|(_, d)| d),
            );
            sd::write(&self.side_path(HEAD_LEVELS, n), sd::stream(&diff))?;
        }
        let top = top_level(n, s);
        Ok(StorageMerge {
            dir: self.dir.clone(),
            chain: self.state.chain,
            cut,
            n,
            hash,
            top,
            emit: top.is_some_and(emit),
        })
    }

    /// The last part of [`Self::finalize`], once every record of `merge` is stored: its top
    /// slice, of `m7` section-7 chunks, takes the place of those it holds.
    pub fn complete(&mut self, merge: &StorageMerge, m7: Option<u32>) -> Result<()> {
        let (n, hash) = (merge.n, merge.hash);
        ensure!(
            n == self.state.merged + 1,
            "state1 storage: the merge at block {n} is done after block {}",
            self.state.merged
        );
        if let Some(level) = merge.top {
            // What this slice holds is no longer a cover's.
            let first = n - (1 << level);
            self.state.slices.retain(|b| b.last <= first);
            if let Some(m7) = m7 {
                self.state.slices.push(Built {
                    level,
                    last: n,
                    hash,
                    m7,
                });
            }
        }
        self.state.merged = n;
        self.state.hash = Some(hash);
        write_atomic(
            &self.dir.join("slices.json"),
            &serde_json::to_vec(&self.state)?,
        )?;
        // The block that left the window.
        if let Some(b) = n.checked_sub(1 << HEAD_LEVELS) {
            let _ = std::fs::remove_file(self.diff_path(b));
        }
        if merge.top.is_some_and(|t| t >= HEAD_LEVELS) {
            self.prune()?;
        }
        Ok(())
    }

    /// Removes the sidecars no merge after `merged` reads, and what a stop left half
    /// written: only clean-up, so a file that cannot go is logged.
    fn prune(&self) -> Result<()> {
        let (s, merged) = (self.state.base, self.state.merged);
        let dir = self.dir.join("sidecars");
        for e in std::fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))? {
            let Ok(e) = e else { continue };
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let stale = name.ends_with(".tmp")
                || name
                    .split_once('-')
                    .and_then(|(l, n)| Some((l.parse::<u8>().ok()?, n.parse::<u64>().ok()?)))
                    .is_some_and(|(level, last)| {
                        let at = read_at(level, last);
                        level >= MAX_LEVEL || at <= merged || !fits(at, s, level + 1)
                    });
            if stale && let Err(err) = std::fs::remove_file(e.path()) {
                tracing::warn!(
                    "state1 storage: {} could not be removed: {err}",
                    e.path().display()
                );
            }
        }
        Ok(())
    }
}

/// Writes one slice's contract sections and section 7. The entries of section 7, which is
/// written last and reads them twice, wait in a file of `dir`, one for each level: a merge may
/// run beside a slice of the head's.
fn build(
    dir: &Path,
    of: SliceOf,
    diffs: Stream,
    end: &dyn EndState,
    sink: &mut Sink,
) -> Result<u32> {
    let path = dir.join(format!("entries-{}.tmp", of.level));
    let mut spool = BufWriter::with_capacity(
        1 << 20,
        File::create(&path).with_context(|| format!("creating {}", path.display()))?,
    );
    for c in diffs {
        let (account, mut c): (B256, ContractDiff) = c?;
        // Removed in the slice, and created again with slots: a contract like any other.
        c.gone = c.gone && c.end == Form::Small && end.slots(&account, 0, 0)?.is_empty();
        if let Some(change) = contract_change(of, &c.delta(account), end, sink)? {
            let rec = spool_entry(&(account, change))?;
            spool.write_all(&u16::try_from(rec.len())?.to_be_bytes())?;
            spool.write_all(account.as_slice())?;
            spool.write_all(&rec)?;
        }
    }
    spool.into_inner().map_err(|e| e.into_error())?;
    let m = section7(of, &mut || read_spool(&path), sink)?;
    std::fs::remove_file(&path)?;
    Ok(m)
}

/// The merge of the storage sides of the slices that end at a final block
/// ([`StorageSlices::begin`]).
pub struct StorageMerge {
    dir: PathBuf,
    chain: u64,
    cut: Cut,
    n: u64,
    hash: B256,
    /// The highest level that ends there.
    top: Option<u8>,
    /// Whether that one is stored.
    emit: bool,
}

impl StorageMerge {
    /// Writes the sidecars of the levels above the head's, each from its halves', and then
    /// the top slice, whose section-7 chunk count it returns (none if it is not stored, or
    /// one of the head's levels). `end` is the storage at the merge's block; `check` is asked
    /// all along, and its error ends the merge.
    pub fn run(&self, end: &dyn EndState, check: Check, sink: &mut Sink) -> Result<Option<u32>> {
        let Some(top) = self.top.filter(|t| *t > HEAD_LEVELS) else {
            return Ok(None);
        };
        for level in HEAD_LEVELS + 1..=top {
            let half = 1u64 << (level - 1);
            let older = DiffFile::open(&side_path(&self.dir, level - 1, self.n - half), check)?;
            let newer = DiffFile::open(&side_path(&self.dir, level - 1, self.n), check)?;
            sd::write(
                &side_path(&self.dir, level, self.n),
                checked(sd::merged(older.contracts(), newer.contracts()), check),
            )?;
        }
        if !self.emit {
            return Ok(None);
        }
        let all = DiffFile::open(&side_path(&self.dir, top, self.n), check)?;
        let of = SliceOf {
            chain: self.chain,
            cut: self.cut,
            level: top,
            hash: &self.hash,
        };
        build(&self.dir, of, checked(all.contracts(), check), end, sink).map(Some)
    }
}

/// `diffs`, with `check` asked before each contract.
fn checked<'a>(diffs: Stream<'a>, check: Check<'a>) -> Stream<'a> {
    Box::new(diffs.map(move |c| check().and(c)))
}

/// Where a spooled entry says it lies: seven nibbles of its own account key.
fn spool_place(path: &[u8], prefix: u32) -> Place<'_> {
    Place::Below {
        cut: Cut::Mainnet,
        prefix,
        path,
    }
}

/// One section-7 entry's bytes in the spool: a section-7 record that holds it alone.
fn spool_entry(e: &Entry) -> Result<Vec<u8>> {
    let k = nibbles(&e.0);
    section7_below_record(
        &Section7Body::List(vec![e.clone()]),
        spool_place(&k[..7], key_prefix(&e.0, 23)?),
    )
}

fn read_spool<'a>(path: &Path) -> Result<Box<dyn Iterator<Item = Result<Entry>> + 'a>> {
    let f = File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut left = f.metadata()?.len();
    let mut r = BufReader::with_capacity(1 << 20, f);
    Ok(Box::new(std::iter::from_fn(move || {
        if left == 0 {
            return None;
        }
        let mut next = || -> Result<Entry> {
            let mut len = [0u8; 2];
            r.read_exact(&mut len)?;
            let mut account = [0u8; 32];
            r.read_exact(&mut account)?;
            let mut rec = vec![0u8; u16::from_be_bytes(len) as usize];
            r.read_exact(&mut rec)?;
            left -= 34 + rec.len() as u64;
            let account = B256::from(account);
            let k = nibbles(&account);
            match decode_section7_below(&rec, spool_place(&k[..7], key_prefix(&account, 23)?))? {
                Section7Body::List(mut l) if l.len() == 1 => Ok(l.pop().expect("one")),
                _ => anyhow::bail!("state1 storage: a spooled entry that is not one"),
            }
        };
        let e = next();
        if e.is_err() {
            left = 0;
        }
        Some(e)
    })))
}

/// The slices up to `n` as a map, for tests and reports.
impl StorageSlices {
    pub fn stored(&self) -> BTreeMap<(u8, u64), u32> {
        self.state
            .slices
            .iter()
            .map(|b| ((b.level, b.last), b.m7))
            .collect()
    }
}
