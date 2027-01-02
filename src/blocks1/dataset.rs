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
use tracing::{debug, info, warn};

use super::beacon::{BeaconEras, Fork, SLOTS_PER_PERIOD};
use super::layout::{OriginRecord, origin_id};
use super::pack::Compression;
use super::period::{self, BeaconBlocks};
use super::publish::{File, Planned, Publisher, Record, State};
use crate::addr::fetch::{with_retry, with_retry_of};
use crate::follow::{Block, BoxFuture, Dataset, OpenDataset, Prepared};
use crate::lc1::source::{BeaconApi, ChainSpec, HttpStatus};
use crate::sink::{Object, Sink};
use crate::swarm::bee::Bee;
use crate::swarm::soc;

/// How long blocks1 waits for what a period record or the end needs: the finalized state's
/// `historical_summaries` to hold the period, or the block after `--to` to be finalized.
/// Both come within minutes of the period's end; a longer wait means a stalled node.
const WAIT: Duration = Duration::from_secs(60 * 60);
/// Between two looks while waiting: one slot.
const POLL: Duration = Duration::from_secs(12);
/// The longest pause between two failed reads of the finalized state.
const PAUSE_MAX: Duration = Duration::from_secs(10 * 60);
/// Execution headers fetched at once for a period's hashes.
const CONCURRENCY: usize = 16;

pub struct Blocks1<P> {
    provider: P,
    eras: BeaconEras,
    from: u64,
    /// `--to` with `--end`: blocks1 ends for good after this block.
    end: Option<u64>,
    publisher: Publisher,
    /// `--beacon`; `None` for an ended blocks1, which reads nothing more.
    beacon: Option<Beacon>,
    /// The follower's Ctrl-C ([`OpenDataset::stop`]): it cuts [`Self::end`] short. During a
    /// block it does not, the follower stopping after the block.
    stop: tokio::sync::watch::Receiver<bool>,
}

/// The beacon node of `--beacon`.
struct Beacon {
    api: BeaconApi,
    blocks: BeaconBlocks,
}

