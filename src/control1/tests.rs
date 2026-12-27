//! The index over a made-up chain: what is published against what the storage says, whatever
//! happens to the Safes, across slices, rebases and stops.

use std::collections::BTreeSet;

use alloy::primitives::{Address, B256, keccak256};

use super::admin::ADMIN_SLOT;
use super::build::Output;
use super::detect::{Detector, Standing};
use super::follow::{build_part, run};
use super::layout::{BASE, Entries, Entry, HeadRecord, INLINE_MAX, PAGE_ENTRIES};
use super::read;
use super::safe::{SENTINEL, SINGLETON_SLOT, owner_slot};
use super::state::{SINCE_SEED, State};
use super::testkit::*;
use super::verify::{Store, check_chain, check_sample};

/// Units of the chain of [`story`].
const UNITS: u32 = 14;
/// The unit the state is seeded in, in its middle.
const SEEDED_AT: u64 = 2 * 64 + 17;

fn safe(n: u32) -> Address {
    addr(0x5a, n)
}

fn proxy(n: u32) -> Address {
    addr(0xad, n)
}

fn owned(n: u32) -> Address {
    addr(0x0c, n)
}

fn owner(n: u32) -> Address {
    addr(0x0e, n)
}

/// The block `i` blocks into unit `u`.
fn at(u: u64, i: u64) -> u64 {
    u * 64 + i
}

/// Safes before and after the seed, with what the index must get right.
fn story() -> TestChain {
    TestChain::new(UNITS as u64 * 64, |n, w| {
        // From before the seed: a 1.0.0 and a 1.1.1 Safe (versions whose creation names no
        // owner), one with two owners on 1.4.1, a proxy not set up, one with a broken list,
        // one on an unlisted singleton.
        if n == at(1, 0) {
            w.proxy(safe(1), 0).owners(safe(1), &[owner(1)]);
            w.proxy(safe(2), 1).owners(safe(2), &[owner(1), owner(2)]);
            w.proxy(safe(3), 7)
                .owners(safe(3), &[owner(1), owner(2), owner(3)]);
            w.proxy(safe(4), 7);
            w.proxy(safe(5), 7);
            w.set(safe(5), owner_slot(&SENTINEL), owner(1).into_word());
            w.set(safe(6), SINGLETON_SLOT, addr(0x99, 6).into_word())
                .owners(safe(6), &[owner(1)]);
            // Storage that is no Safe.
            w.set(addr(0xcc, 1), SINGLETON_SLOT, word(77));
        }
        // Between the seed and the first base: seen, but no entry of a slice.
        if n == at(3, 5) {
            w.proxy(safe(7), 8).owners(safe(7), &[owner(4)]);
        }
        // After the base (4 units): removed, swapped, added.
        if n == at(4, 1) {
            w.remove(safe(2), SENTINEL, owner(1), owner(2));
        }
        if n == at(4, 2) {
            w.add(safe(3), owner(5), owner(1));
        }
        // Set up at last; mended.
        if n == at(5, 0) {
            w.owners(safe(4), &[owner(2)]);
        }
        if n == at(5, 63) {
            w.owners(safe(5), &[owner(1), owner(6)]);
        }
        // Removed and back within one unit: at the units' ends nothing changed.
        if n == at(6, 1) {
            w.remove(safe(3), owner(5), owner(1), owner(2));
        }
        if n == at(6, 9) {
            w.add(safe(3), owner(1), owner(5));
        }
        // Back after three units away.
        if n == at(7, 30) {
            w.add(safe(2), owner(1), owner(2));
        }
        // Created and changed in one unit; created and deleted in one unit.
        if n == at(8, 3) {
            w.proxy(safe(8), 10).owners(safe(8), &[owner(7)]);
            w.proxy(safe(9), 10).owners(safe(9), &[owner(7)]);
        }
        if n == at(8, 4) {
            w.add(safe(8), owner(8), owner(7));
            w.delete(safe(9));
        }
        // Upgraded from an unlisted singleton to a listed one, and the other way.
        if n == at(9, 0) {
            w.proxy(safe(6), 7);
            w.set(safe(1), SINGLETON_SLOT, addr(0x99, 6).into_word());
        }
        // Proxies: one from before the seed with its admin changed and dropped, one new with
        // an admin that is a Safe, one deleted, and one whose slot holds no address.
        if n == at(1, 1) {
            w.admin(proxy(1), owner(1)).admin(proxy(2), owner(2));
            w.set(proxy(3), ADMIN_SLOT, B256::repeat_byte(7));
        }
        if n == at(5, 7) {
            w.admin(proxy(1), owner(3)).admin(proxy(4), safe(3));
        }
        if n == at(8, 8) {
            w.set(proxy(1), ADMIN_SLOT, B256::ZERO);
            w.delete(proxy(2));
        }
        // Owners by event: passed on before the seed, between it and the base, there and
        // back within a unit, given up; and of a contract that is a proxy as well.
        if n == at(0, 9) || n == at(6, 2) {
            w.owned(owned(1), Some(owner(1)));
            w.owned(owned(2), Some(owner(n as u32 / 64 + 1)));
        }
        if n == at(2, 1) || n == at(6, 1) {
            w.owned(owned(1), Some(owner(2)));
        }
        if n == at(3, 3) {
            w.owned(proxy(1), Some(owner(1)));
        }
        if n == at(9, 1) {
            w.owned(owned(1), None).owned(owned(3), None);
        }
        // Within the listed ones: nothing for the index.
        if n == at(10, 0) {
            w.proxy(safe(2), 9);
        }
        // Only a nonce, as every Safe transaction writes it.
        if n % 7 == 0 && n > at(3, 0) {
            w.set(safe(2), word(5), word(n));
        }
        // An owner of more Safes than a record holds.
        if n >= at(5, 0) && n < at(5, 0) + INLINE_MAX + 3 {
            let s = safe(1000 + n as u32);
            w.proxy(s, 7).owners(s, &[owner(9)]);
        }
    })
}

