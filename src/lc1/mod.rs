//! lc1: light-client records on Swarm ([docs/lc1.md](../../docs/lc1.md)), explorer
//! milestone M6.

// The follower (M1) and `lc1-check` use these records; until they land nothing in the
// binary calls them, only the tests.
#![allow(dead_code)]

pub mod record;
pub mod source;
pub mod verify;
