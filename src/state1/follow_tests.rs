//! The follower over a synthetic chain: blocks at the head, a reorganization, finalization
//! with merges above the head levels, a stop and a resume; every record sent once with one
//! content, and versions read back through the version reader.

use super::follow::{Follower, Header, Out, Source, WorkCopy};
use super::work::{BlockDiff, Buckets, Edit, Refs, range_changes};
use super::work_tests::{MemBuckets, MemRefs, account, hash, mem_refs, prefix_of, root_of};
use alloy::primitives::{B256, keccak256};
use anyhow::{Result, anyhow};
use ethswarm_verify::state1::account::Account;
use ethswarm_verify::state1::build::{Entry, bucket, ref_bytes};
use ethswarm_verify::state1::records::Cut;
use ethswarm_verify::state1::slice::{self, Rules};
use ethswarm_verify::state1::testkit::{self, keys_under, upper};
use ethswarm_verify::state1::vread::OpenVersion;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const CHAIN: u64 = 1;
const S: u64 = 64;

type State = BTreeMap<B256, Account>;
type Changes = Vec<(B256, Option<Account>)>;

pub(super) struct MemCopy {
    pub(super) buckets: MemBuckets,
    pub(super) refs: MemRefs,
    pub(super) base: u64,
    pub(super) block: (u64, B256),
}

impl Buckets for MemCopy {
    fn get(&self, b: u32) -> Result<Vec<Entry>> {
        self.buckets.get(b)
    }
}

impl Refs for MemCopy {
    fn get(&self, depth: u8, pos: u32) -> Result<B256> {
        self.refs.get(depth, pos)
    }
}

impl WorkCopy for MemCopy {
    fn cut(&self) -> Cut {
        Cut::Mainnet
    }
    fn chain(&self) -> u64 {
        CHAIN
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn block(&self) -> (u64, B256) {
        self.block
    }
    fn commit(&mut self, d: &BlockDiff) -> Result<()> {
        assert_eq!((d.number - 1, d.parent), self.block);
        for (b, (_, after)) in &d.buckets {
            self.buckets.0.insert(*b, after.clone());
        }
        for (k, (_, after)) in &d.refs {
            self.refs.0.insert(*k, *after);
        }
        self.block = (d.number, d.hash);
        Ok(())
    }
}

/// A chain the test changes as it goes: the canonical blocks after the base, each with its
/// changes and the state after it.
struct Chain {
    blocks: Vec<(Header, Changes, State)>,
    base: State,
    prefixes: BTreeSet<u32>,
    lag: u64,
    /// How far the node's head is behind the chain's (a node that lags).
    behind: u64,
}

impl Chain {
    fn state(&self, n: u64) -> &State {
        if n == S {
            &self.base
        } else {
            &self.blocks[(n - S - 1) as usize].2
        }
    }

    fn tip(&self) -> u64 {
        S + self.blocks.len() as u64
    }

