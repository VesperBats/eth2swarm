//! Real proofs from geth (mainnet block 26,560,378, testdata/state1/geth-proofs.json):
//! every account proof walks to the block's state root, the leaf is the full encoding of the
//! account geth reports, and a storage proof walks to that account's storage root.

use super::account::{Account, EMPTY_ROOT};
use super::{rlp, trie};
use alloy_primitives::{Address, B256, U256, keccak256};
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../testdata/state1/geth-proofs.json");

fn hex(v: &Value) -> Vec<u8> {
    let s = v.as_str().unwrap().trim_start_matches("0x");
    let s = if s.len() % 2 == 1 {
        format!("0{s}")
    } else {
        s.to_string()
    };
    alloy_primitives::hex::decode(s).unwrap()
}

fn b256(v: &Value) -> B256 {
    B256::from_slice(&hex(v))
}

fn nodes(v: &Value) -> Vec<Vec<u8>> {
    v.as_array().unwrap().iter().map(hex).collect()
}

#[test]
fn geth_proofs_walk_to_the_state_root() {
    let f: Value = serde_json::from_str(FIXTURE).unwrap();
    let state_root = b256(&f["state_root"]);
    let (mut present, mut absent, mut slots) = (0, 0, 0);
    for p in f["proofs"].as_array().unwrap() {
        let address = Address::from_slice(&hex(&p["address"]));
        let key = keccak256(address);
        let leaf = trie::walk_proof(state_root, &key, &nodes(&p["accountProof"])).unwrap();
        let account = Account {
            nonce: u64::from_str_radix(p["nonce"].as_str().unwrap().trim_start_matches("0x"), 16)
                .unwrap(),
            balance: U256::from_be_slice(&hex(&p["balance"])),
            storage_root: b256(&p["storageHash"]),
            code_hash: b256(&p["codeHash"]),
        };
        match leaf {
            Some(value) => {
                assert_eq!(value, account.full_rlp(), "{address}");
                assert_eq!(Account::from_slim(&account.slim_rlp()).unwrap(), account);
                present += 1;
            }
            None => {
                // geth reports an absent account as all zeros, hashes included.
                assert_eq!(
                    (account.nonce, account.balance),
                    (0, U256::ZERO),
                    "{address}"
                );
                assert_eq!(
                    (account.storage_root, account.code_hash),
                    (B256::ZERO, B256::ZERO)
                );
                absent += 1;
            }
        }
        for s in p["storageProof"].as_array().unwrap() {
            let slot = keccak256(B256::left_padding_from(&hex(&s["key"])));
            // An absent account has no storage: geth reports its root as zero.
            let storage_root = if account.storage_root == B256::ZERO {
                EMPTY_ROOT
            } else {
                account.storage_root
            };
            let value = trie::walk_proof(storage_root, &slot, &nodes(&s["proof"])).unwrap();
            let expect = U256::from_be_slice(&hex(&s["value"]));
            let got = value
                .map(|v| U256::from_be_slice(rlp::as_uint(&v, 32).unwrap()))
                .unwrap_or_default();
            assert_eq!(got, expect, "{address} slot");
            slots += 1;
        }
    }
    assert_eq!((present, absent, slots), (3, 1, 3));
}

#[test]
fn a_tampered_proof_is_refused() {
    let f: Value = serde_json::from_str(FIXTURE).unwrap();
    let state_root = b256(&f["state_root"]);
    let p = &f["proofs"][0];
    let key = keccak256(Address::from_slice(&hex(&p["address"])));
    let mut proof = nodes(&p["accountProof"]);
    let last = proof.last_mut().unwrap();
    let n = last.len();
    last[n - 1] ^= 1;
    assert!(trie::walk_proof(state_root, &key, &proof).is_err());
    let proof = nodes(&p["accountProof"]);
    assert!(trie::walk_proof(state_root, &key, &proof[..proof.len() - 1]).is_err());
}
