//! lc1: light-client records on Swarm ([docs/lc1.md](../../../../docs/lc1.md)): the
//! verifier and the postage proofs, over the records of `ethswarm-format`.

pub mod postage;
pub mod verify;

pub use ethswarm_format::lc1::{batches, fill, record, split_updates};
