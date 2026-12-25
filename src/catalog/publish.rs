//! The feed's writer: one version of each update and no gap (`docs/catalog-feed.md`,
//! *Publishing*). An update's exact bytes are saved before the first of them is put, an
//! unfinished one is put again as it was saved, and update `n + 1` is made only once `n`
//! reads back through another node.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alloy::hex;
use alloy::primitives::{Address, B256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::catalog::{self as format, FILE, MAX_FILE, TOPIC};
use ethswarm_verify::feed as wire;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{List, check, feed_of, render};
use crate::site_publish::feed_manifest;
use crate::swarm::bee::{BEE_FACTORY_CHAIN, Bee};
use crate::swarm::bmt::cac_address;
use crate::swarm::bzz::{ChunkProbe, Feed, lookup_within, read_file, write::Manifest};
use crate::swarm::file::{chunk_wire, file_tree};
use crate::swarm::postage::BUCKET_DEPTH;
use crate::swarm::soc;

/// An update is written at this age though nothing changed: a week, less what a daily run
/// may start early.
const REFRESH: u64 = 7 * 86_400 - 43_200;
/// Days `paidUntil` may drift with the storage price before that alone is an update.
const DRIFT_DAYS: u64 = 2;
/// Days left at which the feed's own batch is warned about.
const BATCH_LOW_DAYS: i64 = 60;

/// Chunks in wire form by address.
type Chunks = BTreeMap<B256, Vec<u8>>;

/// One update as it was made, kept for good: `update-<n>.json` in the state directory.
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Saved {
    /// The chain the node it was written to buys batches on: a test stack's feed and a real
    /// one never share a state directory, nor so a key by mistake.
    pub node_chain: u64,
    pub owner: Address,
    pub topic: String,
    pub index: u64,
    pub timestamp: u64,
    pub reference: B256,
    /// `catalog.json`.
    pub file: String,
    /// The chunks of the file, its manifest and the feed manifest (`span ‖ payload`, hex).
    pub chunks: Vec<String>,
    /// The signed update as `GET /chunks` returns it, hex.
    pub update: String,
    /// The batch it was last stamped with.
    pub batch: B256,
    /// The batch a put of it began to stamp it with: some of its chunks may be on it.
    #[serde(default)]
    pub stamping: Option<B256>,
    /// Every chunk read back through another node.
    pub confirmed: bool,
}

impl Saved {
    /// Update `index` of `key`'s feed naming `file`, signed.
    pub(super) fn make(
        key: &PrivateKeySigner,
        node_chain: u64,
        batch: B256,
        index: u64,
        file: String,
    ) -> Result<Self> {
        let feed = feed_of(key.address());
        let timestamp = format::parse(file.as_bytes())?.updated;
        let mut chunks = BTreeMap::new();
        let mut sink = |a: B256, span: u64, payload: &[u8]| {
            chunks.insert(a, chunk_wire(span, payload));
            Ok(())
        };
        let root = file_tree(file.as_bytes(), &mut sink)?;
        let meta = |pairs: &[(&str, &str)]| {
            let own = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            own.collect::<BTreeMap<_, _>>()
        };
        let mut m = Manifest::default();
        m.add(
            FILE.as_bytes(),
            root,
            meta(&[("Content-Type", "application/json"), ("Filename", FILE)]),
        )?;
        m.add(b"/", B256::ZERO, meta(&[("website-index-document", FILE)]))?;
        let reference = m.save(&mut sink)?;
        chunks.extend(feed_manifest(&feed)?.1);
        let update = soc::sign(
            key,
            feed.identifier(index),
            wire::encode_update(timestamp, &reference),
        )?;
        let saved = Self {
            node_chain,
            owner: feed.owner,
            topic: TOPIC.to_string(),
            index,
            timestamp,
            reference,
            file,
            chunks: chunks.values().map(hex::encode).collect(),
            update: hex::encode(update.wire()),
            batch,
            stamping: None,
            confirmed: false,
        };
        saved.bytes()?;
        Ok(saved)
    }

    /// Its chunks by address and its update, checked: what the file says is what it names.
    pub(super) fn bytes(&self) -> Result<(Chunks, B256, Vec<u8>)> {
        let mut chunks = BTreeMap::new();
        for c in &self.chunks {
            let w = hex::decode(c)?;
            ensure!(w.len() >= 8, "a chunk of {} bytes", w.len());
            let span = u64::from_le_bytes(w[..8].try_into()?);
            chunks.insert(cac_address(span, &w[8..]), w);
        }
        let feed = feed_of(self.owner);
        let address = feed.address(self.index);
        let update = hex::decode(&self.update)?;
        let payload = soc::verify(&update, &address, &self.owner)?;
        ensure!(
            self.topic == TOPIC
                && wire::decode_update(&payload)? == (self.timestamp, self.reference)
                && chunks.contains_key(&self.reference),
            "saved update {} does not hold what it names",
            self.index
        );
        Ok((chunks, address, update))
    }
}

/// The state directory, held by one run.
pub(super) struct State {
    dir: PathBuf,
    _lock: std::fs::File,
    /// Updates 0 to the newest.
    pub updates: Vec<Saved>,
}

impl State {
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let lock = dir.join("catalog.lock");
        let f =
            std::fs::File::create(&lock).with_context(|| format!("creating {}", lock.display()))?;
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!("another run holds {}", lock.display())
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("locking {}", lock.display()));
            }
        }
        let mut found = HashSet::new();
        for e in std::fs::read_dir(dir)? {
            let name = e?.file_name();
            let index = name
                .to_str()
                .and_then(|n| n.strip_prefix("update-")?.strip_suffix(".json"))
                .and_then(|n| n.parse::<u64>().ok());
            found.extend(index);
        }
        let mut s = Self {
            dir: dir.to_path_buf(),
            _lock: f,
            updates: Vec::new(),
        };
        for n in 0..found.len() as u64 {
            let p = s.path(n);
            let text = std::fs::read(&p).with_context(|| {
                format!(
                    "reading {} (the updates must be 0, 1, … without a gap)",
                    p.display()
                )
            })?;
            let u: Saved =
                serde_json::from_slice(&text).with_context(|| format!("{}", p.display()))?;
            u.bytes().with_context(|| format!("{}", p.display()))?;
            ensure!(
                u.index == n
                    && s.updates
                        .last()
                        .is_none_or(|l| (l.owner, l.node_chain) == (u.owner, u.node_chain)),
                "{} is not update {n} of this feed",
                p.display()
            );
            s.updates.push(u);
        }
        Ok(s)
    }

    fn path(&self, index: u64) -> PathBuf {
        self.dir.join(format!("update-{index:06}.json"))
    }

    /// Writes `u` durably, replacing the file as a whole, and keeps it.
    pub fn save(&mut self, u: Saved) -> Result<()> {
        use std::io::Write;
        let path = self.path(u.index);
        let tmp = path.with_extension("tmp");
        (|| {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec(&u)?)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &path)?;
            std::fs::File::open(&self.dir)?.sync_all()?;
            Ok::<_, anyhow::Error>(())
        })()
        .with_context(|| format!("writing {}", path.display()))?;
        let i = u.index as usize;
        if i < self.updates.len() {
            self.updates[i] = u;
        } else {
            self.updates.push(u);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Written { index: u64, why: String },
    Current { index: u64 },
}

