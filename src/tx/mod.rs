//! Transaction hash → (block, position) index `tx1` (`docs/tx-index.md`).

pub mod build;
pub mod fetch;
pub mod layout;
pub mod lookup;
#[cfg(test)]
mod vectors;
