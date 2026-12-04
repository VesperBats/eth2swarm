//! Where lc1's objects come from: a beacon node's light-client API, and Lodestar's
//! `historical_summaries` endpoint ([docs/lc1.md](../../docs/lc1.md), *Sources*).
//!
//! Nothing here is trusted. This module fetches and frames; the light-client verifier
//! decides what is published.

use std::time::Duration;

use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use reqwest::header::{ACCEPT, HeaderValue};

use crate::swarm::bee::{error_body, read_capped};
use serde_json::Value;

const SSZ: &str = "application/octet-stream";

/// The most bytes read for one light-client object: an update or a bootstrap is about
/// 27 KB, a finality update about 2 KB. The node is untrusted, so no body is read whole.
pub(crate) const OBJECT_MAX: usize = 1 << 16;
/// The most period updates asked for in one request.
const UPDATES_MAX: u64 = 128;
/// The most bytes of a JSON answer: the chain spec is about 9 KB; the summaries are under
/// 200 bytes an entry, one entry a period (1,169 on mainnet in 2026), so 16 MiB is centuries.
const JSON_MAX: usize = 16 << 20;

/// The consensus forks in order. A name not listed (a fork newer than this code) ranks
/// after all of them.
const FORK_ORDER: [&str; 9] = [
    "GENESIS",
    "ALTAIR",
    "BELLATRIX",
    "CAPELLA",
    "DENEB",
    "ELECTRA",
    "FULU",
    "GLOAS",
    "HEZE",
];

fn fork_rank(name: &str) -> usize {
    FORK_ORDER
        .iter()
        .position(|n| *n == name)
        .unwrap_or(FORK_ORDER.len())
}

/// The chain parameters lc1 needs, from `/eth/v1/config/spec` and `/eth/v1/beacon/genesis`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainSpec {
    /// The execution chain ID (`DEPOSIT_CHAIN_ID`), the `<chain>` of the identifiers.
    pub chain_id: u64,
    pub genesis_time: u64,
    pub seconds_per_slot: u64,
    pub slots_per_epoch: u64,
    pub epochs_per_period: u64,
    /// `(epoch, fork version)` of every scheduled fork, by epoch, genesis first.
    pub forks: Vec<(u64, [u8; 4])>,
    /// The epoch of Capella, where `historical_summaries` begin.
    pub capella_epoch: u64,
    /// The epoch of Gloas, if scheduled: light-client objects change shape there.
    pub gloas_epoch: Option<u64>,
    /// Part of every signing domain.
    pub genesis_validators_root: B256,
}

