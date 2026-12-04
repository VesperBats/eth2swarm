//! lc1: light-client records on Swarm ([docs/lc1.md](../../docs/lc1.md)), explorer
//! milestone M6.

// The follower (M1) calls the publisher; until it lands only the tests do. The allowance
// covers the publisher module alone.
#[allow(dead_code)]
pub mod publish;
pub mod read;
pub mod record;
pub mod source;
pub mod verify;
