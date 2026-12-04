//! lc1 as a dataset of the explorer follower (`crate::follow`): the light-client records of
//! [docs/lc1.md](../../docs/lc1.md).
//!
//! lc1's records follow the beacon chain's clock, not the execution blocks. On every block
//! the follower hands it, and on every tick while the follower waits for one, it runs its
//! [`Publisher`] for the wall-clock slot, at most once a slot (more often while it backfills
//! period updates), stores the files the due records name, and returns the records to write
//! ahead. The follower polls once a slot, so lc1 keeps publishing while finality stalls. Since the
//! follower saves lc1's state together with those records, a crash either loses both (the
//! next run fetches them again) or keeps both (the follower publishes the saved records).

use std::time::{SystemTime, UNIX_EPOCH};

use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::publish::{self, Publisher};
use super::read::{Missing, Reader};
use super::record::Kind;
use super::source::BeaconApi;
use crate::follow::{Block, BoxFuture, Dataset, OpenDataset, Prepared};
use crate::sink::{Object, Sink};

/// What the follower saves for lc1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    publisher: publish::State,
    /// The next block lc1 needs: a resumed run starts there.
    next_block: u64,
    /// The block root the store was started from.
    anchor: B256,
}

pub struct Lc1 {
    publisher: Publisher,
    next_block: u64,
    anchor: B256,
    /// The clock slot of the last step: lc1 steps at most once a slot.
    last_step: Option<u64>,
    /// The last step published period updates and more are due: the next one may come
    /// within the same slot.
    backfilling: bool,
    /// The last call's step tried something, all of it failed and nothing went out
    /// ([`Publisher::stalled`]); `None` after a call that did not step.
    stall: Option<String>,
}

impl Lc1 {
    /// Opens lc1 on the follower's beacon node (`--beacon`; Lodestar, for the summaries).
    /// `anchor`, on a first run: the trusted finalized block the light-client store starts
    /// from, whose period is the first one with a published update.
    pub async fn open<P>(o: OpenDataset<'_, P>, anchor: Option<B256>) -> Result<Self> {
        let beacon = o
            .beacon
            .context("lc1 needs --beacon <beacon node URL> (Lodestar)")?
            .to_string();
        let api = || BeaconApi::new(&beacon);
        let spec = api()?.chain_spec().await?;
        ensure!(
            spec.chain_id == o.chain_id,
            "the beacon node {} is on chain {}, the follower on chain {}",
            beacon,
            spec.chain_id,
            o.chain_id
        );
        match o.saved {
            None | Some(serde_json::Value::Null) => {
                let anchor =
                    anchor.context("lc1's first run needs --lc1-anchor <finalized block root>")?;
                let publisher = Publisher::start(api()?, &spec, anchor).await?;
                if let Some(bee) = o.bee {
                    refuse_published(bee, o.chain_id, o.signer.address(), &publisher).await?;
                }
                Ok(Lc1 {
                    publisher,
                    next_block: o.from,
                    anchor,
                    last_step: None,
                    backfilling: false,
                    stall: None,
                })
            }
            Some(v) => {
                let saved: Saved =
                    serde_json::from_value(v).context("reading lc1's saved state")?;
                ensure!(
                    anchor.is_none_or(|a| a == saved.anchor),
                    "lc1 was started from block {}; --lc1-anchor names another, and a \
                     started dataset keeps its anchor",
                    saved.anchor
                );
                Ok(Lc1 {
                    publisher: Publisher::resume(api()?, &spec, saved.publisher)?,
                    next_block: saved.next_block,
                    anchor: saved.anchor,
                    last_step: None,
                    backfilling: false,
                    stall: None,
                })
            }
        }
    }

