//! Reading canonical block data from an execution-layer JSON-RPC endpoint.

use alloy::consensus::Header;
use alloy::eips::BlockId;
use alloy::primitives::{B256, Bytes, U64, keccak256};
use alloy::providers::Provider;
use anyhow::{Context, Result, bail, ensure};

// The body type and its check against a header are shared with the browser.
pub use ethswarm_verify::blocks1::body::{Body, check_body};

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
    /// For an AuRa block ([`AuraSeal`]), `mix_hash` and `nonce` are zeros (checked): the hash
    /// covers `aura` in their place.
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

/// The AuRa seal in a block's JSON (`auraStep`, `auraSeal`), if the node serves one. Read only
/// when Ethereum's encoding of a header does not hash to the node's hash, so a chain without
/// AuRa never scans its blocks for it.
fn aura_seal(json: &str) -> Result<Option<AuraSeal>> {
    #[derive(serde::Deserialize)]
    struct Fields {
        #[serde(rename = "auraStep")]
        step: Option<U64>,
        #[serde(rename = "auraSeal")]
        signature: Option<Bytes>,
    }
    let fields: Fields = serde_json::from_str(json).context("reading auraStep and auraSeal")?;
    match fields {
        Fields {
            step: Some(step),
            signature: Some(signature),
        } => Ok(Some(AuraSeal { step, signature })),
        Fields {
            step: None,
            signature: None,
        } => Ok(None),
        _ => bail!("the node serves only one of auraStep and auraSeal"),
    }
}

