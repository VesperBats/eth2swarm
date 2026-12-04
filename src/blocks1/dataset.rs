//! blocks1 as a dataset of the explorer follower (`crate::follow`, `docs/blocks1.md`,
//! "Publishing").
//!
//! For each block, [`Blocks1`] stores the files the publisher plans and returns its records
//! for the follower to write ahead and put in order. When a block is the first of a new
//! period, the closed period's proofs file and record come first, built from the beacon node
//! of `--beacon`. A bounded run (`--to`) ends blocks1 there for good, on a period boundary:
//! its `finish` waits for the block after `--to`, publishes the last period's record and
//! then the end record.

use std::collections::BTreeMap;
use std::time::Duration;

use alloy::eips::BlockNumberOrTag;
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use tracing::{info, warn};

use super::beacon::{BeaconEras, Fork, SLOTS_PER_PERIOD};
use super::layout::{OriginRecord, origin_id};
use super::period::{self, BeaconBlocks};
use super::publish::{File, Planned, Publisher, Record, State};
use crate::follow::{Block, BoxFuture, Dataset, OpenDataset, Prepared};
use crate::lc1::source::{BeaconApi, ChainSpec};
use crate::sink::{Object, Sink};
use crate::swarm::bee::Bee;
use crate::swarm::soc;

/// How long blocks1 waits for what a period record or the end needs: the finalized state's
/// `historical_summaries` to hold the period, or the block after `--to` to be finalized.
/// Both come within minutes of the period's end; a longer wait means a stalled node.
const WAIT: Duration = Duration::from_secs(60 * 60);
/// Between two looks while waiting: one slot.
const POLL: Duration = Duration::from_secs(12);
/// Execution headers fetched at once for a period's hashes.
const CONCURRENCY: usize = 16;

pub struct Blocks1<P> {
    provider: P,
    eras: BeaconEras,
    from: u64,
    /// `--to` with `--end`: blocks1 ends for good after this block.
    end: Option<u64>,
    publisher: Publisher,
    beacon: BeaconApi,
    blocks: BeaconBlocks,
    /// Set in [`Self::end`]: the follower no longer races a Ctrl-C against blocks1 there, so
    /// its waits listen for one themselves. During a block they do not: the follower's own
    /// Ctrl-C stops after the block.
    finishing: bool,
}

