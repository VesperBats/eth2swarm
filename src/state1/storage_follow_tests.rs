//! The follower with storage over a synthetic chain: contracts that grow, are cut again,
//! lose their storage, appear and go, through a reorganization, finality with merges and a
//! stop; every slot read back at the versions through the version reader. The backfill's
//! slices are the follower's, byte for byte, and a follower of accounts only takes them
//! over.

use super::follow::{Follower, Header, Out, Source, storage_past};
use super::follow_tests::{MemCopy, Records};
use super::merging::Pace;
use super::storage::{Changes, ContractChange, Store};
use super::storage_backfill::Slices;
use super::storage_base::{base_objects, bits_for, bits_of, entry_len, record};
use super::storage_diff::{
    self as sd, Codes, ContractDiff, DiffFile, Kept, StorageDiff, block_diff, merged, stream, union,
};
use super::storage_replay::{Fetched, Hook};
use super::storage_slices::{Past, StorageSlices, Switches};
use super::storage_tries::Tries;
use super::work::Edit;
use super::work_tests::{MemBuckets, hash, mem_refs, prefix_of, root_of};
use alloy::primitives::{B256, U256, keccak256};
use anyhow::{Result, anyhow, ensure};
use ethswarm_verify::state1::account::{Account, EMPTY_ROOT};
use ethswarm_verify::state1::build::{Entry, bucket, ref_bytes};
use ethswarm_verify::state1::records::Cut;
use ethswarm_verify::state1::slice::{Reuse, Rules, Search};
use ethswarm_verify::state1::sread::Code;
use ethswarm_verify::state1::sslice::Form;
use ethswarm_verify::state1::testkit::{self, upper};
use ethswarm_verify::state1::trie::streamed_root;
use ethswarm_verify::state1::vread::OpenVersion;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const CHAIN: u64 = 1;
const S: u64 = 64;

/// A contract's slots by position.
type Slots = BTreeMap<u64, u64>;
/// The contracts, by the number their key is made of; one that is absent has no account.
type State = BTreeMap<u64, Slots>;

fn key(i: u64) -> B256 {
    keccak256(format!("contract {i}"))
}

fn pos(p: u64) -> B256 {
    B256::from(U256::from(p))
}

/// Slot `p`'s value: long ones for some positions.
fn word(p: u64, v: u64) -> Vec<u8> {
    let v = if p.is_multiple_of(5) {
        U256::from(v) << 200
    } else {
        U256::from(v)
    };
    v.to_be_bytes_trimmed_vec()
}

thread_local! {
    /// The hashed positions and the storage roots computed before: an unoptimised build
    /// spends minutes on them otherwise.
    static HASHED: RefCell<HashMap<u64, B256>> = RefCell::default();
    static ROOTS: RefCell<HashMap<Slots, B256>> = RefCell::default();
}

/// The trie key of slot `p`.
fn hashed(p: u64) -> B256 {
    HASHED.with_borrow_mut(|m| *m.entry(p).or_insert_with(|| keccak256(pos(p))))
}

fn sorted(slots: &Slots) -> Vec<(B256, Vec<u8>)> {
    let m: BTreeMap<B256, Vec<u8>> = slots
        .iter()
        .map(|(p, v)| (hashed(*p), word(*p, *v)))
        .collect();
    m.into_iter().collect()
}

fn storage_root(slots: &Slots) -> B256 {
    if slots.is_empty() {
        return EMPTY_ROOT;
    }
    if let Some(r) = ROOTS.with_borrow(|m| m.get(slots).copied()) {
        return r;
    }
    let root = streamed_root(
        sorted(slots)
            .into_iter()
            .map(|(k, v)| Ok((k, ethswarm_verify::state1::rlp::bytes(&v)))),
    )
    .unwrap();
    ROOTS.with_borrow_mut(|m| m.insert(slots.clone(), root));
    root
}

fn code(i: u64) -> Vec<u8> {
    // One of them longer than a record.
    vec![i as u8 + 1; if i == 3 { 9000 } else { 40 }]
}

fn account(i: u64, slots: &Slots, n: u64) -> Account {
    Account {
        nonce: 1,
        balance: U256::from(n),
        storage_root: storage_root(slots),
        code_hash: keccak256(code(i)),
    }
}

fn accounts(s: &State, n: u64) -> BTreeMap<B256, Account> {
    s.iter()
        .map(|(i, x)| (key(*i), account(*i, x, n)))
        .collect()
}

struct Block {
    header: Header,
    state: State,
    storage: Changes,
    edits: Vec<(B256, Edit)>,
    codes: Vec<(B256, Vec<u8>)>,
}

struct Chain {
    base: State,
    prefixes: BTreeSet<u32>,
    blocks: Vec<Block>,
    lag: u64,
    tries: Option<Tries>,
    codes: Vec<(B256, Vec<u8>)>,
    /// The node does not answer.
    down: bool,
}

impl Chain {
    fn state(&self, n: u64) -> &State {
        match n {
            S => &self.base,
            _ => &self.blocks[(n - S - 1) as usize].state,
        }
    }

    fn tip(&self) -> u64 {
        S + self.blocks.len() as u64
    }

    fn push(&mut self, state: State, tag: &str) {
        let n = self.tip() + 1;
        let before = self.state(n - 1).clone();
        let mut storage = Changes::new();
        let mut codes = vec![];
        let mut edits = vec![];
        for i in before.keys().chain(state.keys()).collect::<BTreeSet<_>>() {
            let (x, y) = (before.get(i), state.get(i));
            edits.push((key(*i), Edit::Set(y.map(|s| account(*i, s, n)))));
            if x.is_none() {
                codes.push((keccak256(code(*i)), code(*i)));
            }
            let none = Slots::new();
            let (from, to) = (x.unwrap_or(&none), y.unwrap_or(&none));
            // A trace also names slots written with the value they had.
            let named = to.iter().next().map(|(p, _)| *p);
            let slots = from
                .keys()
                .chain(to.keys())
                .filter(|p| from.get(p) != to.get(p) || Some(**p) == named)
                .map(|p| (hashed(*p), to.get(p).map(|v| word(*p, *v))))
                .collect();
            let wipe = y.is_none() || x.is_none();
            storage.insert(
                key(*i),
                ContractChange {
                    wipe,
                    slots: if y.is_none() { BTreeMap::new() } else { slots },
                },
            );
        }
        let header = Header {
            number: n,
            hash: if tag.is_empty() {
                hash(n)
            } else {
                keccak256(format!("{tag} {n}"))
            },
            parent: self.blocks.last().map_or(hash(S), |b| b.header.hash),
            state_root: root_of(&accounts(&state, n), &self.prefixes),
            slot: n,
        };
        self.blocks.push(Block {
            header,
            state,
            storage,
            edits,
            codes,
        });
    }
}

impl Source for Chain {
    fn finalized(&mut self) -> Result<u64> {
        ensure!(!self.down, "the node is down");
        Ok(self.tip().saturating_sub(self.lag).max(S))
    }
    fn head(&mut self) -> Result<u64> {
        ensure!(!self.down, "the node is down");
        Ok(self.tip())
    }
    fn header(&mut self, n: u64) -> Result<Header> {
        ensure!(n > S, "the base's header");
        self.blocks
            .get((n - S - 1) as usize)
            .map(|b| b.header.clone())
            .ok_or_else(|| anyhow!("no block {n}"))
    }
    fn changes(&mut self, h: &Header) -> Result<Vec<(B256, Edit)>> {
        let b = &self.blocks[(h.number - S - 1) as usize];
        assert_eq!(b.header, *h);
        let roots = self.tries.as_mut().unwrap().apply(h, &b.storage)?;
        for (i, slots) in &b.state {
            if let Some(r) = roots.get(&key(*i)) {
                assert_eq!(*r, storage_root(slots), "contract {i} at {}", h.number);
            }
        }
        self.codes = b.codes.clone();
        Ok(b.edits.clone())
    }
    fn finalize(&mut self, n: u64, hash: B256) -> Result<()> {
        self.tries.as_mut().unwrap().finalize(n, hash)
    }
    fn tries(&self) -> Option<&Tries> {
        self.tries.as_ref()
    }
    fn codes(&mut self) -> Vec<(B256, Vec<u8>)> {
        std::mem::take(&mut self.codes)
    }
}

/// The storage database at the base block, its forms listed.
fn store(path: &Path, base: &State) -> Store {
    let store = Store::open(path, 1 << 24).unwrap();
    let changes: Changes = base
        .iter()
        .map(|(i, s)| {
            (
                key(*i),
                ContractChange {
                    wipe: false,
                    slots: sorted(s).into_iter().map(|(k, v)| (k, Some(v))).collect(),
                },
            )
        })
        .collect();
    let layer = store.view(&[]).apply(&changes).unwrap();
    store.commit_block(&layer, S, hash(S)).unwrap();
    assert!(store.seed_forms().unwrap().is_some());
    assert_eq!(store.seed_forms().unwrap(), None, "once");
    store
}

