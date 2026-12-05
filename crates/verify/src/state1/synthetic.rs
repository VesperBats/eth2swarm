//! The reader against synthetic bases (docs/state1.md, *Testing the mainnet cut*): real
//! records for a few buckets, a filler for every other reference, and the path records,
//! crown and state root computed from them. The reader only hashes what lies on its path,
//! so it cannot tell such a base from a full one.

use super::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use super::build::{Accounts, bucket, group_ref, ref_bytes};
use super::read::Base;
use super::records::{Crown, Cut, Head, Origin, PathRec, crown_nibbles, id, in_bucket};
use alloy_primitives::{B256, U256, keccak256};
use anyhow::{Result, anyhow};
use std::collections::{BTreeMap, HashMap};

const CHAIN: u64 = 1;
const S: u64 = 21_000_000;

/// What the references off the tested paths hold.
#[derive(Clone, Copy)]
enum Fill {
    Random,
    Empty,
}

struct TestBase {
    records: HashMap<B256, Vec<u8>>,
    root: B256,
    splits: usize,
}

impl TestBase {
    fn fetch(&self) -> impl FnMut(B256) -> Result<Vec<u8>> + '_ {
        |id| {
            self.records
                .get(&id)
                .cloned()
                .ok_or_else(|| anyhow!("no record {id}"))
        }
    }

    fn read(&self, key: &B256) -> Result<Option<Account>> {
        let mut f = self.fetch();
        let base = Base::open(CHAIN, &mut f)?;
        base.account(self.root, key, &mut f)
    }

    fn put(&mut self, id: B256, rec: Vec<u8>) {
        self.records.insert(id, rec);
    }

    fn heads(&mut self, cut: Cut) {
        let hash = B256::repeat_byte(0x5a);
        self.put(
            id::origin(CHAIN),
            Origin {
                block: S,
                block_hash: hash,
            }
            .encode()
            .unwrap(),
        );
        let head = Head {
            block: S,
            generation_start: S,
            generation_bits: 0,
            cut,
            cover: 0,
        };
        self.put(id::head(CHAIN, &hash), head.encode().unwrap());
    }
}

fn filler(fill: Fill, tag: &str, prefix: &[u8], slot: usize) -> B256 {
    match fill {
        Fill::Empty => B256::ZERO,
        Fill::Random => keccak256(format!("{tag}{prefix:?}{slot}")),
    }
}

