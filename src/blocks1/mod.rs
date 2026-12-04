//! `blocks1`: block headers, bodies and receipts on Swarm, verified against the beacon chain
//! (`docs/blocks1.md`).

// The reader is for the explorer's clients (M7's wasm module, a CLI check); until one calls
// it, only the tests do.
#![cfg_attr(not(test), allow(dead_code))]

pub mod beacon;
pub mod dataset;
pub mod layout;
pub mod period;
pub mod publish;
pub mod read;
pub mod receipts;
pub mod ssz;
