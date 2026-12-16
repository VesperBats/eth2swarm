//! The store `crates/wasm/js/test/tx1.test.mjs` reads (`crates/wasm/tests/tx1-store.bin`): a
//! made-up chain published to blocks1, with signed transactions in a few blocks, and a tx1
//! index over it from the unit before blocks1's first block, as a node would serve their
//! chunks. Regenerate with `E2S_REGENERATE=1 cargo test tx::node_fixture`.
//!
//! The chain is blocks 24,000,030 to 24,000,191 of period 1,700 (blocks1's test chain,
//! `src/blocks1/read.rs`). tx1 starts at unit 375,000 (block 24,000,000): its first 30 blocks
//! are not in blocks1, and the index lists made-up hashes there, enough for the slices that
//! hold them to keep their one bucket in a pages file of a dozen pages and more. Heads 0 to 2 cover
//! units 375,000 to 375,002 (up to block 24,000,191).
//!
//! Format: `count (u32 LE)`, then per chunk `address ‖ length (u32 LE) ‖ wire`, then `length
//! (u32 LE) ‖` JSON with the owners, the blocks' hashes and the cases the test looks up.

use std::collections::{BTreeMap, BTreeSet};

use alloy::consensus::proofs::{calculate_receipt_root, calculate_transaction_root};
use alloy::consensus::{
    Eip658Value, Receipt, ReceiptEnvelope, ReceiptWithBloom, SignableTransaction, Signed,
    TxEnvelope, TxLegacy,
};
use alloy::eips::eip2718::Encodable2718;
use alloy::primitives::{Address, B256, Bloom, TxKind, U256, keccak256};
use alloy::signers::SignerSync;
use alloy::signers::local::PrivateKeySigner;
use serde_json::json;

use super::build::build_with;
use super::layout::{bucket_id, head_id, origin_id, slice_id};
use super::lookup::slices;
use crate::addr::layout::{HeadRecord, PAGE_SIZE, UNIT_BLOCKS};
use crate::blocks1::publish::tests::{SLOT0, block};
use crate::blocks1::publish::{Planned, Publisher, State};
use crate::swarm::file::{chunk_wire, file_tree};
use crate::swarm::soc::{sign, soc_address};

const FIRST: u64 = 24_000_030;
const LAST: u64 = 24_000_191;
const FIRST_UNIT: u64 = 375_000;
/// Made-up entries before blocks1's first block.
const MADE_UP: u64 = 5_000;
/// Buckets per slice: one, so the made-up entries make it a paged one.
const BUCKETS: u32 = 1;

/// Chunks by address, as a node serves them.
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

    fn blocks1(&mut self, signer: &PrivateKeySigner, planned: Planned) {
        for f in &planned.files {
            self.file(&f.data);
        }
        for r in planned.records {
            self.soc(signer, r.identifier, r.payload);
        }
    }
}

/// A signed legacy transfer.
fn transfer(key: &PrivateKeySigner, nonce: u64) -> TxEnvelope {
    let tx = TxLegacy {
        nonce,
        gas_price: 7,
        gas_limit: 21_000,
        to: TxKind::Call(Address::repeat_byte(0x11)),
        value: U256::from(nonce + 1),
        ..Default::default()
    };
    let sig = key.sign_hash_sync(&tx.signature_hash()).unwrap();
    TxEnvelope::Legacy(Signed::new_unhashed(tx, sig))
}

/// The transactions of each block that has some: every 25th block from the first, one more
/// in every 3rd of those, and the last block.
fn transactions(key: &PrivateKeySigner) -> BTreeMap<u64, Vec<TxEnvelope>> {
    let mut nonce = 0;
    let mut out = BTreeMap::new();
    let mut add = |n: u64, count: usize| {
        let txs: Vec<_> = (0..count)
            .map(|_| {
                nonce += 1;
                transfer(key, nonce)
            })
            .collect();
        out.insert(n, txs);
    };
    for (i, n) in (FIRST + 10..LAST).step_by(25).enumerate() {
        add(n, 1 + (i % 3 == 0) as usize);
    }
    add(LAST, 1);
    out
}

/// A made-up hash, for the blocks before blocks1's first.
fn made_up(i: u64) -> B256 {
    keccak256(format!("outside-{i}"))
}

