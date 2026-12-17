//! `ethswarm lc1-backfill`: period updates before a publisher's anchor
//! ([docs/lc1.md](../../docs/lc1.md), *Backfill before the anchor*).
//!
//! A publisher writes `update:<p>` from its anchor's period on. This command writes the
//! periods before it, from a staging directory of updates (filled from a beacon node, 16
//! periods per request), and only once they verify as one chain: from the bootstrap of a
//! trusted `--anchor` block, through every period's update, to the committee of the
//! publisher's own trusted block (`--trust`), whose period and every one after it are left
//! alone. It is a dry run unless `--upload` is given, and idempotent: a record already
//! under the key is skipped when it is byte-identical, and stops the run before anything is
//! written when it is not (records are write-once).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use alloy::primitives::{Address, B256};
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, TryStreamExt};

use super::publish::Publication;
use super::record::Kind;
use super::source::{BeaconApi, ChainSpec};
use super::verify::{Verifier, update_slots};
use crate::sink::{Object, Sink};
use crate::swarm::bee::Bee;
use crate::swarm::soc::{self, soc_address};

/// Periods asked for in one `light_client/updates` request.
const FETCH_BATCH: u64 = 16;
/// Pause between two requests to the beacon node.
const FETCH_PAUSE: Duration = Duration::from_secs(1);
/// Records looked up on the Bee node at a time.
const LOOKUPS: usize = 8;

/// A block a chain of updates starts from or must reach: its period and root.
pub type Anchor = (u64, B256);

/// What to write: the updates of `from..=to`, verified from `anchor` to `trust`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub anchor: Anchor,
    pub trust: Anchor,
    pub from: u64,
    pub to: u64,
}

impl Plan {
    /// `from` defaults to the anchor's period, `to` to the period before the trusted block's.
    /// Nothing at or after the trusted block's period is written: that is the publisher's.
    pub fn new(anchor: Anchor, trust: Anchor, from: Option<u64>, to: Option<u64>) -> Result<Self> {
        ensure!(
            anchor.0 < trust.0,
            "the anchor's period {} is not before the trusted block's {}",
            anchor.0,
            trust.0
        );
        let from = from.unwrap_or(anchor.0);
        let to = to.unwrap_or(trust.0 - 1);
        ensure!(
            from >= anchor.0,
            "--from {from} is before the anchor's period {}: an update is verified from the \
             anchor on",
            anchor.0
        );
        ensure!(
            to < trust.0,
            "--to {to} is at or after the trusted block's period {}, whose records are the \
             publisher's",
            trust.0
        );
        ensure!(from <= to, "--from {from} is after --to {to}");
        Ok(Plan {
            anchor,
            trust,
            from,
            to,
        })
    }
}

/// The staging directory: `updates/<period>.ssz` (one `LightClientUpdate` each) and
/// `bootstrap/<root>.ssz`. Files are written whole (a temporary file renamed), so a stopped
/// fetch leaves none half written, and a file once there is never fetched again.
pub struct Stage {
    dir: PathBuf,
}

impl Stage {
    pub fn new(dir: &Path) -> Self {
        Stage {
            dir: dir.to_path_buf(),
        }
    }

    fn update_path(&self, period: u64) -> PathBuf {
        self.dir.join("updates").join(format!("{period}.ssz"))
    }

    fn bootstrap_path(&self, root: &B256) -> PathBuf {
        self.dir.join("bootstrap").join(format!("{root}.ssz"))
    }

    /// The ledger of records this command uploaded from the directory: each record's
    /// payload, saved before its upload starts.
    fn written_path(&self, label: &str) -> PathBuf {
        self.dir.join("written").join(label.replace(':', "-"))
    }

