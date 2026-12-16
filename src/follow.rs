//! `ethswarm follow`: one follower that publishes the explorer's datasets block by block
//! (`docs/explorer-follower-plan.md`, "One follower, one order";
//! `docs/explorer-follower-interfaces.md`).
//!
//! Each finalized block is fetched once, checked against its hash ([`fetch_full_block`]),
//! and handed to every dataset in a fixed order. (addr1 still fetches its unit's blocks
//! again itself, through `addr-import`'s slice builder, until M4 builds it from these.) A dataset publishes its deterministic
//! objects through its own [`Sink`] and returns the records to write ahead. The follower then
//! saves every dataset's state with those records as prepared, publishes them, and marks the
//! block done. A run that finds prepared records publishes exactly those again before it
//! fetches anything, so a stop anywhere redoes at most one block's deterministic objects.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use alloy::eips::BlockNumberOrTag;
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::addr::fetch::{FullBlock, fetch_full_block};
use crate::addr::io::write_atomic;
use crate::sink::Sink;

/// Name of the follower's state file in its state directory.
pub const STATE_FILE: &str = "follow.json";

/// The order datasets publish in, which is also the order of their records: a reader trusts
/// a dataset's record only once those before it in this list are complete for the block.
pub const ORDER: [&str; 5] = ["blocks1", "tx1", "addr1", "state1", "lc1"];

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One finalized block, checked against its hash, as every dataset sees it.
pub type Block = FullBlock;

/// A record to write ahead: saved in the state file before it is published, and published
/// again unchanged by a run that finds it there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepared {
    pub identifier: B256,
    #[serde(with = "alloy::hex::serde")]
    pub payload: Vec<u8>,
    /// Short-lived: published on the sink's rolling batch ([`Sink::put_record_short`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub short: bool,
}

impl Prepared {
    /// A record, refused when it is larger than one SOC holds ([`crate::sink::RECORD_MAX`]):
    /// written ahead, it would fail to publish on every resumed run.
    pub fn new(identifier: B256, payload: Vec<u8>) -> Result<Self> {
        let p = Self {
            identifier,
            payload,
            short: false,
        };
        p.check()?;
        Ok(p)
    }

    fn check(&self) -> Result<()> {
        ensure!(
            self.payload.len() <= crate::sink::RECORD_MAX,
            "record {} is {} bytes, more than one SOC holds ({}): publish it as a file and \
             name it in a record",
            self.identifier,
            self.payload.len(),
            crate::sink::RECORD_MAX
        );
        Ok(())
    }
}

/// `records` as `dataset` returned them, each checked before the state saves it.
fn checked(dataset: &str, records: Vec<Prepared>) -> Result<Vec<Prepared>> {
    for r in &records {
        r.check()
            .map_err(|e| BadRecord(format!("a record of {dataset}: {e:#}")))?;
    }
    Ok(records)
}

/// A record a dataset returned that cannot be published. The dataset has already moved
/// past it, so a retry would skip it: it ends even a clock-only run.
#[derive(Debug)]
struct BadRecord(String);

impl std::fmt::Display for BadRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BadRecord {}

/// A dataset that could not put itself back after a failed tick (the promise of
/// [`Dataset::needs_blocks`] broken): a retry would skip or repeat records, so it ends even
/// a clock-only run.
#[derive(Debug)]
pub struct NotPutBack(pub String);

impl std::fmt::Display for NotPutBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotPutBack {}

/// A dataset the follower publishes (`docs/explorer-follower-interfaces.md`, "Dataset").
pub trait Dataset: Send {
    /// "blocks1", "tx1", …: its section of the state file and its export subdirectory.
    fn name(&self) -> &'static str;
    /// The first block it still needs: blocks before it are not handed to it. `u64::MAX` once
    /// it has ended for good (blocks1's end record): it is handed no block, and the follower
    /// stops when every dataset of the window has ended.
    fn resume_from(&self) -> u64;
    /// Publishes the deterministic objects `block` adds and returns the records to write
    /// ahead for it. Its objects are stored when the future resolves, except those of a
    /// background merge the dataset tracks itself.
    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>>;
    /// On a clean stop: waits for its background work and returns any records it makes due.
    fn finish<'a>(&'a mut self, sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>>;
    /// Its progress, saved with its records and handed back to its constructor on resume.
    fn state(&self) -> serde_json::Value;
    /// Called while the follower waits for the next finalized block (once per poll, after
    /// every finalized block is published): records that come due without a block, such as
    /// a light-client update while finality stalls. Saved and published like a block's.
    fn tick<'a>(&'a mut self, _sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Whether it reads the execution blocks. A run whose datasets all say no (lc1 alone,
    /// which follows the beacon chain's clock) fetches no blocks and only ticks, and retries
    /// a failed tick a slot later instead of stopping. Answering `false` therefore commits a
    /// dataset to leaving itself as it was when [`Self::tick`] fails (lc1:
    /// `Publisher::reset`), so that the retry neither skips nor repeats a record.
    fn needs_blocks(&self) -> bool {
        true
    }
    /// Why its last tick published nothing although what it tried failed (lc1: a beacon
    /// node down, or its answer unusable), for a dataset that logs such failures instead of
    /// returning them. A clock-only run counts such a tick as failed, so that an outage that lasts
    /// ends the run.
    fn stalled(&self) -> Option<String> {
        None
    }
}

/// One dataset's part of the state file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DatasetState {
    /// What [`Dataset::state`] returned at the last save.
    pub state: serde_json::Value,
    /// Records saved and not yet known to be published, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prepared: Vec<Prepared>,
    /// For an export (`--out`): the length of its log at the last save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_len: Option<u64>,
    /// Streaming to Bee: every batch its objects were stamped with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub batches: Vec<B256>,
}

/// The follower's state file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub chain_id: u64,
    pub owner: Address,
    /// The first block of the window, fixed by the first run.
    pub from: u64,
    /// The last block every dataset has published, with its hash: the next block must be
    /// its child. `None` before the first block.
    pub last: Option<(u64, B256)>,
    pub datasets: BTreeMap<String, DatasetState>,
}

impl State {
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(STATE_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes)
                    .with_context(|| format!("reading {}", path.display()))?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Writes the state durably (a synced temporary file renamed over the old one).
    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        write_atomic(&dir.join(STATE_FILE), &serde_json::to_vec_pretty(self)?)
    }

    /// The next block to fetch: the block after the last one done, or the window's start.
    fn next_block(&self) -> u64 {
        self.last.map_or(self.from, |(n, _)| n + 1)
    }
}

/// Holds the state directory for one run: two followers on one directory would write the
/// same records from diverging states.
pub struct StateLock(#[allow(dead_code)] std::fs::File);

impl StateLock {
    pub fn acquire(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("follow.lock");
        let f =
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        match f.try_lock() {
            Ok(()) => Ok(Self(f)),
            Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
                "another follower holds {} (one follower per state directory)",
                path.display()
            ),
            // Not another follower: a file system that cannot lock, say.
            Err(std::fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("locking {}", path.display()))
            }
        }
    }
}

/// A dataset with its sink.
pub struct Published {
    pub dataset: Box<dyn Dataset>,
    pub sink: Sink,
}

pub struct FollowOptions {
    pub state_dir: PathBuf,
    /// Stop after this block (inclusive); without it, follow the chain until stopped.
    pub to: Option<u64>,
    /// Blocks fetched ahead of the one being published.
    pub prefetch: usize,
}