/// Fetch block `number` and its uncles, and verify them against the block hash the node
/// reports. Uncles are requested by that hash, so a reorg between the requests fails the
/// check instead of mixing two blocks. An AuRa block (Gnosis Chain before the Merge) is
/// verified with its seal ([`AuraSeal`]), read from the same answer.
pub async fn fetch_verified_block(provider: &impl Provider, number: u64) -> Result<VerifiedBlock> {
    // The answer is kept as text: alloy's `Block` drops the AuRa seal, which is read from it
    // only when the header does not hash as Ethereum's.
    let json: Option<Box<serde_json::value::RawValue>> = provider
        .raw_request(
            "eth_getBlockByNumber".into(),
            (alloy::eips::BlockNumberOrTag::Number(number), true),
        )
        .await
        .with_context(|| format!("querying block {number}"))?;
    let json = json.with_context(|| format!("block {number} not found"))?;
    let block: alloy::rpc::types::Block =
        serde_json::from_str(json.get()).with_context(|| format!("decoding block {number}"))?;

    let rpc_hash = block.header.hash;
    let header = block.header.inner.clone();
    let rehashed = keccak256(alloy::rlp::encode(&header));
    // A header that does not hash as Ethereum's may be an AuRa one (Gnosis before the Merge).
    let aura = if rehashed == rpc_hash {
        None
    } else {
        aura_seal(json.get()).with_context(|| {
            format!("block {number}: re-encoded header hashes to {rehashed}, node says {rpc_hash}")
        })?
    };
    match &aura {
        None => ensure!(
            rehashed == rpc_hash,
            "block {number}: re-encoded header hashes to {rehashed}, node says {rpc_hash}"
        ),
        Some(seal) => {
            // The seal stands where these two are, so the hash does not cover them: they must
            // be the zeros Erigon serves, or the header would hold values nothing verified.
            ensure!(
                header.mix_hash.is_zero() && header.nonce.is_zero(),
                "block {number}: AuRa header with mixHash {} and nonce {}, not zeros",
                header.mix_hash,
                header.nonce
            );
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
/// [`fetch_verified_block`] for the checks). AuRa blocks are refused: the block store keeps
/// headers in Ethereum's encoding, which has no place for their seal.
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

/// The default of `--rpc-timeout`: how long one JSON-RPC request may take before it fails as
/// a transport error (and is retried where the caller retries one). A node that accepts a
/// request and never answers would otherwise hold a step or the follower for good, with no
/// error, so no restart and no report (issue 177). As long as `state1-storage`'s own bound.
pub const RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

static RPC_TIMEOUT_GIVEN: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();

/// Sets `--rpc-timeout` for the clients built away from `main` (`--receipts-rpc`, the state1
/// replay's own bound); once, at the start.
pub fn set_rpc_timeout(timeout: std::time::Duration) {
    let _ = RPC_TIMEOUT_GIVEN.set(timeout);
}

/// `--rpc-timeout`, [`RPC_TIMEOUT`] unless given.
pub fn rpc_timeout() -> std::time::Duration {
    RPC_TIMEOUT_GIVEN.get().copied().unwrap_or(RPC_TIMEOUT)
}

/// `ProviderBuilder::new().connect_http(url)` with its requests bounded: connecting by 10 s,
/// a whole request by `timeout` (`--rpc-timeout`, [`RPC_TIMEOUT`] unless given).
pub fn http_provider(
    url: alloy::transports::http::reqwest::Url,
    timeout: std::time::Duration,
) -> Result<impl Provider + Clone> {
    use alloy::transports::http::{Http, reqwest};
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(timeout)
        .build()
        .context("building the RPC client")?;
    let http = Http::with_client(client, url);
    let local = http.guess_local();
    Ok(alloy::providers::ProviderBuilder::new()
        .connect_client(alloy::rpc::client::RpcClient::new(http, local)))
}

/// A provider that answers its requests with `responses`, in order, and fails a request it
/// holds no answer for (tests of this module and of `addr::fetch`).
#[cfg(test)]
pub fn mocked(responses: &[serde_json::Value]) -> alloy::providers::DynProvider {
    let asserter = alloy::transports::mock::Asserter::new();
    for r in responses {
        asserter.push_success(r);
    }
    alloy::providers::ProviderBuilder::new()
        .connect_mocked_client(asserter)
        .erased()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_node_that_never_answers_is_a_transport_error() {
        // Accepts the connection, reads nothing, answers nothing.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let _held = tokio::spawn(async move {
            let mut kept = vec![];
            while let Ok((s, _)) = listener.accept().await {
                kept.push(s);
            }
        });
        let p = http_provider(url.parse().unwrap(), std::time::Duration::from_millis(300)).unwrap();
        // An outer bound, so that a lost timeout fails the test instead of hanging it.
        let e = tokio::time::timeout(std::time::Duration::from_secs(10), p.get_chain_id())
            .await
            .expect("the request is bounded")
            .unwrap_err();
        let e = anyhow::Error::from(e);
        // What addr1's and tx1's fetches retry.
        assert!(crate::addr::fetch::is_retryable(&e), "{e:#}");
    }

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
    async fn one_request_a_block_aura_or_not() {
        // Each mock holds one answer, and fails a second request.
        for n in [1, 20_000_000] {
            let b = fetch_verified_block(&mocked(&[fixture(n)]), n)
                .await
                .unwrap();
            assert!(b.aura.is_some(), "block {n}");
            assert_eq!(b.header.number, n);
        }
        let b = fetch_verified_block(&mocked(&[fixture(25_349_537)]), 25_349_537)
            .await
            .unwrap();
        assert!(b.aura.is_none());
        assert_eq!(b.body.transactions.len(), 22);
    }

    #[tokio::test]
    async fn a_wrong_seal_or_none_is_refused() {
        let block = fixture(20_000_000);
        let refused = |json: serde_json::Value| async move {
            let e = fetch_verified_block(&mocked(&[json]), 20_000_000)
                .await
                .err()
                .unwrap();
            format!("{e:#}")
        };
        // A seal that does not hash to the node's hash.
        let mut wrong = block.clone();
        wrong["auraStep"] = serde_json::json!("0x1");
        let e = refused(wrong).await;
        assert!(e.contains("re-encoded AuRa header"), "{e}");
        // No seal: Ethereum's mismatch, as before.
        let mut none = block.clone();
        let fields = none.as_object_mut().unwrap();
        fields.remove("auraStep");
        fields.remove("auraSeal");
        let e = refused(none).await;
        assert!(
            e.contains("re-encoded header hashes") && !e.contains("AuRa"),
            "{e}"
        );
        // Half a seal: named, with the mismatch it was read for.
        let mut half = block.clone();
        half.as_object_mut().unwrap().remove("auraSeal");
        let e = refused(half).await;
        assert!(
            e.contains("only one of") && e.contains("re-encoded header hashes"),
            "{e}"
        );
        // A mixHash the hash does not cover (the seal stands in its place).
        let mut mix = block;
        mix["mixHash"] = serde_json::json!(format!("0x{}", "11".repeat(32)));
        let e = refused(mix).await;
        assert!(e.contains("not zeros"), "{e}");
    }

    #[tokio::test]
    async fn the_block_store_refuses_aura_blocks() {
        let e = fetch_block(&mocked(&[fixture(1)]), 1).await.err().unwrap();
        assert!(format!("{e:#}").contains("sealed by AuRa"), "{e:#}");
        assert!(
            fetch_block(&mocked(&[fixture(25_349_537)]), 25_349_537)
                .await
                .is_ok()
        );
    }
}