impl<P: Provider + Clone + 'static> Blocks1<P> {
    /// Opens blocks1 for the follower: a new dataset from the window's first block, or the
    /// one its saved state describes. It needs `--beacon`, whose chain must be the one
    /// [`BeaconEras`] describes.
    pub async fn open(o: OpenDataset<'_, P>) -> Result<Self> {
        let base = o.beacon.context(
            "blocks1 needs --beacon: its period records are built from a beacon node's blocks",
        )?;
        let state: State = match o.saved {
            None | Some(serde_json::Value::Null) => State::default(),
            Some(v) => serde_json::from_value(v).context("reading blocks1's saved state")?,
        };
        if let Some((first, _)) = state.origin {
            ensure!(
                first == o.from,
                "blocks1's saved state starts at block {first}, the window at {}",
                o.from
            );
        }
        if state.ended {
            warn!("blocks1 has ended (its end record is out): it publishes nothing more");
        }
        let eras = BeaconEras::for_chain(o.chain_id)?;
        let beacon = BeaconApi::new(base.as_str())?;
        let spec = beacon
            .chain_spec()
            .await
            .context("reading the chain spec of --beacon")?;
        check_eras(&eras, &spec, o.chain_id)?;
        if state.origin.is_none()
            && let Some(bee) = o.bee
        {
            refuse_published_origin(bee, o.chain_id, o.signer.address()).await?;
        }
        Ok(Self {
            provider: o.provider.clone(),
            blocks: BeaconBlocks::new(base.clone(), eras.clone())?,
            eras,
            from: o.from,
            end: o.end,
            publisher: Publisher::new(o.chain_id, state)?,
            beacon,
            finishing: false,
        })
    }

    /// Resolves on Ctrl-C while blocks1 ends ([`Self::finishing`]), never otherwise. One
    /// listener for a whole wait, so that a Ctrl-C between two polls is not lost.
    fn interrupted(&self) -> impl std::future::Future<Output = ()> + use<P> {
        let finishing = self.finishing;
        async move {
            if finishing {
                let _ = tokio::signal::ctrl_c().await;
            } else {
                std::future::pending::<()>().await;
            }
        }
    }

    /// The record of `period`, the last block's period, which `next`, a block of a later
    /// period, closes: every entry is built from the beacon node and checked against the period's
    /// `block_summary_root` in the finalized state.
    async fn period(&self, next: &alloy::consensus::Header, period: u64) -> Result<Planned> {
        let state = self.publisher.state();
        let first = state
            .period_first
            .context("a period record before any block")?;
        let last = state.last.context("a period record before any block")?;
        ensure!(
            last.period == period,
            "period {period}'s record after a block of period {}",
            last.period
        );
        info!(
            "blocks1: building period {period} (blocks {first}..={})",
            last.number
        );
        let held = self.hashes(first, last.number).await?;
        ensure!(
            held.get(&last.number) == Some(&last.hash),
            "the execution node names another block {} than the one published ({})",
            last.number,
            last.hash
        );
        let root = self.block_summary_root(period).await?;
        let (entries, _) = period::build(&self.blocks, &self.eras, period, &root, &held).await?;
        let planned = self.publisher.period(next, period, &entries)?;
        info!("blocks1: period {period} built");
        Ok(planned)
    }

    /// The hashes of blocks `first..=last`, from the execution node. Each one is checked
    /// against the beacon block that names it (`period::build`).
    async fn hashes(&self, first: u64, last: u64) -> Result<BTreeMap<u64, B256>> {
        stream::iter(first..=last)
            .map(|n| async move {
                let b = self
                    .provider
                    .get_block_by_number(BlockNumberOrTag::Number(n))
                    .await
                    .with_context(|| format!("block {n}"))?
                    .with_context(|| format!("the execution node has no block {n}"))?;
                Ok::<_, anyhow::Error>((n, b.header.hash))
            })
            .buffered(CONCURRENCY)
            .try_collect()
            .await
    }

    /// `historical_summaries[period − capella_period].block_summary_root` of the finalized
    /// state, waited for while the state does not hold the period yet.
    async fn block_summary_root(&self, period: u64) -> Result<B256> {
        let index = period
            .checked_sub(self.eras.capella_period)
            .with_context(|| format!("period {period} is before Capella"))?
            as usize;
        let until = tokio::time::Instant::now() + WAIT;
        let mut stop = std::pin::pin!(self.interrupted());
        loop {
            match self.beacon.historical_summaries("finalized").await {
                Ok(s) if s.summaries.len() > index => return Ok(s.summaries[index].0),
                Ok(s) => info!(
                    "blocks1: the finalized state (slot {}) holds {} summaries, period {period} \
                     needs {}: waiting",
                    s.slot,
                    s.summaries.len(),
                    index + 1
                ),
                Err(e) => warn!("blocks1: historical_summaries: {e:#}"),
            }
            ensure!(
                tokio::time::Instant::now() < until,
                "period {period}: the beacon node's finalized state has not held it for {} \
                 minutes",
                WAIT.as_secs() / 60
            );
            tokio::select! {
                _ = tokio::time::sleep(POLL) => {}
                _ = &mut stop => bail!("interrupted while waiting"),
            }
        }
    }

    /// The block after `to`, once finalized: it tells whether `to` ends a period.
    async fn next_after(&self, to: u64) -> Result<crate::chain::VerifiedBlock> {
        let until = tokio::time::Instant::now() + WAIT;
        let mut stop = std::pin::pin!(self.interrupted());
        loop {
            let head = self
                .provider
                .get_block_by_number(BlockNumberOrTag::Finalized)
                .await
                .context("querying the finalized block")?
                .context("the node reports no finalized block")?
                .header
                .number;
            if head > to {
                return crate::chain::fetch_verified_block(&self.provider, to + 1).await;
            }
            ensure!(
                tokio::time::Instant::now() < until,
                "blocks1 ends after block {to}: block {} was not finalized in {} minutes",
                to + 1,
                WAIT.as_secs() / 60
            );
            tokio::select! {
                _ = tokio::time::sleep(POLL) => {}
                _ = &mut stop => bail!("interrupted while waiting"),
            }
        }
    }

    /// Publishes the files of `steps` and returns their records in order, then takes the
    /// last step's state: the follower saves it with the records before it puts them.
    async fn publish(&mut self, sink: &Sink, steps: Vec<Planned>) -> Result<Vec<Prepared>> {
        let mut files: Vec<File> = Vec::new();
        let mut records: Vec<Record> = Vec::new();
        let mut state = None;
        for s in steps {
            files.extend(s.files);
            records.extend(s.records);
            state = Some(s.state);
        }
        store(sink, files).await?;
        let records = records
            .into_iter()
            .map(|r| Prepared::new(r.identifier, r.payload))
            .collect::<Result<Vec<_>>>()?;
        if let Some(state) = state {
            self.publisher.commit(state);
        }
        Ok(records)
    }

    /// The end, when a bounded run has published its last block: the last period's record
    /// and the end record, or an error when `to` does not end a period.
    async fn end(&mut self, sink: &Sink) -> Result<Vec<Prepared>> {
        self.finishing = true;
        let state = self.publisher.state();
        let (Some(to), Some(last), false) = (self.end, state.last, state.ended) else {
            return Ok(Vec::new());
        };
        if last.number < to {
            // Stopped before the end (Ctrl-C): a later run goes on.
            return Ok(Vec::new());
        }
        ensure!(
            last.number == to,
            "blocks1 cannot end after block {to} (--to with --end): it has published up to \
             block {} already",
            last.number
        );
        info!(
            "blocks1: ending after block {to}, waiting for block {}",
            to + 1
        );
        let next = self.next_after(to).await?;
        let next_period = self.eras.slot_of(next.header.timestamp)? / SLOTS_PER_PERIOD;
        if next_period == last.period {
            // An error, after the other datasets' `finish` (the follower runs them all); blocks1
            // is resumable.
            let end_slot = (last.period + 1) * SLOTS_PER_PERIOD;
            bail!(
                "blocks1 not ended: it ends on a period boundary, and block {to} does not end \
                 period {}: block {} is in it too. Run on with a later --to and --end: the \
                 period's last block is the one before the first block at or after slot \
                 {end_slot} (unix time {}). Nothing of the end is published.",
                last.period,
                to + 1,
                self.eras.genesis_time + end_slot * self.eras.seconds_per_slot
            );
        }
        let mut steps = Vec::new();
        // Planned on a copy: the publisher takes the steps' states only once they are stored.
        let mut planner = self.publisher.clone();
        if let Some(p) = planner.period_due(&next.header)? {
            let planned = self.period(&next.header, p).await?;
            planner.commit(planned.state.clone());
            steps.push(planned);
        }
        steps.push(planner.end(&next.header)?);
        let records = self.publish(sink, steps).await?;
        info!("blocks1: ended after block {to}, period {}", last.period);
        Ok(records)
    }
}

