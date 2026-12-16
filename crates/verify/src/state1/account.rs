//! An account of the state trie, in snap's slim encoding (what a bucket stores) and in the
//! full encoding (the value of the account's leaf in the trie).

use super::rlp;
use alloy_primitives::{B256, U256, b256};
use anyhow::{Result, ensure};

/// The root of an empty trie: `keccak256(rlp(""))`.
pub const EMPTY_ROOT: B256 =
    b256!("56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421");
/// The hash of empty code: `keccak256("")`.
pub const EMPTY_CODE: B256 =
    b256!("c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub nonce: u64,
    pub balance: U256,
    pub storage_root: B256,
    pub code_hash: B256,
}

impl Account {
    /// The leaf value in the account trie: `rlp([nonce, balance, storageRoot, codeHash])`.
    pub fn full_rlp(&self) -> Vec<u8> {
        rlp::list(&[
            &rlp::uint(&self.nonce.to_be_bytes()),
            &rlp::uint(&self.balance.to_be_bytes::<32>()),
            &rlp::bytes(self.storage_root.as_slice()),
            &rlp::bytes(self.code_hash.as_slice()),
        ])
    }

    /// Snap's slim encoding: the empty-trie root and the empty-code hash as empty strings.
    pub fn slim_rlp(&self) -> Vec<u8> {
        let root = if self.storage_root == EMPTY_ROOT {
            vec![]
        } else {
            self.storage_root.to_vec()
        };
        let code = if self.code_hash == EMPTY_CODE {
            vec![]
        } else {
            self.code_hash.to_vec()
        };
        rlp::list(&[
            &rlp::uint(&self.nonce.to_be_bytes()),
            &rlp::uint(&self.balance.to_be_bytes::<32>()),
            &rlp::bytes(&root),
            &rlp::bytes(&code),
        ])
    }

    /// Decodes the full encoding, a leaf's value in the trie.
    pub fn from_full(buf: &[u8]) -> Result<Self> {
        let items = rlp::list_items(buf)?;
        ensure!(
            items.len() == 4,
            "account: {} fields, expected 4",
            items.len()
        );
        let nonce_be = rlp::as_uint(items[0], 8)?;
        let mut nonce = [0u8; 8];
        nonce[8 - nonce_be.len()..].copy_from_slice(nonce_be);
        let balance = U256::from_be_slice(rlp::as_uint(items[1], 32)?);
        let hash = |i: &[u8]| -> Result<B256> {
            let b = rlp::as_bytes(i)?;
            ensure!(b.len() == 32, "account: hash of {} bytes", b.len());
            Ok(B256::from_slice(b))
        };
        Ok(Self {
            nonce: u64::from_be_bytes(nonce),
            balance,
            storage_root: hash(items[2])?,
            code_hash: hash(items[3])?,
        })
    }

    /// Decodes the slim encoding, refusing every form `slim_rlp` would not write: a full
    /// empty root or empty-code hash, integers with leading zeros, a hash of another length.
    pub fn from_slim(buf: &[u8]) -> Result<Self> {
        let items = rlp::list_items(buf)?;
        ensure!(
            items.len() == 4,
            "slim account: {} fields, expected 4",
            items.len()
        );
        let nonce_be = rlp::as_uint(items[0], 8)?;
        let mut nonce = [0u8; 8];
        nonce[8 - nonce_be.len()..].copy_from_slice(nonce_be);
        let balance = U256::from_be_slice(rlp::as_uint(items[1], 32)?);
        let storage_root = slim_hash(items[2], EMPTY_ROOT, "storage root")?;
        let code_hash = slim_hash(items[3], EMPTY_CODE, "code hash")?;
        Ok(Self {
            nonce: u64::from_be_bytes(nonce),
            balance,
            storage_root,
            code_hash,
        })
    }
}

fn slim_hash(encoded: &[u8], empty: B256, what: &str) -> Result<B256> {
    let b = rlp::as_bytes(encoded)?;
    if b.is_empty() {
        return Ok(empty);
    }
    ensure!(b.len() == 32, "slim account: {what} of {} bytes", b.len());
    let h = B256::from_slice(b);
    ensure!(h != empty, "slim account: the empty {what} written in full");
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> Account {
        Account {
            nonce: 1,
            balance: U256::from(10u64).pow(U256::from(20u64)),
            storage_root: B256::repeat_byte(0x11),
            code_hash: B256::repeat_byte(0x22),
        }
    }

    #[test]
    fn slim_round_trip() {
        let eoa = Account {
            nonce: 0,
            balance: U256::from(5u64),
            storage_root: EMPTY_ROOT,
            code_hash: EMPTY_CODE,
        };
        for a in [eoa.clone(), contract()] {
            assert_eq!(Account::from_slim(&a.slim_rlp()).unwrap(), a);
        }
        // An empty account is the list of four empty strings.
        let zero = Account {
            nonce: 0,
            balance: U256::ZERO,
            storage_root: EMPTY_ROOT,
            code_hash: EMPTY_CODE,
        };
        assert_eq!(zero.slim_rlp(), [0xc4, 0x80, 0x80, 0x80, 0x80]);
    }

    #[test]
    fn refuses_the_full_empty_values_in_slim_form() {
        let a = Account {
            nonce: 0,
            balance: U256::ZERO,
            storage_root: EMPTY_ROOT,
            code_hash: EMPTY_CODE,
        };
        let full_in_slim = rlp::list(&[
            &rlp::uint(&[0]),
            &rlp::uint(&[0]),
            &rlp::bytes(EMPTY_ROOT.as_slice()),
            &rlp::bytes(&[]),
        ]);
        assert!(Account::from_slim(&full_in_slim).is_err());
        assert!(Account::from_slim(&a.full_rlp()).is_err());
        // The empty code hash in full, with the storage root in slim form.
        let full_code = rlp::list(&[
            &rlp::uint(&[0]),
            &rlp::uint(&[0]),
            &rlp::bytes(&[]),
            &rlp::bytes(EMPTY_CODE.as_slice()),
        ]);
        let err = Account::from_slim(&full_code).unwrap_err();
        assert!(err.to_string().contains("code hash"), "{err}");
        let short_hash = rlp::list(&[
            &rlp::uint(&[1]),
            &rlp::uint(&[1]),
            &rlp::bytes(&[1, 2]),
            &rlp::bytes(&[]),
        ]);
        assert!(Account::from_slim(&short_hash).is_err());
    }
}
