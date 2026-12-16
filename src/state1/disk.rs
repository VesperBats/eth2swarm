//! The follower's working copy on disk ([`super::work`]): the state at its last finalized
//! block, in a directory.
//!
//! - `buckets.dat`: one 4,096-byte slot per bucket (2^23 in the mainnet cut, one in the
//!   flat cut), a sparse file: a u16 count, then each account as its key, a u8 length and
//!   its slim encoding. A bucket that does not fit its slot has the count `0xffff` and lives
//!   whole in `big/<prefix>`.
//! - `refs.dat`: the references at depths 1 to 6, depth by depth, 16^d of 32 bytes each
//!   (about 573 MB), all of it held in memory too. The flat cut has none.
//! - `work.json`: the block the copy holds and its state root.
//!
//! A block is written through `journal.bin` (every slot and reference it changes, then the
//! block): the journal is synced before the files change and removed after `work.json`
//! names the block, so a stop anywhere leaves either the block before (no journal, or a
//! journal of the next block, which a reopen applies again) or the block itself.

use super::work::{BlockDiff, Buckets, Refs};
use crate::addr::io::write_atomic;
use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::{Account, EMPTY_ROOT};
use ethswarm_verify::state1::build::Entry;
use ethswarm_verify::state1::build::{group_ref, halves, stored};
use ethswarm_verify::state1::records::Cut;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub const SLOT: usize = 4096;
const BIG: u16 = 0xffff;
const JOURNAL: &str = "journal.bin";

/// What the copy holds, in `work.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkState {
    pub chain: u64,
    pub mainnet_cut: bool,
    /// The base the copy started from.
    pub base_block: u64,
    pub block: u64,
    pub block_hash: B256,
    pub state_root: B256,
}

impl WorkState {
    pub fn cut(&self) -> Cut {
        if self.mainnet_cut {
            Cut::Mainnet
        } else {
            Cut::Flat
        }
    }
}

fn buckets_of(cut: Cut) -> u32 {
    match cut {
        Cut::Mainnet => 1 << 23,
        Cut::Flat => 1,
    }
}

/// The byte offset of depth `d`'s references in `refs.dat`.
fn depth_offset(d: u8) -> usize {
    (1..d).map(|j| 32usize << (4 * j)).sum()
}

const REFS_LEN: usize = 32 * (16 + 256 + 4096 + 65536 + 1048576 + 16777216);

/// A bucket as [`encode_bucket`] writes it, whole.
pub fn decode_bucket(buf: &[u8]) -> Result<Vec<Entry>> {
    ensure!(buf.len() >= 2, "a cut bucket");
    decode_entries(&buf[2..], u16::from_be_bytes([buf[0], buf[1]]) as usize)
}

pub fn encode_bucket(accounts: &[Entry]) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(SLOT);
    buf.extend(u16::try_from(accounts.len())?.to_be_bytes());
    for (k, a) in accounts {
        let slim = a.slim_rlp();
        buf.extend(k.as_slice());
        buf.push(u8::try_from(slim.len())?);
        buf.extend(slim);
    }
    Ok(buf)
}

pub(crate) fn decode_entries(buf: &[u8], count: usize) -> Result<Vec<Entry>> {
    let mut out = Vec::with_capacity(count);
    let mut at = 0;
    for _ in 0..count {
        ensure!(buf.len() >= at + 33, "a cut bucket");
        let k = B256::from_slice(&buf[at..at + 32]);
        let len = buf[at + 32] as usize;
        ensure!(buf.len() >= at + 33 + len, "a cut bucket");
        out.push((k, Account::from_slim(&buf[at + 33..at + 33 + len])?));
        at += 33 + len;
    }
    Ok(out)
}

pub struct Disk {
    dir: PathBuf,
    pub state: WorkState,
    slots: File,
    refs: Vec<u8>,
    refs_file: Option<File>,
    /// Tests: a stop between the journal and the files.
    #[cfg(test)]
    pub stop_after_journal: bool,
}

impl Disk {
    /// The working copy in `dir` for one `state1-follow` run, made from `dump` and `base`
    /// when given and `dir` holds none yet, held by `follow.lock` for as long as the lock
    /// lives: taken before the copy is opened, whose open replays a journal another run may
    /// still be writing. A `dir` that holds no copy, without `dump` and `base`, is refused
    /// before anything is created, unless another run holds the lock (one still building
    /// its copy, say): that is said instead.
    pub fn open_locked(
        dir: &Path,
        base: Option<&Path>,
        dump: Option<&Path>,
    ) -> Result<(crate::follow::StateLock, Self)> {
        if !dir.join("work.json").exists() && (base.is_none() || dump.is_none()) {
            // Another run may be building the copy: its lock says so.
            if dir.join("follow.lock").exists() {
                crate::follow::StateLock::acquire(dir)?;
            }
            bail!(
                "{} holds no working copy (pass --base and --dump to make one)",
                dir.display()
            );
        }
        let lock = crate::follow::StateLock::acquire(dir)?;
        let disk = match (base, dump) {
            (Some(base), Some(dump)) if !dir.join("work.json").exists() => {
                Self::init(dump, base, dir)?
            }
            _ => Self::open(dir)?,
        };
        Ok((lock, disk))
    }