/// Stores `files` (deterministic objects), all before any record.
async fn store(sink: &Sink, files: Vec<File>) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let mut w = sink.writer(sink.stamp(None).await?);
    for f in files {
        w.put(Object::File {
            reference: f.reference,
            data: f.data,
        })
        .await?;
    }
    w.finish().await
}

/// Checks blocks1's static table of the chain against the beacon node's spec: the clock,
/// Capella's period and every fork's first slot must agree, and the node must schedule no
/// fork after the last one blocks1 hashes (a new body schema, or Gloas's other branch).
fn check_eras(eras: &BeaconEras, spec: &ChainSpec, chain_id: u64) -> Result<()> {
    ensure!(
        spec.chain_id == chain_id,
        "--beacon is a beacon node of chain {}, not {chain_id}",
        spec.chain_id
    );
    ensure!(
        (spec.genesis_time, spec.seconds_per_slot) == (eras.genesis_time, eras.seconds_per_slot),
        "--beacon's genesis time and slot length ({}, {} s) are not blocks1's ({}, {} s)",
        spec.genesis_time,
        spec.seconds_per_slot,
        eras.genesis_time,
        eras.seconds_per_slot
    );
    ensure!(
        spec.slots_per_period() == SLOTS_PER_PERIOD,
        "--beacon has {} slots per period, blocks1 {SLOTS_PER_PERIOD}",
        spec.slots_per_period()
    );
    let slot = |epoch: u64| epoch.saturating_mul(spec.slots_per_epoch);
    ensure!(
        slot(spec.capella_epoch) == eras.capella_period * SLOTS_PER_PERIOD,
        "--beacon has Capella at epoch {}, blocks1 at period {}",
        spec.capella_epoch,
        eras.capella_period
    );
    ensure!(
        spec.gloas_epoch.is_none(),
        "--beacon schedules Gloas (epoch {:?}), which blocks1 does not hash yet",
        spec.gloas_epoch
    );
    let scheduled: Vec<u64> = spec.forks.iter().map(|(e, _)| slot(*e)).collect();
    for (fork, first) in &eras.forks {
        ensure!(
            scheduled.contains(first),
            "--beacon schedules no fork at slot {first}, where blocks1 has {}",
            fork.name()
        );
    }
    let newest = eras.forks.last().map_or(0, |(_, s)| *s);
    if let Some(later) = scheduled.iter().find(|s| **s > newest) {
        bail!(
            "--beacon schedules a fork at slot {later}, after {}: blocks1 does not hash its \
             blocks yet",
            eras.forks
                .last()
                .map_or(Fork::Bellatrix, |(f, _)| *f)
                .name()
        );
    }
    Ok(())
}