    /// Takes the staging directory for this run (a fetch or an upload): one run at a time,
    /// so that no two write the same file. Held until the returned file is dropped; a run
    /// that stopped holds nothing. A lock on a local file system: a network one may not
    /// enforce it between hosts. A dry run takes none and may see an upload's progress.
    pub fn lock(&self) -> Result<std::fs::File> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let path = self.dir.join("lc1-backfill.lock");
        let f =
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        match f.try_lock() {
            Ok(()) => {
                // No other run writes now: what a stopped one left half written goes.
                for sub in ["updates", "bootstrap", "written"] {
                    let dir = self.dir.join(sub);
                    let entries = match std::fs::read_dir(&dir) {
                        Ok(entries) => entries,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(e) => {
                            return Err(e).with_context(|| format!("reading {}", dir.display()));
                        }
                    };
                    for e in entries {
                        let path = e
                            .with_context(|| format!("reading {}", dir.display()))?
                            .path();
                        // The names [`Stage::write`] gives its temporary files.
                        if path.extension().is_some_and(|x| x == "tmp") {
                            std::fs::remove_file(&path)
                                .with_context(|| format!("removing {}", path.display()))?;
                        }
                    }
                }
                Ok(f)
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!("another lc1-backfill holds {}", path.display())
            }
            Err(std::fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("locking {}", path.display()))
            }
        }
    }

    /// The payload saved for `label` by an earlier upload, if any.
    fn written(&self, label: &str) -> Result<Option<Vec<u8>>> {
        match std::fs::read(self.written_path(label)) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading the ledger entry of {label}")),
        }
    }

    fn read(path: &Path) -> Result<Vec<u8>> {
        std::fs::read(path)
            .with_context(|| format!("{} is not staged (fetch it with --beacon)", path.display()))
    }

    pub fn update(&self, period: u64) -> Result<Vec<u8>> {
        Self::read(&self.update_path(period))
    }

    pub fn bootstrap(&self, root: &B256) -> Result<Vec<u8>> {
        Self::read(&self.bootstrap_path(root))
    }

    fn write(path: &Path, data: &[u8]) -> Result<()> {
        let parent = path
            .parent()
            .context("a staging path without a directory")?;
        std::fs::create_dir_all(parent)?;
        // One run at a time holds the directory, and removes what a stopped run left
        // ([`Stage::lock`]).
        let tmp = path.with_extension("tmp");
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(data)?;
            // On disk before it is in place: a ledger entry is the record of an upload.
            f.sync_all()?;
            std::fs::rename(&tmp, path)?;
            // The rename on disk too (a directory opens as a file on Unix only).
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            Ok(())
        };
        write().with_context(|| format!("writing {}", path.display()))
    }

    /// Fetches what is missing for `plan` from `api`: the two bootstraps, and the updates of
    /// every period from the anchor's to the one before the trusted block's. The source is
    /// not trusted: [`verify`] checks everything. Returns how many files were fetched.
    pub async fn fill(&self, spec: &ChainSpec, api: &BeaconApi, plan: &Plan) -> Result<usize> {
        let mut fetched = 0;
        for root in [plan.anchor.1, plan.trust.1] {
            let path = self.bootstrap_path(&root);
            if !path.exists() {
                let b = api.bootstrap(&root).await?;
                Self::write(&path, &b)?;
                fetched += 1;
                tokio::time::sleep(FETCH_PAUSE).await;
            }
        }
        let mut p = plan.anchor.0;
        while p < plan.trust.0 {
            if self.update_path(p).exists() {
                p += 1;
                continue;
            }
            // The missing run from p, at most a batch long.
            let mut n = 1;
            while n < FETCH_BATCH && p + n < plan.trust.0 && !self.update_path(p + n).exists() {
                n += 1;
            }
            let updates = api
                .updates(p, n)
                .await
                .with_context(|| format!("fetching the updates of periods {p} to {}", p + n - 1))?;
            // Each must be attested and signed in the period of its place in the answer: a
            // node without an update for a period may serve the next one there, or fewer
            // (`asked_for`). Those before the first that is not are staged; that one stops
            // the fetch, naming its period.
            let good = in_place(spec, p, &updates);
            for (i, u) in updates.iter().take(good).enumerate() {
                Self::write(&self.update_path(p + i as u64), u)?;
            }
            fetched += good;
            if good < n as usize {
                let period = p + good as u64;
                let problem = match updates.get(good).map(|u| update_slots(spec, u)) {
                    None => format!("the node served no update of period {period}"),
                    Some(Ok((a, s))) if spec.period_of(a) == period => format!(
                        "the update of period {period} is signed in period {}, which lc1's \
                         verifier refuses",
                        spec.period_of(s)
                    ),
                    Some(Ok((a, _))) => format!(
                        "the node served an update of period {} in period {period}'s place",
                        spec.period_of(a)
                    ),
                    Some(Err(e)) => format!("the update served for period {period}: {e:#}"),
                };
                let staged = if good == 0 {
                    "none staged from this answer".to_string()
                } else {
                    format!("periods {p} to {} staged", period - 1)
                };
                bail!("{problem}; {staged}");
            }
            tracing::info!(
                "lc1-backfill: fetched the updates of periods {p} to {}",
                p + n - 1
            );
            p += n;
            tokio::time::sleep(FETCH_PAUSE).await;
        }
        Ok(fetched)
    }
}

