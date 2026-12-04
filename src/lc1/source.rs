//! Where lc1's objects come from: a beacon node's light-client API, and Lodestar's
//! `historical_summaries` endpoint ([docs/lc1.md](../../docs/lc1.md), *Sources*).
//!
//! Nothing here is trusted. This module fetches and frames; the light-client verifier
//! decides what is published.

use std::time::Duration;

use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use reqwest::header::{ACCEPT, HeaderValue};

pub use ethswarm_verify::chain::ChainSpec;
pub use ethswarm_verify::lc1::split_updates;

use crate::swarm::bee::{ReadError, error_body, read_capped};
use serde_json::Value;

const SSZ: &str = "application/octet-stream";

// The most bytes read for one light-client object. The node is untrusted, so no body is
// read whole.
use ethswarm_verify::lc1::record::OBJECT_MAX;
/// The most period updates asked for in one request.
const UPDATES_MAX: u64 = 128;
/// The most bytes of a JSON answer: the chain spec is about 9 KB; the summaries are under
/// 200 bytes an entry, one entry a period (1,169 on mainnet in 2026), so 16 MiB is centuries.
const JSON_MAX: usize = 16 << 20;

/// `historical_summaries` of one state with its branch, as Lodestar serves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSummaries {
    pub slot: u64,
    pub summaries: Vec<(B256, B256)>,
    pub branch: Vec<B256>,
}

impl StateSummaries {
    /// Reads the `data` object of Lodestar's `historical_summaries` endpoint.
    pub fn from_json(data: &Value) -> Result<Self> {
        let root = |v: &Value| -> Result<B256> {
            v.as_str()
                .context("a root is not a string")?
                .parse()
                .context("a root is not 32 bytes of hex")
        };
        let slot = data
            .get("slot")
            .and_then(Value::as_str)
            .context("slot missing")?
            .parse()?;
        let summaries = data
            .get("historical_summaries")
            .and_then(Value::as_array)
            .context("historical_summaries missing")?
            .iter()
            .map(|e| {
                Ok((
                    root(&e["block_summary_root"])?,
                    root(&e["state_summary_root"])?,
                ))
            })
            .collect::<Result<_>>()?;
        let branch = data
            .get("proof")
            .and_then(Value::as_array)
            .context("proof missing")?
            .iter()
            .map(root)
            .collect::<Result<_>>()?;
        Ok(StateSummaries {
            slot,
            summaries,
            branch,
        })
    }
}

/// A body that could not be read: cut off or timed out is no answer, too large is the
/// content's.
fn body_error(path: &str, e: ReadError) -> anyhow::Error {
    let message = format!("GET {path}");
    match e {
        ReadError::Transport(_) => anyhow::Error::new(e).context(NoAnswer(message)),
        ReadError::TooLarge(_) => anyhow::Error::new(e).context(message),
    }
}

/// The beacon node was not reached, or answered a request with an error status.
#[derive(Debug)]
pub struct NoAnswer(String);

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoAnswer {}

/// A beacon node's REST API.
pub struct BeaconApi {
    http: reqwest::Client,
    base: String,
}

impl BeaconApi {
    pub fn new(base: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(BeaconApi {
            http,
            base: base.trim_end_matches('/').to_string(),
        })
    }

