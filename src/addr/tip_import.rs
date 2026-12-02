//! `addr-tip`: publishing the tip index (`docs/address-index.md`, *Tip index (unfinalized
//! blocks)*), the blocks after the published finalized head up to the newest one.
//!
//! The importer follows `latest` and publishes **block by block, in order**: for block `b` its
//! tip slices (every tip level that ends at `b`, largest first, each buckets first and
//! descriptor last), then `b`'s anchor, and only then block `b + 1`. A client that finds the
//! anchor of `b` therefore finds every tip slice and anchor of `b` and of its ancestors back
//! to where the importer started.
//!
//! Tip slices are named by the hash of their last block, so nothing is ever rewritten: after a
//! reorg the importer publishes the new canonical blocks from the common ancestor on, and the
//! orphaned blocks' records expire with their batch. It starts (and catches up after a stop)
//! from the published finalized head's `N·U`, read from Swarm, never from finality: that is
//! where a client covers from.
//!
//! The importer keeps the hashes it published (from the head's last block on) in a local
//! state file, and the appearances of the current unit in memory: a tip slice of level `L`
//! holds the `2^L` blocks ending at its block, all in that block's unit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alloy::eips::BlockNumberOrTag;
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::detect::{Appearance, role};
use super::fetch::{BlockAppearances, Traces, fetch_appearances};
use super::io::{join_one, write_atomic};
use super::layout::{
    HeadRecord, TipAnchorRecord, TipOriginRecord, UNIT_BLOCKS, tip_anchor_id, tip_bucket_id,
    tip_origin_id, tip_slice_id,
};
use super::lookup::{latest_head, newest_head_by_probing};
use super::slice::build_tip_slice;
use super::stamps::{REFRESH, Ttls, choose, record_batches};
use super::tip::{TipPiece, anchor_piece_ends, levels_ending_at, piece_first, unit_end_before};
use super::verify::IndexReader;
use crate::swarm::{bee::Bee, soc};

/// Name of the state file in the state directory.
pub const STATE_FILE: &str = "addr-tip.json";

/// Default tip grace period in days: how long a tip record must outlive the moment it is
/// written, for the finalized importer being stopped or behind (`docs/address-index.md`,
/// *Tip index*, "Writing").
pub const TIP_GRACE_DAYS: u64 = 3;

/// Blocks fetched per round while catching up: one unit.
const FETCH_ROUND: u64 = UNIT_BLOCKS;

pub struct TipOptions {
    pub state_dir: PathBuf,
    /// Immutable batches for the tip's records (empty: bee-factory's first usable one).
    pub batches: Vec<B256>,
    pub grace_days: u64,
    /// The chain's slot time, written into the tip origin; also the default poll interval.
    pub slot_secs: u64,
    /// Seconds between two looks at the newest block.
    pub poll_secs: u64,
    /// Seconds between two looks for a newer finalized head (default: one unit).
    pub head_secs: u64,
    /// Publish up to this block, then return (default: follow until stopped).
    pub until: Option<u64>,
    /// Blocks fetched, and records uploaded, in parallel.
    pub concurrency: usize,
    /// Start the tip (first run): write its origin. Refused if the key has one for its roles.
    pub init: bool,
}

/// What a run did.
pub struct TipSummary {
    pub owner: Address,
    pub chain_id: u64,
    pub roles: u8,
    /// The tip origin, once one is written (or found on Swarm).
    pub origin: Option<TipOriginRecord>,
    /// Blocks published in this run.
    pub blocks: u64,
    /// The last block published, if any.
    pub last: Option<(u64, B256)>,
    /// Reorgs met: times published blocks turned out no longer canonical.
    pub reorgs: u64,
    /// The finalized head the tip continues.
    pub head_units: u64,
    /// Records per batch.
    pub batches: BTreeMap<B256, u64>,
}

/// The importer's progress, saved after every block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TipState {
    pub chain_id: u64,
    pub owner: Address,
    roles: u8,
    /// The tip origin as written (or found on Swarm), once there is one.
    origin_first_block: Option<u64>,
    origin_block_secs: Option<u32>,
    /// The head update the last finalized head was found at: where the next search starts.
    head_update: u64,
    /// The hashes of the published chain, from the finalized head's last block on.
    chain: TipChain,
    /// Every batch the tip stamped (`ethswarm stamps --state`).
    #[serde(default)]
    pub batches: Vec<B256>,
}

impl TipState {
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

    fn save(&self, dir: &Path) -> Result<()> {
        write_atomic(&dir.join(STATE_FILE), &serde_json::to_vec_pretty(self)?)
    }
}

/// The published chain: block number → hash, from the finalized head's last block (`N·U − 1`)
/// on, without a gap. Its last block is the last one whose anchor is published.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TipChain(BTreeMap<u64, B256>);

