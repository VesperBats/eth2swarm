//! What a reader of the eth2swarm datasets verifies, without I/O: Swarm chunk and file
//! addresses, single owner chunks, the chain table, lc1's light-client records, blocks1's
//! headers, bodies and receipts, state1's account trie (RLP, accounts, trie nodes and
//! proofs), and the catalog that says where the datasets are.
//!
//! The `ethswarm` tool and the browser's wasm module (`crates/wasm`) share this crate, so
//! the code that checks a dataset in the browser is the code its tests and its publisher
//! run. Nothing here does I/O: callers fetch, this crate decides whether what they fetched
//! is what they asked for. It builds for `wasm32-unknown-unknown` (with clang for `blst`,
//! see docs/wasm-verifier.md).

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
pub mod control1;
pub mod feed;
pub mod file;
pub mod format;
pub mod lc1;
pub mod manifest;
pub mod soc;
pub mod state1;
pub mod tx1;
