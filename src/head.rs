//! `ethswarm head`: the newest blocks, before they are final (docs/explorer-live.md, *Head
//! blocks*).
//!
//! Every few seconds it asks the beacon node for the newest `LightClientOptimisticUpdate`.
//! When one is signed in a slot it has not published yet, it checks the update with its own
//! light client, fetches the execution blocks from the one the update names down to the
//! finalized block from the execution node, and publishes, in this order:
//!
//! 1. each block's body and lean receipts, then its tip record `blocks1:tip:<hash>`, oldest
//!    first, for every block not published yet;
//! 2. with `--addr-tip`, addr1's tip index of each block after its tip record
//!    (docs/address-index.md, *Tip index*);
//! 3. the update itself as `lc1:optimistic:<signature slot>`.
//!
//! So an optimistic record existing means every block it leads to exists, down to
//! [`BELOW_FINAL`] blocks below the node's finalized one: a reader walks parent hashes down
//! from it and never probes. Tip records are named by hash, so a reorg leaves the replaced
//! blocks' records where they are and nothing reaches them. A head more than [`MAX_WALK`]
//! blocks above the last tip record (a long stop, finality stalled) is caught up from below,
//! by number, [`MAX_WALK`] blocks a step, with no optimistic record until the walk from the
//! head meets them.
//!
//! Records are written once. The state file names the last slot published, and keeps an
//! optimistic record saved but not yet put (`pending`), which is put again unchanged, so a
//! restarted run never writes a second record for a slot; a tip record is
//! content-determined for a given codec (`--blocks1-codec`), and writing one again stores the
//! same SOC: each tip is saved with its codec before its put (`putting`), so a restart builds a
//! tip that may be out with the codec it was put with.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::B256;
use alloy::providers::Provider;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::addr::tip::{Indexed, Io, Published, tip_appearances};
use crate::blocks1::codec::FileRef;
use crate::blocks1::layout::{TipRecord, tip_id};
use crate::blocks1::pack::{Compression, pack};
use crate::blocks1::receipts;
use crate::lc1::publish::Publication;
use crate::lc1::record::Kind;
use crate::lc1::source::{BeaconApi, ChainSpec};
use crate::lc1::verify::Verifier;
use crate::sink::{Object, Sink};
use crate::swarm::bee::Bee;
use crate::swarm::file::file_reference;

/// Tip records the state remembers as published, newest last: more than the blocks between
/// finality and the head (about 64 to 96).
const REMEMBER: usize = 512;

/// How far below the execution node's finalized block a walk goes when it meets no block
/// published before (the first run, or after a long stop): readers learn finality later
/// (lc1's records, and blocks1's `hdr:<n>` a few minutes behind the node), and their walk
/// down from the head must meet a block they can verify.
const BELOW_FINAL: u64 = 128;

/// The most blocks one step walks below a head, or catches up from below.
const MAX_WALK: u64 = 384;

/// How long one block's tip index waits in all for blocks below the head, which the head
/// waits for too.
const READ_TIME: Duration = Duration::from_secs(5);

/// How often the light client may be started again after an update it cannot check.
const RESTART_EVERY: Duration = Duration::from_secs(60);

/// For how many slots a saved optimistic record is put again before it is given up: half
/// the readers' step back (`lc1.mjs`, `OPTIMISTIC_LOOKBACK`, 8 slots), so a newer slot is
/// published again before readers run out of records to find.
const PENDING_SLOTS: u64 = 4;

/// Failures followed across steps.
#[derive(Default)]
struct Tries {
    /// When putting the saved optimistic record first failed (in this process).
    pending: Option<Instant>,
}

pub struct HeadArgs {
    pub state: PathBuf,
    pub beacon: String,
    pub batch: Option<B256>,
    pub poll: Duration,
    pub concurrency: usize,
    /// Stop putting once the batch's fullest bucket is this full (as `follow --max-fill`).
    pub max_fill: f64,
    pub grace_days: u64,
    pub slot_secs: u64,
    /// `--blocks1-codec`: how tip records' files are stored from now on; `None` keeps the
    /// state's.
    pub codec: Option<Compression>,
    /// `--addr-tip`: publish addr1's tip index of each block too.
    pub addr_tip: bool,
}

/// What the publisher keeps between runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub chain_id: u64,
    pub owner: String,
    /// The last signature slot whose optimistic record is published.
    pub last_slot: Option<u64>,
    /// Tip records published: `(number, hash)`, newest last.
    pub tips: VecDeque<(u64, B256)>,
    /// An optimistic record saved but not yet put: `(identifier, payload)`. Put again,
    /// unchanged, before anything else: the source may serve another update for the same
    /// slot (more signatures), which would make a second version of a write-once SOC.
    #[serde(default)]
    pub pending: Option<(B256, alloy::primitives::Bytes)>,
    /// Every batch the records were stamped with (`.claude/agent/postage.md`, rule 3).
    #[serde(default)]
    pub batches: Vec<B256>,
    /// How tip records' files are stored (`--blocks1-codec`, kept from the run that set it;
    /// a state from before codecs has none).
    #[serde(default)]
    pub codec: Compression,
    /// Tips whose put may have reached Bee unrecorded, with the codec they were built with:
    /// each saved before its put and dropped once it is in `tips`, so that a restart, after a
    /// reorg away and back too, builds such a block's record again with the same codec,
    /// whatever `--blocks1-codec` says (a second version of a write-once SOC otherwise).
    #[serde(default)]
    pub putting: Vec<(B256, Compression)>,
    /// The state was saved by a build that keeps `putting`. One from before it may have put
    /// a tip it never recorded, with no codec saved: a codec switch waits for a run of this
    /// build first.
    #[serde(default)]
    pub writes_ahead: bool,
    /// The pieces of addr1's tip index published (`--addr-tip`).
    #[serde(default)]
    pub addr_tip: Published,
    /// Whether this run publishes it.
    #[serde(skip)]
    pub index: bool,
}

impl State {
    /// How the tip of `hash` is stored: as when it was being put, if it was, else `codec`.
    fn codec_for(&self, hash: &B256) -> Compression {
        self.putting
            .iter()
            .find(|(h, _)| h == hash)
            .map_or(self.codec, |&(_, c)| c)
    }

    fn has(&self, hash: &B256) -> bool {
        self.tips.iter().any(|(_, h)| h == hash)
    }
}

fn state_path(dir: &Path) -> PathBuf {
    dir.join("head.json")
}

