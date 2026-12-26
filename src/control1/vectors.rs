//! Reader conformance vectors for control1: parts built at the edges of the format (an empty
//! slice, the most entries a record holds and one more, spill files of a full page and of
//! three, a bucket of one chunk's bytes at most and one that needs pages, a kind no reader
//! knows), heads and the parts each reads, and Safes' slots, admin slots and answers of
//! `owner()` with what they prove, written to `testdata/control1-reader-vectors.txt` for
//! independent readers to decode and compare.
//! Everything the file states is read back from the bytes it lists before it is written, and
//! the test fails when the builder's output changes. Two controllers of one fingerprint are not
//! in the file, since no two known addresses share one: `tests.rs` has them, with a made-up hash.
//! Regenerate with `ETH2SWARM_WRITE_VECTORS=1 cargo test --locked control1::vectors`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use alloy::hex;
use alloy::primitives::{Address, B256, keccak256};

use super::KindRule;
use super::build::{Built, Output, Part, build, sorted};
use super::layout::{
    BASE, BucketBody, BucketRecord, Entries, Entry, HeadRecord, INLINE_MAX, PAGE_ENTRIES,
    bucket_id, decode_page, decode_spill_page, head_id, origin_id, part_id,
};
use super::read;
use super::safe::{self, SINGLETONS};
use super::testkit::{addr, word};
use super::{admin, ownable};
use crate::addr::layout::PAGE_SIZE;
use crate::addr::slice::SliceId;

const PATH: &str = "testdata/control1-reader-vectors.txt";
const RULES: [KindRule; 1] = [KindRule { kind: 1, rule: 1 }];

struct Case {
    name: &'static str,
    about: &'static str,
    base: u32,
    part: SliceId,
    unresolved: u64,
    kinds: Vec<KindRule>,
    /// Controller, and how many contracts of which kind.
    pairs: Vec<(Address, Entry)>,
    absent: Vec<Address>,
    /// Forced bucket count.
    buckets: Option<u32>,
    paged: bool,
    spilled: u64,
}

fn owner(n: u32) -> Address {
    addr(0x0e, n)
}

/// `n` Safes of owner `o`.
fn safes(o: u32, n: usize) -> Vec<(Address, Entry)> {
    (0..n as u32)
        .map(|i| {
            let contract = addr(0x5a, o * 10_000 + i);
            (owner(o), Entry { contract, kind: 1 })
        })
        .collect()
}

fn cases() -> Vec<Case> {
    let case = |name, about, part, pairs: Vec<(Address, Entry)>| Case {
        name,
        about,
        base: 400_000,
        part,
        unresolved: 0,
        kinds: RULES.to_vec(),
        pairs,
        absent: vec![owner(999_999)],
        buckets: None,
        paged: false,
        spilled: 0,
    };
    let full = INLINE_MAX as usize;
    vec![
        case("empty", "a slice of a unit without news", (0, 6), vec![]),
        case(
            "inline",
            "one entry, and the most a record holds",
            (1, 2),
            [safes(1, 1), safes(2, full)].concat(),
        ),
        Case {
            spilled: 3,
            unresolved: 7,
            ..case(
                "spilled",
                "one entry too many for a record, a spill file of one full page, and one of \
                 three pages; the base",
                BASE,
                [
                    safes(3, full + 1),
                    safes(4, PAGE_ENTRIES),
                    safes(5, 2 * PAGE_ENTRIES + 1),
                    safes(6, 1),
                ]
                .concat(),
            )
        },
        Case {
            buckets: Some(1),
            paged: true,
            spilled: 1,
            ..case(
                "paged",
                "one bucket whose records take pages, one of them spilled",
                (3, 0),
                (0..500)
                    .flat_map(|o| safes(o, if o == 77 { 30 } else { 1 + o as usize % 4 }))
                    .collect(),
            )
        },
        case(
            "buckets",
            "several buckets",
            BASE,
            (0..300)
                .flat_map(|o| safes(o, 1 + o as usize % 3))
                .collect(),
        ),
        Case {
            kinds: vec![RULES[0], KindRule { kind: 200, rule: 3 }],
            ..case(
                "unknown-kind",
                "a kind no reader knows yet, beside a Safe, on the same contract",
                (0, 0),
                [1, 200]
                    .map(|kind| {
                        let contract = addr(0x5a, 1);
                        (owner(1), Entry { contract, kind })
                    })
                    .to_vec(),
            )
        },
    ]
}

