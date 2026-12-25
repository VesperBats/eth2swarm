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
//! Four forged bases, each under an owner of its own, every record signed: the mainnet-cut
//! base with a crown part changed (no read rebuilds the state root), and with a node record
//! below the split bucket changed (that record is refused, the rest reads); the flat base
//! with a head of another block (the open is refused after the origin), and the flat base
//! at another block hash (its origin names a hash the chain does not have).
//!
//! The flat base also holds two contracts with real storage and code
//! (docs/state1-storage.md): one whose three slots (a balance mapping's entry among them)
//! are in the base's companion record and whose code is inline, and one without storage
//! whose 9,000 bytes of code are in three chunks.
//!
//! Above the mainnet-cut base, under its owner, the versions a follower publishes for
//! blocks 24,000,051 to 24,000,054 (`follow_tests::fixture_records`): an account changed,
//! an absent one created in its empty bucket, a block that changes nothing, and an account
//! in the split bucket changed while another is removed; their state roots in the headers.
//! The mainnet-cut base also lists a small contract with real storage and code (in chunks):
//! its slots change in the second and fourth of these blocks, and the fourth makes it a
//! large one. A slot read of it at the second is stored once more under an owner of its own,
//! signed, with another value in the companion. The first version publishes
//! accounts only (kind 35), the others storage too (kind 43, [`with_storage`]). The second
//! of the blocks delegates an account (EIP-7702), whose code has a code record there (kind
//! 43); the version of the fourth packs those from the third block on into the slices (kind
//! 49), and
//! another account is delegated in it beside 400 more delegations, so that they take an
//! index and leaves.
//!
//! Format: as `src/tx/node_fixture.rs`: `count (u32 LE)`, then per chunk `address ‖ length
//! (u32 LE) ‖ wire`, then `length (u32 LE) ‖` JSON with the owners, the blocks' hashes and
//! the accounts the test reads.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::Context;
use ethswarm_verify::state1::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use ethswarm_verify::state1::codes::{self, CodeTree, section8};
use ethswarm_verify::state1::records::{Body, Crown, Cut, Head, NodeRec, id, under};
use ethswarm_verify::state1::slice::{Reuse, Rules, Search};
use ethswarm_verify::state1::sslice::{
    ContractDelta, EndState, Form, SMALL_BYTES, SliceOf, SlotDelta, contract_change, section7,
};
use ethswarm_verify::state1::storage::{
    self, Companion, Contract, Place, Slot, StorageVersion, slot_entries_len,
};
use ethswarm_verify::state1::testkit::{self, Synthetic, keys_under};
use ethswarm_verify::state1::versions::{self, decode_any_version};
use ethswarm_verify::state1::vread::OpenVersion;
use serde_json::{Value, json};

use super::code_stage::code_objects;
use super::follow::Header;
use super::follow_tests::{fixture_records, fixture_roots};
use super::storage_base::bits_for;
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

/// Account `i`: a contract every third one, its balance `i` ether and `i` wei: past 2^53 wei
/// from `i` = 1, past 2^64 from `i` = 19.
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

type Slots = BTreeMap<B256, U256>;

/// The form of a contract with these slots.
fn form(slots: &Slots) -> Form {
    let bytes = slot_entries_len(&slots.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>());
    if bytes <= SMALL_BYTES {
        Form::Small
    } else {
        Form::Large(bits_for(bytes as u64) as u8)
    }
}

/// One contract's storage at a slice's end, for the builder: only ever asked for whole (a
/// large one is written complete, or not changed).
struct WholeEnd<'a>(&'a Slots);

impl EndState for WholeEnd<'_> {
    fn slots(&self, _: &B256, bits: u32, _: u32) -> anyhow::Result<Vec<Slot>> {
        anyhow::ensure!(bits == 0, "only whole contracts here");
        Ok(self.0.iter().map(|(k, v)| (*k, *v)).collect())
    }
    fn child(&self, _: &B256, _: u8, _: u32) -> anyhow::Result<B256> {
        anyhow::bail!("only whole contracts here")
    }
}

