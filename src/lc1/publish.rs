//! What the lc1 dataset publishes, and when ([docs/lc1.md](../../docs/lc1.md),
//! *Publication*).
//!
//! The [`Publisher`] keeps a light-client store started from the anchor it was given, and
//! on each [`Publisher::step`] fetches what is due from the beacon node, verifies it, and
//! returns it as [`Publication`]s: the files to store first, then the record to write ahead.
//! It never returns an object its store did not accept. Its [`State`] goes in the
//! follower's state file; the records it returns are saved there before they are uploaded.

use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use super::record::{Kind, Object, Record, SummariesProof, identifier};
use super::source::{BeaconApi, ChainSpec};
use super::verify::{Finality, Verifier};

/// One record to publish: its files (already chunked by [`Record::build`]'s rule, stored
/// before the record), and the record itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    /// `(reference, data)` of each Swarm file the record names.
    pub files: Vec<(B256, Vec<u8>)>,
    pub identifier: B256,
    pub payload: Vec<u8>,
    /// `update:1927` and the like, for logs.
    pub label: String,
}

impl Publication {
    pub(crate) fn new(
        spec: &ChainSpec,
        kind: Kind,
        key: u64,
        slot: u64,
        object: &[u8],
    ) -> Result<Self> {
        let record = Record::build(
            kind,
            key,
            spec.fork_version_at(slot),
            object,
            &mut |_, _, _| Ok(()),
        )?;
        let files = match &record.object {
            Object::Inline(_) => Vec::new(),
            Object::File { reference, .. } => vec![(*reference, object.to_vec())],
        };
        Ok(Publication {
            files,
            identifier: identifier(spec.chain_id, kind, key),
            payload: record.encode()?,
            label: format!("{}:{key}", kind.label()),
        })
    }
}

/// The publisher's progress, saved in the follower's state file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The light-client store ([`Verifier::save`]), hex.
    pub store: String,
    /// The next period whose update is due.
    pub next_update: u64,
    /// The last epoch a finality record was published for.
    pub last_finality: Option<u64>,
    /// The last period summaries and bootstrap records were published for.
    pub last_summaries: Option<u64>,
}

pub struct Publisher {
    api: BeaconApi,
    verifier: Verifier,
    state: State,
}

impl Publisher {
    /// A publisher starting from the bootstrap of the trusted block `root`, publishing the
    /// period updates from the bootstrap's period on (the backfill). The anchor's own
    /// bootstrap is not published: `bootstrap:<p>` is the one of `summaries:<p>`'s block.
    pub async fn start(api: BeaconApi, spec: &ChainSpec, root: B256) -> Result<Self> {
        let bootstrap = api.bootstrap(&root).await?;
        let verifier = Verifier::from_bootstrap(spec, &root, &bootstrap)?;
        let state = State {
            store: alloy::hex::encode(verifier.save()),
            next_update: verifier.period(),
            last_finality: None,
            last_summaries: None,
        };
        Ok(Publisher {
            api,
            verifier,
            state,
        })
    }

