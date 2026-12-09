//! Light-client objects from the beacon API's JSON to SSZ, for a beacon node that serves
//! some routes as JSON only: Erigon's Caplin answers `light_client/updates` in JSON whatever
//! is asked for (Erigon 3.8.1, 2026-12-09; docs/lc1-postage.md, *Sources*).
//!
//! Capella and later shapes (a header with an execution part), the branch lengths taken
//! from the JSON (Electra lengthened them). Nothing here is trusted: what it encodes is
//! verified like any served object, so a field put in the wrong place fails the signature
//! check, never passes. Its test compares it byte for byte with Caplin's own SSZ.

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

fn field<'a>(v: &'a Value, name: &str) -> Result<&'a Value> {
    v.get(name).with_context(|| format!("{name} missing"))
}

fn hex_bytes(v: &Value, name: &str) -> Result<Vec<u8>> {
    let s = field(v, name)?
        .as_str()
        .with_context(|| format!("{name} is not a string"))?;
    alloy::hex::decode(s).with_context(|| format!("{name} is not hex"))
}

fn fixed(v: &Value, name: &str, len: usize) -> Result<Vec<u8>> {
    let b = hex_bytes(v, name)?;
    ensure!(b.len() == len, "{name}: {} bytes, expected {len}", b.len());
    Ok(b)
}

fn uint64(v: &Value, name: &str) -> Result<[u8; 8]> {
    let s = field(v, name)?
        .as_str()
        .with_context(|| format!("{name} is not a string"))?;
    let n: u64 = s
        .parse()
        .with_context(|| format!("{name} is not a number"))?;
    Ok(n.to_le_bytes())
}

fn uint256(v: &Value, name: &str) -> Result<[u8; 32]> {
    let s = field(v, name)?
        .as_str()
        .with_context(|| format!("{name} is not a string"))?;
    let n: alloy::primitives::U256 = s
        .parse()
        .with_context(|| format!("{name} is not a number"))?;
    Ok(n.to_le_bytes())
}

fn branch(v: &Value, name: &str) -> Result<Vec<u8>> {
    let list = field(v, name)?
        .as_array()
        .with_context(|| format!("{name} is not a list"))?;
    let mut out = Vec::with_capacity(32 * list.len());
    for (i, h) in list.iter().enumerate() {
        let s = h
            .as_str()
            .with_context(|| format!("{name}[{i}] is not a string"))?;
        let b = alloy::hex::decode(s).with_context(|| format!("{name}[{i}] is not hex"))?;
        ensure!(b.len() == 32, "{name}[{i}]: {} bytes", b.len());
        out.extend(b);
    }
    Ok(out)
}

/// A container: fixed parts in order, each variable part as an offset, then the variable
/// parts.
enum Part {
    Fixed(Vec<u8>),
    Variable(Vec<u8>),
}

fn container(parts: Vec<Part>) -> Vec<u8> {
    let fixed_len: usize = parts
        .iter()
        .map(|p| match p {
            Part::Fixed(b) => b.len(),
            Part::Variable(_) => 4,
        })
        .sum();
    let mut head = Vec::with_capacity(fixed_len);
    let mut tail = Vec::new();
    for p in parts {
        match p {
            Part::Fixed(b) => head.extend(b),
            Part::Variable(b) => {
                head.extend(((fixed_len + tail.len()) as u32).to_le_bytes());
                tail.extend(b);
            }
        }
    }
    head.extend(tail);
    head
}

fn beacon_header(v: &Value) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(112);
    out.extend(uint64(v, "slot")?);
    out.extend(uint64(v, "proposer_index")?);
    out.extend(fixed(v, "parent_root", 32)?);
    out.extend(fixed(v, "state_root", 32)?);
    out.extend(fixed(v, "body_root", 32)?);
    Ok(out)
}

/// `ExecutionPayloadHeader`, Capella (no blob fields) or Deneb and later.
fn execution_header(v: &Value) -> Result<Vec<u8>> {
    let mut parts = vec![
        Part::Fixed(fixed(v, "parent_hash", 32)?),
        Part::Fixed(fixed(v, "fee_recipient", 20)?),
        Part::Fixed(fixed(v, "state_root", 32)?),
        Part::Fixed(fixed(v, "receipts_root", 32)?),
        Part::Fixed(fixed(v, "logs_bloom", 256)?),
        Part::Fixed(fixed(v, "prev_randao", 32)?),
        Part::Fixed(uint64(v, "block_number")?.to_vec()),
        Part::Fixed(uint64(v, "gas_limit")?.to_vec()),
        Part::Fixed(uint64(v, "gas_used")?.to_vec()),
        Part::Fixed(uint64(v, "timestamp")?.to_vec()),
        Part::Variable(hex_bytes(v, "extra_data")?),
        Part::Fixed(uint256(v, "base_fee_per_gas")?.to_vec()),
        Part::Fixed(fixed(v, "block_hash", 32)?),
        Part::Fixed(fixed(v, "transactions_root", 32)?),
        Part::Fixed(fixed(v, "withdrawals_root", 32)?),
    ];
    match (v.get("blob_gas_used"), v.get("excess_blob_gas")) {
        (Some(_), Some(_)) => {
            parts.push(Part::Fixed(uint64(v, "blob_gas_used")?.to_vec()));
            parts.push(Part::Fixed(uint64(v, "excess_blob_gas")?.to_vec()));
        }
        (None, None) => {}
        _ => bail!("an execution header with one blob field of two"),
    }
    Ok(container(parts))
}