struct Setup {
    dir: PathBuf,
    chain: Chain,
    out: Records,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn slots(from: u64, to: u64, v: u64) -> Slots {
    (from..to).map(|p| (p, v)).collect()
}

impl Setup {
    /// The base: its records, account and storage, and a chain of no blocks.
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("state1-sfollow-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let base: State = [
            (0, slots(0, 5, 1)),
            (1, slots(0, 25, 2)),
            (2, slots(0, 300, 3)),
            (4, slots(0, 150, 4)),
            (5, Slots::new()),
        ]
        .into();
        let prefixes: BTreeSet<u32> = (0..8).map(|i| prefix_of(&key(i))).collect();
        assert_eq!(prefixes.len(), 8);
        let all: Vec<Entry> = accounts(&base, S).into_iter().collect();
        let empty: Vec<u32> = prefixes
            .iter()
            .copied()
            .filter(|p| !all.iter().any(|(k, _)| prefix_of(k) == *p))
            .collect();
        let synthetic = testkit::mainnet(CHAIN, S, hash(S), &all, &empty, &[]);
        let mut out = Records(synthetic.records.into_iter().collect());
        let store = store(&dir.join("s.redb"), &base);
        for p in &prefixes {
            base_objects(&store, *p, p + 1, || true, &mut |o| {
                let (id, rec) = record(CHAIN, S, &o)?;
                out.put(id, rec)
            })
            .unwrap();
        }
        Self {
            dir,
            chain: Chain {
                base,
                prefixes,
                blocks: vec![],
                lag: 70,
                tries: Some(Tries::with_slices(store).unwrap()),
                down: false,
                codes: vec![],
            },
            out,
        }
    }

    fn copy(&self) -> MemCopy {
        let mut by: BTreeMap<u32, Vec<Entry>> = BTreeMap::new();
        for (k, a) in accounts(&self.chain.base, S) {
            by.entry(prefix_of(&k)).or_default().push((k, a));
        }
        let tops = self
            .chain
            .prefixes
            .iter()
            .map(|p| {
                let b =
                    bucket(CHAIN, S, Cut::Mainnet, *p, by.get(p).map_or(&[][..], |v| v)).unwrap();
                (
                    *p,
                    [
                        ref_bytes(&b.tops[0]).unwrap(),
                        ref_bytes(&b.tops[1]).unwrap(),
                    ],
                )
            })
            .collect();
        MemCopy {
            buckets: MemBuckets(by),
            refs: mem_refs(&upper(&tops, &[])),
            base: S,
            block: (S, hash(S)),
        }
    }

    fn side(&self, name: &str) -> StorageSlices {
        StorageSlices::open(&self.dir.join(name), CHAIN, S).unwrap()
    }

    /// Blocks up to `to`, by [`evolve`].
    fn grow(&mut self, to: u64, tag: &str) {
        while self.chain.tip() < to {
            let n = self.chain.tip() + 1;
            let s = evolve(self.chain.state(n - 1), n - S);
            self.chain.push(s, tag);
        }
    }

    /// [`Self::grow`], with contract 7: slots that share their first two nibbles, and at
    /// every other block one that shares neither, which splits the extension above them: the
    /// rules differ in what they write below it.
    fn grow_toggling(&mut self, to: u64) {
        let of = |x| (0..).filter(move |p| hashed(*p)[0] == x);
        let cluster: Slots = of(0x11).take(200).map(|p| (p, p + 1)).collect();
        while self.chain.tip() < to {
            let n = self.chain.tip() + 1;
            let mut s = evolve(self.chain.state(n - 1), n - S);
            let mut c = cluster.clone();
            if n.is_multiple_of(2) {
                c.insert(of(0x22).next().unwrap(), 1);
            }
            s.insert(7, c);
            self.chain.push(s, "");
        }
    }

    /// One block that fills a contract with so many slots that its section of a slice takes
    /// other chunk counts by the two searches.
    fn burst(&mut self) {
        let n = self.chain.tip() + 1;
        let mut s = evolve(self.chain.state(n - 1), n - S);
        s.get_mut(&5).unwrap().extend(slots(10_000, 16_000, n));
        self.chain.push(s, "");
    }

    /// Runs the backfill's own steps over the chain's blocks up to `to`, with a stop after
    /// each 20th block's commit, before its slices are made.
    fn backfill(&mut self, store: &Store, side: &mut StorageSlices, to: u64) {
        self.backfill_until(store, side, to, to);
    }

    /// [`Self::backfill`], left at block `end` for good.
    fn backfill_until(&mut self, store: &Store, side: &mut StorageSlices, to: u64, end: u64) {
        let mut stops = 0;
        loop {
            let mut hook = Slices::start(store, side, (CHAIN, S), to, &mut self.out).unwrap();
            let from = store.block().unwrap().unwrap();
            if from == end {
                break;
            }
            for b in &self.chain.blocks[(from - S) as usize..(end - S) as usize] {
                let h = &b.header;
                let block = Fetched {
                    number: h.number,
                    hash: h.hash,
                    parent: h.parent,
                    changes: b.storage.clone(),
                    codes: b.codes.clone(),
                };
                let mut layer = store.view(&[]).apply(&block.changes).unwrap();
                hook.before(&store.view(&[]), &mut layer, &block).unwrap();
                store.commit_block(&layer, h.number, h.hash).unwrap();
                if h.number.is_multiple_of(20) {
                    stops += 1;
                    break;
                }
                hook.after(store, &block).unwrap();
            }
        }
        assert!(stops > 1);
    }

    fn run(&mut self, f: &mut Follower<MemCopy>) {
        while f.step(&mut self.chain, &mut self.out).unwrap() {}
    }

    /// Reads slots of every contract at block `n`: those at the edges of what each held.
    fn check(&self, n: u64) {
        let b = &self.chain.blocks[(n - S - 1) as usize];
        let mut fetch = |id: B256| {
            self.out
                .0
                .get(&id)
                .cloned()
                .ok_or_else(|| anyhow!("no record {id}"))
        };
        let v = OpenVersion::open(CHAIN, b.header.state_root, &mut fetch).unwrap();
        for i in 0..8 {
            let got = v.account(&key(i), &mut fetch).unwrap();
            let want = b.state.get(&i).map(|s| account(i, s, n));
            assert_eq!(got, want, "contract {i} at {n}");
            let (Some(a), Some(s)) = (got, b.state.get(&i)) else {
                continue;
            };
            let some = s.keys().step_by(s.len() / 9 + 1).copied();
            for p in some.chain([0, 7, 24, 30, 149, 299, 5000]) {
                let want = s
                    .get(&p)
                    .map_or(U256::ZERO, |v| U256::from_be_slice(&word(p, *v)));
                let got = v
                    .slot(&key(i), &a, &pos(p), &mut fetch)
                    .unwrap_or_else(|e| panic!("contract {i}, slot {p} at {n}: {e:#}"));
                assert_eq!(got, want, "contract {i}, slot {p} at {n}");
            }
            // The code, once a block brought it.
            if !self.chain.base.contains_key(&i) {
                let id = ethswarm_verify::state1::storage::id::code(CHAIN, &a.code_hash);
                let got = v.code(&a, &mut fetch).unwrap();
                // Packed from the start, only the one of 9,000 bytes has a record.
                let has = self.out.0.contains_key(&id);
                match v.codes_from {
                    None => assert!(has, "contract {i}"),
                    Some(from) if from == S + 1 => assert_eq!(has, i == 3, "contract {i}"),
                    Some(_) => {}
                }
                match got {
                    Code::Inline(c) => assert_eq!(c, code(i), "contract {i} at {n}"),
                    _ => assert_eq!(i, 3, "the code of contract {i} at {n}"),
                }
            }
        }
    }
}

/// The state after block `n` (counted from the base) over the one before it.
fn evolve(before: &State, n: u64) -> State {
    let mut s = before.clone();
    // Small, a slot changed or cleared at a time.
    if n.is_multiple_of(2) {
        s.get_mut(&0).unwrap().insert(n % 9, n);
    } else {
        s.get_mut(&0).unwrap().remove(&(n % 9));
    }
    // Grows out of small, and on.
    s.get_mut(&1)
        .unwrap()
        .extend(slots(25 + 6 * n, 31 + 6 * n, n));
    // Large, two slots a block, and cut down to a few slots at block 40; it grows back.
    let c = s.get_mut(&2).unwrap();
    if n == 40 {
        c.retain(|p, _| *p < 12);
    }
    c.insert(n * 7 % 300, n);
    c.insert(5000 + n, n);
    // Created at 10, gone at 50, created again at 100; it holds slots from its second block.
    match n {
        10 | 100 => {
            s.insert(3, Slots::new());
        }
        50 => {
            s.remove(&3);
        }
        _ => {
            if let Some(c) = s.get_mut(&3) {
                c.extend(slots(3 * n, 3 * n + 3, n));
            }
        }
    }
    // Large, emptied at 90, its account left.
    if n == 90 {
        s.get_mut(&4).unwrap().clear();
    } else if n < 90 {
        s.get_mut(&4).unwrap().insert(n % 150, n);
    }
    // Untouched for long, then a lot at once.
    if n == 77 {
        s.get_mut(&5).unwrap().extend(slots(0, 250, n));
    }
    s
}

