//! The store `crates/wasm/js/test/addr1-tip.test.mjs` reads
//! (`crates/wasm/tests/addr1-tip-store.bin`), as the publisher writes it. Regenerate with
//! `E2S_REGENERATE=1 cargo test tip_fixture`.
//!
//! Blocks 0 to 556 with made-up hashes. Published are block 39, and 552 to 556, whose anchors
//! name 64 groups each and reach down to block 40, so that a lookup goes on at block 39's. Address `busy` is in every block 40 times (its records are spilled in a
//! group); `quiet` in a few; 400 more once each in block 549, all in one bucket of its group, which
//! is paged (`addr1-tip.test.mjs` holds that its pages file is read).

use super::detect::{Appearance, role};
use super::tip::*;
use crate::sink::Object;
use crate::swarm::file::{chunk_wire, file_tree};
use crate::swarm::soc::{sign, soc_address};
use alloy::primitives::{Address, B256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::Result;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Mutex;

const LAST: u64 = 556;

fn hash(n: u64) -> B256 {
    keccak256(format!("tip-block-{n}"))
}

fn quiet_at(n: u64) -> bool {
    [35, 56, 471, 479, 480, 549, 552, 556].contains(&n)
}

/// 400 addresses of one bucket, at any bucket count up to 32.
fn crowd() -> Vec<Address> {
    (0..u64::MAX)
        .map(|i| Address::from_word(keccak256(i.to_be_bytes())))
        .filter(|a| keccak256(a)[0] < 8)
        .take(400)
        .collect()
}

fn block(n: u64) -> Indexed {
    let app = |slot, address, roles| Appearance {
        block: n,
        slot,
        address,
        roles,
    };
    let mut appearances: Vec<_> = (0..40)
        .map(|s| app(s + 1, Address::repeat_byte(0xb5), role::TO))
        .collect();
    if quiet_at(n) {
        appearances.push(app(3, Address::repeat_byte(0x9e), role::TOPIC));
    }
    if n == 549 {
        for (i, a) in crowd().into_iter().enumerate() {
            appearances.push(app(1 + i as u32, a, role::FROM));
        }
    }
    Indexed {
        number: n,
        // Block 0's is not looked at.
        parent: hash(n.saturating_sub(1)),
        appearances,
    }
}

#[derive(Default)]
struct Made(Mutex<Vec<Object>>);

impl Io for Made {
    async fn read(&self, n: u64, h: B256) -> Result<Option<Indexed>> {
        Ok((h == hash(n)).then(|| block(n)))
    }
    async fn put(&self, objects: Vec<Object>) -> Result<()> {
        self.0.lock().unwrap().extend(objects);
        Ok(())
    }
}

async fn store() -> Vec<u8> {
    let io = Made::default();
    let mut p = Published::default();
    // Asked again for one block until its groups are there, two at a time.
    while !p.block(&io, 1, hash(39), block(39)).await.unwrap() {}
    let mut asked = 0;
    while !p.block(&io, 1, hash(552), block(552)).await.unwrap() {
        asked += 1;
    }
    assert_eq!(asked, 64 / 2 - 1);
    for n in 553..=LAST {
        assert!(p.block(&io, 1, hash(n), block(n)).await.unwrap());
    }
    let owner = PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
    let mut chunks: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
    for o in io.0.into_inner().unwrap() {
        match o {
            Object::Soc {
                identifier,
                payload,
            } => {
                let s = sign(&owner, identifier, payload).unwrap();
                let old = chunks.insert(soc_address(&identifier, &owner.address()), s.wire());
                assert!(old.is_none_or(|old| old == s.wire()));
            }
            Object::File { reference, data } => {
                let root = file_tree(&data, &mut |a, span, p| {
                    chunks.insert(a, chunk_wire(span, p));
                    Ok(())
                });
                assert_eq!(root.unwrap(), reference);
            }
            Object::Chunk { .. } => panic!("the tip index has no loose chunks"),
        }
    }
    let list = |mut e: Vec<(u64, u32, u8)>| {
        e.sort_by(|a, b| b.cmp(a));
        e.iter()
            .map(|(b, s, r)| json!({ "block": b, "slot": s, "roles": r }))
            .collect::<Vec<_>>()
    };
    let of = |a: Address, from: u64| {
        list(
            (from..=LAST)
                .flat_map(|n| block(n).appearances)
                .filter(|x| x.address == a)
                .map(|x| (x.block, x.slot, x.roles))
                .collect(),
        )
    };
    let (busy, quiet) = (Address::repeat_byte(0xb5), Address::repeat_byte(0x9e));
    let once = crowd()[7];
    let hex = |a: Address| a.to_string().to_lowercase();
    let meta = json!({
        "owner": hex(owner.address()),
        "hashes": (0..=LAST).map(|n| hash(n).to_string()).collect::<Vec<_>>(),
        "roles": TIP_ROLES,
        "busy": { "address": hex(busy), "entries": of(busy, 480) },
        "quiet": { "address": hex(quiet), "entries": of(quiet, 32) },
        "once": { "address": hex(once), "entries": of(once, 32) },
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

#[tokio::test]
async fn the_node_fixture_is_current() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/wasm/tests/addr1-tip-store.bin"
    );
    let store = store().await;
    if std::env::var_os("E2S_REGENERATE").is_some() {
        std::fs::write(path, &store).unwrap();
    }
    assert!(
        std::fs::read(path).unwrap() == store,
        "{path} is stale: E2S_REGENERATE=1 cargo test tip_fixture"
    );
}