/// How long the follower waits between looks for a newly finalized block (one slot).
const POLL: std::time::Duration = std::time::Duration::from_secs(12);
/// Polls of the finalized block that may fail in a row (about 5 minutes) before the run stops.
const POLL_FAILURES: u32 = 25;

/// How long a clock-only run rides out ticks that fail in a row (a beacon node or Bee node
/// that is down for a while) before it stops: measured from the start of the first failed
/// tick, so a tick that hangs in its timeouts counts with its time. The run stops at the end
/// of the first failed tick past it.
/// Measured on the process's monotonic clock (tokio's `Instant`, which tests pause), which
/// does not run while the host is suspended.
const TICK_FAILURE_TIME: std::time::Duration = std::time::Duration::from_secs(3600);

/// Test hook: `ETH2SWARM_FOLLOW_FAILPOINT=before-records` or `after-records` stops a run
/// around the publication of a block's records, as a crash would.
fn failpoint(name: &str) -> Result<()> {
    match std::env::var("ETH2SWARM_FOLLOW_FAILPOINT") {
        Ok(v) if v == name => bail!("failpoint {name}"),
        _ => Ok(()),
    }
}

/// The last finalized block.
async fn finalized(provider: &impl Provider) -> Result<u64> {
    Ok(provider
        .get_block_by_number(BlockNumberOrTag::Finalized)
        .await
        .context("querying the finalized block")?
        .context("the node reports no finalized block")?
        .header
        .number)
}

/// Saves the state with every sink checkpointed first and committed after: an export's log
/// is synced before the state records its length, and released to the uploader only after.
fn save(state: &mut State, sets: &[Published], dir: &Path) -> Result<()> {
    save_except(state, sets, dir, &[])
}

/// [`save`], but the datasets named in `failed` keep the state and sink they last saved:
/// a `finish` that failed may have left its state half changed.
fn save_except(state: &mut State, sets: &[Published], dir: &Path, failed: &[&str]) -> Result<()> {
    let sets: Vec<&Published> = sets
        .iter()
        .filter(|p| !failed.contains(&p.dataset.name()))
        .collect();
    let mut saved = Vec::with_capacity(sets.len());
    for p in &sets {
        let s = p.sink.checkpoint()?;
        let d = state.datasets.entry(p.dataset.name().into()).or_default();
        d.state = p.dataset.state();
        s.record(&mut d.export_len, &mut d.batches);
        saved.push(s);
    }
    state.save(dir)?;
    for (p, s) in sets.iter().zip(&saved) {
        p.sink.commit(s)?;
    }
    Ok(())
}

/// Publishes every prepared record of `state`, in dataset order, then saves it without them.
async fn publish_prepared(state: &mut State, sets: &[Published], dir: &Path) -> Result<()> {
    publish_prepared_except(state, sets, dir, &[]).await
}

/// [`publish_prepared`], saving with [`save_except`].
async fn publish_prepared_except(
    state: &mut State,
    sets: &[Published],
    dir: &Path,
    failed: &[&str],
) -> Result<()> {
    let mut any = false;
    for p in sets.iter().filter(|p| !failed.contains(&p.dataset.name())) {
        let records = state
            .datasets
            .get(p.dataset.name())
            .map(|d| d.prepared.clone())
            .unwrap_or_default();
        for r in records {
            if r.short {
                // Short-lived records are optional (a later epoch writes a newer one): one
                // that cannot go out is dropped, never holding up the others.
                if let Err(e) = p.sink.put_record_short(r.identifier, r.payload).await {
                    tracing::warn!("{}: a short-lived record dropped: {e:#}", p.dataset.name());
                }
            } else {
                p.sink.put_record(r.identifier, r.payload).await?;
            }
            any = true;
        }
    }
    if any {
        failpoint("after-records")?;
        for (name, d) in state.datasets.iter_mut() {
            if !failed.contains(&name.as_str()) {
                d.prepared.clear();
            }
        }
        save_except(state, sets, dir, failed)?;
    }
    Ok(())
}

/// Hands `block` to every dataset that still needs it, then writes its records ahead and
/// publishes them, and records the block as done.
async fn publish_block(
    state: &mut State,
    sets: &mut [Published],
    block: &Block,
    dir: &Path,
) -> Result<()> {
    let number = block.block.header.number;
    for p in sets.iter_mut() {
        if number < p.dataset.resume_from() {
            continue;
        }
        let records = p
            .dataset
            .block(block, &p.sink)
            .await
            .with_context(|| format!("{} at block {number}", p.dataset.name()))?;
        let records = checked(p.dataset.name(), records)?;
        state
            .datasets
            .entry(p.dataset.name().into())
            .or_default()
            .prepared
            .extend(records);
    }
    // A block before the last one done (a per-unit dataset reading its unit again) does not
    // move the follower back.
    if state.last.is_none_or(|(n, _)| number > n) {
        state.last = Some((number, block.block.hash));
    }
    // Written ahead: the records and the block's end are saved before any record is sent.
    save(state, sets, dir)?;
    if state.datasets.values().any(|d| !d.prepared.is_empty()) {
        failpoint("before-records")?;
    }
    publish_prepared(state, sets, dir).await
}

/// Calls every dataset's [`Dataset::tick`], and saves and publishes the records it returns.
async fn tick(state: &mut State, sets: &mut [Published], dir: &Path) -> Result<()> {
    let mut any = false;
    for p in sets.iter_mut() {
        let records = p
            .dataset
            .tick(&p.sink)
            .await
            .with_context(|| format!("{} while waiting", p.dataset.name()))?;
        let records = checked(p.dataset.name(), records)?;
        any |= !records.is_empty();
        state
            .datasets
            .entry(p.dataset.name().into())
            .or_default()
            .prepared
            .extend(records);
    }
    if any {
        save(state, sets, dir)?;
        publish_prepared(state, sets, dir).await?;
    }
    Ok(())
}

/// Calls every dataset's [`Dataset::finish`] and publishes what they return. One that fails
/// does not keep the others from finishing: its error is returned after the rest are saved
/// and published.
async fn finish(state: &mut State, sets: &mut [Published], dir: &Path) -> Result<()> {
    let mut failed: Option<anyhow::Error> = None;
    let mut names = Vec::new();
    for p in sets.iter_mut() {
        let name = p.dataset.name();
        let records = p
            .dataset
            .finish(&p.sink)
            .await
            .and_then(|r| checked(name, r))
            .with_context(|| format!("finishing {name}"));
        match records {
            Ok(records) => state
                .datasets
                .entry(name.into())
                .or_default()
                .prepared
                .extend(records),
            Err(e) => {
                warn!("{e:#}");
                names.push(name);
                failed.get_or_insert(e);
            }
        }
    }
    let published = match save_except(state, sets, dir, &names) {
        Ok(()) => publish_prepared_except(state, sets, dir, &names).await,
        Err(e) => Err(e),
    };
    match (failed, published) {
        (None, r) => r,
        (Some(e), Ok(())) => Err(e),
        (Some(e), Err(p)) => Err(p.context(format!("after {e:#}"))),
    }
}