    async fn step(&mut self, sink: &Sink) -> Result<Vec<Prepared>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let slot = self
            .publisher
            .spec()
            .slot_at(now)
            .context("the beacon chain has not started")?;
        // Once a slot; a backfill that is moving goes on at the next call (the next block,
        // or the next poll when lc1 runs alone: 16 periods per 12 s). One that is stuck
        // (an update not served, or refused) waits for the next slot like any step.
        self.stall = None;
        if self.last_step.is_some_and(|s| s >= slot) && !self.backfilling {
            return Ok(Vec::new());
        }
        self.last_step = Some(slot);
        let before = self.publisher.state().clone();
        let publications = self.publisher.step(slot).await?;
        self.stall = self.publisher.stalled().map(str::to_owned);
        // Moving: a whole batch went out and more is due (a batch cut short is stuck).
        self.backfilling = self.publisher.state().next_update - before.next_update
            == publish::UPDATES_PER_STEP
            && self.publisher.behind(slot);
        // Records go back only once their files are stored. If that fails, the publisher
        // is put back, so the same records come due again at the next step.
        if let Err(e) = store_files(sink, &publications).await {
            self.publisher
                .reset(before)
                .with_context(|| format!("putting lc1 back after: {e:#}"))?;
            self.backfilling = false;
            return Err(e);
        }
        Ok(publications.into_iter().map(prepared).collect())
    }
}

/// Stores the files the publications name, all of them before any record is saved.
async fn store_files(sink: &Sink, publications: &[publish::Publication]) -> Result<()> {
    if publications.iter().all(|p| p.files.is_empty()) {
        return Ok(());
    }
    let mut writer = sink.writer(sink.stamp(None).await?);
    for p in publications {
        for (reference, data) in &p.files {
            writer
                .put(Object::File {
                    reference: *reference,
                    data: data.clone(),
                })
                .await?;
        }
    }
    writer.finish().await
}

/// lc1's records are write-once: a first run under a key that already publishes lc1 (a
/// lost state directory, a second window) would write a second version of them. Looked
/// for: the update of the anchor's period (this run's first record) and the two newest
/// due ones (what a key publishing from an older anchor has written last). Only 404s let
/// the run start.
async fn refuse_published(
    bee: &crate::swarm::bee::Bee,
    chain_id: u64,
    owner: alloy::primitives::Address,
    publisher: &Publisher,
) -> Result<()> {
    let first = publisher.state().next_update;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let due = publisher
        .spec()
        .slot_at(now)
        .map_or(first, |slot| publisher.due_period(slot));
    let mut periods = vec![first];
    periods.extend((due.saturating_sub(2)..due).filter(|&p| p > first));
    let reader = Reader {
        bee: bee.clone(),
        owner,
        chain_id,
    };
    for p in periods {
        match reader.object(Kind::Update, p).await {
            Ok(_) => bail!(
                "owner {owner} already publishes lc1 on chain {chain_id} (update:{p} is \
                 there); restore its state directory instead of starting over, or use \
                 another key"
            ),
            Err(e) if e.is::<Missing>() => {}
            Err(e) => {
                return Err(e.context(format!(
                    "looking for an lc1 update:{p} of owner {owner} before a first run"
                )));
            }
        }
    }
    Ok(())
}

fn prepared(p: publish::Publication) -> Prepared {
    Prepared {
        identifier: p.identifier,
        payload: p.payload,
    }
}

impl Dataset for Lc1 {
    fn name(&self) -> &'static str {
        "lc1"
    }

    fn resume_from(&self) -> u64 {
        self.next_block
    }

    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async move {
            self.next_block = self.next_block.max(block.block.header.number + 1);
            self.step(sink).await
        })
    }

    fn finish<'a>(&'a mut self, _sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn tick<'a>(&'a mut self, sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(self.step(sink))
    }

    /// lc1 follows the beacon chain's clock: run alone, it needs no execution blocks.
    fn needs_blocks(&self) -> bool {
        false
    }

    fn stalled(&self) -> Option<String> {
        self.stall.clone()
    }

    fn state(&self) -> serde_json::Value {
        serde_json::to_value(Saved {
            publisher: self.publisher.state().clone(),
            next_block: self.next_block,
            anchor: self.anchor,
        })
        .expect("lc1's state serializes")
    }
}
