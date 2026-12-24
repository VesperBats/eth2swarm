//! `blocks1`: block headers, bodies and receipts on Swarm, verified against the beacon chain
//! (`docs/blocks1.md`).

pub mod dataset;
pub mod pack;
pub mod period;
pub mod publish;
// The reader is for the explorer's clients (M7's wasm module, a CLI check); until one calls
// it, only the tests do.
#[cfg_attr(not(test), allow(dead_code))]
pub mod read;
pub mod ssz;

// The records, the beacon branches, the lean receipts and the body check have no I/O: they
// live in `ethswarm-format`, which the browser's wasm module shares through
// `ethswarm-verify`.
pub use ethswarm_verify::blocks1::{beacon, codec, layout, receipts};
