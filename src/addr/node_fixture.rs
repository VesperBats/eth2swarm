//! The store `crates/wasm/js/test/addr1.test.mjs` reads (`crates/wasm/tests/addr1-store.bin`):
//! an addr1 index of made-up appearances, as a node would serve its chunks. Regenerate with
//! `E2S_REGENERATE=1 cargo test addr::node_fixture`.
//!
//! The index starts at unit 5 (block 320); heads 0 to 4 announce 6 to 10 units (up to block
//! 639). The newest head reads slices (1, 4) and (3, 0). Address `busy` appears in every
//! block, 40 times, so its records are spilled to files of several pages (6 in (3, 0), so
//! that a search reads pages with a gap between them); `quiet` a few
//! times; `late` twice, in (1, 4) only; 400 more addresses once each, in one bucket per slice,
//! which makes the buckets of (3, 0) and (1, 2) paged.
//!
//! Five forged indexes, each under an owner of its own and without the 400 (so every bucket is
//! inline), are as the reader must refuse them: `busy`'s spill file in (3, 0) with its first
//! two pages swapped, its first page cut one entry early (the rest moved on), its record
//! stating one entry more, or fewer entries than the file has pages; and (1, 4) detecting
//! other roles than (3, 0). A sixth, under its own owner too, is well formed: a second record
//! shares `busy`'s fingerprint in (3, 0) (a collision), with entries at slots `busy` has.
//!
//! Format: `count (u32 LE)`, then per chunk `address ‖ length (u32 LE) ‖ wire`, then `length
//! (u32 LE) ‖` JSON with the owners, the addresses and their entries, newest first.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use serde_json::json;

use super::detect::{Appearance, role};
use super::layout::{
    AddressRecord, BucketBody, BucketRecord, Entries, Entry, HeadRecord, PAGE_SIZE, UNIT_BLOCKS,
    bucket_id, decode_spill_page, head_id, held_first_block, last_block, origin_id, slice_id,
    spill_file,
};
use super::slice::{BuiltSlice, SliceId, build_forced, fingerprint};
use crate::accumulator::{Tree, depth_for};
use crate::swarm::file::{chunk_wire, file_tree};
use crate::swarm::soc::{sign, soc_address};
use ethswarm_verify::addr::read::slices;
use ethswarm_verify::file::file_reference;

const FIRST_UNIT: u64 = 5;
const N0: u64 = 6;
const HEADS: u64 = 5;
/// The slices' detected roles: all but `TRACE`, as an importer without traces.
const ROLES: u8 = !role::TRACE;

fn block_hash(n: u64) -> B256 {
    keccak256(format!("block-{n}"))
}

/// What a forged index changes.
#[derive(Clone, Copy, PartialEq)]
enum Forge {
    None,
    Swapped,
    Early,
    CountUp,
    CountLow,
    Roles,
    /// Not a forgery: a second record with `busy`'s fingerprint (a collision), with entries
    /// at slots `busy` has too.
    Collision,
}

/// The descriptor's `buckets_root` for its one bucket as changed, as `addr-verify` hashes it
/// (a tree of the buckets' payload hashes), so that a forged index fails for what it plants.
fn root_again(built: &mut BuiltSlice) {
    assert_eq!(built.buckets.len(), 1);
    let leaf = keccak256(&built.buckets[0]);
    built.record.buckets_root = Tree::new(&[leaf], depth_for(1)).root();
}

/// The entries of the record that collides with `busy`'s.
fn collision() -> Vec<Entry> {
    [(330, 0), (330, 1), (331, 5), (400, 39)]
        .map(|(block, slot)| Entry {
            block,
            slot,
            roles: role::WORD,
        })
        .to_vec()
}