/// `LightClientHeader`, Capella and later.
fn lc_header(v: &Value) -> Result<Vec<u8>> {
    Ok(container(vec![
        Part::Fixed(beacon_header(field(v, "beacon")?)?),
        // Caplin names it `execution_payload_header`, the beacon API `execution`.
        Part::Variable(execution_header(
            v.get("execution")
                .or_else(|| v.get("execution_payload_header"))
                .context("execution missing")?,
        )?),
        Part::Fixed(branch(v, "execution_branch")?),
    ]))
}

fn sync_aggregate(v: &Value) -> Result<Vec<u8>> {
    let mut out = fixed(v, "sync_committee_bits", 64)?;
    out.extend(fixed(v, "sync_committee_signature", 96)?);
    Ok(out)
}

fn sync_committee(v: &Value) -> Result<Vec<u8>> {
    let keys = field(v, "pubkeys")?
        .as_array()
        .context("pubkeys is not a list")?;
    ensure!(keys.len() == 512, "{} sync committee keys", keys.len());
    let mut out = Vec::with_capacity(513 * 48);
    for (i, k) in keys.iter().enumerate() {
        let b = alloy::hex::decode(k.as_str().context("a key is not a string")?)
            .with_context(|| format!("pubkeys[{i}] is not hex"))?;
        ensure!(b.len() == 48, "pubkeys[{i}]: {} bytes", b.len());
        out.extend(b);
    }
    out.extend(fixed(v, "aggregate_pubkey", 48)?);
    Ok(out)
}

/// The `data` of a `LightClientUpdate` as SSZ.
pub fn update(v: &Value) -> Result<Vec<u8>> {
    Ok(container(vec![
        Part::Variable(lc_header(field(v, "attested_header")?)?),
        Part::Fixed(sync_committee(field(v, "next_sync_committee")?)?),
        Part::Fixed(branch(v, "next_sync_committee_branch")?),
        Part::Variable(lc_header(field(v, "finalized_header")?)?),
        Part::Fixed(branch(v, "finality_branch")?),
        Part::Fixed(sync_aggregate(field(v, "sync_aggregate")?)?),
        Part::Fixed(uint64(v, "signature_slot")?.to_vec()),
    ]))
}

/// The `data` of a `LightClientFinalityUpdate` as SSZ: the test's check of the encoding
/// against a node's own SSZ (no route needs it today).
#[cfg(test)]
pub fn finality_update(v: &Value) -> Result<Vec<u8>> {
    Ok(container(vec![
        Part::Variable(lc_header(field(v, "attested_header")?)?),
        Part::Variable(lc_header(field(v, "finalized_header")?)?),
        Part::Fixed(branch(v, "finality_branch")?),
        Part::Fixed(sync_aggregate(field(v, "sync_aggregate")?)?),
        Part::Fixed(uint64(v, "signature_slot")?.to_vec()),
    ]))
}

/// The updates of a JSON `light_client/updates` answer (a list of `{version, data}`), as
/// SSZ.
pub fn updates(body: &Value) -> Result<Vec<Vec<u8>>> {
    body.as_array()
        .context("the updates answer is not a list")?
        .iter()
        .enumerate()
        .map(|(i, u)| update(field(u, "data")?).with_context(|| format!("update {i}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lc1::verify::Verifier;
    use ethswarm_verify::chain::ChainSpec;

    fn testdata(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/testdata/lc1/gnosis/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn json(name: &str) -> Value {
        serde_json::from_slice(&testdata(name)).unwrap()
    }

    /// Caplin's finality update in JSON encodes to the SSZ Caplin served for it.
    #[test]
    fn encodes_a_finality_update_as_caplin_does() {
        let j = json("finality.json");
        assert_eq!(
            finality_update(&j["data"]).unwrap(),
            testdata("finality.ssz")
        );
    }

    /// Caplin's period update, served in JSON only, encodes to SSZ that a light client
    /// started from Caplin's bootstrap accepts (a field out of place fails the signature).
    #[test]
    fn an_encoded_update_verifies() {
        let spec = ChainSpec::known(100).unwrap();
        let root: alloy::primitives::B256 = String::from_utf8(testdata("bootstrap.root"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut v = Verifier::from_bootstrap(&spec, &root, &testdata("bootstrap.ssz")).unwrap();
        let updates = updates(&json("update.json")).unwrap();
        assert_eq!(updates.len(), 1);
        let p = v.period();
        let slot = v.apply_update(p, &updates[0]).unwrap();
        assert_eq!(spec.period_of(slot), p);
        // A byte changed in the signature: refused.
        let mut bad = updates[0].clone();
        let n = bad.len();
        bad[n - 20] ^= 1;
        let mut v = Verifier::from_bootstrap(&spec, &root, &testdata("bootstrap.ssz")).unwrap();
        assert!(v.apply_update(p, &bad).is_err());
    }

    #[test]
    fn refuses_what_is_not_an_update() {
        assert!(updates(&serde_json::json!({})).is_err());
        assert!(updates(&serde_json::json!([{"data": {}}])).is_err());
        assert!(updates(&serde_json::json!([])).unwrap().is_empty());
    }
}