/// Runs the follower over `sets` (in [`ORDER`]) from `state`, until `opts.to` or until
/// `stop` resolves (Ctrl-C), and returns the state it ends with.
pub async fn run<P>(
    provider: &P,
    mut state: State,
    mut sets: Vec<Published>,
    opts: &FollowOptions,
    stop: impl Future<Output = ()>,
) -> Result<State>
where
    P: Provider + Clone + 'static,
{
    let dir = &opts.state_dir;
    let names: Vec<&str> = sets.iter().map(|p| p.dataset.name()).collect();
    let ordered: Vec<&str> = ORDER
        .iter()
        .copied()
        .filter(|n| names.contains(n))
        .collect();
    ensure!(
        names == ordered && names.len() == sets.len(),
        "datasets {names:?} are not in the follower's order {ORDER:?}, or not ones it knows"
    );
    // Datasets that follow only the clock: no block is fetched, the tick is all they get.
    let clock_only = sets.iter().all(|p| !p.dataset.needs_blocks());
    ensure!(
        !(clock_only && opts.to.is_some()),
        "datasets {names:?} read no blocks, so a run of them does not end at a block: drop \
         --to and stop it with Ctrl-C"
    );
    // Records saved but perhaps not published (the previous run stopped in between).
    publish_prepared(&mut state, &sets, dir).await?;
    // Saved once before the first block, so that a new window has a state file (and every
    // dataset its saved state) before a dataset writes into its work directory: a first
    // block that fails after that leaves a window a restart continues.
    save(&mut state, &sets, dir)?;
    // A per-unit dataset may need blocks before the last one done.
    let mut next = sets
        .iter()
        .map(|p| p.dataset.resume_from())
        .min()
        .unwrap_or(state.next_block())
        .min(state.next_block())
        .max(state.from);
    let mut last = state.last;
    tokio::pin!(stop);
    let prefetch = opts.prefetch.max(1);
    let mut failed_polls = 0;
    // A clock-only run: when the failed ticks in a row began (their count is failed_polls).
    let mut failing_since: Option<tokio::time::Instant> = None;
    'follow: loop {
        // A dataset that has ended for good (blocks1's end record) needs no block.
        if sets.iter().all(|p| p.dataset.resume_from() == u64::MAX) {
            info!("every dataset of the window has ended: nothing to follow");
            break;
        }
        if clock_only {
            // Run alone and unattended (lc1 after the explorer week): a failed tick is
            // logged and tried again a slot later, records left from it first. A dataset
            // returns records only once its objects are stored, and puts itself back when
            // it fails, so nothing is skipped. Records left in memory by a failed iteration
            // are saved before they are sent (write-ahead): a save that keeps failing
            // publishes nothing.
            let started = tokio::time::Instant::now();
            let ticked = async {
                if state.datasets.values().any(|d| !d.prepared.is_empty()) {
                    save(&mut state, &sets, dir)?;
                    publish_prepared(&mut state, &sets, dir).await?;
                }
                tick(&mut state, &mut sets, dir).await
            };
            let ticked = ticked.await.and_then(|()| {
                match sets.iter().find_map(|p| {
                    p.dataset
                        .stalled()
                        .map(|why| format!("{}: {why}", p.dataset.name()))
                }) {
                    Some(why) => Err(anyhow::anyhow!("nothing published: {why}")),
                    None => Ok(()),
                }
            });
            match ticked {
                Ok(()) => {
                    failed_polls = 0;
                    failing_since = None;
                }
                // A full batch is a stop, not a hitch: the owner names a new one. A record
                // that cannot be published would be skipped by a retry.
                Err(e)
                    if e.is::<crate::sink::BatchFull>()
                        || e.is::<BadRecord>()
                        || e.is::<NotPutBack>() =>
                {
                    return Err(e);
                }
                // What does not heal within TICK_FAILURE_TIME (an expired batch, a broken
                // export, a source gone) ends the run, so that a supervisor sees it.
                Err(e) => {
                    failed_polls += 1;
                    let since = *failing_since.get_or_insert(started);
                    if since.elapsed() >= TICK_FAILURE_TIME {
                        return Err(e.context(format!(
                            "{failed_polls} ticks in a row failed over {} min",
                            since.elapsed().as_secs() / 60
                        )));
                    }
                    warn!(
                        "tick {failed_polls} in a row failed ({} of {} min): {e:#}; trying \
                         again in a slot",
                        since.elapsed().as_secs() / 60,
                        TICK_FAILURE_TIME.as_secs() / 60
                    );
                }
            }
            tokio::select! {
                _ = &mut stop => break,
                _ = tokio::time::sleep(POLL) => {}
            }
            continue;
        }
        // A dropped connection or a node restart costs a poll, not the run: only a failure
        // that repeats for POLL_FAILURES polls in a row stops it.
        let head = match finalized(provider).await {
            Ok(head) => {
                failed_polls = 0;
                head
            }
            Err(e) if failed_polls + 1 < POLL_FAILURES => {
                failed_polls += 1;
                warn!("poll {failed_polls}/{POLL_FAILURES} failed: {e:#}");
                tokio::select! {
                    _ = &mut stop => break,
                    _ = tokio::time::sleep(POLL) => {}
                }
                continue;
            }
            Err(e) => {
                return Err(e.context(format!("{POLL_FAILURES} polls in a row failed")));
            }
        };
        let target = match opts.to {
            Some(to) => to.min(head),
            None => head,
        };
        let mut ahead = std::collections::VecDeque::new();
        while next <= target {
            while ahead.len() < prefetch && next + (ahead.len() as u64) <= target {
                let n = next + ahead.len() as u64;
                let p = provider.clone();
                ahead.push_back(tokio::spawn(async move { fetch_full_block(&p, n).await }));
            }
            let fetched = tokio::select! {
                biased;
                _ = &mut stop => break 'follow,
                f = ahead.pop_front().expect("one block ahead") => f,
            };
            let block = fetched.context("fetch task panicked")??;
            let header = &block.block.header;
            // Blocks already done are handed again only to datasets that need them, and must
            // be the same blocks.
            if let Some((n, hash)) = last.filter(|(n, _)| *n + 1 == next) {
                ensure!(
                    header.parent_hash == hash,
                    "block {next}'s parent is {}, not block {n} as published ({hash}): another \
                     chain?",
                    header.parent_hash
                );
            }
            if let Some((n, hash)) = state.last.filter(|(n, _)| *n == next) {
                ensure!(
                    block.block.hash == hash,
                    "block {n} is {}, not {hash} as published: another chain?",
                    block.block.hash
                );
            }
            publish_block(&mut state, &mut sets, &block, dir).await?;
            last = Some((next, block.block.hash));
            if next % 64 == 63 {
                info!(block = next, "published");
            }
            next += 1;
        }
        if opts.to.is_some_and(|to| next > to) {
            break;
        }
        tick(&mut state, &mut sets, dir).await?;
        tokio::select! {
            _ = &mut stop => break,
            _ = tokio::time::sleep(POLL) => {}
        }
    }
    finish(&mut state, &mut sets, dir).await?;
    info!(last = ?state.last.map(|(n, _)| n), "follower stopped");
    Ok(state)
}

/// A batch named for one dataset on the command line: `<dataset>=<batch id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatasetBatch {
    pub dataset: String,
    pub batch: B256,
}

