//! Reading canonical block data from an execution-layer JSON-RPC endpoint.

use alloy::consensus::{BlockBody, Header, TxEnvelope};
use alloy::eips::BlockId;
use alloy::primitives::{B256, Bytes, U64, keccak256};
use alloy::providers::Provider;
use anyhow::{Context, Result, bail, ensure};

pub type Body = BlockBody<TxEnvelope>;

/// A block in canonical (hashable) encodings.
pub struct CanonicalBlock {
    pub number: u64,
    pub hash: B256,
    pub header: Header,
    pub header_rlp: Vec<u8>,
    pub body_rlp: Vec<u8>,
}

/// A block whose header hashes to its block hash and whose body matches the header's
/// transactions, ommers and withdrawals roots.
pub struct VerifiedBlock {
    pub hash: B256,
    /// For an AuRa block ([`AuraSeal`]), `mix_hash` and `nonce` are the node's zeros: the
    /// hash covers `aura` in their place.
    pub header: Header,
    pub body: Body,
    pub aura: Option<AuraSeal>,
}

/// The seal of a block of an AuRa chain: Gnosis Chain before the Merge (its last AuRa block is
/// 25,349,536). The header carries the authority's step and signature where Ethereum's has
/// `mixHash` and `nonce`, and the block hash covers them; every other field, `baseFeePerGas`
/// included, is where Ethereum's is. Erigon serves them as `auraStep` and `auraSeal`; from a
/// node that names them otherwise, the header fails as before (Ethereum's mismatch).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct AuraSeal {
    #[serde(rename = "auraStep")]
    pub step: U64,
    #[serde(rename = "auraSeal")]
    pub signature: Bytes,
}

/// The hash of an AuRa header: Ethereum's header list with the seal in place of `mixHash` and
/// `nonce`.
pub fn aura_header_hash(header: &Header, seal: &AuraSeal) -> B256 {
    use alloy::rlp::Encodable;
    let step = seal.step.to::<u64>();
    let mut fields: Vec<&dyn Encodable> = vec![
        &header.parent_hash,
        &header.ommers_hash,
        &header.beneficiary,
        &header.state_root,
        &header.transactions_root,
        &header.receipts_root,
        &header.logs_bloom,
        &header.difficulty,
        &header.number,
        &header.gas_limit,
        &header.gas_used,
        &header.timestamp,
        &header.extra_data,
        &step,
        &seal.signature,
    ];
    // The fields of later forks, as Ethereum's header appends them. AuRa blocks reach London
    // (`baseFeePerGas`) only; a later field would not hash to the node's hash.
    if let Some(f) = &header.base_fee_per_gas {
        fields.push(f);
    }
    if let Some(f) = &header.withdrawals_root {
        fields.push(f);
    }
    if let Some(f) = &header.blob_gas_used {
        fields.push(f);
    }
    if let Some(f) = &header.excess_blob_gas {
        fields.push(f);
    }
    if let Some(f) = &header.parent_beacon_block_root {
        fields.push(f);
    }
    if let Some(f) = &header.requests_hash {
        fields.push(f);
    }
    let payload_length = fields.iter().map(|f| f.length()).sum();
    let mut out = Vec::with_capacity(payload_length + 4);
    alloy::rlp::Header {
        list: true,
        payload_length,
    }
    .encode(&mut out);
    for f in fields {
        f.encode(&mut out);
    }
    keccak256(out)
}

/// The AuRa seal of block `hash`, if the node serves one. Asked only when Ethereum's encoding
/// of a header does not hash to the node's hash, so a chain without AuRa never asks.
async fn aura_seal(provider: &impl Provider, hash: B256) -> Result<Option<AuraSeal>> {
    #[derive(Debug, serde::Deserialize)]
    struct Fields {
        #[serde(rename = "auraStep")]
        step: Option<U64>,
        #[serde(rename = "auraSeal")]
        signature: Option<Bytes>,
    }
    let fields: Option<Fields> = provider
        .raw_request("eth_getBlockByHash".into(), (hash, false))
        .await
        .with_context(|| format!("querying block {hash} for an AuRa seal"))?;
    match fields {
        None => bail!("block {hash} not found"),
        Some(Fields {
            step: Some(step),
            signature: Some(signature),
        }) => Ok(Some(AuraSeal { step, signature })),
        Some(Fields {
            step: None,
            signature: None,
        }) => Ok(None),
        Some(_) => bail!("block {hash}: the node serves only one of auraStep and auraSeal"),
    }
}