pub struct Publisher {
    pub bee: Bee,
    /// The node updates must read back through; `None` only on a test stack, whose node
    /// answers for itself.
    pub check_bee: Option<Bee>,
    pub batch: B256,
    /// How long an update may take to read back.
    pub confirm: Duration,
}

impl Publisher {
    /// Writes the next update if one is due at `now`, after finishing the newest.
    pub async fn publish(
        &self,
        dir: &Path,
        key: &PrivateKeySigner,
        list: &List,
        first: bool,
        now: u64,
    ) -> Result<Outcome> {
        let node_chain = self.node_chain().await?;
        let mut state = State::open(dir)?;
        let feed = feed_of(key.address());
        if let Some(m) = &list.moved_to {
            ensure!(
                (m.owner, m.topic.as_str()) != (feed.owner, TOPIC),
                "movedTo names this feed itself"
            );
        }
        self.batch_ready().await?;
        if let Some(newest) = state.updates.last().cloned() {
            ensure!(!first, "--first, but {} holds updates", dir.display());
            ensure!(
                newest.owner == feed.owner,
                "{} holds the feed of {:#x}, the key is {:#x}'s",
                dir.display(),
                newest.owner,
                feed.owner
            );
            ensure!(
                newest.node_chain == node_chain,
                "the feed was written through a node on chain {}, --bee is on {node_chain}: \
                 a test stack has a feed of its own",
                newest.node_chain
            );
            // Every update must outlive the next one: a reader walks over all of them. The
            // newest, if unfinished, is put on this batch below.
            let elsewhere = (state.updates.iter())
                .filter(|u| u.batch != self.batch && (u.index != newest.index || u.confirmed))
                .count();
            ensure!(
                elsewhere == 0,
                "{elsewhere} earlier updates are not wholly on batch {}. If the feed has moved \
                 to another, pass that one; if it is to move to this one, run `catalog restamp \
                 --state {}` with it first",
                alloy::hex::encode(self.batch),
                dir.display()
            );
            if !newest.confirmed {
                info!("update {} is unfinished: put again", newest.index);
                self.put(&mut state, newest).await?;
            }
        } else {
            ensure!(
                first,
                "{} holds no updates. Pass --first to start the feed; if it has started, \
                 restore the directory: an update is never written twice",
                dir.display()
            );
        }

        let entries = check::entries(self.reader(), &self.bee, &list.entries, now).await?;
        let file = render(now, list.moved_to.as_ref(), &entries)?;
        let (index, why) = match state.updates.last() {
            None => (0, "the first".to_string()),
            Some(newest) => match due(&newest.file, &file)? {
                None => {
                    return Ok(Outcome::Current {
                        index: newest.index,
                    });
                }
                Some(why) => (newest.index + 1, why),
            },
        };
        // An update the state does not know of: the directory is an old copy, or another
        // publisher holds the key. (A miss proves nothing; the state is what counts.)
        for bee in [Some(&self.bee), self.check_bee.as_ref()]
            .into_iter()
            .flatten()
        {
            ensure!(
                bee.chunk_if_any(feed.address(index)).await?.is_none(),
                "{} has an update {index} already, which {} does not: the directory is not \
                 the feed's newest state",
                bee.base_url(),
                dir.display()
            );
        }
        let u = Saved::make(key, node_chain, self.batch, index, file)?;
        let before: Vec<&Saved> = state.updates.iter().collect();
        self.room(&[&u], &before).await?;
        state.save(u.clone())?;
        self.put(&mut state, u).await?;
        Ok(Outcome::Written { index, why })
    }