    /// Creates an empty copy (every bucket empty, every reference zero) for `state`, which
    /// [`Disk::fill`] then fills from a base.
    pub fn create(dir: &Path, state: WorkState) -> Result<Self> {
        std::fs::create_dir_all(dir.join("big"))?;
        ensure!(
            !dir.join("work.json").exists(),
            "{} already holds a working copy",
            dir.display()
        );
        let cut = state.cut();
        let slots = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(dir.join("buckets.dat"))?;
        slots.set_len(buckets_of(cut) as u64 * SLOT as u64)?;
        let (refs, refs_file) = match cut {
            Cut::Mainnet => {
                let f = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(true)
                    .open(dir.join("refs.dat"))?;
                f.set_len(REFS_LEN as u64)?;
                (vec![0u8; REFS_LEN], Some(f))
            }
            Cut::Flat => (vec![], None),
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            state,
            slots,
            refs,
            refs_file,
            #[cfg(test)]
            stop_after_journal: false,
        })
    }

    /// Creates the copy of a done base build (`base`, which `dump` was built from) in `dir`:
    /// every account of the dump into its bucket, the depth-6 references from `tops.bin`
    /// and the levels above them, checked against the base's state root. A stop before the
    /// end leaves no `work.json`, and the next run starts over (it takes about as long as
    /// reading the dump once).
    pub fn init(dump: &Path, base: &Path, dir: &Path) -> Result<Self> {
        let built = super::base::load_done(base)?;
        let spec = built.spec;
        let mut disk = Self::create(
            dir,
            WorkState {
                chain: spec.chain,
                mainnet_cut: spec.mainnet_cut,
                base_block: spec.block,
                block: spec.block,
                block_hash: spec.block_hash,
                state_root: spec.state_root,
            },
        )?;
        let cut = disk.state.cut();
        // The mainnet cut: the base's depth-6 references, which every bucket's accounts
        // must rebuild, so the root check below covers the accounts, not only tops.bin.
        let tops = match cut {
            Cut::Mainnet => {
                let t = std::fs::read(base.join("tops.bin"))?;
                ensure!(
                    t.len() == REFS_LEN - depth_offset(6),
                    "tops.bin of {} has {} bytes",
                    base.display(),
                    t.len()
                );
                Some(t)
            }
            Cut::Flat => None,
        };
        let check = |b: u32, v: &[Entry]| -> Result<()> {
            if let Some(t) = &tops {
                for (h, (_, half)) in halves(Cut::Mainnet, b, v).into_iter().enumerate() {
                    let pos = ((b << 1) | h as u32) as usize;
                    ensure!(
                        stored(half, 6)?.as_slice() == &t[32 * pos..32 * pos + 32],
                        "bucket {b:#x} of the dump does not rebuild the base's reference"
                    );
                }
            }
            Ok(())
        };
        let mut current: Option<(u32, Vec<Entry>)> = None;
        let mut accounts = 0u64;
        for e in super::dump::DumpReader::open(dump, spec.state_root)? {
            let (k, a) = e?;
            let b = match cut {
                Cut::Mainnet => u32::from_be_bytes(k[..4].try_into()?) >> 9,
                Cut::Flat => 0,
            };
            match &mut current {
                Some((cb, v)) if *cb == b => {
                    ensure!(
                        v.last().is_none_or(|l| l.0 < k),
                        "dump keys out of order at {k}"
                    );
                    v.push((k, a));
                }
                _ => {
                    if let Some((cb, v)) = current.take() {
                        ensure!(cb < b, "dump keys out of order at {k}");
                        check(cb, &v)?;
                        disk.put_bucket(cb, &v)?;
                    }
                    current = Some((b, vec![(k, a)]));
                }
            }
            accounts += 1;
            if accounts.is_multiple_of(10_000_000) {
                eprintln!("state1 work: {accounts} accounts");
            }
        }
        ensure!(
            accounts == built.accounts,
            "the dump has {accounts} accounts, the base {}",
            built.accounts
        );
        if let Some((cb, v)) = current.take() {
            check(cb, &v)?;
            disk.put_bucket(cb, &v)?;
        }
        let root = match cut {
            Cut::Flat => {
                let b = ethswarm_verify::state1::build::bucket(
                    spec.chain,
                    spec.block,
                    Cut::Flat,
                    0,
                    &Buckets::get(&disk, 0)?,
                )?;
                ethswarm_verify::state1::build::ref_bytes(&b.tops[0])?
            }
            Cut::Mainnet => {
                let six = depth_offset(6);
                disk.refs[six..].copy_from_slice(tops.as_deref().expect("mainnet"));
                drop(tops);
                for d in (1..=5u8).rev() {
                    for p in 0..1u32 << (4 * d) {
                        let mut g = [B256::ZERO; 16];
                        for (i, r) in g.iter_mut().enumerate() {
                            *r = Refs::get(&disk, d + 1, (p << 4) | i as u32)?;
                        }
                        disk.set_ref(d, p, group_ref(&g)?);
                    }
                }
                let mut g = [B256::ZERO; 16];
                for (i, r) in g.iter_mut().enumerate() {
                    *r = Refs::get(&disk, 1, i as u32)?;
                }
                group_ref(&g)?
            }
        };
        let root = if root == B256::ZERO { EMPTY_ROOT } else { root };
        ensure!(
            root == spec.state_root,
            "the working copy rebuilds state root {root}, not {}",
            spec.state_root
        );
        disk.seal()?;
        Ok(disk)
    }

    /// Writes `work.json`: the copy is complete for `self.state`.
    pub fn seal(&mut self) -> Result<()> {
        self.slots.sync_all()?;
        if let Some(f) = &self.refs_file {
            f.write_all_at(&self.refs, 0)?;
            f.sync_all()?;
        }
        write_atomic(
            &self.dir.join("work.json"),
            &serde_json::to_vec_pretty(&self.state)?,
        )
    }

    /// Opens a copy, applying a journal a stop left behind.
    pub fn open(dir: &Path) -> Result<Self> {
        let state: WorkState = serde_json::from_slice(
            &std::fs::read(dir.join("work.json"))
                .with_context(|| format!("{} holds no working copy", dir.display()))?,
        )?;
        let slots = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("buckets.dat"))?;
        let (refs, refs_file) = match state.cut() {
            Cut::Mainnet => {
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(dir.join("refs.dat"))?;
                let mut refs = vec![0u8; REFS_LEN];
                f.read_exact_at(&mut refs, 0)?;
                (refs, Some(f))
            }
            Cut::Flat => (vec![], None),
        };
        let mut disk = Self {
            dir: dir.to_path_buf(),
            state,
            slots,
            refs,
            refs_file,
            #[cfg(test)]
            stop_after_journal: false,
        };
        disk.replay()?;
        Ok(disk)
    }

    fn big(&self, b: u32) -> PathBuf {
        self.dir.join("big").join(b.to_string())
    }

    /// The slot bytes and, for a bucket too large for it, the big file's, of `accounts`.
    fn slot_of(accounts: &[Entry]) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
        let enc = encode_bucket(accounts)?;
        if enc.len() <= SLOT {
            Ok((enc, None))
        } else {
            Ok((BIG.to_be_bytes().to_vec(), Some(enc)))
        }
    }

    /// Sets bucket `b` directly (filling a new copy; a block goes through [`Disk::commit`]).
    pub fn put_bucket(&mut self, b: u32, accounts: &[Entry]) -> Result<()> {
        let (slot, big) = Self::slot_of(accounts)?;
        if let Some(big) = big {
            write_atomic(&self.big(b), &big)?;
        }
        self.slots.write_all_at(&slot, b as u64 * SLOT as u64)?;
        Ok(())
    }

    pub fn set_ref(&mut self, depth: u8, pos: u32, h: B256) {
        let at = depth_offset(depth) + 32 * pos as usize;
        self.refs[at..at + 32].copy_from_slice(h.as_slice());
    }

    /// Writes one finalized block's diff, which must follow the block the copy holds.
    pub fn commit(&mut self, diff: &BlockDiff) -> Result<()> {
        ensure!(
            diff.number == self.state.block + 1 && diff.parent == self.state.block_hash,
            "state1: block {} does not follow block {} of the working copy",
            diff.number,
            self.state.block
        );
        // The journal: the next state, then each slot and each reference.
        let mut j = Vec::new();
        let next = WorkState {
            block: diff.number,
            block_hash: diff.hash,
            state_root: diff.state_root,
            ..self.state.clone()
        };
        let st = serde_json::to_vec(&next)?;
        j.extend((st.len() as u32).to_be_bytes());
        j.extend(st);
        j.extend((diff.buckets.len() as u32).to_be_bytes());
        for (b, (_, after)) in &diff.buckets {
            let enc = encode_bucket(after)?;
            j.extend(b.to_be_bytes());
            j.extend((enc.len() as u32).to_be_bytes());
            j.extend(enc);
        }
        j.extend((diff.refs.len() as u32).to_be_bytes());
        for ((d, p), (_, after)) in &diff.refs {
            j.push(*d);
            j.extend(p.to_be_bytes());
            j.extend(after.as_slice());
        }
        let sum = alloy::primitives::keccak256(&j);
        j.extend(sum.as_slice());
        write_atomic(&self.dir.join(JOURNAL), &j)?;
        #[cfg(test)]
        if self.stop_after_journal {
            return Ok(());
        }
        self.replay()
    }

    /// Applies `journal.bin` if there is one for the block after the copy's.
    fn replay(&mut self) -> Result<()> {
        let path = self.dir.join(JOURNAL);
        let mut j = Vec::new();
        match File::open(&path) {
            Ok(mut f) => f.read_to_end(&mut j)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        // write_atomic renames into place, so a journal is whole or absent.
        ensure!(j.len() >= 32, "a cut journal");
        let (body, sum) = j.split_at(j.len() - 32);
        ensure!(
            alloy::primitives::keccak256(body).as_slice() == sum,
            "a journal that does not match its checksum"
        );
        let mut r = body;
        let mut take = |n: usize| -> Result<&[u8]> {
            ensure!(r.len() >= n, "a cut journal");
            let (h, t) = r.split_at(n);
            r = t;
            Ok(h)
        };
        let u32_ = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap());
        let n = u32_(take(4)?) as usize;
        let next: WorkState = serde_json::from_slice(take(n)?)?;
        if next.block == self.state.block {
            std::fs::remove_file(&path)?;
            return Ok(());
        }
        ensure!(
            next.block == self.state.block + 1,
            "a journal of block {} for a copy at {}",
            next.block,
            self.state.block
        );
        let buckets = u32_(take(4)?);
        for _ in 0..buckets {
            let b = u32_(take(4)?);
            let len = u32_(take(4)?) as usize;
            let enc = take(len)?.to_vec();
            if enc.len() <= SLOT {
                self.slots.write_all_at(&enc, b as u64 * SLOT as u64)?;
                match std::fs::remove_file(self.big(b)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            } else {
                write_atomic(&self.big(b), &enc)?;
                self.slots
                    .write_all_at(&BIG.to_be_bytes(), b as u64 * SLOT as u64)?;
            }
        }
        let refs = u32_(take(4)?);
        let mut changed = Vec::new();
        for _ in 0..refs {
            let d = take(1)?[0];
            let p = u32_(take(4)?);
            let h = B256::from_slice(take(32)?);
            self.set_ref(d, p, h);
            changed.push(depth_offset(d) + 32 * p as usize);
        }
        self.slots.sync_all()?;
        if let Some(f) = &self.refs_file {
            for at in changed {
                f.write_all_at(&self.refs[at..at + 32], at as u64)?;
            }
            f.sync_all()?;
        }
        write_atomic(
            &self.dir.join("work.json"),
            &serde_json::to_vec_pretty(&next)?,
        )?;
        self.state = next;
        std::fs::remove_file(&path)?;
        Ok(())
    }
}

impl Buckets for Disk {
    fn get(&self, b: u32) -> Result<Vec<Entry>> {
        ensure!(b < buckets_of(self.state.cut()), "bucket {b}");
        let mut slot = vec![0u8; SLOT];
        self.slots
            .read_exact_at(&mut slot, b as u64 * SLOT as u64)?;
        let count = u16::from_be_bytes([slot[0], slot[1]]);
        if count == BIG {
            let enc = std::fs::read(self.big(b))
                .with_context(|| format!("the big bucket {b} is missing"))?;
            let n = u16::from_be_bytes([enc[0], enc[1]]) as usize;
            return decode_entries(&enc[2..], n);
        }
        decode_entries(&slot[2..], count as usize)
    }
}

impl Refs for Disk {
    fn get(&self, depth: u8, pos: u32) -> Result<B256> {
        if !(1..=6).contains(&depth) || pos as u64 >= 1u64 << (4 * depth) || self.refs.is_empty() {
            bail!("no reference at depth {depth}, position {pos}");
        }
        let at = depth_offset(depth) + 32 * pos as usize;
        Ok(B256::from_slice(&self.refs[at..at + 32]))
    }
}
