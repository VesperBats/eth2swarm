//! The store `crates/wasm/js/test/catalog.test.mjs` reads
//! (`crates/wasm/tests/catalog-store.bin`): three catalog feeds as a node serves their chunks.
//! Regenerate with `E2S_REGENERATE=1 cargo test catalog::node_fixture`.
//!
//! `main` has updates 0 to 6, each of one more dataset than the one before (the last above
//! 4096 bytes); `moved`'s one update names `main` in `movedTo`, `loop`'s names `moved`.
//!
//! Format: `count (u32 LE)`, then per chunk `address ‖ length (u32 LE) ‖ wire`, then `length
//! (u32 LE) ‖` JSON with the owners and the newest file.

use std::collections::BTreeMap;

use alloy::primitives::B256;
use alloy::signers::local::PrivateKeySigner;
use ethswarm_verify::catalog::{Coverage, Dataset, Entry, Moved, Status, TOPIC};
use serde_json::json;

use super::publish::Saved;
use super::render;

const NOW: u64 = 1_798_000_000;

fn key(n: u8) -> PrivateKeySigner {
    PrivateKeySigner::from_bytes(&B256::repeat_byte(n)).unwrap()
}

/// An ended blocks1 segment of `i`, on many batches, so that seven fill two chunks.
fn segment(i: u64) -> Entry {
    Entry {
        dataset: Dataset::Blocks1,
        chain: 1,
        owner: key(100 + i as u8).address(),
        status: Status::Ended,
        coverage: Coverage::Blocks {
            first: i * 100,
            last: Some(i * 100 + 99),
        },
        kinds: vec![11, 12, 13, 14, 15],
        paid_until: Some(20_900),
        rolling: false,
        batches: (0..8).map(|b| B256::repeat_byte(b + 1)).collect(),
    }
}

fn fixture() -> Vec<u8> {
    let mut chunks = BTreeMap::new();
    let mut put = |k: &PrivateKeySigner, index: u64, file: String| {
        let u = Saved::make(k, 1337, B256::ZERO, index, file).unwrap();
        let (content, address, update) = u.bytes().unwrap();
        chunks.extend(content);
        chunks.insert(address, update);
    };
    let (main, moved, looped) = (key(1), key(2), key(3));
    let mut newest = String::new();
    for i in 0..7 {
        let entries: Vec<Entry> = (0..=i).map(segment).collect();
        newest = render(NOW + i, None, &entries).unwrap();
        put(&main, i, newest.clone());
    }
    assert!(newest.len() > 4096);
    for (k, to) in [(&moved, &main), (&looped, &moved)] {
        let to = Moved {
            owner: to.address(),
            topic: TOPIC.into(),
        };
        put(k, 0, render(NOW, Some(&to), &[segment(9)]).unwrap());
    }
    let mut out = (chunks.len() as u32).to_le_bytes().to_vec();
    for (a, w) in &chunks {
        out.extend(a.as_slice());
        out.extend((w.len() as u32).to_le_bytes());
        out.extend(w);
    }
    let meta = serde_json::to_vec(&json!({
        "main": main.address(), "moved": moved.address(), "loop": looped.address(),
        "updated": NOW + 6, "file": newest,
    }))
    .unwrap();
    out.extend((meta.len() as u32).to_le_bytes());
    out.extend(meta);
    out
}

#[test]
fn the_node_fixture_is_current() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/wasm/tests/catalog-store.bin"
    );
    if std::env::var_os("E2S_REGENERATE").is_some() {
        std::fs::write(path, fixture()).unwrap();
    }
    assert!(
        std::fs::read(path).unwrap() == fixture(),
        "{path} is stale: E2S_REGENERATE=1 cargo test catalog::node_fixture"
    );
}