/// Refuses a new blocks1 under a key that published one on this chain already: its records
/// are write-once, and a second index would write others under the same identifiers.
async fn refuse_published_origin(bee: &Bee, chain_id: u64, owner: Address) -> Result<()> {
    let address = soc::soc_address(&origin_id(chain_id), &owner);
    match bee.clone().with_retries(2).get_chunk(&address).await {
        Ok(raw) => {
            let what =
                match soc::verify(&raw, &address, &owner).and_then(|p| OriginRecord::decode(&p)) {
                    Ok(o) => format!("from block {}", o.first_block),
                    Err(e) => format!("an origin this version cannot read: {e:#}"),
                };
            bail!(
                "owner {owner} already published blocks1 on chain {chain_id} ({what}); restore \
                 its state directory instead of starting over, or use another key"
            )
        }
        Err(e) => {
            warn!("no blocks1 origin for owner {owner} on chain {chain_id}, a new index ({e:#})");
            Ok(())
        }
    }
}

impl<P: Provider + Clone + 'static> Dataset for Blocks1<P> {
    fn name(&self) -> &'static str {
        "blocks1"
    }

    fn resume_from(&self) -> u64 {
        let state = self.publisher.state();
        if state.ended {
            return u64::MAX;
        }
        state.last.map_or(self.from, |l| l.number + 1)
    }

    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async move {
            let b = &block.block;
            ensure!(
                b.aura.is_none(),
                "blocks1: block {} is sealed by AuRa",
                b.header.number
            );
            let receipts: Vec<_> = block
                .receipts
                .iter()
                .map(|r| r.inner.clone().into_primitives_receipt())
                .collect();
            let mut steps = Vec::new();
            // Planned on a copy: the publisher takes the steps' states only once they are
            // stored. A period record goes before the header record of the next period's
            // first block.
            let mut planner = self.publisher.clone();
            if let Some(p) = planner.period_due(&b.header)? {
                let planned = self.period(&b.header, p).await?;
                planner.commit(planned.state.clone());
                steps.push(planned);
            }
            steps.push(planner.block(&b.header, &b.body, &receipts)?);
            self.publish(sink, steps).await
        })
    }

    fn finish<'a>(&'a mut self, sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(self.end(sink))
    }

    fn state(&self) -> serde_json::Value {
        serde_json::to_value(self.publisher.state()).expect("blocks1's state serializes")
    }
}

#[cfg(test)]
mod tests {
    use super::super::read::{By, Reader};
    use super::*;
    use crate::addr::export;
    use crate::swarm::file::ChunkSource;
    use std::collections::HashMap;
    use std::sync::Arc;

    /// An export's chunks in memory, as a node serves them after its upload.
    #[derive(Clone)]
    struct Export(Arc<HashMap<B256, Vec<u8>>>);

