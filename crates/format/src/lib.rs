//! The format of the eth2swarm datasets, without I/O: the record codecs of addr1, tx1,
//! blocks1, lc1 (with its postage proofs) and state1 with their identifiers, Swarm chunk and
//! file addresses, single owner chunks, the slice cover, state1's tries and slices, the
//! beacon branches, the chain table, and the catalog with its feed updates and manifests.
//!
//! Publishers and readers share this crate. Beside the codecs it holds the checks they
//! share, of bytes against a hash or root the caller already trusts: chunk addresses, trie
//! nodes and proofs, code hashes, beacon branches, bodies and receipts, postage proofs; and
//! the walks over trie nodes, manifest nodes and a file's chunks, without fetching. Which
//! root to trust, which source to ask, and the walk over a dataset's records with the checks
//! that go with it are the reader's (`ethswarm-verify`), and not here. It depends
//! on no reader and not on Myotis, whose readers depend on it. It builds for
//! `wasm32-unknown-unknown`.

// Re-exported so dependents name the same `B256` and `Address` types, and the same block
// types.
pub use alloy_consensus;
pub use alloy_eips;
pub use alloy_primitives;
pub use alloy_rlp;

pub mod addr;
pub mod blocks1;
pub mod bmt;
pub mod catalog;
pub mod chain;
pub mod feed;
pub mod file;
pub mod format;
pub mod lc1;
pub mod manifest;
pub mod soc;
pub mod state1;
pub mod tx1;