    /// Adds a block of these changes, its hash from `tag`.
    fn push(&mut self, changes: Changes, tag: &str) {
        let n = self.tip() + 1;
        let parent = if n == S + 1 {
            hash(S)
        } else {
            self.blocks.last().unwrap().0.hash
        };
        let mut s = self.state(n - 1).clone();
        for (k, a) in &changes {
            match a {
                Some(a) => s.insert(*k, a.clone()),
                None => s.remove(k),
            };
        }
        let h = Header {
            number: n,
            hash: if tag.is_empty() {
                hash(n)
            } else {
                keccak256(format!("{tag} {n}"))
            },
            parent,
            state_root: root_of(&s, &self.prefixes),
            slot: n,
        };
        self.blocks.push((h, changes, s));
    }
}

impl Source for Chain {
    fn finalized(&mut self) -> Result<u64> {
        Ok(self.tip().saturating_sub(self.lag).max(S))
    }
    fn head(&mut self) -> Result<u64> {
        Ok(self.tip() - self.behind)
    }
    fn header(&mut self, n: u64) -> Result<Header> {
        if n == S {
            return Ok(Header {
                number: S,
                hash: hash(S),
                parent: B256::ZERO,
                state_root: B256::ZERO,
                slot: S,
            });
        }
        self.blocks
            .get((n - S - 1) as usize)
            .map(|b| b.0.clone())
            .ok_or_else(|| anyhow!("no block {n}"))
    }
    fn changes(&mut self, h: &Header) -> Result<Vec<(B256, Edit)>> {
        let b = &self.blocks[(h.number - S - 1) as usize];
        assert_eq!(b.0, *h);
        Ok(b.1
            .iter()
            .map(|(k, a)| (*k, Edit::Set(a.clone())))
            .collect())
    }
}

/// Every record sent, refusing a second, different content under one identifier.
#[derive(Default)]
pub(super) struct Records(pub(super) HashMap<B256, Vec<u8>>);

impl Out for Records {
    fn put(&mut self, id: B256, record: Vec<u8>) -> Result<()> {
        if let Some(old) = self.0.get(&id) {
            assert_eq!(*old, record, "record {id} sent twice with different bytes");
        }
        self.0.insert(id, record);
        Ok(())
    }
    fn put_chunk(&mut self, address: B256, wire: Vec<u8>) -> Result<()> {
        self.0.insert(address, wire);
        Ok(())
    }
}

fn run(f: &mut Follower<MemCopy>, chain: &mut Chain, out: &mut Records) {
    while f.step(chain, out).unwrap() {}
}

fn check(out: &Records, chain: &Chain, n: u64, keys: &[B256]) {
    let root = chain.blocks[(n - S - 1) as usize].0.state_root;
    let mut fetch = |id: B256| {
        out.0
            .get(&id)
            .cloned()
            .ok_or_else(|| anyhow!("no record {id}"))
    };
    let v = OpenVersion::open(CHAIN, root, &mut fetch).unwrap();
    for k in keys {
        assert_eq!(
            v.account(k, &mut fetch).unwrap().as_ref(),
            chain.state(n).get(k),
            "{k} at {n}"
        );
    }
}

#[test]
fn the_follower_publishes_every_block_through_reorgs_finality_and_a_stop() {
    let dir = std::env::temp_dir().join(format!("state1-follow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ka = keys_under(&keccak256(b"a"), 23, 10, 1);
    let kb = keys_under(&keccak256(b"big"), 23, 110, 2);
    let fresh = keys_under(&keccak256(b"fresh"), 23, 40, 3);
    let base: State = ka
        .iter()
        .chain(&kb)
        .enumerate()
        .map(|(i, k)| (*k, account(i as u64)))
        .collect();
    let mut prefixes: BTreeSet<u32> = base.keys().map(prefix_of).collect();
    prefixes.extend(fresh.iter().map(prefix_of));
    let empty: Vec<u32> = prefixes
        .iter()
        .copied()
        .filter(|p| !base.keys().any(|k| prefix_of(k) == *p))
        .collect();
    let base_accounts: Vec<Entry> = base.clone().into_iter().collect();
    let synthetic = testkit::mainnet(CHAIN, S, hash(S), &base_accounts, &empty, &[]);
    let mut by: BTreeMap<u32, Vec<Entry>> = BTreeMap::new();
    for (k, a) in &base {
        by.entry(prefix_of(k)).or_default().push((*k, a.clone()));
    }
    let tops = prefixes
        .iter()
        .map(|p| {
            let b = bucket(CHAIN, S, Cut::Mainnet, *p, by.get(p).map_or(&[][..], |v| v)).unwrap();
            (
                *p,
                [
                    ref_bytes(&b.tops[0]).unwrap(),
                    ref_bytes(&b.tops[1]).unwrap(),
                ],
            )
        })
        .collect();
    let up = upper(&tops, &[]);
    assert_eq!(up.root, synthetic.root);
    let copy = MemCopy {
        buckets: MemBuckets(by),
        refs: mem_refs(&up),
        base: S,
        block: (S, hash(S)),
    };
    let mut chain = Chain {
        blocks: vec![],
        base,
        prefixes,
        lag: 70,
        behind: 0,
    };
    let block = |i: u64| -> Changes {
        let mut c = vec![(ka[(i % 10) as usize], Some(account(1000 + i)))];
        if i.is_multiple_of(3) {
            c.push((kb[(i % 110) as usize], Some(account(2000 + i))));
        }
        if i.is_multiple_of(7) {
            c.push((fresh[(i % 40) as usize], Some(account(3000 + i))));
        }
        if i.is_multiple_of(11) {
            c.push((fresh[((i + 20) % 40) as usize], None));
        }
        c
    };
    let mut out = Records(synthetic.records.clone().into_iter().collect());
    let mut f = Follower::open(&dir, copy, None, &mut out).unwrap();
    for i in 0..150 {
        chain.push(block(i), "");
    }
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.tip().0, S + 150);
    assert_eq!(f.copy.block().0, S + 80);

    // A reorganization of the last three blocks, then more blocks.
    chain.blocks.truncate(147);
    for (i, k) in ka.iter().take(3).enumerate() {
        chain.push(vec![(*k, Some(account(9000 + i as u64)))], "fork");
    }
    for i in 150..170 {
        chain.push(block(i), "");
    }
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.tip(), (S + 170, chain.blocks[169].0.hash));

    // The merge at 128 wrote no sidecar of level 6 there: level 7 never fits at 128.
    assert!(!dir.join("sidecars").join("6-128").exists());
    // A stop: the head above the copy is lost and rebuilt from the chain. A sidecar no merge
    // reads any more (a newer half whose merge above never fits), and a half-written one,
    // go at the open.
    let stale = dir.join("sidecars").join("6-128");
    std::fs::write(&stale, b"").unwrap();
    let half_written = dir.join("sidecars").join("7-256.tmp");
    std::fs::write(&half_written, b"").unwrap();
    // An older half a later merge reads (6-192, read at 256) is kept; the merge at 192
    // writes the real one over this placeholder.
    let needed = dir.join("sidecars").join("6-192");
    std::fs::write(&needed, b"").unwrap();
    let copy = f.copy;
    let mut f = Follower::open(&dir, copy, None, &mut out).unwrap();
    assert!(!stale.exists() && !half_written.exists());
    assert!(needed.exists(), "an older half a later merge reads is kept");
    for i in 170..290 {
        chain.push(block(i), "");
    }
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.copy.block().0, S + 220);
    // Merges above the head levels: 129..=256 (level 7) is stored, and the halves'
    // sidecars are gone.
    assert!(f.state.stored.contains_key(&(7, 256)));
    assert!(!dir.join("sidecars").join("6-192").exists());
    // Level 8 never fits at 256 (its first block would be below the base): the top slice
    // keeps no sidecar, nor does level 6 at 128.
    assert!(!dir.join("sidecars").join("7-256").exists());
    assert!(!dir.join("sidecars").join("6-128").exists());