fn load(dir: &Path) -> Result<Option<State>> {
    let p = state_path(dir);
    match std::fs::read(&p) {
        Ok(b) => Ok(Some(
            serde_json::from_slice(&b).with_context(|| format!("reading {}", p.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

fn save(dir: &Path, s: &State) -> Result<()> {
    crate::addr::io::write_atomic(&state_path(dir), &serde_json::to_vec_pretty(s)?)
}

/// One `ethswarm head` per state directory: two would keep two `last_slot`s and could put
/// two versions of one slot's optimistic record.
struct StateLock(#[allow(dead_code)] std::fs::File);

impl StateLock {
    fn acquire(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("head.lock");
        let f =
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
                "another ethswarm head holds {} (one per state directory)",
                path.display()
            ),
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("locking {}", path.display()));
            }
        }
        Ok(Self(f))
    }
}

/// A light client the publisher checks updates with. Started from the beacon node's
/// finalized block: the node is the source, and this check catches a source that serves
/// something no reader would accept, not a lying one (readers verify on their own).
struct Client {
    spec: ChainSpec,
    verifier: Verifier,
    /// When a start was last tried, this one's or a failed one's after it.
    tried: Instant,
}

impl Client {
    async fn start(beacon: &BeaconApi, spec: &ChainSpec) -> Result<Self> {
        let root = beacon.finalized_root().await?;
        let boot = beacon.bootstrap(&root).await?;
        let mut verifier = Verifier::from_bootstrap(spec, &root, &boot)
            .with_context(|| format!("the bootstrap of the finalized block {root}"))?;
        // The best update of the current period names the next committee, which verifies
        // the updates signed after the period ends, before finality reaches the new period.
        let period = verifier.period();
        match beacon.updates(period, 1).await {
            Ok(u) if u.len() == 1 => {
                if let Err(e) = verifier.apply_update(period, &u[0]) {
                    tracing::warn!("head: the update of period {period} does not apply: {e:#}");
                }
            }
            Ok(_) => tracing::warn!("head: no update of period {period} served yet"),
            Err(e) => tracing::warn!("head: the update of period {period}: {e:#}"),
        }
        tracing::info!(period = verifier.period(), %root, "head: light client started");
        Ok(Client {
            spec: spec.clone(),
            verifier,
            tried: Instant::now(),
        })
    }
}

/// One block to publish.
struct Tip {
    number: u64,
    hash: B256,
    record: TipRecord,
    body: Vec<u8>,
    receipts: Vec<u8>,
    /// What its files were stored with.
    codec: Compression,
    /// For the tip index, when it is published: an error here costs the block its index, not
    /// its tip record.
    indexed: Option<Result<Indexed>>,
}

/// Where a step reads blocks: the execution node (tests: a made-up chain).
trait Blocks {
    /// The hash and parent hash of the node's block `n`, if it has one: the cheap lookup a
    /// walk is made of.
    async fn hash_at(&self, n: u64) -> Result<Option<(B256, B256)>>;
    /// Block `n` with its receipts, checked, if the node's block of that number has hash
    /// `hash` (else `None`: the node is behind, or on another branch, and the next update
    /// tells).
    /// Its files stored with `codec`.
    async fn tip(&self, n: u64, hash: B256, codec: Compression) -> Result<Option<Tip>>;
    /// Block `n` as the tip index reads it, if the node's has hash `hash`.
    async fn indexed(&self, n: u64, hash: B256) -> Result<Option<Indexed>>;
}

/// Where a step puts what it publishes: a Bee node (tests: memory).
trait Out {
    /// A block's body and receipts, then its tip record.
    async fn put_tip(&self, chain_id: u64, t: Tip) -> Result<()>;
    async fn put_record(&self, id: B256, payload: Vec<u8>) -> Result<()>;
    /// Objects of the tip index, in any order among themselves; returns once all are stored.
    async fn put_objects(&self, objects: Vec<Object>) -> Result<()>;
}

/// The tip index's reads and puts, from the step's.
struct TipIo<'a, B, O> {
    blocks: &'a B,
    out: &'a O,
    /// What is left of [`READ_TIME`] for this block.
    left: std::sync::Mutex<Duration>,
}

impl<B: Blocks, O: Out> Io for TipIo<'_, B, O> {
    async fn read(&self, number: u64, hash: B256) -> Result<Option<Indexed>> {
        let left = *self.left.lock().unwrap();
        // Not a read that would be cut off for what those before it took.
        if left < READ_TIME / 2 {
            return Ok(None);
        }
        // tokio's clock, as the timeout's: a test pauses it.
        let started = tokio::time::Instant::now();
        let b = tokio::time::timeout(left, self.blocks.indexed(number, hash)).await;
        *self.left.lock().unwrap() = left.saturating_sub(started.elapsed());
        match b {
            Ok(b) => {
                if matches!(b, Ok(None)) {
                    tracing::warn!("head: the node has no block {number} {hash} for the tip index");
                }
                b
            }
            Err(_) if left < READ_TIME => {
                tracing::info!("head: block {number} was not read within the {left:?} left for it");
                Ok(None)
            }
            Err(_) => anyhow::bail!("block {number}: no answer within {READ_TIME:?}"),
        }
    }

    async fn put(&self, objects: Vec<Object>) -> Result<()> {
        self.out.put_objects(objects).await
    }
}

/// What the tip index holds of a verified block.
fn indexed(
    block: &crate::chain::VerifiedBlock,
    receipts: &[alloy::rpc::types::TransactionReceipt],
) -> Result<Indexed> {
    let data = crate::addr::fetch::block_data(block, receipts)?;
    Ok(Indexed {
        number: data.number,
        parent: data.parent_hash,
        appearances: tip_appearances(crate::addr::detect::detect(&data)),
    })
}

struct Node<'a, P> {
    provider: &'a P,
    /// Whether the tip index is published: a tip then carries what it holds of the block.
    index: bool,
}

impl<P: Provider> Blocks for Node<'_, P> {
    async fn hash_at(&self, n: u64) -> Result<Option<(B256, B256)>> {
        Ok(self
            .provider
            .get_block_by_number(BlockNumberOrTag::Number(n))
            .await
            .with_context(|| format!("querying block {n}"))?
            .map(|b| (b.header.hash, b.header.parent_hash)))
    }

    async fn tip(&self, number: u64, hash: B256, codec: Compression) -> Result<Option<Tip>> {
        let provider = self.provider;
        // A block the node no longer has (it rewound since the walk): not yet, no error.
        if self.hash_at(number).await?.is_none_or(|(h, _)| h != hash) {
            return Ok(None);
        }
        let b = crate::chain::fetch_verified_block(provider, number).await?;
        if b.hash != hash {
            return Ok(None);
        }
        ensure!(b.aura.is_none(), "block {number} is sealed by AuRa");
        let rs = provider
            .get_block_receipts(BlockId::hash(hash))
            .await
            .with_context(|| format!("querying receipts of block {number}"))?
            .with_context(|| format!("no receipts for block {number}"))?;
        let answer = rs;
        let rs: Vec<_> = answer
            .iter()
            .map(|r| r.inner.clone().into_primitives_receipt())
            .collect();
        // The root check, as blocks1's publisher does for a final block.
        receipts::check(&b.header, &rs)?;
        let index = self.index.then(|| indexed(&b, &answer));
        let (body, body_codec) = pack(codec, alloy::rlp::encode(&b.body))?;
        let (receipts, receipts_codec) = pack(codec, receipts::encode(&rs))?;
        Ok(Some(Tip {
            number,
            hash,
            record: TipRecord {
                header: b.header,
                body: FileRef {
                    reference: file_reference(&body),
                    codec: body_codec,
                },
                receipts: FileRef {
                    reference: file_reference(&receipts),
                    codec: receipts_codec,
                },
            },
            body,
            receipts,
            codec,
            indexed: index,
        }))
    }

    async fn indexed(&self, number: u64, hash: B256) -> Result<Option<Indexed>> {
        if self.hash_at(number).await?.is_none_or(|(h, _)| h != hash) {
            return Ok(None);
        }
        let b = crate::addr::fetch::fetch_full_block_once(self.provider, number).await?;
        if b.block.hash != hash {
            return Ok(None);
        }
        indexed(&b.block, &b.receipts).map(Some)
    }
}

