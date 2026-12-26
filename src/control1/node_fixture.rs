//! The store `crates/wasm/js/test/control1.test.mjs` reads
//! (`crates/wasm/tests/control1-store.bin`): a made-up control1 index, as a node would serve
//! its chunks, and a flat state1 base at its newest head's block with the Safes it lists.
//! Regenerate with `E2S_REGENERATE=1 cargo test control1::node_fixture`.
//!
//! Heads 0 to 5 announce 10 to 15 units: 10 to 13 on base 10, 14 and 15 on base 14. `busy`
//! owns 500 Safes in base 10 (a spill file of three pages) and one more from unit 11 on;
//! 400 more owners make its one bucket a paged one. `late` is in slice (0, 2) only. On base 14
//! `few` owns four contracts, as the index says: a Safe that is one, a Safe that has removed
//! it, a contract that is no Safe, and an address without an account; it is the admin of two
//! proxies, one of which has another by now; and the owner of one contract.
//!
//! Two more indexes, each under an owner of its own: `forged`, whose base covers another kind
//! than its head says and whose second head's base names a spill file of too few pages; and
//! `future`, well formed, with a kind no reader knows.
//!
//! Format: `count (u32 LE)`, then per chunk `address ‖ length (u32 LE) ‖ wire`, then `length
//! (u32 LE) ‖` JSON.

use std::collections::BTreeMap;

use alloy::consensus::Header;
use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use ethswarm_verify::state1::account::Account;
use ethswarm_verify::state1::testkit;
use serde_json::json;

use super::KindRule;
use super::admin::ADMIN_SLOT;
use super::build::{Built, Output, Part, build, sorted};
use super::layout::{
    BASE, BucketBody, BucketRecord, Entries, Entry, HeadRecord, bucket_id, head_id, origin_id,
    part_id,
};
use super::safe::{SENTINEL, SINGLETON_SLOT, SINGLETONS, count_slot, owner_slot, threshold_slot};
use super::testkit::{addr, word};
use crate::accumulator::{depth_for, root_of};
use crate::addr::slice::SliceId;
use crate::swarm::file::{chunk_wire, file_tree};
use crate::swarm::soc::{sign, soc_address};

const SAFE: KindRule = KindRule { kind: 1, rule: 1 };
const ADMIN: KindRule = KindRule { kind: 2, rule: 1 };
const OWNER: KindRule = KindRule { kind: 3, rule: 1 };
const ALL: [KindRule; 3] = [SAFE, ADMIN, OWNER];

#[derive(Default)]
struct Store(BTreeMap<B256, Vec<u8>>);

impl Store {
    fn file(&mut self, data: &[u8]) -> B256 {
        file_tree(data, &mut |a, span, p| {
            self.0.insert(a, chunk_wire(span, p));
            Ok(())
        })
        .unwrap()
    }

    fn soc(&mut self, signer: &PrivateKeySigner, id: B256, payload: Vec<u8>) {
        let s = sign(signer, id, payload).unwrap();
        self.0.insert(soc_address(&id, &signer.address()), s.wire());
    }

    fn part(&mut self, k: &PrivateKeySigner, (built, out): (Built, Vec<Output>)) {
        let (base, part) = (built.record.base, built.record.part);
        for o in out {
            match o {
                Output::File(_, f) => drop(self.file(&f)),
                Output::Bucket(b, p) => self.soc(k, bucket_id(1, base, part, b), p),
            }
        }
        self.soc(k, part_id(1, base, part), built.record.encode());
    }

    fn head(&mut self, k: &PrivateKeySigner, n: u64, h: &HeadRecord) {
        if n == 0 {
            self.soc(k, origin_id(1), h.encode());
        }
        self.soc(k, head_id(1, n), h.encode());
    }
}

fn owner(n: u32) -> Address {
    addr(0x0e, n)
}

fn safe(n: u32) -> Address {
    addr(0x5a, n)
}

