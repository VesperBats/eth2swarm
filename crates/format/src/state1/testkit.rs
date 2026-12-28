//! Synthetic state1 bases, for tests here and in dependents (feature `testkit`): real
//! records for the buckets that hold the given accounts, a filler for every other
//! reference, and the path records, crown and state root computed from them. The reader
//! only hashes what lies on its path, so it cannot tell such a base from a full one
//! (docs/state1.md, *Testing the mainnet cut*). Not for building a real base: the fillers
//! stand for subtrees that do not exist.

use super::account::{Account, EMPTY_ROOT};
use super::build::{Accounts, bucket, group_ref, ref_bytes};
use super::records::{Crown, Cut, Head, Origin, PathRec, crown_nibbles, id};
use alloy_primitives::{B256, keccak256};
use std::collections::{BTreeMap, HashMap};

/// A synthetic base: its records by identifier, the state root they prove against, and how
/// many of its buckets are split.
#[derive(Debug, Clone)]
pub struct Synthetic {
    pub chain: u64,
    /// The block the base holds state at.
    pub s: u64,
    pub records: HashMap<B256, Vec<u8>>,
    pub root: B256,
    pub splits: usize,
}

impl Synthetic {
    pub fn new(chain: u64, s: u64) -> Self {
        Self {
            chain,
            s,
            records: HashMap::new(),
            root: B256::ZERO,
            splits: 0,
        }
    }

    pub fn put(&mut self, id: B256, rec: Vec<u8>) {
        self.records.insert(id, rec);
    }

    /// The origin and head records of a base at block `self.s` with hash `hash`.
    pub fn heads(&mut self, hash: B256, cut: Cut) {
        self.put(
            id::origin(self.chain),
            Origin {
                block: self.s,
                block_hash: hash,
            }
            .encode()
            .unwrap(),
        );
        let head = Head {
            block: self.s,
            generation_start: self.s,
            generation_bits: 0,
            cut,
            cover: 0,
        };
        self.put(id::head(self.chain, &hash), head.encode().unwrap());
    }
}

/// A reference off the tested paths: random, so that every group has at least two
/// children as the structural requirement asks.
pub fn filler(tag: &str, prefix: &[u8], slot: usize) -> B256 {
    keccak256(format!("{tag}{prefix:?}{slot}"))
}

/// `n` keys in clusters that part from each other at various depths, so that their trie has
/// long extensions above large subtrees, which one key more or less splits or joins.
pub fn clustered_keys(seed: u64, n: u64) -> Vec<B256> {
    // Nested prefixes of one path, 2 to 20 nibbles long; most keys share the longer ones.
    let path = keccak256(format!("cluster {seed}"));
    (0..n)
        .map(|i| {
            let r = keccak256([seed.to_be_bytes(), i.to_be_bytes()].concat());
            let nibbles = [2, 5, 9, 9, 9, 14, 20, 20][r[31] as usize % 8] as usize;
            keys_under(&path, 4 * nibbles, 1, (seed << 32) | i)[0]
        })
        .collect()
}

/// A mainnet-cut base holding `accounts` (any keys), a random filler everywhere else, and
/// an empty bucket record at each prefix of `empty_buckets`. The depth-5 groups at the
/// 5-nibble prefixes of `zero_groups` hold nothing but the built buckets' references, so
/// that a group of empty buckets is all zero.
pub fn mainnet(
    chain: u64,
    s: u64,
    hash: B256,
    accounts: &[(B256, Account)],
    empty_buckets: &[u32],
    zero_groups: &[Vec<u8>],
) -> Synthetic {
    let mut base = Synthetic::new(chain, s);
    base.heads(hash, Cut::Mainnet);
    let mut by_bucket: BTreeMap<u32, Accounts> =
        empty_buckets.iter().map(|b| (*b, vec![])).collect();
    for (k, a) in accounts {
        by_bucket
            .entry(u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9)
            .or_default()
            .push((*k, a.clone()));
    }
    let mut tops = BTreeMap::new();
    for (b, mut accts) in by_bucket {
        accts.sort_by_key(|(k, _)| *k);
        let built = bucket(chain, s, Cut::Mainnet, b, &accts).unwrap();
        base.splits += built.split as usize;
        for (id, rec) in built.records {
            base.put(id, rec);
        }
        tops.insert(
            b,
            [
                ref_bytes(&built.tops[0]).unwrap(),
                ref_bytes(&built.tops[1]).unwrap(),
            ],
        );
    }
    let Upper {
        groups,
        crown,
        root,
    } = upper(&tops, zero_groups);
    for part in 0..3u8 {
        let r = crown_nibbles(part);
        let refs = crown[16 * r.start..16 * r.end].to_vec();
        base.put(
            id::crown(chain, s, part),
            Crown { part, refs }.encode().unwrap(),
        );
    }
    for p in groups.keys().filter(|p| p.len() == 5) {
        let rec = PathRec {
            prefix: p.iter().fold(0u32, |acc, n| (acc << 4) | *n as u32),
            groups: [
                groups[&p[..2]],
                groups[&p[..3]],
                groups[&p[..4]],
                groups[&p[..5]],
            ],
        };
        base.put(id::path(chain, s, rec.prefix), rec.encode().unwrap());
    }
    base.root = root;
    base
}