#[test]
fn the_follower_publishes_storage_through_reorgs_finality_and_a_stop() {
    let mut t = Setup::new("all");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    t.grow(S + 120, "");
    t.run(&mut f);
    assert_eq!((f.tip().0, f.copy.block.0), (S + 120, S + 50));
    // A reorganization of the last four blocks.
    t.chain.blocks.truncate(116);
    t.grow(S + 130, "fork");
    t.run(&mut f);
    assert_eq!(f.tip().1, t.chain.blocks[129].header.hash);
    for n in [
        1, 9, 11, 39, 40, 41, 49, 50, 64, 77, 90, 91, 100, 116, 117, 130,
    ] {
        t.check(S + n);
    }
    // A stop, and one more between the storage database's commit and the working copy's.
    drop(f.storage);
    let copy = f.copy;
    let next = t.chain.blocks[60].header.clone();
    assert_eq!(next.number, copy.block.0 + 1);
    let kept = Kept {
        storage: f_diff(&t, &next).clone(),
        codes: small(&t.chain.blocks[60].codes),
    };
    t.side("slices").keep(next.number, &kept).unwrap();
    t.chain
        .tries
        .as_mut()
        .unwrap()
        .finalize(next.number, next.hash)
        .unwrap();
    let mut f = Follower::open(&dir, copy, Some(t.side("slices")), &mut t.out).unwrap();
    t.grow(S + 270, "");
    t.run(&mut f);
    assert_eq!(f.copy.block.0, S + 200);
    assert!(f.state.stored.contains_key(&(7, 256)));
    for n in [61, 128, 192, 193, 200, 256, 270] {
        t.check(S + n);
    }

    // The backfill over the same final blocks: the same slices (the sink refuses other
    // bytes under one identifier), the same database, the same forms.
    let other = store(&t.dir.join("b.redb"), &t.chain.base);
    let mut side = t.side("backfill");
    let sent = t.out.0.len();
    t.backfill(&other, &mut side, S + 200);
    assert_eq!(t.out.0.len(), sent, "no slice the follower did not write");
    // Of the follower's slices, those in the cover of the last block.
    drop(f.storage);
    let ours = t.side("slices").stored();
    let stored = side.stored();
    assert!(!stored.is_empty());
    for (at, slice) in &stored {
        assert_eq!(ours.get(at), Some(slice), "slice {at:?}");
    }
    let ours = t.chain.tries.as_ref().unwrap().store();
    for i in 0..8 {
        assert_eq!(
            ours.view(&[]).form(&key(i)).unwrap(),
            other.view(&[]).form(&key(i)).unwrap(),
            "contract {i}"
        );
    }
}

/// Issue 228: the rule for unchanged subtrees is taken only when asked for, from the first
/// block no earlier run can have sent, and then for good. The test's sink refuses a record sent
/// twice with different bytes.
#[test]
fn held_nodes_are_reused_only_once_asked_for_and_never_in_a_slice_sent_before() {
    let from = |t: &Setup| {
        ["work/follow.json", "slices/slices.json"].map(|p| {
            let v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(t.dir.join(p)).unwrap()).unwrap();
            v.get("reuse_from").map(|n| n.as_u64().unwrap())
        })
    };
    let run = |name: &str, switch: bool| {
        let mut t = Setup::new(name);
        let dir = t.dir.join("work");
        let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
        t.grow_toggling(S + 80);
        t.run(&mut f);
        let tip = f.tip().0;
        assert!(tip > f.copy.block.0 + 1, "a head that is sent again");
        assert_eq!(from(&t), [None, None], "not asked for");
        let mut want = [None, None];
        for (to, ask) in [(86, switch), (92, false), (98, switch)] {
            drop(f.storage);
            f = Follower::open(&dir, f.copy, Some(t.side("slices")), &mut t.out).unwrap();
            if ask {
                f.reuse_held_nodes().unwrap();
                want = [Some(tip + 2), None];
            }
            t.grow_toggling(S + to);
            t.run(&mut f);
            assert_eq!(from(&t), want, "later starts move nothing");
            t.check(S + to);
        }
        t.out.0.len()
    };
    let (old, new) = (run("reuse-off", false), run("reuse-on", true));
    assert!(new < old, "{new} records with the switch, {old} without");
}

/// The same for a backfill, whose stops are after a block's commit, before its slices.
#[test]
fn a_backfill_reuses_held_nodes_from_the_block_after_the_next() {
    let mut t = Setup::new("reuse-backfill");
    t.grow_toggling(S + 150);
    let other = store(&t.dir.join("backfill.redb"), &t.chain.base);
    let mut side = t.side("backfill");
    t.backfill_until(&other, &mut side, S + 150, S + 40);
    assert_eq!(
        side.rules(u64::MAX).reuse,
        Reuse::SameParent,
        "not asked for"
    );
    let merged = side.merged().0;
    side.reuse_held_nodes().unwrap();
    drop(side);
    let mut side = t.side("backfill");
    assert_eq!(side.rules(merged + 1).reuse, Reuse::SameParent);
    assert_eq!(side.rules(merged + 2).reuse, Reuse::SamePath);
    t.backfill(&other, &mut side, S + 150);
    side.reuse_held_nodes().unwrap();
    assert_eq!(
        side.rules(merged + 1).reuse,
        Reuse::SameParent,
        "never moves"
    );

    // A follower takes over: the block the backfill may have cut goes by the backfill's rule.
    let (handed, backfill) = side.handover();
    let own = Switches::default();
    let past = Past {
        handed,
        backfill,
        own,
    };
    assert_eq!(past.rules(S + 151).reuse, Reuse::SamePath);
    assert_eq!(past.rules(S + 152).reuse, Reuse::SameParent);
}

fn small(codes: &[(B256, Vec<u8>)]) -> Codes {
    let small = codes.iter().filter(|(_, c)| c.len() <= 255);
    small.cloned().collect()
}

/// Many small codes in one block, as one transaction with a list of EIP-7702 delegations
/// makes them: the follower stores them in proportion to their bytes, not one by one.
#[test]
fn many_small_codes_in_a_block_cost_their_bytes() {
    let mut t = Setup::new("delegations");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    f.pack_codes().unwrap();
    t.grow(S + 1, "");
    t.run(&mut f);
    let mut cost = |t: &mut Setup, codes: Vec<(B256, Vec<u8>)>| {
        let before = t.out.0.len();
        let to = t.chain.tip() + 2;
        t.grow(to, "");
        t.chain.blocks[(to - 1 - S - 1) as usize].codes = codes;
        t.run(&mut f);
        t.out.0.len() - before
    };
    let plain = cost(&mut t, vec![]);
    let codes: Vec<(B256, Vec<u8>)> = (0..1000u64)
        .map(|i| {
            let target = keccak256(i.to_be_bytes());
            let code = [&[0xef, 1, 0], &target[..20]].concat();
            (keccak256(&code), code)
        })
        .collect();
    let many = cost(&mut t, codes.clone());
    // 170 to a leaf: 6 leaves, and an index in place of the empty root, in the one slice that
    // ends at the block. A code record each took 1,000 more.
    assert_eq!(many, plain + 6);
    // Each is found, at the block and after merges.
    let at = t.chain.tip() - 1;
    t.grow(at + 200, "");
    while f.step(&mut t.chain, &mut t.out).unwrap() {}
    for n in [at, at + 1, at + 9, at + 200] {
        t.check(n);
        let root = t.chain.blocks[(n - S - 1) as usize].header.state_root;
        let mut fetch = |id: B256| t.out.0.get(&id).cloned().ok_or_else(|| anyhow!("no {id}"));
        let v = OpenVersion::open(CHAIN, root, &mut fetch).unwrap();
        for (h, c) in codes.iter().step_by(37) {
            let a = Account {
                code_hash: *h,
                ..account(0, &Slots::new(), 1)
            };
            assert_eq!(v.code(&a, &mut fetch).unwrap(), Code::Inline(c.clone()));
        }
    }
}

