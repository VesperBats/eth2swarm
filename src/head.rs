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
//! 2. the update itself as `lc1:optimistic:<signature slot>`.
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
//! content-determined, and writing one again stores the same SOC.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::B256;
use alloy::providers::Provider;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::blocks1::layout::{TipRecord, tip_id};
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
    pub grace_days: u64,
    pub slot_secs: u64,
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
}

impl State {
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
    let p = state_path(dir);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
    std::fs::File::open(&tmp)?.sync_all()?;
    std::fs::rename(&tmp, &p).with_context(|| format!("writing {}", p.display()))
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
}

/// Block `number` with its receipts, if the node's block of that number has hash `hash`
/// (any hash when `None`; else `None` is returned: the node is behind, or on another
/// branch, and the next update tells).
async fn tip<P: Provider>(provider: &P, number: u64, hash: Option<B256>) -> Result<Option<Tip>> {
    let quick = provider
        .get_block_by_number(BlockNumberOrTag::Number(number))
        .await
        .with_context(|| format!("querying block {number}"))?;
    let Some(quick) = quick else {
        return Ok(None);
    };
    if hash.is_some_and(|h| quick.header.hash != h) {
        return Ok(None);
    }
    let b = crate::chain::fetch_verified_block(provider, number).await?;
    if b.hash != quick.header.hash {
        return Ok(None);
    }
    let hash = b.hash;
    ensure!(b.aura.is_none(), "block {number} is sealed by AuRa");
    let rs = provider
        .get_block_receipts(BlockId::hash(hash))
        .await
        .with_context(|| format!("querying receipts of block {number}"))?
        .with_context(|| format!("no receipts for block {number}"))?;
    let rs: Vec<_> = rs
        .iter()
        .map(|r| r.inner.clone().into_primitives_receipt())
        .collect();
    // The root check, as blocks1's publisher does for a final block.
    receipts::check(&b.header, &rs)?;
    let body = alloy::rlp::encode(&b.body);
    let receipts = receipts::encode(&rs);
    Ok(Some(Tip {
        number,
        hash,
        record: TipRecord {
            header: b.header,
            body_ref: file_reference(&body),
            receipts_ref: file_reference(&receipts),
        },
        body,
        receipts,
    }))
}

pub async fn cli<P: Provider + Clone + 'static>(
    provider: &P,
    bee: &Bee,
    signer: &PrivateKeySigner,
    args: HeadArgs,
) -> Result<()> {
    std::fs::create_dir_all(&args.state)?;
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
        None => State {
            chain_id,
            owner: owner.clone(),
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
    let sink = Sink::bee(
        bee.clone(),
        Arc::new(stamps),
        signer.clone(),
        args.concurrency,
    );
    let mut client = Client::start(&beacon, &spec).await?;
    tracing::info!(%owner, chain_id, last_slot = ?state.last_slot, "head: following");
    let mut tries = Tries::default();
    let mut tick = tokio::time::interval(args.poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("head: stopped");
                return Ok(());
            }
        }
        if let Err(e) = step(
            provider,
            &beacon,
            &mut client,
            &sink,
            &args,
            &mut state,
            &mut tries,
        )
        .await
        {
            // A failed step publishes nothing it has not saved; the next tick tries again.
            tracing::warn!("head: {e:#}");
        }
    }
}