/// The code of an account delegated to `target` (EIP-7702).
fn delegation(target: &Address) -> Vec<u8> {
    [&[0xef, 0x01, 0x00], target.as_slice()].concat()
}

/// The block after the mainnet base's from which the small codes are packed.
const PACKED_FROM: u64 = 3;

/// Makes the version record `rec` one that publishes storage: section 7 of every slice of
/// its cover, for the contract `key` with the slots `states` (by key, from the base's block
/// on), into `records`; the slices of the other contracts say nothing. The small codes
/// each block brought, `codes`, go into section 8 (kind 49) or, not `packed`, get a code
/// record each (kind 43).
fn with_storage(
    records: &mut BTreeMap<B256, Vec<u8>>,
    rec: &[u8],
    key: B256,
    states: &[Slots],
    codes: &[(u64, Vec<u8>)],
    packed: bool,
) -> Vec<u8> {
    let (version, ..) = decode_any_version(rec).unwrap();
    let mut m7 = Vec::new();
    for e in &version.cover {
        let of = SliceOf {
            chain: 1,
            cut: version.cut,
            level: e.level,
            hash: &e.hash,
            rules: Rules {
                search: Search::FirstFit,
                reuse: Reuse::SamePath,
            },
        };
        let at = |n: u64| &states[(n - MAINNET_AT) as usize];
        let (start, end) = (at(e.last - (1 << e.level)), at(e.last));
        let keys: BTreeSet<&B256> = start.keys().chain(end.keys()).collect();
        let delta = ContractDelta {
            account: key,
            start: form(start),
            end: form(end),
            gone: false,
            slots: keys
                .into_iter()
                .map(|k| SlotDelta {
                    key: *k,
                    start: start.get(k).copied().unwrap_or_default(),
                    end: end.get(k).copied().unwrap_or_default(),
                })
                .collect(),
        };
        let mut sink = |id: B256, rec: Vec<u8>| {
            if let Some(old) = records.insert(id, rec.clone()) {
                assert_eq!(old, rec, "one identifier, two records");
            }
            Ok(())
        };
        let here: BTreeMap<B256, Vec<u8>> = codes
            .iter()
            .filter(|(n, _)| *n <= e.last && *n > e.last - (1 << e.level))
            .filter(|(n, _)| !packed || *n >= MAINNET_AT + PACKED_FROM)
            .map(|(_, c)| (keccak256(c), c.clone()))
            .collect();
        if packed && e.last >= MAINNET_AT + PACKED_FROM {
            section8(1, e.level, &e.hash, here.into_iter().map(Ok), &mut sink).unwrap();
        } else if !packed {
            for (hash, code) in &here {
                let ((id, rec), _) = code_objects(1, hash, code).unwrap();
                sink(id, rec).unwrap();
            }
        }
        let change = contract_change(of, &delta, &WholeEnd(end), &mut sink).unwrap();
        m7.push(
            section7(
                of,
                &mut || {
                    let change = change.clone();
                    Ok(Box::new(change.into_iter().map(move |c| Ok((key, c)))))
                },
                &mut sink,
            )
            .unwrap(),
        );
    }
    StorageVersion {
        version,
        m7,
        codes_from: packed.then_some(MAINNET_AT + PACKED_FROM),
    }
    .encode()
    .unwrap()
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
        // Past 2^64 wei, from account 19 on.
        let acct = account(i as u64 + 20);
        wanted.push(account_json("mainnet", a, &acct));
        accounts.push((key(a), acct));
    }
    for (i, k) in keys_under(&key(&split), 23, 200, 1).into_iter().enumerate() {
        accounts.push((k, account(100 + i as u64)));
    }
    for (i, k) in keys_under(&key(&deep), 48, 150, 2).into_iter().enumerate() {
        accounts.push((k, account(1_000 + i as u64)));
    }
    // The contract whose slots change over the versions.
    let vault = Address::repeat_byte(0x16);
    let long_code: Vec<u8> = (0..9_000u32).map(|i| (i * 13 + 5) as u8).collect();
    let position = |p: u64| B256::from(U256::from(p));
    let vault_states: Vec<Vec<(u64, U256)>> = {
        let s0 = vec![(1, U256::from(5u64)), (2, U256::MAX)];
        let s2 = vec![
            (1, U256::from(9u64)),
            (2, U256::MAX),
            (4, U256::from(1u128 << 90)),
        ];
        // Large from here on: written complete in the last version's slice.
        let mut s4 = vec![(1, U256::from(9u64)), (4, U256::from(3u64))];
        s4.extend((100..160).map(|p| (p, U256::MAX - U256::from(p))));
        vec![s0.clone(), s0, s2.clone(), s2, s4]
    };
    let vault_storage: Vec<_> = vault_states
        .iter()
        .map(|s| {
            testkit::small_storage(
                &s.iter()
                    .map(|(p, v)| (position(*p), *v))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    let vault_account = |i: usize| Account {
        nonce: 1,
        balance: U256::from(1u128 << 70),
        storage_root: vault_storage[i].1,
        code_hash: keccak256(&long_code),
    };
    accounts.push((key(&vault), vault_account(0)));
    let empty = [bucket_of(&key(&absent))];
    // The Node test reads the first small account in one round trip: alone in its bucket.
    let first = bucket_of(&key(&small[0]));
    assert_eq!(
        accounts
            .iter()
            .filter(|(k, _)| bucket_of(k) == first)
            .count(),
        1
    );
    assert!(accounts.iter().all(|(k, _)| bucket_of(k) != empty[0]));

    // The versions above it: each block's changes, and the state after it.
    let base_state: BTreeMap<B256, Account> = accounts.iter().cloned().collect();
    let delegate = |n: u64, code: &[u8]| Account {
        code_hash: keccak256(code),
        ..account(n)
    };
    let mut small_codes = vec![(MAINNET_AT + 2, delegation(&Address::repeat_byte(0x71)))];
    small_codes.extend((0..401u32).map(|i| {
        let target = Address::from_word(keccak256(i.to_be_bytes()));
        (MAINNET_AT + 4, delegation(&target))
    }));
    let delegated = [(small[2], &small_codes[0]), (small[3], &small_codes[201])];
    let version_changes: Vec<Vec<(B256, Option<Account>)>> = vec![
        vec![(key(&small[0]), Some(account(500)))],
        vec![
            (key(&absent), Some(account(501))),
            (key(&vault), Some(vault_account(2))),
            (key(&small[2]), Some(delegate(503, &delegated[0].1.1))),
        ],
        vec![],
        vec![
            (key(&split), Some(account(502))),
            (key(&small[1]), None),
            (key(&vault), Some(vault_account(4))),
            (key(&small[3]), Some(delegate(505, &delegated[1].1.1))),
        ],
    ];
    let version_roots = fixture_roots(&base_state, &empty, &version_changes);
    let mut versions = Vec::new();
    let mut st = base_state.clone();
    for (i, c) in version_changes.iter().enumerate() {
        for (k, a) in c {
            match a {
                Some(a) => st.insert(*k, a.clone()),
                None => st.remove(k),
            };
        }
        for a in [small[0], small[1], absent, split, deep, vault] {
            versions.push(json!({
                "block": MAINNET_AT + 1 + i as u64,
                "address": a.to_string().to_lowercase(),
                "account": st.get(&key(&a)).map(|x| account_json("version", &a, x)),
            }));
        }
    }

    // The flat base's.
    let flat_addresses: Vec<Address> = (0x11..=0x13u8).map(Address::repeat_byte).collect();
    let flat_absent = Address::repeat_byte(0x1f);
    let mut flat_accounts = Vec::new();
    for (i, a) in flat_addresses.iter().enumerate() {
        let acct = account(50 + i as u64);
        wanted.push(account_json("flat", a, &acct));
        flat_accounts.push((key(a), acct));
    }
    // Two contracts of the flat base with real storage and code: a small one, its slots in
    // the base's companion and its code inline; and one without storage whose code takes
    // three chunks.
    let (token, long) = (Address::repeat_byte(0x14), Address::repeat_byte(0x15));
    let holder = Address::repeat_byte(0x77);
    let mut mapping = [0u8; 64];
    // The balance mapping at slot 0: keccak256(holder ‖ 0).
    mapping[12..32].copy_from_slice(holder.as_slice());
    let positions: Vec<(B256, U256)> = vec![
        (keccak256(mapping), U256::from(1_234_567u64)),
        (B256::from(U256::from(2u64)), U256::MAX - U256::from(5u64)),
        (B256::from(U256::from(3u64)), U256::from(18u64)),
    ];
    let (token_slots, token_root) = testkit::small_storage(&positions);
    // A token the EVM runs (crates/evm's tests write it): `balanceOf` reads the mapping at
    // slot 0, `decimals()` slot 3; anything else reverts. The explorer's Node test runs it
    // over this base.
    let token_code = alloy::hex::decode(concat!(
        "5f3560e01c806370a0823114601b5763313ce567146030575f5ffd5b6004355f525f",
        "60205260405f20545f5260205ff35b6003545f5260205ff3",
    ))
    .unwrap();
    let mut contracts = Vec::new();
    for (a, root, code, slots) in [
        (token, token_root, &token_code, &positions[..]),
        (long, EMPTY_ROOT, &long_code, &[][..]),
    ] {
        let acct = Account {
            nonce: 1,
            // Past 2^64, as every account the Node test reads.
            balance: U256::from(1u128 << 70),
            storage_root: root,
            code_hash: keccak256(code),
        };
        wanted.push(account_json("flat", &a, &acct));
        flat_accounts.push((key(&a), acct.clone()));
        contracts.push(json!({
            "address": a.to_string().to_lowercase(),
            "codeHash": acct.code_hash.to_string(),
            "code": format!("0x{}", alloy::hex::encode(code)),
            "slots": slots.iter().map(|(p, v)| json!([p.to_string(), format!("{v:#x}")])).collect::<Vec<_>>(),
        }));
    }

    // blocks1, the two state roots in their blocks' headers; each base's block hash is
    // known only once its header is, so a base is built twice: for its root, then for
    // its origin.
    let main_root = testkit::mainnet(1, MAINNET_AT, B256::ZERO, &accounts, &empty, &[]).root;
    assert_eq!(fixture_roots(&base_state, &empty, &[vec![]])[0], main_root);
    let flat_root = testkit::flat(1, FLAT_AT, B256::ZERO, &flat_accounts).root;
    let mut store = Store::default();
    let mut p = Publisher::new(1, State::default()).unwrap();
    let mut parent = B256::repeat_byte(0xaa);
    let mut hashes: BTreeMap<u64, B256> = BTreeMap::new();
    let mut roots: BTreeMap<u64, B256> = BTreeMap::new();
    for n in FIRST..=LAST {
        let (mut h, b) = block(n, SLOT0 + (n - FIRST), parent);
        h.state_root = match n {
            MAINNET_AT => main_root,
            FLAT_AT => flat_root,
            _ if n > MAINNET_AT && n <= MAINNET_AT + version_roots.len() as u64 => {
                version_roots[(n - MAINNET_AT - 1) as usize]
            }
            _ => keccak256(format!("state {n}")),
        };
        roots.insert(n, h.state_root);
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
    let header = |n: u64| Header {
        number: n,
        hash: hashes[&n],
        parent: hashes[&(n - 1)],
        state_root: roots[&n],
        slot: SLOT0 + (n - FIRST),
    };
    let follow = fixture_records(
        &header(MAINNET_AT),
        &base_state,
        &empty,
        version_changes
            .iter()
            .enumerate()
            .map(|(i, c)| (header(MAINNET_AT + 1 + i as u64), c.clone()))
            .collect(),
    );
    let mut follow: BTreeMap<B256, Vec<u8>> = follow.into_iter().collect();
    let states: Vec<Slots> = vault_storage
        .iter()
        .map(|(s, _)| s.iter().copied().collect())
        .collect();
    for n in MAINNET_AT + 2..=MAINNET_AT + 4 {
        let id = versions::id::version(1, &roots[&n]);
        // A block that changes nothing has the version of the one before it.
        let rec = follow[&id].clone();
        if decode_any_version(&rec).unwrap().1.is_none() {
            // The last version is of the format with packed codes, those before are not.
            let packed = n == MAINNET_AT + 4;
            let vault = key(&vault);
            let rec = with_storage(&mut follow, &rec, vault, &states, &small_codes, packed);
            follow.insert(id, rec);
        }
    }
    let prefix = bucket_of(&key(&vault));
    let place = Place::Bucket {
        cut: Cut::Mainnet,
        prefix,
    };
    let listed = Companion::List(vec![(
        key(&vault),
        Contract::Small(vault_storage[0].0.clone()),
    )]);
    follow.insert(
        storage::id::companion(1, MAINNET_AT, prefix),
        listed.encode(place).unwrap(),
    );
    let ((rid, rec), _) = code_objects(1, &keccak256(&long_code), &long_code).unwrap();
    follow.insert(rid, rec);
    // Forged: what a slot read at the second version and a code read at the fourth ask for,
    // signed by an owner of its own: the companion with another value in a slot, and an index
    // where the tree of small codes has the leaf of the code.
    let forge = PrivateKeySigner::from_bytes(&B256::repeat_byte(14)).unwrap();
    let forged_at = MAINNET_AT + 2;
    let mut asked = BTreeMap::new();
    {
        let mut fetch = |i: B256| {
            let rec = follow.get(&i).or_else(|| main.records.get(&i));
            let rec = rec.cloned().context("no such record")?;
            asked.insert(i, rec.clone());
            Ok(rec)
        };
        let v = OpenVersion::open(1, roots[&forged_at], &mut fetch).unwrap();
        let a = v.account(&key(&vault), &mut fetch).unwrap().unwrap();
        let got = v.slot(&key(&vault), &a, &position(1), &mut fetch).unwrap();
        assert_eq!(got, U256::from(9u64));
        let v = OpenVersion::open(1, roots[&(MAINNET_AT + 4)], &mut fetch).unwrap();
        for a in [&small[0], &small[3]] {
            let a = v.account(&key(a), &mut fetch).unwrap().unwrap();
            v.code(&a, &mut fetch).unwrap();
        }
        let e = &v.version.cover[0];
        let mut leaves = 0;
        for i in 0..3 {
            let leaf = codes::id::at(1, e.level, &e.hash, 0, i);
            let index = CodeTree::Index {
                height: 1,
                first: 0,
                separators: vec![vec![0x80]],
            };
            if let Some(rec) = asked.get_mut(&leaf) {
                *rec = index.encode().unwrap();
                leaves += 1;
            }
        }
        assert_eq!(leaves, 1);
    }
    let mut slots = vault_storage[0].0.clone();
    let other = slots.iter_mut().find(|(_, v)| *v == U256::MAX).unwrap();
    other.1 = U256::from(6u64);
    let wrong = Companion::List(vec![(key(&vault), Contract::Small(slots))]);
    let companion_at = storage::id::companion(1, MAINNET_AT, prefix);
    let old = asked.insert(companion_at, wrong.encode(place).unwrap());
    assert!(old.is_some());
    for (i, p) in asked {
        store.soc(&forge, i, p);
    }
    for (i, p) in follow {
        store.soc(&s1, i, p);
    }
    let flat = testkit::flat(1, FLAT_AT, hashes[&FLAT_AT], &flat_accounts);
    assert_eq!(flat.root, flat_root);
    store.base(&flat_owner, &flat);
    let (cid, companion) = testkit::flat_companion(1, FLAT_AT, &[(key(&token), token_slots)]);
    store.soc(&flat_owner, cid, companion);
    let mut code_chunks = Vec::new();
    for code in [&token_code, &long_code] {
        let ((rid, rec), chunks) = code_objects(1, &keccak256(code), code).unwrap();
        store.soc(&flat_owner, rid, rec);
        for (address, wire) in chunks {
            code_chunks.push(address.to_string());
            store.0.insert(address, wire);
        }
    }
    assert_eq!(code_chunks.len(), 3);

    // The forged bases.
    let signer = |b: u8| PrivateKeySigner::from_bytes(&B256::repeat_byte(b)).unwrap();
    let (crown_owner, node_owner, head_owner, hash_owner) =
        (signer(10), signer(11), signer(12), signer(13));
    let mut crown = main.clone();
    let c0 = id::crown(1, MAINNET_AT, 0);
    let mut c = Crown::decode(&crown.records[&c0]).unwrap();
    c.refs[0].0[31] ^= 1;
    crown.put(c0, c.encode().unwrap());
    store.base(&crown_owner, &crown);
    let mut node = main.clone();
    let k = key(&split);
    let (nid, mut rec) = node
        .records
        .iter()
        .filter_map(|(i, p)| NodeRec::decode(p).ok().map(|r| (*i, r)))
        .find(|(_, r)| {
            under(&k, &r.path)
                && matches!(&r.body, Body::Leaves(l) if l.iter().any(|(x, _)| *x == k))
        })
        .expect("the split address's leaf record");
    if let Body::Leaves(l) = &mut rec.body {
        let a = l.iter_mut().find(|(x, _)| *x == k).unwrap();
        a.1.balance += U256::from(1u64);
    }
    node.put(nid, rec.encode().unwrap());
    store.base(&node_owner, &node);
    let mut head = flat.clone();
    let wrong = Head {
        block: FLAT_AT + 1,
        generation_start: FLAT_AT + 1,
        generation_bits: 0,
        cut: Cut::Flat,
        cover: 0,
    };
    head.put(id::head(1, &hashes[&FLAT_AT]), wrong.encode().unwrap());
    store.base(&head_owner, &head);
    let other = testkit::flat(1, FLAT_AT, B256::repeat_byte(0x77), &flat_accounts);
    store.base(&hash_owner, &other);

    let meta = json!({
        "blocks1Owner": b1.address().to_string().to_lowercase(),
        "mainnetOwner": s1.address().to_string().to_lowercase(),
        "flatOwner": flat_owner.address().to_string().to_lowercase(),
        "forged": {
            "crown": crown_owner.address().to_string().to_lowercase(),
            "node": node_owner.address().to_string().to_lowercase(),
            "head": head_owner.address().to_string().to_lowercase(),
            "hash": hash_owner.address().to_string().to_lowercase(),
            "companion": forge.address().to_string().to_lowercase(),
        },
        "first": FIRST,
        "last": LAST,
        "hashes": hashes.values().map(|h| h.to_string()).collect::<Vec<_>>(),
        "mainnetAt": MAINNET_AT,
        "flatAt": FLAT_AT,
        "accounts": wanted,
        "split": split.to_string().to_lowercase(),
        "deep": deep.to_string().to_lowercase(),
        "absent": { "mainnet": absent.to_string().to_lowercase(), "flat": flat_absent.to_string().to_lowercase() },
        "versions": versions,
        "vault": {
            "forgedAt": forged_at,
            "address": vault.to_string().to_lowercase(),
            // Its slots at the base's block and after each version's.
            "slots": vault_states
                .iter()
                .map(|s| s.iter().map(|(p, v)| json!([position(*p).to_string(), format!("{v:#x}")])).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            "code": format!("0x{}", alloy::hex::encode(&long_code)),
        },
        // Accounts a block gave a small code: a code record holds it before `PACKED_FROM`, the
        // slices alone from there on.
        "delegated": delegated
            .iter()
            .map(|(a, (n, code))| json!({
                "address": a.to_string().to_lowercase(),
                "block": n,
                "code": format!("0x{}", alloy::hex::encode(code)),
            }))
            .collect::<Vec<_>>(),
        "slot0": SLOT0,
        "contracts": contracts,
        "holder": holder.to_string().to_lowercase(),
        "codeChunks": code_chunks,
        "companion": cid.to_string(),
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
