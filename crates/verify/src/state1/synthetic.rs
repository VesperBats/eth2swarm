//! The reader against synthetic bases (docs/state1.md, *Testing the mainnet cut*): real
//! records for a few buckets, a filler for every other reference, and the path records,
//! crown and state root computed from them. The reader only hashes what lies on its path,
//! so it cannot tell such a base from a full one.

use super::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use super::build::{Accounts, bucket, group_ref, ref_bytes};
use super::read::Base;
use super::records::{Crown, Cut, Head, Origin, PathRec, crown_nibbles, id};
use alloy_primitives::{B256, U256, keccak256};
use anyhow::{Result, anyhow};
use std::collections::{BTreeMap, HashMap};

const CHAIN: u64 = 1;
const S: u64 = 21_000_000;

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

    /// The same read through the step API, counting the records it asks for.
    fn read_steps(&self, key: &B256) -> Result<(Option<Account>, usize)> {
        use super::step::{Need, OpenBase, StateRead};
        let mut asked = 0;
        let mut open = OpenBase::new(CHAIN);
        let base = loop {
            match open.next()? {
                Need::Record(id) => {
                    asked += 1;
                    open.feed(
                        id,
                        self.records
                            .get(&id)
                            .cloned()
                            .ok_or_else(|| anyhow!("no record {id}"))?,
                    )?;
                }
                Need::Done(base) => break base,
            }
        };
        let mut read = StateRead::new(base, self.root, *key);
        loop {
            match read.next()? {
                Need::Record(id) => {
                    asked += 1;
                    read.feed(
                        id,
                        self.records
                            .get(&id)
                            .cloned()
                            .ok_or_else(|| anyhow!("no record {id}"))?,
                    )?;
                }
                Need::Done(a) => return Ok((a, asked)),
            }
        }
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

/// A reference off the tested paths: random, so that every group has at least two
/// children as the structural requirement asks.
fn filler(tag: &str, prefix: &[u8], slot: usize) -> B256 {
    keccak256(format!("{tag}{prefix:?}{slot}"))
}

/// A mainnet-cut base holding `accounts` (any keys), a random filler everywhere else, and
/// an empty bucket record at each prefix of `empty_buckets`. The depth-5 groups at the
/// 5-nibble prefixes of `zero_groups` hold nothing but the built buckets' references, so
/// that a group of empty buckets is all zero.
fn mainnet(
    accounts: &[(B256, Account)],
    empty_buckets: &[u32],
    zero_groups: &[Vec<u8>],
) -> TestBase {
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
        *groups.entry(p.to_vec()).or_insert_with(|| {
            if zero_groups.iter().any(|z| z[..] == *p) {
                [B256::ZERO; 16]
            } else {
                std::array::from_fn(|i| filler("g", p, i))
            }
        })
    };
    for (b, mut accts) in by_bucket {
        accts.sort_by_key(|(k, _)| *k);
        let built = bucket(CHAIN, S, Cut::Mainnet, b, &accts).unwrap();
        base.splits += built.split as usize;
        for (id, rec) in built.records {
            base.put(id, rec);
        }
        let p6 = six_nibbles(b);
        let mut g = group(&mut groups, &p6[..5]);
        g[p6[5] as usize] = ref_bytes(&built.tops[0]).unwrap();
        g[p6[5] as usize + 1] = ref_bytes(&built.tops[1]).unwrap();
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
        .map(|n| group_ref(crown[16 * n..16 * n + 16].try_into().unwrap()).unwrap())
        .collect();
    base.root = group_ref(depth1.as_slice().try_into().unwrap()).unwrap();
    base
}

/// The first six nibbles of the keys in bucket `b`, the sixth even.
fn six_nibbles(b: u32) -> Vec<u8> {
    (0..6)
        .rev()
        .map(|i| (((b << 1) >> (4 * i)) & 0xf) as u8)
        .collect()
}

fn bucket_of(k: &B256) -> u32 {
    u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9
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
    // 150 keys sharing 48 bits, 12 nibbles: a split whose top node is an extension.
    accounts.extend(with_accounts(&keys_under(&c, 48, 150, 3), 1000));
    let base = mainnet(&accounts, &[], &[]);
    assert_eq!(base.splits, 2, "the 200-key and the ground bucket split");
    for (k, acct) in &accounts {
        assert_eq!(base.read(k).unwrap().as_ref(), Some(acct), "{k}");
        assert_eq!(base.read(&neighbour(k)).unwrap(), None, "neighbour of {k}");
    }
    // Keys in the ground bucket that leave the extension at its first, a middle and its
    // last nibble (nibbles 6, 9 and 11).
    for (byte, mask) in [(3, 0x10), (4, 0x01), (5, 0x01)] {
        let mut off = c;
        off.0[byte] ^= mask;
        assert_eq!(bucket_of(&off), bucket_of(&c));
        assert_eq!(base.read(&off).unwrap(), None, "leaving at byte {byte}");
    }
}

#[test]
fn empty_buckets_and_all_zero_groups_prove_absence() {
    let a = keccak256(b"lonely");
    let accounts = with_accounts(&keys_under(&a, 23, 3, 4), 0);
    // An empty bucket in a group of random siblings, and one whose whole depth-5 group is
    // empty, so its reference above is zero.
    let e1 = keccak256(b"nobody here");
    let e2 = keccak256(b"nobody there");
    let zero = six_nibbles(bucket_of(&e2))[..5].to_vec();
    let base = mainnet(&accounts, &[bucket_of(&e1), bucket_of(&e2)], &[zero]);
    assert_eq!(base.read(&e1).unwrap(), None);
    assert_eq!(base.read(&e2).unwrap(), None);
    assert_eq!(
        base.read(&accounts[0].0).unwrap().as_ref(),
        Some(&accounts[0].1)
    );
}

#[test]
fn a_wrong_record_on_the_path_fails_the_read() {
    let a = keccak256(b"tamper");
    let b = keccak256(b"tamper split");
    let mut accounts = with_accounts(&keys_under(&a, 23, 5, 5), 0);
    accounts.extend(with_accounts(&keys_under(&b, 23, 200, 6), 100));
    let base = mainnet(&accounts, &[], &[]);
    for (k, _) in [&accounts[0], &accounts[10], &accounts[150]] {
        let honest = base.read(k).unwrap();
        // The records this read fetches.
        let mut fetched = Vec::new();
        {
            let mut f = |id: B256| {
                fetched.push(id);
                base.records
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| anyhow!("no record"))
            };
            let opened = Base::open(CHAIN, &mut f).unwrap();
            opened.account(base.root, k, &mut f).unwrap();
        }
        assert!(fetched.len() >= 7, "origin, head, crown, path, bucket");
        let (bytes, own) = tamper_positions(k, &base.records);
        for id in base.records.keys() {
            let len = base.records[id].len();
            let mut at = vec![0, 5, len - 1];
            if let Some(more) = bytes.get(id) {
                at.extend(more);
            }
            for i in at {
                let mut bad = TestBase {
                    records: base.records.clone(),
                    root: base.root,
                    splits: 0,
                };
                bad.records.get_mut(id).unwrap()[i] ^= 0x01;
                if !fetched.contains(id) || own.contains(&(*id, i)) {
                    // Not on the path, or a slot the reader replaces with what it rebuilt.
                    assert_eq!(bad.read(k).unwrap(), honest, "record {id} at byte {i}");
                } else {
                    assert!(bad.read(k).is_err(), "record {id} changed at byte {i}");
                }
            }
        }
    }
    // A changed balance in the small bucket fails its read.
    let mut changed = accounts.clone();
    changed[1].1.balance += U256::from(1u64);
    let other = mainnet(&changed, &[], &[]);
    let mut records = base.records.clone();
    let id = id::bucket(CHAIN, S, bucket_of(&a));
    records.insert(id, other.records[&id].clone());
    let mixed = TestBase {
        records,
        root: base.root,
        splits: 0,
    };
    assert!(mixed.read(&accounts[0].0).is_err());
}

