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
use tracing::{debug, error, info, warn};

use super::postage::HeadProofs;
use super::record::{Kind, Object, Record, SummariesProof, identifier};
use super::source::{BeaconApi, ChainSpec};
use super::verify::{Finality, NotNewEnough, Verifier};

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
    /// Short-lived: stamped with the rolling batch of the moment (`crate::rolling`), not the
    /// dataset's own. The per-epoch postage records (docs/lc1-postage.md, *Every epoch*).
    pub short: bool,
    /// The record's kind and key.
    pub kind: Kind,
    pub key: u64,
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
            short: false,
            kind,
            key,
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
    /// The last period summaries and bootstrap records were published for (without
    /// summaries, [`Publisher::without_summaries`], the bootstrap record alone).
    pub last_summaries: Option<u64>,
    /// The key of the last postage record published, the first epoch of its interval
    /// (docs/lc1-postage.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_postage: Option<u64>,
    /// The epoch of the last per-epoch postage record ([`Publisher::with_fast_postage`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fast: Option<u64>,
}

/// Period updates fetched in one step at most: a backfill of many periods is published, and
/// saved, a batch at a time.
pub const UPDATES_PER_STEP: u64 = 16;

pub struct Publisher {
    api: BeaconApi,
    verifier: Verifier,
    state: State,
    /// Why the last step published nothing although something held it up.
    stall: Option<String>,
    /// Whether summaries records are published ([`Self::without_summaries`]).
    summaries: bool,
    /// The head proofs postage records are made from, and their interval in epochs
    /// ([`Self::with_postage`]).
    postage: Option<(HeadProofs, u64)>,
    /// The batches the last interval's postage record proves (its fill record's).
    interval_batches: Option<std::sync::Arc<super::list::Snapshot>>,
    /// A short-lived postage record every epoch besides the interval's
    /// ([`Self::with_fast_postage`]).
    fast: bool,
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
            last_postage: None,
            last_fast: None,
        };
        Ok(Publisher {
            api,
            verifier,
            state,
            stall: None,
            summaries: true,
            postage: None,
            interval_batches: None,
            fast: false,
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
            stall: None,
            summaries: true,
            postage: None,
            interval_batches: None,
            fast: false,
        })
    }

    /// Publishes no summaries records: a beacon node without Lodestar's
    /// `historical_summaries` endpoint (Erigon's Caplin, on Gnosis Chain). The bootstrap
    /// record of a period finality newly reaches still goes out, before its finality
    /// records, so that a reader can anchor there (docs/lc1-postage.md).
    pub fn without_summaries(mut self) -> Self {
        self.summaries = false;
        self
    }

    /// Also publishes a postage record every `interval` epochs, from these head proofs
    /// (docs/lc1-postage.md).
    pub fn with_postage(mut self, proofs: HeadProofs, interval: u64) -> Self {
        self.postage = Some((proofs, interval.max(1)));
        self
    }

    /// Also publishes a short-lived postage record for every epoch whose finality update
    /// comes with a proof, keyed by that epoch (docs/lc1-postage.md, *Every epoch*): a
    /// top-up shows once Gnosis Chain finalizes it, not with the next interval's record.
    /// The interval's records stay as they are, on the dataset's own batch.
    pub fn with_fast_postage(mut self) -> Self {
        self.fast = true;
        self
    }

    /// Set when the last [`Self::step`] published nothing and was held up: a period update
    /// or a finality record (with its summaries and bootstrap) that failed in any way, the
    /// beacon node down or its answer unusable. The exceptions, no stall: a finality update
    /// that is served but not new enough ([`NotNewEnough`]: finality stalling, or the source
    /// behind), and a finality record waiting for the epoch's new finality or for the
    /// committee of a new period ([`NotYet`]). The error it logged last.
    pub fn stalled(&self) -> Option<&str> {
        self.stall.as_deref()
    }

    /// The first period whose update is not due yet at the clock slot `now`.
    pub fn due_period(&self, now: u64) -> u64 {
        let spec = self.spec();
        spec.period_of(now.saturating_sub(spec.slots_per_epoch))
    }

    /// The batches the last interval's postage record proves, for its fill record.
    pub fn interval_batches(&self) -> Option<std::sync::Arc<super::list::Snapshot>> {
        self.interval_batches.clone()
    }

    /// Whether period updates due at `now` are still to be published (a backfill).
    pub fn behind(&self, now: u64) -> bool {
        self.state.next_update < self.due_period(now)
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// Puts the publisher back to a [`State`] it had (as [`Self::state`] gave it after a
    /// step): its store and its progress.
    pub fn reset(&mut self, state: State) -> Result<()> {
        let store = alloy::hex::decode(&state.store).context("the saved store is not hex")?;
        let spec = self.spec().clone();
        self.verifier = Verifier::restore(&spec, &store)?;
        self.state = state;
        self.interval_batches = None; // the record it went with is not stored
        Ok(())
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
        let mut failed = None;
        let spec = self.spec().clone();

        // Period updates: due once no signature slot of the period is left, plus an epoch.
        // A backfill goes in batches, so that the follower saves between them.
        let due = self.due_period(now);
        let batch_end = due.min(self.state.next_update + UPDATES_PER_STEP);
        while self.state.next_update < batch_end {
            let p = self.state.next_update;
            match self.update(p).await {
                Ok(publication) => {
                    out.push(publication);
                    self.state.next_update += 1;
                }
                Err(e) => {
                    warn!("lc1: the update of period {p} is not ready: {e:#}");
                    failed = Some(format!("update:{p}: {e:#}"));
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
            match self.finality(e, now).await {
                Ok(mut publications) => {
                    out.append(&mut publications);
                    self.state.last_finality = Some(e);
                }
                // The epoch's new finality is not signed yet, or signed by a committee the
                // store learns from the period update due later: the next step looks again.
                Err(err) if err.is::<NotYet>() => debug!("lc1: finality:{e} waits: {err:#}"),
                Err(err) => {
                    warn!("lc1: no finality record this epoch: {err:#}");
                    if !err.is::<NotNewEnough>() {
                        failed = Some(format!("finality:{e}: {err:#}"));
                    }
                }
            }
        }

        self.state.store = alloy::hex::encode(self.verifier.save());
        self.stall = failed.filter(|_| out.is_empty());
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

    /// The finality record of epoch `e`, preceded by the summaries and bootstrap records
    /// of a period the update's finalized header newly reaches. If those cannot be had,
    /// nothing is returned for `e`, and the store is left as it was: a finality record
    /// never goes out before the summaries of its finalized header's period (docs/lc1.md,
    /// *Publication*).
    async fn finality(&mut self, e: u64, now: u64) -> Result<Vec<Publication>> {
        let saved = self.verifier.save();
        match self.finality_inner(e, now).await {
            Ok((mut out, summaries, update, f)) => {
                if summaries.is_some() {
                    self.state.last_summaries = summaries;
                }
                // A postage record that cannot be made now is no reason to hold back the
                // finality record: a later epoch of its interval tries again.
                match self.postage_of(e, now, &update, &f) {
                    Ok(p) => out.extend(p),
                    Err(err) => warn!("lc1: no postage record this epoch: {err:#}"),
                }
                Ok(out)
            }
            Err(err) => {
                let spec = self.spec().clone();
                self.verifier = Verifier::restore(&spec, &saved)?;
                Err(err)
            }
        }
    }

    /// [`Self::finality`]'s records, and the period whose summaries they hold, if any.
    async fn finality_inner(
        &mut self,
        e: u64,
        now: u64,
    ) -> Result<(Vec<Publication>, Option<u64>, Vec<u8>, Finality)> {
        let update = self.api.finality_update().await?;
        let spec = self.spec().clone();
        // Finality moves only at an epoch transition, so the newest finality a record of `e`
        // can hold is the one of the transition into the clock's epoch, which only an update
        // attested in that epoch carries (about two slots in). One attested in `e` still has
        // the finality of an epoch earlier: it waits for the newer one, and is taken only
        // once the wait is over, for a stall or a source that keeps its update
        // ([`Self::waits`]). Decided on the unverified slot: what is taken is verified.
        let (attested, signed) = self.verifier.finality_slots(&update)?;
        // An update attested before `e` never waits: it is refused below as not new enough,
        // and logged. One attested after the clock (the fetch may pass it) waits only for its
        // period's committee (`committee_due`); otherwise it is refused below.
        let in_window = spec.epoch_of(attested) >= e;
        if in_window && self.waits(attested, now) {
            return Err(anyhow::Error::new(NotYet(format!(
                "the newest finality update is attested at slot {attested}, before the \
                 transition into epoch {}",
                spec.epoch_of(now)
            ))));
        }
        // Signed in the clock's period by its committee, which the store learns only from
        // the period update due later (the first epoch of a period): no record can be
        // verified now, and readers step back over such a record too (step 3 of the
        // reader). Expected, so no stall either.
        if in_window && self.committee_due(signed, now) {
            // In a period's first epoch only, each step until the period update: the record
            // of the period's last epoch may be lost here.
            info!(
                "lc1: finality:{e} waits for update:{} (signed at slot {signed})",
                spec.period_of(signed).saturating_sub(1)
            );
            return Err(anyhow::Error::new(NotYet(format!(
                "the newest finality update is signed at slot {signed}, in period {}, whose \
                 committee the store learns from update:{}",
                spec.period_of(signed),
                spec.period_of(signed).saturating_sub(1)
            ))));
        }
        // An update attested before epoch `e`: the beacon node is behind.
        let f = self.verifier.apply_finality_of(e, now, &update)?;

        let mut out = Vec::new();
        let mut summaries = None;
        let period = spec.period_of(f.finalized.slot);
        // A Gloas state's summaries record is not specified yet (docs/lc1.md): none is
        // written, and a reader would refuse one.
        if !self.summaries {
            if self.state.last_summaries.is_none_or(|last| last < period) {
                out.push(
                    self.bootstrap(f.finalized_root)
                        .await
                        .with_context(|| format!("the bootstrap of period {period}"))?,
                );
                summaries = Some(period);
            }
        } else if !spec.is_gloas(f.finalized.slot)
            && self.state.last_summaries.is_none_or(|last| last < period)
        {
            out = self
                .summaries(period, &update, &f)
                .await
                .with_context(|| format!("the summaries of period {period}"))?;
            summaries = Some(period);
        }

        out.push(Publication::new(
            &spec,
            Kind::Finality,
            e,
            f.attested_slot,
            &update,
        )?);
        info!(
            "lc1: finality {e}, finalized slot {} attested at {}",
            f.finalized.slot, f.attested_slot
        );
        Ok((out, summaries, update, f))
    }

    /// Whether the finality record due at the clock slot `now` waits for a newer update
    /// than one attested at `attested` ([`finality_waits`]). Not when the store does not
    /// know the committee that signs in the clock's slot (the first epoch of a period,
    /// before `update:<P − 1>` is due): the newer update could not be verified, so the one
    /// there is goes out, or waits for its committee as [`Self::committee_due`] says.
    fn waits(&self, attested: u64, now: u64) -> bool {
        finality_waits(self.spec(), attested, now) && self.verifier.knows_committee_of(now)
    }

    /// Whether an update signed at `signed` is one the store cannot verify yet as expected:
    /// signed in the clock's period (a slot after the clock too, which the fetch may pass),
    /// by a committee the store does not know while it knows the one of the period before
    /// (`update:<P − 1>`, which names it, is due an epoch into `P`). Any other unknown
    /// committee is no wait: the update is refused, and the step stalls.
    fn committee_due(&self, signed: u64, now: u64) -> bool {
        let spec = self.spec();
        let period = spec.period_of(now);
        let first = period * spec.slots_per_period();
        spec.period_of(signed) == period
            && !self.verifier.knows_committee_of(signed)
            && first
                .checked_sub(1)
                .is_some_and(|last| self.verifier.knows_committee_of(last))
    }

    /// The bootstrap record of the finalized block `block`, under its period.
    async fn bootstrap(&mut self, block: B256) -> Result<Publication> {
        let bootstrap = self.api.bootstrap(&block).await?;
        let slot = self.verifier.check_bootstrap(&block, &bootstrap)?;
        let spec = self.spec();
        let period = spec.period_of(slot);
        info!("lc1: bootstrap {period}, block {block}");
        Publication::new(spec, Kind::Bootstrap, period, slot, &bootstrap)
    }

    /// The postage record of the interval of epoch `e`, if one is due, and with
    /// [`Self::with_fast_postage`] the short-lived one of `e` itself, if the proof of the
    /// block the epoch's finality update finalizes is at hand. A proof that is not there is
    /// no failure: a later epoch of the interval names another block (docs/lc1-postage.md).
    fn postage_of(
        &mut self,
        e: u64,
        now: u64,
        update: &[u8],
        f: &Finality,
    ) -> Result<Vec<Publication>> {
        let Some((proofs, interval)) = &self.postage else {
            return Ok(Vec::new());
        };
        let spec = self.spec().clone();
        let (h, interval_due, fast_due) = postage_due(
            e,
            *interval,
            self.fast,
            self.state.last_postage,
            self.state.last_fast,
        );
        if !interval_due && !fast_due {
            return Ok(Vec::new());
        }
        let block = f.finalized_execution.1;
        let Some(head) = proofs.get(&block) else {
            // Nothing will be kept any more: a failure of the run, not a late proof.
            anyhow::ensure!(
                proofs.running(),
                "the head proof task stopped: no postage record can be made"
            );
            warn!(
                "lc1: no postage record yet for epoch {e} (interval {h}): no proof of \
                 finalized block {block} at hand (kept: {:?})",
                proofs.range()
            );
            return Ok(Vec::new());
        };
        let object = head.object(proofs.contract, update)?;
        let batches = head.batches.proven.clone();
        let encoded = object.encode()?;
        let mut out = Vec::new();
        // Each checked as a reader will: against the store, for its key and this clock.
        for (key, short) in [(h, false), (e, true)] {
            if (short && !fast_due) || (!short && !interval_due) {
                continue;
            }
            let (_, proven) = self
                .verifier
                .check_postage(key, now, &object)
                .with_context(|| format!("the postage record of epoch {key}"))?;
            let funding = ethswarm_verify::lc1::postage::stamp::funding(&proven, &batches)?;
            info!(
                "lc1: postage {key}{}, block {} ({} batches, price {})",
                if short {
                    " (this epoch's, short-lived)"
                } else {
                    ""
                },
                proven.block_number,
                funding.batches.len(),
                funding.last_price
            );
            let mut record =
                Publication::new(&spec, Kind::Postage, key, f.attested_slot, &encoded)?;
            record.short = short;
            out.push(record);
            // The interval's batch list, under its key: what this record proves, as the
            // operator named it (docs/lc1-postage.md, *Batch lists*). Written ahead with
            // it, so once, like it.
            if !short && let Some(list) = &head.batches.listed {
                out.push(Publication::new(
                    &spec,
                    Kind::Batches,
                    key,
                    f.attested_slot,
                    &list.encode()?,
                )?);
            }
        }
        // Only once the records exist: a failure leaves them to a later epoch.
        if interval_due {
            self.state.last_postage = Some(h);
            self.interval_batches = Some(head.batches.clone());
        }
        if fast_due {
            self.state.last_fast = Some(e);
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
        let proven = self
            .verifier
            .check_summaries(period, &proof)?
            .finalized_root;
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

/// A finality record waits for an update attested in the clock's epoch at most this part of
/// an epoch (a half: 16 slots, 3.2 minutes, on mainnet). Such an update normally comes
/// about two slots in, a slot later for each missed proposal at the epoch's start; one that
/// has not come by then is a finality stall, or a source that replaces its update only when
/// finality moves (docs/lc1.md, open point 4), and the record takes the update there is.
const FINALITY_WAIT_DIVISOR: u64 = 2;

/// Whether the finality record due at the clock slot `now` waits for a newer update than
/// one attested at `attested`: one from before the clock's epoch, while the wait lasts.
fn finality_waits(spec: &ChainSpec, attested: u64, now: u64) -> bool {
    let epoch = spec.epoch_of(now);
    spec.epoch_of(attested) < epoch
        && now - epoch * spec.slots_per_epoch < spec.slots_per_epoch / FINALITY_WAIT_DIVISOR
}

/// The finality record of the last finished epoch waits: for an update attested in the
/// clock's epoch ([`finality_waits`]), or one signed by a committee the store knows. No
/// failure, and no stall.
#[derive(Debug)]
struct NotYet(String);

impl std::fmt::Display for NotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotYet {}

/// The postage records due at epoch `e`: the interval's key (its first epoch), whether its
/// record is due, and whether `e`'s own short-lived one is (with `fast`, unless the
/// interval's record has that key). Keys never collide: a short-lived record's key is never
/// a multiple of the interval, and each kind's key only grows. An interval's key at or below
/// the last short-lived one is not written: it may be one, under the interval of an earlier
/// run (`--lc1-postage-interval` is not kept in the state), and records are write-once.
fn postage_due(
    e: u64,
    interval: u64,
    fast: bool,
    last_postage: Option<u64>,
    last_fast: Option<u64>,
) -> (u64, bool, bool) {
    let h = e / interval * interval;
    let interval_due =
        last_postage.is_none_or(|last| last < h) && last_fast.is_none_or(|last| last < h);
    let fast_due = fast && e != h && last_fast.is_none_or(|last| last < e);
    (h, interval_due, fast_due)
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
    fn postage_records_every_epoch_beside_the_intervals() {
        // Hourly only: the interval's first epoch with a proof, once.
        assert_eq!(postage_due(90, 45, false, None, None), (90, true, false));
        assert_eq!(
            postage_due(91, 45, false, Some(90), None),
            (90, false, false)
        );
        // A late proof: the interval's record comes at a later epoch, under its first.
        assert_eq!(
            postage_due(93, 45, false, Some(45), None),
            (90, true, false)
        );
        // Every epoch: the interval's at its first epoch, each later one its own.
        assert_eq!(
            postage_due(90, 45, true, Some(45), Some(89)),
            (90, true, false)
        );
        assert_eq!(
            postage_due(91, 45, true, Some(90), Some(89)),
            (90, false, true)
        );
        // Both at once when the interval's first epoch had no proof.
        assert_eq!(
            postage_due(92, 45, true, Some(45), Some(89)),
            (90, true, true)
        );
        // An epoch done already is not written again (write-once).
        assert_eq!(
            postage_due(91, 45, true, Some(90), Some(91)),
            (90, false, false)
        );
        // Interval 1: every record is the interval's; none short-lived.
        assert_eq!(postage_due(91, 1, true, Some(90), None), (91, true, false));
        // Restarted with interval 10 after epochs 91 to 100 went out as short-lived records
        // under interval 45: key 100 is not written again; key 110 is.
        assert_eq!(
            postage_due(101, 10, true, Some(90), Some(100)),
            (100, false, true)
        );
        assert_eq!(
            postage_due(110, 10, true, Some(90), Some(109)),
            (110, true, false)
        );
    }

    #[test]
    fn state_round_trips_through_json() {
        let state = State {
            store: "00ff".into(),
            next_update: 1927,
            last_finality: Some(493_400),
            last_summaries: None,
            last_postage: Some(12),
            last_fast: Some(13),
        };
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<State>(&json).unwrap(), state);
    }

    fn testdata(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/testdata/lc1/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// What the fake beacon node serves: mainnet, measured 2026-12-03.
    struct Node {
        updates: Vec<Vec<u8>>,
        proof: SummariesProof,
        /// How the summaries route answers: `DOWN` (503), `UP`, or `BROKEN` (JSON without
        /// the fields).
        summaries: std::sync::atomic::AtomicU8,
    }

    const DOWN: u8 = 0;
    const UP: u8 = 1;
    const BROKEN: u8 = 2;

    /// A beacon node (with Lodestar's summaries endpoint) serving the fixtures: the
    /// bootstraps of period 1,925's anchor and of 1,927's summaries block, the updates of
    /// 1,925 and 1,926, and the finality update of the summaries fixture as the newest.
    async fn serve(node: std::sync::Arc<Node>) -> BeaconApi {
        use axum::extract::{Path, Query, State};
        use axum::http::{StatusCode, header};
        use axum::response::{IntoResponse, Response};
        use std::sync::atomic::Ordering;

        type Shared = State<std::sync::Arc<Node>>;
        fn ssz(body: Vec<u8>) -> Response {
            ([(header::CONTENT_TYPE, "application/octet-stream")], body).into_response()
        }
        async fn bootstrap(Path(root): Path<String>) -> Response {
            match &root[..10] {
                "0x3a714899" => ssz(testdata("bootstrap-mainnet-0x3a714899.ssz")),
                "0x5e82a5a6" => ssz(testdata("bootstrap-mainnet-0x5e82a5a6.ssz")),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        async fn updates(
            State(node): Shared,
            Query(q): Query<std::collections::HashMap<String, u64>>,
        ) -> Response {
            let i = q["start_period"].wrapping_sub(1925) as usize;
            let Some(update) = node.updates.get(i) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut body = ((update.len() + 4) as u64).to_le_bytes().to_vec();
            body.extend_from_slice(&[0; 4]);
            body.extend_from_slice(update);
            ssz(body)
        }
        async fn finality(State(node): Shared) -> Response {
            ssz(node.proof.finality_update.clone())
        }
        async fn summaries(State(node): Shared) -> Response {
            match node.summaries.load(Ordering::SeqCst) {
                DOWN => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                BROKEN => {
                    return axum::Json(serde_json::json!({ "data": { "slot": "15788992" } }))
                        .into_response();
                }
                _ => {}
            }
            let entries: Vec<_> = node
                .proof
                .summaries
                .iter()
                .map(|(b, s)| {
                    serde_json::json!({
                        "block_summary_root": b.to_string(),
                        "state_summary_root": s.to_string(),
                    })
                })
                .collect();
            let branch: Vec<_> = node.proof.branch.iter().map(B256::to_string).collect();
            axum::Json(serde_json::json!({ "data": {
                "slot": "15788992",
                "historical_summaries": entries,
                "proof": branch,
            }}))
            .into_response()
        }
        let lc = "/eth/v1/beacon/light_client";
        let app = axum::Router::new()
            .route(
                &format!("{lc}/bootstrap/{{root}}"),
                axum::routing::get(bootstrap),
            )
            .route(&format!("{lc}/updates"), axum::routing::get(updates))
            .route(
                &format!("{lc}/finality_update"),
                axum::routing::get(finality),
            )
            .route(
                "/eth/v1/lodestar/states/{id}/historical_summaries",
                axum::routing::get(summaries),
            )
            .with_state(node);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        BeaconApi::new(&url).unwrap()
    }

    fn labels(out: &[Publication]) -> Vec<&str> {
        out.iter().map(|p| p.label.as_str()).collect()
    }

    /// One publisher run over the fixtures: the backfill, a finality record that waits
    /// for its summaries, the order of what is returned, and a resume.
    #[tokio::test]
    async fn steps_through_the_fixtures() {
        use std::sync::atomic::Ordering;

        let spec = spec();
        let proof = SummariesProof::decode(&testdata("summaries-mainnet-15788992.bin")).unwrap();
        let fin = &proof.finality_update;
        let header_at = u32::from_le_bytes(fin[..4].try_into().unwrap()) as usize;
        let attested = u64::from_le_bytes(fin[header_at..header_at + 8].try_into().unwrap());
        let e = spec.epoch_of(attested);
        let node = std::sync::Arc::new(Node {
            updates: crate::lc1::source::split_updates(&testdata("updates-mainnet-1925-1926.bin"))
                .unwrap(),
            proof: proof.clone(),
            summaries: DOWN.into(),
        });
        let root: B256 = "0x3a7148994e64106d40403b4639a49f6a8f1da5cec1b26051ec38459c73666839"
            .parse()
            .unwrap();
        let mut p = Publisher::start(serve(node.clone()).await, &spec, root)
            .await
            .unwrap();
        assert_eq!(p.state().next_update, 1925);

        // Epoch `e` is over, and the newest finality update is attested in `e`: the
        // backfill goes out, the finality record of `e` waits for an update attested in
        // `e + 1`, which carries the finality of the transition into it (a wait, no stall).
        let out = p.step((e + 1) * spec.slots_per_epoch + 1).await.unwrap();
        assert_eq!(labels(&out), ["update:1925", "update:1926"]);
        assert_eq!(p.state().next_update, 1927);
        assert_eq!(p.state().last_finality, None);
        assert_eq!(p.state().last_summaries, None);
        // The finality update reached no record, so not the saved store either.
        let saved =
            Verifier::restore(&spec, &alloy::hex::decode(&p.state().store).unwrap()).unwrap();
        assert_eq!(saved.period(), 1926);
        // Records went out: no stall. Nothing else due while it waits: no stall either.
        assert_eq!(p.stalled(), None);
        assert!(
            p.step((e + 1) * spec.slots_per_epoch + 2)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(p.stalled(), None);

        // Half an epoch in, none has come (a stall, or a source that keeps its update): the
        // record takes this one, and waits with its summaries. The summaries source is
        // down, nothing else due: a stall. Up, but its answer unusable: a stall too.
        let now = (e + 1) * spec.slots_per_epoch + spec.slots_per_epoch / 2;
        assert!(p.step(now).await.unwrap().is_empty());
        assert!(
            p.stalled().is_some_and(|why| why.contains("503")),
            "{:?}",
            p.stalled()
        );
        node.summaries.store(BROKEN, Ordering::SeqCst);
        assert!(p.step(now).await.unwrap().is_empty());
        assert!(
            p.stalled()
                .is_some_and(|why| why.contains("historical_summaries missing")),
            "{:?}",
            p.stalled()
        );
        assert_eq!(p.state().last_finality, None);

        // Back up: summaries and bootstrap first, then the finality record.
        node.summaries.store(UP, Ordering::SeqCst);
        let out = p.step(now + 1).await.unwrap();
        let finality = format!("finality:{e}");
        assert_eq!(
            labels(&out),
            ["summaries:1927", "bootstrap:1927", finality.as_str()]
        );
        assert_eq!(p.state().last_finality, Some(e));
        assert_eq!(p.state().last_summaries, Some(1927));
        // The summaries record is a file, its finality record inline.
        assert_eq!(out[0].files.len(), 1);
        assert!(out[2].files.is_empty());

        // Resumed from its state: nothing more for epoch `e`, and the same update is no
        // record of epoch `e + 1` (attested before it: the node is behind).
        let mut p = Publisher::resume(serve(node).await, &spec, p.state().clone()).unwrap();
        assert!(p.step(now + 2).await.unwrap().is_empty());
        assert!(p.step(now + spec.slots_per_epoch).await.unwrap().is_empty());
        assert_eq!(p.state().last_finality, Some(e));
        // Not new enough is the source behind or finality stalling: no stall.
        assert_eq!(p.stalled(), None);
    }

    /// An update attested in the clock's epoch carries the finality of the transition into
    /// it: the record of the epoch before goes out at once, with no wait.
    #[tokio::test]
    async fn the_new_finality_goes_out_at_once() {
        let spec = spec();
        let proof = SummariesProof::decode(&testdata("summaries-mainnet-15788992.bin")).unwrap();
        let fin = proof.finality_update.clone();
        let node = std::sync::Arc::new(Node {
            updates: crate::lc1::source::split_updates(&testdata("updates-mainnet-1925-1926.bin"))
                .unwrap(),
            proof: proof.clone(),
            summaries: UP.into(),
        });
        let root: B256 = "0x3a7148994e64106d40403b4639a49f6a8f1da5cec1b26051ec38459c73666839"
            .parse()
            .unwrap();
        let mut p = Publisher::start(serve(node).await, &spec, root)
            .await
            .unwrap();
        // The clock at the update's signature slot, in its attested epoch: no wait.
        let (attested, signed) = p.verifier.finality_slots(&fin).unwrap();
        assert_eq!(spec.epoch_of(signed), spec.epoch_of(attested));
        let e = spec.epoch_of(attested) - 1;
        let out = p.step(signed).await.unwrap();
        let finality = format!("finality:{e}");
        assert_eq!(
            labels(&out),
            [
                "update:1925",
                "update:1926",
                "summaries:1927",
                "bootstrap:1927",
                finality.as_str()
            ]
        );
        assert_eq!(p.state().last_finality, Some(e));
    }

    /// No wait in the first epoch of a period while the store does not know its
    /// committee: the update the wait is for could not be verified.
    #[tokio::test]
    async fn no_wait_for_a_committee_the_store_does_not_know() {
        let spec = spec();
        let proof = SummariesProof::decode(&testdata("summaries-mainnet-15788992.bin")).unwrap();
        let node = std::sync::Arc::new(Node {
            updates: Vec::new(),
            proof,
            summaries: UP.into(),
        });
        let root: B256 = "0x3a7148994e64106d40403b4639a49f6a8f1da5cec1b26051ec38459c73666839"
            .parse()
            .unwrap();
        // From the bootstrap of period 1,925: its committee, not the next one.
        let p = Publisher::start(serve(node).await, &spec, root)
            .await
            .unwrap();
        let slots_per_period = spec.slots_per_period();
        let second_epoch = 1925 * slots_per_period + spec.slots_per_epoch;
        assert!(p.waits(second_epoch - 1, second_epoch + 1));
        let next_period = 1926 * slots_per_period;
        assert!(!p.waits(next_period - 1, next_period + 1));
    }

    /// An update signed in a period whose committee the store will learn from the period
    /// update due later is no record yet, and no stall; one signed by a committee the store
    /// cannot get that way is refused.
    #[tokio::test]
    async fn an_update_of_the_next_committee_waits_for_its_period_update() {
        let spec = spec();
        let proof = SummariesProof::decode(&testdata("summaries-mainnet-15788992.bin")).unwrap();
        let fin = proof.finality_update.clone();
        let node = std::sync::Arc::new(Node {
            updates: crate::lc1::source::split_updates(&testdata("updates-mainnet-1925-1926.bin"))
                .unwrap(),
            proof,
            summaries: UP.into(),
        });
        let root: B256 = "0x3a7148994e64106d40403b4639a49f6a8f1da5cec1b26051ec38459c73666839"
            .parse()
            .unwrap();
        // Committee 1,925 alone: 1,927's is two periods away, refused.
        let mut p = Publisher::start(serve(node).await, &spec, root)
            .await
            .unwrap();
        let (attested, signed) = p.verifier.finality_slots(&fin).unwrap();
        assert_eq!(spec.period_of(signed), 1927);
        let e = spec.epoch_of(attested) - 1;
        let err = p.finality(e, signed).await.unwrap_err();
        assert!(!err.is::<NotYet>(), "{err:#}");
        // With update:1925 (committee 1,926) and the update of 1,926 still to come, the
        // update signed by 1,927 waits for it.
        p.update(1925).await.unwrap();
        let err = p.finality(e, signed).await.unwrap_err();
        assert!(err.is::<NotYet>(), "{err:#}");
        assert!(format!("{err:#}").contains("update:1926"), "{err:#}");
        // Applied, it goes out.
        p.update(1926).await.unwrap();
        let out = p.finality(e, signed).await.unwrap();
        assert!(labels(&out).contains(&format!("finality:{e}").as_str()));
    }

    #[test]
    fn finality_waits_half_an_epoch_for_the_new_finality() {
        let spec = spec();
        let start = 100 * spec.slots_per_epoch;
        // Attested before the clock's epoch: it waits 16 slots, then takes it.
        assert!(finality_waits(&spec, start - 1, start));
        assert!(finality_waits(&spec, start - 1, start + 15));
        assert!(!finality_waits(&spec, start - 1, start + 16));
        assert!(!finality_waits(&spec, start - 40, start + 31));
        // Attested in the clock's epoch: no wait.
        assert!(!finality_waits(&spec, start, start));
        assert!(!finality_waits(&spec, start + 1, start + 2));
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
        // In the first slots of an epoch (or of a period, or during a finality stall, which
        // is no stall of the step) the finality record may wait.
        let mut out = out;
        if !out.iter().any(|o| o.label.starts_with("finality:")) {
            assert_eq!(p.stalled(), None, "no finality record, and a stall");
            let later = now / spec.slots_per_epoch * spec.slots_per_epoch
                + spec.slots_per_epoch / FINALITY_WAIT_DIVISOR;
            if now >= later {
                // Not the half-epoch wait: a period's committee, or the source behind.
                println!("no finality record at slot {now}: it waits (see the log)");
                return;
            }
            // Past the half-epoch wait, the record takes the update there is.
            println!("no finality record at slot {now}: it waits; again at slot {later}");
            out.extend(p.step(later).await.unwrap());
        }
        assert!(out.iter().any(|o| o.label.starts_with("summaries:")));
    }
}
