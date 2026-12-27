//! The control index `control1` (`docs/control-index.md`): which contracts an address can act
//! on. The records, the readers' checks and each kind's rule are in `ethswarm-verify`; here is
//! the publisher's side and the tool's reader.
//!
//! - [`seed`]: the first state, from a copy of state1's storage database.
//! - [`follow`]: the state brought forward unit by unit, and what is published of it.
//! - [`state`]: that state, on disk.
//! - [`detect`]: what a kind of control looks for in a contract's storage and in a block.
//! - [`build`]: a base or slice from the state.
//! - [`verify`]: reading the index back: `control verify`, `control lookup`.

pub mod build;
pub mod chain;
pub mod cli;
pub mod detect;
pub mod follow;
#[cfg(test)]
mod node_fixture;
pub mod seed;
pub mod state;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vectors;
pub mod verify;

pub use ethswarm_verify::control1::{
    KindRule, OWNER, PROXY_ADMIN, SAFE_OWNER, admin, layout, ownable, read, safe,
};
