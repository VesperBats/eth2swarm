//! Transaction hash → (block, position) index `tx1` (`docs/tx-index.md`).

pub mod build;
pub mod dataset;
pub mod fetch;
#[cfg(test)]
mod node_fixture;
pub mod publish;
#[cfg(test)]
mod vectors;

// The records and the lookup have no I/O: they live in `ethswarm-format` and
// `ethswarm-verify`, which the browser's wasm module shares.
pub use ethswarm_verify::tx1::{layout, lookup};
