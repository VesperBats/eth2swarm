//! Measurements of the storage tries for docs/state1-storage.md (*Measurements*): slots per
//! contract, slot entry sizes, which contracts are small at a few thresholds `T`, the
//! companion records' fill, and a large contract's bucket bits `b` with the chunks its base
//! records take. Read-only, from a copy of the follower's storage database.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use alloy::primitives::B256;
use anyhow::Result;
use serde::Serialize;

use super::storage::{Contract, Store};

/// The thresholds `T` measured, in bytes of slot entries.
pub const THRESHOLDS: [u64; 3] = [512, 1024, 2048];
/// The entry bytes a large contract's bucket averages at most: two thirds of a record
/// (state1-storage.md, *Choosing `b`*).
const PER_BUCKET: u64 = 2722;
/// The deepest bucket bits.
const MAX_BITS: u32 = 28;
/// Slot entries a storage bucket record holds: 4,096 less the header, prefix, form and
/// count, and one byte more: a complete bucket group in a slice chunk carries a part byte
/// (`MAX_BUCKET_ENTRIES` of the record codecs, 4,083).
const BUCKET_ROOM: u64 = 4096 - 5 - 4 - 1 - 2 - 1;
/// A companion record's room for entries: 4,096 less the header, form and count.
const COMPANION_ROOM: u64 = 4096 - 5 - 1 - 2;
/// Account buckets (23-bit prefixes).
const ACCOUNT_BUCKETS: u64 = 1 << 23;

/// One slot entry's bytes: the key, a length and the value.
pub fn entry_len(value: &[u8]) -> u64 {
    32 + 1 + value.len() as u64
}

/// The bucket bits of a large contract whose slot entries take `bytes`, before the branch
/// check: the smallest at which a bucket averages at most [`PER_BUCKET`] bytes, never one
/// more than a multiple of 4 (a top of eight nodes does not fit a record).
pub fn bits_for(bytes: u64) -> u32 {
    let mut b = 0;
    while b < MAX_BITS && bytes > PER_BUCKET << b {
        b += 1;
    }
    if b % 4 == 1 { b + 1 } else { b }
}

fn nibble(k: &B256, i: usize) -> u8 {
    let byte = k[i / 2];
    if i.is_multiple_of(2) {
        byte >> 4
    } else {
        byte & 15
    }
}

/// The first depth at which a node on an existing path is not a branch, among the depths
/// below `depth`: a group of keys sharing `k` nibbles is a branch at depth `k` only if its
/// first and last key differ at nibble `k`. `keys` sorted.
pub fn first_non_branch(keys: &[B256], depth: usize) -> Option<usize> {
    for k in 0..depth {
        let mut start = 0;
        while start < keys.len() {
            let mut end = start + 1;
            while end < keys.len()
                && (0..k).all(|i| nibble(&keys[end], i) == nibble(&keys[start], i))
            {
                end += 1;
            }
            if nibble(&keys[start], k) == nibble(&keys[end - 1], k) {
                return Some(k);
            }
            start = end;
        }
    }
    None
}

/// What a large contract's base records take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Large {
    pub bits: u32,
    /// The bits by size alone, before a non-branch node above the cut lowered them.
    pub size_bits: u32,
    pub buckets: u64,
    pub paths: u64,
    /// Buckets whose slots do not fit one record (split below the cut).
    pub split: u64,
}

/// A large contract's cut and records, from its slots (sorted by key).
pub fn large(slots: &[(B256, Vec<u8>)]) -> Large {
    let size_bits = bits_for(slots.iter().map(|(_, v)| entry_len(v)).sum());
    let keys: Vec<B256> = slots.iter().map(|(k, _)| *k).collect();
    let mut bits = size_bits;
    if let Some(k) = first_non_branch(&keys, bits.div_ceil(4) as usize) {
        bits = bits.min(4 * k as u32);
    }
    let depth = bits.div_ceil(4);
    let mut split = 0;
    let mut i = 0;
    while i < slots.len() {
        let p = prefix(&slots[i].0, bits);
        let mut bytes = 0;
        while i < slots.len() && prefix(&slots[i].0, bits) == p {
            bytes += entry_len(&slots[i].1);
            i += 1;
        }
        if bytes > BUCKET_ROOM {
            split += 1;
        }
    }
    Large {
        bits,
        size_bits,
        buckets: 1 << bits,
        paths: if depth == 0 {
            0
        } else {
            1 << (4 * (depth - 1))
        },
        split,
    }
}