impl Out for Sink {
    async fn put_tip(&self, chain_id: u64, t: Tip) -> Result<()> {
        let mut w = self.writer(self.stamp(None).await?);
        w.put(Object::File {
            reference: t.record.body.reference,
            data: t.body,
        })
        .await?;
        w.put(Object::File {
            reference: t.record.receipts.reference,
            data: t.receipts,
        })
        .await?;
        w.finish().await?;
        Sink::put_record(self, tip_id(chain_id, &t.hash), t.record.encode()?).await
    }

    async fn put_record(&self, id: B256, payload: Vec<u8>) -> Result<()> {
        Sink::put_record(self, id, payload).await
    }

    async fn put_objects(&self, objects: Vec<Object>) -> Result<()> {
        let mut w = self.writer(self.stamp(None).await?);
        for o in objects {
            w.put(o).await?;
        }
        w.finish().await
    }
}

/// Ctrl-C or SIGTERM ([`crate::stop`]), watched for the whole run: a step looks at it between
/// blocks. A second one stops at once (a restart redoes what was cut off; records are written
/// once).
fn ctrl_c_watch(tx: watch::Sender<bool>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut signals = match crate::stop::StopSignals::new() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(
                    "head: Ctrl-C and SIGTERM cannot be caught ({e}); stop it with a kill"
                );
                return;
            }
        };
        if !signals.next().await {
            return;
        }
        tracing::info!(
            "head: stopping after the block being put; Ctrl-C or SIGTERM again stops at once"
        );
        let _ = tx.send(true);
        if signals.next().await {
            tracing::warn!("head: stopped at once");
            std::process::exit(130);
        }
    })
}