    /// A request the node could not be reached for or answered with an error status is a
    /// [`NoAnswer`]: what an outage looks like, unlike an answer that does not verify. It
    /// names the cause in the error chain; lc1's stall count does not depend on it (any
    /// failure but [`super::verify::NotNewEnough`] counts).
    async fn get(&self, path: &str, accept: &'static str) -> Result<reqwest::Response> {
        let url = format!("{}{path}", self.base);
        let resp = match self
            .http
            .get(&url)
            .header(ACCEPT, HeaderValue::from_static(accept))
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(e) => {
                return Err(anyhow::Error::new(e).context(NoAnswer(format!("GET {url}"))));
            }
        };
        let status = resp.status();
        if !status.is_success() {
            // The status stays typed below the outage marker, so that a caller can tell a
            // route the node does not serve ([`HttpStatus::unserved`]).
            let body = error_body(resp).await;
            return Err(anyhow::Error::new(HttpStatus(status, body))
                .context(NoAnswer(format!("GET {url}"))));
        }
        Ok(resp)
    }

    async fn ssz(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        let resp = self.get(path, SSZ).await?;
        let kind = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("none")
            .to_string();
        ensure!(
            kind.starts_with(SSZ),
            "{path}: the node answered with {kind}, not SSZ"
        );
        read_capped(resp, max)
            .await
            .map_err(|e| body_error(path, e))
    }

    async fn data(&self, path: &str) -> Result<Value> {
        let resp = self.get(path, "application/json").await?;
        let body = read_capped(resp, JSON_MAX)
            .await
            .map_err(|e| body_error(path, e))?;
        let mut v: Value = serde_json::from_slice(&body).with_context(|| format!("GET {path}"))?;
        Ok(v.get_mut("data").context("no data in the response")?.take())
    }

    pub async fn chain_spec(&self) -> Result<ChainSpec> {
        let config = self.data("/eth/v1/config/spec").await?;
        let genesis = self.data("/eth/v1/beacon/genesis").await?;
        ChainSpec::from_json(&config, &genesis)
    }

    /// The best `LightClientUpdate` of each period from `start`, as SSZ.
    pub async fn updates(&self, start: u64, count: u64) -> Result<Vec<Vec<u8>>> {
        ensure!(
            (1..=UPDATES_MAX).contains(&count),
            "{count} updates in one request, at most {UPDATES_MAX}"
        );
        let body = self
            .ssz(
                &format!("/eth/v1/beacon/light_client/updates?start_period={start}&count={count}"),
                (OBJECT_MAX + 12) * count as usize,
            )
            .await?;
        split_updates(&body)
    }

    pub async fn finality_update(&self) -> Result<Vec<u8>> {
        self.ssz("/eth/v1/beacon/light_client/finality_update", OBJECT_MAX)
            .await
    }

    pub async fn bootstrap(&self, block_root: &B256) -> Result<Vec<u8>> {
        self.ssz(
            &format!("/eth/v1/beacon/light_client/bootstrap/{block_root}"),
            OBJECT_MAX,
        )
        .await
    }

    /// Lodestar only: `historical_summaries` of the state `state_id` (a slot, a state root,
    /// `finalized`) with the branch to its state root.
    pub async fn historical_summaries(&self, state_id: &str) -> Result<StateSummaries> {
        let data = self
            .data(&format!(
                "/eth/v1/lodestar/states/{state_id}/historical_summaries"
            ))
            .await?;
        StateSummaries::from_json(&data)
    }
}

/// A beacon node's answer other than success, kept typed in the error chain so that a caller
/// can tell a route the node does not serve ([`HttpStatus::unserved`]) from one that failed.
#[derive(Debug)]
pub struct HttpStatus(pub reqwest::StatusCode, pub String);

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)?;
        if !self.1.is_empty() {
            write!(f, " {}", self.1)?;
        }
        Ok(())
    }
}

impl std::error::Error for HttpStatus {}

impl HttpStatus {
    /// Whether `e` says the node has no such route: 405 or 501, or a 404 with one of the
    /// unknown-route answers of the clients (no body: Nimbus; "Route GET:… not found":
    /// Lodestar; "NOT_FOUND": Lighthouse; "Not found": Teku; "404 page not found": Prysm). Any
    /// other 404 (a state not available yet, a proxy's page) is not.
    pub fn unserved(e: &anyhow::Error) -> bool {
        e.chain().any(|c| {
            c.downcast_ref::<Self>()
                .is_some_and(|s| match s.0.as_u16() {
                    405 | 501 => true,
                    404 => {
                        let body = s.1.trim();
                        let message = serde_json::from_str::<Value>(body)
                            .ok()
                            .and_then(|v| v.get("message")?.as_str().map(str::to_owned));
                        let message = message.as_deref().unwrap_or(body).trim();
                        message.is_empty()
                            || (message.starts_with("Route ") && message.ends_with(" not found"))
                            || matches!(message, "NOT_FOUND" | "Not found" | "404 page not found")
                    }
                    _ => false,
                })
        })
    }

