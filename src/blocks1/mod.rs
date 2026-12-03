//! `blocks1`: block headers, bodies and receipts on Swarm, verified against the beacon chain
//! (`docs/blocks1.md`).

// The follower calls the publisher once blocks1 is its dataset (M2, part 4); the reader is
// for the explorer's clients. Until then only the tests call these.
#![cfg_attr(not(test), allow(dead_code))]

pub mod beacon;
pub mod layout;
pub mod period;
pub mod publish;
pub mod read;
pub mod receipts;
pub mod ssz;