impl std::str::FromStr for DatasetBatch {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let (dataset, batch) = s
            .split_once('=')
            .with_context(|| format!("{s}: expected <dataset>=<batch id>, e.g. blocks1=0x…"))?;
        ensure!(
            ORDER.contains(&dataset),
            "{dataset}: not a dataset of the follower ({ORDER:?})"
        );
        Ok(Self {
            dataset: dataset.into(),
            batch: batch
                .parse()
                .with_context(|| format!("{s}: not a batch id"))?,
        })
    }
}

/// What `ethswarm follow` was asked for.
pub struct FollowArgs {
    pub datasets: Vec<String>,
    pub state_dir: PathBuf,
    /// A first run: the window starts at this block.
    pub init_from: Option<u64>,
    pub to: Option<u64>,
    /// `--end`: the window ends for good after `to`.
    pub end: bool,
    /// Write each dataset to `<out>/<dataset>` instead of uploading.
    pub out: Option<PathBuf>,
    pub batches: Vec<DatasetBatch>,
    pub lower_batches: Vec<DatasetBatch>,
    pub grace_days: u64,
    pub slot_secs: u64,
    pub concurrency: usize,
    /// addr1: `TRACE` from `trace_block`.
    pub traces: bool,
    /// Stop once a batch's fullest bucket is this full (0 to 1).
    pub max_fill: f64,
    /// A beacon node's REST API, for the datasets that read the consensus layer (blocks1's
    /// period proofs, lc1).
    pub beacon: Option<alloy::transports::http::reqwest::Url>,
    /// lc1, first run: the trusted finalized block its light-client store starts from.
    pub lc1_anchor: Option<alloy::primitives::B256>,
    /// lc1: no summaries records, and postage records (docs/lc1-postage.md).
    pub lc1_options: crate::lc1::dataset::Options,
    /// lc1's rolling batches, for its per-epoch postage records (docs/rolling-batches.md).
    pub rolling: Option<crate::rolling::Settings>,
    /// blocks1, `--blocks1-codec`: how its files are stored from the next block on; `None`
    /// keeps its state's.
    pub blocks1_codec: Option<crate::blocks1::pack::Compression>,
}

/// What a dataset is opened with: its saved state (none for a new index), its own work
/// directory, and what the follower knows of the run.
pub struct OpenDataset<'a, P> {
    pub provider: &'a P,
    /// The Bee node the dataset streams to; `None` for an export.
    pub bee: Option<&'a crate::swarm::bee::Bee>,
    pub chain_id: u64,
    pub signer: &'a alloy::signers::local::PrivateKeySigner,
    /// The window's first block.
    pub from: u64,
    pub saved: Option<serde_json::Value>,
    /// `<state dir>/<dataset>/`, created.
    pub work_dir: PathBuf,
    /// `--beacon`: a beacon node's REST API.
    pub beacon: Option<&'a alloy::transports::http::reqwest::Url>,
    pub concurrency: usize,
    /// `--to` with `--end`: the window ends for good after this block. A dataset that ends
    /// (blocks1's end record) does so in its `finish` once it has published it.
    pub end: Option<u64>,
    /// Turns true on the first Ctrl-C. The follower stops after the block it is publishing;
    /// a dataset may cut its `finish` short on it with an error (blocks1 abandons its end,
    /// before or during it), and the others still finish.
    pub stop: tokio::sync::watch::Receiver<bool>,
}

/// Watches for Ctrl-C in a task of its own, not in a future `run` polls between blocks, so
/// that one is seen wherever the run is: the first sets `tx`, the second stops at once. On
/// unix one signal stream serves both, so that a quick second press is not lost. The task
/// ends when the returned guard is dropped.
fn ctrl_c_watch(tx: tokio::sync::watch::Sender<bool>) -> impl Drop {
    struct Abort(tokio::task::AbortHandle);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let task = tokio::spawn(async move {
        #[cfg(unix)]
        let mut signals =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()) {
                Ok(s) => s,
                Err(e) => {
                    // Without a handler, only the end of the window stops the run.
                    tracing::warn!("Ctrl-C cannot be caught ({e}); stop the follower with a kill");
                    return std::future::pending::<()>().await;
                }
            };
        #[cfg(unix)]
        let mut next = async || signals.recv().await.is_some();
        #[cfg(not(unix))]
        let next = async || tokio::signal::ctrl_c().await.is_ok();
        if !next().await {
            return std::future::pending::<()>().await;
        }
        info!(
            "stopping after the block being published and the merges running (blocks1 closing \
             a period may wait an hour or two for the beacon node; one ending gives up); \
             Ctrl-C again stops at once (a resumed run redoes what was cut off)"
        );
        let _ = tx.send(true);
        if next().await {
            tracing::warn!("stopped at once");
            std::process::exit(130);
        }
        std::future::pending::<()>().await
    });
    Abort(task.abort_handle())
}

/// The datasets this build publishes. Each milestone adds its own (M2 blocks1, M3 tx1, M5
/// state1, M6 lc1; addr1 is here since M1, M4 completes it).
async fn open_dataset<P: Provider + Clone + 'static>(
    name: &str,
    o: OpenDataset<'_, P>,
    sink: &Sink,
    args: &FollowArgs,
) -> Result<Box<dyn Dataset>> {
    match name {
        "blocks1" => Ok(Box::new(
            crate::blocks1::dataset::Blocks1::open(o, args.blocks1_codec).await?,
        )),
        "addr1" => Ok(Box::new(
            crate::addr::dataset::Addr1::open(o, sink, args.traces).await?,
        )),
        "lc1" => Ok(Box::new(
            crate::lc1::dataset::Lc1::open(o, args.lc1_anchor, &args.lc1_options).await?,
        )),
        "tx1" => Ok(Box::new(crate::tx::dataset::Tx1::open(o).await?)),
        _ => bail!("dataset {name} is not in this build yet"),
    }
}

/// The sink of dataset `name`: its own export under `out`, or the Bee node with its own
/// batches.
async fn open_sink(
    name: &str,
    args: &FollowArgs,
    bee: &crate::swarm::bee::Bee,
    signer: &alloy::signers::local::PrivateKeySigner,
    chain_id: u64,
    saved: Option<&DatasetState>,
) -> Result<Sink> {
    let own = |list: &[DatasetBatch]| -> Vec<B256> {
        list.iter()
            .filter(|b| b.dataset == name)
            .map(|b| b.batch)
            .collect()
    };
    let (batch, lower) = (own(&args.batches), own(&args.lower_batches));
    let exported = saved.and_then(|d| d.export_len);
    let streamed =
        saved.is_some_and(|d| d.export_len.is_none() && d.state != serde_json::Value::Null);
    match &args.out {
        Some(out) => {
            ensure!(
                batch.is_empty() && lower.is_empty(),
                "--batch and --lower-batch are for uploading; an export takes them at its upload"
            );
            ensure!(
                args.rolling.is_none() && !args.lc1_options.postage_every_epoch,
                "--lc1-postage-every-epoch and rolling batches are bought on a Bee node; an \
                 export has none"
            );
            ensure!(
                !streamed,
                "{name} in {} uploads to a Bee node; it cannot switch to --out",
                args.state_dir.display()
            );
            let meta =
                crate::addr::export::ExportMeta::for_dataset(name, chain_id, signer.address());
            let log = crate::addr::export::ExportLog::open(&out.join(name), &meta, exported)?;
            Ok(Sink::dir(log, signer.clone()))
        }
        None => {
            ensure!(
                exported.is_none(),
                "{name} in {} is exported to a directory: pass its --out",
                args.state_dir.display()
            );
            ensure!(batch.len() <= 1, "more than one --batch for {name}");
            let permanent = match batch.first() {
                Some(b) => *b,
                None => {
                    ensure!(
                        lower.is_empty(),
                        "--lower-batch {name}=… needs the permanent batch named with --batch"
                    );
                    bee.default_batch(&format!("follow needs --batch {name}=<batch id>"))
                        .await?
                }
            };
            let stamps = crate::addr::stamps::Stamps::open(
                bee.clone(),
                permanent,
                lower,
                args.grace_days,
                args.slot_secs,
            )
            .await?;
            let sink = Sink::bee_with_fill_limit(
                bee.clone(),
                std::sync::Arc::new(stamps),
                signer.clone(),
                args.concurrency,
                args.max_fill,
            );
            // The rolling batches of lc1's per-epoch postage records (docs/rolling-batches.md),
            // with their ledger in the state directory.
            match (&args.rolling, name) {
                (Some(settings), "lc1") => {
                    let r = crate::rolling::Rolling::open(
                        bee.clone(),
                        &args.state_dir,
                        name,
                        settings.clone(),
                    )?;
                    tracing::info!(
                        "{name}: rolling batches \"{}\", ledger {}",
                        settings.label,
                        r.ledger_path().display()
                    );
                    sink.with_rolling(std::sync::Arc::new(r))
                }
                _ => Ok(sink),
            }
        }
    }
}