/// What the index of `out` says of every owner of the story at the head of `units`.
async fn said(out: &std::path::Path, units: u32) -> BTreeSet<(Address, Entry)> {
    let r = reader(out);
    let head = r.head_at(units).await.unwrap();
    let mut all = BTreeSet::new();
    for a in (0..12).map(owner).chain([SENTINEL, safe(3)]) {
        let found = r.lookup(a, &head).await.unwrap();
        all.extend(found.entries.iter().map(|e| (a, *e)));
    }
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn every_head_says_who_owns_what_and_more_only_until_the_proof() {
    let chain = story();
    let (d, out) = (dir("story"), dir("story-out"));
    // The base at 4 units, a second one at 9.
    let mut state = chain.seed(&d, SEEDED_AT).await;
    follow(&chain, &mut state, &out, 4, 5).await;
    follow(&chain, &mut state, &out, UNITS, 5).await;
    state.check().unwrap();
    let mut stale = 0;
    let mut bases = BTreeSet::new();
    for units in 4..=UNITS {
        let truth = chain.truth(units as u64 * 64 - 1).await;
        let said = said(&out, units).await;
        assert!(said.is_superset(&truth), "missing at {units} units");
        stale += said.difference(&truth).count();
        let r = reader(&out);
        let head = r.head_at(units).await.unwrap();
        bases.insert(head.base);
        // A base holds what is true and nothing else.
        if head.base == units {
            assert_eq!(said, truth, "base {units}");
        }
        let report = r.verify(&head, 1).await.unwrap();
        check_chain(&chain, &report).await.unwrap();
        assert_eq!(check_sample(&chain, &report).await.unwrap(), (0, 0));
        // A rule this build does not know judges nothing.
        let mut other = report;
        for p in &mut other.parts {
            p.kinds.iter_mut().for_each(|k| k.rule += 1);
        }
        let all = other.sample.len() as u64;
        assert_eq!(check_sample(&chain, &other).await.unwrap(), (0, all));
    }
    assert_eq!(bases, [4, 9, 14].into());
    // An owner() the node does not run is unchecked; if it runs none, that is an error.
    let r = reader(&out);
    let mut report = r.verify(&r.head_at(UNITS).await.unwrap(), 1).await.unwrap();
    let owned = report
        .sample
        .iter()
        .filter(|(_, _, e)| e.kind == super::OWNER);
    let owned: Vec<Address> = owned.map(|(_, _, e)| e.contract).collect();
    let mut stuck = chain.clone();
    stuck.stuck.insert(owned[0]);
    let n = owned.iter().filter(|a| **a == owned[0]).count() as u64;
    assert_eq!(check_sample(&stuck, &report).await.unwrap(), (0, n));
    stuck.stuck.extend(&owned);
    let all = owned.len() as u64;
    assert_eq!(check_sample(&stuck, &report).await.unwrap(), (0, all));
    let one = report
        .sample
        .iter()
        .find(|(_, _, e)| e.kind == super::OWNER);
    let (part, fp, e) = *one.unwrap();
    for n in 1..=5 {
        let contract = Address::repeat_byte(n);
        stuck.stuck.insert(contract);
        report.sample.push((part, fp, Entry { contract, ..e }));
    }
    let e = check_sample(&stuck, &report).await.unwrap_err();
    assert!(e.to_string().contains("of none to its end"), "{e:#}");
    assert!(stale > 0, "the story has owners removed between bases");
    // The head for a finalized block, and one after the last.
    let r = reader(&out);
    let (h, why) = r.newest_head(10 * 64 - 1).await.unwrap();
    assert_eq!((h.units, why), (10, None));
    let (h, why) = r.newest_head(99 * 64).await.unwrap();
    assert_eq!(h.units, UNITS);
    assert!(why.is_some());
    assert!(r.head_at(3).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_keeps_its_start_until_it_breaks_at_a_units_end() {
    let chain = story();
    let (d, out) = (dir("runs"), dir("runs-out"));
    let mut state = chain.seed(&d, SEEDED_AT).await;
    let start = |s: &State, c: u32, o: u32| {
        let row = s.rows(&[safe(c)], 1).unwrap().remove(0).unwrap();
        row.controllers.iter().find(|x| x.0 == owner(o)).unwrap().1
    };
    follow(&chain, &mut state, &out, UNITS, 100).await;
    assert_eq!(start(&state, 2, 2), SINCE_SEED);
    assert_eq!(start(&state, 7, 4), 3);
    assert_eq!(start(&state, 2, 1), 7, "back after a break");
    assert_eq!(start(&state, 3, 1), SINCE_SEED, "a break within a unit");
    assert_eq!(start(&state, 8, 8), 8);
    assert_eq!(start(&state, 6, 1), 9, "upgraded to a listed singleton");
    let row = |s: &State, c: Address, kind| s.rows(&[c], kind).unwrap().remove(0);
    let one = |s: &State, c, kind| row(s, c, kind).unwrap().controllers;
    assert_eq!(one(&state, proxy(4), 2), [(safe(3), 5)]);
    assert_eq!(row(&state, proxy(1), 2), None, "dropped");
    assert_eq!(row(&state, proxy(2), 2), None, "deleted");
    assert_eq!(row(&state, proxy(3), 2), None, "no address");
    assert_eq!(one(&state, proxy(1), 3), [(owner(1), 3)]);
    assert_eq!(one(&state, owned(2), 3), [(owner(7), 6)]);
    assert_eq!(row(&state, owned(1), 3), None, "given up");
    assert_eq!(state.rows(&[safe(1)], 1).unwrap(), [None]);
    assert_eq!(state.rows(&[safe(9)], 1).unwrap(), [None]);
    // The slice that unit 3 would fall into does not exist: the base came after it.
    let head = reader(&out).head_at(UNITS).await.unwrap();
    assert_eq!(head.base, UNITS, "the base waits until the state caught up");
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_not_set_up_or_broken_give_no_entry_until_they_are_lists() {
    let chain = story();
    let d = dir("standing");
    let state = chain.seed(&d, SEEDED_AT).await;
    let rows = state.rows(&[safe(4), safe(5), safe(6)], 1).unwrap();
    let standing: Vec<_> = rows
        .iter()
        .map(|r| r.as_ref().map(|r| r.standing))
        .collect();
    assert_eq!(
        standing,
        [Some(Standing::NotSetUp), Some(Standing::Broken), None]
    );
    let c = state.counts().unwrap();
    assert_eq!((c.whole, c.not_set_up, c.broken, c.pairs), (7, 1, 1, 10));
    assert_eq!(c.kinds, [(1, 3), (2, 2), (3, 2)].into());
}

fn log(out: &std::path::Path) -> Vec<u8> {
    std::fs::read(out.join("addr1.log")).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_run_goes_on_with_the_same_bytes() {
    let chain = story();
    let (d, out) = (dir("whole"), dir("whole-out"));
    let mut state = chain.seed(&d, SEEDED_AT).await;
    follow(&chain, &mut state, &out, 4, 5).await;
    follow(&chain, &mut state, &out, UNITS, 5).await;
    let whole = log(&out);

    // Stopped after every unit, the state opened anew each time; and a unit whose state was
    // saved while its records were not.
    let (d, out) = (dir("steps"), dir("steps-out"));
    let mut state = chain.seed(&d, SEEDED_AT).await;
    for to in 4..=UNITS {
        // Bytes a killed run left after what its state counts on.
        let path = out.join("addr1.log");
        if path.exists() {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            f.write_all(b"half a record").unwrap();
        }
        follow(&chain, &mut state, &out, to, 5).await;
        drop(state);
        state = State::open(&d).unwrap().unwrap();
        state
            .save(|m| m.published = m.published.map(|p| p - 1))
            .unwrap();
    }
    let s = sink(&state, &out);
    run(&chain, &mut state, &s, &options(UNITS, 5))
        .await
        .unwrap();
    drop(s);
    // Every unit's records twice, each time the same: the reader refuses two versions.
    let Store::Export(steps) = reader(&out).store else {
        unreachable!()
    };
    let (w, wd) = (dir("again"), whole);
    std::fs::write(w.join("addr1.log"), &wd).unwrap();
    std::fs::write(w.join("committed"), wd.len().to_string()).unwrap();
    std::fs::copy(out.join("addr1-export.json"), w.join("addr1-export.json")).unwrap();
    let Store::Export(once) = reader(&w).store else {
        unreachable!()
    };
    assert_eq!(steps, once);
}

/// Another importer, seeded at another block and with the units it follows cut otherwise,
/// writes the same base and slices from that base on.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_follows_from_the_chain_and_its_base_alone() {
    let chain = story();
    let parts = async |name: &str, seeded: u64| {
        let mut state = chain.seed(&dir(name), seeded).await;
        let out = dir(&format!("{name}-out"));
        follow(&chain, &mut state, &out, 6, 100).await;
        follow(&chain, &mut state, &out, 13, 100).await;
        let Store::Export(all) = reader(&out).store else {
            unreachable!()
        };
        all
    };
    let (a, b) = (parts("one", SEEDED_AT).await, parts("two", at(4, 63)).await);
    assert!(a.len() > 10);
    assert_eq!(a, b);
}

/// A unit's changes on another fork than the state's are refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_chain_that_does_not_connect_is_refused() {
    let chain = story();
    let d = dir("fork");
    let mut state = chain.seed(&d, SEEDED_AT).await;
    state.save(|m| m.hash = B256::repeat_byte(9)).unwrap();
    let s = sink(&state, &dir("fork-out"));
    let e = run(&chain, &mut state, &s, &options(4, 5))
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("not the state's"), "{e:#}");
    assert_eq!(state.meta().block, SEEDED_AT);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_contract_found_without_its_address_is_counted_until_a_change_shows_it() {
    use super::state::Seed;
    let chain = story();
    let d = dir("unresolved");
    let (n, hash) = (SEEDED_AT, chain.at(SEEDED_AT).hash);
    let mut state = State::create(&d, 1, n, hash).unwrap();
    let mut found = Vec::new();
    for s in [safe(2), safe(3), safe(4)] {
        let r = Detector::Safe
            .read(|slot| super::chain::Chain::slot(&chain, hash, s, slot))
            .await
            .unwrap()
            .unwrap();
        found.push((keccak256(s), 1, r));
    }
    state.add_found(&found, Seed::Done { accepted: 2 }).unwrap();
    assert_eq!(state.unresolved().unwrap(), (3, 2));
    let out = dir("unresolved-out");
    // Safe 2's nonce shows its address in unit 3; safe 3 is not touched before unit 4.
    follow(&chain, &mut state, &out, 4, 100).await;
    let r = reader(&out);
    let h = r.head_at(4).await.unwrap();
    let found = r.lookup(owner(2), &h).await.unwrap();
    assert_eq!(found.unresolved, 1);
    assert_eq!(found.entries.len(), 1);
    follow(&chain, &mut state, &out, 6, 100).await;
    assert_eq!(state.unresolved().unwrap(), (0, 0));
    // What it had stays out of the slices, whose rule knows no such thing, until the next
    // base; what is new is in them.
    let r = reader(&out);
    let h = r.head_at(6).await.unwrap();
    let of = async |o| {
        let f = r.lookup(owner(o), &h).await.unwrap();
        let safes = f.entries.iter().filter(|e| e.kind == 1);
        safes.map(|e| e.contract).collect::<Vec<_>>()
    };
    assert_eq!(of(5).await, [safe(3)]);
    assert!(!of(3).await.contains(&safe(3)));
    assert_eq!(of(2).await, [safe(2), safe(4)]);
}

/// Buckets that need pages, spill files of several pages, and two controllers of one
/// fingerprint.
#[test]
fn a_part_with_pages_and_spill_files_reads_back() {
    use super::build::{Part, build, sorted};
    let kinds = super::detect::kinds();
    let e = |n: u32| Entry {
        contract: safe(n),
        kind: 1,
    };
    let hash = |n: u32| keccak256(owner(n));
    let mut pairs: Vec<_> = (0..400).map(|n| (hash(n), e(n))).collect();
    pairs.extend((0..2 * PAGE_ENTRIES as u32 + 5).map(|n| (hash(1000), e(n))));
    // One fingerprint, two hashes, given in either order.
    let mut twin = hash(7);
    twin[31] ^= 1;
    pairs.push((twin, e(9_999)));
    let part = Part {
        base: 3,
        part: BASE,
        last_block_hash: B256::ZERO,
        unresolved: 0,
        kinds: &kinds,
    };
    let run = |pairs: Vec<_>, buckets| {
        let mut out = Vec::new();
        let b = build(&part, &sorted(pairs), buckets, &mut |o| {
            out.push(o);
            Ok(())
        })
        .unwrap();
        (b, out)
    };
    let (b, out) = run(pairs.clone(), Some(1));
    assert_eq!((b.paged, b.spilled), (1, 1));
    assert_eq!(
        (b.record.controllers, b.record.entries),
        (402, 400 + 393 + 1)
    );
    let mut turned = pairs.clone();
    turned.reverse();
    let same = run(turned, Some(1)).1;
    assert_eq!(format!("{out:?}"), format!("{same:?}"));

    let files: std::collections::HashMap<B256, Vec<u8>> = out
        .iter()
        .filter_map(|o| match o {
            Output::File(r, f) => Some((*r, f.clone())),
            _ => None,
        })
        .collect();
    let Output::Bucket(0, bucket) = out.last().unwrap() else {
        panic!("a bucket is last")
    };
    let hit = read::bucket_records(&b.record, bucket, &owner(1000)).unwrap();
    let read::BucketHit::Paged {
        pages, pages_ref, ..
    } = hit
    else {
        panic!("not paged")
    };
    let file = &files[&pages_ref];
    assert_eq!(file.len().div_ceil(4096) as u32, pages);
    let of = |a: Address| -> Vec<_> {
        file.chunks(4096)
            .flat_map(|p| read::page(p, &a).unwrap().1)
            .collect()
    };
    assert_eq!(of(owner(7)).len(), 2, "both twins, for the proof to tell");
    assert!(of(owner(401)).is_empty());
    let Entries::Spilled { count, spill_ref } = of(owner(1000))[0].entries else {
        panic!("not spilled")
    };
    assert_eq!(count, 393);
    assert_eq!(files[&spill_ref].len().div_ceil(4096), 3);
    // The bucket count the size asks for.
    let (b, _) = run(pairs, None);
    assert!(b.record.bucket_count > 1 && b.paged == 0);
}

/// Records changed after they were signed, or signed with something else in them, are refused.
#[tokio::test(flavor = "multi_thread")]
async fn forged_records_are_refused() {
    use super::layout::{PartRecord, bucket_id, head_id, part_id};
    use crate::swarm::soc::{sign, soc_address};
    let chain = story();
    let (d, out) = (dir("forged"), dir("forged-out"));
    let mut state = chain.seed(&d, SEEDED_AT).await;
    follow(&chain, &mut state, &out, 4, 100).await;
    follow(&chain, &mut state, &out, 6, 100).await;
    let me = key();
    let address = |id: B256| soc_address(&id, &me.address());
    // `reader`, with the payload under `id` replaced and signed by `by`.
    let with = |id: B256, payload: Vec<u8>, by: &alloy::signers::local::PrivateKeySigner| {
        let mut r = reader(&out);
        let Store::Export(m) = &mut r.store else {
            unreachable!()
        };
        m.insert(address(id), sign(by, id, payload).unwrap().wire());
        r
    };
    let payload = |id: B256| {
        let Store::Export(m) = reader(&out).store else {
            unreachable!()
        };
        crate::swarm::soc::verify(&m[&address(id)], &address(id), &me.address()).unwrap()
    };
    let head = reader(&out).head_at(6).await.unwrap();
    // Another key.
    let id = head_id(1, 2);
    let stranger =
        alloy::signers::local::PrivateKeySigner::from_bytes(&B256::repeat_byte(3)).unwrap();
    let r = with(id, payload(id), &stranger);
    assert!(r.head_at(6).await.is_err());
    // An older head under a newer number.
    let r = with(id, payload(head_id(1, 1)), &me);
    assert!(r.head_at(6).await.is_err());
    // The base's descriptor for a slice's.
    let r = with(part_id(1, 4, (1, 0)), payload(part_id(1, 4, BASE)), &me);
    assert!(r.verify(&head, 0).await.is_err());
    assert!(r.lookup(owner(1), &head).await.is_err());
    // A bucket with an entry left out: a lookup cannot see it, the root does.
    let rec = PartRecord::decode(&payload(part_id(1, 4, (1, 0)))).unwrap();
    let k = read::bucket(&rec, &owner(5));
    let mut b = super::layout::BucketRecord::decode(&payload(bucket_id(1, 4, (1, 0), k))).unwrap();
    let super::layout::BucketBody::Inline(records) = &mut b.body else {
        panic!("paged")
    };
    let fp = ethswarm_verify::addr::cover::fingerprint(&keccak256(owner(5)));
    records.retain(|r| r.fp != fp);
    let r = with(bucket_id(1, 4, (1, 0), k), b.encode(), &me);
    assert!(r.lookup(owner(5), &head).await.unwrap().entries.is_empty());
    let e = r.verify(&head, 0).await.unwrap_err();
    assert!(format!("{e:#}").contains("holds"), "{e:#}");
    // A head that covers more than its parts do.
    let more = HeadRecord {
        kinds: vec![head.kinds[0], super::KindRule { kind: 200, rule: 1 }],
        ..head.clone()
    };
    let r = with(id, more.encode(), &me);
    let h = r.head_at(6).await.unwrap();
    assert!(r.lookup(owner(1), &h).await.is_err());
}

/// A part built from the saved state alone, as `control stats` does.
#[tokio::test(flavor = "multi_thread")]
async fn a_base_is_built_from_the_saved_state() {
    let chain = story();
    let d = dir("saved");
    drop(chain.seed(&d, SEEDED_AT).await);
    let state = State::open(&d).unwrap().unwrap();
    let mut buckets = 0;
    let b = build_part(&state, 3, BASE, &mut |_| {
        buckets += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!((b.record.entries, buckets), (10, 1));
    assert!(
        State::create(&d, 1, 1, B256::ZERO).is_err(),
        "not begun twice"
    );
}

/// The whole of `control seed`: a storage database scanned, the addresses from either form
/// of the creation event, from a list and from a walk, a gap refused until it is accepted;
/// and the state then the same as one read from the chain.
#[tokio::test(flavor = "multi_thread")]
async fn a_state_is_seeded_from_the_storage_database_and_the_logs() {
    use super::seed::{self, Options};
    use super::state::Seed;
    use serde_json::json;
    let chain = story();
    let (d, db) = (dir("seed"), dir("seed-db").join("storage.redb"));
    chain.storage_db(&db, SEEDED_AT);
    let b = chain.at(SEEDED_AT);
    let block = json!({"number": format!("{:#x}", b.number), "hash": b.hash,
                       "parentHash": b.parent, "timestamp": "0x1"});
    let word = |a: Address| a.into_word().to_string();
    let t = |event: &str| keccak256(event).to_string();
    let (created, passed) = (
        t("ProxyCreation(address)"),
        t("OwnershipTransferred(address,address)"),
    );
    let by = |a: Address, topics: Vec<String>, data: String| json!({"address": a, "topics": topics, "data": data});
    let (factory, admin) = (addr(0xfa, 1), t("AdminChanged(address,address)"));
    let logs = json!([
        by(factory, vec![created.clone()], word(safe(1))),
        by(factory, vec![created.clone(), word(safe(4))], word(safe(9))),
        // A log that names an address which is no contract found.
        by(factory, vec![created], word(owner(1))),
        by(proxy(1), vec![admin.clone()], word(owner(1))),
        by(proxy(2), vec![admin], word(owner(2))),
        by(
            owned(1),
            vec![passed.clone(), word(owner(9)), word(owner(1))],
            "0x".into()
        ),
        by(
            owned(2),
            vec![passed.clone(), word(owner(9)), word(owner(1))],
            "0x".into()
        ),
        by(
            owned(1),
            vec![passed, word(owner(1)), word(owner(2))],
            "0x".into()
        ),
    ]);
    let options = |accept, addresses, walk| Options {
        accept,
        logs_from: 0,
        logs_range: 1000,
        addresses,
        walk,
        pass: 1,
        until: std::time::Instant::now() + std::time::Duration::from_secs(600),
    };
    let run = async |answers: &[serde_json::Value], o: Options| {
        let rpc = crate::chain::mocked(answers);
        seed::run(&db, 1 << 24, &d, 1, rpc, &o).await
    };
    // Another chain's node names no address.
    let mut other = block.clone();
    other["hash"] = json!(B256::repeat_byte(7));
    assert!(run(&[other], options(0, vec![], false)).await.is_err());
    // No time: nothing is lost, and nothing accepted.
    let mut late = options(9, vec![], false);
    late.until = std::time::Instant::now();
    assert!(
        run(std::slice::from_ref(&block), late)
            .await
            .unwrap()
            .is_none()
    );
    // Safes 2, 3 and 5 (broken: no controllers) are left; two would be missing.
    let r = run(&[block.clone(), json!([])], options(1, vec![], false)).await;
    assert!(r.is_err(), "a node without the logs");
    // A later pass begins no later, and refused so, the pass before keeps its place.
    let mut o = options(1, vec![], false);
    (o.pass, o.logs_from) = (2, 5);
    let r = run(std::slice::from_ref(&block), o).await;
    let e = format!("{:#}", r.err().unwrap());
    assert!(e.contains("begins no later"), "{e}");
    let s = super::state::State::open(&d).unwrap().unwrap();
    let read = Seed::Resolve {
        logs_from: SEEDED_AT + 1,
        walk: None,
    };
    assert_eq!((s.meta().pass, &s.meta().seed), (1, &read));
    drop(s);
    // The place is past them: only another pass reads them. Out of time, it is begun.
    let pass = |n| Options {
        pass: n,
        ..options(1, vec![], false)
    };
    let mut late = pass(2);
    late.until = std::time::Instant::now();
    let r = run(std::slice::from_ref(&block), late).await;
    assert!(r.unwrap().is_none());
    let place = |logs_from| Seed::Resolve {
        logs_from,
        walk: None,
    };
    let mut s = super::state::State::open(&d).unwrap().unwrap();
    assert_eq!(s.meta().seed, place(0));
    // The same pass goes on from its place, however often it is given: here it is at the
    // end, and no logs are asked for.
    s.save(|m| m.seed = place(SEEDED_AT + 1)).unwrap();
    drop(s);
    for _ in 0..2 {
        let r = run(std::slice::from_ref(&block), pass(2)).await;
        let e = format!("{:#}", r.err().unwrap());
        assert!(e.contains("with --pass 3"), "{e}");
    }
    // Another pass begins the walk again too, asked for here or not.
    let mut s = super::state::State::open(&d).unwrap().unwrap();
    s.save(|m| {
        m.seed = Seed::Resolve {
            logs_from: SEEDED_AT + 1,
            walk: Some(None),
        }
    })
    .unwrap();
    drop(s);
    let mut late = pass(3);
    late.until = std::time::Instant::now();
    let r = run(std::slice::from_ref(&block), late).await;
    assert!(r.unwrap().is_none());
    let s = super::state::State::open(&d).unwrap().unwrap();
    assert_eq!(s.meta().seed, place(0));
    drop(s);
    let r = run(&[block.clone(), logs], pass(3)).await;
    let e = format!("{:#}", r.err().unwrap());
    assert!(
        e.contains("3 contracts have no address yet, 2 of them"),
        "{e}"
    );
    // The database is not read again, nor the logs.
    std::fs::remove_file(&db).unwrap();
    let r = run(
        std::slice::from_ref(&block),
        options(0, vec![safe(2)], false),
    )
    .await;
    let e = format!("{:#}", r.err().unwrap());
    assert!(
        e.contains("2 contracts have no address yet, 1 of them"),
        "{e}"
    );
    let page = json!({"accounts": {safe(3).to_string(): {}, safe(5).to_string(): {}}});
    let state = run(&[block, page], options(0, vec![], true))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.meta().seed, Seed::Done { accepted: 0 });
    let all: Vec<Address> = (0..10).map(safe).collect();
    let direct = chain.seed(&dir("seed-direct"), SEEDED_AT).await;
    assert_eq!(state.rows(&all, 1).unwrap(), direct.rows(&all, 1).unwrap());
    let more: Vec<Address> = (0..4).flat_map(|n| [proxy(n), owned(n)]).collect();
    for kind in [2, 3] {
        let same = direct.rows(&more, kind).unwrap();
        assert_eq!(same.iter().flatten().count(), 2);
        assert_eq!(state.rows(&more, kind).unwrap(), same);
    }
    state.check().unwrap();
    drop(state);
    let mut late = options(0, vec![], false);
    late.pass = 4;
    assert!(
        run(&[], late).await.is_err(),
        "a finished seed is not reopened"
    );
}

/// A trial that published nothing binds neither key nor target; and `--to-unit` at the unit
/// the state is at publishes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_state_is_bound_to_a_target_by_what_it_published() {
    let chain = story();
    let d = dir("bound");
    let mut state = chain.seed(&d, at(4, 63)).await;
    state
        .save(|m| {
            m.target = Some(super::state::Target {
                owner: Address::ZERO,
                export: false,
                begun: false,
                export_len: None,
                batches: vec![],
            })
        })
        .unwrap();
    let out = dir("bound-out");
    let s = sink(&state, &out);
    let e = run(&chain, &mut state, &s, &options(4, 5))
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("nothing is published"), "{e:#}");
    drop(s);
    follow(&chain, &mut state, &out, 5, 5).await;
    let head = reader(&out).head_at(5).await.unwrap();
    assert_eq!((head.base, state.meta().published), (5, Some(5)));
    state
        .save(|m| m.target.as_mut().unwrap().owner = Address::ZERO)
        .unwrap();
    let s = sink(&state, &out);
    let e = run(&chain, &mut state, &s, &options(6, 5))
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("is published by"), "{e:#}");
}

#[tokio::test]
async fn a_state_without_the_old_logs_goes_to_no_node() {
    let chain = story();
    let mut state = chain.seed(&dir("late"), at(4, 63)).await;
    state.save(|m| m.logs_since = Some(100)).unwrap();
    let batch = r#"{"usable":true,"batchTTL":10000000,"immutableFlag":true}"#;
    let bee = crate::swarm::bee::Bee::new(crate::addr::stamps::tests::serve(vec![Some(batch)]))
        .unwrap()
        .with_retries(1);
    let stamps =
        crate::addr::stamps::Stamps::open(bee.clone(), B256::repeat_byte(1), vec![], 0, 12)
            .await
            .unwrap();
    let node = crate::sink::Sink::bee(bee, std::sync::Arc::new(stamps), key(), 2);
    let e = run(&chain, &mut state, &node, &options(5, 5))
        .await
        .unwrap_err();
    assert!(
        format!("{e:#}").contains("the logs from block 100 on"),
        "{e:#}"
    );
    follow(&chain, &mut state, &dir("late-out"), 5, 5).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn catching_up_comes_in_steps() {
    let chain = story();
    let mut state = chain.seed(&dir("hours"), SEEDED_AT).await;
    let out = dir("hours-out");
    let s = sink(&state, &out);
    let mut o = options(5, 5);
    o.hours = std::time::Duration::ZERO;
    // One unit a run, until the one it is asked for.
    let e = run(&chain, &mut state, &s, &o).await.unwrap_err();
    assert!(format!("{e:#}").contains("run it again"), "{e:#}");
    assert_eq!(state.meta().units(), Some(3));
    o.hours = std::time::Duration::from_secs(600);
    run(&chain, &mut state, &s, &o).await.unwrap();
    assert_eq!(state.meta().published, Some(5));
}
