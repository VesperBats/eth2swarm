//! Minimal client for the Bee HTTP API.

use super::soc::SignedSoc;
use alloy::hex;
use alloy::primitives::{Address, B256};
use alloy::transports::http::reqwest::Url;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::time::Duration;

const RETRIES: u32 = 5;
/// How much of an error response's body is kept for the message.
const ERROR_BODY_MAX: usize = 1024;
/// Upper bound for an upload's JSON answer (`{"reference": "…"}`).
const UPLOAD_ANSWER_MAX: usize = 64 * 1024;

async fn backoff(attempt: u32) {
    if attempt > 0 {
        tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
    }
}

#[derive(Clone)]
pub struct Bee {
    base: Url,
    http: reqwest::Client,
    /// Sent with every request, by `http` and by the purchase's own client.
    headers: reqwest::header::HeaderMap,
    retries: u32,
}

#[derive(Deserialize)]
struct Reference {
    reference: B256,
}

#[derive(Deserialize)]
struct Stamps {
    stamps: Vec<BatchInfo>,
}

/// The chain bee-factory's Anvil runs, which its nodes report in `GET /wallet`: the one chain
/// where an upload may fall back to the node's first batch (`.claude/agent/postage.md`).
pub const BEE_FACTORY_CHAIN: u64 = 1337;

/// The fill of a batch's buckets (`GET /stamps/{id}/buckets`).
#[derive(Debug, Clone)]
pub struct Buckets {
    /// Chunks one bucket holds.
    pub upper_bound: u32,
    /// Chunks in each bucket, by its index (a chunk address's first 16 bits).
    pub counts: Vec<u32>,
}

/// What Bee says about one postage batch of this node (`GET /stamps`, `/stamps/{id}`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchInfo {
    #[serde(rename = "batchID", default)]
    pub batch_id: B256,
    pub usable: bool,
    /// Seconds until the batch expires at the current price (`-1`: unknown).
    #[serde(rename = "batchTTL")]
    pub ttl: i64,
    /// Immutable: a full bucket refuses the next chunk. A mutable batch overwrites the
    /// bucket's oldest chunk instead, which for write-once SOCs is silent data loss.
    /// `None` when Bee did not say (counted as not immutable).
    #[serde(rename = "immutableFlag", default)]
    pub immutable: Option<bool>,
    /// 2^depth chunks in 2^bucket_depth buckets.
    #[serde(default)]
    pub depth: u8,
    #[serde(default)]
    pub bucket_depth: u8,
    /// Chunks in the fullest bucket.
    #[serde(default)]
    pub utilization: u64,
    #[serde(default)]
    pub label: String,
    /// The batch still exists on chain (Bee's `exists`; `true` when Bee did not say).
    #[serde(default = "yes")]
    pub exists: bool,
    /// The block of its purchase (Bee's `blockNumber`), if Bee said.
    #[serde(rename = "blockNumber", default)]
    pub block_number: Option<u64>,
}

fn yes() -> bool {
    true
}

impl BatchInfo {
    /// Chunks one bucket holds.
    pub fn bucket_capacity(&self) -> u64 {
        1u64 << self.depth.saturating_sub(self.bucket_depth).min(63)
    }
}

/// What a purchase may take, at most: the node answers once its transactions are mined.
pub(crate) const BUY_WAIT: Duration = Duration::from_secs(600);

/// A node wallet's funds ([`Bee::wallet_funds`]).
#[derive(Debug, Clone, Copy)]
pub struct WalletFunds {
    /// xBZZ, PLUR.
    pub bzz: u128,
    /// xDAI, wei.
    pub native: u128,
    /// The chain the node buys on (`chainID`).
    pub chain: u64,
}

/// A purchase the node answered 400 to 405 or 429 ([`Bee::buy_batch`]): refused before any
/// transaction, nothing spent.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "refused by the node: {}", self.0)
    }
}

impl std::error::Error for Refused {}

/// What `GET /chainstate` says: the storage price, in PLUR per chunk per block.
#[derive(Debug, Clone)]
pub struct ChainState {
    pub block: u64,
    pub current_price: u128,
    /// Blocks a new batch's balance must exceed: Bee refuses a purchase of that many
    /// blocks or fewer ("insufficient amount for 24h minimum validity"). `None` if Bee
    /// did not say.
    pub minimum_validity_blocks: Option<u64>,
}

