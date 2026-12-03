//! `blocks1`: block headers, bodies and receipts on Swarm, verified against the beacon chain
//! (`docs/blocks1.md`).

// Used by the blocks1 publisher and reader, the next parts of M2; until they land only the
// tests call these.
#![cfg_attr(not(test), allow(dead_code))]

pub mod beacon;
pub mod layout;
pub mod publish;
pub mod read;
pub mod receipts;
