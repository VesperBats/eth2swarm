//! The follower's working copy of the account trie (docs/state1-versions.md, *The
//! follower, as built*): every bucket's accounts and every reference from depth 1 to 6, as of one
//! block. Each block's account changes are applied to it, the touched references are
//! recomputed up to the root, and the root must be the header's state root before anything
//! of the block is published.
//!
//! The copy itself lies behind two tables ([`Buckets`], [`Refs`]): on disk for a chain
//! ([`super::disk`]), in memory over a synthetic base for the tests. The blocks above the
//! last one written to the tables are kept as [`BlockDiff`]s, each with the accounts and
//! references before and after it, so a reorganization drops them and a slice over any
//! recent range finds the state at its start.

use alloy::primitives::{B256, U256};
use anyhow::{Result, ensure};
use ethswarm_verify::state1::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use ethswarm_verify::state1::build::{Entry, group_ref, halves, stored};
use ethswarm_verify::state1::records::Cut;
use std::collections::{BTreeMap, HashMap};

/// A bucket's accounts, sorted by key: every one, below the cut too.
pub trait Buckets {
    fn get(&self, b: u32) -> Result<Vec<Entry>>;
}

/// The references at depths 1 to 6 (`depth`, the position: the key's first `depth`
/// nibbles). The mainnet cut only.
pub trait Refs {
    fn get(&self, depth: u8, pos: u32) -> Result<B256>;
}

/// What one block changed, and the state before it, for every bucket and reference it
/// touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDiff {
    pub number: u64,
    pub hash: B256,
    pub parent: B256,
    pub state_root: B256,
    /// Per changed bucket: its accounts before and after the block.
    pub buckets: BTreeMap<u32, (Vec<Entry>, Vec<Entry>)>,
    /// Per changed reference at depths 1 to 6: before and after.
    pub refs: BTreeMap<(u8, u32), (B256, B256)>,
}

impl BlockDiff {
    /// The bytes of a diff kept on disk: the header fields, each bucket's prefix and its
    /// two lists, each reference's depth, position and two values, then the keccak256 of
    /// everything before.
    pub fn encode(&self) -> Result<Vec<u8>> {
        use super::disk::encode_bucket;
        let mut b = Vec::new();
        b.extend(self.number.to_be_bytes());
        for h in [self.hash, self.parent, self.state_root] {
            b.extend(h.as_slice());
        }
        b.extend((self.buckets.len() as u32).to_be_bytes());
        for (p, (before, after)) in &self.buckets {
            b.extend(p.to_be_bytes());
            for l in [before, after] {
                let e = encode_bucket(l)?;
                b.extend((e.len() as u32).to_be_bytes());
                b.extend(e);
            }
        }
        b.extend((self.refs.len() as u32).to_be_bytes());
        for ((d, p), (before, after)) in &self.refs {
            b.push(*d);
            b.extend(p.to_be_bytes());
            b.extend(before.as_slice());
            b.extend(after.as_slice());
        }
        let sum = alloy::primitives::keccak256(&b);
        b.extend(sum.as_slice());
        Ok(b)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        ensure!(buf.len() >= 32, "a cut block diff");
        let (body, sum) = buf.split_at(buf.len() - 32);
        ensure!(
            alloy::primitives::keccak256(body).as_slice() == sum,
            "a block diff that does not match its checksum"
        );
        let mut r = body;
        let mut take = |n: usize| -> Result<&[u8]> {
            ensure!(r.len() >= n, "a cut block diff");
            let (h, t) = r.split_at(n);
            r = t;
            Ok(h)
        };
        let number = u64::from_be_bytes(take(8)?.try_into()?);
        let hash = B256::from_slice(take(32)?);
        let parent = B256::from_slice(take(32)?);
        let state_root = B256::from_slice(take(32)?);
        let mut buckets = BTreeMap::new();
        for _ in 0..u32::from_be_bytes(take(4)?.try_into()?) {
            let p = u32::from_be_bytes(take(4)?.try_into()?);
            let mut two = Vec::new();
            for _ in 0..2 {
                let len = u32::from_be_bytes(take(4)?.try_into()?) as usize;
                two.push(super::disk::decode_bucket(take(len)?)?);
            }
            let after = two.pop().unwrap();
            buckets.insert(p, (two.pop().unwrap(), after));
        }
        let mut refs = BTreeMap::new();
        for _ in 0..u32::from_be_bytes(take(4)?.try_into()?) {
            let d = take(1)?[0];
            let p = u32::from_be_bytes(take(4)?.try_into()?);
            let before = B256::from_slice(take(32)?);
            refs.insert((d, p), (before, B256::from_slice(take(32)?)));
        }
        ensure!(r.is_empty(), "trailing bytes in a block diff");
        Ok(Self {
            number,
            hash,
            parent,
            state_root,
            buckets,
            refs,
        })
    }
}

