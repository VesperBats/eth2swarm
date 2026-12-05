//! The store `crates/wasm/js/test/state1.test.mjs` reads (`crates/wasm/tests/state1-store.bin`):
//! a made-up chain published to blocks1, and two state1 bases at blocks of it, each under its
//! own owner: a synthetic mainnet-cut base (`ethswarm_verify::state1::testkit`) and a flat
//! one, the state root of each in its block's header. Regenerate with
//! `E2S_REGENERATE=1 cargo test state1::node_fixture`.
//!
//! The chain is blocks 24,000,030 to 24,000,060 (blocks1's test chain, `src/blocks1/read.rs`).
//! The mainnet-cut base is at block 24,000,050: four accounts each alone in its bucket, one
//! in a split bucket of 200 (made-up keys around it), one in a split bucket whose 150 keys
//! share 12 nibbles (its top node an extension), and an absent address whose bucket is
//! empty. The flat base is at block 24,000,055: three accounts, and an absent address.
//!
//! Format: as `src/tx/node_fixture.rs`: `count (u32 LE)`, then per chunk `address ‖ length
//! (u32 LE) ‖ wire`, then `length (u32 LE) ‖` JSON with the owners, the blocks' hashes and
//! the accounts the test reads.

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use ethswarm_verify::state1::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use ethswarm_verify::state1::testkit::{self, Synthetic, keys_under};
use serde_json::{Value, json};

use crate::blocks1::publish::tests::{SLOT0, block};
use crate::blocks1::publish::{Planned, Publisher, State};
use crate::swarm::file::{chunk_wire, file_tree};
use crate::swarm::soc::{sign, soc_address};

const FIRST: u64 = 24_000_030;
const LAST: u64 = 24_000_060;
const MAINNET_AT: u64 = 24_000_050;
const FLAT_AT: u64 = 24_000_055;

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

    fn base(&mut self, signer: &PrivateKeySigner, base: &Synthetic) {
        for (id, payload) in &base.records {
            self.soc(signer, *id, payload.clone());
        }
    }
}

/// Account `i`: a contract every third one, its balance `i` ether and some wei, so that it
/// passes 2^53 wei and 2^64.
fn account(i: u64) -> Account {
    let contract = i.is_multiple_of(3);
    Account {
        nonce: i,
        balance: U256::from(i) * U256::from(10u64).pow(U256::from(18u64)) + U256::from(i),
        storage_root: if contract {
            keccak256(format!("storage {i}"))
        } else {
            EMPTY_ROOT
        },
        code_hash: if contract {
            keccak256(format!("code {i}"))
        } else {
            EMPTY_CODE
        },
    }
}

fn key(a: &Address) -> B256 {
    keccak256(a)
}

fn bucket_of(k: &B256) -> u32 {
    u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9
}

fn account_json(base: &str, a: &Address, acct: &Account) -> Value {
    json!({
        "base": base,
        "address": a.to_string().to_lowercase(),
        "nonce": format!("{:#x}", acct.nonce),
        "balance": format!("{:#x}", acct.balance),
        "storageRoot": acct.storage_root.to_string(),
        "codeHash": acct.code_hash.to_string(),
    })
}

fn fixture() -> Vec<u8> {
    let b1 = PrivateKeySigner::from_bytes(&B256::repeat_byte(5)).unwrap();
    let s1 = PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
    let flat_owner = PrivateKeySigner::from_bytes(&B256::repeat_byte(8)).unwrap();
    let mut wanted = Vec::new();

    // The mainnet-cut base's accounts.
    let small: Vec<Address> = (1..=4u8).map(Address::repeat_byte).collect();
    let split = Address::repeat_byte(0xa0);
    let deep = Address::repeat_byte(0xd0);
    let absent = Address::repeat_byte(0xab);
    let mut accounts = Vec::new();
    for (i, a) in small.iter().chain([&split, &deep]).enumerate() {
        let acct = account(i as u64 + 1);
        wanted.push(account_json("mainnet", a, &acct));
        accounts.push((key(a), acct));
    }
    for (i, k) in keys_under(&key(&split), 23, 200, 1).into_iter().enumerate() {
        accounts.push((k, account(100 + i as u64)));
    }
    for (i, k) in keys_under(&key(&deep), 48, 150, 2).into_iter().enumerate() {
        accounts.push((k, account(1_000 + i as u64)));
    }
    let empty = [bucket_of(&key(&absent))];
    assert!(accounts.iter().all(|(k, _)| bucket_of(k) != empty[0]));

    // The flat base's.
    let flat_addresses: Vec<Address> = (0x11..=0x13u8).map(Address::repeat_byte).collect();
    let flat_absent = Address::repeat_byte(0x1f);
    let mut flat_accounts = Vec::new();
    for (i, a) in flat_addresses.iter().enumerate() {
        let acct = account(50 + i as u64);
        wanted.push(account_json("flat", a, &acct));
        flat_accounts.push((key(a), acct));
    }

    // blocks1, the two state roots in their blocks' headers; each base's block hash is
    // known only once its header is, so a base is built twice: for its root, then for
    // its origin.
    let main_root = testkit::mainnet(1, MAINNET_AT, B256::ZERO, &accounts, &empty, &[]).root;
    let flat_root = testkit::flat(1, FLAT_AT, B256::ZERO, &flat_accounts).root;
    let mut store = Store::default();
    let mut p = Publisher::new(1, State::default()).unwrap();
    let mut parent = B256::repeat_byte(0xaa);
    let mut hashes: BTreeMap<u64, B256> = BTreeMap::new();
    for n in FIRST..=LAST {
        let (mut h, b) = block(n, SLOT0 + (n - FIRST), parent);
        h.state_root = match n {
            MAINNET_AT => main_root,
            FLAT_AT => flat_root,
            _ => keccak256(format!("state {n}")),
        };
        let planned = p.block(&h, &b, &[]).unwrap();
        p.commit(planned.state.clone());
        store.blocks1(&b1, planned);
        parent = h.hash_slow();
        hashes.insert(n, parent);
    }

    let main = testkit::mainnet(1, MAINNET_AT, hashes[&MAINNET_AT], &accounts, &empty, &[]);
    assert_eq!(main.root, main_root);
    assert_eq!(main.splits, 2);
    store.base(&s1, &main);
    let flat = testkit::flat(1, FLAT_AT, hashes[&FLAT_AT], &flat_accounts);
    assert_eq!(flat.root, flat_root);
    store.base(&flat_owner, &flat);

    let meta = json!({
        "blocks1Owner": b1.address().to_string().to_lowercase(),
        "mainnetOwner": s1.address().to_string().to_lowercase(),
        "flatOwner": flat_owner.address().to_string().to_lowercase(),
        "first": FIRST,
        "last": LAST,
        "hashes": hashes.values().map(|h| h.to_string()).collect::<Vec<_>>(),
        "mainnetAt": MAINNET_AT,
        "flatAt": FLAT_AT,
        "accounts": wanted,
        "split": split.to_string().to_lowercase(),
        "deep": deep.to_string().to_lowercase(),
        "absent": { "mainnet": absent.to_string().to_lowercase(), "flat": flat_absent.to_string().to_lowercase() },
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
        "/crates/wasm/tests/state1-store.bin"
    );
    if std::env::var_os("E2S_REGENERATE").is_some() {
        std::fs::write(path, fixture()).unwrap();
    }
    assert!(
        std::fs::read(path).unwrap() == fixture(),
        "{path} is stale: E2S_REGENERATE=1 cargo test state1::node_fixture"
    );
}