impl ChainSpec {
    /// Reads the parameters from the `data` objects of the two endpoints.
    pub fn from_json(config: &Value, genesis: &Value) -> Result<Self> {
        let num = |v: &Value, k: &str| -> Result<u64> {
            v.get(k)
                .and_then(Value::as_str)
                .with_context(|| format!("{k} missing"))?
                .parse()
                .with_context(|| format!("{k} is not a number"))
        };
        let version = |k: &str| -> Result<[u8; 4]> {
            let s = config
                .get(k)
                .and_then(Value::as_str)
                .with_context(|| format!("{k} missing"))?;
            let b = alloy::hex::decode(s).with_context(|| format!("{k} is not hex"))?;
            b.try_into()
                .map_err(|_| anyhow::anyhow!("{k} is not 4 bytes"))
        };
        let mut forks = vec![(0, version("GENESIS_FORK_VERSION")?, "GENESIS".to_string())];
        let mut capella_epoch = None;
        let mut gloas_epoch = None;
        for (key, _) in config.as_object().context("config is not an object")? {
            let Some(name) = key.strip_suffix("_FORK_EPOCH") else {
                continue;
            };
            let epoch = num(config, key)?;
            if name == "CAPELLA" {
                capella_epoch = Some(epoch);
            }
            if name == "GLOAS" && epoch != u64::MAX {
                gloas_epoch = Some(epoch);
            }
            if epoch != u64::MAX {
                forks.push((
                    epoch,
                    version(&format!("{name}_FORK_VERSION"))?,
                    name.to_string(),
                ));
            }
        }
        // Forks scheduled at one epoch (a testnet starting in a later fork): the latest in the
        // fork order wins, whatever its version bytes.
        forks.sort_by_key(|(epoch, _, name)| (*epoch, fork_rank(name)));
        forks.reverse();
        forks.dedup_by_key(|(epoch, _, _)| *epoch);
        forks.reverse();
        let forks = forks.into_iter().map(|(e, v, _)| (e, v)).collect();
        let spec = ChainSpec {
            chain_id: num(config, "DEPOSIT_CHAIN_ID")?,
            genesis_time: num(genesis, "genesis_time")?,
            seconds_per_slot: num(config, "SECONDS_PER_SLOT")?,
            slots_per_epoch: num(config, "SLOTS_PER_EPOCH")?,
            epochs_per_period: num(config, "EPOCHS_PER_SYNC_COMMITTEE_PERIOD")?,
            forks,
            capella_epoch: capella_epoch.context("CAPELLA_FORK_EPOCH missing")?,
            gloas_epoch,
            genesis_validators_root: genesis
                .get("genesis_validators_root")
                .and_then(Value::as_str)
                .context("genesis_validators_root missing")?
                .parse()
                .context("genesis_validators_root is not 32 bytes of hex")?,
        };
        ensure!(
            spec.seconds_per_slot > 0 && spec.slots_per_epoch > 0 && spec.epochs_per_period > 0,
            "a zero slot, epoch or period length"
        );
        // The node's numbers are untrusted: a period of more than u64 slots would overflow
        // in `slots_per_period`, and a wrapped product could be 0.
        ensure!(
            spec.slots_per_epoch
                .checked_mul(spec.epochs_per_period)
                .is_some(),
            "{} slots per epoch times {} epochs per period overflows",
            spec.slots_per_epoch,
            spec.epochs_per_period
        );
        // `historical_summaries` grows one entry per SLOTS_PER_HISTORICAL_ROOT slots; the
        // count a summaries record must have (period minus Capella's period) holds only if
        // that is the sync-committee period's length, as on mainnet, Gnosis and minimal.
        let historical_root = num(config, "SLOTS_PER_HISTORICAL_ROOT")?;
        ensure!(
            historical_root == spec.slots_per_period(),
            "SLOTS_PER_HISTORICAL_ROOT is {historical_root}, a sync-committee period {} slots: \
             lc1's summaries count assumes they are equal",
            spec.slots_per_period()
        );
        Ok(spec)
    }

    pub fn slots_per_period(&self) -> u64 {
        self.slots_per_epoch * self.epochs_per_period
    }

    pub fn epoch_of(&self, slot: u64) -> u64 {
        slot / self.slots_per_epoch
    }

    pub fn period_of(&self, slot: u64) -> u64 {
        slot / self.slots_per_period()
    }

    /// Whether `slot` is in Gloas, whose summaries records are not specified yet.
    pub fn is_gloas(&self, slot: u64) -> bool {
        self.gloas_epoch
            .is_some_and(|gloas| self.epoch_of(slot) >= gloas)
    }

    /// The period where `historical_summaries` entry 0 belongs.
    pub fn capella_period(&self) -> u64 {
        self.capella_epoch / self.epochs_per_period
    }

    /// The fork version in force at `slot`: the one lc1 objects about that slot use.
    pub fn fork_version_at(&self, slot: u64) -> [u8; 4] {
        let epoch = self.epoch_of(slot);
        self.forks
            .iter()
            .rev()
            .find(|(e, _)| *e <= epoch)
            .map(|(_, v)| *v)
            .expect("the genesis fork starts at epoch 0")
    }

    /// The wall-clock slot at unix time `now`, or `None` before genesis.
    pub fn slot_at(&self, now: u64) -> Option<u64> {
        now.checked_sub(self.genesis_time)
            .map(|s| s / self.seconds_per_slot)
    }
}