/// Checks that a run over the saved state `s` publishes its datasets, `names`. The one
/// exception: lc1 stays on alone once the others stop (owner's decision, 2026-12-04).
/// Their part of the state is kept as it is, so it must hold no record still to publish.
fn same_datasets(s: &State, names: &[String], dir: &Path) -> Result<()> {
    let had: Vec<&String> = s.datasets.keys().collect();
    let mut want: Vec<&String> = names.iter().collect();
    want.sort();
    let lc1_alone = want == ["lc1"] && s.datasets.contains_key("lc1");
    ensure!(
        had == want || lc1_alone,
        "the state in {} publishes {had:?}; this run asks for {want:?}. A dataset cannot \
         join or leave a window, except that lc1 may go on alone",
        dir.display()
    );
    for (name, d) in &s.datasets {
        ensure!(
            names.contains(name) || d.prepared.is_empty(),
            "{name} has records saved and not yet published: run the follower with {had:?} \
             once more, then lc1 alone"
        );
    }
    Ok(())
}

/// The batches named on the command line, against the datasets `names` the run publishes.
fn check_batches(
    names: &[String],
    batches: &[DatasetBatch],
    lower: &[DatasetBatch],
    export: bool,
) -> Result<()> {
    // A batch serves one index only (`.claude/agent/postage.md`): this is the one place that
    // sees every dataset's batches together.
    let mut owner_of: BTreeMap<B256, &str> = BTreeMap::new();
    for b in batches.iter().chain(lower) {
        ensure!(
            names.contains(&b.dataset),
            "a batch for {}, which this run does not publish",
            b.dataset
        );
        if let Some(other) = owner_of.insert(b.batch, &b.dataset)
            && other != b.dataset
        {
            bail!(
                "batch {} is named for {other} and for {}: a batch serves one dataset only",
                b.batch,
                b.dataset
            );
        }
    }
    // Without --batch a dataset takes the node's default batch (bee-factory only), which two
    // datasets would share.
    if !export {
        let unnamed: Vec<&String> = names
            .iter()
            .filter(|n| !batches.iter().any(|b| &b.dataset == *n))
            .collect();
        ensure!(
            unnamed.len() <= 1,
            "{unnamed:?} have no --batch: a node's default batch can serve one dataset only"
        );
    }
    Ok(())
}

