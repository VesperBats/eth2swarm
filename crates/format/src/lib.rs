//! The format of the eth2swarm datasets, without I/O: the record codecs of addr1, tx1,
//! blocks1, lc1 (with its postage proofs) and state1 with their identifiers, Swarm chunk and
//! file addresses, single owner chunks, the slice cover, state1's tries and slices, the
//! beacon branches, the chain table, and the catalog with its feed updates and manifests.
//!
//! Publishers and readers share this crate. What a reader decides (which record to fetch
//! next, what a light client or a proof makes trustworthy) is not here. It depends on no
//! reader and not on Myotis, whose readers depend on it. It builds for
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
