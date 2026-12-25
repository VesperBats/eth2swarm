//! The working copy on disk: what is put reads back, a block goes through the journal, and
//! a stop between the journal and the files is finished by the next open.

use super::base::{BaseSpec, BuildState};
use super::disk::{Disk, WorkState};
use super::dump::DumpState;
use super::work::{BlockDiff, Buckets, Refs, View};
use alloy::primitives::{B256, U256, keccak256};
use ethswarm_verify::state1::account::{Account, EMPTY_CODE};
use ethswarm_verify::state1::build::Entry;
use ethswarm_verify::state1::build::{bucket, group_ref, ref_bytes};
use ethswarm_verify::state1::records::Cut;
use ethswarm_verify::state1::testkit::keys_under;
use std::collections::BTreeMap;
use std::path::Path;

fn account(i: u64) -> Account {
    Account {
        nonce: i,
        balance: U256::from(i) << 70,
        storage_root: keccak256(i.to_be_bytes()),
        code_hash: if i.is_multiple_of(2) {
            EMPTY_CODE
        } else {
            keccak256([i as u8])
        },
    }
}

fn entries(seed: &str, n: u64) -> Vec<Entry> {
    let mut v: Vec<Entry> = (0..n)
        .map(|i| (keccak256(format!("{seed} {i}")), account(i)))
        .collect();
    v.sort_by_key(|e| e.0);
    v
}

struct Tmp(std::path::PathBuf);