impl<P: Provider + Clone + 'static> Blocks1<P> {
    /// Opens blocks1 for the follower: a new dataset from the window's first block, or the
    /// one its saved state describes. It needs `--beacon`, whose chain must be the one
    /// [`BeaconEras`] describes. `codec` (`--blocks1-codec`) is how the files of the blocks
    /// it publishes from now on are stored; `None` keeps the state's.
    pub async fn open(o: OpenDataset<'_, P>, codec: Option<Compression>) -> Result<Self> {
        let mut state: State = match o.saved {
            None | Some(serde_json::Value::Null) => State::default(),
            Some(v) => serde_json::from_value(v).context("reading blocks1's saved state")?,
        };
        switch_codec(&mut state, codec);
        if let Some((first, _)) = state.origin {
            ensure!(
                first == o.from,
                "blocks1's saved state starts at block {first}, the window at {}",
                o.from
            );
        }
        let mut eras = BeaconEras::for_chain(o.chain_id)?;
        let mut publisher = Publisher::new(o.chain_id, state)?;
        if publisher.state().ended {
            // Nothing more to read: neither --beacon nor its node is needed, and a fork the
            // node schedules since cannot keep the window's other datasets from running.
            warn!("blocks1 has ended (its end record is out): it publishes nothing more");
            return Ok(Self {
                provider: o.provider.clone(),
                eras,
                from: o.from,
                end: o.end,
                stop: o.stop,
                publisher,
                beacon: None,
            });
        }
        // A --to with --end that blocks1 published past, before any node is asked.
        end_due(publisher.state(), o.end)?;
        let base = o.beacon.context(
            "blocks1 needs --beacon: its period records are built from a beacon node's blocks",
        )?;
        let api = BeaconApi::new(base.as_str())?;
        let spec = chain_spec(&api, false).await?;
        if let Some(slot) = check_eras(&eras, &spec, o.chain_id, now())? {
            eras.stop_before(slot);
            publisher.stop_before(slot);
        }
        let blocks = BeaconBlocks::new(base.clone(), eras.clone())?;
        // The finalized state a period record needs, read now rather than at the first period
        // close: a node that answers it in a form blocks1 cannot read is refused before
        // anything is published, and so is a 404 from a node that says it is synced, which
        // has a finalized state and so no debug API. Any other failure (a node still syncing,
        // an outage) is only warned about: the period close waits for it.
        match blocks.finalized_summaries().await {
            Ok((slot, roots)) => info!(
                "blocks1: --beacon's finalized state (slot {slot}) holds {} summaries",
                roots.len()
            ),
            Err(e) if period::refused(&e) => bail!(
                "--beacon's finalized state (/eth/v2/debug/beacon/states/finalized), which \
                 blocks1's period records need: {e:#}"
            ),
            Err(e) if period::not_found(&e) && blocks.synced().await.unwrap_or(false) => bail!(
                "--beacon says it is synced but has no finalized state \
                 (/eth/v2/debug/beacon/states/finalized), which blocks1's period records need: \
                 it most likely serves no debug API ({e:#})"
            ),
            Err(e) => {
                warn!("blocks1: --beacon's finalized state: {e:#} (read again at a period close)")
            }
        }
        // `--to` with `--end` off a boundary is found out now, when the block after it is
        // finalized already, rather than after a whole run.
        let newest = match o.end {
            Some(_) => Some(finalized(o.provider).await?),
            None => None,
        };
        // A `--to` still ahead lies after the finalized block: once that one is a Gloas
        // block, so is `--to`, and the end is refused now, not after the run.
        if let (Some(to), Some(newest)) = (o.end, newest)
            && newest <= to
        {
            let block = with_retry(newest, move || {
                crate::chain::fetch_verified_block(o.provider, newest)
            })
            .await?;
            ensure!(
                !eras.proves_parent(eras.slot_of(block.header.timestamp)?),
                "blocks1 cannot end after block {to} (--to with --end) yet: it will be a Gloas \
                 block (the finalized block {newest} is one), proven by the block after it, \
                 whose entry belongs to the next period's record, which an ended dataset does \
                 not publish (docs/blocks1.md, open point 1)"
            );
        }
        if let (Some(to), Some(newest)) = (o.end, newest)
            && newest > to
        {
            let [this, next] = [to, to + 1]
                .map(|n| with_retry(n, move || crate::chain::fetch_verified_block(o.provider, n)));
            let (this, next) = (this.await?, next.await?);
            let slot = eras.slot_of(this.header.timestamp)?;
            ensure!(
                !eras.proves_parent(slot),
                "blocks1 cannot end after block {to} (--to with --end) yet: it is a Gloas \
                 block, proven by the block after it, whose entry belongs to the next \
                 period's record, which an ended dataset does not publish (docs/blocks1.md, \
                 open point 1)"
            );
            check_boundary(&eras, to, slot / SLOTS_PER_PERIOD, next.header.timestamp)?;
        }
        if publisher.state().origin.is_none()
            && let Some(bee) = o.bee
        {
            refuse_published_origin(bee, o.chain_id, o.signer.address()).await?;
        }
        Ok(Self {
            provider: o.provider.clone(),
            beacon: Some(Beacon { api, blocks }),
            eras,
            from: o.from,
            end: o.end,
            stop: o.stop,
            publisher,
        })
    }

    fn beacon(&self) -> Result<&Beacon> {
        self.beacon
            .as_ref()
            .context("blocks1 has ended: it reads no beacon node")
    }

    /// Reads the beacon node's fork schedule again, when a block opens a new period: a fork
    /// scheduled since the start stops blocks1 at the boundary before it.
    async fn read_forks(&mut self, chain_id: u64) -> Result<()> {
        // The block that opens a period is the last point a stop can be applied at: it is
        // never skipped, and the node is waited for as for the period record.
        let spec = chain_spec(&self.beacon()?.api, true).await?;
        // Against blocks1's own eras, not the ones a stop has changed.
        if let Some(slot) = check_eras(&BeaconEras::for_chain(chain_id)?, &spec, chain_id, now())? {
            if self.eras.fork_at(slot) < Some(Fork::Later) {
                warn!(
                    "blocks1: --beacon schedules a fork blocks1 does not hash at slot {slot}: blocks1 stops at the period boundary before it"
                );
            }
            self.eras.stop_before(slot);
            self.publisher.stop_before(slot);
            if let Some(b) = &mut self.beacon {
                b.blocks.stop_before(slot);
            }
        }
        Ok(())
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
        // With the block before the first: from Gloas on, the first block's entry proves it.
        let mut held = self.hashes(first.saturating_sub(1), last.number).await?;
        let before = (first > 0).then(|| held.remove(&(first - 1))).flatten();
        ensure!(
            held.get(&last.number) == Some(&last.hash),
            "the execution node names another block {} than the one published ({})",
            last.number,
            last.hash
        );
        let root = self.block_summary_root(period).await?;
        let blocks = &self.beacon()?.blocks;
        let slots = &state.period_slots;
        ensure!(
            slots.len() == held.len(),
            "period {period}: the dataset holds {} blocks at {} slots",
            held.len(),
            slots.len()
        );
        let (entries, _) =
            period::build(blocks, &self.eras, period, &root, &held, slots, before).await?;
        let planned = self.publisher.period(next, period, &entries)?;
        info!("blocks1: period {period} built");
        Ok(planned)
    }

    /// The hashes of blocks `first..=last`, from the execution node. Each one is checked
    /// against the beacon block that names it (`period::build`).
    async fn hashes(&self, first: u64, last: u64) -> Result<BTreeMap<u64, B256>> {
        stream::iter(first..=last)
            .map(|n| async move {
                // About 8,000 calls a period: a dropped connection is retried, not the run's end.
                let b = with_retry(n, || async {
                    self.provider
                        .get_block_by_number(BlockNumberOrTag::Number(n))
                        .await
                        .with_context(|| format!("block {n}"))
                })
                .await?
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
        let blocks = &self.beacon()?.blocks;
        // The summary is in the state from the next period's first slot on.
        let holds = (period + 1) * SLOTS_PER_PERIOD;
        let until = tokio::time::Instant::now() + WAIT;
        // Each state read is a few hundred MB the node loads and sends, so one that failed
        // is not repeated every poll. A failed transfer is tried again after `pause`, which
        // doubles and starts again whenever the node answers.
        let mut pause = POLL;
        // A state that was read and lacked the summary: the finalized slot it was read at,
        // why, and when it is read again while that slot stays (never, for a state as new as
        // the header; after `stale`, which doubles, for an older one).
        let mut lacked: Option<(u64, String, tokio::time::Instant)> = None;
        let mut stale = POLL;
        // Whether the header failed last time, and whether the state's last answer (a 404 or
        // a state; other failures leave it) was a 404: a streak of either is warned about
        // once.
        let mut header_down = false;
        let mut state_missing = false;
        loop {
            let now = tokio::time::Instant::now();
            // The header first, a few hundred bytes: the state (hundreds of MB) only once the
            // finalized slot has reached the one that holds the summary.
            let header = blocks.finalized_slot().await;
            let was_down = std::mem::replace(&mut header_down, header.is_err());
            if header.is_ok() && was_down {
                info!("blocks1: period {period}: --beacon's finalized header is back");
            }
            let (wait, why) = match header {
                Ok(slot) if slot < holds => {
                    let why = format!(
                        "finalized at slot {slot}, period {period}'s summary is in the state \
                         from slot {holds}"
                    );
                    info!("blocks1: period {period}: {why}: waiting");
                    (POLL, why)
                }
                Ok(slot)
                    if lacked
                        .as_ref()
                        .is_some_and(|(s, _, at)| *s == slot && now < *at) =>
                {
                    (
                        POLL,
                        lacked.as_ref().map(|l| l.1.clone()).unwrap_or_default(),
                    )
                }
                Ok(slot) => {
                    if lacked.as_ref().is_some_and(|(s, _, _)| *s != slot) {
                        stale = POLL;
                    }
                    let read = blocks.finalized_summaries().await;
                    let missing = read.as_ref().is_err_and(period::not_found);
                    // A streak of 404s ends with a state read, not with another failure.
                    let was_missing = state_missing;
                    if missing || read.is_ok() {
                        state_missing = missing;
                    }
                    if was_missing && read.is_ok() {
                        info!(
                            "blocks1: period {period}: --beacon serves its finalized state again"
                        );
                    }
                    match read {
                        Ok((at, roots)) => {
                            pause = POLL;
                            if let Some(root) = roots.get(index) {
                                return Ok(*root);
                            }
                            let why = format!(
                                "the finalized state (slot {at}) holds {} summaries, \
                                 period {period} needs {}",
                                roots.len(),
                                index + 1
                            );
                            info!("blocks1: period {period}: {why}: waiting");
                            // A state older than its header may soon be followed by the
                            // header's own: read again after a growing pause.
                            let again = if at >= slot {
                                until
                            } else {
                                // From the read's end: it may take longer than `stale`.
                                let again = tokio::time::Instant::now() + stale;
                                stale = (stale * 2).min(PAUSE_MAX);
                                again
                            };
                            lacked = Some((slot, why.clone(), again));
                            (POLL, why)
                        }
                        Err(e) if period::refused(&e) => {
                            bail!("period {period}: --beacon's finalized state: {e:#}")
                        }
                        Err(e) if missing => {
                            pause = POLL;
                            if !was_missing {
                                warn!(
                                    "blocks1: period {period}: --beacon has no finalized state \
                                     ({e:#}): waiting; it may not be there yet, or the node \
                                     serves no debug API"
                                );
                            } else {
                                debug!("blocks1: period {period}: {e:#}: waiting");
                            }
                            (POLL, format!("{e:#}"))
                        }
                        Err(e) => {
                            let wait = pause;
                            pause = (pause * 2).min(PAUSE_MAX);
                            warn!(
                                "blocks1: period {period}: --beacon's finalized state: {e:#}: \
                                 trying again in {} s",
                                wait.min(
                                    until.saturating_duration_since(tokio::time::Instant::now())
                                )
                                .as_secs()
                            );
                            (wait, format!("{e:#}"))
                        }
                    }
                }
                // An outage, or a node restarting: polled like the lag, warned about once.
                Err(e) => {
                    if !was_down {
                        warn!(
                            "blocks1: period {period}: --beacon's finalized header: {e:#}: waiting"
                        );
                    }
                    (POLL, format!("{e:#}"))
                }
            };
            let now = tokio::time::Instant::now();
            if now >= until {
                bail!(
                    "period {period}: no finalized state with its summary in {} minutes: {why}",
                    WAIT.as_secs() / 60
                );
            }
            tokio::time::sleep(wait.min(until - now)).await;
        }
    }

    /// The block after `to`, once finalized: it tells whether `to` ends a period.
    async fn next_after(&self, to: u64) -> Result<crate::chain::VerifiedBlock> {
        let until = tokio::time::Instant::now() + WAIT;
        loop {
            let head = finalized(&self.provider).await?;
            if head > to {
                return with_retry(to + 1, || {
                    crate::chain::fetch_verified_block(&self.provider, to + 1)
                })
                .await;
            }
            ensure!(
                tokio::time::Instant::now() < until,
                "blocks1 ends after block {to}: block {} was not finalized in {} minutes",
                to + 1,
                WAIT.as_secs() / 60
            );
            tokio::time::sleep(POLL).await;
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

    /// [`Self::end_now`], cut short by a Ctrl-C, before or during it: blocks1 is then left
    /// as it was (its state changes only once every file is stored), and a run with the same
    /// `--to` and `--end` ends it.
    async fn end(&mut self, sink: &Sink) -> Result<Vec<Prepared>> {
        unless_stopped(self.stop.clone(), self.end_now(sink)).await
    }

    /// The end, when a bounded run has published its last block: the last period's record
    /// and the end record, or an error when `to` does not end a period.
    async fn end_now(&mut self, sink: &Sink) -> Result<Vec<Prepared>> {
        let Some(to) = end_due(self.publisher.state(), self.end)? else {
            return Ok(Vec::new());
        };
        // Before the wait for the next block: an end that cannot be published.
        self.publisher.can_end()?;
        let last = self
            .publisher
            .state()
            .last
            .context("an end before any block")?;
        info!(
            "blocks1: ending after block {to}, waiting for block {}",
            to + 1
        );
        let next = self.next_after(to).await?;
        // An error, after the other datasets' `finish` (the follower runs them all); blocks1
        // is resumable.
        check_boundary(&self.eras, to, last.period, next.header.timestamp)?;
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

/// `f`, unless the stop flag is or turns true before it is done. An `f` with nothing to wait
/// for (an end with nothing to do: no --end, ended, stopped before --to) returns before the
/// flag is looked at. Any real end asks the node first, so a Ctrl-C pressed before it abandons
/// it: the user asked to stop. Dropped mid-store, a Bee writer warns that its uploads stopped.
async fn unless_stopped<T>(
    mut stop: tokio::sync::watch::Receiver<bool>,
    f: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        r = f => r,
        Ok(_) = stop.wait_for(|s| *s) => {
            bail!("interrupted while ending: a run with the same --to and --end ends it")
        }
    }
}

/// The block blocks1 ends after, when this run is to end it: `--end` was given, blocks1 has
/// not ended, and it published up to `--to` exactly. A run stopped before `--to` (Ctrl-C) ends
/// nothing, and a later run goes on; one past `--to` cannot end there.
fn end_due(state: &State, end: Option<u64>) -> Result<Option<u64>> {
    let (Some(to), Some(last), false) = (end, state.last, state.ended) else {
        return Ok(None);
    };
    if last.number < to {
        return Ok(None);
    }
    ensure!(
        last.number == to,
        "blocks1 cannot end after block {to} (--to with --end): it has published up to \
         block {} already",
        last.number
    );
    Ok(Some(to))
}

/// Refuses an end after block `to`, of `period`, unless the block after it (at `next_time`)
/// starts a later period: blocks1 ends on a period boundary.
fn check_boundary(eras: &BeaconEras, to: u64, period: u64, next_time: u64) -> Result<()> {
    if eras.slot_of(next_time)? / SLOTS_PER_PERIOD > period {
        return Ok(());
    }
    let end_slot = (period + 1) * SLOTS_PER_PERIOD;
    bail!(
        "blocks1 not ended: it ends on a period boundary, and block {to} does not end period \
         {period}: block {} is in it too. Run on with a later --to and --end: the period's \
         last block is the one before the first block at or after slot {end_slot} (unix time \
         {}). Nothing of the end is published.",
        to + 1,
        eras.genesis_time + end_slot * eras.seconds_per_slot
    )
}

/// The chain spec of `--beacon`. At a period close (`patient`) a node that does not answer, or
/// answers 5xx or 429, is waited for up to [`WAIT`], as the period record waits for it. At
/// start-up, and on any other failure, it fails at once: a supervisor restarts the run.
async fn chain_spec(api: &BeaconApi, patient: bool) -> Result<ChainSpec> {
    let until = tokio::time::Instant::now() + WAIT;
    loop {
        match api.chain_spec().await {
            Ok(spec) => return Ok(spec),
            Err(e)
                if patient && HttpStatus::transient(&e) && tokio::time::Instant::now() < until =>
            {
                warn!("blocks1: reading the chain spec of --beacon: {e:#} (waiting)");
                tokio::time::sleep(POLL).await;
            }
            Err(e) => return Err(e.context("reading the chain spec of --beacon")),
        }
    }
}

/// The finalized block's number, a failed query retried.
async fn finalized(provider: &impl Provider) -> Result<u64> {
    let block = with_retry_of("the finalized block", || async {
        provider
            .get_block_by_number(BlockNumberOrTag::Finalized)
            .await
            .context("querying the finalized block")
    })
    .await?;
    Ok(block
        .context("the node reports no finalized block")?
        .header
        .number)
}

/// Refuses `next`, the first block of a new period, when a fork blocks1 does not hash reaches
/// into that period: blocks1 stops at the boundary before it, and the window is ended there.
fn check_not_stopped(
    eras: &BeaconEras,
    next: &alloy::consensus::Header,
    last: super::publish::Last,
) -> Result<()> {
    let period = eras.slot_of(next.timestamp)? / SLOTS_PER_PERIOD;
    let period_end = (period + 1) * SLOTS_PER_PERIOD - 1;
    if eras.fork_at(period_end) < Some(Fork::Later) {
        return Ok(());
    }
    let last = last.number;
    bail!(
        "blocks1 stops before period {period}: a fork it does not hash yet (one after Gloas \
         that --beacon schedules) reaches into it. Block {last} is the last it publishes; \
         the window cannot be ended there yet (an end after a Gloas block is not built: \
         docs/blocks1.md, open point 1), and goes on only with a build that hashes the fork"
    )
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

/// The wall clock, in unix seconds.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Checks blocks1's static table of the chain against the beacon node's spec: the clock,
/// Capella's period and every fork's first slot must agree. Returns the first slot of the
/// first fork the node schedules after the last one blocks1 hashes (a new body schema),
/// where blocks1 stops. A fork of blocks1's table that is still ahead at `now` (unix
/// seconds) and that the node does not schedule at all is only warned about: a node release
/// from before the fork was scheduled serves the same chain until then, and after it the
/// check fails.
fn check_eras(eras: &BeaconEras, spec: &ChainSpec, chain_id: u64, now: u64) -> Result<Option<u64>> {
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
    let scheduled: Vec<u64> = spec.forks.iter().map(|(e, _)| slot(*e)).collect();
    let now_slot = now.saturating_sub(eras.genesis_time) / eras.seconds_per_slot;
    let newest = eras.forks.iter().map(|(_, s)| *s).max().unwrap_or(0);
    for (fork, first) in &eras.forks {
        if scheduled.contains(first) {
            continue;
        }
        // Ahead, the newest of the table, and nothing the node schedules in its place.
        let unscheduled = *first > now_slot
            && *first == newest
            && scheduled.iter().all(|s| *s < newest)
            && !(*fork == Fork::Gloas && spec.gloas_epoch.is_some());
        ensure!(
            unscheduled,
            "--beacon schedules no fork at slot {first}, where blocks1 has {}",
            fork.name()
        );
        warn!(
            "blocks1: --beacon does not schedule {} yet, which blocks1 has at slot {first}: \
             upgrade the node before then",
            fork.name()
        );
    }
    // A fork after the newest blocks1 hashes: blocks1 stops before the first. So does a
    // Gloas the node schedules on a chain whose table has none.
    let knows_gloas = eras.forks.iter().any(|(f, _)| *f == Fork::Gloas);
    Ok(spec
        .gloas_epoch
        .filter(|_| !knows_gloas)
        .map(slot)
        .into_iter()
        .chain(scheduled.into_iter().filter(|s| *s > newest))
        .min())
}

/// Refuses a new blocks1 under a key that published one on this chain already: its records
/// are write-once, and a second index would write others under the same identifiers.
async fn refuse_published_origin(bee: &Bee, chain_id: u64, owner: Address) -> Result<()> {
    let address = soc::soc_address(&origin_id(chain_id), &owner);
    let found = bee
        .clone()
        .with_retries(2)
        .get_chunk_if_any(&address)
        .await
        .with_context(|| {
            format!("looking for a blocks1 origin of owner {owner} before a new index")
        })?;
    match found {
        Some(raw) => {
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
        None => {
            warn!(
                "no blocks1 origin for owner {owner} on chain {chain_id} (a 404, or Bee's 500 \
                 \"read chunk failed\"), a new index"
            );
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
            if let (Some(_), Some(last)) = (
                self.publisher.period_due(&b.header)?,
                self.publisher.state().last,
            ) {
                let chain_id = self.publisher.chain_id();
                self.read_forks(chain_id).await?;
                // Before the period record is built: a block the publisher would refuse
                // anyway would throw it away.
                check_not_stopped(&self.eras, &b.header, last)?;
            }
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

/// `--blocks1-codec`, from the next block on. No record of that block is out yet: the
/// follower saves a block's state with its records before it puts them, so the block after
/// the saved one was never published, and its records can take the new codec. An ended
/// dataset publishes nothing more: the flag is only warned about.
fn switch_codec(state: &mut State, codec: Option<Compression>) {
    let Some(c) = codec.filter(|&c| c != state.codec) else {
        return;
    };
    if state.ended {
        warn!(codec = %c, "blocks1 has ended: --blocks1-codec changes nothing");
        return;
    }
    info!(
        from = %state.codec,
        to = %c,
        next = state.last.map(|l| l.number + 1),
        "blocks1: body and receipts files change codec"
    );
    state.codec = c;
}

#[cfg(test)]
mod tests {
    use super::super::publish::Last;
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
    /// ETH2SWARM_BEACON=<beacon node URL> cargo test -- --ignored an_ended_export_verifies`.
    #[tokio::test]
    #[ignore]
    async fn an_ended_export_verifies() {
        let dir = std::env::var("ETH2SWARM_BLOCKS1_EXPORT").unwrap();
        let dir = std::path::Path::new(&dir);
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("addr1-export.json")).unwrap()).unwrap();
        let owner: Address = meta["owner"].as_str().unwrap().parse().unwrap();
        let url = std::env::var("ETH2SWARM_BEACON").unwrap().parse().unwrap();
        let beacon = BeaconBlocks::new(url, BeaconEras::mainnet()).unwrap();
        let (_, roots) = beacon.finalized_summaries().await.unwrap();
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

    /// An export of a window that has not ended, read back and verified block by block:
    /// `ETH2SWARM_BLOCKS1_EXPORT=<out>/blocks1 ETH2SWARM_BLOCKS1_CHAIN=<chain ID>
    /// ETH2SWARM_BLOCKS1_TOP=<its last block> ETH2SWARM_BEACON=<beacon node URL> cargo test --
    /// --ignored an_open_export_verifies`. The summaries are the beacon node's, and the last
    /// block stands in for the light client's finalized block, its hash taken from its own
    /// record: the test checks the dataset against the beacon chain, not that block. Prints
    /// how many blocks their period record proved and how many were walked to.
    #[tokio::test]
    #[ignore]
    async fn an_open_export_verifies() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
        let dir = var("ETH2SWARM_BLOCKS1_EXPORT");
        let dir = std::path::Path::new(&dir);
        let chain: u64 = var("ETH2SWARM_BLOCKS1_CHAIN").parse().unwrap();
        let top: u64 = var("ETH2SWARM_BLOCKS1_TOP").parse().unwrap();
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("addr1-export.json")).unwrap()).unwrap();
        let owner: Address = meta["owner"].as_str().unwrap().parse().unwrap();
        let eras = BeaconEras::for_chain(chain).unwrap();
        let beacon =
            BeaconBlocks::new(var("ETH2SWARM_BEACON").parse().unwrap(), eras.clone()).unwrap();
        let (_, roots) = beacon.finalized_summaries().await.unwrap();
        let r = Reader::new(load(dir), owner, chain).unwrap();
        let (_, _, hash) = r.record(top).await.unwrap();
        let trusted = r.trusted((top, hash), false, &roots).await.unwrap();
        let first = r.origin().await.unwrap().first_block;
        let (mut by_period, mut walked, mut gloas, mut txs) = (0, 0, 0, 0);
        for n in first..=top {
            let v = r.verify(n, &trusted).await.unwrap();
            match v.by {
                By::Period => by_period += 1,
                By::Walk => walked += 1,
            }
            if eras.proves_parent(eras.slot_of(v.header.timestamp).unwrap()) {
                gloas += 1;
            }
            let body = r.body(&v).await.unwrap();
            assert_eq!(body.transactions.len(), r.receipts(&v).await.unwrap().len());
            txs += body.transactions.len();
        }
        println!(
            "blocks {first}..={top}: {by_period} proven by a period record, {walked} walked \
             to, {gloas} of them Gloas blocks, {txs} transactions verified"
        );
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
        // Before and after Gloas (epoch 505,600), in unix seconds.
        let gloas = 505_600 * 32;
        let (early, late) = (
            eras.genesis_time + 12 * (gloas - 1),
            eras.genesis_time + 12 * gloas,
        );
        assert_eq!(check_eras(&eras, &mainnet(), 1, early).unwrap(), None);
        assert!(check_eras(&eras, &mainnet(), 100, early).is_err());
        let mut s = mainnet();
        s.genesis_time += 1;
        assert!(check_eras(&eras, &s, 1, early).is_err());
        let mut s = mainnet();
        s.capella_epoch += 256;
        assert!(check_eras(&eras, &s, 1, early).is_err());
        // A fork moved is refused.
        let mut s = mainnet();
        s.forks[6].0 += 1;
        assert!(check_eras(&eras, &s, 1, early).is_err());
        // A node that does not schedule Gloas (`mainnet()`: an older release) is taken
        // until the fork, and refused from it on.
        assert!(check_eras(&eras, &mainnet(), 1, late).is_err());
        // One that has Gloas elsewhere, or another fork at or after it, is refused.
        for epoch in [505_599, 505_601] {
            let mut s = mainnet();
            s.forks.push((epoch, [7, 0, 0, 0]));
            s.gloas_epoch = Some(epoch);
            assert!(check_eras(&eras, &s, 1, early).is_err(), "{epoch}");
        }
        let mut s = mainnet();
        s.forks.push((600_000, [8, 0, 0, 0]));
        assert!(check_eras(&eras, &s, 1, early).is_err());
        // With Gloas where blocks1 has it: nothing to stop at, before and after the fork.
        let mut s = mainnet();
        s.forks.push((505_600, [7, 0, 0, 0]));
        s.gloas_epoch = Some(505_600);
        assert_eq!(check_eras(&eras, &s, 1, early).unwrap(), None);
        assert_eq!(check_eras(&eras, &s, 1, late).unwrap(), None);
        // A fork after Gloas is where blocks1 stops: the first of them.
        s.forks.push((700_000, [9, 0, 0, 0]));
        s.forks.push((600_000, [8, 0, 0, 0]));
        assert_eq!(check_eras(&eras, &s, 1, late).unwrap(), Some(600_000 * 32));
    }

    #[test]
    fn an_end_is_due_at_to_exactly() {
        let last = |number| Last {
            number,
            hash: B256::ZERO,
            period: 1_700,
        };
        let state = |n, ended| State {
            last: Some(last(n)),
            ended,
            ..State::default()
        };
        assert_eq!(end_due(&state(10, false), Some(10)).unwrap(), Some(10));
        // No --end, ended already, nothing published, or stopped before --to: nothing to do.
        assert_eq!(end_due(&state(10, false), None).unwrap(), None);
        assert_eq!(end_due(&state(10, true), Some(10)).unwrap(), None);
        assert_eq!(end_due(&State::default(), Some(10)).unwrap(), None);
        assert_eq!(end_due(&state(9, false), Some(10)).unwrap(), None);
        // Published past --to.
        let e = end_due(&state(11, false), Some(10)).unwrap_err();
        assert!(e.to_string().contains("up to block 11"), "{e}");
    }

    #[test]
    fn an_end_is_on_a_period_boundary() {
        let eras = BeaconEras::mainnet();
        let time = |slot: u64| eras.genesis_time + slot * eras.seconds_per_slot;
        let p = 1_700;
        let first_of_next = (p + 1) * SLOTS_PER_PERIOD;
        // The next block in the next period, even after missed slots.
        check_boundary(&eras, 10, p, time(first_of_next)).unwrap();
        check_boundary(&eras, 10, p, time(first_of_next + 5)).unwrap();
        // The next block still in the period.
        let e = check_boundary(&eras, 10, p, time(first_of_next - 1)).unwrap_err();
        assert!(e.to_string().contains("does not end period 1700"), "{e}");
    }

    #[tokio::test]
    async fn a_stop_abandons_an_end_that_waits() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        // Nothing to wait for: done before the flag is looked at.
        tx.send(true).unwrap();
        assert_eq!(
            unless_stopped(rx.clone(), async { Ok(1) }).await.unwrap(),
            1
        );
        // An end that waits: abandoned on a flag set before it.
        let slow = || async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(2)
        };
        assert!(unless_stopped(rx.clone(), slow()).await.is_err());
        // And on one set during it.
        let (tx, rx) = tokio::sync::watch::channel(false);
        let set = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            tx.send(true).unwrap();
        };
        let (r, ()) = tokio::join!(unless_stopped(rx, slow()), set);
        let e = r.unwrap_err();
        assert!(e.to_string().contains("interrupted while ending"), "{e}");
    }

    #[test]
    fn a_period_a_stop_reaches_into_is_refused_before_it_is_built() {
        let mut eras = BeaconEras::mainnet();
        let p = 2_100;
        let header = |slot: u64| alloy::consensus::Header {
            timestamp: eras.genesis_time + slot * eras.seconds_per_slot,
            ..Default::default()
        };
        let next = header(p * SLOTS_PER_PERIOD);
        let last = Last {
            number: 7,
            hash: B256::ZERO,
            period: p - 1,
        };
        check_not_stopped(&eras, &next, last).unwrap();
        // A fork inside period p: its first block is refused, naming where to end.
        eras.stop_before(p * SLOTS_PER_PERIOD + 100);
        let e = check_not_stopped(&eras, &next, last).unwrap_err();
        assert!(e.to_string().contains("Block 7 is the last"), "{e}");
    }

    #[test]
    fn a_stop_before_a_fork_takes_the_earliest() {
        let mut eras = BeaconEras::mainnet();
        let gloas = eras.forks.last().unwrap().1;
        eras.stop_before(gloas + 64_000);
        eras.stop_before(gloas + 32_000);
        eras.stop_before(gloas + 96_000);
        assert_eq!(eras.forks.last(), Some(&(Fork::Later, gloas + 32_000)));
        assert_eq!(eras.fork_at(gloas + 31_999), Some(Fork::Gloas));
        assert_eq!(
            eras.forks.iter().filter(|(f, _)| *f == Fork::Later).count(),
            1
        );
        // A stop before Gloas's own slot replaces it: nothing from the stop on is hashed.
        eras.stop_before(gloas - 8_192);
        assert_eq!(eras.forks.last(), Some(&(Fork::Later, gloas - 8_192)));
        assert_eq!(eras.fork_at(gloas), Some(Fork::Later));
    }

    #[test]
    fn a_codec_is_kept_unless_asked_for_and_an_ended_dataset_keeps_its_own() {
        let mut s = State::default();
        switch_codec(&mut s, None);
        assert_eq!(s.codec, Compression::None);
        switch_codec(&mut s, Some(Compression::Zstd));
        assert_eq!(s.codec, Compression::Zstd);
        switch_codec(&mut s, None);
        assert_eq!(s.codec, Compression::Zstd);
        s.ended = true;
        switch_codec(&mut s, Some(Compression::None));
        assert_eq!(s.codec, Compression::Zstd);
    }
}
