//! The start state of a stored slice, kept on disk beside it so that the slice above can be
//! merged from its two halves without the blocks they cover: for every bucket the slice
//! changed, its accounts before the slice's first block; for every reference at depths 3 to
//! 6 it changed, its value before. The state at the end of a merge is the working copy's,
//! which the follower holds at that block while it merges.
//!
//! A file is a sequence of buckets (`prefix` u32, a u32 length and the bucket as
//! [`super::disk::encode_bucket`] writes it) in ascending prefix, ended by the prefix
//! `0xffffffff`, then of references (depth u8, position u32, 32 bytes) in ascending
//! (depth, position), then the keccak256 of everything before. It is written to a temporary
//! name and renamed, so it is whole or absent.

use super::disk::encode_bucket;
use super::work::{BlockDiff, Buckets, Refs};
use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use ethswarm_verify::state1::account::Account;
use ethswarm_verify::state1::build::Entry;
use ethswarm_verify::state1::slice::{BucketChange, HashChange};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const END: u32 = u32::MAX;

/// Asked again and again by a long run: its error ends it.
pub type Check<'a> = &'a dyn Fn() -> Result<()>;

/// A stream of (depth, position) references.
type RefStream<'a> = Box<dyn Iterator<Item = Result<((u8, u32), B256)>> + 'a>;

/// A slice's start state on disk, read as a stream: a merge holds one bucket of each half
/// at a time, never a half (a level-18 sidecar is tens of GB).
pub struct Sidecar {
    path: PathBuf,
    /// Where the references begin, and where the checksum does.
    refs_at: u64,
    body: u64,
}

fn decode_bucket(buf: &[u8]) -> Result<Vec<Entry>> {
    ensure!(buf.len() >= 2, "a cut sidecar bucket");
    let count = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    let mut out = Vec::with_capacity(count);
    let mut at = 2;
    for _ in 0..count {
        ensure!(buf.len() >= at + 33, "a cut sidecar bucket");
        let k = B256::from_slice(&buf[at..at + 32]);
        let len = buf[at + 32] as usize;
        ensure!(buf.len() >= at + 33 + len, "a cut sidecar bucket");
        out.push((k, Account::from_slim(&buf[at + 33..at + 33 + len])?));
        at += 33 + len;
    }
    ensure!(at == buf.len(), "trailing bytes in a sidecar bucket");
    Ok(out)
}

/// A writer that hashes what it writes.
struct Hashing<W: Write> {
    w: W,
    h: alloy::primitives::Keccak256,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.w.write(buf)?;
        self.h.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.w.flush()
    }
}

fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