fn fixture() -> Vec<u8> {
    let b1 = PrivateKeySigner::from_bytes(&B256::repeat_byte(5)).unwrap();
    let t1 = PrivateKeySigner::from_bytes(&B256::repeat_byte(6)).unwrap();
    let sender = PrivateKeySigner::from_bytes(&B256::repeat_byte(9)).unwrap();
    let txs = transactions(&sender);

    // blocks1.
    let mut store = Store::default();
    let mut p = Publisher::new(1, State::default()).unwrap();
    let mut parent = B256::repeat_byte(0xaa);
    let mut hashes: BTreeMap<u64, (B256, u64)> = BTreeMap::new();
    // Index entries `(t, block, position)`.
    let mut entries: Vec<(B256, u64, u32)> = Vec::new();
    for n in FIRST..=LAST {
        let (mut h, mut b) = block(n, SLOT0 + (n - FIRST), parent);
        let list = txs.get(&n).cloned().unwrap_or_default();
        let receipts: Vec<ReceiptEnvelope> = (0..list.len())
            .map(|i| {
                ReceiptEnvelope::Legacy(ReceiptWithBloom::new(
                    Receipt {
                        status: Eip658Value::Eip658(true),
                        cumulative_gas_used: 21_000 * (i as u64 + 1),
                        logs: vec![],
                    },
                    Bloom::ZERO,
                ))
            })
            .collect();
        h.transactions_root = calculate_transaction_root(&list);
        h.receipts_root = calculate_receipt_root(&receipts);
        h.gas_used = 21_000 * list.len() as u64;
        h.gas_limit = 30_000_000;
        for (i, tx) in list.iter().enumerate() {
            entries.push((keccak256(tx.encoded_2718()), n, i as u32));
        }
        b.transactions = list;
        let planned = p.block(&h, &b, &receipts).unwrap();
        p.commit(planned.state.clone());
        store.blocks1(&b1, planned);
        parent = h.hash_slow();
        hashes.insert(n, (parent, h.timestamp));
    }

    // tx1: the made-up entries before blocks1's first block (enough for pages files of a
    // dozen pages and more), and two more places for a real hash, newer than the real one,
    // which the reader drops: a block with no transaction there, and one with another
    // transaction there.
    let first_block = FIRST_UNIT * UNIT_BLOCKS;
    for i in 0..MADE_UP {
        entries.push((
            made_up(i),
            first_block + i % (FIRST - first_block),
            (i / 30) as u32,
        ));
    }
    let twice = entries
        .iter()
        .find(|e| e.1 == FIRST + 10)
        .map(|e| e.0)
        .unwrap();
    entries.push((twice, FIRST + 11, 0));
    entries.push((twice, FIRST + 35, 0));
    entries.sort_by_key(|e| (e.1, e.2));

    let heads: Vec<HeadRecord> = (1..=3)
        .map(|k| {
            let units = FIRST_UNIT + k;
            let (hash, timestamp) = hashes[&(units * UNIT_BLOCKS - 1)];
            HeadRecord {
                first_unit: FIRST_UNIT,
                units,
                last_block_hash: hash,
                last_block_timestamp: timestamp,
                pending: vec![],
            }
        })
        .collect();
    let every: BTreeSet<_> = heads.iter().flat_map(slices).collect();
    let mut pages = serde_json::Map::new();
    for s in &every {
        let (lo, hi) = (
            crate::addr::layout::held_first_block(s.0, s.1, FIRST_UNIT),
            crate::addr::layout::last_block(s.0, s.1),
        );
        let held: Vec<_> = entries
            .iter()
            .filter(|e| (lo..=hi).contains(&e.1))
            .copied()
            .collect();
        let last = hashes[&hi.min(LAST)].0;
        let built = build_with(*s, FIRST_UNIT, &held, last, Some(BUCKETS), usize::MAX / 2).unwrap();
        for (_, f) in &built.files {
            store.file(f);
            pages.insert(
                format!("{}:{}", s.0, s.1),
                f.len().div_ceil(PAGE_SIZE).into(),
            );
        }
        for (k, payload) in built.buckets.into_iter().enumerate() {
            store.soc(&t1, bucket_id(1, s.0, s.1, k as u32), payload);
        }
        store.soc(&t1, slice_id(1, s.0, s.1), built.record.encode());
    }
    store.soc(&t1, origin_id(1), heads[0].encode());
    for (n, h) in heads.iter().enumerate() {
        store.soc(&t1, head_id(1, n as u64), h.encode());
    }

    let real: Vec<_> = entries
        .iter()
        .filter(|e| e.1 >= FIRST && !(e.0 == twice && e.1 != FIRST + 10))
        .map(|(t, block, position)| json!({ "hash": t.to_string(), "block": block, "position": position }))
        .collect();
    let meta = json!({
        "blocks1Owner": b1.address().to_string().to_lowercase(),
        "tx1Owner": t1.address().to_string().to_lowercase(),
        "first": FIRST,
        "last": LAST,
        "hashes": hashes.values().map(|(h, _)| h.to_string()).collect::<Vec<_>>(),
        "transactions": real,
        "twice": { "hash": twice.to_string(), "block": FIRST + 10, "position": 0, "dropped": [FIRST + 35, FIRST + 11] },
        "outside": { "hash": made_up(7).to_string(), "block": first_block + 7, "position": 0 },
        "absent": made_up(MADE_UP + 1).to_string(),
        "pages": pages,
        "bucketsPerSlice": BUCKETS,
        "slices": every.iter().map(|s| [s.0 as u32, s.1]).collect::<Vec<_>>(),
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
        "/crates/wasm/tests/tx1-store.bin"
    );
    if std::env::var_os("E2S_REGENERATE").is_some() {
        std::fs::write(path, fixture()).unwrap();
    }
    assert!(
        std::fs::read(path).unwrap() == fixture(),
        "{path} is stale: E2S_REGENERATE=1 cargo test tx::node_fixture"
    );
}
