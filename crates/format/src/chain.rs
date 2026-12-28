//! Chain parameters of the beacon chains the datasets follow.
//!
//! The light client needs the slot clock, the fork schedule and the genesis validators
//! root. A tool reads them from a beacon node (`/eth/v1/config/spec` and
//! `/eth/v1/beacon/genesis`, [`ChainSpec::from_json`]); the browser takes them from
//! [`ChainSpec::known`], a table compiled into the module, which is as trusted as the code
//! that verifies with it (docs/explorer-app-plan.md, *Trust configuration in the HTML*).

use alloy_primitives::{B256, b256};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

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
            let b = alloy_primitives::hex::decode(s).with_context(|| format!("{k} is not hex"))?;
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

    /// The default epochs between two postage records (docs/lc1-postage.md): an hour of the
    /// chain's clock, rounded down, at least one epoch. Gnosis Chain: 45 epochs of 80 s.
    pub fn postage_interval(&self) -> u64 {
        (3600 / (self.slots_per_epoch * self.seconds_per_slot).max(1)).max(1)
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

impl ChainSpec {
    /// The parameters of a chain this module knows, by execution chain ID: Ethereum
    /// mainnet (1) and Gnosis Chain (100). Each is checked against a node's answer in the
    /// tests (`testdata/lc1/spec-*.json`; mainnet's Gloas, which that node's release did
    /// not schedule yet, against the consensus specs' `configs/mainnet.yaml` at v1.7.3). A
    /// fork scheduled later needs an entry here, in a reviewed release.
    pub fn known(chain_id: u64) -> Option<ChainSpec> {
        match chain_id {
            1 => Some(ChainSpec {
                chain_id: 1,
                genesis_time: 1_606_824_023,
                seconds_per_slot: 12,
                slots_per_epoch: 32,
                epochs_per_period: 256,
                forks: vec![
                    (0, [0, 0, 0, 0]),
                    (74_240, [1, 0, 0, 0]),
                    (144_896, [2, 0, 0, 0]),
                    (194_048, [3, 0, 0, 0]),
                    (269_568, [4, 0, 0, 0]),
                    (364_032, [5, 0, 0, 0]),
                    (411_392, [6, 0, 0, 0]),
                    // Gloas: 2027-01-26 14:40:23 UTC (consensus-specs v1.7.3,
                    // `configs/mainnet.yaml`).
                    (505_600, [7, 0, 0, 0]),
                ],
                capella_epoch: 194_048,
                gloas_epoch: Some(505_600),
                genesis_validators_root: b256!(
                    "4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95"
                ),
            }),
            100 => Some(ChainSpec {
                chain_id: 100,
                genesis_time: 1_638_993_340,
                seconds_per_slot: 5,
                slots_per_epoch: 16,
                epochs_per_period: 512,
                forks: vec![
                    (0, [0, 0, 0, 0x64]),
                    (512, [1, 0, 0, 0x64]),
                    (385_536, [2, 0, 0, 0x64]),
                    (648_704, [3, 0, 0, 0x64]),
                    (889_856, [4, 0, 0, 0x64]),
                    (1_337_856, [5, 0, 0, 0x64]),
                    (1_714_688, [6, 0, 0, 0x64]),
                ],
                capella_epoch: 648_704,
                gloas_epoch: None,
                genesis_validators_root: b256!(
                    "f5dcb5564e829aab27264b9becd5dfaa017085611224cb3036f573368dbb9d47"
                ),
            }),
            _ => None,
        }
    }

    /// How many sync-committee periods old an anchor or a stored light-client state may be
    /// (Myotis's per-network weak-subjectivity bound, `NetworkConfig.wsBoundPeriods`):
    /// 13 on mainnet, 3 on Gnosis Chain. `None` for a chain without one.
    pub fn weak_subjectivity_periods(&self) -> Option<u64> {
        match self.chain_id {
            1 => Some(13),
            100 => Some(3),
            _ => None,
        }
    }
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

    fn from_node(file: &str, genesis: Value) -> ChainSpec {
        let config: Value = serde_json::from_slice(&testdata(file)).unwrap();
        ChainSpec::from_json(&config["data"], &genesis).unwrap()
    }

    fn mainnet() -> ChainSpec {
        from_node(
            "spec-mainnet.json",
            serde_json::json!({
                "genesis_time": "1606824023",
                "genesis_validators_root": "0x4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95",
            }),
        )
    }

    /// The table against the nodes' answers: mainnet from a Lodestar node, Gnosis Chain
    /// from a Nimbus node (`/eth/v1/config/spec` and `/eth/v1/beacon/genesis`, 2026-12-04).
    #[test]
    fn the_table_matches_the_nodes() {
        // The node's release (2026-12-04) had no Gloas yet: epoch 505,600 and fork version
        // 0x07000000 are those of consensus-specs v1.7.3 (`configs/mainnet.yaml`).
        let mut with_gloas = mainnet();
        with_gloas.forks.push((505_600, [7, 0, 0, 0]));
        with_gloas.gloas_epoch = Some(505_600);
        let known = ChainSpec::known(1).unwrap();
        assert_eq!(known, with_gloas);
        // The first slot of period 1,975, at 2027-01-26 14:40:23 UTC.
        assert_eq!(known.period_of(505_600 * 32), 1975);
        assert_eq!(505_600 * 32 % known.slots_per_period(), 0);
        assert_eq!(known.genesis_time + 505_600 * 32 * 12, 1_800_974_423);
        assert!(!known.is_gloas(505_600 * 32 - 1) && known.is_gloas(505_600 * 32));
        assert_eq!(known.fork_version_at(505_600 * 32 - 1), [6, 0, 0, 0]);
        assert_eq!(known.fork_version_at(505_600 * 32), [7, 0, 0, 0]);
        let gnosis = from_node(
            "spec-gnosis.json",
            serde_json::json!({
                "genesis_time": "1638993340",
                "genesis_validators_root": "0xf5dcb5564e829aab27264b9becd5dfaa017085611224cb3036f573368dbb9d47",
            }),
        );
        assert_eq!(ChainSpec::known(100), Some(gnosis.clone()));
        assert_eq!(gnosis.capella_period(), 1267);
        assert_eq!(gnosis.slots_per_period(), 8192);
        assert_eq!(ChainSpec::known(5), None);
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
}