/// `busy`'s record in the one bucket of slice `built`, changed as `forge` says.
fn forge_busy(built: &mut BuiltSlice, busy: Address, forge: Forge) {
    let base = built.record.first_block;
    let mut b = BucketRecord::decode(&built.buckets[0], base).unwrap();
    let BucketBody::Inline(records) = &mut b.body else {
        panic!("a forged index's buckets are inline")
    };
    let fp = fingerprint(&keccak256(busy));
    if forge == Forge::Collision {
        let at = records.iter().position(|r| r.fp == fp).unwrap();
        records.insert(
            at + 1,
            AddressRecord {
                fp,
                entries: Entries::Inline(collision()),
            },
        );
        built.buckets[0] = b.encode();
        // The descriptor's counts too stay true: one address record more, its entries.
        built.record.addresses += 1;
        built.record.appearances += collision().len() as u64;
        root_again(built);
        return;
    }
    let rec = records.iter_mut().find(|r| r.fp == fp).unwrap();
    let Entries::Spilled { count, spill_ref } = &mut rec.entries else {
        panic!("busy is spilled")
    };
    match forge {
        Forge::Swapped => {
            let file = &built.files.iter().find(|f| f.0 == *spill_ref).unwrap().1;
            let mut pages: Vec<&[u8]> = file.chunks(PAGE_SIZE).collect();
            assert_eq!(pages.len(), 6);
            pages.swap(0, 1);
            let swapped = pages.concat();
            *spill_ref = file_reference(&swapped);
            built.files.push((*spill_ref, swapped));
        }
        Forge::Early => {
            let file = &built.files.iter().find(|f| f.0 == *spill_ref).unwrap().1;
            let (first, last) = (base, built.record.last_block());
            let per_page: Vec<Vec<Entry>> = file
                .chunks(PAGE_SIZE)
                .map(|p| decode_spill_page(p, first, last).unwrap())
                .collect();
            let n0 = per_page[0].len();
            let entries = per_page.concat();
            let mut early = spill_file(&entries[..n0 - 1]);
            early.resize(PAGE_SIZE, 0);
            early.extend(spill_file(&entries[n0 - 1..]));
            // As many pages as before, so the search reads the pages the test names.
            assert_eq!(early.len().div_ceil(PAGE_SIZE), 6);
            *spill_ref = file_reference(&early);
            built.files.push((*spill_ref, early));
        }
        Forge::CountUp => *count += 1,
        Forge::CountLow => *count = 2,
        Forge::None | Forge::Roles | Forge::Collision => unreachable!(),
    }
    built.buckets[0] = b.encode();
    root_again(built);
}

/// The index of `apps` signed by `owner`, as `forge` says, into `chunks`; the slices whose
/// buckets are paged.
fn publish(
    owner: &PrivateKeySigner,
    apps: &[Appearance],
    forge: Forge,
    busy: Address,
    chunks: &mut BTreeMap<B256, Vec<u8>>,
) -> Vec<[u32; 2]> {
    let soc = |id: B256, payload: Vec<u8>, chunks: &mut BTreeMap<B256, Vec<u8>>| {
        let s = sign(owner, id, payload).unwrap();
        chunks.insert(soc_address(&id, &owner.address()), s.wire());
    };
    let heads: Vec<HeadRecord> = (0..HEADS)
        .map(|n| {
            let units = N0 + n;
            HeadRecord {
                first_unit: FIRST_UNIT,
                units,
                last_block_hash: block_hash(units * UNIT_BLOCKS - 1),
                last_block_timestamp: 1_000 + units,
                pending: vec![],
            }
        })
        .collect();
    let every: BTreeSet<SliceId> = heads.iter().flat_map(slices).collect();
    let mut paged = Vec::new();
    for s in &every {
        let (lo, hi) = (held_first_block(s.0, s.1, FIRST_UNIT), last_block(s.0, s.1));
        let held: Vec<_> = apps
            .iter()
            .filter(|a| (lo..=hi).contains(&a.block))
            .copied()
            .collect();
        let roles = if forge == Forge::Roles && *s == (1, 4) {
            ROLES & !role::BLOCK
        } else {
            ROLES
        };
        let mut built = build_forced(*s, FIRST_UNIT, &held, block_hash(hi), roles, 1).unwrap();
        if !matches!(forge, Forge::None | Forge::Roles) && *s == (3, 0) {
            forge_busy(&mut built, busy, forge);
        }
        for (_, f) in &built.files {
            file_tree(f, &mut |a, span, p| {
                chunks.insert(a, chunk_wire(span, p));
                Ok(())
            })
            .unwrap();
        }
        if built.paged > 0 {
            paged.push([s.0 as u32, s.1]);
        }
        for (k, payload) in built.buckets.into_iter().enumerate() {
            soc(bucket_id(1, s.0, s.1, k as u32), payload, chunks);
        }
        soc(slice_id(1, s.0, s.1), built.record.encode(), chunks);
    }
    soc(origin_id(1), heads[0].encode(), chunks);
    for (n, h) in heads.iter().enumerate() {
        soc(head_id(1, n as u64), h.encode(), chunks);
    }
    paged
}