/// Byte offsets to change, by record.
type Bytes = HashMap<B256, Vec<usize>>;

/// For a read of `k`, the last byte of slots in its path record and crown to change: in
/// each of the four groups and the crown, the key's own slot (which the reader replaces with
/// what it rebuilt, so a change there must not change the answer) and the one next to it
/// (which it hashes, so a change there must fail the read).
fn tamper_positions(k: &B256, records: &HashMap<B256, Vec<u8>>) -> (Bytes, Vec<(B256, usize)>) {
    let n = super::trie::nibbles(k);
    let (mut bytes, mut own) = (Bytes::new(), Vec::new());
    // A path record: 5 header bytes, the 4-byte prefix, then 4 × 16 references.
    let path = id::path(CHAIN, S, bucket_of(k) >> 3);
    assert_eq!(
        records[&path].len(),
        9 + 32 * 64,
        "the path record's layout"
    );
    let t = (bucket_of(k) & 7) as usize;
    let slot = |l: usize, i: usize| 9 + 32 * (16 * l + i) + 31;
    for l in 0..3 {
        let mine = n[l + 2] as usize;
        own.push((path, slot(l, mine)));
        bytes
            .entry(path)
            .or_default()
            .extend([slot(l, mine), slot(l, mine ^ 1)]);
    }
    own.extend([(path, slot(3, 2 * t)), (path, slot(3, 2 * t + 1))]);
    bytes.entry(path).or_default().extend([
        slot(3, 2 * t),
        slot(3, 2 * t + 1),
        slot(3, (2 * t + 2) % 16),
    ]);
    // A crown part: 5 header bytes, the part, then 16 references per depth-1 nibble.
    let part = (0..3u8)
        .find(|p| crown_nibbles(*p).contains(&(n[0] as usize)))
        .unwrap();
    let crown = id::crown(CHAIN, S, part);
    let width = crown_nibbles(part).len();
    assert_eq!(
        records[&crown].len(),
        6 + 32 * 16 * width,
        "the crown's layout"
    );
    let first = crown_nibbles(part).start;
    let at = |m: usize| 6 + 32 * (16 * (n[0] as usize - first) + m) + 31;
    own.push((crown, at(n[1] as usize)));
    bytes
        .entry(crown)
        .or_default()
        .extend([at(n[1] as usize), at(n[1] as usize ^ 1)]);
    (bytes, own)
}