/// What a block did to an account: its new state, or the fields it changed (from a trace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// The account after the block; `None`: there is none. (The tests' sources give
    /// whole accounts.)
    #[cfg_attr(not(test), allow(dead_code))]
    Set(Option<Account>),
    Fields(Fields),
}

/// The fields a block changed, over the account before it (an empty one when there is
/// none, or when `wipe`: it was deleted first). An account left empty is removed (EIP-161).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fields {
    pub wipe: bool,
    pub nonce: Option<u64>,
    pub balance: Option<U256>,
    /// Added to the balance after the rest (withdrawals).
    pub add: U256,
    pub code_hash: Option<B256>,
    pub storage_root: Option<B256>,
}

/// The state at a block: the tables, then the diffs above them, oldest first.
pub struct View<'a> {
    pub cut: Cut,
    pub buckets: &'a dyn Buckets,
    pub refs: &'a dyn Refs,
    pub above: &'a [BlockDiff],
    /// Which of `above` hold what; without it each is asked, newest first.
    pub index: Option<&'a Index>,
}

/// Which of a run of block diffs changed each bucket and reference: their numbers, oldest
/// first. Hundreds of blocks wait above the copy while a merge runs ([`super::merging`]), and
/// a block looks up tens of thousands of references.
#[derive(Debug, Default)]
pub struct Index {
    buckets: HashMap<u32, Vec<u64>>,
    refs: HashMap<(u8, u32), Vec<u64>>,
}

/// Takes block `n`, the first (`oldest`) or the last of those under each of `keys`, away.
fn forget<K: std::hash::Hash + Eq>(
    m: &mut HashMap<K, Vec<u64>>,
    keys: impl Iterator<Item = K>,
    n: u64,
    oldest: bool,
) {
    for k in keys {
        let v = m.get_mut(&k).expect("an indexed key");
        let gone = if oldest { Some(v.remove(0)) } else { v.pop() };
        assert_eq!(gone, Some(n), "the index of the head's blocks");
        if v.is_empty() {
            m.remove(&k);
        }
    }
}

impl Index {
    /// `d` is the newest block now.
    pub fn push(&mut self, d: &BlockDiff) {
        for b in d.buckets.keys() {
            self.buckets.entry(*b).or_default().push(d.number);
        }
        for k in d.refs.keys() {
            self.refs.entry(*k).or_default().push(d.number);
        }
    }

    /// `d`, the oldest block (`oldest`) or the newest, is gone.
    pub fn remove(&mut self, d: &BlockDiff, oldest: bool) {
        let n = d.number;
        forget(&mut self.buckets, d.buckets.keys().copied(), n, oldest);
        forget(&mut self.refs, d.refs.keys().copied(), n, oldest);
    }
}