impl TipChain {
    /// Rebases the chain on a finalized head whose last block is `start − 1` with hash
    /// `start_hash`: drops what lies before it, and everything if the chain disagrees with the
    /// head there (a state from another index or chain). Returns whether it disagreed.
    fn rebase(&mut self, start: u64, start_hash: B256) -> bool {
        let anchor = start - 1;
        let disagrees = self.0.get(&anchor).is_some_and(|h| *h != start_hash)
            || self.0.keys().next().is_some_and(|first| *first > anchor);
        if disagrees {
            self.0.clear();
        }
        self.0.retain(|b, _| *b >= anchor);
        self.0.insert(anchor, start_hash);
        disagrees
    }

    /// The last block whose anchor is published, or the head's last block.
    fn last(&self) -> u64 {
        *self.0.keys().next_back().expect("rebased on a head")
    }

    fn hash(&self, b: u64) -> Result<B256> {
        self.0
            .get(&b)
            .copied()
            .with_context(|| format!("no published hash for block {b}"))
    }

    /// Forgets the published blocks from `b` on (the chain no longer has them); never the
    /// head's last block.
    fn truncate_from(&mut self, b: u64) {
        let keep_from = *self.0.keys().next().expect("rebased on a head");
        self.0.retain(|n, _| *n < b.max(keep_from + 1));
    }

    fn push(&mut self, b: u64, hash: B256) -> Result<()> {
        ensure!(
            self.last() + 1 == b,
            "block {b} published after block {}",
            self.last()
        );
        self.0.insert(b, hash);
        Ok(())
    }

    /// The anchor of block `b` with hash `hash`: the hashes of the previous unit's last block
    /// and of the piece ends before `b` in its unit, all published already.
    fn anchor(&self, b: u64, hash: B256) -> Result<TipAnchorRecord> {
        Ok(TipAnchorRecord {
            block: b,
            hash,
            unit_end_hash: match unit_end_before(b) {
                Some(e) => self.hash(e)?,
                None => B256::ZERO,
            },
            piece_ends: anchor_piece_ends(b)?
                .into_iter()
                .map(|e| self.hash(e))
                .collect::<Result<_>>()?,
        })
    }
}

/// The appearances of the blocks of one unit published so far (or fetched again after a
/// restart), with their hashes: what the larger tip slices of a block are built from.
#[derive(Default)]
struct UnitCache(BTreeMap<u64, (B256, Vec<Appearance>)>);

impl UnitCache {
    /// Keeps only blocks of `b`'s unit before `b`.
    fn enter(&mut self, b: u64) {
        let unit_start = b - b % UNIT_BLOCKS;
        self.0.retain(|n, _| (unit_start..b).contains(n));
    }

    /// The appearances of the tip piece `piece` ending at the block with hash `last_hash`;
    /// every block of it must be here, each with the hash `chain` published for it (a block
    /// of another fork must never reach a write-once slice).
    fn piece(&self, piece: TipPiece, chain: &TipChain, last_hash: B256) -> Result<Vec<Appearance>> {
        let mut out = Vec::new();
        for n in piece_first(piece)?..=piece.1 {
            let (hash, apps) = self
                .0
                .get(&n)
                .with_context(|| format!("block {n} of tip piece {piece:?} is not in memory"))?;
            let want = if n == piece.1 {
                last_hash
            } else {
                chain.hash(n)?
            };
            ensure!(
                *hash == want,
                "block {n} in memory has hash {hash}, the published chain {want}"
            );
            out.extend_from_slice(apps);
        }
        Ok(out)
    }
}