    // A node that falls behind is waited for, not taken for a reorganization.
    chain.behind = 5;
    let before = f.tip();
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.tip(), before);
    // Also one whose head steps back to the copy's block, or below it.
    let copy_n = f.copy.block().0;
    for behind in [before.0 - copy_n, before.0 - copy_n + 10] {
        chain.behind = behind;
        run(&mut f, &mut chain, &mut out);
        assert_eq!(f.tip(), before, "head {behind} blocks behind");
    }
    chain.behind = 0;

    // A head slice on the grid of the head's highest level (S + 320 = 384, a multiple of
    // 64), a block finalized after it, then a reorganization three blocks deep: the cover
    // of the new blocks still finds the lower slices the head slice of 384 holds.
    for i in 290..320 {
        chain.push(block(i), "");
    }
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.tip().0, 384);
    assert!(f.state.stored.contains_key(&(6, 384)));
    chain.push(block(320), "");
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.copy.block().0, 385 - 70);
    chain.blocks.truncate(318);
    for (i, k) in ka.iter().take(3).enumerate() {
        chain.push(vec![(*k, Some(account(9500 + i as u64)))], "deep");
    }
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.tip(), (385, chain.blocks[320].0.hash));

    let keys: Vec<B256> = ka
        .iter()
        .chain(&kb)
        .chain(&fresh)
        .step_by(3)
        .copied()
        .collect();
    for n in [
        S + 1,
        S + 64,
        S + 147,
        S + 148,
        S + 192,
        S + 220,
        S + 250,
        S + 290,
        S + 319,
        S + 320,
        S + 321,
    ] {
        check(&out, &chain, n, &keys);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Headers and changes given up front, finalized up to `finalized` (the base's block, for
/// a fixture's head).
struct Fixed {
    base: Header,
    blocks: Vec<(Header, Changes)>,
    finalized: u64,
}

impl Source for Fixed {
    fn finalized(&mut self) -> Result<u64> {
        Ok(self.finalized)
    }
    fn head(&mut self) -> Result<u64> {
        Ok(self.base.number + self.blocks.len() as u64)
    }
    fn header(&mut self, n: u64) -> Result<Header> {
        if n == self.base.number {
            return Ok(self.base.clone());
        }
        self.blocks
            .get((n - self.base.number - 1) as usize)
            .map(|b| b.0.clone())
            .ok_or_else(|| anyhow!("no block {n}"))
    }
    fn changes(&mut self, h: &Header) -> Result<Vec<(B256, Edit)>> {
        let b = &self.blocks[(h.number - self.base.number - 1) as usize];
        assert_eq!(b.0, *h);
        Ok(b.1
            .iter()
            .map(|(k, a)| (*k, Edit::Set(a.clone())))
            .collect())
    }
}

/// The state roots of a fixture's blocks: of the base `base` with the empty buckets `empty`,
/// after each block's changes in turn.
pub(super) fn fixture_roots(base: &State, empty: &[u32], blocks: &[Changes]) -> Vec<B256> {
    let mut prefixes: BTreeSet<u32> = base.keys().map(prefix_of).collect();
    prefixes.extend(empty);
    let mut state = base.clone();
    blocks
        .iter()
        .map(|c| {
            for (k, a) in c {
                match a {
                    Some(a) => state.insert(*k, a.clone()),
                    None => state.remove(k),
                };
            }
            root_of(&state, &prefixes)
        })
        .collect()
}

/// The records a follower publishes over `blocks` (oldest first, each header's state root
/// that of [`fixture_roots`]) from the base of block `base` with these accounts and empty
/// buckets: versions, crowns, slices and ready records, for a test fixture. The base's own
/// records are not among them.
pub(super) fn fixture_records(
    base: &Header,
    accounts: &State,
    empty: &[u32],
    blocks: Vec<(Header, Changes)>,
) -> HashMap<B256, Vec<u8>> {
    let dir = std::env::temp_dir().join(format!(
        "state1-fixture-{}-{}",
        std::process::id(),
        base.number
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let copy = fixture_copy(base, accounts, empty);
    let mut out = Records::default();
    let mut f = Follower::open(&dir, copy, None, &mut out).unwrap();
    let mut src = Fixed {
        base: base.clone(),
        blocks,
        finalized: base.number,
    };
    while f.step(&mut src, &mut out).unwrap() {}
    let _ = std::fs::remove_dir_all(&dir);
    out.0
}

/// A working copy at the base of block `base` with these accounts and empty buckets.
fn fixture_copy(base: &Header, accounts: &State, empty: &[u32]) -> MemCopy {
    let mut prefixes: BTreeSet<u32> = accounts.keys().map(prefix_of).collect();
    prefixes.extend(empty);
    let mut by: BTreeMap<u32, Vec<Entry>> = prefixes.iter().map(|p| (*p, vec![])).collect();
    for (k, a) in accounts {
        by.get_mut(&prefix_of(k)).unwrap().push((*k, a.clone()));
    }
    let tops = by
        .iter()
        .map(|(p, v)| {
            let b = bucket(CHAIN, base.number, Cut::Mainnet, *p, v).unwrap();
            (
                *p,
                [
                    ref_bytes(&b.tops[0]).unwrap(),
                    ref_bytes(&b.tops[1]).unwrap(),
                ],
            )
        })
        .collect();
    let up = upper(&tops, &[]);
    MemCopy {
        buckets: MemBuckets(by.into_iter().filter(|(_, v)| !v.is_empty()).collect()),
        refs: mem_refs(&up),
        base: base.number,
        block: (base.number, base.hash),
    }
}

#[test]
fn a_block_that_changes_nothing_gets_its_parents_version_even_once_that_is_final() {
    let dir = std::env::temp_dir().join(format!("state1-same-root-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keys = keys_under(&keccak256(b"same"), 23, 5, 1);
    let accounts: State = keys
        .iter()
        .enumerate()
        .map(|(i, k)| (*k, account(i as u64)))
        .collect();
    let changes: Vec<Changes> = vec![vec![(keys[0], Some(account(77)))], vec![], vec![]];
    let roots = fixture_roots(&accounts, &[], &changes);
    assert_eq!(roots[0], roots[1]);
    let header = |n: u64, parent: B256, root: B256| Header {
        number: n,
        hash: hash(n),
        parent,
        state_root: root,
        slot: n,
    };
    let base = header(
        S,
        B256::ZERO,
        root_of(&accounts, &accounts.keys().map(prefix_of).collect()),
    );
    let blocks: Vec<(Header, Changes)> = (0..3)
        .map(|i| {
            let n = S + 1 + i as u64;
            (header(n, hash(n - 1), roots[i]), changes[i].clone())
        })
        .collect();
    let entries: Vec<Entry> = accounts.clone().into_iter().collect();
    let synthetic = testkit::mainnet(CHAIN, S, hash(S), &entries, &[], &[]);
    assert_eq!(synthetic.root, base.state_root);
    let mut out = Records(synthetic.records.into_iter().collect());
    let mut f = Follower::open(&dir, fixture_copy(&base, &accounts, &[]), None, &mut out).unwrap();
    // First a block at S + 1 that a reorganization drops, its root sorting before the final
    // one's: the version kept at finality must be the final block's, not the orphan's.
    let fork = (1..)
        .map(|i| vec![(keys[1], Some(account(1000 + i)))])
        .find(|c| fixture_roots(&accounts, &[], std::slice::from_ref(c))[0] < roots[0])
        .unwrap();
    let fork_root = fixture_roots(&accounts, &[], std::slice::from_ref(&fork))[0];
    let mut orphan = header(S + 1, hash(S), fork_root);
    orphan.hash = keccak256(b"orphan");
    let mut src = Fixed {
        base,
        blocks: vec![(orphan, fork)],
        finalized: S,
    };
    while f.step(&mut src, &mut out).unwrap() {}
    assert_eq!(f.tip(), (S + 1, keccak256(b"orphan")));
    // The canonical first block alone, then finalized; then the two that change nothing,
    // the last finalized too: every version of one root has the same bytes (`Records`
    // asserts).
    src.blocks = blocks[..1].to_vec();
    while f.step(&mut src, &mut out).unwrap() {}
    src.finalized = S + 1;
    while f.step(&mut src, &mut out).unwrap() {}
    assert_eq!(f.copy.block().0, S + 1);
    src.blocks = blocks;
    src.finalized = S + 2;
    while f.step(&mut src, &mut out).unwrap() {}
    assert_eq!(f.tip().0, S + 3);
    check_root(&out, roots[2], &keys, &fixture_state(&accounts, &changes));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The state after every change in turn.
fn fixture_state(base: &State, changes: &[Changes]) -> State {
    let mut s = base.clone();
    for c in changes {
        for (k, a) in c {
            match a {
                Some(a) => s.insert(*k, a.clone()),
                None => s.remove(k),
            };
        }
    }
    s
}

/// Every key read at the version of `root`.
fn check_root(out: &Records, root: B256, keys: &[B256], state: &State) {
    let mut fetch = |id: B256| {
        out.0
            .get(&id)
            .cloned()
            .ok_or_else(|| anyhow!("no record {id}"))
    };
    let v = OpenVersion::open(CHAIN, root, &mut fetch).unwrap();
    for k in keys {
        assert_eq!(v.account(k, &mut fetch).unwrap().as_ref(), state.get(k));
    }
}

/// A follower keeps the first-fit counts until it is told to take the cheapest: then the
/// head slices it sends again, and the one it was sending when it stopped, stay the same
/// bytes ([`Records`] refuses others), and the slices after them take the cheaper counts.
#[test]
fn a_follower_takes_the_cheapest_counts_only_when_told_and_never_for_a_sent_slice() {
    let dir = std::env::temp_dir().join(format!("state1-follow-m-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Two adjacent buckets, whose changes in one block (contracts, about 110 bytes each) do
    // not fit one record together.
    let spot = keccak256(b"spot");
    let mut next = spot;
    next.0[2] ^= 2;
    let keys: Vec<B256> = [keys_under(&spot, 23, 25, 1), keys_under(&next, 23, 25, 2)].concat();
    let accounts: State = keys.iter().map(|k| (*k, account(1))).collect();
    let prefixes: BTreeSet<u32> = accounts.keys().map(prefix_of).collect();
    assert_eq!(prefixes.len(), 2);
    let at_base = Header {
        number: S,
        hash: hash(S),
        parent: B256::ZERO,
        state_root: B256::ZERO,
        slot: S,
    };
    let copy = fixture_copy(&at_base, &accounts, &[]);
    let base: Vec<Entry> = accounts.clone().into_iter().collect();
    let synthetic = testkit::mainnet(CHAIN, S, hash(S), &base, &[], &[]);
    let mut out = Records(synthetic.records.into_iter().collect());
    let mut chain = Chain {
        blocks: vec![],
        base: accounts,
        prefixes,
        lag: 5,
        behind: 0,
    };
    let block = |i: u64| -> Changes {
        keys.iter()
            .map(|k| (*k, Some(account(3000 + 3 * i))))
            .collect()
    };
    let mut f = Follower::open(&dir, copy, None, &mut out).unwrap();
    for i in 0..20 {
        chain.push(block(i), "");
    }
    run(&mut f, &mut chain, &mut out);
    let old = f.tip().0;
    assert_eq!(old, S + 20);
    let first_fit = f.state.stored[&(0, old - 1)].m[0];
    let path = dir.join("follow.json");
    let file = std::fs::read(&path).unwrap();
    // Stopped while it sent the slice of the next block: sent, but not in its file.
    chain.push(block(20), "");
    run(&mut f, &mut chain, &mut out);
    std::fs::write(&path, file).unwrap();

    let mut f = Follower::open(&dir, f.copy, None, &mut out).unwrap();
    assert_eq!(f.state.cheapest_from, None);
    f.take_cheapest_counts().unwrap();
    assert_eq!(f.state.cheapest_from, Some(old + 2));
    for i in 21..90 {
        chain.push(block(i), "");
    }
    run(&mut f, &mut chain, &mut out);
    assert_eq!(f.state.sent, f.tip().0);
    // A second start keeps the block, told again or not.
    let mut f = Follower::open(&dir, f.copy, None, &mut out).unwrap();
    assert_eq!(f.state.cheapest_from, Some(old + 2));
    f.take_cheapest_counts().unwrap();
    assert_eq!(f.state.cheapest_from, Some(old + 2));
    run(&mut f, &mut chain, &mut out);
    let last = f.tip().0;
    let level0 = (last - 1..=last).find(|n| n % 2 == 1).unwrap();
    let cheapest = f.state.stored[&(0, level0)].m[0];
    assert!(
        cheapest < first_fit,
        "{cheapest} chunks, before {first_fit}"
    );
    for n in S + 1..=last {
        check(&out, &chain, n, &keys[20..30]);
    }
    // Head blocks without a version whose slices a restart forgot are still known as sent.
    let n = f.copy.block().0;
    f.state.stored.retain(|(_, last), _| *last <= n);
    f.state.versions.clear();
    f.state.cheapest_from = None;
    std::fs::write(&path, serde_json::to_vec(&f.state).unwrap()).unwrap();
    let mut f = Follower::<MemCopy>::open(&dir, f.copy, None, &mut out).unwrap();
    f.take_cheapest_counts().unwrap();
    assert_eq!(f.state.cheapest_from, Some(last + 2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for the records below the cut (issue 228): over a bucket whose extension above
/// 300 accounts splits and joins again at every block, a follower keeps the rule before until
/// it is told, sends the same bytes for every slice it may have sent, and fewer records after.
#[test]
fn a_follower_reuses_held_nodes_only_when_told_and_never_for_a_sent_slice() {
    let at = keccak256(b"below an extension");
    let mut near = at;
    near.0[4] ^= 0x80;
    let ground = keys_under(&at, 40, 300, 1);
    let toggled = keys_under(&near, 40, 1, 2)[0];
    let accounts: State = ground.iter().map(|k| (*k, account(1))).collect();
    let prefixes: BTreeSet<u32> = [prefix_of(&at)].into();
    assert_eq!(prefix_of(&toggled), prefix_of(&at));
    let at_base = Header {
        number: S,
        hash: hash(S),
        parent: B256::ZERO,
        state_root: B256::ZERO,
        slot: S,
    };
    let base: Vec<Entry> = accounts.clone().into_iter().collect();
    let sent = |switch: bool| {
        let dir = std::env::temp_dir().join(format!(
            "state1-follow-reuse-{switch}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let synthetic = testkit::mainnet(CHAIN, S, hash(S), &base, &[], &[]);
        let mut out = Records(synthetic.records.into_iter().collect());
        let mut chain = Chain {
            blocks: vec![],
            base: accounts.clone(),
            prefixes: prefixes.clone(),
            lag: 5,
            behind: 0,
        };
        let push = |chain: &mut Chain, to: u64| {
            while chain.tip() < to {
                let on = chain.tip().is_multiple_of(2);
                // No two blocks with one state root: a version is found by it.
                let other = (ground[7], Some(account(100 + chain.tip())));
                chain.push(vec![(toggled, on.then(|| account(7))), other], "");
            }
        };
        let copy = fixture_copy(&at_base, &accounts, &[]);
        let mut f = Follower::open(&dir, copy, None, &mut out).unwrap();
        push(&mut chain, S + 20);
        run(&mut f, &mut chain, &mut out);
        let path = dir.join("follow.json");
        let file = std::fs::read(&path).unwrap();
        // Stopped while it sent the slice of the next block: sent, but not in its file.
        push(&mut chain, S + 21);
        run(&mut f, &mut chain, &mut out);
        std::fs::write(&path, file).unwrap();
        let mut from = None;
        for (to, ask) in [(30, switch), (40, false)] {
            f = Follower::open(&dir, f.copy, None, &mut out).unwrap();
            if ask {
                f.reuse_held_nodes().unwrap();
                from = Some(S + 22);
            }
            push(&mut chain, S + to);
            run(&mut f, &mut chain, &mut out);
            assert_eq!(f.state.reuse_from, from);
        }
        for n in S + 1..=S + 40 {
            check(&out, &chain, n, &[ground[7], ground[250], toggled]);
        }
        let _ = std::fs::remove_dir_all(&dir);
        out.0.len()
    };
    let (old, new) = (sent(false), sent(true));
    assert!(
        new + 100 < old,
        "{new} records with the switch, {old} without"
    );
}

/// The account side of a merge made on its thread is the slice of its blocks by the
/// switches' rules: built here from the blocks' diffs, every record of it is sent and the
/// counts are the same, where either old rule makes others.
#[test]
fn a_merge_on_its_thread_takes_the_account_slice_by_the_switches() {
    let dir = std::env::temp_dir().join(format!("state1-follow-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Adjacent buckets that do not fit one record together, for the search, and a bucket
    // whose extension is split at the merge's start and whole at its end, for the reuse.
    let spot = keccak256(b"spot");
    let mut next = spot;
    next.0[2] ^= 2;
    let crowd: Vec<B256> = [keys_under(&spot, 23, 25, 1), keys_under(&next, 23, 25, 2)].concat();
    let at = keccak256(b"below an extension");
    let mut near = at;
    near.0[4] ^= 0x80;
    let ground = keys_under(&at, 40, 300, 1);
    let split = keys_under(&near, 40, 1, 2)[0];
    let all = crowd.iter().chain(&ground).chain([&split]);
    let accounts: State = all.map(|k| (*k, account(1))).collect();
    let prefixes: BTreeSet<u32> = accounts.keys().map(prefix_of).collect();
    assert_eq!(prefixes.len(), 3);
    let at_base = Header {
        number: S,
        hash: hash(S),
        parent: B256::ZERO,
        state_root: B256::ZERO,
        slot: S,
    };
    let base: Vec<Entry> = accounts.clone().into_iter().collect();
    let synthetic = testkit::mainnet(CHAIN, S, hash(S), &base, &[], &[]);
    let mut out = Records(synthetic.records.into_iter().collect());
    let copy = fixture_copy(&at_base, &accounts, &[]);
    let mut chain = Chain {
        blocks: vec![],
        base: accounts,
        prefixes,
        lag: 5,
        behind: 0,
    };
    let merge = 256;
    while chain.tip() < merge + 6 {
        let n = chain.tip() + 1;
        let mut changes: Changes = crowd
            .iter()
            .chain(&ground[7..8])
            .map(|k| (*k, Some(account(3000 + 3 * n))))
            .collect();
        if n == 200 {
            changes.push((split, None));
        }
        chain.push(changes, "");
    }
    let mut f = Follower::open(&dir, copy, None, &mut out).unwrap();
    f.take_cheapest_counts().unwrap();
    f.reuse_held_nodes().unwrap();
    let mut diffs: BTreeMap<u64, BlockDiff> = BTreeMap::new();
    while f.step(&mut chain, &mut out).unwrap() {
        if let Some(d) = f.head.last() {
            diffs.entry(d.number).or_insert_with(|| d.clone());
        }
    }
    assert_eq!(f.state.merged, merge + 1);
    let range: Vec<&BlockDiff> = diffs.range(129..=merge).map(|(_, d)| d).collect();
    assert_eq!(range.len(), 128);
    let (buckets, refs) = range_changes(&range);
    let build = |rules| {
        let hash = hash(merge);
        let b = slice::build(CHAIN, Cut::Mainnet, 7, &hash, rules, &buckets, &refs).unwrap();
        (b.m, b.records.into_iter().collect::<BTreeMap<_, _>>())
    };
    let want = build(Rules::at(merge, Some(0), Some(0)));
    assert_eq!(f.state.stored[&(7, merge)].m, want.0);
    for (id, rec) in &want.1 {
        assert_eq!(out.0.get(id), Some(rec), "record {id}");
    }
    assert!(build(Rules::at(merge, None, Some(0))) != want, "search");
    assert!(build(Rules::at(merge, Some(0), None)) != want, "reuse");
    let _ = std::fs::remove_dir_all(&dir);
}