impl View<'_> {
    /// The newest diff above the tables that `held` finds something in; with the index, the
    /// one it names (`blocks`).
    fn newest<T>(
        &self,
        blocks: impl Fn(&Index) -> Option<&Vec<u64>>,
        held: impl Fn(&BlockDiff) -> Option<T>,
    ) -> Result<Option<T>> {
        let Some(index) = self.index else {
            return Ok(self.above.iter().rev().find_map(held));
        };
        let Some(n) = blocks(index).and_then(|v| v.last()) else {
            return Ok(None);
        };
        self.above
            .first()
            .and_then(|d| self.above.get(n.checked_sub(d.number)? as usize))
            .and_then(held)
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("state1: the index names block {n}, which lacks it"))
    }

    pub fn bucket(&self, b: u32) -> Result<Vec<Entry>> {
        let above = self.newest(
            |i| i.buckets.get(&b),
            |d| d.buckets.get(&b).map(|(_, after)| after.clone()),
        )?;
        match above {
            Some(after) => Ok(after),
            None => self.buckets.get(b),
        }
    }

    pub fn reference(&self, depth: u8, pos: u32) -> Result<B256> {
        let k = (depth, pos);
        let above = self.newest(|i| i.refs.get(&k), |d| d.refs.get(&k).map(|(_, a)| *a))?;
        match above {
            Some(after) => Ok(after),
            None => self.refs.get(depth, pos),
        }
    }

    /// The account under `key`.
    pub fn account(&self, key: &B256) -> Result<Option<Account>> {
        let b = match self.cut {
            Cut::Mainnet => u32::from_be_bytes(key[..4].try_into()?) >> 9,
            Cut::Flat => 0,
        };
        let entries = self.bucket(b)?;
        Ok(entries
            .binary_search_by(|(k, _)| k.cmp(key))
            .ok()
            .map(|i| entries[i].1.clone()))
    }

    /// Each edit as the account it leaves.
    pub fn resolve(&self, edits: &[(B256, Edit)]) -> Result<Vec<(B256, Option<Account>)>> {
        edits
            .iter()
            .map(|(k, e)| {
                Ok((
                    *k,
                    match e {
                        Edit::Set(a) => a.clone(),
                        Edit::Fields(f) => {
                            let before = if f.wipe { None } else { self.account(k)? };
                            let mut a = before.unwrap_or(Account {
                                nonce: 0,
                                balance: U256::ZERO,
                                storage_root: EMPTY_ROOT,
                                code_hash: EMPTY_CODE,
                            });
                            if let Some(n) = f.nonce {
                                a.nonce = n;
                            }
                            if let Some(b) = f.balance {
                                a.balance = b;
                            }
                            a.balance = a
                                .balance
                                .checked_add(f.add)
                                .ok_or_else(|| anyhow::anyhow!("state1: a balance overflows"))?;
                            if let Some(c) = f.code_hash {
                                a.code_hash = c;
                            }
                            if let Some(r) = f.storage_root {
                                a.storage_root = r;
                            }
                            let empty = a.nonce == 0
                                && a.balance.is_zero()
                                && a.code_hash == EMPTY_CODE
                                && a.storage_root == EMPTY_ROOT;
                            (!empty).then_some(a)
                        }
                    },
                ))
            })
            .collect()
    }

    /// The 256 depth-2 references: the crown of a version.
    pub fn crown(&self) -> Result<Vec<B256>> {
        (0..256).map(|p| self.reference(2, p)).collect()
    }

    /// Applies one block's account changes (`None`: removed) on top of this view, and
    /// returns its diff once the root it rebuilds is `state_root`.
    pub fn apply(
        &self,
        number: u64,
        hash: B256,
        parent: B256,
        state_root: B256,
        changes: &[(B256, Option<Account>)],
    ) -> Result<BlockDiff> {
        let mut by_bucket: BTreeMap<u32, Vec<(B256, Option<Account>)>> = BTreeMap::new();
        for (k, a) in changes {
            let b = match self.cut {
                Cut::Mainnet => u32::from_be_bytes(k[..4].try_into()?) >> 9,
                Cut::Flat => 0,
            };
            by_bucket.entry(b).or_default().push((*k, a.clone()));
        }
        let mut diff = BlockDiff {
            number,
            hash,
            parent,
            state_root,
            buckets: BTreeMap::new(),
            refs: BTreeMap::new(),
        };
        for (b, ch) in by_bucket {
            let before = self.bucket(b)?;
            let mut m: BTreeMap<B256, Account> = before.iter().cloned().collect();
            for (k, a) in ch {
                match a {
                    Some(a) => m.insert(k, a),
                    None => m.remove(&k),
                };
            }
            let after: Vec<Entry> = m.into_iter().collect();
            if after != before {
                diff.buckets.insert(b, (before, after));
            }
        }
        let root = match self.cut {
            Cut::Flat => {
                let accounts = match diff.buckets.get(&0) {
                    Some((_, after)) => after.clone(),
                    None => self.bucket(0)?,
                };
                match stored(&accounts, 0)? {
                    h if h == B256::ZERO => EMPTY_ROOT,
                    h => h,
                }
            }
            Cut::Mainnet => self.upward(&mut diff)?,
        };
        ensure!(
            root == state_root,
            "state1: block {number} ({hash}) rebuilds state root {root}, not {state_root}"
        );
        Ok(diff)
    }

    /// The mainnet cut: the two depth-6 references of every changed bucket, then every
    /// group above them up to the root, into `diff.refs`. Returns the root.
    fn upward(&self, diff: &mut BlockDiff) -> Result<B256> {
        let mut changed: BTreeMap<(u8, u32), B256> = BTreeMap::new();
        for (b, (_, after)) in &diff.buckets {
            for (h, (_, half)) in halves(Cut::Mainnet, *b, after).into_iter().enumerate() {
                changed.insert((6, (b << 1) | h as u32), stored(half, 6)?);
            }
        }
        for depth in (1..=5u8).rev() {
            let parents: Vec<u32> = changed
                .keys()
                .filter(|(d, _)| *d == depth + 1)
                .map(|(_, p)| p >> 4)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            for p in parents {
                let mut group = [B256::ZERO; 16];
                for (i, g) in group.iter_mut().enumerate() {
                    let pos = (p << 4) | i as u32;
                    *g = match changed.get(&(depth + 1, pos)) {
                        Some(h) => *h,
                        None => self.reference(depth + 1, pos)?,
                    };
                }
                changed.insert((depth, p), group_ref(&group)?);
            }
        }
        let mut top = [B256::ZERO; 16];
        for (i, t) in top.iter_mut().enumerate() {
            *t = match changed.get(&(1, i as u32)) {
                Some(h) => *h,
                None => self.reference(1, i as u32)?,
            };
        }
        for (k, after) in changed {
            let before = self.reference(k.0, k.1)?;
            if before != after {
                diff.refs.insert(k, (before, after));
            }
        }
        Ok(match group_ref(&top)? {
            h if h == B256::ZERO => EMPTY_ROOT,
            h => h,
        })
    }
}