pub async fn cli<P: Provider + Clone + 'static>(
    provider: &P,
    bee: &Bee,
    signer: &PrivateKeySigner,
    args: HeadArgs,
) -> Result<()> {
    let _lock = StateLock::acquire(&args.state)?;
    let chain_id = provider.get_chain_id().await?;
    let owner = format!("{:#x}", signer.address());
    let mut state = match load(&args.state)? {
        Some(s) => {
            ensure!(
                s.chain_id == chain_id && s.owner == owner,
                "{} is the head of owner {} on chain {}, not {owner} on {chain_id}",
                args.state.display(),
                s.owner,
                s.chain_id
            );
            s
        }
        // A new state: no build from before codecs put anything for it.
        None => State {
            chain_id,
            owner: owner.clone(),
            writes_ahead: true,
            ..Default::default()
        },
    };
    let beacon = BeaconApi::new(&args.beacon)?;
    let spec = beacon.chain_spec().await?;
    ensure!(
        spec.chain_id == chain_id,
        "the beacon node is chain {}, the execution node {chain_id}",
        spec.chain_id
    );
    let batch = match args.batch {
        Some(b) => b,
        None => bee.default_batch("head needs --batch <batch id>").await?,
    };
    let stamps = crate::addr::stamps::Stamps::open(
        bee.clone(),
        batch,
        Vec::new(),
        args.grace_days,
        args.slot_secs,
    )
    .await?;
    let sink = Sink::bee_with_fill_limit(
        bee.clone(),
        Arc::new(stamps),
        signer.clone(),
        args.concurrency,
        args.max_fill,
    );
    crate::addr::stamps::record_batches(&mut state.batches, [batch]);
    if let Some(c) = args.codec
        && c != state.codec
    {
        ensure!(
            state.writes_ahead,
            "{} was last run by a build from before codecs, which may have put a tip it did \
             not record: let head publish a block without --blocks1-codec first, then switch",
            args.state.display()
        );
        tracing::info!(from = %state.codec, to = %c, "head: tip records' files change codec");
        state.codec = c;
    }
    state.index = args.addr_tip;
    if state.index {
        state.addr_tip.use_batch(batch);
    }
    save(&args.state, &state)?;
    let mut client = Client::start(&beacon, &spec).await?;
    tracing::info!(%owner, chain_id, %batch, last_slot = ?state.last_slot, "head: following");
    let (stop_tx, mut stop) = watch::channel(false);
    // Kept, so that `stop.changed()` stays pending if the watch cannot start.
    let _sender = stop_tx.clone();
    let watching = ctrl_c_watch(stop_tx);
    let mut tries = Tries::default();
    let mut tick = tokio::time::interval(args.poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let blocks = Node {
        provider,
        index: state.index,
    };
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.changed() => {}
        }
        if *stop.borrow() {
            break;
        }
        if let Err(e) = step(
            &blocks,
            provider,
            &beacon,
            &mut client,
            &sink,
            &args.state,
            &mut state,
            &mut tries,
            &stop,
        )
        .await
        {
            // A failed step publishes nothing it has not saved. The next one waits a poll,
            // also when the step took longer than one (a Bee node down, a full batch).
            tracing::warn!("head: {e:#}");
            tokio::select! {
                _ = tokio::time::sleep(args.poll) => {}
                _ = stop.changed() => {}
            }
            if *stop.borrow() {
                break;
            }
            tick.reset();
        }
    }
    watching.abort();
    tracing::info!("head: stopped");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn step<P: Provider>(
    blocks: &impl Blocks,
    provider: &P,
    beacon: &BeaconApi,
    client: &mut Client,
    out: &impl Out,
    dir: &Path,
    state: &mut State,
    tries: &mut Tries,
    stop: &watch::Receiver<bool>,
) -> Result<()> {
    let pending_for = Duration::from_secs(PENDING_SLOTS * client.spec.seconds_per_slot);
    put_pending(out, dir, state, tries, pending_for).await?;
    let ssz = beacon.optimistic_update().await?;
    let s = client.verifier.optimistic_signature_slot(&ssz)?;
    if state.last_slot.is_some_and(|l| s <= l) {
        return Ok(());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let now_slot = client
        .spec
        .slot_at(now)
        .context("the clock is before genesis")?;
    // An update of a period past the committees the client knows: start it again from the
    // node's finalized block and the update of its period, which names the next committee,
    // and check once more. At most once a minute, failed starts included, so a node that
    // cannot serve them yet (finality stalled, an update not served) is asked again, not
    // hammered. Any other refusal (too few signers, an old attested slot, a bad signature)
    // only skips the update.
    let mut checked = client.verifier.check_optimistic(s, now_slot, &ssz);
    if let Err(e) = &checked
        && !client.verifier.knows_committee_of(s)
        && client.tried.elapsed() >= RESTART_EVERY
    {
        client.tried = Instant::now();
        let started = Client::start(beacon, &client.spec).await;
        *client = started.with_context(|| {
            format!("starting the light client again after the update of slot {s} failed: {e:#}")
        })?;
        checked = client.verifier.check_optimistic(s, now_slot, &ssz);
    }
    let o = checked?;
    let (Some(number), hash) = o.execution else {
        anyhow::bail!("the optimistic update of slot {s} names no block number (Gloas)");
    };
    let finalized = provider
        .get_block_by_number(BlockNumberOrTag::Finalized)
        .await?
        .context("the execution node has no finalized block")?
        .header
        .number;
    let floor = finalized.saturating_sub(BELOW_FINAL);
    if publish_tips(blocks, out, dir, state, floor, number, hash, stop).await? != Reached::Head {
        return Ok(());
    }
    let p = Publication::new(&client.spec, Kind::Optimistic, s, o.attested.slot, &ssz)?;
    ensure!(
        p.files.is_empty(),
        "an optimistic update too large for one SOC"
    );
    put_optimistic(out, dir, state, tries, s, p.identifier, p.payload).await?;
    tracing::info!(
        slot = s,
        block = number,
        %hash,
        signers = o.participants,
        behind = now_slot.saturating_sub(s),
        "head: published"
    );
    Ok(())
}

/// Puts the optimistic record a run saved but did not put, unchanged. An error while it is
/// retried, for [`PENDING_SLOTS`] slots: readers step back over a missing slot
/// (`lc1.mjs`, `head()`), and after that the next slot's record replaces it.
async fn put_pending(
    out: &impl Out,
    dir: &Path,
    state: &mut State,
    tries: &mut Tries,
    pending_for: Duration,
) -> Result<()> {
    let Some((id, payload)) = state.pending.clone() else {
        return Ok(());
    };
    let slot = state.last_slot.unwrap_or_default();
    match out.put_record(id, payload.to_vec()).await {
        Ok(()) => tries.pending = None,
        Err(e) if tries.pending.get_or_insert_with(Instant::now).elapsed() < pending_for => {
            return Err(e.context(format!(
                "putting the saved optimistic record of slot {slot} again"
            )));
        }
        Err(e) => {
            tracing::error!("head: the optimistic record of slot {slot} is lost: {e:#}");
            tries.pending = None;
        }
    }
    state.pending = None;
    save(dir, state)
}

/// Saves the record before it is put: a restart never builds a second record for slot `s`
/// (the source may serve another update for it), it puts this one again.
async fn put_optimistic(
    out: &impl Out,
    dir: &Path,
    state: &mut State,
    tries: &mut Tries,
    s: u64,
    id: B256,
    payload: Vec<u8>,
) -> Result<()> {
    // Written ahead: every put of a slot's record follows a successful save of that same
    // record. A failed save puts the state in memory back as it was, so that the slot is
    // tried again (issue 177). Even when it renamed the file before failing (the directory's
    // sync), the record there was never put: the next save overwrites it, or a restart before
    // one loads and puts it, still the slot's only version. (`step` clears `pending` before
    // calling this, so an earlier pending record is restored only defensively.)
    let before = (state.last_slot, state.pending.take());
    state.last_slot = Some(s);
    state.pending = Some((id, payload.clone().into()));
    if let Err(e) = save(dir, state) {
        (state.last_slot, state.pending) = before;
        return Err(e.context(format!(
            "saving the optimistic record of slot {s} before its put"
        )));
    }
    if let Err(e) = out.put_record(id, payload).await {
        tries.pending = Some(Instant::now());
        return Err(e.context(format!("putting the optimistic record of slot {s}")));
    }
    state.pending = None;
    save(dir, state)
}

/// How far [`publish_tips`] got.
#[derive(Debug, PartialEq, Eq)]
enum Reached {
    /// Every block up to the head has its tip record: its optimistic record may follow.
    Head,
    /// Not yet: the node does not have the head's chain (yet), a catch-up step, or a stop.
    NotYet,
}

/// Tip records of every block from the last one published (or `BELOW_FINAL` below the
/// finalized one, `floor`) up to block `number`, hash `hash`, oldest first, one block
/// fetched and put at a time, the state saved after each. Further than `MAX_WALK`: caught
/// up from below instead ([`catch_up`]).
#[allow(clippy::too_many_arguments)]
async fn publish_tips(
    blocks: &impl Blocks,
    out: &impl Out,
    dir: &Path,
    state: &mut State,
    floor: u64,
    number: u64,
    hash: B256,
    stop: &watch::Receiver<bool>,
) -> Result<Reached> {
    let base = state.tips.back().copied().filter(|(n, _)| *n >= floor);
    let from = base.map_or(floor, |(n, _)| n);
    if number > from + MAX_WALK {
        catch_up(
            blocks,
            out,
            dir,
            state,
            floor,
            from,
            base.map(|(_, h)| h),
            stop,
        )
        .await?;
        return Ok(Reached::NotYet);
    }
    // Down by hash alone, the cheap lookup, to a block published or the floor.
    let mut down = Vec::new();
    let (mut n, mut h) = (number, hash);
    while n > floor && !state.has(&h) {
        if *stop.borrow() {
            return Ok(Reached::NotYet);
        }
        if number - n >= 2 * MAX_WALK {
            // The tips from here up are on a branch the head left (a deep reorg, or a
            // catch-up on a branch the execution node later left): the walk passed their
            // numbers with other hashes. Those below stay; the next step goes on from them,
            // and `catch_up` drops at once those of them off the node's chain. Below the
            // floor none is used again, and `REMEMBER` lets them go.
            state.tips.retain(|(m, _)| *m < n);
            save(dir, state)?;
            anyhow::bail!(
                "the head {number} does not meet the blocks published below it within \
                 {} blocks: dropping the tip records from block {n} up",
                2 * MAX_WALK
            );
        }
        match blocks.hash_at(n).await? {
            Some((got, parent)) if got == h => {
                down.push((n, h));
                h = parent;
                n -= 1;
            }
            _ => {
                tracing::debug!(n, %h, "head: the execution node does not have it yet");
                return Ok(Reached::NotYet);
            }
        }
    }
    // Oldest first: a tip record only after its parent's, and all before the optimistic
    // record that leads to them.
    for (n, h) in down.into_iter().rev() {
        if *stop.borrow() {
            return Ok(Reached::NotYet);
        }
        let Some(t) = blocks.tip(n, h, state.codec_for(&h)).await? else {
            return Ok(Reached::NotYet);
        };
        put_tip(blocks, out, dir, state, t).await?;
    }
    Ok(Reached::Head)
}

/// Puts a block's tip record, remembers it and saves: a restart does not put again what is
/// published.
async fn put_tip(
    blocks: &impl Blocks,
    out: &impl Out,
    dir: &Path,
    state: &mut State,
    mut t: Tip,
) -> Result<()> {
    let (number, hash, codec) = (t.number, t.hash, t.codec);
    let index = t.indexed.take();
    if !state.putting.contains(&(hash, codec)) {
        let was = (state.putting.clone(), state.writes_ahead);
        state.putting.push((hash, codec));
        let excess = state.putting.len().saturating_sub(REMEMBER);
        state.putting.drain(..excess);
        // From this save on, every tip this build puts is written ahead: one an earlier
        // build left unrecorded is the first it walks to, and is in `putting` now.
        state.writes_ahead = true;
        if let Err(e) = save(dir, state) {
            // Not on disk: a retry must save it before it puts.
            (state.putting, state.writes_ahead) = was;
            return Err(e);
        }
    }
    out.put_tip(state.chain_id, t).await?;
    // Before the block counts as published: a failed put is made again with it, unchanged.
    match index.filter(|_| state.index) {
        Some(Ok(b)) => {
            let io = TipIo {
                blocks,
                out,
                left: std::sync::Mutex::new(READ_TIME),
            };
            state.addr_tip.block(&io, state.chain_id, hash, b).await?;
        }
        Some(Err(e)) => tracing::warn!("head: block {number} gets no tip index: {e:#}"),
        None => {}
    }
    state.putting.retain(|(h, _)| *h != hash);
    state.tips.push_back((number, hash));
    while state.tips.len() > REMEMBER {
        state.tips.pop_front();
    }
    save(dir, state)
}

/// Tip records for the `MAX_WALK` blocks after `from`, by number, each the child of the one
/// before (of `parent`, the hash of `from`, when known), and no optimistic record: the
/// head is too far above to walk down to them in one step. A later step goes on from the
/// last of them, and the walk down from the head meets them once they are close.
#[allow(clippy::too_many_arguments)]
async fn catch_up(
    blocks: &impl Blocks,
    out: &impl Out,
    dir: &Path,
    state: &mut State,
    floor: u64,
    from: u64,
    mut parent: Option<B256>,
    stop: &watch::Receiver<bool>,
) -> Result<()> {
    for n in from + 1..=from + MAX_WALK {
        if *stop.borrow() {
            return Ok(());
        }
        let Some((h, _)) = blocks.hash_at(n).await? else {
            break;
        };
        let Some(t) = blocks.tip(n, h, state.codec_for(&h)).await? else {
            break;
        };
        // The verified header's parent hash, not the lookup's.
        if let Some(p) = parent
            && t.record.header.parent_hash != p
        {
            // A reorg under the last tips: drop those the execution node holds another
            // block for, down to the floor, and the next step goes on from the newest
            // left. A number the node does not answer for stops it, dropping nothing more.
            let mut checked = Ok(());
            while let Some(&(m, mh)) = state.tips.back()
                && m >= floor
            {
                match blocks.hash_at(m).await {
                    Ok(Some((got, _))) if got != mh => state.tips.pop_back(),
                    Ok(_) => break,
                    Err(e) => {
                        checked = Err(e);
                        break;
                    }
                };
            }
            save(dir, state)?;
            checked?;
            let go_on = match state.tips.back() {
                Some((m, _)) if *m >= floor => *m,
                _ => floor,
            };
            anyhow::bail!(
                "block {n} is not the child of the last tip record: going on from block {go_on}"
            );
        }
        parent = Some(h);
        put_tip(blocks, out, dir, state, t).await?;
    }
    tracing::info!(
        to = state.tips.back().map(|(n, _)| *n),
        "head: catching up below the head"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addr::detect::Appearance;
    use crate::blocks1::codec::Codec;
    use alloy::consensus::Header;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A made-up chain the node serves: block number to header.
    #[derive(Default)]
    struct Made(Mutex<HashMap<u64, Header>>);

    impl Made {
        /// Blocks `from..=to`, children of the node's block `from - 1` (or of `0xaa…`);
        /// `salt` tells branches apart.
        fn extend(&self, from: u64, to: u64, salt: u8) {
            let mut m = self.0.lock().unwrap();
            for n in from..=to {
                let parent = m
                    .get(&n.wrapping_sub(1))
                    .map_or(B256::repeat_byte(0xaa), |h| h.hash_slow());
                let h = Header {
                    number: n,
                    parent_hash: parent,
                    extra_data: vec![salt].into(),
                    ..Default::default()
                };
                m.insert(n, h);
            }
            m.retain(|k, _| *k <= to);
        }
        fn hash(&self, n: u64) -> B256 {
            self.0.lock().unwrap()[&n].hash_slow()
        }
    }

    impl Blocks for Made {
        async fn hash_at(&self, n: u64) -> Result<Option<(B256, B256)>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&n)
                .map(|h| (h.hash_slow(), h.parent_hash)))
        }
        async fn tip(&self, n: u64, hash: B256, codec: Compression) -> Result<Option<Tip>> {
            let Some(header) = self.0.lock().unwrap().get(&n).cloned() else {
                return Ok(None);
            };
            if header.hash_slow() != hash {
                return Ok(None);
            }
            Ok(Some(Tip {
                number: n,
                hash,
                record: TipRecord {
                    header,
                    body: FileRef {
                        reference: B256::ZERO,
                        codec: match codec {
                            Compression::None => Codec::None,
                            Compression::Zstd => Codec::Zstd { length: 0 },
                        },
                    },
                    receipts: FileRef::plain(B256::ZERO),
                },
                body: Vec::new(),
                receipts: Vec::new(),
                codec,
                indexed: Some(Ok(self.indexed(n, hash).await?.unwrap())),
            }))
        }
        async fn indexed(&self, n: u64, hash: B256) -> Result<Option<Indexed>> {
            let Some((h, parent)) = self.hash_at(n).await? else {
                return Ok(None);
            };
            // One appearance a block: its own address, sender of its first transaction.
            Ok((h == hash).then(|| Indexed {
                number: n,
                parent,
                appearances: vec![Appearance {
                    block: n,
                    slot: 1,
                    address: alloy::primitives::Address::left_padding_from(&hash[..19]),
                    roles: 1,
                }],
            }))
        }
    }

    /// What was put, in order; the puts from `fail_from` on fail.
    #[derive(Default)]
    struct Puts {
        tips: Mutex<Vec<u64>>,
        records: Mutex<Vec<(B256, Vec<u8>)>>,
        fail_from: Mutex<Option<usize>>,
        /// Every tip tried, put or not, with its body's codec.
        tried: Mutex<Vec<(u64, Codec)>>,
        /// The tip index's records.
        index: Mutex<HashMap<B256, Vec<u8>>>,
    }

    impl Puts {
        fn fails(&self) -> bool {
            let n = self.tips.lock().unwrap().len() + self.records.lock().unwrap().len();
            self.fail_from.lock().unwrap().is_some_and(|f| n >= f)
        }
        fn tips(&self) -> Vec<u64> {
            std::mem::take(&mut *self.tips.lock().unwrap())
        }
    }

    impl Out for Puts {
        async fn put_tip(&self, _chain_id: u64, t: Tip) -> Result<()> {
            self.tried
                .lock()
                .unwrap()
                .push((t.number, t.record.body.codec));
            ensure!(!self.fails(), "Bee is down");
            self.tips.lock().unwrap().push(t.number);
            Ok(())
        }
        async fn put_record(&self, id: B256, payload: Vec<u8>) -> Result<()> {
            ensure!(!self.fails(), "Bee is down");
            self.records.lock().unwrap().push((id, payload));
            Ok(())
        }
        async fn put_objects(&self, objects: Vec<Object>) -> Result<()> {
            ensure!(!self.fails(), "Bee is down");
            let mut index = self.index.lock().unwrap();
            for o in objects {
                let Object::Soc {
                    identifier,
                    payload,
                } = o
                else {
                    continue;
                };
                // Written once: put again, a record is the same.
                let old = index.insert(identifier, payload.clone());
                assert!(old.is_none_or(|old| old == payload), "a second version");
            }
            Ok(())
        }
    }

    /// A state directory, removed when the test ends.
    struct Dir(PathBuf);

    impl std::ops::Deref for Dir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dir(name: &str) -> Dir {
        // In memory where there is one: a step saves after every block, synced.
        let shm = Path::new("/dev/shm");
        let root = if shm.is_dir() {
            shm.to_path_buf()
        } else {
            std::env::temp_dir()
        };
        let d = root.join(format!("ethswarm-head-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn numbers(s: &State) -> Vec<u64> {
        s.tips.iter().map(|(n, _)| *n).collect()
    }

    #[tokio::test]
    async fn publishes_up_to_the_head_oldest_first_and_only_what_is_new() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("new"));
        let (_tx, stop) = watch::channel(false);
        let mut state = State::default();
        chain.extend(1, 10, 0);
        // From the floor (5) up: 6 to 10.
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 10, chain.hash(10), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert_eq!(out.tips(), vec![6, 7, 8, 9, 10]);
        // Two more: only those.
        chain.extend(11, 12, 0);
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 12, chain.hash(12), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert_eq!(out.tips(), vec![11, 12]);
        // Saved after each block.
        assert_eq!(
            numbers(&load(&d).unwrap().unwrap()),
            (6..=12).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn a_reorg_publishes_the_new_branch_from_the_fork() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("reorg"));
        let (_tx, stop) = watch::channel(false);
        let mut state = State::default();
        chain.extend(1, 10, 0);
        publish_tips(&chain, &out, &d, &mut state, 5, 10, chain.hash(10), &stop)
            .await
            .unwrap();
        out.tips();
        // 9 and 10 replaced, and 11 on top.
        chain.extend(9, 11, 1);
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 11, chain.hash(11), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert_eq!(out.tips(), vec![9, 10, 11]);
    }

    #[tokio::test]
    async fn a_head_the_node_does_not_have_yet_publishes_nothing() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("behind"));
        let (_tx, stop) = watch::channel(false);
        let mut state = State::default();
        chain.extend(1, 10, 0);
        let r = publish_tips(
            &chain,
            &out,
            &d,
            &mut state,
            5,
            11,
            B256::repeat_byte(1),
            &stop,
        );
        assert_eq!(r.await.unwrap(), Reached::NotYet);
        // Another branch's head at a number the node has.
        let r = publish_tips(
            &chain,
            &out,
            &d,
            &mut state,
            5,
            10,
            B256::repeat_byte(1),
            &stop,
        );
        assert_eq!(r.await.unwrap(), Reached::NotYet);
        assert!(out.tips().is_empty());
    }

    #[tokio::test]
    async fn a_failed_put_keeps_what_was_published_and_a_restart_goes_on() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("fail"));
        let (_tx, stop) = watch::channel(false);
        let mut state = State::default();
        chain.extend(1, 10, 0);
        *out.fail_from.lock().unwrap() = Some(2);
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 10, chain.hash(10), &stop);
        assert!(r.await.is_err());
        assert_eq!(out.tips(), vec![6, 7]);
        // A restart from the saved state puts 8 to 10 only.
        *out.fail_from.lock().unwrap() = None;
        let mut state = load(&d).unwrap().unwrap();
        assert_eq!(numbers(&state), vec![6, 7]);
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 10, chain.hash(10), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert_eq!(out.tips(), vec![8, 9, 10]);
    }

    /// A tip whose put may have reached Bee before the state was saved is built again with
    /// the codec it was put with, whatever codec the restart asks for.
    #[tokio::test]
    async fn a_codec_switch_does_not_change_a_tip_that_may_be_out() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("codec"));
        let (_tx, stop) = watch::channel(false);
        let mut state = State {
            codec: Compression::Zstd,
            ..State::default()
        };
        chain.extend(1, 10, 0);
        *out.fail_from.lock().unwrap() = Some(2);
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 10, chain.hash(10), &stop);
        assert!(r.await.is_err());
        let mut state = load(&d).unwrap().unwrap();
        assert_eq!(state.putting, vec![(chain.hash(8), Compression::Zstd)]);
        // Restarted with --blocks1-codec none: block 8 stays zstd, 9 and 10 switch.
        state.codec = Compression::None;
        *out.fail_from.lock().unwrap() = None;
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 10, chain.hash(10), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        let zstd = Codec::Zstd { length: 0 };
        assert_eq!(
            *out.tried.lock().unwrap(),
            vec![
                (6, zstd),
                (7, zstd),
                (8, zstd),
                (8, zstd),
                (9, Codec::None),
                (10, Codec::None)
            ]
        );
        assert!(load(&d).unwrap().unwrap().putting.is_empty());
    }

    /// A write-ahead that could not be saved is not kept in memory: the retry saves it
    /// before its put, and the put never runs with nothing on disk.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_write_ahead_is_saved_again_before_the_put() {
        use std::os::unix::fs::PermissionsExt;
        let (chain, out, d) = (Made::default(), Puts::default(), dir("ahead"));
        let (_tx, stop) = watch::channel(false);
        let mut state = State::default();
        chain.extend(1, 10, 0);
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 6, chain.hash(6), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        /// Makes the directory writable again however the test ends.
        struct Writable<'a>(&'a Path);
        impl Drop for Writable<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
            }
        }
        let writable = Writable(&d);
        std::fs::set_permissions(&*d, std::fs::Permissions::from_mode(0o500)).unwrap();
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 7, chain.hash(7), &stop).await;
        drop(writable);
        if r.is_ok() {
            return; // Running as root: the directory stayed writable.
        }
        assert!(state.putting.is_empty());
        assert_eq!(out.tried.lock().unwrap().len(), 1, "block 7 was never put");
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 7, chain.hash(7), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert_eq!(numbers(&load(&d).unwrap().unwrap()), vec![6, 7]);
    }

    #[tokio::test]
    async fn a_stop_ends_the_step_between_blocks() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("stop"));
        let (tx, stop) = watch::channel(false);
        let mut state = State::default();
        chain.extend(1, 10, 0);
        tx.send(true).unwrap();
        let r = publish_tips(&chain, &out, &d, &mut state, 5, 10, chain.hash(10), &stop);
        assert_eq!(r.await.unwrap(), Reached::NotYet);
        assert!(out.tips().is_empty());
        let r = publish_tips(&chain, &out, &d, &mut state, 0, 1000, chain.hash(10), &stop);
        assert_eq!(r.await.unwrap(), Reached::NotYet);
        assert!(out.tips().is_empty());
    }

    #[tokio::test]
    async fn a_long_stop_is_caught_up_from_below_and_a_reorg_under_it_dropped() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("catch"));
        let (_tx, stop) = watch::channel(false);
        let mut state = State::default();
        let top = 2 * MAX_WALK + 50;
        chain.extend(1, top, 0);
        let head = chain.hash(top);
        // From the floor (0): two catch-up steps, then the walk meets them.
        for k in 1..=2 {
            let r = publish_tips(&chain, &out, &d, &mut state, 0, top, head, &stop);
            assert_eq!(r.await.unwrap(), Reached::NotYet);
            assert_eq!(state.tips.back().unwrap().0, k * MAX_WALK);
        }
        let r = publish_tips(&chain, &out, &d, &mut state, 0, top, head, &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert_eq!(out.tips(), (1..=top).collect::<Vec<_>>());

        // A reorg 10 blocks under the last tips, and a head far above: the catch-up drops
        // the 10 in one step and goes on from the fork.
        let fork = top - 10;
        let top2 = top + MAX_WALK + 20;
        chain.extend(fork + 1, top2, 1);
        let head2 = chain.hash(top2);
        let r = publish_tips(&chain, &out, &d, &mut state, 0, top2, head2, &stop);
        assert!(
            r.await
                .unwrap_err()
                .to_string()
                .contains(&format!("going on from block {fork}"))
        );
        assert_eq!(state.tips.back().unwrap().0, fork);
        let r = publish_tips(&chain, &out, &d, &mut state, 0, top2, head2, &stop);
        assert_eq!(r.await.unwrap(), Reached::NotYet);
        let r = publish_tips(&chain, &out, &d, &mut state, 0, top2, head2, &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert_eq!(out.tips(), (fork + 1..=top2).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_walk_that_never_meets_the_tips_drops_those_it_passed() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("deep"));
        let (_tx, stop) = watch::channel(false);
        // Tips 1 to 1000 (finality stalled at the floor, 0), then the node's chain forks
        // at 400 and runs to 1300.
        chain.extend(1, 1000, 0);
        let mut state = State {
            tips: (1..=1000).map(|n| (n, chain.hash(n))).collect(),
            ..Default::default()
        };
        chain.extend(401, 1300, 1);
        let r = publish_tips(
            &chain,
            &out,
            &d,
            &mut state,
            0,
            1300,
            chain.hash(1300),
            &stop,
        );
        let e = r.await.unwrap_err().to_string();
        assert!(
            e.contains("dropping the tip records from block 532 up"),
            "{e}"
        );
        assert_eq!(state.tips.back().unwrap().0, 531);
        // The next step's catch-up finds the fork and drops the rest in one step.
        let r = publish_tips(
            &chain,
            &out,
            &d,
            &mut state,
            0,
            1300,
            chain.hash(1300),
            &stop,
        );
        assert!(
            r.await
                .unwrap_err()
                .to_string()
                .contains("going on from block 400")
        );
        assert_eq!(state.tips.back().unwrap().0, 400);
        let r = publish_tips(
            &chain,
            &out,
            &d,
            &mut state,
            0,
            1300,
            chain.hash(1300),
            &stop,
        );
        assert_eq!(r.await.unwrap(), Reached::NotYet);
        // A second catch-up step (785 to 1168), then the walk from the head.
        for want in [Reached::NotYet, Reached::Head] {
            let r = publish_tips(
                &chain,
                &out,
                &d,
                &mut state,
                0,
                1300,
                chain.hash(1300),
                &stop,
            );
            assert_eq!(r.await.unwrap(), want);
        }
        assert_eq!(out.tips(), (401..=1300).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_saved_optimistic_record_is_put_again_unchanged_then_given_up() {
        let (out, d) = (Puts::default(), dir("pending"));
        let mut state = State::default();
        let mut tries = Tries::default();
        let id = B256::repeat_byte(7);
        // The first put fails: saved as pending, the slot marked done.
        *out.fail_from.lock().unwrap() = Some(0);
        let r = put_optimistic(&out, &d, &mut state, &mut tries, 9, id, vec![1, 2, 3]);
        assert!(r.await.is_err());
        let mut state = load(&d).unwrap().unwrap();
        assert_eq!(state.last_slot, Some(9));
        assert_eq!(state.pending, Some((id, vec![1, 2, 3].into())));
        // A restart puts the same payload again.
        *out.fail_from.lock().unwrap() = None;
        let mut tries = Tries::default();
        put_pending(&out, &d, &mut state, &mut tries, Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(*out.records.lock().unwrap(), vec![(id, vec![1, 2, 3])]);
        assert_eq!(load(&d).unwrap().unwrap().pending, None);
        // Failing for longer than it is retried: given up, and the step goes on.
        state.pending = Some((id, vec![4].into()));
        *out.fail_from.lock().unwrap() = Some(0);
        let r = put_pending(&out, &d, &mut state, &mut tries, Duration::from_secs(60));
        assert!(r.await.is_err());
        assert!(state.pending.is_some());
        put_pending(&out, &d, &mut state, &mut tries, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(state.pending, None);
    }

    #[tokio::test]
    async fn a_failed_save_puts_nothing_and_leaves_the_state() {
        let out = Puts::default();
        // A "directory" that is a file: the write-ahead save fails.
        let base = dir("unsaved");
        let d = base.join("file");
        std::fs::write(&d, b"").unwrap();
        // Defensive (`step` never calls with one): a record of an earlier slot still pending
        // stays so when the save fails.
        let earlier = Some((B256::repeat_byte(6), vec![9].into()));
        let mut state = State {
            last_slot: Some(8),
            pending: earlier.clone(),
            ..State::default()
        };
        let mut tries = Tries::default();
        let id = B256::repeat_byte(7);
        let r = put_optimistic(&out, &d, &mut state, &mut tries, 9, id, vec![1, 2, 3]);
        assert!(r.await.is_err());
        assert_eq!((state.last_slot, &state.pending), (Some(8), &earlier));
        assert!(out.records.lock().unwrap().is_empty());
    }

    #[test]
    fn one_publisher_per_state_directory() {
        let d = dir("lock");
        let _held = StateLock::acquire(&d).unwrap();
        assert!(StateLock::acquire(&d).is_err());
    }

    /// The anchor of the chain's block `n`, with every bucket it names there.
    fn anchor(chain: &Made, out: &Puts, n: u64) -> Option<crate::addr::tip::Anchor> {
        use crate::addr::tip::{Anchor, Bucket, TIP_ROLES, anchor_id, bucket_id, first_of};
        let index = out.index.lock().unwrap();
        let hash = chain.hash(n);
        let a = index.get(&anchor_id(0, TIP_ROLES, &hash))?;
        let a = Anchor::decode(a, TIP_ROLES, &hash, None).unwrap();
        for p in a.pieces() {
            assert_eq!(p.hash, chain.hash(p.last), "a piece off the chain");
            let mut records = 0;
            for k in 0..p.buckets {
                let b = &index[&bucket_id(0, TIP_ROLES, p.level, &p.hash, k)];
                let b = Bucket::decode(b, TIP_ROLES, &p, k).unwrap();
                let crate::addr::layout::BucketBody::Inline(r) = b.body else {
                    panic!("a paged bucket of a few records")
                };
                records += r.len() as u64;
            }
            assert_eq!(records, p.last + 1 - first_of(p.level, p.last).unwrap());
        }
        if a.first_block() > 0 {
            assert_eq!(a.below, chain.hash(a.first_block() - 1));
        }
        Some(a)
    }

    /// A chain whose blocks below the head take a while to read, the first of a block's reads
    /// `delay.0` and each other one `delay.1`; `asked` counts them.
    struct Slow {
        chain: Made,
        delay: Mutex<(Duration, Duration)>,
        asked: Mutex<usize>,
    }

    impl Blocks for Slow {
        async fn hash_at(&self, n: u64) -> Result<Option<(B256, B256)>> {
            self.chain.hash_at(n).await
        }
        async fn tip(&self, n: u64, hash: B256, codec: Compression) -> Result<Option<Tip>> {
            self.chain.tip(n, hash, codec).await
        }
        async fn indexed(&self, n: u64, hash: B256) -> Result<Option<Indexed>> {
            let (first, then) = *self.delay.lock().unwrap();
            let asked = {
                let mut n = self.asked.lock().unwrap();
                *n += 1;
                *n
            };
            let delay = if asked == 1 { first } else { then };
            tokio::time::sleep(delay).await;
            self.chain.indexed(n, hash).await
        }
    }

    /// One block a 12-second slot from a node of any speed: the reads take at most
    /// `READ_TIME` of it, and go on with every block as long as the node answers one in time.
    #[tokio::test(start_paused = true)]
    async fn the_reads_below_the_head_keep_to_their_time() {
        const SLOT: Duration = Duration::from_secs(12);
        let slow = Slow {
            chain: Made::default(),
            delay: Mutex::default(),
            asked: Mutex::default(),
        };
        slow.chain.extend(1, 1200, 0);
        let out = Puts::default();
        let mut index = crate::addr::tip::Published::default();
        let mut n = 1000;
        // Publishes `blocks` blocks a slot apart, and gives the reads of each.
        let mut run = async |first: u64, then: u64, blocks: usize| {
            *slow.delay.lock().unwrap() =
                (Duration::from_millis(first), Duration::from_millis(then));
            let mut asked = Vec::new();
            for _ in 0..blocks {
                let (h, start) = (slow.chain.hash(n), tokio::time::Instant::now());
                let b = slow.chain.indexed(n, h).await.unwrap().unwrap();
                *slow.asked.lock().unwrap() = 0;
                let io = TipIo {
                    blocks: &slow,
                    out: &out,
                    left: Mutex::new(READ_TIME),
                };
                index.block(&io, 0, h, b).await.unwrap();
                assert!(start.elapsed() <= READ_TIME, "{:?}", start.elapsed());
                asked.push(*slow.asked.lock().unwrap());
                tokio::time::sleep_until(start + SLOT).await;
                n += 1;
            }
            asked
        };
        // Two groups a block; then as many reads as begin in the first half of the time.
        assert_eq!(run(100, 100, 1).await, [16]);
        assert_eq!(run(1100, 1100, 6).await, [3; 6]);
        assert_eq!(run(2499, 2499, 4).await, [2; 4]);
        assert_eq!(run(2501, 2501, 4).await, [1; 4]);
        // One cut off for the time those before it took is not the node's fault.
        assert_eq!(run(1000, 6000, 3).await, [2; 3]);
        // One that has the whole time and does not answer: the node is left alone a minute.
        assert_eq!(run(6000, 6000, 7).await, [1, 0, 0, 0, 0, 0, 1]);
        assert_eq!(run(100, 100, 5).await, [0; 5]);
        assert!(run(100, 100, 1).await[0] > 0);
    }

    fn indexing() -> State {
        State {
            index: true,
            ..State::default()
        }
    }

    #[tokio::test]
    async fn the_tip_index_fills_below_the_head_then_every_block_has_an_anchor() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("index"));
        let (_tx, stop) = watch::channel(false);
        let mut state = indexing();
        chain.extend(1, 1100, 0);
        let mut first = None;
        for n in 1000..=1100 {
            let h = chain.hash(n);
            let r = publish_tips(&chain, &out, &d, &mut state, 995, n, h, &stop);
            assert_eq!(r.await.unwrap(), Reached::Head);
            match (anchor(&chain, &out, n), first) {
                (Some(_), None) => first = Some(n),
                (None, Some(_)) => panic!("no anchor for block {n}"),
                _ => {}
            }
        }
        // Blocks 996 to 1025: two groups below each, and the four that end in between.
        assert_eq!(first, Some(1025));
        // A restart goes on at once: what was published is saved.
        let mut state = load(&d).unwrap().unwrap();
        state.index = true;
        chain.extend(1101, 1101, 0);
        let h = chain.hash(1101);
        let r = publish_tips(&chain, &out, &d, &mut state, 995, 1101, h, &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        assert!(anchor(&chain, &out, 1101).is_some());
        // A lost state fills again, and writes no second version of a record (`Puts` checks).
        let mut state = indexing();
        for n in 1050..=1101 {
            let h = chain.hash(n);
            let r = publish_tips(&chain, &out, &d, &mut state, 1045, n, h, &stop);
            assert_eq!(r.await.unwrap(), Reached::Head);
        }
    }

    #[tokio::test]
    async fn the_tip_index_follows_a_reorg_across_a_group() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("index-reorg"));
        let (_tx, stop) = watch::channel(false);
        let mut state = indexing();
        chain.extend(0, 20, 0); // from genesis: every group is there at once
        let r = publish_tips(&chain, &out, &d, &mut state, 0, 20, chain.hash(20), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        let before = anchor(&chain, &out, 20).unwrap();
        assert_eq!((before.groups.len(), before.blocks.len()), (2, 5));
        chain.extend(14, 21, 1);
        let r = publish_tips(&chain, &out, &d, &mut state, 0, 21, chain.hash(21), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        for n in 14..=21 {
            let a = anchor(&chain, &out, n).unwrap();
            assert_eq!(a.groups[0], before.groups[0]);
            assert_ne!(a.hash(), before.hash());
        }
    }

    #[tokio::test]
    async fn a_failed_put_of_the_index_is_made_again_with_the_block() {
        let (chain, out, d) = (Made::default(), Puts::default(), dir("index-fail"));
        let (_tx, stop) = watch::channel(false);
        let mut state = indexing();
        chain.extend(0, 10, 0);
        // Block 3's tip record is put, its index is not.
        *out.fail_from.lock().unwrap() = Some(3);
        let r = publish_tips(&chain, &out, &d, &mut state, 0, 10, chain.hash(10), &stop);
        assert!(r.await.is_err());
        assert_eq!(numbers(&state), vec![1, 2]);
        *out.fail_from.lock().unwrap() = None;
        let r = publish_tips(&chain, &out, &d, &mut state, 0, 10, chain.hash(10), &stop);
        assert_eq!(r.await.unwrap(), Reached::Head);
        for n in 1..=10 {
            assert!(anchor(&chain, &out, n).is_some(), "block {n}");
        }
    }
}