    /// A publisher resuming from a saved [`State`].
    pub fn resume(api: BeaconApi, spec: &ChainSpec, state: State) -> Result<Self> {
        let store = alloy::hex::decode(&state.store).context("the saved store is not hex")?;
        let verifier = Verifier::restore(spec, &store)?;
        Ok(Publisher {
            api,
            verifier,
            state,
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn spec(&self) -> &ChainSpec {
        self.verifier.spec()
    }

    /// Everything due at the clock slot `now`: period updates for every period that ended
    /// at least an epoch ago, the finality record of the last finished epoch, and the
    /// summaries and bootstrap records of a period finality has newly reached. A source
    /// that fails or serves something that does not verify is logged and tried again at
    /// the next step; nothing of it is returned.
    pub async fn step(&mut self, now: u64) -> Result<Vec<Publication>> {
        let mut out = Vec::new();
        let spec = self.spec().clone();

        // Period updates: due once no signature slot of the period is left, plus an epoch.
        let due = spec.period_of(now.saturating_sub(spec.slots_per_epoch));
        while self.state.next_update < due {
            let p = self.state.next_update;
            match self.update(p).await {
                Ok(publication) => {
                    out.push(publication);
                    self.state.next_update += 1;
                }
                Err(e) => {
                    warn!("lc1: the update of period {p} is not ready: {e:#}");
                    break;
                }
            }
        }

        // The finality record of the last finished epoch.
        let epoch = spec.epoch_of(now);
        if let Some(e) = epoch.checked_sub(1)
            && self.state.last_finality.is_none_or(|last| last < e)
            && self.state.next_update >= due
        {
            match self.finality(e).await {
                Ok(mut publications) => {
                    out.append(&mut publications);
                    self.state.last_finality = Some(e);
                }
                Err(e) => warn!("lc1: no finality record this epoch: {e:#}"),
            }
        }

        self.state.store = alloy::hex::encode(self.verifier.save());
        Ok(out)
    }

    async fn update(&mut self, p: u64) -> Result<Publication> {
        let updates = self.api.updates(p, 1).await?;
        ensure!(
            updates.len() == 1,
            "{} updates served for period {p}",
            updates.len()
        );
        // Served but refused is not a wait: this period's update has to be looked at, and
        // until it is no later record is written (the records after it need its
        // committee).
        let slot = self
            .verifier
            .apply_update(p, &updates[0])
            .inspect_err(|e| error!("lc1: the update served for period {p} is refused: {e:#}"))?;
        let spec = self.spec();
        info!("lc1: update {p}, attested at slot {slot}");
        Publication::new(spec, Kind::Update, p, slot, &updates[0])
    }

    /// The finality record of epoch `e`, and the summaries and bootstrap records of a
    /// period the update's finalized header newly reaches.
    async fn finality(&mut self, e: u64) -> Result<Vec<Publication>> {
        let update = self.api.finality_update().await?;
        // An update signed before epoch `e`: the beacon node is behind.
        let f = self.verifier.apply_finality_of(e, &update)?;
        let spec = self.spec().clone();
        let mut out = vec![Publication::new(
            &spec,
            Kind::Finality,
            e,
            f.attested_slot,
            &update,
        )?];
        info!(
            "lc1: finality {e}, finalized slot {} signed at {}",
            f.finalized.slot, f.signature_slot
        );

        let period = spec.period_of(f.finalized.slot);
        // A Gloas state's summaries record is not specified yet (docs/lc1.md): none is
        // written, and a reader would refuse one.
        if !spec.is_gloas(f.finalized.slot)
            && self.state.last_summaries.is_none_or(|last| last < period)
        {
            match self.summaries(period, &update, &f).await {
                Ok(mut publications) => {
                    out.append(&mut publications);
                    self.state.last_summaries = Some(period);
                }
                Err(err) => warn!("lc1: the summaries of period {period} are not ready: {err:#}"),
            }
        }
        Ok(out)
    }

    async fn summaries(
        &mut self,
        period: u64,
        finality_update: &[u8],
        f: &Finality,
    ) -> Result<Vec<Publication>> {
        let (header, block) = (&f.finalized, f.finalized_root);
        let state = self
            .api
            .historical_summaries(&B256::from(header.state_root).to_string())
            .await?;
        ensure!(
            state.slot == header.slot,
            "summaries of the state at slot {}, asked for slot {}",
            state.slot,
            header.slot
        );
        let proof = SummariesProof {
            finality_update: finality_update.to_vec(),
            branch: state.branch,
            summaries: state.summaries,
        };
        let proven = self.verifier.check_summaries(period, &proof)?;
        ensure!(
            proven == block,
            "the summaries prove block {proven}, not {block}"
        );
        let bootstrap = self.api.bootstrap(&block).await?;
        let bootstrap_slot = self.verifier.check_bootstrap(&block, &bootstrap)?;
        let spec = self.spec();
        info!("lc1: summaries and bootstrap {period}, block {block}");
        Ok(vec![
            // The fork of the finality update inside, as for a finality record.
            Publication::new(
                spec,
                Kind::Summaries,
                period,
                f.attested_slot,
                &proof.encode()?,
            )?,
            Publication::new(spec, Kind::Bootstrap, period, bootstrap_slot, &bootstrap)?,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::file::file_reference;

    fn spec() -> ChainSpec {
        let config: serde_json::Value = serde_json::from_slice(
            &std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/testdata/lc1/spec-mainnet.json"
            ))
            .unwrap(),
        )
        .unwrap();
        let genesis = serde_json::json!({
            "genesis_time": "1606824023",
            "genesis_validators_root": "0x4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95",
        });
        ChainSpec::from_json(&config["data"], &genesis).unwrap()
    }

    #[test]
    fn publications_inline_or_name_their_file() {
        let s = spec();
        let small = Publication::new(&s, Kind::Finality, 7, 15_788_992, &[1; 2104]).unwrap();
        assert!(small.files.is_empty());
        assert_eq!(small.identifier, identifier(1, Kind::Finality, 7));
        let r = Record::decode_expected(&small.payload, Kind::Finality, 7).unwrap();
        assert_eq!(r.fork_version, [6, 0, 0, 0]);

        let big = vec![2; 26_800];
        let p = Publication::new(&s, Kind::Update, 1500, 12_288_083, &big).unwrap();
        assert_eq!(p.files, vec![(file_reference(&big), big.clone())]);
        let r = Record::decode_expected(&p.payload, Kind::Update, 1500).unwrap();
        // Period 1,500 is in Electra (from epoch 364,032).
        assert_eq!(r.fork_version, [5, 0, 0, 0]);
        assert_eq!(p.label, "update:1500");
    }

    #[test]
    fn state_round_trips_through_json() {
        let state = State {
            store: "00ff".into(),
            next_update: 1927,
            last_finality: Some(493_400),
            last_summaries: None,
        };
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<State>(&json).unwrap(), state);
    }

    /// A dry run against a live beacon node (Lodestar, for the summaries):
    /// `LC1_BEACON=https://… LC1_ROOT=0x… cargo test lc1::publish -- --ignored --nocapture`.
    /// Starts from the block `LC1_ROOT`, publishes nothing, prints what one step would.
    #[tokio::test]
    #[ignore = "needs a live beacon node"]
    async fn live_step() {
        let url = std::env::var("LC1_BEACON").expect("LC1_BEACON");
        let api = BeaconApi::new(&url).unwrap();
        let spec = api.chain_spec().await.unwrap();
        // A finalized epoch-boundary block root, e.g. `/eth/v1/beacon/headers/finalized`'s;
        // an older one makes the step backfill the period updates since.
        let root: B256 = std::env::var("LC1_ROOT")
            .expect("LC1_ROOT")
            .parse()
            .unwrap();
        let mut p = Publisher::start(BeaconApi::new(&url).unwrap(), &spec, root)
            .await
            .unwrap();
        let now = spec
            .slot_at(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            )
            .unwrap();
        let out = p.step(now).await.unwrap();
        for o in &out {
            println!(
                "{}: {} payload bytes, {} files",
                o.label,
                o.payload.len(),
                o.files.len()
            );
        }
        println!(
            "{:?}",
            (
                p.state().next_update,
                p.state().last_finality,
                p.state().last_summaries
            )
        );
        assert!(out.iter().any(|o| o.label.starts_with("finality:")));
        assert!(out.iter().any(|o| o.label.starts_with("summaries:")));
    }
}
