//! blocks1 (`docs/blocks1.md`): its records, the beacon branches that tie a header to
//! `historical_summaries`, the lean receipts, and the checks of a body and its receipts
//! against a header.

pub mod beacon;
pub mod body;
pub mod codec;
pub mod layout;
pub mod read;
pub mod receipts;

/// The least gas a transaction adds to a block's `gas_used`: its intrinsic 21,000, less
/// the most a refund gives back (half before London, a fifth after: EIP-3529). It holds for
/// the forks so far, not by anything in blocks1: check it at every fork (one that lowers
/// the intrinsic cost, as EIP-2780 proposes, or raises the refund cap would make readers
/// refuse real head blocks).
pub const MIN_TX_GAS: u64 = 10_500;

/// The most transactions `header`'s block can hold: each adds at least [`MIN_TX_GAS`] to its
/// `gas_used`. A body or receipts file listing more is refused before it is decoded, so a
/// small file cannot make a reader allocate far beyond its size (issue 177).
pub fn max_transactions(header: &alloy_consensus::Header) -> usize {
    usize::try_from(header.gas_used / MIN_TX_GAS).unwrap_or(usize::MAX)
}

/// Refuses an RLP list payload of more than `max` items, walking their headers only.
pub(crate) fn at_most_items(mut payload: &[u8], max: usize, what: &str) -> anyhow::Result<()> {
    let mut n = 0usize;
    while !payload.is_empty() {
        let h = alloy_rlp::Header::decode(&mut payload)
            .map_err(|e| anyhow::anyhow!("{what} {n}: {e}"))?;
        anyhow::ensure!(payload.len() >= h.payload_length, "{what} {n}: truncated");
        payload = &payload[h.payload_length..];
        n += 1;
        anyhow::ensure!(
            n <= max,
            "more {what}s than the block can hold (at most {max}: its gas over {MIN_TX_GAS}, \
             or its body's count)"
        );
    }
    Ok(())
}