/// How many of `updates`, served from period `first` on, are attested and signed in the
/// period of their place.
fn in_place(spec: &ChainSpec, first: u64, updates: &[Vec<u8>]) -> usize {
    updates
        .iter()
        .enumerate()
        .take_while(|(i, u)| {
            let period = first + *i as u64;
            update_slots(spec, u)
                .is_ok_and(|(a, s)| spec.period_of(a) == period && spec.period_of(s) == period)
        })
        .count()
}

/// Verifies the staged chain for `plan` and returns the records of `from..=to`, in order.
///
/// From the bootstrap of the anchor block, the update of every period up to the one before
/// the trusted block's is applied (each signed by two thirds of the committee the store
/// holds, its branches checked, the next committee learned), and the committee reached
/// must be the trusted block's. All of it, before anything is returned: a break anywhere
/// returns nothing.
pub fn verify(spec: &ChainSpec, stage: &Stage, plan: &Plan) -> Result<Vec<Publication>> {
    let mut v = Verifier::from_bootstrap(spec, &plan.anchor.1, &stage.bootstrap(&plan.anchor.1)?)
        .with_context(|| format!("the bootstrap of the anchor {}", plan.anchor.1))?;
    ensure!(
        v.period() == plan.anchor.0,
        "the anchor {} is in period {}, not {}",
        plan.anchor.1,
        v.period(),
        plan.anchor.0
    );
    let mut out = Vec::new();
    for p in plan.anchor.0..plan.trust.0 {
        let ssz = stage.update(p)?;
        let slot = v.apply_update(p, &ssz).with_context(|| {
            format!(
                "the update of period {p} ({}; a file fetched from a node that served it \
                 wrong is fetched again once deleted)",
                stage.update_path(p).display()
            )
        })?;
        if (plan.from..=plan.to).contains(&p) {
            out.push(Publication::new(spec, Kind::Update, p, slot, &ssz)?);
        }
    }
    let reached = v
        .check_committee(&plan.trust.1, &stage.bootstrap(&plan.trust.1)?)
        .with_context(|| format!("the trusted block {}", plan.trust.1))?;
    ensure!(
        reached == plan.trust.0,
        "the trusted block {} is in period {reached}, not {}",
        plan.trust.1,
        plan.trust.0
    );
    Ok(out)
}

/// Whether a record is already under the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// Not there (or not reachable from the node, which Bee does not tell apart).
    Missing,
    /// There, byte-identical.
    Same,
    /// There, with another payload: a second version must never be written.
    Different,
}

async fn presence(bee: &Bee, owner: &Address, p: &Publication) -> Result<Presence> {
    let address = soc_address(&p.identifier, owner);
    let Some(raw) = bee
        .get_chunk_if_any(&address)
        .await
        .with_context(|| format!("looking for lc1 {}", p.label))?
    else {
        return Ok(Presence::Missing);
    };
    let payload = soc::verify(&raw, &address, owner)
        .with_context(|| format!("lc1 {} on the node", p.label))?;
    Ok(if payload == p.payload {
        Presence::Same
    } else {
        Presence::Different
    })
}

