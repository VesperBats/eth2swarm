//! The format of the eth2swarm datasets, without I/O: the record codecs of addr1, tx1,
//! blocks1 and lc1 with their identifiers, Swarm chunk and file addresses, single owner
//! chunks, the slice cover, the beacon branches and the chain table. The codecs of
//! state1, lc1's postage proofs, the feed updates, the manifests and the catalog are still in
//! `ethswarm-verify`.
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
pub mod chain;
pub mod file;
pub mod format;
pub mod lc1;
pub mod soc;
pub mod tx1;