#[test]
fn halves_split_a_bucket_at_its_sixth_nibble() {
    use super::build::halves;
    // Bucket 0x091a57 (0x1234ae >> 1): keys 0x1234ae… (sixth nibble 0xe) and 0x1234af… (0xf).
    let b = 0x09_1a57u32;
    let key = |sixth: u8, rest: u8| {
        let mut k = B256::repeat_byte(rest);
        k.0[..3].copy_from_slice(&[0x12, 0x34, 0xa0 | sixth]);
        k
    };
    assert_eq!(bucket_of(&key(0xe, 0)), b);
    let all = with_accounts(&[key(0xe, 1), key(0xe, 2), key(0xf, 3)], 0);
    let h = halves(Cut::Mainnet, b, &all);
    assert_eq!(h[0].0, vec![1, 2, 3, 4, 0xa, 0xe]);
    assert_eq!(h[1].0, vec![1, 2, 3, 4, 0xa, 0xf]);
    assert_eq!((h[0].1.len(), h[1].1.len()), (2, 1));
    // Either half empty.
    let h = halves(Cut::Mainnet, b, &all[2..]);
    assert_eq!((h[0].1.len(), h[1].1.len()), (0, 1));
    let h = halves(Cut::Mainnet, b, &all[..2]);
    assert_eq!((h[0].1.len(), h[1].1.len()), (2, 0));
    assert_eq!(halves(Cut::Flat, 0, &all)[0].1.len(), 3);
}