/// Holds the state directory for one run.
struct TipLock(#[allow(dead_code)] std::fs::File);

impl TipLock {
    fn acquire(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("addr-tip.lock");
        let f =
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        f.try_lock().map_err(|_| {
            anyhow::anyhow!(
                "another addr-tip holds {} (one tip importer per state directory)",
                path.display()
            )
        })?;
        Ok(Self(f))
    }
}

/// The tip's batches: each record goes to the one that expires soonest after `need_secs`.
struct TipBatches {
    bee: Bee,
    batches: Vec<B256>,
    need_secs: u64,
    ttls: Ttls,
    used: BTreeMap<B256, u64>,
}

impl TipBatches {
    async fn open(bee: Bee, batches: Vec<B256>, need_secs: u64) -> Result<Self> {
        let batches = if batches.is_empty() {
            vec![
                bee.default_batch("no --tip-batch given")
                    .await
                    .context("choosing the tip batch")?,
            ]
        } else {
            batches
        };
        for b in &batches {
            bee.immutable_batch(b, "tip batch (--tip-batch)").await?;
        }
        Ok(Self {
            bee,
            batches,
            need_secs,
            ttls: Ttls::default(),
            used: BTreeMap::new(),
        })
    }

    /// The batch for the next block's records. A batch Bee cannot be asked about keeps its
    /// last known TTL for a while ([`Ttls::current`]), as the finalized importer's do.
    async fn batch(&mut self) -> Result<B256> {
        let ttls = self
            .ttls
            .current(&self.bee, &self.batches, REFRESH, "tip batch")
            .await;
        choose(&ttls, self.need_secs).with_context(|| {
            format!(
                "no --tip-batch is known to be usable and to live {} s more (--grace-days and \
                 one unit): name a newer one, or see the warnings above if Bee could not be \
                 asked",
                self.need_secs
            )
        })
    }

    fn count(&mut self, batch: B256, records: u64) {
        *self.used.entry(batch).or_default() += records;
    }
}

/// What the run needs to publish.
struct Publisher {
    bee: Bee,
    signer: PrivateKeySigner,
    chain_id: u64,
    roles: u8,
    concurrency: usize,
}

impl Publisher {
    async fn upload_soc(&self, batch: &B256, id: B256, payload: Vec<u8>) -> Result<()> {
        let soc = soc::sign(&self.signer, id, payload)?;
        self.bee
            .upload_soc(batch, &self.signer.address(), &soc)
            .await?;
        Ok(())
    }

    /// Builds and uploads the tip slice `piece` ending at the block with hash `hash`: its
    /// files and buckets, then its descriptor. Returns the number of records uploaded.
    async fn publish_slice(
        &self,
        batch: &B256,
        piece: TipPiece,
        apps: Vec<Appearance>,
        hash: B256,
    ) -> Result<u64> {
        let roles = self.roles;
        let built = tokio::task::spawn_blocking(move || build_tip_slice(piece, &apps, hash, roles))
            .await
            .context("tip slice build panicked")??;
        let level = piece.0;
        let mut set = tokio::task::JoinSet::new();
        let limit = self.concurrency.max(1);
        let records = (built.files.len() + built.buckets.len() + 1) as u64;
        for (reference, file) in built.files {
            if set.len() >= limit {
                join_one(&mut set).await?;
            }
            let (bee, batch) = (self.bee.clone(), *batch);
            set.spawn(async move {
                let got = bee.upload_file(&batch, file).await?;
                ensure!(
                    got == reference,
                    "Bee stored a file under {got}, the bucket names {reference}"
                );
                Ok(())
            });
        }
        // Files before the buckets that name them.
        while !set.is_empty() {
            join_one(&mut set).await?;
        }
        let owner = self.signer.address();
        for (k, payload) in built.buckets.into_iter().enumerate() {
            if set.len() >= limit {
                join_one(&mut set).await?;
            }
            let id = tip_bucket_id(self.chain_id, roles, level, &hash, k as u32);
            let soc = soc::sign(&self.signer, id, payload)?;
            let (bee, batch) = (self.bee.clone(), *batch);
            set.spawn(async move {
                bee.upload_soc(&batch, &owner, &soc).await?;
                Ok(())
            });
        }
        while !set.is_empty() {
            join_one(&mut set).await?;
        }
        // The descriptor last: once it is there, the slice is complete.
        self.upload_soc(
            batch,
            tip_slice_id(self.chain_id, roles, level, &hash),
            built.record.encode(),
        )
        .await?;
        Ok(records)
    }
}

/// The newest finalized head of the owner's index and its update: searched from update
/// `known`, or, from scratch (`known` = 0), aimed at by the node's finalized block, so that a
/// transient miss costs an update, not a range. A search that settled below its aim says why.
async fn finalized_head<P: Provider>(
    provider: &P,
    r: &IndexReader,
    known: u64,
) -> Result<(HeadRecord, u64)> {
    let origin = r
        .origin()
        .await
        .context("reading the index's origin: addr-tip continues a published finalized index")?;
    let finalized = if known == 0 {
        provider
            .get_block_by_number(BlockNumberOrTag::Finalized)
            .await
            .context("reading the finalized block")?
            .map(|b| b.header.number)
    } else {
        None
    };
    let (head, miss) = match finalized {
        Some(f) => latest_head(r, f).await?,
        None => {
            let (head, _, miss) = newest_head_by_probing(r, &origin, known).await?;
            (head, miss)
        }
    };
    if let Some(reason) = miss {
        info!(
            units = head.units,
            "finalized head search settled at {} units ({reason})", head.units
        );
    }
    let update = head.units - origin.units;
    Ok((head, update))
}

/// The tip origin of the owner for `roles` on Swarm. Only a failed retrieval is a miss (Bee
/// answers a missing chunk and a failed retrieval alike); a chunk that is there but does not
/// verify or decode as this role set's origin is an error naming it, never an absent origin
/// that `--init` would write over.
async fn existing_origin(r: &IndexReader, roles: u8) -> Result<Option<TipOriginRecord>> {
    let address = soc::soc_address(&tip_origin_id(r.chain_id, roles), &r.owner);
    let raw = match r.bee.clone().with_retries(2).get_chunk(&address).await {
        Ok(raw) => raw,
        Err(e) => {
            info!("no tip origin found at {address}: {e:#}");
            return Ok(None);
        }
    };
    let origin = soc::verify(&raw, &address, &r.owner)
        .and_then(|p| TipOriginRecord::decode(&p))
        .with_context(|| {
            format!("the tip origin at {address} is there, but this version cannot read it")
        })?;
    ensure!(
        origin.roles == roles,
        "the tip origin at {address} names roles {:#04x}, its identifier {roles:#04x}",
        origin.roles
    );
    Ok(Some(origin))
}

/// Consecutive failed steps (an RPC or Bee error, a reorg met in the middle of a fetch) after
/// which a run gives up.
const MAX_FAILURES: u32 = 10;

/// Publishes the tip until `until` (or forever).
pub async fn run<P>(
    provider: &P,
    bee: &Bee,
    signer: &PrivateKeySigner,
    opts: TipOptions,
) -> Result<TipSummary>
where
    P: Provider + Clone + 'static,
{
    let dir = &opts.state_dir;
    let _lock = TipLock::acquire(dir)?;
    let chain_id = provider.get_chain_id().await.context("querying chain id")?;
    let owner = signer.address();
    let roles = role::mask(false);
    let block_secs = u32::try_from(opts.slot_secs.max(1))?;
    let reader = IndexReader {
        bee: bee.clone(),
        owner,
        chain_id,
    };

    let loaded = TipState::load(dir)?;
    let fresh = loaded.is_none();
    let mut state = match loaded {
        Some(s) => {
            ensure!(
                (s.chain_id, s.owner, s.roles) == (chain_id, owner, roles),
                "{} belongs to owner {} on chain {} with roles {:#04x}, not owner {owner} on \
                 chain {chain_id} with roles {roles:#04x}",
                dir.join(STATE_FILE).display(),
                s.owner,
                s.chain_id,
                s.roles
            );
            s
        }
        None => TipState {
            chain_id,
            owner,
            roles,
            origin_first_block: None,
            origin_block_secs: None,
            head_update: 0,
            chain: TipChain::default(),
            batches: Vec::new(),
        },
    };

    let need_secs = opts
        .grace_days
        .saturating_mul(86_400)
        .saturating_add(UNIT_BLOCKS * opts.slot_secs);
    let batches = TipBatches::open(bee.clone(), opts.batches.clone(), need_secs).await?;

    let (head, update) = finalized_head(provider, &reader, state.head_update).await?;
    state.head_update = update;
    let start = head.units * UNIT_BLOCKS;
    info!(
        units = head.units,
        update, "the tip continues the finalized head of {} units from block {start}", head.units
    );
    check_head_on_chain(provider, &head).await?;
    if state.chain.rebase(start, head.last_block_hash) {
        warn!(
            "the saved tip disagrees with the finalized head: publishing again from block {start}"
        );
    }

    // The tip origin is written once per key and role set: found on Swarm (a state lost), or
    // written after the first block, and only on --init. A read that fails looks like a miss,
    // so a run without a state never writes one on its own.
    if state.origin_first_block.is_none() {
        match existing_origin(&reader, roles).await? {
            Some(o) => {
                ensure!(
                    !opts.init || !fresh,
                    "a tip origin exists for owner {owner}, roles {roles:#04x} (from block {}): \
                     run without --init to continue that tip",
                    o.first_block
                );
                info!(first_block = o.first_block, "tip origin found on Swarm");
                state.origin_first_block = Some(o.first_block);
                state.origin_block_secs = Some(o.block_secs);
            }
            None => ensure!(
                opts.init || !fresh,
                "no tip origin found for owner {owner}, roles {roles:#04x}: pass --init to start \
                 the tip (first run only; a tip whose state was lost continues without it, once \
                 its origin can be read)"
            ),
        }
    }
    state.save(dir)?;

    let mut f = Follower {
        publisher: Publisher {
            bee: bee.clone(),
            signer: signer.clone(),
            chain_id,
            roles,
            concurrency: opts.concurrency,
        },
        dir: dir.clone(),
        state,
        cache: UnitCache::default(),
        batches,
        origin_batch: None,
        head,
        block_secs,
        until: opts.until,
        concurrency: opts.concurrency,
        published: 0,
        reorgs: 0,
    };
    let poll = Duration::from_secs(opts.poll_secs.max(1));
    let mut head_read = Instant::now();
    let mut failures = 0;
    loop {
        if head_read.elapsed() >= Duration::from_secs(opts.head_secs) {
            head_read = Instant::now();
            match newer_head(provider, &reader, &f.head, f.state.head_update).await {
                Ok(Some((h, update))) => f.move_head(h, update)?,
                Ok(None) => {}
                Err(e) => warn!(
                    "reading the finalized head: {e:#}; keeping the head of {} units",
                    f.head.units
                ),
            }
        }
        match f.step(provider).await {
            Ok(Flow::Again) => failures = 0,
            Ok(Flow::Wait) => {
                failures = 0;
                tokio::time::sleep(poll).await;
            }
            Ok(Flow::Done) => break,
            Err(e) => {
                failures += 1;
                if failures >= MAX_FAILURES {
                    return Err(e.context(format!("{failures} failed steps in a row")));
                }
                warn!("{e:#}; trying again ({failures} of {MAX_FAILURES})");
                tokio::time::sleep(poll).await;
            }
        }
    }

    let last = f.state.chain.last();
    let start = f.start();
    Ok(TipSummary {
        owner,
        chain_id,
        roles,
        origin: f.origin(),
        blocks: f.published,
        last: (last >= start).then(|| (last, f.state.chain.hash(last).expect("published"))),
        reorgs: f.reorgs,
        head_units: f.head.units,
        batches: f.batches.used,
    })
}

/// Where the published chain and the node part, as [`walk_back`] found it.
#[derive(Debug, PartialEq, Eq)]
enum WalkBack {
    /// The last published block the node still has; `reorged` if later ones were dropped.
    At { last: u64, reorged: bool },
    /// The node lacks published block `n` (it is behind): nothing is concluded.
    Behind { n: u64, reorged: bool },
}

/// Drops the published blocks the node no longer has, newest first, down to the head's last
/// block (`start − 1`), asking `node(n)` for the node's hash of block `n`.
async fn walk_back<F, Fut>(chain: &mut TipChain, start: u64, mut node: F) -> Result<WalkBack>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = Result<Option<B256>>>,
{
    let mut last = chain.last();
    let mut reorged = false;
    while last >= start {
        match node(last).await? {
            Some(h) if h == chain.hash(last)? => break,
            Some(_) => {
                warn!(block = last, "reorg: block {last} is no longer canonical");
                reorged = true;
                chain.truncate_from(last);
                last -= 1;
            }
            None => return Ok(WalkBack::Behind { n: last, reorged }),
        }
    }
    Ok(WalkBack::At { last, reorged })
}

/// The blocks read back for the unit cache that may go in: those, in order, whose hash is
/// the published one, up to the first that is not (returned too: the chain forked there).
fn accept_read_back(
    chain: &TipChain,
    got: Vec<BlockAppearances>,
) -> (Vec<BlockAppearances>, Option<u64>) {
    let mut ok = Vec::new();
    for b in got {
        if chain.0.get(&b.number) != Some(&b.hash) {
            return (ok, Some(b.number));
        }
        ok.push(b);
    }
    (ok, None)
}

/// What [`Follower::step`] left to do.
enum Flow {
    /// It made progress: step again.
    Again,
    /// Nothing to publish now (no newer block, or the node is behind): wait, then step again.
    Wait,
    /// `--until` is published.
    Done,
}

/// A running tip importer.
struct Follower {
    publisher: Publisher,
    dir: PathBuf,
    state: TipState,
    cache: UnitCache,
    batches: TipBatches,
    /// The batch the origin was last stamped on in this run.
    origin_batch: Option<B256>,
    head: HeadRecord,
    block_secs: u32,
    until: Option<u64>,
    concurrency: usize,
    published: u64,
    reorgs: u64,
}

impl Follower {
    /// The first block of the tip: the finalized head's `N·U`.
    fn start(&self) -> u64 {
        self.head.units * UNIT_BLOCKS
    }

    /// The tip origin as written (or found), if there is one yet.
    fn origin(&self) -> Option<TipOriginRecord> {
        Some(TipOriginRecord {
            roles: self.publisher.roles,
            first_block: self.state.origin_first_block?,
            block_secs: self.state.origin_block_secs?,
        })
    }

    /// Continues from the newer finalized head `head`.
    fn move_head(&mut self, head: HeadRecord, update: u64) -> Result<()> {
        info!(units = head.units, "newer finalized head");
        (self.head, self.state.head_update) = (head, update);
        let start = self.start();
        if self.state.chain.rebase(start, self.head.last_block_hash) {
            warn!(
                "the published tip disagrees with the new finalized head: publishing again \
                 from block {start}"
            );
            self.reorgs += 1;
        }
        self.state.save(&self.dir)
    }

    /// Publishes the next blocks, up to one fetch round.
    async fn step<P>(&mut self, provider: &P) -> Result<Flow>
    where
        P: Provider + Clone + 'static,
    {
        let start = self.start();
        // Where to go on: after the last published block the node still has. A node without
        // the block is behind (another backend, a restart), which is no reorg: wait for it.
        let walk = walk_back(&mut self.state.chain, start, |n| block_hash(provider, n)).await?;
        let (WalkBack::At { reorged, .. } | WalkBack::Behind { reorged, .. }) = walk;
        if reorged {
            self.reorgs += 1;
            self.state.save(&self.dir)?;
        }
        let last = match walk {
            WalkBack::At { last, .. } => last,
            WalkBack::Behind { n, .. } => {
                warn!(block = n, "the node has no block {n} (behind?): waiting");
                return Ok(Flow::Wait);
            }
        };
        if self.until.is_some_and(|u| last >= u) {
            return Ok(Flow::Done);
        }
        let latest = provider
            .get_block_number()
            .await
            .context("querying the newest block")?;
        let target = self.until.map_or(latest, |u| u.min(latest));
        let next = last + 1;
        if next > target {
            return Ok(Flow::Wait);
        }

        // The appearances of the published blocks of `next`'s unit, for its larger slices.
        let unit_start = next - next % UNIT_BLOCKS;
        self.cache.enter(next);
        let missing = (unit_start.max(start)..next).find(|n| !self.cache.0.contains_key(n));
        if let Some(from) = missing {
            // Nothing goes in unless the whole read succeeds, and then only blocks with their
            // published hashes.
            let mut got = Vec::new();
            fetch_appearances(
                provider,
                from..=next - 1,
                &Traces::Off,
                self.concurrency,
                |b| {
                    got.push(b);
                    Ok(())
                },
            )
            .await
            .context("reading the unit's published blocks back")?;
            let (ok, stale) = accept_read_back(&self.state.chain, got);
            for b in ok {
                self.cache.0.insert(b.number, (b.hash, b.appearances));
            }
            if let Some(n) = stale {
                warn!(block = n, "reorg while reading the unit back");
                self.reorgs += 1;
                self.state.chain.truncate_from(n);
                self.cache.0.retain(|b, _| *b < n);
                self.state.save(&self.dir)?;
                return Ok(Flow::Again);
            }
        }

        let round_end = target.min(next + FETCH_ROUND - 1);
        let mut fetched = Vec::new();
        fetch_appearances(
            provider,
            next..=round_end,
            &Traces::Off,
            self.concurrency,
            |b| {
                fetched.push(b);
                Ok(())
            },
        )
        .await
        .with_context(|| format!("fetching blocks {next}..={round_end}"))?;
        for b in fetched {
            // A parent that is not the published block: the chain moved since the check
            // above. The next step finds where it forked.
            if b.parent_hash != self.state.chain.hash(b.number - 1)? {
                warn!(
                    block = b.number,
                    "its parent is not the published block: looking for a reorg"
                );
                return Ok(Flow::Wait);
            }
            let batch = self.batches.batch().await?;
            let records = publish_block(
                &self.publisher,
                &self.state.chain,
                &mut self.cache,
                &batch,
                b.clone(),
            )
            .await
            .with_context(|| format!("publishing block {}", b.number))?;
            self.batches.count(batch, records);
            self.state.chain.push(b.number, b.hash)?;
            self.published += 1;
            self.stamp_origin(batch, start).await?;
            record_batches(&mut self.state.batches, [batch]);
            self.state.save(&self.dir)?;
            if b.number.is_multiple_of(UNIT_BLOCKS) || b.number == target {
                info!(block = b.number, "tip published");
            }
        }
        Ok(Flow::Again)
    }

    /// Writes the tip origin after the first block, and stamps it again on each batch the
    /// tip moves to in a run, so that it outlives the weekly batches.
    async fn stamp_origin(&mut self, batch: B256, start: u64) -> Result<()> {
        if self.origin_batch == Some(batch) {
            return Ok(());
        }
        let origin = self.origin().unwrap_or(TipOriginRecord {
            roles: self.publisher.roles,
            first_block: start,
            block_secs: self.block_secs,
        });
        self.publisher
            .upload_soc(
                &batch,
                tip_origin_id(self.publisher.chain_id, self.publisher.roles),
                origin.encode(),
            )
            .await
            .context("uploading the tip origin")?;
        self.batches.count(batch, 1);
        if self.state.origin_first_block.is_none() {
            info!(first_block = origin.first_block, "tip origin written");
            self.state.origin_first_block = Some(origin.first_block);
            self.state.origin_block_secs = Some(origin.block_secs);
        }
        self.origin_batch = Some(batch);
        Ok(())
    }
}

/// The finalized head, if it moved on since `head`, checked against the node.
async fn newer_head<P: Provider>(
    provider: &P,
    reader: &IndexReader,
    head: &HeadRecord,
    known: u64,
) -> Result<Option<(HeadRecord, u64)>> {
    let (h, update) = finalized_head(provider, reader, known).await?;
    if h.units <= head.units {
        return Ok(None);
    }
    check_head_on_chain(provider, &h).await?;
    Ok(Some((h, update)))
}

/// Builds and uploads block `b`'s tip slices, largest first, then its anchor. Returns the
/// number of records uploaded.
async fn publish_block(
    publisher: &Publisher,
    chain: &TipChain,
    cache: &mut UnitCache,
    batch: &B256,
    b: BlockAppearances,
) -> Result<u64> {
    cache.enter(b.number);
    cache.0.insert(b.number, (b.hash, b.appearances));
    let mut records = 0;
    for level in levels_ending_at(b.number) {
        let piece = (level, b.number);
        records += publisher
            .publish_slice(batch, piece, cache.piece(piece, chain, b.hash)?, b.hash)
            .await
            .with_context(|| format!("tip slice of level {level}"))?;
    }
    // The anchor last: once it is there, everything it names is.
    let anchor = chain.anchor(b.number, b.hash)?;
    publisher
        .upload_soc(
            batch,
            tip_anchor_id(publisher.chain_id, publisher.roles, &b.hash),
            anchor.encode(),
        )
        .await
        .context("uploading the anchor")?;
    Ok(records + 1)
}

/// The node's hash of block `n` (`None`: it has no such block).
async fn block_hash<P: Provider>(provider: &P, n: u64) -> Result<Option<B256>> {
    Ok(provider
        .get_block_by_number(BlockNumberOrTag::Number(n))
        .await
        .with_context(|| format!("reading block {n}"))?
        .map(|b| b.header.hash))
}

/// The finalized head's last block must be the node's: otherwise the node serves another
/// chain, or the head is not final there.
async fn check_head_on_chain<P: Provider>(provider: &P, head: &HeadRecord) -> Result<()> {
    let last = head.last_block();
    match block_hash(provider, last).await? {
        Some(h) if h == head.last_block_hash => Ok(()),
        Some(h) => bail!(
            "the finalized head ends in block {last} with hash {}, the node has {h} (another \
             chain?)",
            head.last_block_hash
        ),
        None => bail!("the node has no block {last}, where the finalized head ends"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u64) -> B256 {
        alloy::primitives::keccak256(n.to_be_bytes())
    }

    fn chain_to(start: u64, last: u64) -> TipChain {
        let mut c = TipChain::default();
        c.rebase(start, h(start - 1));
        for b in start..=last {
            c.push(b, h(b)).unwrap();
        }
        c
    }

    #[test]
    fn rebase_keeps_the_published_chain_from_the_head_on() {
        let mut c = chain_to(6400, 6530);
        // The head moves on to 6464: the blocks before its last one go.
        assert!(!c.rebase(6464, h(6463)));
        assert_eq!(c.0.keys().next(), Some(&6463));
        assert_eq!(c.last(), 6530);
        // A head the chain disagrees with drops it all.
        assert!(c.rebase(6528, B256::repeat_byte(9)));
        assert_eq!(c.0.len(), 1);
        assert_eq!(c.last(), 6527);
        // A head beyond what was published starts there.
        let mut c = chain_to(6400, 6410);
        assert!(!c.rebase(6464, h(6463)));
        assert_eq!(c.last(), 6463);
        assert_eq!(c.0.len(), 1);
        // A chain that starts after the head's last block (a state from another index).
        let mut c = TipChain(BTreeMap::from([(7000, h(7000))]));
        assert!(c.rebase(6400, h(6399)));
        assert_eq!(c.last(), 6399);
    }

    #[test]
    fn truncate_never_drops_the_head_block_and_push_is_in_order() {
        let mut c = chain_to(6400, 6420);
        c.truncate_from(6410);
        assert_eq!(c.last(), 6409);
        c.truncate_from(6300);
        assert_eq!(c.last(), 6399);
        assert!(c.push(6401, h(6401)).is_err());
        c.push(6400, h(6400)).unwrap();
        assert_eq!(c.last(), 6400);
    }

    #[test]
    fn anchors_name_published_hashes() {
        let c = chain_to(6400, 6498);
        let a = c.anchor(6499, h(6499)).unwrap();
        assert_eq!(a.unit_end_hash, h(6463));
        assert_eq!(a.piece_ends, [h(6495)]);
        assert_eq!(TipAnchorRecord::decode(&a.encode()).unwrap(), a);
        // In the head's own unit, the unit end is the head's last block.
        let a = c.anchor(6402, h(6402)).unwrap();
        assert_eq!(a.unit_end_hash, h(6399));
        assert_eq!(a.piece_ends, [h(6401)]);
        // A piece end that is not published is an error, never a zero hash.
        let short = chain_to(6400, 6420);
        assert!(short.anchor(6499, h(6499)).is_err());
    }

    #[test]
    fn the_cache_holds_one_unit_and_gives_whole_pieces() {
        let mut cache = UnitCache::default();
        let app = |n: u64| Appearance {
            block: n,
            slot: 1,
            address: Address::repeat_byte(1),
            roles: 1,
        };
        for n in 6460..6468 {
            cache.enter(n);
            cache.0.insert(n, (h(n), vec![app(n)]));
        }
        // Entering 6467 kept only 6464..=6466 before it, then 6467 went in.
        assert_eq!(
            cache.0.keys().copied().collect::<Vec<_>>(),
            [6464, 6465, 6466, 6467]
        );
        let chain = chain_to(6400, 6466);
        assert_eq!(cache.piece((2, 6467), &chain, h(6467)).unwrap().len(), 4);
        assert!(cache.piece((3, 6471), &chain, h(6471)).is_err());
        // A block in memory under another hash than the published one (another fork) never
        // reaches a slice, nor does a last block other than the one being published.
        cache
            .0
            .insert(6465, (B256::repeat_byte(7), vec![app(6465)]));
        assert!(cache.piece((2, 6467), &chain, h(6467)).is_err());
        assert!(cache.piece((0, 6466), &chain, h(6466)).is_ok());
        assert!(
            cache
                .piece((0, 6467), &chain, B256::repeat_byte(8))
                .is_err()
        );
    }

    fn block(n: u64, hash: B256) -> BlockAppearances {
        BlockAppearances {
            number: n,
            hash,
            parent_hash: h(n - 1),
            timestamp: 0,
            txs: 0,
            appearances: Vec::new(),
        }
    }

    #[test]
    fn a_read_back_takes_only_published_blocks() {
        let chain = chain_to(6400, 6410);
        let got = (6400..=6410).map(|n| block(n, h(n))).collect();
        let (ok, stale) = accept_read_back(&chain, got);
        assert_eq!((ok.len(), stale), (11, None));
        // 6405 is from another fork: nothing from it on goes in.
        let got = (6400..=6410)
            .map(|n| {
                block(
                    n,
                    if n == 6405 {
                        B256::repeat_byte(5)
                    } else {
                        h(n)
                    },
                )
            })
            .collect();
        let (ok, stale) = accept_read_back(&chain, got);
        assert_eq!(ok.last().map(|b| b.number), Some(6404));
        assert_eq!(stale, Some(6405));
    }

    /// `walk_back` against a node that answers from `node` (absent: it lacks the block).
    fn walk(chain: &mut TipChain, node: &BTreeMap<u64, B256>) -> WalkBack {
        let node = node.clone();
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(walk_back(chain, 6400, |n| {
                let r = node.get(&n).copied();
                async move { Ok(r) }
            }))
            .unwrap()
    }

    #[test]
    fn walk_back_finds_the_fork_and_waits_for_a_node_behind() {
        let node: BTreeMap<u64, B256> = (6399..=6420).map(|n| (n, h(n))).collect();
        // Nothing changed.
        let mut c = chain_to(6400, 6420);
        assert_eq!(
            walk(&mut c, &node),
            WalkBack::At {
                last: 6420,
                reorged: false
            }
        );
        // The node replaced 6418..: the chain goes back to 6417.
        let mut forked = node.clone();
        for n in 6418..=6420 {
            forked.insert(n, B256::repeat_byte(n as u8));
        }
        assert_eq!(
            walk(&mut c, &forked),
            WalkBack::At {
                last: 6417,
                reorged: true
            }
        );
        assert_eq!(c.last(), 6417);
        // A node that lacks 6417 is behind: nothing more is dropped.
        let mut behind = node.clone();
        behind.retain(|n, _| *n < 6417);
        assert_eq!(
            walk(&mut c, &behind),
            WalkBack::Behind {
                n: 6417,
                reorged: false
            }
        );
        assert_eq!(c.last(), 6417);
        // A fork below everything published stops at the head's last block.
        let other: BTreeMap<u64, B256> = (6400..=6420).map(|n| (n, B256::repeat_byte(1))).collect();
        assert_eq!(
            walk(&mut c, &other),
            WalkBack::At {
                last: 6399,
                reorged: true
            }
        );
    }

    #[test]
    fn state_round_trips() {
        let s = TipState {
            chain_id: 1,
            owner: Address::repeat_byte(2),
            roles: 0xdf,
            origin_first_block: Some(6400),
            origin_block_secs: Some(12),
            head_update: 3,
            chain: chain_to(6400, 6402),
            batches: vec![B256::repeat_byte(4)],
        };
        let dir = std::env::temp_dir().join(format!("addr-tip-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        s.save(&dir).unwrap();
        let back = TipState::load(&dir).unwrap().unwrap();
        assert_eq!(back.chain, s.chain);
        assert_eq!(back.origin_first_block, Some(6400));
        assert_eq!(back.batches, s.batches);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
