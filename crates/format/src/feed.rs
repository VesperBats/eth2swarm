//! Swarm sequence feeds, without I/O: an update's identifier, and the update bee-js's
//! `uploadReference` writes (v1).

use alloy_primitives::{B256, keccak256};
use anyhow::{Result, ensure};

/// The SOC identifier of update `index`: `keccak256(topic ‖ index as 8 bytes big-endian)`.
pub fn identifier(topic: &B256, index: u64) -> B256 {
    let mut buf = [0u8; 40];
    buf[..32].copy_from_slice(topic.as_slice());
    buf[32..].copy_from_slice(&index.to_be_bytes());
    keccak256(buf)
}

/// The payload of a v1 update: `timestamp (u64, big-endian) ‖ reference (32)`.
pub fn encode_update(timestamp: u64, reference: &B256) -> Vec<u8> {
    let mut out = timestamp.to_be_bytes().to_vec();
    out.extend_from_slice(reference.as_slice());
    out
}

/// The timestamp and the reference of a v1 update's payload.
pub fn decode_update(payload: &[u8]) -> Result<(u64, B256)> {
    ensure!(
        payload.len() == 40,
        "a feed update of {} bytes, not timestamp and reference (40)",
        payload.len()
    );
    Ok((
        u64::from_be_bytes(payload[..8].try_into()?),
        B256::from_slice(&payload[8..]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_reads_back() {
        let r = B256::repeat_byte(7);
        let p = encode_update(1_798_000_000, &r);
        assert_eq!(decode_update(&p).unwrap(), (1_798_000_000, r));
        assert!(decode_update(&p[..39]).is_err());
        assert!(decode_update(&[p, vec![0]].concat()).is_err());
        assert_ne!(identifier(&r, 0), identifier(&r, 1));
    }
}
