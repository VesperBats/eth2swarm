//! state1: the account state at a block, cut into records (docs/state1.md). This module
//! reads it without I/O: accounts (`read`, at a version `vread`), slots and code (`sread`,
//! at a version `svread`, its small codes `codes`), step by step for a caller that fetches
//! (`step`). The records, the tries and their proofs are `ethswarm-format`'s, re-exported
//! here.

pub mod codes;
pub mod read;
pub mod sread;
pub mod step;
pub mod svread;
pub mod vread;

#[cfg(any(test, feature = "testkit"))]
pub use ethswarm_format::state1::testkit;
pub use ethswarm_format::state1::{
    account, build, records, rlp, slice, sproof, sslice, storage, trie, versions,
};

#[cfg(test)]
mod synthetic;
#[cfg(test)]
mod vtests;