fn prefix(k: &B256, bits: u32) -> u64 {
    if bits == 0 {
        return 0;
    }
    u64::from_be_bytes(k[..8].try_into().expect("8")) >> (64 - bits)
}

#[derive(Debug, Default, Serialize)]
pub struct AtThreshold {
    pub t: u64,
    pub small_contracts: u64,
    pub small_slots: u64,
    pub large_contracts: u64,
    pub large_slots: u64,
    /// Base chunks of the large contracts: buckets, path records and split buckets (one
    /// more record each, at least).
    pub large_buckets: u64,
    pub large_paths: u64,
    pub large_split: u64,
    /// Account buckets with at least one contract with storage.
    pub companions_used: u64,
    /// Companions that do not fit one record.
    pub companions_split: u64,
    /// Bytes of all companions' entries.
    pub companion_bytes: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct Stats {
    pub block: Option<u64>,
    pub contracts: u64,
    pub slots: u64,
    pub value_bytes: u64,
    /// Contracts by slot count: entry `i` counts those with `2^(i−1) < n ≤ 2^i` (0: one).
    pub by_count: Vec<u64>,
    /// Large-contract cuts lowered by a non-branch node above the size's cut (any `T`).
    pub lowered: u64,
    pub thresholds: Vec<AtThreshold>,
    /// The largest contracts: account key, slots, entry bytes, bits.
    pub largest: Vec<(B256, u64, u64, u32)>,
    pub account_buckets: u64,
}

/// Measures the database. `progress` gets the contracts done so far.
pub fn measure(store: &Store, top: usize, mut progress: impl FnMut(u64)) -> Result<Stats> {
    let mut s = Stats {
        block: store.block()?,
        account_buckets: ACCOUNT_BUCKETS,
        thresholds: THRESHOLDS
            .iter()
            .map(|&t| AtThreshold {
                t,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let mut heap: BinaryHeap<Reverse<(u64, B256, u64, u32)>> = BinaryHeap::new();
    // The account bucket being summed, and its companion bytes at each threshold.
    let mut bucket: Option<u64> = None;
    let mut bytes_at = [0u64; THRESHOLDS.len()];
    let close = |s: &mut Stats, bytes_at: &mut [u64; THRESHOLDS.len()]| {
        for (a, b) in s.thresholds.iter_mut().zip(bytes_at.iter_mut()) {
            a.companions_used += 1;
            a.companion_bytes += *b;
            if *b > COMPANION_ROOM {
                a.companions_split += 1;
            }
            *b = 0;
        }
    };
    store.for_each_contract_slots(&B256::ZERO, |key, _: Contract, slots| {
        let n = slots.len() as u64;
        let bytes: u64 = slots.iter().map(|(_, v)| entry_len(v)).sum();
        s.contracts += 1;
        s.slots += n;
        s.value_bytes += slots.iter().map(|(_, v)| v.len() as u64).sum::<u64>();
        let class = if n <= 1 {
            0
        } else {
            64 - (n - 1).leading_zeros() as usize
        };
        if s.by_count.len() <= class {
            s.by_count.resize(class + 1, 0);
        }
        s.by_count[class] += 1;
        let b = prefix(&key, 23);
        if bucket != Some(b) {
            if bucket.is_some() {
                close(&mut s, &mut bytes_at);
            }
            bucket = Some(b);
        }
        // Computed once, for any threshold it is large at.
        let big = (bytes > THRESHOLDS[0]).then(|| large(slots));
        if let Some(l) = big
            && l.bits < l.size_bits
        {
            s.lowered += 1;
        }
        for (i, a) in s.thresholds.iter_mut().enumerate() {
            if bytes <= a.t {
                a.small_contracts += 1;
                a.small_slots += n;
                bytes_at[i] += 32 + 1 + 2 + bytes;
            } else {
                let l = big.expect("large above the smallest threshold");
                a.large_contracts += 1;
                a.large_slots += n;
                a.large_buckets += l.buckets;
                a.large_paths += l.paths;
                a.large_split += l.split;
                bytes_at[i] += 32 + 1 + 1;
            }
        }
        let bits = big.map_or(0, |l| l.bits);
        heap.push(Reverse((n, key, bytes, bits)));
        if heap.len() > top {
            heap.pop();
        }
        if s.contracts.is_multiple_of(1_000_000) {
            progress(s.contracts);
        }
        Ok(true)
    })?;
    if bucket.is_some() {
        close(&mut s, &mut bytes_at);
    }
    let mut largest: Vec<_> = heap.into_iter().map(|Reverse(x)| x).collect();
    largest.sort_by(|a, b| b.cmp(a));
    s.largest = largest
        .into_iter()
        .map(|(n, k, b, bits)| (k, n, b, bits))
        .collect();
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(nibbles: &[u8]) -> B256 {
        let mut k = [0u8; 32];
        for (i, n) in nibbles.iter().enumerate() {
            k[i / 2] |= n << if i.is_multiple_of(2) { 4 } else { 0 };
        }
        B256::from(k)
    }

    #[test]
    fn bits_keep_buckets_at_most_two_thirds_full_and_tops_at_most_four() {
        assert_eq!(bits_for(1), 0);
        assert_eq!(bits_for(2722), 0);
        // One bit would make a top of eight nodes: two.
        assert_eq!(bits_for(2723), 2);
        assert_eq!(bits_for(2722 << 4), 4);
        assert_eq!(bits_for((2722 << 4) + 1), 6);
        assert_eq!(bits_for((2722 << 6) + 1), 7);
        assert_eq!(bits_for(u64::MAX), MAX_BITS);
    }

    #[test]
    fn a_non_branch_node_above_the_cut_is_found() {
        // The root branches (0 and 1), the node at nibble 0 branches (00, 01), the one at
        // nibble 1 holds one key: a leaf at depth 1.
        let keys = vec![key(&[0, 0]), key(&[0, 1]), key(&[1, 5])];
        assert_eq!(first_non_branch(&keys, 1), None);
        assert_eq!(first_non_branch(&keys, 2), Some(1));
        // All under nibble 0: the root is an extension.
        let keys = vec![key(&[3, 0]), key(&[3, 1])];
        assert_eq!(first_non_branch(&keys, 1), Some(0));
    }

    #[test]
    fn a_large_contract_is_cut_and_counted() {
        // 16 × 8 slots spread over the first nibble: 128 slots, 2 bits by size, and every
        // node above depth 1 a branch.
        let slots: Vec<_> = (0..128u8)
            .map(|i| (key(&[i % 16, i / 16, 7]), vec![1u8; 10]))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_iter()
            .collect();
        let l = large(&slots);
        assert_eq!((l.size_bits, l.bits), (2, 2));
        assert_eq!((l.buckets, l.paths, l.split), (4, 1, 0));
        // A contract whose keys share their first nibble: lowered to 0 bits.
        let slots: Vec<_> = (0..128u8)
            .map(|i| (key(&[9, i % 16, i / 16]), vec![1u8]))
            .collect();
        let mut slots = slots;
        slots.sort();
        let l = large(&slots);
        assert_eq!((l.size_bits, l.bits, l.paths), (2, 0, 0));
        // 120 slots of 65 bytes, all in the bucket of prefix 00 (first nibble 0 or 1): 2
        // bits, and that bucket over a record.
        let mut slots: Vec<_> = (0..120u8)
            .map(|i| (key(&[i % 2, (i / 2) % 16, i / 32]), vec![1u8; 32]))
            .collect();
        slots.sort();
        let l = large(&slots);
        assert_eq!((l.bits, l.buckets, l.split), (2, 4, 1));
    }
}