impl Sidecar {
    /// Writes a sidecar from streams, to a temporary name renamed when whole.
    pub fn write(
        path: &Path,
        buckets: impl IntoIterator<Item = Result<(u32, Vec<Entry>)>>,
        refs: impl IntoIterator<Item = Result<((u8, u32), B256)>>,
    ) -> Result<()> {
        let tmp = path.with_extension("tmp");
        let f = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        let mut w = Hashing {
            w: BufWriter::with_capacity(1 << 20, f),
            h: alloy::primitives::Keccak256::new(),
        };
        let mut last = None;
        for b in buckets {
            let (p, accounts) = b?;
            ensure!(
                last.is_none_or(|l| l < p) && p != END,
                "sidecar buckets out of order"
            );
            last = Some(p);
            let enc = encode_bucket(&accounts)?;
            w.write_all(&p.to_be_bytes())?;
            w.write_all(&(enc.len() as u32).to_be_bytes())?;
            w.write_all(&enc)?;
        }
        w.write_all(&END.to_be_bytes())?;
        let mut last = None;
        for r in refs {
            let ((d, pos), h) = r?;
            ensure!(
                last.is_none_or(|l| l < (d, pos)),
                "sidecar references out of order"
            );
            last = Some((d, pos));
            w.write_all(&[d])?;
            w.write_all(&pos.to_be_bytes())?;
            w.write_all(h.as_slice())?;
        }
        let Hashing { w: mut inner, h } = w;
        inner.write_all(h.finalize().as_slice())?;
        let f = inner.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()
            .with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            File::open(dir).and_then(|d| d.sync_all())?;
        }
        Ok(())
    }

    /// Opens a sidecar after one pass over it: its checksum and its layout. `check` is asked
    /// as it goes, and its error ends the pass (a large one takes a minute).
    pub fn open(path: &Path, check: Check) -> Result<Self> {
        let f = File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let len = f.metadata()?.len();
        ensure!(len >= 36, "{} is cut", path.display());
        let body = len - 32;
        let mut r = BufReader::with_capacity(1 << 20, f);
        let mut h = alloy::primitives::Keccak256::new();
        let mut at = 0u64;
        let mut refs_at = None;
        let mut buf = [0u8; 8];
        // The buckets' headers, to find the references; every byte into the checksum.
        while refs_at.is_none() {
            check()?;
            ensure!(body >= at + 4, "{} is cut", path.display());
            r.read_exact(&mut buf[..4])?;
            h.update(&buf[..4]);
            let p = u32::from_be_bytes(buf[..4].try_into()?);
            at += 4;
            if p == END {
                refs_at = Some(at);
                break;
            }
            ensure!(body >= at + 4, "{} is cut", path.display());
            r.read_exact(&mut buf[..4])?;
            h.update(&buf[..4]);
            let n = u32::from_be_bytes(buf[..4].try_into()?) as u64;
            at += 4;
            ensure!(body >= at + n, "{} is cut", path.display());
            let mut rest = (&mut r).take(n);
            let mut chunk = vec![0u8; 1 << 16];
            loop {
                let k = rest.read(&mut chunk)?;
                if k == 0 {
                    break;
                }
                h.update(&chunk[..k]);
            }
            at += n;
        }
        let refs_at = refs_at.expect("found");
        ensure!(
            (body - refs_at).is_multiple_of(37),
            "{} is cut",
            path.display()
        );
        let mut rest = (&mut r).take(body - refs_at);
        let mut chunk = vec![0u8; 1 << 16];
        loop {
            check()?;
            let k = rest.read(&mut chunk)?;
            if k == 0 {
                break;
            }
            h.update(&chunk[..k]);
        }
        let mut sum = [0u8; 32];
        r.read_exact(&mut sum)?;
        ensure!(
            h.finalize().as_slice() == sum,
            "{} does not match its checksum",
            path.display()
        );
        Ok(Self {
            path: path.to_path_buf(),
            refs_at,
            body,
        })
    }

    fn reader(&self, at: u64) -> Result<BufReader<File>> {
        let mut f =
            File::open(&self.path).with_context(|| format!("reading {}", self.path.display()))?;
        f.seek(SeekFrom::Start(at))?;
        Ok(BufReader::with_capacity(1 << 20, f))
    }

    /// The buckets, in ascending prefix, read from the file.
    pub fn buckets(&self) -> Box<dyn Iterator<Item = Result<(u32, Vec<Entry>)>> + '_> {
        let mut r = match self.reader(0) {
            Ok(r) => r,
            Err(e) => return Box::new(std::iter::once(Err(e))),
        };
        let mut done = false;
        Box::new(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let mut next = || -> Result<Option<(u32, Vec<Entry>)>> {
                let p = read_u32(&mut r)?;
                if p == END {
                    return Ok(None);
                }
                let n = read_u32(&mut r)? as usize;
                let mut b = vec![0u8; n];
                r.read_exact(&mut b)?;
                Ok(Some((p, decode_bucket(&b)?)))
            };
            match next() {
                Ok(Some(x)) => Some(Ok(x)),
                Ok(None) => {
                    done = true;
                    None
                }
                Err(e) => {
                    done = true;
                    Some(Err(e))
                }
            }
        }))
    }

    /// The references, in ascending (depth, position), read from the file.
    pub fn refs(&self) -> RefStream<'_> {
        let mut r = match self.reader(self.refs_at) {
            Ok(r) => r,
            Err(e) => return Box::new(std::iter::once(Err(e))),
        };
        let mut left = (self.body - self.refs_at) / 37;
        Box::new(std::iter::from_fn(move || {
            if left == 0 {
                return None;
            }
            left -= 1;
            let mut c = [0u8; 37];
            Some(r.read_exact(&mut c).map_err(Into::into).map(|()| {
                (
                    (c[0], u32::from_be_bytes(c[1..5].try_into().unwrap())),
                    B256::from_slice(&c[5..]),
                )
            }))
        }))
    }
}