#[test]
fn an_honest_leaf_record_below_an_extension_reads() {
    use super::records::{Body, NodeRec};
    // One bucket: 150 keys in one half force the split; three keys sharing 40 bits in the
    // other half make that half's top node an extension to a branch at depth 10, whose
    // record takes the leaf form.
    let a = keccak256(b"below an extension");
    let mut b = a;
    b.0[2] ^= 0x01; // bit 23: the other depth-6 node of the same bucket
    let mut accounts = with_accounts(&keys_under(&a, 24, 150, 7), 0);
    let mut keys = keys_under(&b, 40, 3, 8);
    for (i, k) in keys.iter_mut().enumerate() {
        k.0[5] = (k.0[5] & 0x0f) | ((i as u8) << 4); // nibble 10 differs: a branch at depth 10
    }
    let few = with_accounts(&keys, 500);
    accounts.extend(few.clone());
    let base = mainnet(&accounts, &[], &[]);
    assert!(base.splits >= 1);
    let below = id::node(CHAIN, S, &super::trie::nibbles(&b)[..10]).unwrap();
    let rec = NodeRec::decode(&base.records[&below]).unwrap();
    assert!(matches!(rec.body, Body::Leaves(_)), "the leaf form");
    for (k, acct) in &few {
        assert_eq!(base.read(k).unwrap().as_ref(), Some(acct));
        assert_eq!(base.read(&neighbour(k)).unwrap(), None);
    }
    // A key of the same half that leaves the extension at nibble 6, its first.
    let mut off = b;
    off.0[3] ^= 0x10;
    assert_eq!(base.read(&off).unwrap(), None);
    assert_eq!(
        base.read(&accounts[0].0).unwrap().as_ref(),
        Some(&accounts[0].1)
    );
}

fn base_of(base: &TestBase) -> Base {
    let mut f = base.fetch();
    Base::open(CHAIN, &mut f).unwrap()
}

