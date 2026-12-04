//! lc1: light-client records on Swarm ([docs/lc1.md](../../docs/lc1.md)), explorer
//! milestone M6.

// The follower (M1) calls the publisher; until it lands only the tests do. The allowance
// covers the publisher module alone.
#[allow(dead_code)]
pub mod publish;
pub mod read;
pub mod source;

// The record format and the verifier have no I/O: they live in `ethswarm-verify`, which the
// browser's wasm module shares.
pub use ethswarm_verify::lc1::{record, verify};