/// Fetch block `number` and its uncles, and verify them against the block hash the node
/// reports. Uncles are requested by that hash, so a reorg between the requests fails the
/// check instead of mixing two blocks.
pub async fn fetch_verified_block(provider: &impl Provider, number: u64) -> Result<VerifiedBlock> {
    let block = provider
        .get_block_by_number(number.into())
        .full()
        .await
        .with_context(|| format!("querying block {number}"))?
        .with_context(|| format!("block {number} not found"))?;

    let rpc_hash = block.header.hash;
    let header = block.header.inner.clone();
    let rehashed = keccak256(alloy::rlp::encode(&header));
    // A header that does not hash as Ethereum's may be an AuRa one (Gnosis before the Merge).
    let aura = if rehashed == rpc_hash {
        None
    } else {
        aura_seal(provider, rpc_hash).await?
    };
    match &aura {
        None => ensure!(
            rehashed == rpc_hash,
            "block {number}: re-encoded header hashes to {rehashed}, node says {rpc_hash}"
        ),
        Some(seal) => {
            let aura_hash = aura_header_hash(&header, seal);
            ensure!(
                aura_hash == rpc_hash,
                "block {number}: re-encoded AuRa header hashes to {aura_hash}, node says \
                 {rpc_hash}"
            );
        }
    }

    let mut ommers = Vec::with_capacity(block.uncles.len());
    for idx in 0..block.uncles.len() {
        let uncle = provider
            .get_uncle(BlockId::hash(rpc_hash), idx as u64)
            .await
            .with_context(|| format!("querying uncle {idx} of block {number}"))?
            .with_context(|| format!("uncle {idx} of block {number} not found"))?;
        ommers.push(uncle.header.inner);
    }

    let body = Body {
        transactions: block
            .transactions
            .into_transactions_vec()
            .into_iter()
            .map(|tx| tx.into_inner())
            .collect(),
        ommers,
        withdrawals: block.withdrawals,
    };
    check_body(&header, &body).with_context(|| format!("block {number}: body from RPC"))?;

    Ok(VerifiedBlock {
        hash: rpc_hash,
        header,
        body,
        aura,
    })
}

/// Fetch block `number` and re-encode header and body canonically (see
/// [`fetch_verified_block`] for the checks).
pub async fn fetch_block(provider: &impl Provider, number: u64) -> Result<CanonicalBlock> {
    let b = fetch_verified_block(provider, number).await?;
    ensure!(
        b.aura.is_none(),
        "block {number} is sealed by AuRa (Gnosis Chain before the Merge): the block store \
         keeps headers in Ethereum's encoding, which has no place for the seal"
    );
    Ok(CanonicalBlock {
        number,
        hash: b.hash,
        header_rlp: alloy::rlp::encode(&b.header),
        body_rlp: alloy::rlp::encode(&b.body),
        header: b.header,
    })
}

/// Check that `body` matches the commitments in `header`.
pub fn check_body(header: &Header, body: &Body) -> Result<()> {
    let tx_root = alloy::consensus::proofs::calculate_transaction_root(&body.transactions);
    ensure!(
        tx_root == header.transactions_root,
        "transactions root {tx_root} != header {}",
        header.transactions_root
    );
    let ommers_root = body.calculate_ommers_root();
    ensure!(
        ommers_root == header.ommers_hash,
        "ommers hash {ommers_root} != header {}",
        header.ommers_hash
    );
    let withdrawals_root = body.calculate_withdrawals_root();
    ensure!(
        withdrawals_root == header.withdrawals_root,
        "withdrawals root {withdrawals_root:?} != header {:?}",
        header.withdrawals_root
    );
    Ok(())
}