/// A number Bee sends as a JSON number or as a decimal string (its big integers).
pub(crate) fn big_number(v: &serde_json::Value, what: &str) -> Result<u128> {
    match v {
        serde_json::Value::Number(n) => n.as_u64().map(u128::from),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
    .with_context(|| format!("{what}: not a non-negative integer: {v}"))
}

/// The `Authorization: Bearer <token>` header.
fn auth_headers(token: &str) -> Result<reqwest::header::HeaderMap> {
    let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .context("the Bee token is not a valid header value")?;
    value.set_sensitive(true);
    Ok([(reqwest::header::AUTHORIZATION, value)]
        .into_iter()
        .collect())
}

fn http_client(headers: reqwest::header::HeaderMap) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        // Per read, not per request: a large body arriving slowly but steadily completes, and
        // only a connection that stalls for this long fails (and is retried). It also bounds
        // the wait for an upload's answer.
        .read_timeout(Duration::from_secs(120))
        .default_headers(headers)
        .build()
        .context("building HTTP client")
}

impl Bee {
    pub fn new(mut base: Url) -> Result<Self> {
        // `Url::join` replaces the last path segment unless the base ends with '/'.
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self {
            base,
            http: http_client(Default::default())?,
            headers: Default::default(),
            retries: RETRIES,
        })
    }

    /// Sends `Authorization: Bearer <token>` with every request: a Wasp node started with
    /// `--write-token` takes uploads and purchases only with it (`docs/wasp.md`).
    /// Surrounding whitespace is dropped, as Wasp does with its `--write-token`; a blank token
    /// clears an earlier one, `None` leaves it as it is.
    pub fn with_token(mut self, token: Option<&str>) -> Result<Self> {
        match token.map(str::trim) {
            Some("") => {
                tracing::warn!(
                    "the Bee token (--bee-token, ETH2SWARM_BEE_TOKEN) is blank: Bee requests carry none"
                );
                self.headers = Default::default();
                self.http = http_client(Default::default())?;
            }
            Some(t) => {
                self.headers = auth_headers(t)?;
                self.http = http_client(self.headers.clone())?;
            }
            None => {}
        }
        Ok(self)
    }

    /// Number of attempts for reads (default 5). Interactive tools use 1 to fail fast.
    pub fn with_retries(mut self, retries: u32) -> Self {
        self.retries = retries.max(1);
        self
    }

    /// The API base URL, ending in `/`.
    pub fn base_url(&self) -> &Url {
        &self.base
    }

    /// Whether requests carry a token ([`Bee::with_token`]).
    pub fn has_token(&self) -> bool {
        self.headers.contains_key(reqwest::header::AUTHORIZATION)
    }

    fn url(&self, path: &str) -> Result<Url> {
        self.base
            .join(path)
            .with_context(|| format!("building Bee URL for {path}"))
    }

    /// The postage batches of this node (`GET /stamps`).
    pub async fn stamps(&self) -> Result<Vec<BatchInfo>> {
        let stamps: Stamps = self
            .http
            .get(self.url("stamps")?)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .context("parsing /stamps")?;
        Ok(stamps.stamps)
    }

    /// The storage price and the block it is read at (`GET /chainstate`).
    pub async fn chain_state(&self) -> Result<ChainState> {
        let v: serde_json::Value = self
            .http
            .get(self.url("chainstate")?)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .context("parsing /chainstate")?;
        Ok(ChainState {
            block: big_number(&v["block"], "chainstate block")? as u64,
            current_price: big_number(&v["currentPrice"], "chainstate currentPrice")?,
            minimum_validity_blocks: big_number(&v["minimumValidityBlocks"], "")
                .ok()
                .map(|b| b as u64),
        })
    }

    /// The chain this node buys batches on (`GET /wallet`, `chainID`). Transport and server
    /// errors are retried.
    pub async fn wallet_chain(&self) -> Result<u64> {
        let v: serde_json::Value = self.get_json("wallet").await?;
        v["chainID"]
            .as_u64()
            .context("GET /wallet answered without a chainID")
    }

    /// `GET path` as untyped JSON (read-only status endpoints such as `wallet` or
    /// `chequebook/balance`), retried like [`Bee::batch`].
    pub async fn get_value(&self, path: &str) -> Result<serde_json::Value> {
        self.get_json(path).await
    }

    /// `GET path` as JSON, retrying transport and server errors as [`Bee::batch`] does.
    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = self.url(path)?;
        let mut last = None;
        for attempt in 0..self.retries {
            backoff(attempt).await;
            match self.http.get(url.clone()).send().await {
                Ok(resp) if resp.status().is_success() => {
                    return resp
                        .json()
                        .await
                        .with_context(|| format!("parsing GET {url}"));
                }
                Ok(resp) if !resp.status().is_server_error() => return Err(error_from(resp).await),
                Ok(resp) => last = Some(error_from(resp).await),
                Err(e) => last = Some(e.into()),
            }
        }
        Err(last.unwrap()).with_context(|| format!("GET {url} failed"))
    }

    /// The batch an upload uses when none is named. Only on bee-factory, the node whose
    /// `GET /wallet` reports chain 1337: the node's first usable immutable batch. Anywhere else
    /// the batch must be named (`.claude/agent/postage.md`, rule 1); `hint` says how.
    pub async fn default_batch(&self, hint: &str) -> Result<B256> {
        let why = match self.wallet_chain().await {
            Ok(BEE_FACTORY_CHAIN) => return self.usable_batch().await,
            Ok(chain) => format!(
                "{} is not bee-factory (GET /wallet chainID: {chain})",
                self.base
            ),
            Err(e) => format!(
                "{} could not be asked whether it is bee-factory ({e:#})",
                self.base
            ),
        };
        anyhow::bail!(
            "{hint}: {why}, so no batch is taken by default. Name it; `ethswarm stamps` lists \
             the node's batches, `stamps plan` sizes a new one"
        )
    }

    /// The chunks in each bucket of batch `id` (`GET /stamps/{id}/buckets`), and how many one
    /// bucket holds.
    pub async fn buckets(&self, id: &B256) -> Result<Buckets> {
        #[derive(serde::Deserialize)]
        struct Bucket {
            #[serde(rename = "bucketID")]
            id: usize,
            collisions: u32,
        }
        #[derive(serde::Deserialize)]
        struct Answer {
            #[serde(rename = "bucketUpperBound")]
            upper_bound: u32,
            buckets: Vec<Bucket>,
        }
        let a: Answer = self
            .get_json(&format!("stamps/{}/buckets", hex::encode(id)))
            .await?;
        let mut counts = vec![0u32; 1 << crate::swarm::postage::BUCKET_DEPTH];
        for b in a.buckets {
            *counts
                .get_mut(b.id)
                .with_context(|| format!("batch {id}: bucket {} out of range", b.id))? =
                b.collisions;
        }
        Ok(Buckets {
            upper_bound: a.upper_bound,
            counts,
        })
    }

    /// The node wallet's funds (`GET /wallet`): xBZZ in PLUR (`bzzBalance`) and xDAI in wei
    /// (`nativeTokenBalance`), which pays the gas of its transactions.
    pub async fn wallet_funds(&self) -> Result<WalletFunds> {
        let v: serde_json::Value = self.get_json("wallet").await?;
        Ok(WalletFunds {
            bzz: big_number(&v["bzzBalance"], "wallet bzzBalance")?,
            native: big_number(&v["nativeTokenBalance"], "wallet nativeTokenBalance")?,
            chain: v["chainID"]
                .as_u64()
                .context("GET /wallet answered without a chainID")?,
        })
    }

    /// Buys an immutable batch of `depth` with `amount` PLUR per chunk, labelled `label`
    /// (`POST /stamps/{amount}/{depth}`, the `immutable: true` header named, never left to
    /// a default). Spends the node wallet's funds: only the rolling-batch manager calls it,
    /// within the owner's budget (`crate::rolling`, `.claude/agent/postage.md`, rule 3).
    /// Never retried: a request that fails after the node sent its transaction must not buy
    /// twice; the caller looks the batch up by its label instead. A 4xx answer is a
    /// [`Refused`]: the node sent nothing.
    pub async fn buy_batch(&self, amount: u128, depth: u8, label: &str) -> Result<B256> {
        self.buy_batch_within(amount, depth, label, BUY_WAIT).await
    }

    async fn buy_batch_within(
        &self,
        amount: u128,
        depth: u8,
        label: &str,
        wait: Duration,
    ) -> Result<B256> {
        #[derive(Deserialize)]
        struct Bought {
            #[serde(rename = "batchID")]
            batch_id: B256,
        }
        let mut url = self.url(&format!("stamps/{amount}/{depth}"))?;
        url.query_pairs_mut().append_pair("label", label);
        // The node answers once its transactions are in blocks: a client of its own, whose
        // read timeout is that wait too (the shared one's 120 s would end it first).
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(wait)
            .timeout(wait)
            .default_headers(self.headers.clone())
            .build()
            .context("building HTTP client")?;
        let resp = http
            .post(url.clone())
            .header("immutable", "true")
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        // Answers that mean nothing was sent: Bee's own refusals before any transaction (a
        // bad request: depth, amount, the minimum validity, out of funds; payment required;
        // too many on-chain operations at once), and a request that never reached the
        // handler (unauthorized, forbidden, no such path or method). Any other 4xx (a
        // proxy's timeout, a conflict) may come after a transaction: left pending.
        if matches!(resp.status().as_u16(), 400..=405 | 429) {
            return Err(Refused(format!("{:#}", error_from(resp).await)).into());
        }
        if !resp.status().is_success() {
            return Err(error_from(resp).await);
        }
        let b: Bought = resp.json().await.context("parsing the purchase's answer")?;
        Ok(b.batch_id)
    }

    /// First usable immutable postage batch owned by this node.
    pub async fn usable_batch(&self) -> Result<B256> {
        self.stamps()
            .await?
            .into_iter()
            .find(|s| s.usable && s.immutable == Some(true))
            .map(|s| s.batch_id)
            .context("Bee node has no usable immutable postage batch (pass --batch)")
    }

    /// Batch `id` of this node, refused unless Bee knows it and it is immutable
    /// (`.claude/agent/postage.md`, "Immutable batches only"). `what` names its use for the message.
    pub async fn immutable_batch(&self, id: &B256, what: &str) -> Result<BatchInfo> {
        let info = self
            .batch(id)
            .await
            .with_context(|| format!("reading {what} {id}"))?
            .with_context(|| format!("Bee knows no batch {id} ({what})"))?;
        anyhow::ensure!(
            info.immutable == Some(true),
            "{what} {id} is {}: a mutable batch whose bucket is full overwrites its oldest \
             chunk, which loses write-once data without a word. Use an immutable batch",
            if info.immutable.is_none() {
                "of unknown mutability (Bee did not say)"
            } else {
                "mutable"
            }
        );
        Ok(info)
    }

    /// [`Bee::batch`], with Bee's 400 ("batch not usable") as `None` too: the node answered,
    /// and has no usable batch of that ID. Any other answer than 200, 400 and 404 is an
    /// error, as is a node that could not be asked: neither says anything of the batch.
    pub async fn batch_answer(&self, id: &B256) -> Result<Option<BatchInfo>> {
        let url = self.url(&format!("stamps/{}", hex::encode(id)))?;
        let mut last = None;
        for attempt in 0..self.retries {
            backoff(attempt).await;
            match self.http.get(url.clone()).send().await {
                Ok(resp) if matches!(resp.status().as_u16(), 400 | 404) => return Ok(None),
                Ok(resp) if resp.status().is_client_error() => return Err(error_from(resp).await),
                Ok(resp) if resp.status().is_success() => {
                    return resp
                        .json()
                        .await
                        .map(Some)
                        .context("parsing /stamps/{batch}");
                }
                Ok(resp) => last = Some(error_from(resp).await),
                Err(e) => last = Some(e.into()),
            }
        }
        Err(last.unwrap()).with_context(|| format!("GET {url} failed"))
    }

    /// A postage batch of this node: whether it is usable and how long it lives; `None` if
    /// the node does not know it (never bought here, or expired and gone). Transport errors
    /// and server errors are retried.
    pub async fn batch(&self, id: &B256) -> Result<Option<BatchInfo>> {
        let url = self.url(&format!("stamps/{}", hex::encode(id)))?;
        let mut last = None;
        for attempt in 0..self.retries {
            backoff(attempt).await;
            match self.http.get(url.clone()).send().await {
                Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => return Ok(None),
                Ok(resp) if resp.status().is_success() => {
                    return resp
                        .json()
                        .await
                        .map(Some)
                        .context("parsing /stamps/{batch}");
                }
                Ok(resp) if !resp.status().is_server_error() => return Err(error_from(resp).await),
                Ok(resp) => last = Some(error_from(resp).await),
                Err(e) => last = Some(e.into()),
            }
        }
        Err(last.unwrap()).with_context(|| format!("GET {url} failed"))
    }

    /// Upload arbitrary bytes as a Swarm file (chunk tree); returns its root reference.
    pub async fn upload_bytes(&self, batch: &B256, data: Vec<u8>) -> Result<B256> {
        self.post_with_retry(self.url("bytes")?, batch, data, &[])
            .await
    }

    /// Upload bytes as a Swarm file without erasure coding (`Swarm-Redundancy-Level: 0`), so
    /// that the reference is the plain chunk tree's (`swarm::file::file_reference`). Bee
    /// 2.8.3 erasure-codes `/bytes` uploads unless told otherwise.
    pub async fn upload_file(&self, batch: &B256, data: Vec<u8>) -> Result<B256> {
        self.post_with_retry(
            self.url("bytes")?,
            batch,
            data,
            &[("Swarm-Redundancy-Level", "0")],
        )
        .await
    }

    /// Upload one content-addressed chunk in wire form (`span ‖ payload`); returns its address
    /// as reported by Bee.
    pub async fn upload_chunk(&self, batch: &B256, wire: Vec<u8>) -> Result<B256> {
        self.post_with_retry(self.url("chunks")?, batch, wire, &[])
            .await
    }

    /// Pins `reference` on this node (`POST /pins/{reference}`): Bee keeps the chunks it
    /// reaches from it (a manifest's files included) in its local store. Retried with the
    /// client's attempts and back-off, as a just uploaded chunk may still be on its way.
    pub async fn pin(&self, reference: &B256) -> Result<()> {
        let url = self.url(&format!("pins/{}", hex::encode(reference)))?;
        let mut last = String::new();
        for attempt in 0..self.retries {
            backoff(attempt).await;
            match self.http.post(url.clone()).send().await {
                Ok(r) if r.status().is_success() => return Ok(()),
                Ok(r) => last = format!("{} {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => last = format!("{:#}", anyhow::Error::from(e)),
            }
        }
        anyhow::bail!("POST {url} failed: {last}")
    }

    /// Upload a signed SOC; returns its address as reported by Bee.
    pub async fn upload_soc(&self, batch: &B256, owner: &Address, soc: &SignedSoc) -> Result<B256> {
        let path = format!(
            "soc/{}/{}?sig={}",
            hex::encode(owner),
            hex::encode(soc.identifier),
            hex::encode(soc.signature)
        );
        self.post_with_retry(self.url(&path)?, batch, soc.span_and_payload(), &[])
            .await
    }

    /// Upload a SOC as `GET /chunks` returns it (`identifier ‖ signature ‖ span ‖ payload`),
    /// keeping its span as it is (that of an intermediate chunk, say); returns its address.
    pub async fn upload_soc_wire(
        &self,
        batch: &B256,
        owner: &Address,
        wire: &[u8],
    ) -> Result<B256> {
        anyhow::ensure!(
            (32 + 65 + 8..=32 + 65 + 8 + super::bmt::CHUNK_SIZE).contains(&wire.len()),
            "SOC of {} bytes",
            wire.len()
        );
        let path = format!(
            "soc/{}/{}?sig={}",
            hex::encode(owner),
            hex::encode(&wire[..32]),
            hex::encode(&wire[32..97])
        );
        self.post_with_retry(self.url(&path)?, batch, wire[97..].to_vec(), &[])
            .await
    }

    async fn post_with_retry(
        &self,
        url: Url,
        batch: &B256,
        data: Vec<u8>,
        headers: &[(&str, &str)],
    ) -> Result<B256> {
        let mut last = None;
        for attempt in 0..RETRIES {
            backoff(attempt).await;
            let mut req = self
                .http
                .post(url.clone())
                .header("Swarm-Postage-Batch-Id", hex::encode(batch))
                .header("Swarm-Deferred-Upload", "false")
                .header("Content-Type", "application/octet-stream");
            for (name, value) in headers {
                req = req.header(*name, *value);
            }
            let sent = req.body(data.clone()).send().await;
            match sent {
                Ok(resp) if resp.status().is_success() => {
                    // The upload may already be stored; resending the same payload is
                    // harmless (content-addressed, or the same signed SOC), so a failure
                    // to read or parse the answer is retried like a transport error.
                    match read_capped(resp, UPLOAD_ANSWER_MAX).await {
                        Ok(body) => match serde_json::from_slice::<Reference>(&body) {
                            Ok(r) => return Ok(r.reference),
                            Err(e) => last = Some(anyhow::anyhow!("parsing upload answer: {e}")),
                        },
                        Err(e) => last = Some(e.into()),
                    }
                }
                Ok(resp) if !resp.status().is_server_error() => return Err(error_from(resp).await),
                Ok(resp) => last = Some(error_from(resp).await),
                Err(e) => last = Some(e.into()),
            }
        }
        Err(last.unwrap()).with_context(|| format!("POST {url} failed after {RETRIES} attempts"))
    }

    /// Raw chunk data at `address`. Retries briefly, since a freshly uploaded chunk may still
    /// be propagating to the node we read from.
    pub async fn get_chunk(&self, address: &B256) -> Result<Vec<u8>> {
        self.get_with_retry(&format!("chunks/{}", hex::encode(address)), 4096 + 105)
            .await
    }

    /// Download a Swarm file by root reference, refusing files larger than `max_len` bytes.
    pub async fn get_bytes(&self, reference: &B256, max_len: usize) -> Result<Vec<u8>> {
        self.get_with_retry(&format!("bytes/{}", hex::encode(reference)), max_len)
            .await
    }

    /// A chunk, or `None` when Bee does not have it: a 404, or Bee 2.8.3's 500 `read chunk
    /// failed`, which it answers for a chunk that does not exist and for one it cannot
    /// reach alike (measured on bee-factory, 2026-12-04). Retried like any 500 first.
    pub async fn get_chunk_if_any(&self, address: &B256) -> Result<Option<Vec<u8>>> {
        self.get_or_missing(
            &format!("chunks/{}", hex::encode(address)),
            4096 + 105,
            true,
        )
        .await
    }

    async fn get_with_retry(&self, path: &str, max_len: usize) -> Result<Vec<u8>> {
        match self.get_or_missing(path, max_len, false).await? {
            Some(body) => Ok(body),
            None => bail!("GET {} failed: 404 Not Found", self.url(path)?),
        }
    }

    /// `None` on a 404, and with `read_failed_is_missing` on a 500 `read chunk failed`.
    async fn get_or_missing(
        &self,
        path: &str,
        max_len: usize,
        read_failed_is_missing: bool,
    ) -> Result<Option<Vec<u8>>> {
        let url = self.url(path)?;
        let mut not_found = false;
        let mut last = String::new();
        for attempt in 0..self.retries {
            backoff(attempt).await;
            not_found = false;
            let resp = match self.http.get(url.clone()).send().await {
                Ok(r) => r,
                Err(e) => {
                    last = format!("{:#}", anyhow::Error::from(e));
                    continue;
                }
            };
            let status = resp.status();
            if status.is_success() {
                match read_capped(resp, max_len).await {
                    Ok(body) => return Ok(Some(body)),
                    // Oversized is the content's fault: retrying cannot help.
                    Err(ReadError::TooLarge(max)) => {
                        bail!("GET {url}: response exceeds {max} bytes")
                    }
                    // A reset or timeout mid-body: drop the partial body and retry.
                    Err(e @ ReadError::Transport(_)) => {
                        last = format!("{:#}", anyhow::Error::from(e));
                        continue;
                    }
                }
            }
            let body = error_body(resp).await;
            not_found = status.as_u16() == 404
                || (read_failed_is_missing
                    && status.as_u16() == 500
                    && body.contains("read chunk failed"));
            last = format!("{status}: {body}");
            if !(not_found || status.is_server_error()) {
                break;
            }
        }
        if not_found {
            return Ok(None);
        }
        bail!("GET {url} failed: {last}")
    }
}

#[derive(Debug)]
pub(crate) enum ReadError {
    TooLarge(usize),
    Transport(reqwest::Error),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::TooLarge(max) => write!(f, "response exceeds {max} bytes"),
            ReadError::Transport(_) => write!(f, "reading response"),
        }
    }
}