    /// Puts every update again on the publisher's batch; returns how many.
    pub async fn restamp(&self, dir: &Path) -> Result<usize> {
        let node_chain = self.node_chain().await?;
        let mut state = State::open(dir)?;
        let updates = state.updates.clone();
        let newest = updates.last().context("no updates to stamp")?;
        ensure!(
            newest.node_chain == node_chain,
            "the feed was written through a node on chain {}, --bee is on {node_chain}",
            newest.node_chain
        );
        self.batch_ready().await?;
        let all: Vec<&Saved> = updates.iter().collect();
        self.room(&all, &all).await?;
        // Those already on the batch too: a run that was stopped is finished by the next.
        for u in &updates {
            self.put(&mut state, u.clone()).await?;
        }
        Ok(updates.len())
    }

    fn reader(&self) -> &Bee {
        self.check_bee.as_ref().unwrap_or(&self.bee)
    }

    /// The chain the node buys batches on. Off a test stack another node must confirm.
    async fn node_chain(&self) -> Result<u64> {
        let chain = self.bee.wallet_chain().await?;
        let other = self
            .check_bee
            .as_ref()
            .is_some_and(|c| c.base_url() != self.bee.base_url());
        ensure!(
            chain == BEE_FACTORY_CHAIN || other,
            "--check-bee must name another node or a gateway: {} answers from its own store, \
             whether or not an update reached the network",
            self.bee.base_url()
        );
        Ok(chain)
    }

    async fn batch_ready(&self) -> Result<()> {
        let info = self
            .bee
            .immutable_batch(&self.batch, "the feed's batch (--batch)")
            .await?;
        ensure!(info.usable, "the feed's batch is not usable");
        let days = info.ttl / 86_400;
        if days < BATCH_LOW_DAYS {
            warn!(
                "the feed's batch runs out in {days} days: top it up, or buy another and run \
                 `catalog restamp`. When it is gone, apps cannot find the catalog"
            );
        }
        Ok(())
    }

    /// The chunks of `new` that no update of `all` has put on the batch. An update begun
    /// (`stamping`) counts as put: some of its chunks are in the node's counts, and which is
    /// not known. If one of the others then finds its bucket full, its put says so.
    pub(super) fn missing(&self, new: &[&Saved], all: &[&Saved]) -> Result<HashSet<B256>> {
        let addresses = |us: &[&Saved]| -> Result<HashSet<B256>> {
            let mut out = HashSet::new();
            for u in us {
                let (chunks, update, _) = u.bytes()?;
                out.extend(chunks.into_keys());
                out.insert(update);
            }
            Ok(out)
        };
        let mut done = all.to_vec();
        done.retain(|u| u.batch == self.batch || u.stamping == Some(self.batch));
        let done = addresses(&done)?;
        let mut out = addresses(new)?;
        out.retain(|a| !done.contains(a));
        Ok(out)
    }