/// Number of fields in the header's RLP list — identifies the fork "shape" of the header
/// (15 = pre-London, 16 = London, 17 = Shanghai, 20 = Cancun, 21 = Prague).
pub fn header_field_count(header: &Header) -> usize {
    15 + [
        header.base_fee_per_gas.is_some(),
        header.withdrawals_root.is_some(),
        header.blob_gas_used.is_some(),
        header.excess_blob_gas.is_some(),
        header.parent_beacon_block_root.is_some(),
        header.requests_hash.is_some(),
    ]
    .iter()
    .filter(|&&present| present)
    .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gnosis Chain blocks as nuc's Erigon serves them (`eth_getBlockByNumber`, full
    /// transactions): 1 (AuRa), 20,000,000 (AuRa after London, with `baseFeePerGas`) and
    /// 25,349,537 (the first after the Merge).
    fn fixture(n: u64) -> serde_json::Value {
        let path = format!(
            "{}/testdata/aura/block-{n}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn mocked(responses: &[serde_json::Value]) -> alloy::providers::DynProvider {
        let asserter = alloy::transports::mock::Asserter::new();
        for r in responses {
            asserter.push_success(r);
        }
        alloy::providers::ProviderBuilder::new()
            .connect_mocked_client(asserter)
            .erased()
    }

    #[test]
    fn aura_headers_hash_with_the_seal() {
        for n in [1, 20_000_000] {
            let json = fixture(n);
            let block: alloy::rpc::types::Block = serde_json::from_value(json.clone()).unwrap();
            let seal: AuraSeal = serde_json::from_value(json).unwrap();
            assert_eq!(
                aura_header_hash(&block.header.inner, &seal),
                block.header.hash,
                "block {n}"
            );
            // Ethereum's encoding does not: the node's zeros stand where the seal is.
            assert_ne!(
                keccak256(alloy::rlp::encode(&block.header.inner)),
                block.header.hash
            );
        }
    }

    #[tokio::test]
    async fn aura_blocks_verify_and_ethereum_blocks_ask_nothing_more() {
        // AuRa: the block, then the seal, asked by hash.
        for n in [1, 20_000_000] {
            let block = fixture(n);
            let b = fetch_verified_block(&mocked(&[block.clone(), block]), n)
                .await
                .unwrap();
            assert!(b.aura.is_some(), "block {n}");
            assert_eq!(b.header.number, n);
        }
        // After the Merge the header hashes as Ethereum's: one request (the mock holds one).
        let b = fetch_verified_block(&mocked(&[fixture(25_349_537)]), 25_349_537)
            .await
            .unwrap();
        assert!(b.aura.is_none());
        assert_eq!(b.body.transactions.len(), 22);
    }

    #[tokio::test]
    async fn a_wrong_seal_or_none_is_refused() {
        // A seal that does not hash to the node's hash.
        let block = fixture(20_000_000);
        let mut wrong = block.clone();
        wrong["auraStep"] = serde_json::json!("0x1");
        let e = fetch_verified_block(&mocked(&[block.clone(), wrong]), 20_000_000)
            .await
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("re-encoded AuRa header"), "{e:#}");
        // No seal: Ethereum's mismatch, as before.
        let mut none = block.clone();
        let fields = none.as_object_mut().unwrap();
        fields.remove("auraStep");
        fields.remove("auraSeal");
        let e = fetch_verified_block(&mocked(&[block.clone(), none]), 20_000_000)
            .await
            .err()
            .unwrap();
        let e = format!("{e:#}");
        assert!(
            e.contains("re-encoded header hashes") && !e.contains("AuRa"),
            "{e}"
        );
        // Half a seal.
        let mut half = block.clone();
        half.as_object_mut().unwrap().remove("auraSeal");
        let e = fetch_verified_block(&mocked(&[block, half]), 20_000_000)
            .await
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("only one of"), "{e:#}");
    }

    #[tokio::test]
    async fn the_block_store_refuses_aura_blocks() {
        let block = fixture(1);
        let e = fetch_block(&mocked(&[block.clone(), block]), 1)
            .await
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("sealed by AuRa"), "{e:#}");
        assert!(
            fetch_block(&mocked(&[fixture(25_349_537)]), 25_349_537)
                .await
                .is_ok()
        );
    }
}