    /// Whether `e` may pass on a retry: a 5xx or 429 answer, or none (a timeout, a refused
    /// connection, a request or a body cut off). A bad URL or a decoding error is not.
    pub fn transient(e: &anyhow::Error) -> bool {
        e.chain().any(|c| {
            let status = |s: reqwest::StatusCode| s.is_server_error() || s.as_u16() == 429;
            c.downcast_ref::<Self>().is_some_and(|s| status(s.0))
                || c.downcast_ref::<reqwest::Error>()
                    .is_some_and(|e| match e.status() {
                        Some(s) => status(s),
                        None => e.is_timeout() || e.is_connect() || e.is_request() || e.is_body(),
                    })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unserved_route_is_told_from_a_missing_state() {
        let e = |code: u16, body: &str| {
            anyhow::Error::new(HttpStatus(
                reqwest::StatusCode::from_u16(code).unwrap(),
                body.into(),
            ))
            .context("GET …")
        };
        assert!(HttpStatus::unserved(&e(404, "")));
        assert!(HttpStatus::unserved(&e(
            404,
            r#"{"code":404,"message":"Route GET:/eth/v1/x not found"}"#
        )));
        assert!(HttpStatus::unserved(&e(405, "")));
        assert!(HttpStatus::unserved(&e(
            404,
            r#"{"code":404,"message":"NOT_FOUND"}"#
        )));
        assert!(HttpStatus::unserved(&e(404, "404 page not found")));
        // A proxy's own page is not one of them.
        assert!(!HttpStatus::unserved(&e(404, "Not Found")));
        assert!(!HttpStatus::unserved(&e(
            404,
            r#"{"code":404,"message":"NOT_FOUND: beacon state for slot 1"}"#
        )));
        assert!(!HttpStatus::unserved(&e(404, "<html>404 Not Found</html>")));
        assert!(HttpStatus::transient(&e(503, "")));
        assert!(!HttpStatus::transient(&e(404, "")));
        assert!(!HttpStatus::transient(&anyhow::anyhow!("bad spec")));
        assert!(!HttpStatus::unserved(&e(
            404,
            r#"{"message":"State not found"}"#
        )));
        assert!(!HttpStatus::unserved(&e(500, "")));
        assert!(!HttpStatus::unserved(&anyhow::anyhow!(
            "connection refused"
        )));
    }

    #[test]
    fn reads_lodestar_summaries() {
        let data = serde_json::json!({
            "slot": "15788992",
            "historical_summaries": [{
                "block_summary_root": format!("{}", B256::repeat_byte(1)),
                "state_summary_root": format!("{}", B256::repeat_byte(2)),
            }],
            "proof": [format!("{}", B256::repeat_byte(3))],
        });
        let s = StateSummaries::from_json(&data).unwrap();
        assert_eq!(s.slot, 15_788_992);
        assert_eq!(
            s.summaries,
            vec![(B256::repeat_byte(1), B256::repeat_byte(2))]
        );
        assert_eq!(s.branch, vec![B256::repeat_byte(3)]);
        assert!(StateSummaries::from_json(&serde_json::json!({"slot": "1"})).is_err());
    }

    /// A node that is down and one that answers with an error status are both no answer
    /// (what counts toward a stalled lc1 run); an answer that is not SSZ is not.
    #[tokio::test]
    async fn an_outage_is_no_answer() {
        let down = BeaconApi::new("http://127.0.0.1:9").unwrap();
        let e = down.finality_update().await.unwrap_err();
        assert!(e.is::<NoAnswer>(), "{e:#}");

        let app = axum::Router::new()
            .route(
                "/eth/v1/beacon/light_client/finality_update",
                axum::routing::get(|| async {
                    (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "no")
                }),
            )
            .route(
                "/eth/v1/beacon/light_client/bootstrap/{root}",
                axum::routing::get(|| async { "json, not ssz" }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = BeaconApi::new(&url).unwrap();
        let e = api.finality_update().await.unwrap_err();
        assert!(e.is::<NoAnswer>(), "{e:#}");
        let e = api.bootstrap(&B256::ZERO).await.unwrap_err();
        assert!(!e.is::<NoAnswer>(), "{e:#}");
    }
}
