//! lc1: light-client records on Swarm ([docs/lc1.md](../../docs/lc1.md)), explorer
//! milestone M6.

pub mod backfill;
pub mod dataset;
pub mod json_ssz;
pub mod list;
pub mod postage;
pub mod publish;
pub mod read;
pub mod source;

// The record format and the verifier have no I/O: they live in `ethswarm-format` and
// `ethswarm-verify`, which the browser's wasm module shares.
pub use ethswarm_verify::lc1::{record, verify};