    impl ChunkSource for Export {
        async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
            self.0
                .get(&address)
                .cloned()
                .with_context(|| format!("no chunk {address}"))
        }
    }

    fn load(dir: &std::path::Path) -> Export {
        let committed: u64 = std::fs::read_to_string(dir.join("committed"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut r = export::Records::open(dir, export::FORMAT, 0, committed).unwrap();
        let mut m = HashMap::new();
        while let Some(rec) = r.next_record().unwrap() {
            if rec.kind == export::FILE {
                crate::swarm::file::file_tree(&rec.data, &mut |a, span, p| {
                    m.insert(a, crate::swarm::file::chunk_wire(span, p));
                    Ok(())
                })
                .unwrap();
            } else {
                m.insert(rec.key, rec.data);
            }
        }
        Export(Arc::new(m))
    }

    /// An ended export of mainnet blocks, read back from its end record and verified block by
    /// block through its period record: `ETH2SWARM_BLOCKS1_EXPORT=<out>/blocks1
    /// ETH2SWARM_BEACON=<Lodestar URL> cargo test -- --ignored an_ended_export_verifies`.
    #[tokio::test]
    #[ignore]
    async fn an_ended_export_verifies() {
        let dir = std::env::var("ETH2SWARM_BLOCKS1_EXPORT").unwrap();
        let dir = std::path::Path::new(&dir);
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("addr1-export.json")).unwrap()).unwrap();
        let owner: Address = meta["owner"].as_str().unwrap().parse().unwrap();
        let beacon = BeaconApi::new(&std::env::var("ETH2SWARM_BEACON").unwrap()).unwrap();
        let roots: Vec<B256> = beacon
            .historical_summaries("finalized")
            .await
            .unwrap()
            .summaries
            .iter()
            .map(|(b, _)| *b)
            .collect();
        let r = Reader::new(load(dir), owner, 1).unwrap();
        let last = r.ended(&roots).await.unwrap();
        let trusted = r.trusted(last, true, &roots).await.unwrap();
        let first = r.origin().await.unwrap().first_block;
        let mut txs = 0;
        for n in first..=last.0 {
            let v = r.verify(n, &trusted).await.unwrap();
            assert_eq!(v.by, By::Period, "block {n}");
            let body = r.body(&v).await.unwrap();
            assert_eq!(body.transactions.len(), r.receipts(&v).await.unwrap().len());
            txs += body.transactions.len();
        }
        println!("blocks {first}..={}: {txs} transactions verified", last.0);
    }

    fn mainnet() -> ChainSpec {
        let e = |n: u64| (n, [0; 4]);
        ChainSpec {
            chain_id: 1,
            genesis_time: 1_606_824_023,
            seconds_per_slot: 12,
            slots_per_epoch: 32,
            epochs_per_period: 256,
            forks: vec![
                e(0),
                e(74_240),
                e(144_896),
                e(194_048),
                e(269_568),
                e(364_032),
                e(411_392),
            ],
            capella_epoch: 194_048,
            gloas_epoch: None,
            genesis_validators_root: B256::ZERO,
        }
    }

    #[test]
    fn the_eras_are_checked_against_the_node() {
        let eras = BeaconEras::mainnet();
        check_eras(&eras, &mainnet(), 1).unwrap();
        assert!(check_eras(&eras, &mainnet(), 100).is_err());
        let mut s = mainnet();
        s.genesis_time += 1;
        assert!(check_eras(&eras, &s, 1).is_err());
        let mut s = mainnet();
        s.capella_epoch += 256;
        assert!(check_eras(&eras, &s, 1).is_err());
        // A fork moved, or one more scheduled after Fulu.
        let mut s = mainnet();
        s.forks[6].0 += 1;
        assert!(check_eras(&eras, &s, 1).is_err());
        let mut s = mainnet();
        s.forks.push((500_000, [0; 4]));
        let e = check_eras(&eras, &s, 1).unwrap_err();
        assert!(e.to_string().contains("after fulu"), "{e}");
        let mut s = mainnet();
        s.gloas_epoch = Some(500_000);
        assert!(check_eras(&eras, &s, 1).is_err());
    }
}
