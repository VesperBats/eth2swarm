//! state1: the account state at a block, cut into records (docs/state1.md). This module
//! holds what a reader needs without I/O: strict RLP, the slim and full account encodings,
//! the trie that rebuilds a bucket's subtree and its path up to the state root, and the
//! records of storage and code (`storage`) and the checks of a proven account's slots
//! and code (`sproof`, `sread`), the small ones packed (`codes`).

pub mod account;
pub mod build;
pub mod codes;
pub mod read;
pub mod records;
pub mod rlp;
pub mod slice;
pub mod sproof;
pub mod sread;
pub mod sslice;
pub mod step;
pub mod storage;
pub mod svread;
pub mod trie;
pub mod versions;
pub mod vread;

#[cfg(test)]
mod proofs;
#[cfg(test)]
mod synthetic;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
#[cfg(test)]
mod vtests;