/// What the part gives for `a`, with this crate's readers: how it is stored, its entries.
fn lookup(
    built: &Built,
    buckets: &[Vec<u8>],
    files: &BTreeMap<B256, Vec<u8>>,
    a: &Address,
) -> (String, Vec<Entry>) {
    let k = read::bucket(&built.record, a);
    let (mut form, records) =
        match read::bucket_records(&built.record, &buckets[k as usize], a).unwrap() {
            read::BucketHit::Records(r) => ("inline".to_owned(), r),
            read::BucketHit::Paged { pages_ref, .. } => (
                "paged".to_owned(),
                files[&pages_ref]
                    .chunks(PAGE_SIZE)
                    .flat_map(|p| read::page(p, a).unwrap().1)
                    .collect(),
            ),
        };
    let mut out = Vec::new();
    for r in records {
        match r.entries {
            Entries::Inline(es) => out.extend(es),
            Entries::Spilled { count, spill_ref } => {
                form += "+spilled";
                for (i, p) in files[&spill_ref].chunks(PAGE_SIZE).enumerate() {
                    out.extend(decode_spill_page(p, i as u64, count).unwrap());
                }
            }
        }
    }
    (form, out)
}

fn render() -> String {
    let mut out = String::from(
        "# control1 reader conformance vectors (eth2swarm src/control1/vectors.rs; format:\n\
         # docs/control-index.md).\n\
         # Regenerate: ETH2SWARM_WRITE_VECTORS=1 cargo test --locked control1::vectors\n\
         # Every case is one part. The payloads are those of the SOCs (not signed here); a file\n\
         # is listed with its Swarm reference. Everything listed was read back from these bytes\n\
         # by eth2swarm's decoders. The addresses are made up.\n\
         #   id <record> <identifier on chain 1>\n\
         #   head <n> <payload> <parts a lookup reads, level:index, in order>  (0: the origin)\n\
         #   case <name> <what it covers>\n\
         #   part <base> <level> <index> <descriptor payload>\n\
         #   bucket <k> <payload>  (every bucket of the part)\n\
         #   file <reference> <bytes>  (spill and pages files)\n\
         #   controller <address> <inline|paged>[+spilled] <contract:kind,...>\n\
         #   absent <address>\n\
         #   safe <owner> <slot 0> <owners[owner]> <owner count> <threshold> <slot of\n\
         #     owners[owner]> <owner:version|notOnList:version|notListed>\n\
         #   adminSlot <slot>\n\
         #   admin <value of the slot> <admin|none>\n\
         #   answer <what owner() returned, - for nothing> <owner, zeros for nobody|none>\n\
         #   event <topics, comma-separated> <data, - for none> <new owner, zeros for\n\
         #     nobody|none: the log does not count>\n",
    );
    let ids = [
        ("origin", origin_id(1)),
        ("head:5", head_id(1, 5)),
        ("400000:base", part_id(1, 400_000, BASE)),
        ("400000:slice:3:0", part_id(1, 400_000, (3, 0))),
        ("400000:base:bucket:7", bucket_id(1, 400_000, BASE, 7)),
        (
            "400000:slice:3:0:bucket:7",
            bucket_id(1, 400_000, (3, 0), 7),
        ),
    ];
    for (name, id) in ids {
        writeln!(out, "id {name} {}", hex::encode(id)).unwrap();
    }
    let mut origin = None;
    for (n, base) in [(0, 400_000), (1, 400_000), (13, 400_000), (20, 400_020)] {
        let h = HeadRecord {
            base,
            units: 400_000 + n,
            last_block_hash: keccak256(format!("block {n}")),
            last_block_timestamp: 1_700_000_000 + 768 * n as u64,
            kinds: RULES.to_vec(),
        };
        let payload = h.encode();
        let origin = origin.get_or_insert_with(|| read::origin(&payload).unwrap());
        assert_eq!(read::head(origin, n as u64, &payload).unwrap(), h);
        let parts: Vec<_> = read::parts(&h)
            .iter()
            .map(|(l, i)| format!("{l}:{i}"))
            .collect();
        writeln!(out, "head {n} {} {}", hex::encode(payload), parts.join(",")).unwrap();
    }
    for case in cases() {
        let part = Part {
            base: case.base,
            part: case.part,
            last_block_hash: keccak256(case.name),
            unresolved: case.unresolved,
            kinds: &case.kinds,
        };
        let pairs: Vec<_> = case.pairs.iter().map(|(a, e)| (keccak256(a), *e)).collect();
        let (mut files, mut buckets) = (BTreeMap::new(), Vec::new());
        let built = build(&part, &sorted(pairs), case.buckets, &mut |o| {
            match o {
                Output::File(r, f) => drop(files.insert(r, f)),
                Output::Bucket(k, b) => {
                    assert_eq!(k as usize, buckets.len());
                    buckets.push(b);
                }
            }
            Ok(())
        })
        .unwrap();
        assert_eq!((built.paged > 0, built.spilled), (case.paged, case.spilled));
        let (level, index) = case.part;
        writeln!(out, "case {} {}", case.name, case.about).unwrap();
        let payload = built.record.encode();
        let same = read::part(case.base, case.part, &payload).unwrap();
        assert_eq!(same, built.record);
        writeln!(
            out,
            "part {} {level} {index} {}",
            case.base,
            hex::encode(payload)
        )
        .unwrap();
        for (k, b) in buckets.iter().enumerate() {
            let rec = BucketRecord::decode(b).unwrap();
            if let BucketBody::Paged { pages_ref, .. } = rec.body {
                files[&pages_ref]
                    .chunks(PAGE_SIZE)
                    .for_each(|p| drop(decode_page(p).unwrap()));
            }
            writeln!(out, "bucket {k} {}", hex::encode(b)).unwrap();
        }
        for (r, f) in &files {
            writeln!(out, "file {} {}", hex::encode(r), hex::encode(f)).unwrap();
        }
        let mut of: BTreeMap<Address, Vec<Entry>> = BTreeMap::new();
        for (a, e) in &case.pairs {
            of.entry(*a).or_default().push(*e);
        }
        for (a, mut want) in of {
            want.sort();
            let (form, got) = lookup(&built, &buckets, &files, &a);
            assert_eq!(got, want);
            let list: Vec<_> = got
                .iter()
                .map(|e| format!("{}:{}", hex::encode(e.contract), e.kind))
                .collect();
            writeln!(
                out,
                "controller {} {form} {}",
                hex::encode(a),
                list.join(",")
            )
            .unwrap();
        }
        for a in &case.absent {
            assert!(lookup(&built, &buckets, &files, a).1.is_empty());
            writeln!(out, "absent {}", hex::encode(a)).unwrap();
        }
    }
    let (o, next) = (owner(1), owner(2).into_word());
    let end = safe::SENTINEL.into_word();
    let mut dirty = SINGLETONS[7].address.into_word();
    dirty[0] = 1;
    let mut safes: Vec<(Address, B256, B256)> = SINGLETONS
        .iter()
        .map(|s| (o, s.address.into_word(), next))
        .collect();
    let s = SINGLETONS[7].address.into_word();
    safes.extend([
        (o, s, end),
        (o, s, B256::ZERO),
        (safe::SENTINEL, s, next),
        (Address::ZERO, s, next),
        (o, dirty, next),
        (o, B256::ZERO, next),
        (o, owner(3).into_word(), next),
    ]);
    let mut safes: Vec<_> = safes
        .into_iter()
        .map(|(a, slot0, link)| (a, slot0, link, word(3), word(2)))
        .collect();
    safes.extend([
        (o, s, next, word(0), word(2)),
        (o, s, next, word(3), word(0)),
    ]);
    for (a, slot0, link, count, threshold) in safes {
        let values = [slot0, link, count, threshold];
        let says = match safe::check(&a, &values) {
            safe::Check::Owner { singleton, .. } => format!("owner:{}", singleton.version),
            safe::Check::NotOwner { singleton } => format!("notOnList:{}", singleton.version),
            safe::Check::NotListed => "notListed".into(),
        };
        let v = values.map(hex::encode).join(" ");
        writeln!(
            out,
            "safe {} {v} {} {says}",
            hex::encode(a),
            hex::encode(safe::owner_slot(&a))
        )
        .unwrap();
    }
    let none = |a: Option<Address>| a.map_or("none".into(), hex::encode);
    let some = |b: &[u8]| {
        if b.is_empty() {
            "-".into()
        } else {
            hex::encode(b)
        }
    };
    writeln!(out, "adminSlot {}", hex::encode(admin::ADMIN_SLOT)).unwrap();
    for v in [next, B256::ZERO, dirty] {
        writeln!(out, "admin {} {}", hex::encode(v), none(admin::admin(&v))).unwrap();
    }
    let two = [next, end].concat();
    for v in [
        next.as_slice(),
        B256::ZERO.as_slice(),
        dirty.as_slice(),
        &[],
        &two,
        &two[..31],
    ] {
        writeln!(out, "answer {} {}", some(v), none(ownable::answer(v))).unwrap();
    }
    let t = ownable::TRANSFERRED;
    for (topics, data) in [
        (vec![t, end, next], &[][..]),
        (vec![t, next, B256::ZERO], &[]),
        (vec![t], &two),
        (vec![t, end], next.as_slice()),
        (vec![t, end, dirty], &[]),
        (vec![t, end, next], &two),
        (vec![end, end, next], &[]),
    ] {
        let new = none(ownable::transferred(&topics, data));
        let topics: Vec<_> = topics.iter().map(hex::encode).collect();
        writeln!(out, "event {} {} {new}", topics.join(","), some(data)).unwrap();
    }
    out
}

#[test]
fn the_reader_vectors_are_current() {
    let path = format!("{}/{PATH}", env!("CARGO_MANIFEST_DIR"));
    let now = render();
    if std::env::var_os("ETH2SWARM_WRITE_VECTORS").is_some() {
        std::fs::write(&path, &now).unwrap();
    }
    assert!(
        std::fs::read_to_string(&path).unwrap() == now,
        "{PATH} is stale: ETH2SWARM_WRITE_VECTORS=1 cargo test control1::vectors"
    );
}