/// `ethswarm follow`: opens (or, with `init_from`, starts) the follower's state, a sink and a
/// dataset for each name, and runs until `args.to` or Ctrl-C.
pub async fn cli<P: Provider + Clone + 'static>(
    provider: &P,
    bee: &crate::swarm::bee::Bee,
    signer: &alloy::signers::local::PrivateKeySigner,
    args: FollowArgs,
) -> Result<State> {
    let dir = &args.state_dir;
    ensure!(
        args.max_fill > 0.0 && args.max_fill <= 1.0,
        "--max-fill {} is not a share between 0 and 1",
        args.max_fill
    );
    let _lock = StateLock::acquire(dir)?;
    let mut names: Vec<String> = Vec::new();
    for n in &args.datasets {
        ensure!(
            ORDER.contains(&n.as_str()),
            "{n}: not a dataset of the follower ({ORDER:?})"
        );
        ensure!(!names.contains(n), "{n} named twice");
        names.push(n.clone());
    }
    names.sort_by_key(|n| ORDER.iter().position(|o| o == n));
    // Only blocks1 has an end yet: --end without it would end nothing.
    ensure!(
        !args.end || names.iter().any(|n| n == "blocks1"),
        "--end ends blocks1, which is not among --datasets {names:?}: no dataset of this run \
         has an end yet"
    );
    check_batches(
        &names,
        &args.batches,
        &args.lower_batches,
        args.out.is_some(),
    )?;
    let saved = State::load(dir)?;
    // lc1 alone reads no execution node, so a resumed run takes the chain from its state
    // (and lc1 checks it against the beacon node's): a restart does not wait for --rpc.
    let chain_id = match &saved {
        Some(s) if names == ["lc1"] => s.chain_id,
        _ => provider.get_chain_id().await.context("querying chain id")?,
    };
    let state = match (saved, args.init_from) {
        // The same --from again (a supervisor restarting the first command line) continues.
        (Some(s), from) if from.is_none_or(|f| f == s.from) => {
            ensure!(
                s.chain_id == chain_id && s.owner == signer.address(),
                "the state in {} is for chain {}, owner {}; this run is for chain {chain_id}, \
                 owner {}",
                dir.display(),
                s.chain_id,
                s.owner,
                signer.address()
            );
            same_datasets(&s, &names, dir)?;
            s
        }
        (None, Some(from)) => State {
            chain_id,
            owner: signer.address(),
            from,
            last: None,
            datasets: BTreeMap::new(),
        },
        (Some(s), from) => bail!(
            "{} holds a follower's state for the window from block {}: --from {} would \
             start another (use a new state directory)",
            dir.display(),
            s.from,
            from.unwrap_or_default()
        ),
        (None, None) => bail!(
            "no follower state in {}: pass --from <block> to start a new window",
            dir.display()
        ),
    };
    // Set by Ctrl-C only once the datasets are open: until then a Ctrl-C kills the run.
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut sets = Vec::new();
    for name in &names {
        let saved = state.datasets.get(name);
        let sink = open_sink(name, &args, bee, signer, chain_id, saved).await?;
        let work_dir = dir.join(name);
        std::fs::create_dir_all(&work_dir)
            .with_context(|| format!("creating {}", work_dir.display()))?;
        let dataset = open_dataset(
            name,
            OpenDataset {
                provider,
                bee: args.out.is_none().then_some(bee),
                chain_id,
                signer,
                from: state.from,
                saved: saved.map(|d| d.state.clone()),
                work_dir,
                beacon: args.beacon.as_ref(),
                concurrency: args.concurrency,
                end: args.to.filter(|_| args.end),
                stop: stop_rx.clone(),
            },
            &sink,
            &args,
        )
        .await?;
        ensure!(
            dataset.name() == name,
            "dataset {name} opened as {}",
            dataset.name()
        );
        sets.push(Published { dataset, sink });
    }
    let opts = FollowOptions {
        state_dir: dir.clone(),
        to: args.to,
        prefetch: args.concurrency,
    };
    let _watching = ctrl_c_watch(stop_tx);
    let mut stopped = stop_rx;
    let stop = async move {
        // A dropped sender (no handler) never stops the run.
        if stopped.wait_for(|s| *s).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    run(provider, state, sets, &opts, stop).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One holder per directory (follow, and state1-follow's working copy).
    #[test]
    fn a_second_follower_is_refused_its_directory() {
        let d = std::env::temp_dir().join(format!("follow-lock-{}", std::process::id()));
        let held = StateLock::acquire(&d).unwrap();
        assert!(StateLock::acquire(&d).is_err());
        drop(held);
        assert!(StateLock::acquire(&d).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A dataset whose idle tick returns the records queued in it.
    struct Stub(Vec<Prepared>);

    impl Dataset for Stub {
        fn name(&self) -> &'static str {
            "lc1"
        }
        fn resume_from(&self) -> u64 {
            0
        }
        fn block<'a>(
            &'a mut self,
            _: &'a Block,
            _: &'a Sink,
        ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn finish<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn state(&self) -> serde_json::Value {
            serde_json::json!({"queued": self.0.len()})
        }
        fn tick<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(std::mem::take(&mut self.0)) })
        }
    }

    /// The `HEAD` records an export holds up to its committed length: SOC address and length
    /// (identifier, signature, span and payload).
    fn heads(dir: &Path) -> Vec<(B256, usize)> {
        use crate::addr::export;
        let committed: u64 = std::fs::read_to_string(dir.join("committed"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut r = export::Records::open(dir, export::FORMAT, 0, committed).unwrap();
        std::iter::from_fn(|| r.next_record().unwrap())
            .filter(|r| r.kind == export::HEAD)
            .map(|r| (r.key, r.data.len()))
            .collect()
    }

    #[tokio::test]
    async fn a_record_is_saved_before_it_is_sent_and_sent_once_after_a_crash() {
        use crate::addr::export::{ExportLog, ExportMeta};
        let root = std::env::temp_dir().join(format!("follow-wal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir, out) = (root.join("state"), root.join("out"));
        std::fs::create_dir_all(&dir).unwrap();
        let signer =
            alloy::signers::local::PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
        let meta = ExportMeta::new(1, signer.address());
        let sink = |resume| {
            Sink::dir(
                ExportLog::open(&out, &meta, resume).unwrap(),
                signer.clone(),
            )
        };
        let record = |b| Prepared::new(B256::repeat_byte(b), vec![b; 10]).unwrap();
        let head = |b| {
            let address = crate::swarm::soc::soc_address(&B256::repeat_byte(b), &signer.address());
            (address, 32 + 65 + 8 + 10)
        };
        let mut state = State {
            chain_id: 1,
            owner: signer.address(),
            from: 0,
            last: None,
            datasets: BTreeMap::new(),
        };

        // A clean tick: saved, sent, then saved again without it.
        let mut sets = vec![Published {
            dataset: Box::new(Stub(vec![record(1)])),
            sink: sink(None),
        }];
        tick(&mut state, &mut sets, &dir).await.unwrap();
        assert!(
            State::load(&dir).unwrap().unwrap().datasets["lc1"]
                .prepared
                .is_empty()
        );
        assert_eq!(heads(&out), [head(1)]);

        // A crash between the save and the send: the record is in the state, not in the export.
        state
            .datasets
            .get_mut("lc1")
            .unwrap()
            .prepared
            .push(record(2));
        save(&mut state, &sets, &dir).unwrap();
        drop(sets);
        assert_eq!(heads(&out).len(), 1);

        // The resumed run opens the export at the saved length and sends exactly that record.
        let mut state = State::load(&dir).unwrap().unwrap();
        let len = state.datasets["lc1"].export_len;
        let sets = vec![Published {
            dataset: Box::new(Stub(vec![])),
            sink: sink(len),
        }];
        publish_prepared(&mut state, &sets, &dir).await.unwrap();
        assert_eq!(heads(&out), [head(1), head(2)]);
        assert!(
            State::load(&dir).unwrap().unwrap().datasets["lc1"]
                .prepared
                .is_empty()
        );
        // Nothing left to send: a second resume sends nothing again.
        publish_prepared(&mut state, &sets, &dir).await.unwrap();
        assert_eq!(heads(&out).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A dataset whose `finish` changes its state, then fails.
    struct Failing(u32);

    impl Dataset for Failing {
        fn name(&self) -> &'static str {
            "blocks1"
        }
        fn resume_from(&self) -> u64 {
            0
        }
        fn block<'a>(
            &'a mut self,
            _: &'a Block,
            _: &'a Sink,
        ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn finish<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async {
                self.0 += 1;
                bail!("not ended")
            })
        }
        fn state(&self) -> serde_json::Value {
            serde_json::json!({"changes": self.0})
        }
        fn tick<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(vec![]) })
        }
    }

    /// lc1's own `finish` record, the stub's queue being what its tick returns.
    struct Finishing(Vec<Prepared>);

    impl Dataset for Finishing {
        fn name(&self) -> &'static str {
            "lc1"
        }
        fn resume_from(&self) -> u64 {
            0
        }
        fn block<'a>(
            &'a mut self,
            _: &'a Block,
            _: &'a Sink,
        ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn finish<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(std::mem::take(&mut self.0)) })
        }
        fn state(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn tick<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(vec![]) })
        }
    }

    #[tokio::test]
    async fn a_failed_finish_keeps_its_state_and_the_others_finish() {
        use crate::addr::export::{ExportLog, ExportMeta};
        let root = std::env::temp_dir().join(format!("follow-finish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let signer =
            alloy::signers::local::PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
        let meta = ExportMeta::new(1, signer.address());
        let sink = |name: &str| {
            Sink::dir(
                ExportLog::open(&root.join(name), &meta, None).unwrap(),
                signer.clone(),
            )
        };
        let mut state = State {
            chain_id: 1,
            owner: signer.address(),
            from: 0,
            last: None,
            datasets: BTreeMap::new(),
        };
        let record = Prepared::new(B256::repeat_byte(1), vec![1; 10]).unwrap();
        let mut sets = vec![
            Published {
                dataset: Box::new(Failing(0)),
                sink: sink("blocks1"),
            },
            Published {
                dataset: Box::new(Finishing(vec![record])),
                sink: sink("lc1"),
            },
        ];
        save(&mut state, &sets, &dir).unwrap();
        // A record blocks1 prepared before: it stays prepared, with the state it came with.
        let kept = Prepared::new(B256::repeat_byte(2), vec![2; 10]).unwrap();
        let blocks1 = state.datasets.get_mut("blocks1").unwrap();
        blocks1.prepared.push(kept);
        save(&mut state, &sets, &dir).unwrap();

        let err = finish(&mut state, &mut sets, &dir).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("finishing blocks1: not ended"),
            "{err:#}"
        );
        // lc1, after blocks1 in the order, still finished and published its record.
        assert_eq!(heads(&root.join("lc1")).len(), 1);
        // blocks1's half-changed state was not saved.
        let saved = State::load(&dir).unwrap().unwrap();
        assert_eq!(
            saved.datasets["blocks1"].state,
            serde_json::json!({"changes": 0})
        );
        assert_eq!(saved.datasets["blocks1"].prepared.len(), 1);
        assert_eq!(
            saved.datasets["blocks1"].prepared[0].identifier,
            B256::repeat_byte(2)
        );
        assert!(heads(&root.join("blocks1")).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_batch_serves_one_dataset_only() {
        let names = ["tx1".to_string(), "addr1".to_string()];
        let b = |d: &str, x: u8| DatasetBatch {
            dataset: d.into(),
            batch: B256::repeat_byte(x),
        };
        check_batches(
            &names,
            &[b("tx1", 1), b("addr1", 2)],
            &[b("addr1", 3)],
            false,
        )
        .unwrap();
        for (batches, lower) in [
            (vec![b("tx1", 1), b("addr1", 1)], vec![]),
            (vec![b("tx1", 1), b("addr1", 2)], vec![b("addr1", 1)]),
        ] {
            let err = check_batches(&names, &batches, &lower, false).unwrap_err();
            assert!(err.to_string().contains("one dataset only"), "{err:#}");
        }
        // Two datasets on the node's default batch: refused unless both are exported.
        assert!(check_batches(&names, &[], &[], false).is_err());
        assert!(check_batches(&names, &[], &[], true).is_ok());
        assert!(check_batches(&names, &[b("tx1", 1)], &[], false).is_ok());
        // A batch for a dataset the run does not publish.
        assert!(check_batches(&names, &[b("lc1", 1)], &[], true).is_err());
    }

    #[test]
    fn a_record_larger_than_a_soc_is_refused_before_it_is_saved() {
        let max = crate::sink::RECORD_MAX;
        assert!(Prepared::new(B256::ZERO, vec![0; max]).is_ok());
        let err = Prepared::new(B256::ZERO, vec![0; max + 1]).unwrap_err();
        assert!(err.to_string().contains("more than one SOC"), "{err:#}");
        // Built by hand, it is still caught before the follower saves it.
        let big = Prepared {
            identifier: B256::ZERO,
            payload: vec![0; max + 1],
            short: false,
        };
        let err = checked("lc1", vec![big]).unwrap_err();
        assert!(format!("{err:#}").contains("a record of lc1"), "{err:#}");
    }

    /// A dataset that reads no blocks and writes one record on its first tick, then asks
    /// the run to stop.
    struct ClockOnly {
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        ticks: u64,
        /// The tick that asks the run to stop.
        stop_at: u64,
        /// A directory its first tick makes read-only (the state directory: the run's first
        /// save has gone through, every later one fails).
        lock: Option<std::path::PathBuf>,
        /// Its records are larger than a record may be.
        oversized: bool,
        /// The ticks that fail.
        fails: Vec<u64>,
        /// How long a failing tick takes (its timeouts).
        slow: std::time::Duration,
    }

    impl Dataset for ClockOnly {
        fn name(&self) -> &'static str {
            "lc1"
        }
        fn resume_from(&self) -> u64 {
            0
        }
        fn block<'a>(
            &'a mut self,
            _: &'a Block,
            _: &'a Sink,
        ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { panic!("a clock-only run fetched a block") })
        }
        fn finish<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn state(&self) -> serde_json::Value {
            serde_json::json!({ "ticks": self.ticks })
        }
        fn tick<'a>(&'a mut self, _: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
            Box::pin(async move {
                self.ticks += 1;
                if self.ticks >= self.stop_at
                    && let Some(stop) = self.stop.take()
                {
                    let _ = stop.send(());
                }
                if self.fails.contains(&self.ticks) {
                    tokio::time::sleep(self.slow).await;
                    anyhow::bail!("tick {} fails", self.ticks);
                }
                if let Some(dir) = self.lock.take() {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555))?;
                }
                if self.oversized {
                    return Ok(vec![Prepared {
                        identifier: B256::repeat_byte(4),
                        payload: vec![0; crate::sink::RECORD_MAX + 1],
                        short: false,
                    }]);
                }
                Ok(vec![Prepared::new(B256::repeat_byte(4), vec![1, 2, 3])?])
            })
        }
        fn needs_blocks(&self) -> bool {
            false
        }
    }

    /// lc1 alone: no execution node is asked anything (the provider points nowhere), the
    /// tick's record is saved and published, and `--to` is refused.
    #[tokio::test]
    async fn a_clock_only_run_ticks_without_blocks() {
        let dir = std::env::temp_dir().join(format!("follow-clock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let signer = alloy::signers::local::PrivateKeySigner::random();
        let meta = crate::addr::export::ExportMeta::new(1, signer.address());
        let open = |stop, sub: &str| {
            let log = crate::addr::export::ExportLog::open(&dir.join(sub), &meta, None).unwrap();
            vec![Published {
                dataset: Box::new(ClockOnly {
                    stop,
                    ticks: 0,
                    stop_at: 1,
                    lock: None,
                    oversized: false,
                    fails: Vec::new(),
                    slow: std::time::Duration::ZERO,
                }) as Box<dyn Dataset>,
                sink: Sink::dir(log, signer.clone()),
            }]
        };
        let provider = alloy::providers::ProviderBuilder::new()
            .connect_http("http://127.0.0.1:9".parse().unwrap());
        let state = State {
            chain_id: 1,
            owner: signer.address(),
            from: 100,
            last: None,
            datasets: BTreeMap::new(),
        };
        let mut opts = FollowOptions {
            state_dir: dir.clone(),
            to: None,
            prefetch: 1,
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        let end = run(
            &provider,
            state.clone(),
            open(Some(tx), "lc1"),
            &opts,
            async {
                let _ = rx.await;
            },
        )
        .await
        .unwrap();
        assert_eq!(end.last, None);
        let lc1 = &end.datasets["lc1"];
        assert_eq!(lc1.state, serde_json::json!({ "ticks": 1 }));
        assert!(lc1.prepared.is_empty(), "the record was published");
        assert!(lc1.export_len.is_some_and(|n| n > 0));

        opts.to = Some(200);
        let err = run(
            &provider,
            state,
            open(None, "lc1-to"),
            &opts,
            std::future::pending(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("drop --to"), "{err:#}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A clock-only run with one ClockOnly dataset over an export in `dir`.
    struct ClockRun {
        dir: std::path::PathBuf,
        state_dir: std::path::PathBuf,
        log: std::path::PathBuf,
        sets: Vec<Published>,
        state: State,
        opts: FollowOptions,
    }

    fn clock_run(
        name: &str,
        lock: bool,
        oversized: bool,
        fails: Vec<u64>,
        slow: std::time::Duration,
    ) -> ClockRun {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("follow-{name}-{}", std::process::id()));
        let state_dir = dir.join("state");
        // Left read-only by a run that panicked.
        let _ = std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let signer = alloy::signers::local::PrivateKeySigner::random();
        let meta = crate::addr::export::ExportMeta::new(1, signer.address());
        let log_dir = dir.join("lc1");
        let log = crate::addr::export::ExportLog::open(&log_dir, &meta, None).unwrap();
        ClockRun {
            sets: vec![Published {
                dataset: Box::new(ClockOnly {
                    stop: None,
                    ticks: 0,
                    stop_at: u64::MAX,
                    lock: lock.then(|| state_dir.clone()),
                    oversized,
                    fails,
                    slow,
                }) as Box<dyn Dataset>,
                sink: Sink::dir(log, signer.clone()),
            }],
            state: State {
                chain_id: 1,
                owner: signer.address(),
                from: 100,
                last: None,
                datasets: BTreeMap::new(),
            },
            opts: FollowOptions {
                state_dir: state_dir.clone(),
                to: None,
                prefetch: 1,
            },
            log: log_dir.join("addr1.log"),
            dir,
            state_dir,
        }
    }

    /// A clock-only run whose state cannot be saved publishes nothing: a record goes out
    /// only once a state holding it is on disk. The run's first save goes through; the
    /// dataset's first tick then makes the state directory read-only, so the tick's save
    /// and the next iteration's write-ahead save of the records left in memory fail.
    /// On a paused clock: the stop after `POLL + 2 s` comes in no time.
    #[tokio::test(start_paused = true)]
    async fn a_clock_only_run_sends_no_record_it_could_not_save() {
        use std::os::unix::fs::PermissionsExt;
        let r = clock_run("unsaved", true, false, Vec::new(), Default::default());
        let log_len = || std::fs::metadata(&r.log).map_or(0, |m| m.len());
        let before = log_len();
        let provider = alloy::providers::ProviderBuilder::new()
            .connect_http("http://127.0.0.1:9".parse().unwrap());
        // Stopped after the second iteration, which starts with the first tick's records
        // still in memory, unsaved.
        let stop = tokio::time::sleep(POLL + std::time::Duration::from_secs(2));
        let ended = run(&provider, r.state.clone(), r.sets, &r.opts, stop).await;
        // Root writes to a read-only directory: then the test shows nothing.
        let root = std::fs::write(r.state_dir.join("probe"), b"").is_ok();
        std::fs::set_permissions(&r.state_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        if root {
            eprintln!("skipped: a read-only directory does not stop this user's writes");
        } else {
            // The stop's own save (finish) fails too; what counts is that nothing was sent.
            assert!(ended.is_err());
            assert_eq!(log_len(), before, "a record went out unsaved");
        }
        std::fs::remove_dir_all(&r.dir).unwrap();
    }

    /// Failed ticks end a clock-only run once they have lasted TICK_FAILURE_TIME, counted
    /// from the start of the first of a streak, and a tick that goes through starts it over.
    /// On a paused clock: the hour passes in no time.
    #[tokio::test(start_paused = true)]
    async fn a_clock_only_run_stops_when_failures_last_an_hour() {
        let provider = alloy::providers::ProviderBuilder::new()
            .connect_http("http://127.0.0.1:9".parse().unwrap());
        let provider = &provider;
        let ends = |r: ClockRun| async move {
            let started = tokio::time::Instant::now();
            // Bounded, so that a limit that never fires fails the test instead of hanging it
            // (the paused clock runs the whole bound in no time).
            let ended = tokio::time::timeout(
                std::time::Duration::from_secs(3 * 3600),
                run(
                    provider,
                    r.state.clone(),
                    r.sets,
                    &r.opts,
                    std::future::pending(),
                ),
            )
            .await;
            std::fs::remove_dir_all(&r.dir).unwrap();
            let err = ended.expect("the run went on").unwrap_err();
            (format!("{err:#}"), started.elapsed())
        };

        // Tick 2 goes through; the streak starts at tick 3 (24 s), ticks come every POLL,
        // and the first failed tick an hour after its start is tick 303.
        let fails = (1..=400).filter(|&t| t != 2).collect();
        let (err, took) = ends(clock_run(
            "failing",
            false,
            false,
            fails,
            Default::default(),
        ))
        .await;
        assert!(
            err.starts_with("301 ticks in a row failed over 60 min"),
            "{err}"
        );
        assert!(err.contains("tick 303 fails"), "{err}");
        assert_eq!(took, POLL * 302);

        // Ticks that take 600 s in their timeouts: the time counts, so the sixth ends the
        // run (5 × 612 s + 600 s), where 300 attempts would take two days.
        let slow = std::time::Duration::from_secs(600);
        let (err, took) = ends(clock_run("slow", false, false, (1..=400).collect(), slow)).await;
        assert!(
            err.starts_with("6 ticks in a row failed over 61 min"),
            "{err}"
        );
        assert_eq!(took, (slow + POLL) * 5 + slow);
    }

    /// A record that cannot be published ends a clock-only run at once: a retry would
    /// skip it, the dataset having moved past it.
    #[tokio::test]
    async fn a_clock_only_run_stops_on_a_record_it_cannot_publish() {
        let r = clock_run("oversized", false, true, Vec::new(), Default::default());
        let provider = alloy::providers::ProviderBuilder::new()
            .connect_http("http://127.0.0.1:9".parse().unwrap());
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run(
                &provider,
                r.state.clone(),
                r.sets,
                &r.opts,
                std::future::pending(),
            ),
        )
        .await
        .expect("the run went on")
        .unwrap_err();
        assert!(err.is::<BadRecord>(), "{err:#}");
        std::fs::remove_dir_all(&r.dir).unwrap();
    }

    #[test]
    fn lc1_alone_may_leave_the_others_and_nothing_else_may() {
        let mut s = State {
            chain_id: 1,
            owner: Address::ZERO,
            from: 0,
            last: None,
            datasets: BTreeMap::new(),
        };
        for n in ["addr1", "lc1"] {
            s.datasets.insert(n.into(), DatasetState::default());
        }
        let dir = Path::new("/state");
        let names = |l: &[&str]| l.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        same_datasets(&s, &names(&["addr1", "lc1"]), dir).unwrap();
        same_datasets(&s, &names(&["lc1"]), dir).unwrap();
        assert!(same_datasets(&s, &names(&["addr1"]), dir).is_err());
        assert!(same_datasets(&s, &names(&["addr1", "tx1", "lc1"]), dir).is_err());
        // Not while addr1 still has a record to publish.
        s.datasets
            .get_mut("addr1")
            .unwrap()
            .prepared
            .push(Prepared {
                identifier: B256::ZERO,
                payload: vec![1],
                short: false,
            });
        let err = same_datasets(&s, &names(&["lc1"]), dir).unwrap_err();
        assert!(err.to_string().contains("not yet published"), "{err:#}");
    }

    #[test]
    fn prepared_records_survive_a_save() {
        let dir = std::env::temp_dir().join(format!("follow-state-{}", std::process::id()));
        let mut state = State {
            chain_id: 1,
            owner: Address::repeat_byte(1),
            from: 100,
            last: Some((105, B256::repeat_byte(5))),
            datasets: BTreeMap::new(),
        };
        state.datasets.insert(
            "tx1".into(),
            DatasetState {
                state: serde_json::json!({"unit": 1}),
                prepared: vec![Prepared {
                    identifier: B256::repeat_byte(9),
                    payload: vec![1, 2, 3],
                    short: false,
                }],
                export_len: Some(42),
                batches: vec![],
            },
        );
        state.save(&dir).unwrap();
        assert_eq!(State::load(&dir).unwrap(), Some(state.clone()));
        assert_eq!(state.next_block(), 106);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