fn fixture() -> Vec<u8> {
    let owner = PrivateKeySigner::from_bytes(&B256::repeat_byte(8)).unwrap();
    let busy = Address::repeat_byte(0xb1);
    let quiet = Address::repeat_byte(0x9e);
    let late = Address::repeat_byte(0x1a);
    let first = FIRST_UNIT * UNIT_BLOCKS;
    let last = (N0 + HEADS - 1) * UNIT_BLOCKS - 1;

    let mut apps = Vec::new();
    for block in first..=last {
        for slot in 0..40u32 {
            let roles = [role::FROM, role::TO, role::EMITTER | role::TOPIC][slot as usize % 3];
            apps.push(Appearance {
                block,
                slot,
                address: busy,
                roles,
            });
        }
    }
    for block in [first, first + 7, 400, 513, last] {
        apps.push(Appearance {
            block,
            slot: 3,
            address: quiet,
            roles: role::WORD,
        });
    }
    for block in [600, last] {
        apps.push(Appearance {
            block,
            slot: 5,
            address: late,
            roles: role::TO,
        });
    }
    let forged_apps = apps.clone();
    // Once each, in the slice (3, 0) (blocks 320 to 511) and the slice (1, 2) (320 to 383).
    for i in 0..400u64 {
        apps.push(Appearance {
            block: first + i % 60,
            slot: 1 + (i / 60) as u32,
            address: Address::from_word(keccak256(i.to_be_bytes())),
            roles: role::TOPIC,
        });
    }

    let mut chunks: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
    let paged = publish(&owner, &apps, Forge::None, busy, &mut chunks);
    let mut forged = serde_json::Map::new();
    for (k, (name, forge)) in [
        ("swapped", Forge::Swapped),
        ("early", Forge::Early),
        ("countUp", Forge::CountUp),
        ("countLow", Forge::CountLow),
        ("roles", Forge::Roles),
        ("collision", Forge::Collision),
    ]
    .into_iter()
    .enumerate()
    {
        let o = PrivateKeySigner::from_bytes(&B256::repeat_byte(10 + k as u8)).unwrap();
        publish(&o, &forged_apps, forge, busy, &mut chunks);
        forged.insert(name.into(), o.address().to_string().to_lowercase().into());
    }

    let newest_first = |a: Address| {
        let mut e: Vec<_> = apps.iter().filter(|x| x.address == a).collect();
        e.sort_by_key(|x| std::cmp::Reverse((x.block, x.slot)));
        e.iter()
            .map(|x| json!({ "block": x.block, "slot": x.slot, "roles": x.roles }))
            .collect::<Vec<_>>()
    };
    let meta = json!({
        "owner": owner.address().to_string().to_lowercase(),
        "roles": ROLES,
        "busy": { "address": busy.to_string().to_lowercase(), "entries": newest_first(busy) },
        "quiet": { "address": quiet.to_string().to_lowercase(), "entries": newest_first(quiet) },
        "late": { "address": late.to_string().to_lowercase(), "entries": newest_first(late) },
        "collision": collision()
            .iter()
            .map(|e| json!({ "block": e.block, "slot": e.slot, "roles": e.roles }))
            .collect::<Vec<_>>(),
        "forged": forged,
        "once": Address::from_word(keccak256(7u64.to_be_bytes())).to_string().to_lowercase(),
        "absent": Address::repeat_byte(0x55).to_string().to_lowercase(),
        "paged": paged,
    });

    let mut out = Vec::new();
    out.extend((chunks.len() as u32).to_le_bytes());
    for (a, wire) in &chunks {
        out.extend(a.as_slice());
        out.extend((wire.len() as u32).to_le_bytes());
        out.extend(wire);
    }
    let meta = serde_json::to_vec(&meta).unwrap();
    out.extend((meta.len() as u32).to_le_bytes());
    out.extend(meta);
    out
}

#[test]
fn the_node_fixture_is_current() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/wasm/tests/addr1-store.bin"
    );
    if std::env::var_os("E2S_REGENERATE").is_some() {
        std::fs::write(path, fixture()).unwrap();
    }
    assert!(
        std::fs::read(path).unwrap() == fixture(),
        "{path} is stale: E2S_REGENERATE=1 cargo test addr::node_fixture"
    );
}