/// The sidecar of a slice built from the diffs of its blocks (oldest first): the state
/// before the first change of each bucket and reference, where the slice changed it.
pub fn of_diffs(path: &Path, diffs: &[&BlockDiff]) -> Result<()> {
    let mut buckets: BTreeMap<u32, (&Vec<Entry>, &Vec<Entry>)> = BTreeMap::new();
    let mut refs: BTreeMap<(u8, u32), (B256, B256)> = BTreeMap::new();
    for d in diffs {
        for (b, (before, after)) in &d.buckets {
            buckets
                .entry(*b)
                .and_modify(|e| e.1 = after)
                .or_insert((before, after));
        }
        for (k, (before, after)) in &d.refs {
            refs.entry(*k)
                .and_modify(|e| e.1 = *after)
                .or_insert((*before, *after));
        }
    }
    Sidecar::write(
        path,
        buckets
            .iter()
            .filter(|(_, (s, e))| s != e)
            .map(|(p, (s, _))| Ok((*p, s.to_vec()))),
        refs.into_iter()
            .filter(|((d, _), (s, e))| (3..=6).contains(d) && s != e)
            .map(|(k, (s, _))| Ok((k, s))),
    )
}

/// Two sorted streams merged by key, the first's value kept where both have one.
fn union<K: Ord, V>(
    a: impl Iterator<Item = Result<(K, V)>>,
    b: impl Iterator<Item = Result<(K, V)>>,
) -> impl Iterator<Item = Result<(K, V)>> {
    let (mut a, mut b) = (a.peekable(), b.peekable());
    std::iter::from_fn(move || {
        let take_a = match (a.peek(), b.peek()) {
            (None, None) => return None,
            (Some(Err(_)), _) | (Some(Ok(_)), None) => true,
            (None, Some(_)) | (_, Some(Err(_))) => false,
            (Some(Ok((ka, _))), Some(Ok((kb, _)))) => {
                if ka == kb {
                    b.next();
                    true
                } else {
                    ka < kb
                }
            }
        };
        if take_a { a.next() } else { b.next() }
    })
}

/// The merge of two adjacent slices, `older` and `newer`, from their sidecars, ending at
/// the state `end` holds: each bucket either changed, its start from the older half where
/// it has one, and its end from `end`, leaving out the buckets that came back.
pub fn merged_buckets<'a>(
    older: &'a Sidecar,
    newer: &'a Sidecar,
    end: &'a dyn Buckets,
) -> impl Iterator<Item = Result<BucketChange>> + 'a {
    union(older.buckets(), newer.buckets()).filter_map(move |r| {
        let (prefix, start) = match r {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        match end.get(prefix) {
            Ok(e) if e == start => None,
            Ok(e) => Some(Ok(BucketChange {
                prefix,
                start,
                end: e,
            })),
            Err(e) => Some(Err(e)),
        }
    })
}

/// The merge's references: start from the older half where it has one, end from `end`.
fn merged_refs<'a>(
    older: &'a Sidecar,
    newer: &'a Sidecar,
    end: &'a dyn Refs,
) -> impl Iterator<Item = Result<((u8, u32), B256, B256)>> + 'a {
    union(older.refs(), newer.refs()).filter_map(move |r| {
        let ((d, p), start) = match r {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        match end.get(d, p) {
            Ok(e) if e == start => None,
            Ok(e) => Some(Ok(((d, p), start, e))),
            Err(e) => Some(Err(e)),
        }
    })
}

/// The merge's hash changes, for [`ethswarm_verify::state1::slice::build_streamed`].
pub fn merged_hashes(older: &Sidecar, newer: &Sidecar, end: &dyn Refs) -> Result<Vec<HashChange>> {
    merged_refs(older, newer, end)
        .map(|r| {
            r.map(|((depth, pos), _, e)| HashChange {
                depth,
                parent: pos >> 4,
                nibble: (pos & 15) as u8,
                reference: e,
            })
        })
        .collect()
}

/// Writes the merge's own sidecar, for the merge above it.
pub fn write_merged(
    path: &Path,
    older: &Sidecar,
    newer: &Sidecar,
    end_buckets: &dyn Buckets,
    end_refs: &dyn Refs,
) -> Result<()> {
    Sidecar::write(
        path,
        merged_buckets(older, newer, end_buckets).map(|r| r.map(|c| (c.prefix, c.start))),
        merged_refs(older, newer, end_refs).map(|r| r.map(|(k, s, _)| (k, s))),
    )
}