/// A diff file gives back its contracts and its codes, and merged codes are those of both.
#[test]
fn a_diff_file_holds_the_small_codes_too() {
    let t = Setup::new("codes-file");
    let some = |r: std::ops::Range<u8>| -> Codes {
        r.map(|i| vec![i; i as usize + 1])
            .map(|c| (keccak256(&c), c))
            .collect()
    };
    let contract = ContractDiff {
        start: Form::Small,
        end: Form::Large(8),
        gone: false,
        slots: [(B256::repeat_byte(1), (U256::ZERO, U256::from(7)))].into(),
    };
    let storage = StorageDiff::from([(B256::repeat_byte(2), contract)]);
    let path = t.dir.join("one");
    // The last one, with both, is changed below.
    for (storage, codes) in [
        (storage.clone(), some(0..255)),
        (StorageDiff::new(), Codes::new()),
        (StorageDiff::new(), some(3..5)),
        (storage, some(3..5)),
    ] {
        let kept = Kept { storage, codes };
        sd::write(
            &path,
            stream(&kept.storage),
            Some(sd::code_stream(&kept.codes)),
        )
        .unwrap();
        assert_eq!(sd::read(&path).unwrap(), kept);
        // The file from before the codes, which has none and starts with a contract or 0.
        let old = t.dir.join("old");
        sd::write(&old, stream(&kept.storage), None).unwrap();
        assert!(std::fs::read(&old).unwrap()[0] < 2);
        let read = sd::read(&old).unwrap();
        assert_eq!((read.storage, read.codes), (kept.storage, Codes::new()));
    }
    let (a, b) = (some(0..90), some(40..200));
    let both: Codes = sd::merged_codes(sd::code_stream(&a), sd::code_stream(&b))
        .collect::<Result<_>>()
        .unwrap();
    assert_eq!(both, some(0..200));
    assert_eq!(both, sd::union_codes([&a, &b]));
    // One changed byte, the offset's among them, is refused.
    let good = std::fs::read(&path).unwrap();
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 1;
        std::fs::write(&path, bad).unwrap();
        assert!(DiffFile::open(&path, &|| Ok(())).is_err(), "byte {i}");
    }
}

/// The switch: a follower that wrote a record for every code goes on packing them, from the
/// first block above its copy on, over the slices it had. Nothing is stored twice (the sink
/// refuses other bytes under one identifier), and codes of both times are read.
#[test]
fn a_follower_goes_on_packing_codes_where_it_stood() {
    let mut t = Setup::new("switch");
    let dir = t.dir.join("work");
    let small_code = |n: u64| {
        let c = [&[0xef, 1, 0], &keccak256(n.to_be_bytes())[..20]].concat();
        (keccak256(&c), c)
    };
    // Each block brings a small code of its own.
    let grow = |t: &mut Setup, to: u64, tag: &str| {
        while t.chain.tip() < to {
            let n = t.chain.tip() + 1;
            t.grow(n, tag);
            t.chain.blocks.last_mut().unwrap().codes.push(small_code(n));
        }
    };
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    grow(&mut t, S + 135, "");
    t.run(&mut f);
    assert_eq!(f.copy.block.0, S + 65);
    drop(f.storage);
    let copy = f.copy;
    let mut f = Follower::open(&dir, copy, Some(t.side("slices")), &mut t.out).unwrap();
    f.pack_codes().unwrap();
    // The blocks it had sent, a fork of the last, and on until merges hold both times.
    t.chain.blocks.truncate(133);
    grow(&mut t, S + 330, "fork");
    t.run(&mut f);
    assert!(f.state.stored.contains_key(&(7, 256)));
    // Another start, without the option, goes on so.
    drop(f.storage);
    let copy = f.copy;
    let mut f = Follower::open(&dir, copy, Some(t.side("slices")), &mut t.out).unwrap();
    grow(&mut t, S + 340, "");
    t.run(&mut f);
    let switch = S + 66;
    let read = |t: &Setup, n: u64, from: Option<u64>| {
        t.check(n);
        let root = t.chain.blocks[(n - S - 1) as usize].header.state_root;
        let mut fetch = |id: B256| {
            let rec = t.out.0.get(&id).cloned();
            rec.ok_or_else(|| anyhow!("no {id}"))
        };
        let v = OpenVersion::open(CHAIN, root, &mut fetch).unwrap();
        assert_eq!(v.codes_from, from, "block {n}");
        let some = (S + 1..=n).step_by(7);
        for b in some.chain([switch - 1, switch, n]).filter(|b| *b <= n) {
            let (h, c) = small_code(b);
            let a = Account {
                code_hash: h,
                ..account(0, &Slots::new(), 1)
            };
            let got = v.code(&a, &mut fetch);
            let got = got.unwrap_or_else(|e| panic!("the code of {b} at {n}: {e:#}"));
            assert_eq!(got, Code::Inline(c));
        }
    };
    // The versions sent before the switch keep their bytes, those of the fork's two blocks
    // too, whose states are the ones sent.
    for n in [S + 60, S + 100, S + 134] {
        read(&t, n, None);
    }
    for n in [S + 136, S + 200, S + 330, S + 340] {
        read(&t, n, Some(switch));
    }
    // One of a block after the switch that was not sent before it has no record.
    let id = |n| ethswarm_verify::state1::storage::id::code(CHAIN, &small_code(n).0);
    assert!(t.out.0.contains_key(&id(S + 135)));
    assert!(!t.out.0.contains_key(&id(S + 136)));
    // Slices made again know nothing of the switch, and another one is refused while head
    // slices of the first can be built again.
    let mut again = t.side("again");
    let other = store(&t.dir.join("again.redb"), &t.chain.base);
    let copy = f.copy;
    let end = copy.block.0;
    t.backfill(&other, &mut again, end);
    let mut f = Follower::open(&dir, copy, Some(again), &mut t.out).unwrap();
    let e = format!("{:#}", f.pack_codes().expect_err("refused"));
    assert!(
        e.contains(&format!("until block {} is final", S + 341)),
        "{e}"
    );
    // It goes on in the old format until then, and packs again.
    grow(&mut t, S + 411, "");
    t.run(&mut f);
    assert_eq!(f.copy.block.0, S + 341);
    drop(f.storage);
    let copy = f.copy;
    let mut f = Follower::open(&dir, copy, Some(t.side("again")), &mut t.out).unwrap();
    f.pack_codes().unwrap();
    grow(&mut t, S + 420, "");
    t.run(&mut f);
    read(&t, S + 340, Some(switch));
    read(&t, S + 411, None);
    read(&t, S + 420, Some(S + 342));
}

/// The storage slices take the cheapest chunk counts with the accounts': from the block a
/// follower, or a backfill, was told at, the ones before it as they were sent.
#[test]
fn the_storage_slices_take_the_cheapest_counts_when_told() {
    let mut t = Setup::new("counts");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    t.grow(S + 100, "");
    t.run(&mut f);
    drop(f.storage);
    let mut f = Follower::open(&dir, f.copy, Some(t.side("slices")), &mut t.out).unwrap();
    f.take_cheapest_counts().unwrap();
    assert_eq!(f.state.cheapest_from, Some(S + 102));
    t.grow(S + 109, "");
    t.burst();
    t.grow(S + 200, "");
    t.run(&mut f);
    for n in [1, 64, 99, 100, 101, 102, 128, 150, 192, 200] {
        t.check(S + n);
    }

    // A backfill told at the base: from its second block on. Its records are its own.
    let to = S + 130;
    let run = |t: &mut Setup, name: &str, cheapest: bool| {
        let db = store(&t.dir.join(format!("{name}.redb")), &t.chain.base);
        let mut side = t.side(name);
        if cheapest {
            side.take_cheapest_counts().unwrap();
            side.take_cheapest_counts().unwrap();
        }
        assert_eq!(side.rules(S + 1).search, Search::FirstFit);
        let after = [Search::FirstFit, Search::Cheapest][cheapest as usize];
        assert_eq!(side.rules(S + 2).search, after);
        let kept = std::mem::take(&mut t.out);
        t.backfill(&db, &mut side, to);
        std::mem::replace(&mut t.out, kept).0
    };
    let first_fit = run(&mut t, "first", false);
    let cheapest = run(&mut t, "cheapest", true);
    assert!(cheapest.len() < first_fit.len());
    // Not handed over at a block whose cover it does not hold, and nothing is noted then.
    let mut side = t.side("cheapest");
    assert!(side.hand_over(to - 1).is_err());
    assert!(!side.is_handed());
    side.hand_over(to + 1).unwrap();
    drop(side);
    let side = t.side("cheapest");
    assert!(side.is_handed());
    let cheapest = Switches {
        cheapest_from: Some(S + 2),
        reuse_from: None,
    };
    assert_eq!(side.handover(), (to + 1, cheapest));
}