/// The trie above the buckets of a synthetic state: the groups at depths 2 to 5 on the
/// paths of the given buckets (by 23-bit prefix, their two top references), the crown and
/// the root, with a filler everywhere else. The same buckets with other references give the
/// same fillers, so two states differ only on the buckets' paths.
#[derive(Debug, Clone)]
pub struct Upper {
    /// The children of each node at depths 2 to 5 on a bucket's path, by the node's path.
    pub groups: BTreeMap<Vec<u8>, [B256; 16]>,
    pub crown: Vec<B256>,
    pub root: B256,
}

pub fn upper(tops: &BTreeMap<u32, [B256; 2]>, zero_groups: &[Vec<u8>]) -> Upper {
    let mut groups: BTreeMap<Vec<u8>, [B256; 16]> = BTreeMap::new();
    let group = |groups: &mut BTreeMap<Vec<u8>, [B256; 16]>, p: &[u8]| -> [B256; 16] {
        *groups.entry(p.to_vec()).or_insert_with(|| {
            if zero_groups.iter().any(|z| z[..] == *p) {
                [B256::ZERO; 16]
            } else {
                std::array::from_fn(|i| filler("g", p, i))
            }
        })
    };
    for (b, t) in tops {
        let p6 = six_nibbles(*b);
        let mut g = group(&mut groups, &p6[..5]);
        g[p6[5] as usize] = t[0];
        g[p6[5] as usize + 1] = t[1];
        groups.insert(p6[..5].to_vec(), g);
    }
    // Upwards: each group's reference into its parent's group, deepest first.
    for len in (3..=5).rev() {
        let at: Vec<Vec<u8>> = groups.keys().filter(|p| p.len() == len).cloned().collect();
        for p in at {
            let r = group_ref(&groups[&p]).unwrap();
            let mut parent = group(&mut groups, &p[..len - 1]);
            parent[p[len - 1] as usize] = r;
            groups.insert(p[..len - 1].to_vec(), parent);
        }
    }
    let mut crown: Vec<B256> = (0..256).map(|i| filler("c", &[], i)).collect();
    for p in groups.keys().filter(|p| p.len() == 2) {
        crown[16 * p[0] as usize + p[1] as usize] = group_ref(&groups[p]).unwrap();
    }
    let depth1: Vec<B256> = (0..16)
        .map(|n| group_ref(crown[16 * n..16 * n + 16].try_into().unwrap()).unwrap())
        .collect();
    let root = group_ref(depth1.as_slice().try_into().unwrap()).unwrap();
    Upper {
        groups,
        crown,
        root,
    }
}

/// The first six nibbles of the keys in bucket `b`, the sixth even.
pub fn six_nibbles(b: u32) -> Vec<u8> {
    (0..6)
        .rev()
        .map(|i| (((b << 1) >> (4 * i)) & 0xf) as u8)
        .collect()
}

/// A flat-cut base holding `accounts` (any keys).
pub fn flat(chain: u64, s: u64, hash: B256, accounts: &[(B256, Account)]) -> Synthetic {
    let mut base = Synthetic::new(chain, s);
    base.heads(hash, Cut::Flat);
    let mut accts = accounts.to_vec();
    accts.sort_by_key(|(k, _)| *k);
    let built = bucket(chain, s, Cut::Flat, 0, &accts).unwrap();
    base.splits = built.split as usize;
    for (id, rec) in built.records {
        base.put(id, rec);
    }
    base.root = match ref_bytes(&built.tops[0]).unwrap() {
        h if h == B256::ZERO => EMPTY_ROOT,
        h => h,
    };
    base
}

/// `n` keys that share their first `bits` bits with `prefix` (a key), the rest random.
pub fn keys_under(prefix: &B256, bits: usize, n: u64, seed: u64) -> Vec<B256> {
    (0..n)
        .map(|i| {
            let mut k = keccak256([seed.to_be_bytes(), i.to_be_bytes()].concat());
            for bit in 0..bits {
                let (byte, mask) = (bit / 8, 0x80u8 >> (bit % 8));
                k.0[byte] = (k.0[byte] & !mask) | (prefix.0[byte] & mask);
            }
            k
        })
        .collect()
}

/// A small contract's storage (docs/state1-storage.md, *The shape of storage*): `slots` as
/// `(position, value)`, zero values left out, by key (`keccak256(position)`), and the storage
/// root they make.
pub fn small_storage(
    slots: &[(B256, alloy_primitives::U256)],
) -> (Vec<super::storage::Slot>, B256) {
    let mut by_key: Vec<super::storage::Slot> = slots
        .iter()
        .filter(|(_, v)| !v.is_zero())
        .map(|(p, v)| (super::sproof::slot_key(p), *v))
        .collect();
    by_key.sort();
    let root = super::trie::streamed_root(
        by_key
            .iter()
            .map(|(k, v)| Ok((*k, super::sproof::slot_leaf(*v).expect("not zero")))),
    )
    .expect("sorted, distinct keys");
    (by_key, root)
}

/// The companion record of a flat-cut base listing the small contracts `contracts`
/// (account key, slots by key, as [`small_storage`] gives them): its identifier and payload.
pub fn flat_companion(
    chain: u64,
    s: u64,
    contracts: &[(B256, Vec<super::storage::Slot>)],
) -> (B256, Vec<u8>) {
    use super::storage::{Companion, Contract, Place};
    let mut list: Vec<(B256, Contract)> = contracts
        .iter()
        .map(|(k, slots)| (*k, Contract::Small(slots.clone())))
        .collect();
    list.sort_by_key(|(k, _)| *k);
    let place = Place::Bucket {
        cut: Cut::Flat,
        prefix: 0,
    };
    (
        super::storage::id::companion(chain, s, 0),
        Companion::List(list)
            .encode(place)
            .expect("a companion that fits"),
    )
}