impl ReadError {
    /// The same error without the URL a transport error carries (issue 177: a beacon or RPC
    /// URL often holds a key).
    pub(crate) fn without_url(self) -> Self {
        match self {
            ReadError::Transport(e) => ReadError::Transport(e.without_url()),
            e => e,
        }
    }
}

/// A URL as error text shows it: without userinfo, query and fragment, where a hosted node's
/// key usually sits (issue 177). A key in a path segment is not recognised and stays.
pub(crate) fn shown_url(url: &reqwest::Url) -> String {
    let mut u = url.clone();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_query(None);
    u.set_fragment(None);
    u.to_string()
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::TooLarge(_) => None,
            ReadError::Transport(e) => Some(e),
        }
    }
}

/// Read a response body, refusing more than `max` bytes.
pub(crate) async fn read_capped(
    mut resp: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, ReadError> {
    let mut body = Vec::new();
    while let Some(part) = resp.chunk().await.map_err(ReadError::Transport)? {
        if body.len() + part.len() > max {
            return Err(ReadError::TooLarge(max));
        }
        body.extend_from_slice(&part);
    }
    Ok(body)
}

/// At most [`ERROR_BODY_MAX`] bytes of an error response's body, for a message; the rest is
/// never read (dropping the response closes the connection).
pub(crate) async fn error_body(mut resp: reqwest::Response) -> String {
    let mut body = Vec::new();
    while body.len() < ERROR_BODY_MAX {
        match resp.chunk().await {
            Ok(Some(part)) => {
                let take = part.len().min(ERROR_BODY_MAX - body.len());
                body.extend_from_slice(&part[..take]);
            }
            _ => break,
        }
    }
    String::from_utf8_lossy(&body).into_owned()
}

/// The error for a non-success response, with a bounded excerpt of its body.
async fn error_from(resp: reqwest::Response) -> anyhow::Error {
    let (url, status) = (resp.url().clone(), resp.status());
    anyhow::anyhow!("{url} returned {status}: {}", error_body(resp).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn has_token_says_whether_requests_carry_one() {
        let bee = Bee::new("http://127.0.0.1:1/".parse().unwrap()).unwrap();
        assert!(!bee.has_token());
        let bee = bee.with_token(Some("t")).unwrap();
        assert!(bee.has_token());
        assert!(!bee.with_token(Some(" ")).unwrap().has_token());
    }

    #[test]
    fn shown_urls_lose_userinfo_query_and_fragment() {
        let u = reqwest::Url::parse("https://k:pw@node.example:5052/api/?key=x#f").unwrap();
        assert_eq!(shown_url(&u), "https://node.example:5052/api/");
    }

    /// A purchase answered after the shared client's read timeout would have ended it, and
    /// a 4xx answer, which is a refusal.
    #[tokio::test]
    async fn a_purchase_waits_for_its_answer_and_tells_a_refusal() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for (delay, status, body) in [
                (
                    1500,
                    "201 Created",
                    format!(r#"{{"batchID":"{}"}}"#, hex::encode([7u8; 32])),
                ),
                (
                    0,
                    "400 Bad Request",
                    r#"{"message":"insufficient amount"}"#.to_string(),
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0u8; 8192]);
                std::thread::sleep(Duration::from_millis(delay));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let bee = Bee::new(url.parse().unwrap()).unwrap();
        // The shared client would give up after its read timeout; this one waits.
        let short = reqwest::Client::builder()
            .read_timeout(Duration::from_millis(500))
            .build()
            .unwrap();
        let bee = Bee { http: short, ..bee };
        let id = bee
            .buy_batch_within(1, 17, "t #1", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(id, B256::repeat_byte(7));
        let e = bee.buy_batch(1, 17, "t #2").await.unwrap_err();
        assert!(e.downcast_ref::<Refused>().is_some(), "{e:#}");
    }

    #[tokio::test]
    async fn only_bee_factory_has_a_default_batch() {
        use crate::addr::stamps::tests::serve as serve_json;
        let id = B256::repeat_byte(4);
        let list: &'static str = Box::leak(
            format!(
                r#"{{"stamps":[{{"batchID":"{}","usable":true,"batchTTL":5,"immutableFlag":true}}]}}"#,
                hex::encode(id)
            )
            .into_boxed_str(),
        );
        let bee = Bee::new(serve_json(vec![Some(r#"{"chainID":1337}"#), Some(list)])).unwrap();
        assert_eq!(bee.default_batch("x").await.unwrap(), id);
        for (answer, says) in [
            (
                Some(r#"{"chainID":100}"#),
                "not bee-factory (GET /wallet chainID: 100)",
            ),
            (
                Some(r#"{"chainID":31337}"#),
                "not bee-factory (GET /wallet chainID: 31337)",
            ),
            (None, "could not be asked whether it is bee-factory"),
            (Some("500"), "could not be asked whether it is bee-factory"),
        ] {
            let bee = Bee::new(serve_json(vec![answer])).unwrap().with_retries(1);
            let e = format!(
                "{:#}",
                bee.default_batch("x needs --batch").await.unwrap_err()
            );
            assert!(e.starts_with("x needs --batch") && e.contains(says), "{e}");
        }
    }

    /// A local HTTP server answering its n-th connection with `responses[n]` (raw bytes),
    /// then closing it — mid-body when the body is shorter than its Content-Length.
    fn serve(responses: Vec<Vec<u8>>) -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        std::thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&response);
            }
        });
        url
    }

    fn http(status: &str, content_length: usize, body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    /// Bee 2.8.3 answers a chunk it does not have with 500 `read chunk failed`: a miss for
    /// `get_chunk_if_any`, unlike any other 500.
    #[tokio::test]
    async fn read_chunk_failed_is_a_miss() {
        let failed = br#"{"code":500,"message":"read chunk failed"}"#;
        let bee = Bee::new(serve(vec![http(
            "500 Internal Server Error",
            failed.len(),
            failed,
        )]))
        .unwrap()
        .with_retries(1);
        assert_eq!(bee.get_chunk_if_any(&B256::ZERO).await.unwrap(), None);
        let bee = Bee::new(serve(vec![http("404 Not Found", 2, b"{}")]))
            .unwrap()
            .with_retries(1);
        assert_eq!(bee.get_chunk_if_any(&B256::ZERO).await.unwrap(), None);
        let other = br#"{"code":500,"message":"internal error"}"#;
        let bee = Bee::new(serve(vec![http(
            "500 Internal Server Error",
            other.len(),
            other,
        )]))
        .unwrap()
        .with_retries(1);
        assert!(bee.get_chunk_if_any(&B256::ZERO).await.is_err());
        let bee = Bee::new(serve(vec![http(
            "500 Internal Server Error",
            failed.len(),
            failed,
        )]))
        .unwrap()
        .with_retries(1);
        assert!(
            bee.get_chunk(&B256::ZERO).await.is_err(),
            "get_chunk keeps failing"
        );
    }

    #[tokio::test]
    async fn error_body_is_bounded() {
        let huge = vec![b'x'; 1 << 20];
        let bee = Bee::new(serve(vec![http("400 Bad Request", huge.len(), &huge)])).unwrap();
        let err = bee
            .get_bytes(&B256::ZERO, 16)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("400"), "{err}");
        assert!(
            err.len() < ERROR_BODY_MAX + 300,
            "message is {} bytes",
            err.len()
        );
    }

    #[tokio::test]
    async fn download_cut_mid_body_is_retried() {
        // The first answer promises 10 bytes and closes after 3; the retry gets all of them.
        let bee = Bee::new(serve(vec![
            http("200 OK", 10, b"abc"),
            http("200 OK", 10, b"0123456789"),
        ]))
        .unwrap();
        assert_eq!(bee.get_bytes(&B256::ZERO, 64).await.unwrap(), b"0123456789");
    }

    #[tokio::test]
    async fn retry_error_keeps_its_cause() {
        // Every answer is cut mid-body: the final error must say more than reqwest's top line.
        let cut = || http("200 OK", 10, b"abc");
        let bee = Bee::new(serve((0..RETRIES).map(|_| cut()).collect())).unwrap();
        let err = bee
            .get_bytes(&B256::ZERO, 64)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("reading response: "), "{err}");
        assert!(err.matches(": ").count() >= 3, "no cause chain in: {err}");
    }

    #[tokio::test]
    async fn oversized_download_fails_without_retry() {
        // One answer only: a retry would find no server and fail with another error.
        let bee = Bee::new(serve(vec![http("200 OK", 100, &[0u8; 100])])).unwrap();
        let err = bee
            .get_bytes(&B256::ZERO, 10)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("exceeds 10 bytes"), "{err}");
    }

    #[tokio::test]
    async fn upload_answer_cut_mid_body_is_retried() {
        let answer = format!(
            "{{\"reference\":\"{}\"}}",
            hex::encode(B256::repeat_byte(7))
        );
        let bee = Bee::new(serve(vec![
            http("201 Created", answer.len(), &answer.as_bytes()[..5]),
            http("201 Created", answer.len(), answer.as_bytes()),
        ]))
        .unwrap();
        let got = bee
            .upload_bytes(&B256::ZERO, b"data".to_vec())
            .await
            .unwrap();
        assert_eq!(got, B256::repeat_byte(7));
    }
}