/// Issue 252: the slices directory of a follower that took over from a backfill with one switch
/// and took another itself is lost. One made again without them is refused, before anything is
/// sent; one made like the follower's is the same bytes (the sink refuses others), and it goes
/// on there.
#[test]
fn a_lost_slices_directory_is_made_again_by_the_same_switches() {
    let mut t = Setup::new("lost");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), None, &mut t.out).unwrap();
    let (at, handed) = (S + 60, S + 61);
    t.grow_toggling(S + 20);
    t.burst();
    t.grow_toggling(at);
    // The first block of the head, which stays with the backfill's search.
    t.burst();
    t.grow_toggling(at + 70);
    t.run(&mut f);
    assert_eq!(f.copy.block.0, at);
    assert!(storage_past(&dir).is_err(), "no storage yet");
    let make = |t: &mut Setup, name: &str, to: u64, how: &dyn Fn(&mut StorageSlices)| {
        let db = store(&t.dir.join(format!("{name}.redb")), &t.chain.base);
        let mut side = t.side(name);
        how(&mut side);
        t.backfill(&db, &mut side, to);
        (db, side)
    };
    let (db, side) = make(&mut t, "slices", at, &|s| s.take_cheapest_counts().unwrap());
    t.chain.tries = Some(Tries::with_slices(db).unwrap());
    let mut f = Follower::open(&dir, f.copy, Some(side), &mut t.out).unwrap();
    f.reuse_held_nodes().unwrap();
    let own = f.state.reuse_from;
    t.grow_toggling(at + 150);
    t.run(&mut f);
    let n = f.copy.block.0;
    assert_eq!(n, at + 80);
    assert!(own.is_some_and(|b| (handed..n + 1).contains(&b)), "{own:?}");
    drop(f.storage);
    let past = storage_past(&dir).unwrap();
    let backfill = Switches {
        cheapest_from: Some(S + 2),
        reuse_from: None,
    };
    let after = Switches {
        cheapest_from: None,
        reuse_from: own,
    };
    assert_eq!(
        (past.handed, past.backfill, past.own),
        (handed, backfill, after)
    );

    // Made again without the switches, or with the backfill's alone: other bytes.
    let mut copy = f.copy;
    let kept = std::mem::take(&mut t.out);
    let plain = make(&mut t, "plain", n, &|_| ());
    t.out = Records(HashMap::new());
    let one = make(&mut t, "one", n, &|s| s.take_cheapest_counts().unwrap());
    t.out = kept;
    for (_, side) in [plain, one] {
        let mut f = Follower::open(&dir, copy, Some(side), &mut t.out).unwrap();
        let sent = t.out.0.len();
        let e = loop {
            if let Err(e) = f.step(&mut t.chain, &mut t.out) {
                break format!("{e:#}");
            }
        };
        assert!(e.contains("--switches-of"), "{e}");
        assert_eq!(t.out.0.len(), sent);
        let side = f.storage.take().unwrap();
        assert!(!side.is_handed(), "nothing noted");
        copy = f.copy;
    }

    let (_, mut side) = make(&mut t, "again", n, &|s| s.make_like(past).unwrap());
    assert!(side.take_cheapest_counts().is_err());
    side.make_like(past).unwrap();
    let mut f = Follower::open(&dir, copy, Some(side), &mut t.out).unwrap();
    t.grow_toggling(at + 200);
    t.run(&mut f);
    assert_eq!(storage_past(&dir).unwrap(), past);
    // The first head it had published keeps its versions, without storage.
    for b in [at + 71, n, n + 1, at + 200] {
        t.check(b);
    }
}

/// The state files of a follower of a build that noted no hand-over: it goes on in its own
/// slices directory, and in one made again by its switches, with the same bytes. A follower
/// that published no storage takes neither.
#[test]
fn a_follower_of_an_older_build_goes_on() {
    let mut t = Setup::new("unnoted");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    t.grow_toggling(S + 130);
    t.run(&mut f);
    let n = f.copy.block.0;
    drop(f.storage);
    let strip = |path: std::path::PathBuf| {
        let mut v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for k in ["handed", "notes_handed"] {
            v.as_object_mut().unwrap().remove(k);
        }
        std::fs::write(&path, v.to_string()).unwrap();
    };
    strip(dir.join("follow.json"));
    strip(t.dir.join("slices/slices.json"));
    let past = storage_past(&dir).unwrap();
    assert_eq!((past.handed, past.backfill), (0, Switches::default()));
    let db = store(&t.dir.join("again.redb"), &t.chain.base);
    let mut side = t.side("again");
    side.make_like(past).unwrap();
    t.backfill(&db, &mut side, n);

    // Not for a follower that has published accounts only.
    let other = t.dir.join("other");
    let mut o = Follower::open(&other, t.copy(), None, &mut t.out).unwrap();
    o.state.stored.clear();
    let e = super::follow::handover(&o.state, &side, false).unwrap_err();
    assert!(format!("{e:#}").contains("made for another"), "{e:#}");

    // Its own directory, with a switch it takes now; then the one made again.
    let mut f = Follower::open(&dir, f.copy, Some(t.side("slices")), &mut t.out).unwrap();
    f.reuse_held_nodes().unwrap();
    t.grow_toggling(S + 190);
    t.run(&mut f);
    assert!(f.state.handed.is_some());
    let own = f.storage.take().unwrap();
    assert!(own.went_on());
    let e = super::follow::handover(&o.state, &own, false).unwrap_err();
    assert!(format!("{e:#}").contains("another follower"), "{e:#}");
    t.backfill(&db, &mut side, f.copy.block.0);
    let mut f = Follower::<MemCopy>::open(&dir, f.copy, Some(side), &mut t.out).unwrap();
    // Handed over, but no block finished there yet.
    let side = f.storage.as_mut().unwrap();
    side.hand_over(f.copy.block.0 + 1).unwrap();
    assert!(!side.went_on());
    let e = super::follow::handover(&o.state, side, false).unwrap_err();
    assert!(format!("{e:#}").contains("another follower"), "{e:#}");
    t.grow_toggling(S + 220);
    t.run(&mut f);
    for b in [S + 1, n, S + 190, S + 220] {
        t.check(b);
    }
}

/// A directory of a build that did not note a follower's writing from it takes no switch; a new
/// one does.
#[test]
fn an_older_builds_slices_directory_takes_no_switch() {
    let mut t = Setup::new("older");
    t.grow(S + 41, "");
    let db = store(&t.dir.join("b.redb"), &t.chain.base);
    let mut side = t.side("slices");
    t.backfill(&db, &mut side, S + 41);
    drop(side);
    let path = t.dir.join("slices/slices.json");
    let file = std::fs::read_to_string(&path).unwrap();
    assert!(file.contains(",\"notes_handed\":true"));
    std::fs::write(&path, file.replace(",\"notes_handed\":true", "")).unwrap();
    let mut side = t.side("slices");
    assert!(side.take_cheapest_counts().is_err());
    assert!(side.reuse_held_nodes().is_err());
    drop(side);
    std::fs::write(&path, file).unwrap();
    t.side("slices").take_cheapest_counts().unwrap();
    // At the base too: head slices may have been sent from there.
    t.side("base").take_cheapest_counts().unwrap();
    let path = t.dir.join("base/slices.json");
    let file = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, file.replace(",\"notes_handed\":true", "")).unwrap();
    let mut side = t.side("base");
    assert!(side.reuse_held_nodes().is_err());
    let past = Past {
        handed: 0,
        backfill: Switches::default(),
        own: Switches::default(),
    };
    assert!(side.make_like(past).is_err());
}

/// While the merge at block 256 (level 7) is held back, the head goes on: its blocks are
/// published and read, through a reorganization, and none is finalized. A stop in the middle
/// loses no more than the merge, which is made again with the same bytes; then the blocks
/// that became final meanwhile are, and the slice takes its halves' place.
#[test]
fn the_head_goes_on_while_a_merge_runs() {
    beside("beside", false);
}

/// The same with the small codes packed, the cheapest chunk counts and the held nodes reused:
/// the merge on its thread goes by the same switches as the head.
#[test]
fn the_head_goes_on_while_a_merge_runs_by_the_new_rules() {
    beside("beside-switched", true);
}