/// A mainnet-cut base holding `accounts` (any keys), with `fill` everywhere else.
fn mainnet(accounts: &[(B256, Account)], empty_buckets: &[u32], fill: Fill) -> TestBase {
    let mut base = TestBase {
        records: HashMap::new(),
        root: B256::ZERO,
        splits: 0,
    };
    base.heads(Cut::Mainnet);
    let mut by_bucket: BTreeMap<u32, Accounts> =
        empty_buckets.iter().map(|b| (*b, vec![])).collect();
    for (k, a) in accounts {
        by_bucket
            .entry(u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9)
            .or_default()
            .push((*k, a.clone()));
    }
    // The children of each node at depths 2 to 5 that lies on a built bucket's path.
    let mut groups: BTreeMap<Vec<u8>, [B256; 16]> = BTreeMap::new();
    let group = |groups: &mut BTreeMap<Vec<u8>, [B256; 16]>, p: &[u8]| -> [B256; 16] {
        *groups
            .entry(p.to_vec())
            .or_insert_with(|| std::array::from_fn(|i| filler(fill, "g", p, i)))
    };
    for (b, mut accts) in by_bucket {
        accts.sort_by_key(|(k, _)| *k);
        let built = bucket(CHAIN, S, Cut::Mainnet, b, &accts).unwrap();
        base.splits += built.split as usize;
        for (id, rec) in built.records {
            base.put(id, rec);
        }
        let six = b << 1;
        let p5: Vec<u8> = (0..6)
            .rev()
            .map(|i| ((six >> (4 * i)) & 0xf) as u8)
            .collect();
        let mut g = group(&mut groups, &p5[..5]);
        g[p5[5] as usize] = ref_bytes(&built.tops[0]).unwrap();
        g[p5[5] as usize + 1] = ref_bytes(&built.tops[1]).unwrap();
        groups.insert(p5[..5].to_vec(), g);
    }
    // Upwards: each group's reference into its parent's group, deepest first.
    for len in (3..=5).rev() {
        let at: Vec<Vec<u8>> = groups.keys().filter(|p| p.len() == len).cloned().collect();
        for p in at {
            let r = group_ref(&groups[&p]);
            let mut parent = group(&mut groups, &p[..len - 1]);
            parent[p[len - 1] as usize] = r;
            groups.insert(p[..len - 1].to_vec(), parent);
        }
    }
    let mut crown: Vec<B256> = (0..256).map(|i| filler(fill, "c", &[], i)).collect();
    for p in groups.keys().filter(|p| p.len() == 2) {
        crown[16 * p[0] as usize + p[1] as usize] = group_ref(&groups[p]);
    }
    for part in 0..3u8 {
        let r = crown_nibbles(part);
        let refs = crown[16 * r.start..16 * r.end].to_vec();
        base.put(
            id::crown(CHAIN, S, part),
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
        base.put(id::path(CHAIN, S, rec.prefix), rec.encode().unwrap());
    }
    let depth1: Vec<B256> = (0..16)
        .map(|n| group_ref(&crown[16 * n..16 * n + 16]))
        .collect();
    base.root = match group_ref(&depth1) {
        h if h == B256::ZERO => EMPTY_ROOT,
        h => h,
    };
    base
}

fn flat(accounts: &[(B256, Account)]) -> TestBase {
    let mut base = TestBase {
        records: HashMap::new(),
        root: B256::ZERO,
        splits: 0,
    };
    base.heads(Cut::Flat);
    let mut accts = accounts.to_vec();
    accts.sort_by_key(|(k, _)| *k);
    let built = bucket(CHAIN, S, Cut::Flat, 0, &accts).unwrap();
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

fn account(i: u64) -> Account {
    let contract = i.is_multiple_of(5);
    Account {
        nonce: i % 7,
        balance: U256::from(i) * U256::from(10u64).pow(U256::from(15u64)),
        storage_root: if contract {
            keccak256(i.to_be_bytes())
        } else {
            EMPTY_ROOT
        },
        code_hash: if contract {
            keccak256((i + 1).to_be_bytes())
        } else {
            EMPTY_CODE
        },
    }
}

/// `n` keys that share their first `bits` bits with `prefix` (a key), the rest random.
fn keys_under(prefix: &B256, bits: usize, n: u64, seed: u64) -> Vec<B256> {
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

fn with_accounts(keys: &[B256], from: u64) -> Vec<(B256, Account)> {
    keys.iter()
        .enumerate()
        .map(|(i, k)| (*k, account(from + i as u64)))
        .collect()
}

/// A key in the bucket of `k` that is not `k`.
fn neighbour(k: &B256) -> B256 {
    let mut n = *k;
    n.0[31] ^= 0x01;
    n
}

#[test]
fn mainnet_cut_reads_accounts_and_absences() {
    let a = keccak256(b"small bucket");
    let b = keccak256(b"split bucket");
    let c = keccak256(b"ground prefix");
    let mut accounts = with_accounts(&keys_under(&a, 23, 5, 1), 0);
    accounts.extend(with_accounts(&keys_under(&b, 23, 200, 2), 100));
    // 150 keys sharing 48 bits: a split down a long extension.
    accounts.extend(with_accounts(&keys_under(&c, 48, 150, 3), 1000));
    for fill in [Fill::Random, Fill::Empty] {
        let base = mainnet(&accounts, &[], fill);
        assert_eq!(base.splits, 2, "the 200-key and the ground bucket split");
        for (k, acct) in &accounts {
            assert_eq!(base.read(k).unwrap().as_ref(), Some(acct), "{k}");
            assert_eq!(base.read(&neighbour(k)).unwrap(), None, "neighbour of {k}");
        }
        // A key below the ground prefix's extension, and one leaving it.
        let mut off = c;
        off.0[3] ^= 0x10;
        if in_bucket(&off, u32::from_be_bytes(c[..4].try_into().unwrap()) >> 9) {
            assert_eq!(base.read(&off).unwrap(), None);
        }
    }
}

#[test]
fn an_empty_bucket_and_all_zero_groups_prove_absence() {
    let a = keccak256(b"lonely");
    let accounts = with_accounts(&keys_under(&a, 23, 3, 4), 0);
    let empty = keccak256(b"nobody here");
    let eb = u32::from_be_bytes(empty[..4].try_into().unwrap()) >> 9;
    for fill in [Fill::Random, Fill::Empty] {
        let base = mainnet(&accounts, &[eb], fill);
        assert_eq!(base.read(&empty).unwrap(), None);
        assert_eq!(
            base.read(&accounts[0].0).unwrap().as_ref(),
            Some(&accounts[0].1)
        );
    }
}

#[test]
fn a_wrong_record_anywhere_on_the_path_fails_the_read() {
    let a = keccak256(b"tamper");
    let b = keccak256(b"tamper split");
    let mut accounts = with_accounts(&keys_under(&a, 23, 5, 5), 0);
    accounts.extend(with_accounts(&keys_under(&b, 23, 200, 6), 100));
    let base = mainnet(&accounts, &[], Fill::Random);
    let reads = [accounts[0].0, accounts[10].0];
    let ids: Vec<B256> = base.records.keys().copied().collect();
    let mut failed = 0;
    for id in ids {
        if id == id::origin(CHAIN) {
            continue;
        }
        let mut bad = TestBase {
            records: base.records.clone(),
            root: base.root,
            splits: 0,
        };
        let rec = bad.records.get_mut(&id).unwrap();
        let last = rec.len() - 1;
        rec[last] ^= 0x01;
        for k in &reads {
            let honest = base.read(k).unwrap();
            match bad.read(k) {
                Err(_) => failed += 1,
                Ok(got) => assert_eq!(got, honest, "a changed record gave another answer"),
            }
        }
    }
    assert!(failed > 0);
    // A changed balance in the small bucket fails its read.
    let mut changed = accounts.clone();
    changed[1].1.balance += U256::from(1u64);
    let other = mainnet(&changed, &[], Fill::Random);
    let mut honest = base.records.clone();
    let bucket_id = id::bucket(
        CHAIN,
        S,
        u32::from_be_bytes(a[..4].try_into().unwrap()) >> 9,
    );
    honest.insert(bucket_id, other.records[&bucket_id].clone());
    let mixed = TestBase {
        records: honest,
        root: base.root,
        splits: 0,
    };
    assert!(mixed.read(&accounts[0].0).is_err());
}

#[test]
fn flat_cut_reads_small_and_split_tries() {
    let empty = flat(&[]);
    assert_eq!(empty.root, EMPTY_ROOT);
    assert_eq!(empty.read(&keccak256(b"x")).unwrap(), None);
    for n in [1u64, 7, 300] {
        let accounts = with_accounts(&keys_under(&B256::ZERO, 0, n, 7 + n), 0);
        let base = flat(&accounts);
        assert_eq!(base.splits, (n == 300) as usize);
        for (k, acct) in &accounts {
            assert_eq!(base.read(k).unwrap().as_ref(), Some(acct));
            assert_eq!(base.read(&neighbour(k)).unwrap(), None);
        }
        // The root is the trie's: alloy-trie agrees.
        let mut hb = alloy_trie::HashBuilder::default();
        let mut sorted = accounts.clone();
        sorted.sort_by_key(|(k, _)| *k);
        for (k, a) in &sorted {
            hb.add_leaf(alloy_trie::Nibbles::unpack(k), &a.full_rlp());
        }
        assert_eq!(base.root, hb.root());
    }
}

#[test]
fn the_head_must_belong_to_the_origin() {
    let mut base = flat(&with_accounts(&keys_under(&B256::ZERO, 0, 3, 9), 0));
    let hash = B256::repeat_byte(0x5a);
    let head = Head {
        block: S + 1,
        generation_start: S + 1,
        generation_bits: 0,
        cut: Cut::Flat,
        cover: 0,
    };
    base.put(id::head(CHAIN, &hash), head.encode().unwrap());
    let mut f = base.fetch();
    assert!(Base::open(CHAIN, &mut f).is_err());
}