/// Every chunk address a record stores: its file's chunks and its SOC.
fn addresses(owner: &Address, p: &Publication) -> Result<Vec<B256>> {
    let mut out = Vec::new();
    for (_, data) in &p.files {
        ethswarm_verify::file::file_tree(data, &mut |address, _, _| {
            out.push(address);
            Ok(())
        })?;
    }
    out.push(soc_address(&p.identifier, owner));
    Ok(out)
}

/// A record in the range that is there but was not written from this staging directory
/// means another writer owns part of the range: the publisher, when `--trust` is a block
/// after its own anchor. The node may not reach such a record next time, and the run would
/// then write a second version of it. So an upload refuses, unless the operator checked
/// and says so (`--adopt-present`).
fn refuse_foreign(foreign: &[String], adopt_present: bool) -> Result<()> {
    ensure!(
        foreign.is_empty() || adopt_present,
        "{} record(s) in the range are there but were not written from this staging \
         directory ({}): another writer has them. Is --trust the publisher's own anchor (its \
         writer's --lc1-anchor)? Its records from that period on are the publisher's. Once \
         checked, --adopt-present takes them as written from here; nothing was uploaded",
        foreign.len(),
        foreign.join(", ")
    );
    Ok(())
}

/// What a run found and did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub records: usize,
    /// Chunks of the records not there yet (files and SOCs).
    pub chunks_to_write: usize,
    pub present: usize,
    /// Of those, the ones this staging directory's ledger does not hold: written by
    /// another writer (the publisher, when `--trust` is past its anchor) or a lost stage.
    pub foreign: Vec<String>,
    pub written: usize,
    /// The fullest bucket of the batch after the records the first lookup did not find, and
    /// its capacity: an upper bound when the second lookup finds some of them.
    pub fullest_bucket: Option<(u64, u64)>,
}

/// Where a run writes: nowhere (a dry run), or a sink on a Bee node.
pub enum Target<'a> {
    DryRun {
        batch: Option<B256>,
    },
    /// `sink` stamps with `batch`, opened through `Stamps::open`, which refuses a batch
    /// that is unknown or mutable: [`write`] does not check it again.
    Upload {
        sink: &'a Sink,
        batch: B256,
        /// Records in the range already there that this directory's ledger does not hold
        /// are taken as written from here (`--adopt-present`), instead of refusing the run.
        adopt_present: bool,
    },
}