fn beside(name: &str, switched: bool) {
    let mut t = Setup::new(name);
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    if switched {
        f.pack_codes().unwrap();
        f.take_cheapest_counts().unwrap();
        f.reuse_held_nodes().unwrap();
    }
    // The merge's first record waits, and a step next to not at all.
    f.pace = Pace::held();
    f.turn = Duration::from_millis(1);
    let merge = 256;
    t.grow(merge + 70, "");
    let to_tip = |t: &mut Setup, f: &mut Follower<MemCopy>| {
        let mut idle = 0;
        // Steps at the tip while the merge waits: a few, to see it stay.
        while idle < 5 {
            assert!(f.step(&mut t.chain, &mut t.out).unwrap());
            idle = if f.tip().1 == t.chain.blocks.last().unwrap().header.hash
                && f.merging().is_some()
            {
                idle + 1
            } else {
                0
            };
        }
    };
    to_tip(&mut t, &mut f);
    assert_eq!(f.merging().unwrap().0, merge);
    assert_eq!((f.copy.block.0, f.tip().0), (merge, merge + 70));
    t.grow(merge + 100, "");
    to_tip(&mut t, &mut f);
    t.chain.blocks.truncate((merge + 95 - S) as usize);
    t.grow(merge + 140, "fork");
    to_tip(&mut t, &mut f);
    assert_eq!((f.copy.block.0, f.tip().0), (merge, merge + 140));
    assert!(!f.state.stored.contains_key(&(7, merge)));
    assert_eq!(f.state.merged, merge - 1);
    for n in [
        merge,
        merge + 1,
        merge + 71,
        merge + 96,
        merge + 128,
        merge + 140,
    ] {
        t.check(n);
    }

    // A stop: the merge's thread ends with the follower, and the directories are free.
    let copy = f.copy.clone();
    drop(f);
    assert_eq!(Arc::strong_count(&copy), 1);
    let mut f = Follower::open(&dir, copy, Some(t.side("slices")), &mut t.out).unwrap();
    f.pace = Pace::held();
    f.turn = Duration::from_millis(1);
    to_tip(&mut t, &mut f);
    assert_eq!((f.copy.block.0, f.tip().0), (merge, merge + 140));

    // The node fails: the merge stays, and so do the blocks above it.
    t.chain.down = true;
    for _ in 0..5 {
        assert!(f.step(&mut t.chain, &mut t.out).unwrap());
    }
    assert_eq!((f.merging().unwrap().0, f.tip().0), (merge, merge + 140));
    t.chain.down = false;

    // The chain's head too far above the copy: the head waits, so the merge goes out at once.
    f.max_above = 141;
    t.grow(merge + 141, "fork");
    to_tip(&mut t, &mut f);
    assert_eq!(f.tip().0, merge + 141);
    t.grow(merge + 142, "fork");

    // The merge let go: it ends, and the blocks final by now are finalized one by one while
    // new blocks still come first.
    while f.merging().is_some() {
        assert_eq!(f.tip().0, merge + 141);
        f.step(&mut t.chain, &mut t.out).unwrap();
    }
    assert_eq!((f.copy.block.0, f.tip().0), (merge, merge + 141));
    assert_eq!(f.state.merged, merge);
    assert!(f.state.stored[&(7, merge)].m7.is_some());
    for i in 1..=10 {
        t.grow(merge + 141 + i, "fork");
        for _ in 0..2 {
            assert!(f.step(&mut t.chain, &mut t.out).unwrap());
        }
        assert_eq!(f.tip().0, merge + 141 + i);
        assert_eq!(f.copy.block.0, merge + i);
    }
    t.run(&mut f);
    assert_eq!((f.copy.block.0, f.tip().0), (merge + 81, merge + 151));
    for n in [merge, merge + 64, merge + 100, merge + 141, merge + 151] {
        t.check(n);
    }
}

/// The storage side of a merge made on its thread is the slice of its blocks by the switches'
/// rules, small codes and all: built here from the blocks' diffs, every record of it is sent
/// (the sink refuses other bytes), where the old rules and no codes make others.
#[test]
fn a_merge_on_its_thread_goes_by_the_switches() {
    let mut t = Setup::new("merge-rules");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    f.pack_codes().unwrap();
    f.take_cheapest_counts().unwrap();
    f.reuse_held_nodes().unwrap();
    f.pace = Pace::held();
    f.turn = Duration::from_millis(1);
    let merge = 256;
    // Contract 7 has another shape at the merge's end than at its start, block 128.
    t.grow_toggling(merge - 3);
    t.burst();
    t.grow(merge, "");
    t.grow_toggling(merge + 70);
    for b in &mut t.chain.blocks {
        let c = [
            &[0xef, 1, 0],
            &keccak256(b.header.number.to_be_bytes())[..20],
        ]
        .concat();
        b.codes.push((keccak256(&c), c));
    }
    let mut diffs: BTreeMap<u64, Kept> = BTreeMap::new();
    while f.merging().is_none() {
        f.step(&mut t.chain, &mut t.out).unwrap();
        let n = f.tip().0;
        if n > S && !diffs.contains_key(&n) {
            let b = &t.chain.blocks[(n - S - 1) as usize];
            let kept = Kept {
                storage: f_diff(&t, &b.header).clone(),
                codes: small(&b.codes),
            };
            diffs.insert(n, kept);
        }
    }
    assert_eq!((f.merging().unwrap().0, f.copy.block.0), (merge, merge));
    let store = t.chain.tries.as_ref().unwrap().shared();
    let blocks: Vec<(u64, &Kept)> = diffs.range(..=merge).map(|(n, k)| (*n, k)).collect();
    let hash = t.chain.blocks[(merge - S - 1) as usize].header.hash;
    let build = |name: &str, rules: Rules, codes: bool| {
        let mut side = t.side(name);
        if codes {
            side.pack_from(S + 1).unwrap();
        }
        let mut out = Records(HashMap::new());
        let end = store.view(&[]);
        let put = &mut |id, rec| out.put(id, rec);
        let m7 = side.slice(Cut::Mainnet, 7, merge, &hash, rules, &blocks, &end, put);
        (m7.unwrap(), out.0)
    };
    let new = Rules::at(merge, Some(0), Some(0));
    let want = build("want", new, true);
    let others = [
        build("search", Rules::at(merge, None, Some(0)), true),
        build("reuse", Rules::at(merge, Some(0), None), true),
        build("codes", new, false),
    ];
    drop(store);
    f.pace = Pace::new(0);
    while f.merging().is_some() {
        f.step(&mut t.chain, &mut t.out).unwrap();
    }
    assert_eq!(f.state.stored[&(7, merge)].m7, Some(want.0));
    let has = |r: &HashMap<B256, Vec<u8>>| r.iter().all(|(id, rec)| t.out.0.get(id) == Some(rec));
    assert!(has(&want.1));
    for (i, other) in others.iter().enumerate() {
        assert!(other.1 != want.1, "the slices differ, {i}");
    }
}

/// The diff of a head block, as the follower holds it.
fn f_diff<'a>(t: &'a Setup, h: &Header) -> &'a super::storage_diff::StorageDiff {
    t.chain.tries.as_ref().unwrap().diff(&h.hash).unwrap()
}

/// A follower of accounts only stops; the storage of its blocks is made after it, and it
/// goes on with storage: every new version can be read, slots and all.
#[test]
fn an_account_follower_takes_storage_over_from_a_backfill() {
    take_over("takeover", false);
}

/// The same with the small codes packed from the first block on, by the backfill too, and a
/// follower that takes the cheapest chunk counts and reuses held nodes besides.
#[test]
fn a_backfill_packs_small_codes_too() {
    take_over("takeover-packed", true);
}

fn take_over(name: &str, pack: bool) {
    let mut t = Setup::new(name);
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), None, &mut t.out).unwrap();
    t.grow(S + 170, "");
    t.run(&mut f);
    assert_eq!(f.copy.block.0, S + 100);
    let copy = f.copy;

    // Without the storage of its blocks it does not start.
    let mut early = Follower::open(&dir, copy, Some(t.side("none")), &mut t.out).unwrap();
    let e = early.pack_codes().unwrap_err();
    assert!(format!("{e:#}").contains("are at block 64"), "{e:#}");
    assert!(!t.dir.join("none/slices.json").exists(), "nothing noted");
    let e = early.step(&mut t.chain, &mut t.out).unwrap_err();
    assert!(
        format!("{e:#}").contains("the storage slices are at block 64"),
        "{e:#}"
    );
    let copy = early.copy;

    // Nor over slices of a backfill to a later block, left here: that one's cover holds
    // block 160's slice in another. A backfill to here refuses to go on from them too.
    let mut late = t.side("late");
    let other = store(&t.dir.join("late.redb"), &t.chain.base);
    t.backfill_until(&other, &mut late, S + 150, S + 100);
    let e = Slices::start(&other, &mut late, (CHAIN, S), S + 100, &mut t.out).err();
    let e = format!("{:#}", e.expect("refused"));
    assert!(
        e.contains("level 5 that ends at block 160 was left out"),
        "{e}"
    );
    let mut early = Follower::open(&dir, copy, Some(late), &mut t.out).unwrap();
    // A refused switch is not noted there: that backfill may still go on.
    let e = early.pack_codes().unwrap_err();
    assert!(format!("{e:#}").contains("has no storage"), "{e:#}");
    let state = std::fs::read_to_string(t.dir.join("late/slices.json")).unwrap();
    assert!(!state.contains("codes_from"));
    let e = early.step(&mut t.chain, &mut t.out).unwrap_err();
    assert!(format!("{e:#}").contains("has no storage"), "{e:#}");
    let copy = early.copy;

    let mut side = t.side("slices");
    if pack {
        side.pack_from(S + 1).unwrap();
    }
    let other = store(&t.dir.join("b.redb"), &t.chain.base);
    // In two runs, the second to a later block.
    t.backfill(&other, &mut side, S + 63);
    t.backfill(&other, &mut side, S + 100);
    // Block 164 over base 64: the slices to 128, 160 and 164.
    assert_eq!(
        side.stored().into_keys().collect::<Vec<_>>(),
        [(2, 164), (5, 160), (6, 128)]
    );
    // The cover of an earlier block names slices that a run to this one leaves out.
    assert_eq!(side.missing(S + 100), None);
    assert!(side.missing(S + 90).is_some());
    t.chain.tries = Some(Tries::with_slices(other).unwrap());
    let mut f = Follower::open(&dir, copy, Some(side), &mut t.out).unwrap();
    if pack {
        // All format changes at once.
        f.take_cheapest_counts().unwrap();
        f.reuse_held_nodes().unwrap();
    }
    t.grow(S + 200, "");
    t.run(&mut f);
    // The head blocks it had published keep their versions, without storage.
    for n in [171, 180, 200] {
        t.check(S + n);
    }
    let state = std::fs::read_to_string(t.dir.join("slices/slices.json")).unwrap();
    assert_eq!(state.contains("codes_from"), pack);
    // Slices with a mark this build does not know are not gone on from.
    let path = t.dir.join("other");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("slices.json"),
        state.replacen('{', "{\"format\":1,", 1),
    )
    .unwrap();
    let e = StorageSlices::open(&path, CHAIN, S).err().expect("refused");
    assert!(format!("{e:#}").contains("format"), "{e:#}");
}

