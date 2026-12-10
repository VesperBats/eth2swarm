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
use crate::addr::io::write_atomic;
use alloy::primitives::{B256, keccak256};
use anyhow::{Context, Result, ensure};
use ethswarm_verify::state1::account::Account;
use ethswarm_verify::state1::build::Entry;
use ethswarm_verify::state1::slice::{BucketChange, HashChange};
use std::collections::BTreeMap;
use std::path::Path;

const END: u32 = u32::MAX;

/// A slice's start state, read whole into memory: a few GB for a level-18 slice, which the
/// follower's host holds.
pub struct Sidecar {
    bytes: Vec<u8>,
    /// Where the references begin.
    refs_at: usize,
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

impl Sidecar {
    pub fn write<'a>(
        path: &Path,
        buckets: impl IntoIterator<Item = (u32, &'a [Entry])>,
        refs: impl IntoIterator<Item = ((u8, u32), B256)>,
    ) -> Result<()> {
        let mut buf = Vec::new();
        let mut last = None;
        for (p, accounts) in buckets {
            ensure!(
                last.is_none_or(|l| l < p) && p != END,
                "sidecar buckets out of order"
            );
            last = Some(p);
            let enc = encode_bucket(accounts)?;
            buf.extend(p.to_be_bytes());
            buf.extend((enc.len() as u32).to_be_bytes());
            buf.extend(enc);
        }
        buf.extend(END.to_be_bytes());
        let mut last = None;
        for ((d, pos), h) in refs {
            ensure!(
                last.is_none_or(|l| l < (d, pos)),
                "sidecar references out of order"
            );
            last = Some((d, pos));
            buf.push(d);
            buf.extend(pos.to_be_bytes());
            buf.extend(h.as_slice());
        }
        let sum = keccak256(&buf);
        buf.extend(sum.as_slice());
        write_atomic(path, &buf)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let mut bytes =
            std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        ensure!(bytes.len() >= 36, "{} is cut", path.display());
        let body = bytes.len() - 32;
        ensure!(
            keccak256(&bytes[..body]).as_slice() == &bytes[body..],
            "{} does not match its checksum",
            path.display()
        );
        bytes.truncate(body);
        let mut at = 0;
        loop {
            ensure!(bytes.len() >= at + 4, "{} is cut", path.display());
            let p = u32::from_be_bytes(bytes[at..at + 4].try_into()?);
            if p == END {
                at += 4;
                break;
            }
            ensure!(bytes.len() >= at + 8, "{} is cut", path.display());
            let len = u32::from_be_bytes(bytes[at + 4..at + 8].try_into()?) as usize;
            at += 8 + len;
        }
        ensure!(
            at <= bytes.len() && (bytes.len() - at).is_multiple_of(37),
            "{} is cut",
            path.display()
        );
        Ok(Self { bytes, refs_at: at })
    }

    /// The buckets, in ascending prefix.
    pub fn buckets(&self) -> impl Iterator<Item = Result<(u32, Vec<Entry>)>> + '_ {
        let mut at = 0;
        std::iter::from_fn(move || {
            let p = u32::from_be_bytes(self.bytes[at..at + 4].try_into().ok()?);
            if p == END {
                return None;
            }
            let len = u32::from_be_bytes(self.bytes[at + 4..at + 8].try_into().ok()?) as usize;
            let b = decode_bucket(&self.bytes[at + 8..at + 8 + len]).map(|v| (p, v));
            at += 8 + len;
            Some(b)
        })
    }

    /// The references, in ascending (depth, position).
    pub fn refs(&self) -> impl Iterator<Item = ((u8, u32), B256)> + '_ {
        self.bytes[self.refs_at..].chunks(37).map(|c| {
            (
                (c[0], u32::from_be_bytes(c[1..5].try_into().unwrap())),
                B256::from_slice(&c[5..]),
            )
        })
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
            .map(|(p, (s, _))| (*p, &s[..])),
        refs.into_iter()
            .filter(|((d, _), (s, e))| (3..=6).contains(d) && s != e)
            .map(|(k, (s, _))| (k, s)),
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
    union(older.refs().map(Ok), newer.refs().map(Ok)).filter_map(move |r| {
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
    let buckets: Vec<(u32, Vec<Entry>)> = merged_buckets(older, newer, end_buckets)
        .map(|r| r.map(|c| (c.prefix, c.start)))
        .collect::<Result<_>>()?;
    let refs: Vec<((u8, u32), B256)> = merged_refs(older, newer, end_refs)
        .map(|r| r.map(|(k, s, _)| (k, s)))
        .collect::<Result<_>>()?;
    Sidecar::write(path, buckets.iter().map(|(p, v)| (*p, &v[..])), refs)
}