impl Tmp {
    fn new() -> Self {
        let d = std::env::temp_dir().join(format!(
            "ethswarm-state1-disk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        Tmp(d)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn h(s: &str) -> B256 {
    keccak256(s)
}

fn state(mainnet_cut: bool) -> WorkState {
    WorkState {
        chain: 1,
        mainnet_cut,
        base_block: 10,
        block: 10,
        block_hash: h("10"),
        state_root: h("root 10"),
    }
}

fn diff(
    number: u64,
    buckets: BTreeMap<u32, (Vec<Entry>, Vec<Entry>)>,
    refs: BTreeMap<(u8, u32), (B256, B256)>,
) -> BlockDiff {
    BlockDiff {
        number,
        hash: h(&number.to_string()),
        parent: h(&(number - 1).to_string()),
        state_root: h(&format!("root {number}")),
        buckets,
        refs,
    }
}

#[test]
fn the_mainnet_copy_keeps_buckets_refs_and_blocks() {
    let dir = Tmp::new();
    let small = entries("small", 3);
    let big = entries("big", 60);
    assert!(super::disk::encode_bucket(&big).unwrap().len() > super::disk::SLOT);
    let last = (1u32 << 23) - 1;
    {
        let mut d = Disk::create(dir.0.as_path(), state(true)).unwrap();
        d.put_bucket(5, &small).unwrap();
        d.put_bucket(last, &big).unwrap();
        d.set_ref(1, 15, h("r1"));
        d.set_ref(6, (1 << 24) - 1, h("r6"));
        d.set_ref(3, 7, h("r3"));
        d.seal().unwrap();
    }
    let mut d = Disk::open(dir.0.as_path()).unwrap();
    assert_eq!(Buckets::get(&d, 5).unwrap(), small);
    assert_eq!(Buckets::get(&d, last).unwrap(), big);
    assert!(Buckets::get(&d, 6).unwrap().is_empty());
    assert!(Buckets::get(&d, 1 << 23).is_err());
    assert_eq!(Refs::get(&d, 1, 15).unwrap(), h("r1"));
    assert_eq!(Refs::get(&d, 6, (1 << 24) - 1).unwrap(), h("r6"));
    assert_eq!(Refs::get(&d, 3, 7).unwrap(), h("r3"));
    assert_eq!(Refs::get(&d, 2, 7).unwrap(), B256::ZERO);
    assert!(Refs::get(&d, 7, 0).is_err());

    // Block 11 swaps the two: the small bucket grows past its slot, the big one shrinks.
    let b11 = diff(
        11,
        BTreeMap::from([
            (5, (small.clone(), big.clone())),
            (last, (big.clone(), small.clone())),
        ]),
        BTreeMap::from([
            ((3, 7), (h("r3"), h("r3'"))),
            ((2, 0), (B256::ZERO, h("r2"))),
        ]),
    );
    // Not the next block: refused.
    assert!(
        d.commit(&diff(12, BTreeMap::new(), BTreeMap::new()))
            .is_err()
    );
    d.commit(&b11).unwrap();
    assert_eq!(d.state.block, 11);
    drop(d);
    let mut d = Disk::open(dir.0.as_path()).unwrap();
    assert_eq!(d.state.block, 11);
    assert_eq!(d.state.state_root, h("root 11"));
    assert_eq!(Buckets::get(&d, 5).unwrap(), big);
    assert_eq!(Buckets::get(&d, last).unwrap(), small);
    assert!(!dir.0.as_path().join("big").join(last.to_string()).exists());
    assert_eq!(Refs::get(&d, 3, 7).unwrap(), h("r3'"));
    assert_eq!(Refs::get(&d, 2, 0).unwrap(), h("r2"));

    // A stop after block 12's journal: the next open finishes it, once.
    let b12 = diff(
        12,
        BTreeMap::from([(6, (vec![], small.clone()))]),
        BTreeMap::from([((6, 0), (B256::ZERO, h("r6'")))]),
    );
    d.stop_after_journal = true;
    d.commit(&b12).unwrap();
    assert_eq!(d.state.block, 11);
    drop(d);
    let d = Disk::open(dir.0.as_path()).unwrap();
    assert_eq!(d.state.block, 12);
    assert_eq!(Buckets::get(&d, 6).unwrap(), small);
    assert_eq!(Refs::get(&d, 6, 0).unwrap(), h("r6'"));
    assert!(!dir.0.as_path().join("journal.bin").exists());
    drop(d);
    let d = Disk::open(dir.0.as_path()).unwrap();
    assert_eq!(d.state.block, 12);
}

#[test]
fn a_working_copy_has_one_follower() {
    let dir = Tmp::new();
    {
        let mut d = Disk::create(dir.0.as_path(), state(false)).unwrap();
        d.seal().unwrap();
    }
    let (held, _d) = Disk::open_locked(dir.0.as_path(), None, None).unwrap();
    let e = format!(
        "{:#}",
        Disk::open_locked(dir.0.as_path(), None, None)
            .err()
            .unwrap()
    );
    assert!(e.contains("another follower holds"), "{e}");
    drop(held);
    assert!(Disk::open_locked(dir.0.as_path(), None, None).is_ok());
    // A run still building its copy (no work.json yet) holds the lock: a second is told so.
    let building = dir.0.join("building");
    let held = crate::follow::StateLock::acquire(&building).unwrap();
    let e = format!(
        "{:#}",
        Disk::open_locked(&building, None, None).err().unwrap()
    );
    assert!(e.contains("another follower holds"), "{e}");
    drop(held);
    // A --work that holds no copy is refused without being created.
    let none = dir.0.join("typo");
    assert!(Disk::open_locked(&none, None, None).is_err());
    assert!(!none.exists());
}

#[test]
fn the_flat_copy_and_a_damaged_journal() {
    let dir = Tmp::new();
    let a = entries("a", 4);
    let b = entries("b", 80);
    {
        let mut d = Disk::create(dir.0.as_path(), state(false)).unwrap();
        d.put_bucket(0, &a).unwrap();
        d.seal().unwrap();
    }
    // A second create over it is refused.
    assert!(Disk::create(dir.0.as_path(), state(false)).is_err());
    let mut d = Disk::open(dir.0.as_path()).unwrap();
    assert_eq!(Buckets::get(&d, 0).unwrap(), a);
    assert!(Buckets::get(&d, 1).is_err());
    assert!(Refs::get(&d, 1, 0).is_err());
    d.stop_after_journal = true;
    d.commit(&diff(
        11,
        BTreeMap::from([(0, (a.clone(), b.clone()))]),
        BTreeMap::new(),
    ))
    .unwrap();
    drop(d);
    let j = dir.0.as_path().join("journal.bin");
    let mut bytes = std::fs::read(&j).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    std::fs::write(&j, &bytes).unwrap();
    assert!(Disk::open(dir.0.as_path()).is_err());
    bytes[at] ^= 1;
    std::fs::write(&j, &bytes).unwrap();
    let d = Disk::open(dir.0.as_path()).unwrap();
    assert_eq!(d.state.block, 11);
    assert_eq!(Buckets::get(&d, 0).unwrap(), b);
}

/// A done mainnet base of `accounts` (sorted) in `dir/base`, with its dump: `tops.bin` from
/// each bucket's references, the staged records only as placeholders. Returns its root.
fn mainnet_base(dir: &Path, accounts: &[Entry]) -> B256 {
    let prefix = |k: &B256| u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9;
    let mut by: BTreeMap<u32, Vec<Entry>> = BTreeMap::new();
    for (k, a) in accounts {
        by.entry(prefix(k)).or_default().push((*k, a.clone()));
    }
    let tops: BTreeMap<u32, [B256; 2]> = by
        .iter()
        .map(|(p, v)| {
            let b = bucket(1, 10, Cut::Mainnet, *p, v).unwrap();
            (
                *p,
                [
                    ref_bytes(&b.tops[0]).unwrap(),
                    ref_bytes(&b.tops[1]).unwrap(),
                ],
            )
        })
        .collect();
    let base = dir.join("base");
    std::fs::create_dir_all(&base).unwrap();
    // Every other depth-6 reference a stand-in, so that every group is full.
    let mut six: Vec<B256> = (0..1u64 << 24)
        .map(|p| B256::left_padding_from(&(p + 1).to_be_bytes()))
        .collect();
    for (p, [a, b]) in &tops {
        six[2 * *p as usize] = *a;
        six[2 * *p as usize + 1] = *b;
    }
    std::fs::write(
        base.join("tops.bin"),
        six.iter().flat_map(|r| r.0).collect::<Vec<u8>>(),
    )
    .unwrap();
    let mut level = six;
    while level.len() > 1 {
        level = level
            .chunks(16)
            .map(|g| group_ref(g.try_into().unwrap()).unwrap())
            .collect();
    }
    let root = level[0];
    for f in [
        "buckets.bin",
        "paths.bin",
        "crown.bin",
        "head.bin",
        "origin.bin",
    ] {
        std::fs::write(base.join(f), [0]).unwrap();
    }
    write_dump(&dir.join("dump.bin"), accounts, root);
    let spec = BaseSpec {
        chain: 1,
        block: 10,
        block_hash: h("10"),
        state_root: root,
        mainnet_cut: true,
    };
    let state = BuildState {
        spec,
        dump_accounts: accounts.len() as u64,
        dump_len: 0,
        dump_last_key: None,
        next_bucket: 1 << 23,
        accounts: accounts.len() as u64,
        dump_offset: 0,
        buckets_offset: 1,
        records: 0,
        splits: 0,
        root_checked: true,
        done: true,
    };
    std::fs::write(base.join("build.json"), serde_json::to_vec(&state).unwrap()).unwrap();
    root
}

fn write_dump(path: &Path, accounts: &[Entry], root: B256) {
    let mut f = Vec::new();
    for (k, a) in accounts {
        let slim = a.slim_rlp();
        f.extend(k.as_slice());
        f.push(slim.len() as u8);
        f.extend(slim);
    }
    std::fs::write(path, &f).unwrap();
    let st = DumpState {
        block: 10,
        root: Some(root),
        offset: f.len() as u64,
        accounts: accounts.len() as u64,
        last_key: accounts.last().map(|(k, _)| *k),
        done: true,
    };
    std::fs::write(
        path.with_extension("bin.state.json"),
        serde_json::to_vec(&st).unwrap(),
    )
    .unwrap();
}

/// Full size (2^23 buckets, 512 MiB of `tops.bin`, the 573 MB reference table): about 40 s
/// in a release build, far longer in a debug one, so run by hand:
/// `cargo test --release state1::disk_tests -- --ignored`.
#[test]
#[ignore]
fn a_mainnet_copy_starts_from_its_base() {
    let dir = Tmp::new();
    let mut accounts = entries("x", 40);
    // A bucket past its slot.
    accounts.extend(
        keys_under(&h("crowded"), 23, 70, 1)
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, account(i as u64))),
    );
    accounts.sort_by_key(|e| e.0);
    let root = mainnet_base(&dir.0, &accounts);
    let work = dir.0.join("work");
    let d = Disk::init(&dir.0.join("dump.bin"), &dir.0.join("base"), &work).unwrap();
    assert_eq!((d.state.block, d.state.state_root), (10, root));
    for (k, a) in accounts.iter().step_by(7) {
        let b = u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9;
        assert!(Buckets::get(&d, b).unwrap().contains(&(*k, a.clone())));
    }
    // The references a block's view reads: a block that changes nothing rebuilds the root.
    let view = View {
        cut: Cut::Mainnet,
        buckets: &d,
        refs: &d,
        above: &[],
        index: None,
    };
    let one = &accounts[3];
    let same = view
        .apply(11, h("11"), h("10"), root, &[(one.0, Some(one.1.clone()))])
        .unwrap();
    assert!(same.buckets.is_empty() && same.refs.is_empty());
    let other = view.apply(11, h("11"), h("10"), root, &[(one.0, None)]);
    assert!(other.is_err());
    drop(d);
    // A second init over it is refused, an open finds it.
    assert!(Disk::init(&dir.0.join("dump.bin"), &dir.0.join("base"), &work).is_err());
    assert_eq!(Disk::open(&work).unwrap().state.state_root, root);
    // A dump whose accounts differ from the base's (one balance) is refused, though its
    // state file names the right root and the base's tops.bin rebuilds it.
    let mut bad = accounts.clone();
    bad[5].1 = account(999_999);
    write_dump(&dir.0.join("dump.bin"), &bad, root);
    let e = Disk::init(
        &dir.0.join("dump.bin"),
        &dir.0.join("base"),
        &dir.0.join("work2"),
    );
    assert!(e.err().unwrap().to_string().contains("does not rebuild"));
}

#[test]
fn a_flat_copy_starts_from_its_base_and_checks_the_root() {
    let dir = Tmp::new();
    let accounts = entries("f", 30);
    let b = bucket(1, 10, Cut::Flat, 0, &accounts).unwrap();
    let root = ref_bytes(&b.tops[0]).unwrap();
    let base = dir.0.join("base");
    std::fs::create_dir_all(&base).unwrap();
    for f in ["buckets.bin", "head.bin", "origin.bin"] {
        std::fs::write(base.join(f), [0]).unwrap();
    }
    let state = |root| BuildState {
        spec: BaseSpec {
            chain: 1,
            block: 10,
            block_hash: h("10"),
            state_root: root,
            mainnet_cut: false,
        },
        dump_accounts: 30,
        dump_len: 0,
        dump_last_key: None,
        next_bucket: 1,
        accounts: 30,
        dump_offset: 0,
        buckets_offset: 1,
        records: 0,
        splits: 0,
        root_checked: true,
        done: true,
    };
    // A base whose root the dump does not rebuild.
    write_dump(&dir.0.join("dump.bin"), &accounts, h("wrong"));
    std::fs::write(
        base.join("build.json"),
        serde_json::to_vec(&state(h("wrong"))).unwrap(),
    )
    .unwrap();
    let err = Disk::init(&dir.0.join("dump.bin"), &base, &dir.0.join("w1"))
        .err()
        .unwrap();
    assert!(err.to_string().contains("rebuilds state root"), "{err}");
    write_dump(&dir.0.join("dump.bin"), &accounts, root);
    std::fs::write(
        base.join("build.json"),
        serde_json::to_vec(&state(root)).unwrap(),
    )
    .unwrap();
    let d = Disk::init(&dir.0.join("dump.bin"), &base, &dir.0.join("w2")).unwrap();
    assert_eq!(Buckets::get(&d, 0).unwrap(), accounts);
}