/// The block after a backfill's last, whose slices a stop may have cut, is sent by a follower
/// as the backfill sends it, though the two search the chunk counts differently. After that no
/// backfill goes on in the directory.
#[test]
fn a_follower_sends_the_block_a_backfill_may_have_begun_as_the_backfill_does() {
    // The database a block before it: the follower sends it as a head block.
    hand_over_at("begun", S + 64, false);
}

/// As before, the stop between the database's commit of the block and its slices: the follower
/// sends it as a final block.
#[test]
fn a_follower_sends_the_final_block_a_backfill_may_have_begun_as_the_backfill_does() {
    hand_over_at("committed", S + 56, true);
}

/// The same at a block that ends a slice above the head levels, where such a stop is likeliest:
/// the follower makes it on the merge's own thread.
#[test]
fn a_follower_sends_the_merge_a_backfill_may_have_begun_as_the_backfill_does() {
    hand_over_at("committed-merge", 256, true);
}

fn hand_over_at(name: &str, n: u64, committed: bool) {
    let mut t = Setup::new(name);
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), None, &mut t.out).unwrap();
    let at = if committed { n } else { n - 1 };
    t.grow(n - 3, "");
    t.burst();
    t.grow(at + 70, "");
    t.run(&mut f);
    assert_eq!(f.copy.block.0, at);
    let copy = f.copy;

    // A backfill to `to`, left after the slices of block `end`.
    let run = |t: &mut Setup, name: &str, cheapest: bool, to: u64, end: u64| {
        let db = store(&t.dir.join(format!("{name}.redb")), &t.chain.base);
        let mut side = t.side(name);
        if cheapest {
            side.take_cheapest_counts().unwrap();
        }
        let kept = std::mem::take(&mut t.out);
        t.backfill_until(&db, &mut side, to, end);
        (db, side, std::mem::replace(&mut t.out, kept).0)
    };
    let (_, _, first_fit) = run(&mut t, "first", false, n, n);
    let (_, _, begun) = run(&mut t, "cheapest", true, n, n);
    let (db, mut side, records) = run(&mut t, "slices", true, at, n - 1);
    // In the slices of block `n` itself, not only in those the backfill wrote before it.
    assert!(
        begun
            .iter()
            .any(|(id, rec)| !records.contains_key(id)
                && first_fit.get(id).is_some_and(|r| r != rec)),
        "the searches differ here"
    );
    for (id, rec) in records {
        t.out.put(id, rec).unwrap();
    }
    if committed {
        let b = &t.chain.blocks[(n - S - 1) as usize];
        let block = Fetched {
            number: n,
            hash: b.header.hash,
            parent: b.header.parent,
            changes: b.storage.clone(),
            codes: b.codes.clone(),
        };
        let mut hook = Slices::start(&db, &mut side, (CHAIN, S), n, &mut t.out).unwrap();
        let mut layer = db.view(&[]).apply(&block.changes).unwrap();
        hook.before(&db.view(&[]), &mut layer, &block).unwrap();
        db.commit_block(&layer, n, block.hash).unwrap();
    }
    assert_eq!(side.merged().0, n - 1);
    t.chain.tries = Some(Tries::with_slices(db).unwrap());
    let mut f = Follower::open(&dir, copy, Some(side), &mut t.out).unwrap();
    t.grow(at + 75, "");
    t.run(&mut f);
    assert!(f.copy.block.0 > n);
    for (id, rec) in &begun {
        assert_eq!(t.out.0.get(id), Some(rec), "record {id}");
    }
    t.check(at + 75);

    drop(f.storage);
    let mut side = t.side("slices");
    let db = t.chain.tries.as_ref().unwrap().store();
    let e = Slices::start(db, &mut side, (CHAIN, S), at + 9, &mut t.out).err();
    let e = format!("{:#}", e.expect("refused"));
    assert!(e.contains("a state1-follow may have published"), "{e}");
}

/// A follower far behind the chain when a merge begins adds no block beside it, though it
/// holds hardly any, and a node that stops answering then does not end the merge.
#[test]
fn far_behind_the_chain_the_head_waits_for_a_merge() {
    let mut t = Setup::new("behind");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), Some(t.side("slices")), &mut t.out).unwrap();
    f.pace = Pace::held();
    f.turn = Duration::from_millis(1);
    f.max_above = 70;
    let merge = 256;
    t.grow(merge + 71, "");
    while f.merging().is_none() {
        f.step(&mut t.chain, &mut t.out).unwrap();
    }
    let tip = f.tip().0;
    assert!(tip < merge + 5, "{tip}");
    t.chain.down = true;
    while f.merging().is_some() {
        assert_eq!(f.tip().0, tip);
        f.step(&mut t.chain, &mut t.out).unwrap();
    }
    assert_eq!(f.state.merged, merge);
    assert!(f.step(&mut t.chain, &mut t.out).is_err());
    t.chain.down = false;
    t.run(&mut f);
    assert_eq!(f.tip().0, merge + 71);
    t.check(merge + 71);
}

/// An accounts-only follower stopped in the middle of a merge, then taken over with storage:
/// the slices the merge replaces have none, so no version is written until it is done.
#[test]
fn storage_taken_over_in_the_middle_of_a_merge_waits_for_it() {
    let mut t = Setup::new("takeover-merge");
    let dir = t.dir.join("work");
    let mut f = Follower::open(&dir, t.copy(), None, &mut t.out).unwrap();
    f.pace = Pace::held();
    f.turn = Duration::from_millis(1);
    t.grow(326, "");
    while f.merging().is_none() {
        f.step(&mut t.chain, &mut t.out).unwrap();
    }
    assert_eq!((f.copy.block.0, f.state.merged), (256, 255));
    let copy = f.copy.clone();
    drop(f);

    let mut side = t.side("slices");
    let other = store(&t.dir.join("b.redb"), &t.chain.base);
    t.backfill(&other, &mut side, 256);
    t.chain.tries = Some(Tries::with_slices(other).unwrap());
    let mut f = Follower::open(&dir, copy, Some(side), &mut t.out).unwrap();
    // The head waits, so the pace does not hold the merge back.
    f.pace = Pace::held();
    while f.state.merged < 256 {
        f.step(&mut t.chain, &mut t.out).unwrap();
        assert!(f.head.is_empty());
    }
    t.grow(330, "");
    t.run(&mut f);
    assert_eq!((f.copy.block.0, f.tip().0), (260, 330));
    for n in [327, 330] {
        t.check(n);
    }
}

