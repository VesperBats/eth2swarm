//! lc1: light-client records on Swarm ([docs/lc1.md](../../../../docs/lc1.md)): the
//! verifier, over the records and postage proofs of `ethswarm-format`.

pub mod verify;

#[cfg(test)]
mod postage_tests;

pub use ethswarm_format::lc1::{batches, fill, postage, record, split_updates};
