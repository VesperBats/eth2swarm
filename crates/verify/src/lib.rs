//! What a reader of the eth2swarm datasets verifies, without I/O: lc1's light client and the
//! readers of blocks1, tx1, addr1, state1 and control1. The record codecs, the tries and the
//! Swarm hashing below them are `ethswarm-format` (`crates/format`), re-exported here; only
//! control1's codec (`control1::layout`) is still in this crate.
//!
//! The `ethswarm` tool and the browser's wasm module (`crates/wasm`) share this crate, so
//! the code that checks a dataset in the browser is the code its tests and its publisher
//! run. Nothing here does I/O: callers fetch, this crate decides whether what they fetched
//! is what they asked for. It builds for `wasm32-unknown-unknown` (with clang for `blst`,
//! see docs/wasm-verifier.md).

// Re-exported so dependents name the same `B256` and `Address` types, and the same block
// types.
pub use ethswarm_format::{alloy_consensus, alloy_eips, alloy_primitives, alloy_rlp};
// The format (`crates/format`), under the paths it had when it was part of this crate.
pub use ethswarm_format::{bmt, catalog, chain, feed, file, format, manifest, soc};

pub mod addr;
pub mod blocks1;
pub mod control1;
pub mod lc1;
pub mod state1;
pub mod tx1;
