//! Swarm Single Owner Chunks (SOC): signing. Addresses, parsing and the signature check
//! are in `ethswarm_verify::soc` (no I/O), re-exported here.
//!
//! * address   = `keccak256(identifier ‖ owner)`
//! * signature = EIP-191 personal-sign over `keccak256(identifier ‖ cac_address)`
//! * wire form = `identifier(32) ‖ signature(65) ‖ span(8, LE) ‖ payload(≤4096)`

use alloy::primitives::B256;
use alloy::signers::{SignerSync, local::PrivateKeySigner};
use anyhow::{Context, Result, ensure};

pub use ethswarm_verify::soc::*;

use super::bmt::{CHUNK_SIZE, cac_address};

/// A signed SOC ready for upload.
pub struct SignedSoc {
    pub identifier: B256,
    pub signature: [u8; 65],
    pub payload: Vec<u8>,
}

impl SignedSoc {
    /// `span ‖ payload` — the request body expected by Bee's `POST /soc/{owner}/{id}`.
    pub fn span_and_payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(SPAN_LEN + self.payload.len());
        out.extend_from_slice(&(self.payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// The SOC in wire form, `identifier ‖ signature ‖ span ‖ payload`: what
    /// `GET /chunks/{address}` returns and [`parse`] reads.
    pub fn wire(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ID_LEN + SIG_LEN + SPAN_LEN + self.payload.len());
        out.extend_from_slice(self.identifier.as_slice());
        out.extend_from_slice(&self.signature);
        out.extend_from_slice(&self.span_and_payload());
        out
    }
}

/// Sign `payload` as the SOC `identifier` of `signer`.
pub fn sign(signer: &PrivateKeySigner, identifier: B256, payload: Vec<u8>) -> Result<SignedSoc> {
    ensure!(
        payload.len() <= CHUNK_SIZE,
        "SOC payload is {} bytes, max is {CHUNK_SIZE}",
        payload.len()
    );
    let cac = cac_address(payload.len() as u64, &payload);
    let sig = signer
        .sign_message_sync(signing_digest(&identifier, &cac).as_slice())
        .context("signing SOC")?;
    Ok(SignedSoc {
        identifier,
        signature: sig.as_bytes(),
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::keccak256;

    #[test]
    fn sign_then_verify_roundtrip() {
        let signer = PrivateKeySigner::random();
        let id = keccak256(b"eth:1337:hdr:0");
        let soc = sign(&signer, id, b"payload".to_vec()).unwrap();

        let mut raw = soc.identifier.to_vec();
        raw.extend_from_slice(&soc.signature);
        raw.extend_from_slice(&soc.span_and_payload());

        let addr = soc_address(&id, &signer.address());
        assert_eq!(verify(&raw, &addr, &signer.address()).unwrap(), b"payload");

        let other = PrivateKeySigner::random().address();
        assert!(verify(&raw, &soc_address(&id, &other), &other).is_err());

        let mut tampered = raw.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(verify(&tampered, &addr, &signer.address()).is_err());
    }
}