/// Looks up each record on `bee` and, for an upload, writes those not there: the file
/// first, then the record. Any record there with another payload stops the run before
/// anything is written. Before writing, the batch's buckets must hold every new chunk.
pub async fn write(
    bee: &Bee,
    stage: &Stage,
    owner: &Address,
    publications: &[Publication],
    target: Target<'_>,
    max_fill: f64,
) -> Result<Summary> {
    let mut summary = Summary {
        records: publications.len(),
        ..Summary::default()
    };
    let mut missing = Vec::new();
    let mut different = Vec::new();
    // What an earlier upload from this directory wrote is what must be there: a stage
    // fetched again since, from a node that served another best update, is refused even
    // where the node cannot see the record it wrote.
    for p in publications {
        if let Some(saved) = stage.written(&p.label)? {
            ensure!(
                saved == p.payload,
                "{} was uploaded from this directory with another payload ({}); the staged \
                 update has changed since: restore it (or, if the node has no {} of this \
                 owner at all, an upload that failed before it, delete that ledger file); \
                 nothing was written",
                p.label,
                stage.written_path(&p.label).display(),
                p.label
            );
        }
    }
    // A record not written yet is the expected answer: two attempts, as the readers do,
    // not the default backoff.
    let lookup = bee.clone().with_retries(2);
    // A miss takes Bee seconds (it asks the network): several lookups at a time, in order.
    let found: Vec<Presence> = futures::stream::iter(publications)
        .map(|p| presence(&lookup, owner, p))
        .buffered(LOOKUPS)
        .try_collect()
        .await?;
    for (p, f) in publications.iter().zip(found) {
        match f {
            Presence::Missing => missing.push(p),
            Presence::Same => {
                summary.present += 1;
                if stage.written(&p.label)?.is_none() {
                    summary.foreign.push(p.label.clone());
                }
            }
            Presence::Different => different.push(p.label.clone()),
        }
    }
    if !different.is_empty() {
        bail!(
            "owner {owner} already has other versions of {} record(s) ({}): records are \
             write-once, nothing was written",
            different.len(),
            different.join(", ")
        );
    }
    let mut new_chunks = Vec::new();
    for p in &missing {
        new_chunks.extend(addresses(owner, p)?);
    }
    summary.chunks_to_write = new_chunks.len();
    let batch = match &target {
        Target::DryRun { batch } => *batch,
        Target::Upload { batch, .. } => Some(*batch),
    };
    if let Some(batch) = batch {
        // As the upload's `Stamps::open` does: known and immutable.
        if let Target::DryRun { .. } = target {
            bee.immutable_batch(&batch, "the batch (--batch)").await?;
        }
        let buckets = bee.buckets(&batch).await?;
        let mut added: BTreeMap<usize, u64> = BTreeMap::new();
        for a in &new_chunks {
            let bucket = usize::from(u16::from_be_bytes([a[0], a[1]]));
            *added.entry(bucket).or_default() += 1;
        }
        let fullest = added
            .iter()
            .map(|(b, n)| u64::from(buckets.counts.get(*b).copied().unwrap_or(0)) + n)
            .chain(buckets.counts.iter().map(|&c| u64::from(c)))
            .max()
            .unwrap_or(0);
        let capacity = u64::from(buckets.upper_bound);
        summary.fullest_bucket = Some((fullest, capacity));
        // The sink's rule ([`crate::sink::min_free`]): a bucket keeps `--max-fill`'s share
        // free, and at least 16 chunks (at most half of it).
        let free = ((capacity as f64 * (1.0 - max_fill)).ceil() as u64)
            .max(crate::sink::min_free(capacity));
        let limit = capacity.saturating_sub(free);
        ensure!(
            fullest <= limit,
            "batch {batch}: its fullest bucket would hold {fullest} of {capacity} chunks, \
             more than --max-fill allows ({limit}); nothing was written"
        );
    }
    if let Target::Upload {
        sink,
        adopt_present,
        ..
    } = target
    {
        refuse_foreign(&summary.foreign, adopt_present)?;
        // Records found there go into the ledger at once, so that a later run from a
        // changed stage is refused even when the node cannot reach them.
        let missing_ids: std::collections::BTreeSet<B256> =
            missing.iter().map(|m| m.identifier).collect();
        for p in publications {
            if !missing_ids.contains(&p.identifier) && stage.written(&p.label)?.is_none() {
                Stage::write(&stage.written_path(&p.label), &p.payload)?;
            }
        }
        // Looked for again, with the node's full retries, a few at a time, all before the
        // first write: a record the quick lookup missed (Bee answers one it cannot reach as
        // missing) is neither written twice nor found to differ after others were written.
        // One run holds the stage ([`Stage::lock`]); a record another writer has in the
        // range is refused above and here (`refuse_foreign`), as far as the node reaches it.
        let again: Vec<Presence> = futures::stream::iter(missing.iter().copied())
            .map(|p| presence(bee, owner, p))
            .buffered(LOOKUPS)
            .try_collect()
            .await?;
        let mut late = Vec::new();
        for (p, found) in missing.iter().zip(&again) {
            if *found == Presence::Same && stage.written(&p.label)?.is_none() {
                late.push(p.label.clone());
            }
        }
        refuse_foreign(&late, adopt_present)?;
        summary.foreign.extend(late);
        // Those the second lookup found go into the ledger too, and out of the count.
        for (p, found) in missing.iter().zip(&again) {
            if *found == Presence::Same {
                if stage.written(&p.label)?.is_none() {
                    Stage::write(&stage.written_path(&p.label), &p.payload)?;
                }
                summary.chunks_to_write -= addresses(owner, p)?.len();
            }
        }
        if let Some((p, _)) = missing
            .iter()
            .zip(&again)
            .find(|(_, f)| **f == Presence::Different)
        {
            bail!(
                "owner {owner} already has another version of {}: records are write-once, \
                 nothing was uploaded",
                p.label
            );
        }
        for (p, found) in missing.into_iter().zip(again) {
            if found == Presence::Same {
                summary.present += 1;
                continue;
            }
            Stage::write(&stage.written_path(&p.label), &p.payload)?;
            let stamp = sink.stamp(None).await?;
            for (reference, data) in &p.files {
                sink.put(
                    Object::File {
                        reference: *reference,
                        data: data.clone(),
                    },
                    stamp,
                )
                .await
                .with_context(|| format!("storing the file of lc1 {}", p.label))?;
            }
            sink.put_record(p.identifier, p.payload.clone())
                .await
                .with_context(|| format!("storing lc1 {}", p.label))?;
            summary.written += 1;
            tracing::info!("lc1-backfill: wrote {}", p.label);
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lc1::source::split_updates;

    fn testdata(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/testdata/lc1/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    const ROOT_1925: &str = "0x3a7148994e64106d40403b4639a49f6a8f1da5cec1b26051ec38459c73666839";
    const ROOT_1927: &str = "0x5e82a5a6d5933f32454a3caff6cffa33f60f39c7178d058bda2d61d0cfb43ef2";

    /// A temporary directory, removed when dropped (also when a test fails).
    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A staging directory with the fixtures: bootstraps of 1,925 and 1,927, the updates of
    /// 1,925 and 1,926.
    fn stage() -> (TempDir, Stage) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ethswarm-lc1-backfill-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let s = Stage::new(&dir);
        let dir = TempDir(dir);
        let r1925: B256 = ROOT_1925.parse().unwrap();
        let r1927: B256 = ROOT_1927.parse().unwrap();
        Stage::write(
            &s.bootstrap_path(&r1925),
            &testdata("bootstrap-mainnet-0x3a714899.ssz"),
        )
        .unwrap();
        Stage::write(
            &s.bootstrap_path(&r1927),
            &testdata("bootstrap-mainnet-0x5e82a5a6.ssz"),
        )
        .unwrap();
        let updates = split_updates(&testdata("updates-mainnet-1925-1926.bin")).unwrap();
        Stage::write(&s.update_path(1925), &updates[0]).unwrap();
        Stage::write(&s.update_path(1926), &updates[1]).unwrap();
        (dir, s)
    }

    fn plan(from: Option<u64>, to: Option<u64>) -> Result<Plan> {
        Plan::new(
            (1925, ROOT_1925.parse().unwrap()),
            (1927, ROOT_1927.parse().unwrap()),
            from,
            to,
        )
    }

    #[test]
    fn a_plan_stays_before_the_trusted_block() {
        let p = plan(None, None).unwrap();
        assert_eq!((p.from, p.to), (1925, 1926));
        assert!(
            plan(None, Some(1927)).is_err(),
            "the trusted block's period"
        );
        assert!(plan(Some(1924), None).is_err(), "before the anchor");
        assert!(plan(Some(1926), Some(1925)).is_err());
        assert!(Plan::new((1927, B256::ZERO), (1927, B256::ZERO), None, None).is_err());
    }

    #[test]
    fn verifies_the_chain_into_the_trusted_committee() {
        let (_dir, s) = stage();
        let spec = ChainSpec::known(1).unwrap();
        let out = verify(&spec, &s, &plan(None, None).unwrap()).unwrap();
        assert_eq!(
            out.iter().map(|p| p.key).collect::<Vec<_>>(),
            vec![1925, 1926]
        );
        assert!(
            out.iter()
                .all(|p| p.kind == Kind::Update && p.files.len() == 1)
        );
        assert_eq!(out[0].label, "update:1925");
        // Only the range asked for is returned, the whole chain is still checked.
        let out = verify(&spec, &s, &plan(Some(1926), None).unwrap()).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, 1926);
    }

    #[test]
    fn refuses_a_broken_chain() {
        let spec = ChainSpec::known(1).unwrap();
        // A tampered update: nothing is returned, not even the periods before it.
        let (_dir, s) = stage();
        let mut u = s.update(1926).unwrap();
        u[200] ^= 1;
        Stage::write(&s.update_path(1926), &u).unwrap();
        assert!(verify(&spec, &s, &plan(None, Some(1925)).unwrap()).is_err());
        // A missing update.
        let (_dir, s) = stage();
        std::fs::remove_file(s.update_path(1926)).unwrap();
        let e = verify(&spec, &s, &plan(None, Some(1925)).unwrap()).unwrap_err();
        assert!(format!("{e:#}").contains("not staged"), "{e:#}");
        // A trusted block whose period the chain does not reach: 1,927's bootstrap named as
        // period 1,926's, so only 1,925's update is applied and the store knows committees
        // 1,925 and 1,926, not 1,927.
        let (_dir, s) = stage();
        let wrong = Plan::new(
            (1925, ROOT_1925.parse().unwrap()),
            (1926, ROOT_1927.parse().unwrap()),
            None,
            None,
        )
        .unwrap();
        assert!(verify(&spec, &s, &wrong).is_err());
    }

    /// A stage changed since an upload from it is refused before the node is asked.
    #[tokio::test]
    async fn refuses_a_stage_that_changed_since_its_upload() {
        let (_dir, s) = stage();
        let spec = ChainSpec::known(1).unwrap();
        let out = verify(&spec, &s, &plan(None, None).unwrap()).unwrap();
        Stage::write(&s.written_path(&out[1].label), b"another payload").unwrap();
        // Nothing listens there: the run must stop before asking it.
        let bee = Bee::new("http://127.0.0.1:9/".parse().unwrap()).unwrap();
        let e = write(
            &bee,
            &s,
            &Address::ZERO,
            &out,
            Target::DryRun { batch: None },
            0.9,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{e:#}").contains("update:1926 was uploaded"),
            "{e:#}"
        );
        assert_eq!(s.written("update:1925").unwrap(), None);
    }

    #[test]
    fn one_run_at_a_time_holds_the_stage() {
        let (_dir, s) = stage();
        let stale = s.update_path(1930).with_extension("tmp");
        std::fs::write(&stale, b"half").unwrap();
        let held = s.lock().unwrap();
        assert!(!stale.exists(), "a stopped run's temporary file is removed");
        assert!(s.update_path(1925).exists(), "staged files stay");
        assert!(s.lock().is_err());
        drop(held);
        s.lock().unwrap();
    }

    /// A dry run against a node holding update:1925: identical, it is counted as there and
    /// the rest is to write; with another payload, the run stops. A dry run keeps no ledger.
    #[tokio::test]
    async fn skips_identical_records_and_refuses_other_versions() {
        use crate::lc1::read::tests::{serve, store};
        use alloy::signers::local::PrivateKeySigner;
        let (_dir, s) = stage();
        let spec = ChainSpec::known(1).unwrap();
        let out = verify(&spec, &s, &plan(None, None).unwrap()).unwrap();
        let signer = PrivateKeySigner::random();
        let owner = signer.address();

        let mut chunks = std::collections::HashMap::new();
        store(&mut chunks, &signer, out[0].clone());
        let bee = serve(std::sync::Arc::new(chunks)).await;
        let summary = write(&bee, &s, &owner, &out, Target::DryRun { batch: None }, 0.9)
            .await
            .unwrap();
        assert_eq!(
            (summary.records, summary.present, summary.written),
            (2, 1, 0)
        );
        // Not written from this stage: another writer's, which an upload refuses.
        assert_eq!(summary.foreign, vec!["update:1925".to_string()]);
        assert!(refuse_foreign(&summary.foreign, false).is_err());
        assert!(refuse_foreign(&summary.foreign, true).is_ok());
        // Once in this stage's ledger, it is this stage's own.
        Stage::write(&s.written_path("update:1925"), &out[0].payload).unwrap();
        let again = write(&bee, &s, &owner, &out, Target::DryRun { batch: None }, 0.9)
            .await
            .unwrap();
        assert!(again.foreign.is_empty());
        std::fs::remove_file(s.written_path("update:1925")).unwrap();
        assert_eq!(
            summary.chunks_to_write,
            addresses(&owner, &out[1]).unwrap().len()
        );
        assert_eq!(s.written("update:1926").unwrap(), None);

        let mut other = out[0].clone();
        other.payload[30] ^= 1;
        let mut chunks = std::collections::HashMap::new();
        store(&mut chunks, &signer, other);
        let bee = serve(std::sync::Arc::new(chunks)).await;
        let e = write(&bee, &s, &owner, &out, Target::DryRun { batch: None }, 0.9)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("other versions"), "{e:#}");
    }

    /// An upload to an in-process node (Wasp): the records go up, file first, and come back
    /// identical; a second run writes nothing; a stage changed after the upload is refused.
    #[tokio::test]
    async fn uploads_and_resumes_on_a_node() {
        use alloy::signers::local::PrivateKeySigner;
        let node = crate::wasp::tests::tempdir();
        let bee = crate::wasp::tests::start_default(node.to_path_buf()).await;
        let batch = bee.default_batch("test").await.unwrap();
        let (_dir, s) = stage();
        let spec = ChainSpec::known(1).unwrap();
        let out = verify(&spec, &s, &plan(None, None).unwrap()).unwrap();
        let signer = PrivateKeySigner::random();
        let owner = signer.address();
        let stamps = crate::addr::stamps::Stamps::open(bee.clone(), batch, vec![], 0, 12)
            .await
            .unwrap();
        let sink = Sink::bee_with_fill_limit(
            bee.clone(),
            std::sync::Arc::new(stamps),
            signer.clone(),
            2,
            0.9,
        );
        let upload = |adopt_present| Target::Upload {
            sink: &sink,
            batch,
            adopt_present,
        };

        let first = write(&bee, &s, &owner, &out, upload(false), 0.9)
            .await
            .unwrap();
        assert_eq!((first.written, first.present), (2, 0));
        assert_eq!(
            first.chunks_to_write,
            2 * addresses(&owner, &out[0]).unwrap().len()
        );
        for p in &out {
            assert_eq!(
                s.written(&p.label).unwrap().as_deref(),
                Some(&p.payload[..])
            );
            // The record and its file read back as a reader reads them.
            let reader = crate::lc1::read::Reader {
                bee: bee.clone(),
                owner,
                chain_id: 1,
            };
            let (_, object) = reader.object(Kind::Update, p.key).await.unwrap();
            assert_eq!(object, p.files[0].1);
        }
        // Run again: everything is there, nothing is written.
        let again = write(&bee, &s, &owner, &out, upload(false), 0.9)
            .await
            .unwrap();
        assert_eq!((again.written, again.present), (0, 2));
        assert!(again.foreign.is_empty());
        // Another stage (no ledger) finds them as another writer's: refused, then adopted.
        let (_other_dir, other) = stage();
        let e = write(&bee, &other, &owner, &out, upload(false), 0.9)
            .await
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("another writer has them"),
            "{e:#}"
        );
        let adopted = write(&bee, &other, &owner, &out, upload(true), 0.9)
            .await
            .unwrap();
        assert_eq!((adopted.written, adopted.foreign.len()), (0, 2));
        assert!(other.written("update:1926").unwrap().is_some());
        // A changed stage after the upload is refused before the node is asked.
        let mut changed = out.clone();
        changed[1].payload[30] ^= 1;
        let e = write(&bee, &s, &owner, &changed, upload(false), 0.9)
            .await
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("update:1926 was uploaded"),
            "{e:#}"
        );
    }

    #[test]
    fn stages_only_updates_in_their_place() {
        let spec = ChainSpec::known(1).unwrap();
        let updates = split_updates(&testdata("updates-mainnet-1925-1926.bin")).unwrap();
        assert_eq!(in_place(&spec, 1925, &updates), 2);
        // 1,926's update in 1,925's place: nothing.
        assert_eq!(in_place(&spec, 1925, &updates[1..]), 0);
        // A gap: 1,925 in place, then 1,925 again where 1,926's belongs.
        let gap = vec![updates[0].clone(), updates[0].clone()];
        assert_eq!(in_place(&spec, 1925, &gap), 1);
    }
}
