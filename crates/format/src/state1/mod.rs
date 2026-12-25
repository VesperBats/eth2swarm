//! state1's format (docs/state1.md, docs/state1-versions.md, docs/state1-storage.md): the
//! records, the account trie and storage tries they hold (RLP, nodes, proofs), and the
//! builders of buckets and slices.

pub mod account;
pub mod build;
pub mod codes;
pub mod records;
pub mod rlp;
pub mod slice;
pub mod sproof;
pub mod sslice;
pub mod storage;
pub mod trie;
pub mod versions;

#[cfg(test)]
mod proofs;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