    /// Refuses updates whose chunks do not all fit the batch's buckets, before any is saved.
    /// `all`: the updates made so far.
    async fn room(&self, new: &[&Saved], all: &[&Saved]) -> Result<()> {
        let missing = self.missing(new, all)?;
        let mut b = self.bee.buckets(&self.batch).await?;
        for a in missing {
            let i = u16::from_be_bytes([a[0], a[1]]) as usize;
            const { assert!(BUCKET_DEPTH == 16) };
            b.counts[i] += 1;
            ensure!(
                b.counts[i] <= b.upper_bound,
                "bucket {i} of the feed's batch is full ({} chunks): nothing was written. It \
                 needs a deeper batch (`catalog restamp` moves the feed)",
                b.upper_bound
            );
        }
        Ok(())
    }

    /// Puts an update's saved bytes (content first, the feed's chunk last), waits until each
    /// reads back, and marks it confirmed.
    async fn put(&self, state: &mut State, mut u: Saved) -> Result<()> {
        let (chunks, address, update) = u.bytes()?;
        if u.batch != self.batch && u.stamping != Some(self.batch) {
            u.stamping = Some(self.batch);
            state.save(u.clone())?;
        }
        for (a, w) in &chunks {
            let got = self.bee.upload_chunk(&self.batch, w.clone()).await?;
            ensure!(got == *a, "the node stored chunk {a} as {got}");
        }
        // The content reads back before the feed names it.
        let until = Instant::now() + self.confirm;
        for (a, w) in &chunks {
            self.reads_back(a, w, until).await?;
        }
        let got = self
            .bee
            .upload_soc_wire(&self.batch, &u.owner, &update)
            .await?;
        ensure!(got == address, "the node stored the update as {got}");
        let until = Instant::now() + self.confirm;
        self.reads_back(&address, &update, until)
            .await
            .with_context(|| format!("update {}", u.index))?;
        u.confirmed = true;
        u.batch = self.batch;
        u.stamping = None;
        state.save(u)
    }

    async fn reads_back(&self, address: &B256, wire: &[u8], until: Instant) -> Result<()> {
        let bee = self.reader().clone().with_retries(1);
        loop {
            let why = match bee.get_chunk_if_any(address).await {
                Ok(Some(w)) if w == wire => return Ok(()),
                Ok(Some(_)) => bail!(
                    "{} serves other bytes for chunk {address}: another version of it was \
                     written",
                    bee.base_url()
                ),
                Ok(None) => "not found".to_string(),
                Err(e) => format!("{e:#}"),
            };
            ensure!(
                Instant::now() < until,
                "chunk {address} does not read back through {} yet ({why}): the next run puts \
                 the same bytes again",
                bee.base_url()
            );
            tokio::time::sleep(Duration::from_secs(5).min(self.confirm)).await;
        }
    }
}

/// Why `new` is worth an update after `old`, or `None`.
fn due(old: &str, new: &str) -> Result<Option<String>> {
    let (a, b) = (
        format::parse(old.as_bytes())?,
        format::parse(new.as_bytes())?,
    );
    ensure!(
        b.updated > a.updated,
        "the clock says {}, the newest update was made {}",
        format::format_time(b.updated),
        format::format_time(a.updated)
    );
    let bare = |c: &format::Catalog| {
        let mut entries = c.entries.clone();
        entries.iter_mut().for_each(|e| e.paid_until = None);
        (c.moved_to.clone(), entries)
    };
    if bare(&a) != bare(&b) {
        return Ok(Some("the list changed".into()));
    }
    for (x, y) in a.entries.iter().zip(&b.entries) {
        let moved = match (x.paid_until, y.paid_until) {
            (Some(p), Some(q)) => p.abs_diff(q) >= DRIFT_DAYS,
            (p, q) => p != q,
        };
        if moved {
            return Ok(Some(format!("paidUntil of {} moved", super::label(y))));
        }
    }
    Ok((b.updated - a.updated >= REFRESH).then(|| "a week old".into()))
}

/// The newest update of `feed` on `bee` and its `catalog.json`, every chunk checked.
pub async fn newest(bee: &Bee, feed: &Feed) -> Result<(u64, Vec<u8>)> {
    let (index, raw) = feed
        .latest(bee, None)
        .await?
        .with_context(|| format!("no catalog feed of {:#x} on {}", feed.owner, bee.base_url()))?;
    let payload = soc::verify(&raw, &feed.address(index), &feed.owner)?;
    let (time, reference) = wire::decode_update(&payload)?;
    let file = lookup_within(bee, reference, FILE.as_bytes(), MAX_FILE)
        .await?
        .and_then(|(node, _)| node.entry)
        .with_context(|| format!("update {index} names no {FILE}"))?;
    let file = read_file(bee, file, MAX_FILE).await?;
    let updated = format::parse(&file)?.updated;
    ensure!(
        time == updated,
        "update {index} is of {time}, its file says {updated}"
    );
    Ok((index, file))
}