/// The re-cut rule against the trie: after every block a listed contract's cut has only
/// branches above it, and stays within 4 bits of the base's rule unless a hole in the trie
/// holds it down.
#[test]
fn a_contracts_cut_follows_its_size_and_its_shape() {
    let t = Setup::new("forms");
    let store = t.chain.tries.as_ref().unwrap().store();
    let k = key(2);
    let mut now = t.chain.base[&2].clone();
    let mut row = store.view(&[]).form(&k).unwrap();
    let mut seen = BTreeSet::new();
    let mut n = S;
    let mut recuts = 0;
    let steps: Vec<(u64, u64)> = [
        (300, 1500),
        (1500, 6000),
        (6000, 400),
        (400, 20),
        (20, 10),
        (10, 500),
        (500, 0),
        (0, 40),
        (40, 2000),
        (2000, 10),
    ]
    .into();
    for (from, to) in steps {
        let mut at = from;
        while at != to {
            let next = if to > at {
                (at + (at / 3).max(7)).min(to)
            } else {
                (at - (at / 3).max(3).min(at)).max(to)
            };
            let change: BTreeMap<B256, Option<Vec<u8>>> = if next > at {
                now.extend(slots(at, next, n));
                (at..next).map(|p| (hashed(p), Some(word(p, n)))).collect()
            } else {
                now.retain(|p, _| *p < next);
                (next..at).map(|p| (hashed(p), None)).collect()
            };
            at = next;
            n += 1;
            let changes: Changes = [(
                k,
                ContractChange {
                    wipe: false,
                    slots: change,
                },
            )]
            .into();
            let mut layer = store.view(&[]).apply(&changes).unwrap();
            let diff = block_diff(&store.view(&[]), &mut layer, &changes).unwrap();
            store.commit_block(&layer, n, hash(n)).unwrap();
            let all = sorted(&now);
            let bytes: u64 = all.iter().map(|(_, v)| entry_len(v)).sum();
            let was = row;
            row = store.view(&[]).form(&k).unwrap();
            let form =
                |r: Option<super::storage::FormRow>| r.map_or(Form::Small, |r| Form::Large(r.b));
            assert_eq!((diff[&k].start, diff[&k].end), (form(was), form(row)));
            recuts += (form(was) != form(row)) as usize;
            match row {
                None => assert!(bytes <= 1024, "{bytes} bytes are not small"),
                Some(r) => {
                    assert_eq!(r.bytes, bytes);
                    let keys: Vec<B256> = all.iter().map(|(k, _)| *k).collect();
                    let depth = r.b.div_ceil(4) as usize;
                    assert_eq!(
                        super::storage_base::first_non_branch(&keys, depth),
                        None,
                        "block {n}: cut at {} bits",
                        r.b
                    );
                    let cand = bits_for(bytes);
                    assert!((r.b as u32) < cand + 4, "{} bits, by size {cand}", r.b);
                    let rule = bits_of(&all);
                    assert!(
                        rule < r.b as u32 + 4 || cand <= r.cand as u32,
                        "{} bits, by the rule {rule}",
                        r.b
                    );
                    seen.insert(r.b);
                }
            }
        }
    }
    assert!(seen.len() >= 3 && recuts >= 6, "{seen:?}, {recuts} re-cuts");
}

/// One slot that comes and goes, and with it a branch above the cut and a size boundary,
/// cuts the contract again once, not at every block.
#[test]
fn a_slot_that_comes_and_goes_does_not_recut_at_every_block() {
    let t = Setup::new("toggle");
    let store = t.chain.tries.as_ref().unwrap().store();
    let k = B256::repeat_byte(3);
    let at = |first: u8, i: u64| {
        let mut p = hashed(i);
        p.0[0] = first;
        p
    };
    let value = vec![0xff; 32];
    let edge = 2722u64 << 7;
    // The first nibble 0 holds two slots, every other one is dense.
    let toggled = at(0x08, 1);
    let mut slots: BTreeMap<B256, Option<Vec<u8>>> = BTreeMap::new();
    slots.insert(at(0x01, 0), Some(value.clone()));
    slots.insert(toggled, Some(value.clone()));
    while slots.len() as u64 * entry_len(&value) <= edge {
        let i = slots.len() as u64;
        slots.insert(at(0x10 + (i % 240) as u8, i), Some(value.clone()));
    }
    let mut forms = vec![];
    for n in 1..=12 {
        let slots = match n {
            1 => std::mem::take(&mut slots),
            n => [(toggled, (n % 2 == 1).then(|| value.clone()))].into(),
        };
        let changes: Changes = [(k, ContractChange { wipe: false, slots })].into();
        let mut layer = store.view(&[]).apply(&changes).unwrap();
        block_diff(&store.view(&[]), &mut layer, &changes).unwrap();
        store.commit_block(&layer, S + n, hash(S + n)).unwrap();
        forms.push(store.view(&[]).form(&k).unwrap().unwrap().b);
    }
    assert_eq!((forms[0], forms[1]), (8, 4), "{forms:?}");
    assert!(forms[1..].iter().all(|b| *b == 4), "{forms:?}");
}

/// A contract that really shrinks, and grows back, is cut by its size both ways.
#[test]
fn a_contract_that_shrinks_and_grows_back_is_cut_by_its_size() {
    let t = Setup::new("regrow");
    let store = t.chain.tries.as_ref().unwrap().store();
    let k = B256::repeat_byte(3);
    let set = |from: u64, to: u64, v: Option<Vec<u8>>| -> BTreeMap<B256, Option<Vec<u8>>> {
        (from..to).map(|i| (hashed(i), v.clone())).collect()
    };
    let value = Some(vec![0xff; 32]);
    let mut forms = vec![];
    for (n, slots) in [
        (1, set(0, 6000, value.clone())),
        (2, set(300, 6000, None)),
        (3, set(300, 6000, value)),
    ] {
        let changes: Changes = [(k, ContractChange { wipe: false, slots })].into();
        let mut layer = store.view(&[]).apply(&changes).unwrap();
        block_diff(&store.view(&[]), &mut layer, &changes).unwrap();
        store.commit_block(&layer, S + n, hash(S + n)).unwrap();
        forms.push(store.view(&[]).form(&k).unwrap().unwrap().b);
    }
    assert_eq!(forms, [8, 3, 8]);
}

#[test]
fn nothing_is_above_the_top_level_of_a_cover() {
    use super::storage_backfill::in_cover;
    let (base, top) = (26_651_700u64, 1u64 << 20);
    let first = base.next_multiple_of(top);
    for n in [first + top, first + 2 * top] {
        assert!(in_cover(20, n, base, first + 5 * top), "slice of {n}");
    }
}

/// Whether a contract was removed in a range does not hang on how its blocks were grouped:
/// here removed at 1, created again with the same slot at 5 and cleared at 6.
#[test]
fn a_removed_contract_merges_the_same_in_any_grouping() {
    let k = B256::repeat_byte(7);
    let block = |gone, s: u64, e: u64| {
        let slots = [(B256::repeat_byte(1), (U256::from(s), U256::from(e)))];
        let (start, end) = (Form::Small, Form::Small);
        StorageDiff::from([(
            k,
            ContractDiff {
                start,
                end,
                gone,
                slots: slots.into(),
            },
        )])
    };
    let b = [block(true, 3, 0), block(false, 0, 3), block(false, 3, 0)];
    let all = union(&b);
    assert!(all[&k].gone);
    for cut in [1, 2] {
        let (x, y) = (union(&b[..cut]), union(&b[cut..]));
        let two: StorageDiff = merged(stream(&x), stream(&y))
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(two, all, "cut at {cut}");
    }
}

#[test]
fn one_process_at_a_time_works_in_the_slices() {
    let t = Setup::new("lock");
    let first = t.side("slices");
    let e = StorageSlices::open(&t.dir.join("slices"), CHAIN, S)
        .err()
        .expect("refused");
    assert!(e.to_string().contains("slices.lock"), "{e:#}");
    drop(first);
    t.side("slices");
}

/// A build refuses a directory whose state names what it does not know, and writes nothing.
#[test]
fn a_state_with_an_unknown_field_is_refused() {
    let mut t = Setup::new("unknown");
    let (dir, work) = (t.dir.join("slices"), t.dir.join("work"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let side =
        format!(r#"{{"chain":{CHAIN},"base":{S},"merged":{S},"hash":null,"slices":[],"later":1}}"#);
    std::fs::write(dir.join("slices.json"), &side).unwrap();
    let e = StorageSlices::open(&dir, CHAIN, S).err().expect("refused");
    assert!(format!("{e:#}").contains("unknown field `later`"), "{e:#}");
    std::fs::write(dir.join("slices.json"), side.replace(r#","later":1"#, "")).unwrap();
    StorageSlices::open(&dir, CHAIN, S).unwrap();

    let state = super::follow::FollowState {
        merged: S,
        ..Default::default()
    };
    let known = serde_json::to_string(&state).unwrap();
    let file = work.join("follow.json");
    std::fs::write(&file, known.replacen('{', r#"{"later":1,"#, 1)).unwrap();
    let e = Follower::open(&work, t.copy(), None, &mut t.out).err();
    let e = format!("{:#}", e.expect("refused"));
    assert!(e.contains("unknown field `later`"), "{e}");
    std::fs::write(&file, known).unwrap();
    Follower::open(&work, t.copy(), None, &mut t.out).unwrap();
}

#[test]
fn the_slices_do_not_share_the_followers_directory() {
    let t = Setup::new("shared");
    let work = t.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("follow.json"), "{}").unwrap();
    let e = StorageSlices::open(&work, CHAIN, S).err().expect("refused");
    assert!(e.to_string().contains("working directory"), "{e:#}");
}

#[test]
fn a_backfill_goes_to_final_blocks_only() {
    use super::storage_backfill::check_final;
    assert!(check_final(100, 100).is_ok());
    assert!(check_final(101, 100).is_err());
}