async fn step<P: Provider>(
    provider: &P,
    beacon: &BeaconApi,
    client: &mut Client,
    sink: &Sink,
    args: &HeadArgs,
    state: &mut State,
    tries: &mut Tries,
) -> Result<()> {
    let pending_for = Duration::from_secs(PENDING_SLOTS * client.spec.seconds_per_slot);
    if let Some((id, payload)) = state.pending.clone() {
        let slot = state.last_slot.unwrap_or_default();
        match sink.put_record(id, payload.to_vec()).await {
            Ok(()) => tries.pending = None,
            Err(e) if tries.pending.get_or_insert_with(Instant::now).elapsed() < pending_for => {
                return Err(e.context(format!(
                    "putting the saved optimistic record of slot {slot} again"
                )));
            }
            Err(e) => {
                // Readers step back over a missing slot (`lc1.mjs`, `head()`); the next
                // slot's record replaces it.
                tracing::error!("head: the optimistic record of slot {slot} is lost: {e:#}");
                tries.pending = None;
            }
        }
        state.pending = None;
        save(&args.state, state)?;
    }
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

    // Down from the head to a block already published, or `BELOW_FINAL` below the
    // finalized one. Further than `MAX_WALK`: caught up from below instead (`catch_up`).
    let floor = finalized.saturating_sub(BELOW_FINAL);
    let base = state.tips.back().copied().filter(|(n, _)| *n >= floor);
    let from = base.map_or(floor, |(n, _)| n);
    if number > from + MAX_WALK {
        return catch_up(
            provider,
            sink,
            args,
            state,
            floor,
            from,
            base.map(|(_, h)| h),
        )
        .await;
    }
    let mut chain = Vec::new();
    let (mut n, mut h) = (number, hash);
    while n > floor && !state.has(&h) {
        if number - n >= 2 * MAX_WALK {
            // The tips from here up are on a branch the head left (a deep reorg, or a
            // catch-up on a branch the execution node later left): the walk passed their
            // numbers with other hashes. Those below stay; the next step goes on from them,
            // and `catch_up` drops at once those of them off the node's chain. Below the
            // floor none is used again, and `REMEMBER` lets them go.
            state.tips.retain(|(m, _)| *m < n);
            save(&args.state, state)?;
            anyhow::bail!(
                "the head {number} does not meet the blocks published below it within \
                 {} blocks: dropping the tip records from block {n} up",
                2 * MAX_WALK
            );
        }
        let Some(t) = tip(provider, n, Some(h)).await? else {
            tracing::debug!(n, %h, "head: the execution node does not have it yet");
            return Ok(());
        };
        h = t.record.header.parent_hash;
        n -= 1;
        chain.push(t);
    }

    // Oldest first: a tip record only after its parent's, and all before the optimistic
    // record that leads to them.
    for t in chain.into_iter().rev() {
        put_tip(sink, state, t).await?;
        // Saved after each block, so a restart does not put again what is published.
        save(&args.state, state)?;
    }
    let p = Publication::new(&client.spec, Kind::Optimistic, s, o.attested.slot, &ssz)?;
    ensure!(
        p.files.is_empty(),
        "an optimistic update too large for one SOC"
    );
    // Saved before it is put: a restart never builds a second record for this slot.
    state.last_slot = Some(s);
    state.pending = Some((p.identifier, p.payload.clone().into()));
    save(&args.state, state)?;
    if let Err(e) = sink.put_record(p.identifier, p.payload).await {
        tries.pending = Some(Instant::now());
        return Err(e.context(format!("putting the optimistic record of slot {s}")));
    }
    state.pending = None;
    save(&args.state, state)?;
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

/// Stores a block's body and receipts, then its tip record, and remembers it.
async fn put_tip(sink: &Sink, state: &mut State, t: Tip) -> Result<()> {
    let mut w = sink.writer(sink.stamp(None).await?);
    w.put(Object::File {
        reference: t.record.body_ref,
        data: t.body,
    })
    .await?;
    w.put(Object::File {
        reference: t.record.receipts_ref,
        data: t.receipts,
    })
    .await?;
    w.finish().await?;
    sink.put_record(tip_id(state.chain_id, &t.hash), t.record.encode()?)
        .await?;
    state.tips.push_back((t.number, t.hash));
    while state.tips.len() > REMEMBER {
        state.tips.pop_front();
    }
    Ok(())
}

/// Tip records for the `MAX_WALK` blocks after `from`, by number, each the child of the one
/// before (of `parent`, the hash of `from`, when known), and no optimistic record: the
/// head is too far above to walk down to them in one step. A later step goes on from the
/// last of them, and the walk down from the head meets them once they are close.
async fn catch_up<P: Provider>(
    provider: &P,
    sink: &Sink,
    args: &HeadArgs,
    state: &mut State,
    floor: u64,
    from: u64,
    mut parent: Option<B256>,
) -> Result<()> {
    for n in from + 1..=from + MAX_WALK {
        let Some(t) = tip(provider, n, None).await? else {
            break;
        };
        if let Some(p) = parent
            && t.record.header.parent_hash != p
        {
            // A reorg under the last tips: drop those the execution node holds another
            // block for, down to the floor, and the next step goes on from the newest
            // left. A number the node does not answer for stops it, dropping nothing more.
            let mut checked = Ok(());
            while let Some(&(m, h)) = state.tips.back()
                && m >= floor
            {
                match provider
                    .get_block_by_number(BlockNumberOrTag::Number(m))
                    .await
                {
                    Ok(Some(b)) if b.header.hash != h => state.tips.pop_back(),
                    Ok(_) => break,
                    Err(e) => {
                        checked = Err(e);
                        break;
                    }
                };
            }
            save(&args.state, state)?;
            checked?;
            match state.tips.back() {
                Some((m, _)) if *m >= floor => anyhow::bail!(
                    "block {n} is not the child of the last tip record: going on from block {m}"
                ),
                _ => anyhow::bail!(
                    "block {n} is not the child of the last tip record: going on from block \
                     {floor}"
                ),
            }
        }
        parent = Some(t.hash);
        put_tip(sink, state, t).await?;
        // Saved after each block, so a restart does not put again what is published.
        save(&args.state, state)?;
    }
    tracing::info!(
        to = state.tips.back().map(|(n, _)| *n),
        "head: catching up below the head"
    );
    Ok(())
}
