//! lc1: light-client records on Swarm ([docs/lc1.md](../../../../docs/lc1.md)): the
//! record format and the verifier, without I/O.

use anyhow::{Result, ensure};

pub mod batches;
pub mod fill;
pub mod postage;
pub mod record;
pub mod verify;

/// Splits the SSZ body of `/eth/v1/beacon/light_client/updates`: each update is
/// `length (u64 LE) ‖ fork digest (4) ‖ SSZ`, where `length` counts the digest and the SSZ.
pub fn split_updates(mut body: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    while !body.is_empty() {
        ensure!(body.len() >= 12, "updates response truncated");
        // Checked, not `as`: on wasm32 a `usize` is 32 bits.
        let len = usize::try_from(u64::from_le_bytes(body[..8].try_into()?))?;
        ensure!(
            len > 4 && body.len() - 8 >= len,
            "updates response: a chunk of {len} bytes"
        );
        out.push(body[12..8 + len].to_vec());
        body = &body[8 + len..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/../../testdata/lc1/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// Mainnet, measured 2026-12-03: the updates of periods 1,925 and 1,926 as Lodestar
    /// framed them.
    #[test]
    fn splits_an_updates_response() {
        let body = testdata("updates-mainnet-1925-1926.bin");
        let updates = split_updates(&body).unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].len() + updates[1].len() + 24, body.len());
        assert!(split_updates(&body[..body.len() - 1]).is_err());
        assert!(split_updates(&body[..11]).is_err());
        assert!(split_updates(&[]).unwrap().is_empty());
    }
}