#[test]
fn the_step_api_reads_what_the_callback_reads() {
    use super::step::{Need, OpenBase, StateRead};
    let a = keccak256(b"steps");
    let b = keccak256(b"steps split");
    let mut accounts = with_accounts(&keys_under(&a, 23, 5, 9), 0);
    accounts.extend(with_accounts(&keys_under(&b, 23, 200, 10), 100));
    let base = mainnet(&accounts, &[], &[]);
    for k in [accounts[0].0, accounts[150].0, neighbour(&accounts[150].0)] {
        let (got, asked) = base.read_steps(&k).unwrap();
        assert_eq!(got, base.read(&k).unwrap());
        assert!(asked >= 7, "origin, head, three crown parts, path, bucket");
    }
    let flat_base = flat(&accounts);
    for (k, a) in accounts.iter().step_by(37) {
        assert_eq!(flat_base.read_steps(k).unwrap().0.as_ref(), Some(a));
    }
    // A record other than the one asked for is refused, and so is any feed once done.
    let mut open = OpenBase::new(CHAIN);
    let Need::Record(first) = open.next().unwrap() else {
        panic!("the origin first")
    };
    assert!(open.feed(id::crown(CHAIN, S, 0), vec![]).is_err());
    open.feed(first, base.records[&first].clone()).unwrap();
    // A tampered record fails the read: at once where its format or its parent's reference
    // catches it, otherwise when the last record rebuilds the root (a slot of the path
    // record or crown next to the key's own).
    let k = accounts[150].0;
    let (_, asked) = base.read_steps(&k).unwrap();
    let mut fetched = Vec::new();
    {
        let mut f = |id: B256| {
            fetched.push(id);
            base.records
                .get(&id)
                .cloned()
                .ok_or_else(|| anyhow!("no record"))
        };
        let b = Base::open(CHAIN, &mut f).unwrap();
        b.account(base.root, &k, &mut f).unwrap();
    }
    assert_eq!(fetched.len(), asked);
    let (bytes, own) = tamper_positions(&k, &base.records);
    for id in &fetched {
        let len = base.records[id].len();
        let mut at = vec![0, len - 1];
        at.extend(bytes.get(id).into_iter().flatten());
        for i in at {
            if own.contains(&(*id, i)) {
                continue;
            }
            let mut bad = TestBase {
                records: base.records.clone(),
                root: base.root,
                splits: 0,
            };
            bad.records.get_mut(id).unwrap()[i] ^= 1;
            assert!(bad.read_steps(&k).is_err(), "record {id} at byte {i}");
        }
    }
    // A slot next to the key's own in the path record is only caught by the root, on the
    // last feed: every feed before it is taken.
    let path = id::path(CHAIN, S, bucket_of(&k) >> 3);
    let i = *bytes[&path]
        .iter()
        .find(|i| !own.contains(&(path, **i)))
        .unwrap();
    let mut bad = base.records.clone();
    bad.get_mut(&path).unwrap()[i] ^= 1;
    let mut open = OpenBase::new(CHAIN);
    let opened = loop {
        match open.next().unwrap() {
            Need::Record(id) => open.feed(id, bad[&id].clone()).unwrap(),
            Need::Done(b) => break b,
        }
    };
    let mut read = StateRead::new(opened, base.root, k);
    let mut fed = Vec::new();
    let refused = loop {
        let Need::Record(id) = read.next().unwrap() else {
            panic!("a tampered read answered")
        };
        match read.feed(id, bad[&id].clone()) {
            Ok(()) => fed.push(id),
            Err(e) => {
                assert!(super::step::read_over(&e), "{e}");
                break id;
            }
        }
    };
    assert_eq!(fed.len() + 1 + 5, asked, "refused on the last record");
    assert_eq!(*fetched.last().unwrap(), refused);
    // The root cannot say which record was wrong: the read is over, its records dropped,
    // and it starts again from the first.
    let mut again = StateRead::new(base_of(&base), base.root, k);
    assert_eq!(read.next().unwrap(), again.next().unwrap());
    while let Need::Record(id) = read.next().unwrap() {
        read.feed(id, base.records[&id].clone()).unwrap();
        again.feed(id, base.records[&id].clone()).unwrap();
    }
    assert_eq!(read.next().unwrap(), Need::Done(base.read(&k).unwrap()));
    // A record refused on arrival is not kept: the honest one fed next is taken.
    let mut read = StateRead::new(base_of(&base), base.root, k);
    let Need::Record(first) = read.next().unwrap() else {
        panic!("the path record first")
    };
    let err = read.feed(first, vec![0; 10]).unwrap_err();
    assert!(!super::step::read_over(&err), "{err}");
    read.feed(first, base.records[&first].clone()).unwrap();
    while let Need::Record(id) = read.next().unwrap() {
        read.feed(id, base.records[&id].clone()).unwrap();
    }
    assert_eq!(read.next().unwrap(), Need::Done(base.read(&k).unwrap()));
    // A finished open takes nothing more.
    let opened = loop {
        match open.next().unwrap() {
            Need::Record(id) => open.feed(id, base.records[&id].clone()).unwrap(),
            Need::Done(b) => break b,
        }
    };
    assert!(open.feed(first, base.records[&first].clone()).is_err());
    let mut read = StateRead::new(opened, base.root, k);
    while let Need::Record(id) = read.next().unwrap() {
        read.feed(id, base.records[&id].clone()).unwrap();
    }
    assert_eq!(read.next().unwrap(), Need::Done(base.read(&k).unwrap()));
    assert!(read.feed(first, vec![]).is_err());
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

#[test]
fn a_record_below_an_extension_must_be_a_branch() {
    use super::records::{Body, Bucket, NodeRec};
    use super::trie::{NodeRef, extension_rlp, subtree_rlp};
    // A flat split bucket whose root is an extension to a single account's leaf: a trie no
    // builder makes (the leaf would hold the whole path), each record naming the next.
    let key = keccak256(b"one");
    let acct = account(3);
    let entries = vec![(key, acct.full_rlp())];
    let k = super::trie::nibbles(&key);
    let leaf = subtree_rlp(&entries, 2).unwrap().unwrap();
    let ext = extension_rlp(&k[..2], &NodeRef::of(&leaf));
    for body in [
        Body::Leaves(vec![(key, acct.clone())]),
        Body::Nodes(vec![leaf.clone()]),
    ] {
        let mut base = TestBase {
            records: HashMap::new(),
            root: keccak256(&ext),
            splits: 1,
        };
        base.heads(Cut::Flat);
        let bucket = Bucket {
            prefix: 0,
            body: Body::Nodes(vec![ext.clone()]),
        };
        base.put(id::bucket(CHAIN, S, 0), bucket.encode(Cut::Flat).unwrap());
        let rec = NodeRec {
            path: k[..2].to_vec(),
            body,
        };
        base.put(id::node(CHAIN, S, &k[..2]).unwrap(), rec.encode().unwrap());
        let err = base.read(&key).unwrap_err();
        assert!(err.to_string().contains("not a branch"), "{err}");
    }
}
