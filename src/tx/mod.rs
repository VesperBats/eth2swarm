//! Transaction hash → (block, position) index `tx1` (`docs/tx-index.md`).

pub mod build;
pub mod dataset;
pub mod fetch;
pub mod layout;
pub mod lookup;
pub mod publish;
#[cfg(test)]
mod vectors;