/// Splits the SSZ body of `/eth/v1/beacon/light_client/updates`: each update is
/// `length (u64 LE) ‖ fork digest (4) ‖ SSZ`, where `length` counts the digest and the SSZ.
pub fn split_updates(mut body: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    while !body.is_empty() {
        ensure!(body.len() >= 12, "updates response truncated");
        let len = u64::from_le_bytes(body[..8].try_into()?) as usize;
        ensure!(
            len > 4 && body.len() - 8 >= len,
            "updates response: a chunk of {len} bytes"
        );
        out.push(body[12..8 + len].to_vec());
        body = &body[8 + len..];
    }
    Ok(out)
}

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

    async fn get(&self, path: &str, accept: &'static str) -> Result<reqwest::Response> {
        let url = format!("{}{path}", self.base);
        let resp = self
            .http
            .get(&url)
            .header(ACCEPT, HeaderValue::from_static(accept))
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("GET {url}: {status} {}", error_body(resp).await);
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
            .with_context(|| format!("GET {path}"))
    }

    async fn data(&self, path: &str) -> Result<Value> {
        let resp = self.get(path, "application/json").await?;
        let body = read_capped(resp, JSON_MAX)
            .await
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

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/testdata/lc1/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn mainnet() -> ChainSpec {
        let config: Value = serde_json::from_slice(&testdata("spec-mainnet.json")).unwrap();
        let genesis = serde_json::json!({
            "genesis_time": "1606824023",
            "genesis_validators_root": "0x4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95",
        });
        ChainSpec::from_json(&config["data"], &genesis).unwrap()
    }

    #[test]
    fn mainnet_spec() {
        let s = mainnet();
        assert_eq!(s.chain_id, 1);
        assert_eq!(s.slots_per_period(), 8192);
        assert_eq!(s.capella_period(), 758);
        assert_eq!(s.fork_version_at(0), [0, 0, 0, 0]);
        // Altair from epoch 74,240; Fulu from 411,392; Gloas unscheduled.
        assert_eq!(s.fork_version_at(74_240 * 32 - 1), [0, 0, 0, 0]);
        assert_eq!(s.fork_version_at(74_240 * 32), [1, 0, 0, 0]);
        assert_eq!(s.fork_version_at(15_788_992), [6, 0, 0, 0]);
        assert_eq!(s.forks.last(), Some(&(411_392, [6, 0, 0, 0])));
        assert_eq!(s.slot_at(1_606_824_023 + 25), Some(2));
        assert_eq!(s.slot_at(0), None);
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

    /// A devnet that starts in Capella: four forks at epoch 0, and the latest in the fork
    /// order wins even with a smaller version.
    #[test]
    fn forks_at_one_epoch() {
        let config = serde_json::json!({
            "GENESIS_FORK_VERSION": "0x10000000",
            "ALTAIR_FORK_VERSION": "0x20000000", "ALTAIR_FORK_EPOCH": "0",
            "BELLATRIX_FORK_VERSION": "0x30000000", "BELLATRIX_FORK_EPOCH": "0",
            "CAPELLA_FORK_VERSION": "0x01000000", "CAPELLA_FORK_EPOCH": "0",
            "DENEB_FORK_VERSION": "0x05000000", "DENEB_FORK_EPOCH": "256",
            "GLOAS_FORK_VERSION": "0x07000000", "GLOAS_FORK_EPOCH": "18446744073709551615",
            "DEPOSIT_CHAIN_ID": "1337", "SECONDS_PER_SLOT": "2", "SLOTS_PER_EPOCH": "32",
            "EPOCHS_PER_SYNC_COMMITTEE_PERIOD": "256", "SLOTS_PER_HISTORICAL_ROOT": "8192",
        });
        let genesis = serde_json::json!({
            "genesis_time": "0",
            "genesis_validators_root": format!("{}", B256::repeat_byte(9)),
        });
        let s = ChainSpec::from_json(&config, &genesis).unwrap();
        assert_eq!(s.forks, vec![(0, [1, 0, 0, 0]), (256, [5, 0, 0, 0])]);
        assert_eq!(s.gloas_epoch, None);
        assert!(!s.is_gloas(u64::MAX));
        assert_eq!(s.capella_period(), 0);

        // A node's numbers whose period length overflows u64 are refused.
        let mut huge = config.clone();
        huge["SLOTS_PER_EPOCH"] = "9223372036854775808".into();
        huge["EPOCHS_PER_SYNC_COMMITTEE_PERIOD"] = "2".into();
        let err = ChainSpec::from_json(&huge, &genesis)
            .unwrap_err()
            .to_string();
        assert!(err.contains("overflows"), "{err}");
        // A history root of another length than the period breaks the summaries count.
        let mut other = config.clone();
        other["SLOTS_PER_HISTORICAL_ROOT"] = "4096".into();
        let err = ChainSpec::from_json(&other, &genesis)
            .unwrap_err()
            .to_string();
        assert!(err.contains("SLOTS_PER_HISTORICAL_ROOT"), "{err}");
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
