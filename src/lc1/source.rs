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

use crate::swarm::bee::{ReadError, error_body, read_capped, shown_url};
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

/// A response's content type, `none` without one.
fn content_type(resp: &reqwest::Response) -> String {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("none")
        .to_string()
}

/// A beacon node's REST API.
pub struct BeaconApi {
    http: reqwest::Client,
    base: String,
    /// `base` as error text shows it ([`shown_url`]).
    shown: String,
}

impl BeaconApi {
    pub fn new(base: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()?;
        let base = base.trim_end_matches('/').to_string();
        let shown = match reqwest::Url::parse(&base) {
            // A path is appended to the base as text: a query or a fragment would swallow it.
            Ok(u) if u.query().is_some() || u.fragment().is_some() => anyhow::bail!(
                "a beacon node URL with a query or a fragment ({} and more): pass a key another \
                 way",
                shown_url(&u)
            ),
            Ok(u) => shown_url(&u).trim_end_matches('/').to_string(),
            Err(_) => "(the beacon node)".to_string(),
        };
        Ok(BeaconApi { http, base, shown })
    }

    async fn get(&self, path: &str, accept: &'static str) -> Result<reqwest::Response> {
        let url = format!("{}{path}", self.base);
        // The URL as given may hold a key: errors show it without userinfo and query.
        let shown = format!("{}{path}", self.shown);
        let resp = self
            .http
            .get(&url)
            .header(ACCEPT, HeaderValue::from_static(accept))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("GET {shown}"))?;
        let status = resp.status();
        if !status.is_success() {
            // The status stays typed below the message, so that a caller can tell an answer
            // that may change from one that will not ([`HttpStatus::transient`]).
            let body = error_body(resp).await;
            return Err(
                anyhow::Error::new(HttpStatus(status, body)).context(format!("GET {shown}"))
            );
        }
        Ok(resp)
    }

    async fn ssz(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        let resp = self.get(path, SSZ).await?;
        let kind = content_type(&resp);
        ensure!(
            kind.starts_with(SSZ),
            "{path}: the node answered with {kind}, not SSZ"
        );
        read_capped(resp, max)
            .await
            .map_err(ReadError::without_url)
            .with_context(|| format!("GET {path}"))
    }

    async fn data(&self, path: &str) -> Result<Value> {
        let resp = self.get(path, "application/json").await?;
        let body = read_capped(resp, JSON_MAX)
            .await
            .map_err(ReadError::without_url)
            .with_context(|| format!("GET {path}"))?;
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
        let path =
            format!("/eth/v1/beacon/light_client/updates?start_period={start}&count={count}");
        let resp = self.get(&path, SSZ).await?;
        let json = !content_type(&resp).starts_with(SSZ);
        // JSON is some 2.2 times the SSZ; room for one update more than asked (`asked_for`).
        let cap = (OBJECT_MAX + 12) * (count as usize + 1) * if json { 3 } else { 1 };
        let body = read_capped(resp, cap)
            .await
            .map_err(ReadError::without_url)
            .with_context(|| format!("GET {path}"))?;
        if json {
            // Caplin answers this route in JSON only (docs/lc1-postage.md, *Sources*).
            let mut v: Value = serde_json::from_slice(&body)
                .with_context(|| format!("GET {path}: not SSZ, nor JSON"))?;
            // Only the first `count` are encoded: one extra update never fails the answer.
            let list = v
                .as_array_mut()
                .with_context(|| format!("GET {path}: the updates answer is not a list"))?;
            let n = asked_for(list.len(), count).with_context(|| format!("GET {path}"))?;
            list.truncate(n);
            return super::json_ssz::updates(&v).with_context(|| format!("GET {path}"));
        }
        let mut updates = split_updates(&body)?;
        let n = asked_for(updates.len(), count).with_context(|| format!("GET {path}"))?;
        updates.truncate(n);
        Ok(updates)
    }

    pub async fn finality_update(&self) -> Result<Vec<u8>> {
        self.ssz("/eth/v1/beacon/light_client/finality_update", OBJECT_MAX)
            .await
    }

    pub async fn optimistic_update(&self) -> Result<Vec<u8>> {
        self.ssz("/eth/v1/beacon/light_client/optimistic_update", OBJECT_MAX)
            .await
    }

    /// The root of the node's finalized beacon block.
    pub async fn finalized_root(&self) -> Result<B256> {
        let d = self.data("/eth/v1/beacon/headers/finalized").await?;
        d.get("root")
            .and_then(|r| r.as_str())
            .context("no root in the finalized header")?
            .parse()
            .context("the finalized header's root")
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
/// can tell an outage ([`HttpStatus::transient`]) from an answer that will not change.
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

/// How many of `served` updates to keep for the `count` periods asked for. Caplin answers
/// one period more than asked once the next period has begun (2026-12-09, Gnosis Chain,
/// period 3852: the updates of 3852 and 3853 for `count=1`), and leaves out a period it has
/// no update of (after a restart, the next period's update alone). So when it has the
/// update of the period asked for, it comes first; position alone does not say which period
/// an update is of, which `Verifier::apply_update` checks where it is applied.
fn asked_for(served: usize, count: u64) -> Result<usize> {
    ensure!(
        served as u64 <= count + 1,
        "{served} updates for {count} periods"
    );
    if served as u64 > count {
        tracing::debug!("{served} updates served for {count} periods: the last one dropped");
    }
    Ok(served.min(count as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn errors_show_the_url_without_its_key() {
        // A port nothing listens on: the request fails before any answer.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let api = BeaconApi::new(&format!("http://user:secret-pw@127.0.0.1:{port}/v1/")).unwrap();
        let err = format!("{:#}", api.finalized_root().await.unwrap_err());
        assert!(!err.contains("secret"), "{err}");
        assert!(
            err.contains(&format!("GET http://127.0.0.1:{port}/v1/")),
            "{err}"
        );
        // A query is refused, and the refusal shows no key either.
        let e = format!(
            "{:#}",
            BeaconApi::new("http://127.0.0.1:1/v1/?apikey=secret-key")
                .err()
                .unwrap()
        );
        assert!(e.contains("with a query") && !e.contains("secret"), "{e}");
        let e = format!(
            "{:#}",
            BeaconApi::new("http://127.0.0.1:1/v1/#key=secret")
                .err()
                .unwrap()
        );
        assert!(e.contains("a fragment") && !e.contains("secret"), "{e}");
    }

    /// A beacon node answering the updates route with `body` as `content_type`.
    async fn answering(content_type: &'static str, body: Vec<u8>) -> BeaconApi {
        use axum::http::header;
        use axum::response::IntoResponse;
        let app = axum::Router::new().route(
            "/eth/v1/beacon/light_client/updates",
            axum::routing::get(move || {
                let body = body.clone();
                async move { ([(header::CONTENT_TYPE, content_type)], body).into_response() }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        BeaconApi::new(&url).unwrap()
    }

    /// The answer that stalled the Gnosis writer on 2026-12-09: Caplin's JSON with the
    /// update asked for and one more, here one that does not even encode.
    #[tokio::test]
    async fn caplins_answer_with_the_next_period_too() {
        let file = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/lc1/gnosis/update.json"
        ))
        .unwrap();
        let fixture: Value = serde_json::from_slice(&file).unwrap();
        let want = super::super::json_ssz::updates(&fixture).unwrap();
        let mut list = fixture.as_array().unwrap().clone();
        list.push(serde_json::json!({ "data": {} }));
        let two = serde_json::to_vec(&list).unwrap();
        let api = answering("application/json", two).await;
        assert_eq!(api.updates(3852, 1).await.unwrap(), want);
        list.push(serde_json::json!({ "data": {} }));
        let three = serde_json::to_vec(&list).unwrap();
        let api = answering("application/json", three).await;
        let err = api.updates(3852, 1).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("3 updates for 1 periods"),
            "{err:#}"
        );
    }

    /// The same in SSZ: two framed updates for `count=1`, the first kept.
    #[tokio::test]
    async fn an_ssz_answer_with_one_more_keeps_the_first() {
        let frame = |u: &[u8]| {
            let mut b = ((u.len() + 4) as u64).to_le_bytes().to_vec();
            b.extend_from_slice(&[0; 4]);
            b.extend_from_slice(u);
            b
        };
        let (a, b) = (vec![1u8; 40], vec![2u8; 40]);
        let mut body = frame(&a);
        body.extend(frame(&b));
        let api = answering("application/octet-stream", body).await;
        let got = api.updates(3852, 1).await.unwrap();
        assert_eq!(got, vec![a]);
    }

    #[test]
    fn caplins_extra_period_is_dropped() {
        assert_eq!(asked_for(1, 1).unwrap(), 1);
        assert_eq!(asked_for(0, 1).unwrap(), 0);
        // The update of the next period too: dropped.
        assert_eq!(asked_for(2, 1).unwrap(), 1);
        assert_eq!(asked_for(3, 2).unwrap(), 2);
        // More than one extra is no such answer.
        assert!(asked_for(3, 1).is_err());
    }

    #[test]
    fn a_5xx_or_no_answer_is_transient() {
        let e = |code: u16| {
            anyhow::Error::new(HttpStatus(
                reqwest::StatusCode::from_u16(code).unwrap(),
                String::new(),
            ))
            .context("GET …")
        };
        assert!(HttpStatus::transient(&e(503)));
        assert!(HttpStatus::transient(&e(429)));
        assert!(!HttpStatus::transient(&e(404)));
        assert!(!HttpStatus::transient(&anyhow::anyhow!("bad spec")));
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
}