/// The state at the view's block, as tables.
impl Buckets for View<'_> {
    fn get(&self, b: u32) -> Result<Vec<Entry>> {
        self.bucket(b)
    }
}

impl Refs for View<'_> {
    fn get(&self, depth: u8, pos: u32) -> Result<B256> {
        self.reference(depth, pos)
    }
}

/// The changes of a range of blocks, oldest diff first: per bucket its accounts before the
/// range and after it, per reference at depths 3 to 6 its value before and after, leaving
/// out what came back to where it was.
pub fn range_changes(
    diffs: &[&BlockDiff],
) -> (
    Vec<ethswarm_verify::state1::slice::BucketChange>,
    Vec<ethswarm_verify::state1::slice::HashChange>,
) {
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
    let buckets = buckets
        .into_iter()
        .filter(|(_, (s, e))| s != e)
        .map(
            |(prefix, (s, e))| ethswarm_verify::state1::slice::BucketChange {
                prefix,
                start: s.clone(),
                end: e.clone(),
            },
        )
        .collect();
    let hashes = refs
        .into_iter()
        .filter(|((d, _), (s, e))| (3..=6).contains(d) && s != e)
        .map(
            |((depth, pos), (_, e))| ethswarm_verify::state1::slice::HashChange {
                depth,
                parent: pos >> 4,
                nibble: (pos & 15) as u8,
                reference: e,
            },
        )
        .collect();
    (buckets, hashes)
}

/// The slices a cover may use, by `(level, last block)`: those whose records are stored.
pub type Stored = std::collections::BTreeSet<(u8, u64)>;

/// The cover of `(s, n]` from stored slices: from `s` up, the highest stored aligned slice
/// that fits, newest first in the result. `None` when some block has no stored slice.
pub fn cover(s: u64, n: u64, stored: &Stored) -> Option<Vec<(u8, u64)>> {
    let mut out = Vec::new();
    let mut at = s;
    while at < n {
        let mut best = None;
        for level in 0..=ethswarm_verify::state1::versions::MAX_LEVEL {
            let len = 1u64 << level;
            if !at.is_multiple_of(len) || at + len > n {
                break;
            }
            if stored.contains(&(level, at + len)) {
                best = Some(level);
            }
        }
        let level = best?;
        at += 1 << level;
        out.push((level, at));
    }
    out.reverse();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cover_takes_the_largest_stored_slices() {
        let stored: Stored = [
            (0, 97),
            (0, 98),
            (1, 98),
            (0, 99),
            (0, 100),
            (2, 100),
            (0, 101),
        ]
        .into_iter()
        .collect();
        assert_eq!(cover(96, 101, &stored), Some(vec![(0, 101), (2, 100)]));
        // A merge not stored yet: its halves.
        let mut pending = stored.clone();
        pending.remove(&(2, 100));
        assert_eq!(
            cover(96, 101, &pending),
            Some(vec![(0, 101), (0, 100), (0, 99), (1, 98)])
        );
        assert_eq!(cover(96, 96, &stored), Some(vec![]));
        assert_eq!(cover(96, 102, &stored), None);
    }
}