fn entry(o: Address, contract: Address, kind: u8) -> (B256, Entry) {
    (keccak256(o), Entry { contract, kind })
}

/// A part of one bucket.
fn part(
    base: u32,
    part: SliceId,
    kinds: &[KindRule],
    pairs: Vec<(B256, Entry)>,
) -> (Built, Vec<Output>) {
    let mut out = Vec::new();
    let p = Part {
        base,
        part,
        last_block_hash: keccak256(format!("{base} {part:?}")),
        unresolved: if part == BASE { 3 } else { 0 },
        kinds,
    };
    let built = build(&p, &sorted(pairs), Some(1), &mut |o| {
        out.push(o);
        Ok(())
    })
    .unwrap();
    (built, out)
}

fn head(base: u32, units: u32, kinds: &[KindRule]) -> HeadRecord {
    HeadRecord {
        base,
        units,
        last_block_hash: keccak256(format!("head {units}")),
        last_block_timestamp: 1_700_000_000 + units as u64 * 768,
        kinds: kinds.to_vec(),
    }
}

fn fixture() -> Vec<u8> {
    let mut store = Store::default();
    let key = |n: u8| PrivateKeySigner::from_bytes(&B256::repeat_byte(n)).unwrap();
    let (good, forged, future, state) = (key(0x61), key(0x62), key(0x63), key(0x64));
    let (busy, late, few) = (owner(1000), owner(1001), owner(1002));
    let spare = [SAFE, KindRule { kind: 200, rule: 3 }];

    let mut base10: Vec<_> = (0..500).map(|n| entry(busy, safe(n), 1)).collect();
    base10.extend((0..400).map(|n| entry(owner(n), safe(1000 + n), 1)));
    store.part(&good, part(10, BASE, &ALL, base10));
    let u11 = entry(busy, safe(5000), 1);
    let u13 = [entry(late, safe(5001), 1), entry(busy, safe(5000), 1)];
    store.part(&good, part(10, (0, 0), &ALL, vec![u11]));
    store.part(&good, part(10, (1, 0), &ALL, vec![u11]));
    store.part(&good, part(10, (0, 2), &ALL, u13.to_vec()));
    // On base 14: what the state below proves, and does not.
    let (kept, left, other, none) = (safe(1), safe(2), addr(0xcc, 1), addr(0xcc, 2));
    let four = [kept, left, other, none].map(|c| entry(few, c, 1));
    let (proxy, moved) = (addr(0xad, 1), addr(0xad, 2));
    let mut seven = four.to_vec();
    seven.extend([(proxy, 2), (moved, 2), (other, 3)].map(|(c, kind)| entry(few, c, kind)));
    store.part(&good, part(14, BASE, &ALL, seven));
    store.part(&good, part(14, (0, 0), &ALL, vec![]));
    let units = [(10, 10), (10, 11), (10, 12), (10, 13), (14, 14), (14, 15)];
    for (n, (base, units)) in units.into_iter().enumerate() {
        store.head(&good, n as u64, &head(base, units, &ALL));
    }

    // The base covers a kind more than its head.
    store.part(&forged, part(10, BASE, &spare, four.to_vec()));
    store.head(&forged, 0, &head(10, 10, &[SAFE]));
    // A spill file of two pages under a record that counts the entries of three.
    let (mut built, mut out) = part(
        11,
        BASE,
        &[SAFE],
        (0..300).map(|n| entry(busy, safe(n), 1)).collect(),
    );
    let Some(Output::Bucket(0, b)) = out.last_mut() else {
        panic!("one bucket, last")
    };
    let mut rec = BucketRecord::decode(b).unwrap();
    let BucketBody::Inline(records) = &mut rec.body else {
        panic!("inline")
    };
    let Entries::Spilled { count, .. } = &mut records[0].entries else {
        panic!("spilled")
    };
    *count = 500;
    *b = rec.encode();
    built.record.entries = 500;
    built.record.buckets_root = root_of(vec![keccak256(&*b)], depth_for(1));
    store.part(&forged, (built, out));
    store.head(&forged, 1, &head(11, 11, &[SAFE]));

    let two = vec![entry(few, kept, 1), entry(few, kept, 200)];
    store.part(&future, part(10, BASE, &spare, two));
    store.head(&future, 0, &head(10, 10, &spare));

    // The state at the last head's block.
    let at = 15 * 64 - 1;
    let singleton = SINGLETONS[8].address.into_word();
    let uint = |v: B256| U256::from_be_bytes(v.0);
    let slots = |links: &[(Address, Address)], singleton: B256| -> Vec<(B256, U256)> {
        let mut s = vec![
            (SINGLETON_SLOT, uint(singleton)),
            (count_slot(), uint(word(links.len() as u64 - 1))),
            (threshold_slot(), uint(word(2))),
        ];
        s.extend(
            links
                .iter()
                .map(|(a, b)| (owner_slot(a), uint(b.into_word()))),
        );
        s
    };
    let three = [
        (SENTINEL, few),
        (few, owner(1)),
        (owner(1), owner(2)),
        (owner(2), SENTINEL),
    ];
    let without = [(SENTINEL, owner(1)), (owner(1), SENTINEL)];
    let code_hash = keccak256(b"a proxy's code");
    let (mut accounts, mut contracts) = (Vec::new(), Vec::new());
    for (a, s) in [
        (kept, slots(&three, singleton)),
        (left, slots(&without, singleton)),
        (other, slots(&three, addr(0x99, 1).into_word())),
        (proxy, vec![(ADMIN_SLOT, uint(few.into_word()))]),
        (moved, vec![(ADMIN_SLOT, uint(owner(1).into_word()))]),
    ] {
        let (by_key, storage_root) = testkit::small_storage(&s);
        let account = Account {
            nonce: 1,
            balance: U256::ZERO,
            storage_root,
            code_hash,
        };
        accounts.push((keccak256(a), account));
        contracts.push((keccak256(a), by_key));
    }
    let root = testkit::flat(1, at, B256::ZERO, &accounts).root;
    let header = Header {
        number: at,
        state_root: root,
        ..Default::default()
    };
    let rlp = alloy::rlp::encode(&header);
    let base = testkit::flat(1, at, keccak256(&rlp), &accounts);
    for (id, payload) in base.records {
        store.soc(&state, id, payload);
    }
    contracts.sort_by_key(|c| c.0);
    let (id, companion) = testkit::flat_companion(1, at, &contracts);
    store.soc(&state, id, companion);

    let lower = |a: Address| a.to_string().to_lowercase();
    let meta = json!({
        "owner": lower(good.address()),
        "forgedOwner": lower(forged.address()),
        "futureOwner": lower(future.address()),
        "stateOwner": lower(state.address()),
        "busy": lower(busy), "late": lower(late), "few": lower(few), "one": lower(owner(7)),
        "absent": lower(owner(999_999)),
        "kept": lower(kept), "left": lower(left), "other": lower(other), "none": lower(none),
        "proxy": lower(proxy), "moved": lower(moved),
        "singleton": lower(SINGLETONS[8].address),
        "codeHash": code_hash.to_string(),
        "header": { "number": at, "rlp": alloy::hex::encode_prefixed(&rlp) },
    });
    let mut out = Vec::new();
    out.extend((store.0.len() as u32).to_le_bytes());
    for (a, wire) in &store.0 {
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
        "/crates/wasm/tests/control1-store.bin"
    );
    if std::env::var_os("E2S_REGENERATE").is_some() {
        std::fs::write(path, fixture()).unwrap();
    }
    assert!(
        std::fs::read(path).unwrap() == fixture(),
        "{path} is stale: E2S_REGENERATE=1 cargo test control1::node_fixture"
    );
}
