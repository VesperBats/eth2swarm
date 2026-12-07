//! blocks1 (`docs/blocks1.md`): its records, the beacon branches that tie a header to
//! `historical_summaries`, the lean receipts, and the checks of a body and its receipts
//! against a header.

pub mod beacon;
pub mod body;
pub mod codec;
pub mod layout;
pub mod read;
pub mod receipts;
