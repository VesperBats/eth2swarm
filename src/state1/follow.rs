//! The follower (docs/state1-versions.md, *The follower, as built*): keeps the working
//! copy at the finalized block and the blocks above it as diffs, and for every block
//! publishes its slices, its crown and its version, keyed by its state root.
//!
//! - **Head.** Each new block's account changes are applied over the copy and the diffs
//!   above it, and its root must be the header's. Then the aligned slices of levels 0 to
//!   [`HEAD_LEVELS`] that end at it are built from the diffs, and its version, over the
//!   stored slices, is written with its crown. A reorganization drops the diffs above the
//!   fork and the head slices built on them, whose identifiers name their last block's hash.
//! - **Finalized.** The oldest diff is written into the copy. Every aligned slice above
//!   level [`HEAD_LEVELS`] that ends at that block is merged from its halves' sidecars
//!   ([`super::sidecar`]) and the copy, which is then at exactly that block. The last
//!   `2^HEAD_LEVELS` finalized diffs stay on disk for the head slices that reach below the
//!   finalized block.
//! - **Ready.** The ready record of each slot names the newest block whose version is
//!   written.
//!
//! - **Storage**, when the follower has a [`StorageSlices`]: every slice above gets its
//!   storage sections beside the account ones, from the blocks' storage diffs, and the
//!   versions name them (kind 43). The code a block brings is stored before its version.
//!
//! **Resuming** (the job rule, `.claude/agent/long-jobs.md`). Everything a stop can cut is
//! redone from disk: the copy's journal, the diff of the block being finalized (written
//! before it), its merges (`merged` lags the copy by at most one block), the head above the
//! copy (rebuilt from the source). Slices, merges and crowns come out the same from the same
//! blocks and the same switch blocks (`cheapest_from` and `reuse_from`, kept in this
//! directory); version and ready records do not (a version's cover depends on the merges
//! stored by then), so their bytes are kept in `follow.json` before they are sent, and sent
//! again as kept.

use super::code_stage::code_objects;
use super::disk::Disk;
use super::sidecar::{self, Sidecar};
use super::storage_backfill::in_cover;
use super::storage_diff::Kept;
use super::storage_slices::StorageSlices;
use super::storage_tries::Tries;
use super::work::{BlockDiff, Buckets, Edit, Refs, View, cover, range_changes};
use crate::addr::io::write_atomic;
use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::codes::is_packed;
use ethswarm_verify::state1::records::{Crown, Cut, crown_nibbles};
use ethswarm_verify::state1::slice::{self, Rules};
use ethswarm_verify::state1::storage::StorageVersion;
use ethswarm_verify::state1::versions::{self, CoverEntry, Ready, Version};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

/// Slices of levels 0 to this are built at the head from the diffs; above it, merged at
/// finalization. 64 blocks: the finalized lag is about that, so a head cover has at most a
/// few slices from below the finalized block.
pub const HEAD_LEVELS: u8 = 6;

/// A version's `generation_bits` (*Owner decisions*: 2^18).
pub const GENERATION_BITS: u8 = 18;

/// A block as the source gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub number: u64,
    pub hash: B256,
    pub parent: B256,
    pub state_root: B256,
    /// The beacon slot of the block.
    pub slot: u64,
}

/// Where blocks come from: the chain's own node (never a public endpoint).
pub trait Source {
    fn finalized(&mut self) -> Result<u64>;
    fn head(&mut self) -> Result<u64>;
    /// The canonical header at `number` now.
    fn header(&mut self, number: u64) -> Result<Header>;
    /// The block's account changes from its parent's state: every account it changed.
    fn changes(&mut self, header: &Header) -> Result<Vec<(B256, Edit)>>;
    /// Block `number` (`hash`) is final: called before the working copy writes it, and
    /// again for the same block after a stop between the two.
    fn finalize(&mut self, _number: u64, _hash: B256) -> Result<()> {
        Ok(())
    }
    /// The storage tries, for a follower that publishes storage.
    fn tries(&self) -> Option<&Tries> {
        None
    }
    /// The codes, by hash, that the block last asked for with [`Source::changes`] gave its
    /// accounts.
    fn codes(&mut self) -> Vec<(B256, Vec<u8>)> {
        vec![]
    }
}

/// Where records go.
pub trait Out {
    fn put(&mut self, id: B256, record: Vec<u8>) -> Result<()>;
    /// A content-addressed chunk in wire form (`span ‖ payload`).
    fn put_chunk(&mut self, address: B256, wire: Vec<u8>) -> Result<()>;
    /// Returns once everything put so far is stored.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
    /// A record that names others: sent after everything put so far is stored, and
    /// stored itself when this returns.
    fn put_record(&mut self, id: B256, record: Vec<u8>) -> Result<()> {
        self.flush()?;
        self.put(id, record)?;
        self.flush()
    }
}

/// The working copy the follower writes finalized blocks into.
pub trait WorkCopy: Buckets + Refs {
    fn cut(&self) -> Cut;
    fn chain(&self) -> u64;
    /// The base block, `S`.
    fn base(&self) -> u64;
    /// The block the copy holds, and its hash.
    fn block(&self) -> (u64, B256);
    fn commit(&mut self, diff: &BlockDiff) -> Result<()>;
}

impl WorkCopy for Disk {
    fn cut(&self) -> Cut {
        self.state.cut()
    }
    fn chain(&self) -> u64 {
        self.state.chain
    }
    fn base(&self) -> u64 {
        self.state.base_block
    }
    fn block(&self) -> (u64, B256) {
        (self.state.block, self.state.block_hash)
    }
    fn commit(&mut self, diff: &BlockDiff) -> Result<()> {
        Disk::commit(self, diff)
    }
}

/// The block whose merge at `level + 1` reads the level-`level` sidecar ending at `last`: `last`
/// itself for a newer half (a multiple of 2^(level+1)), else 2^level blocks on. The one rule
/// the merges (which sidecars to write) and `prune_sidecars` (which to keep) share.
pub(super) fn read_at(level: u8, last: u64) -> u64 {
    let half = 1u64 << level.min(62);
    if last.is_multiple_of(half << 1) {
        last
    } else {
        last.saturating_add(half)
    }
}

/// Whether the level-`level` slice that ends at `n` lies after the base `s`.
pub(super) fn fits(n: u64, s: u64, level: u8) -> bool {
    n.is_multiple_of(1 << level) && n.checked_sub(1u64 << level).is_some_and(|x| x >= s)
}

/// A stored slice: its last block's hash and its sections' chunk counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredSlice {
    pub hash: B256,
    pub m: [u32; 5],
    /// Its section 7's chunk count, once its storage is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m7: Option<u32>,
}

/// `follow.json`.
///
/// A field this build does not know is refused: it may name a switch the slices sent from
/// here went by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowState {
    /// The slices a cover may take, by `(level, last block)`, only those no stored slice
    /// above them holds.
    #[serde(with = "pairs")]
    pub stored: BTreeMap<(u8, u64), StoredSlice>,
    /// The finalized block whose merges are all stored.
    pub merged: u64,
    /// Version records written above the copy, by block and state root: their bytes,
    /// kept through a reorganization, so a block that comes back gets the same bytes.
    #[serde(with = "pairs")]
    pub versions: BTreeMap<(u64, B256), Vec<u8>>,
    /// The last slot a ready record was written for, and its bytes.
    pub ready: Option<(u64, Vec<u8>)>,
    /// The newest finalized block's version, by state root: a head block on top of it
    /// that changes nothing has the same root, and gets these bytes.
    #[serde(default)]
    pub finalized_version: Option<(B256, Vec<u8>)>,
    /// The highest block whose slice was built with the small codes packed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packed_to: Option<u64>,
    /// The first block whose slices take their chunk counts by [`slice::Search::Cheapest`], once
    /// [`Follower::take_cheapest_counts`] was asked for; those before it, and all without it,
    /// by [`slice::Search::FirstFit`]. A slice sent again after a restart must be the same bytes, so
    /// it never moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cheapest_from: Option<u64>,
    /// The same for the records below the cut that they leave out: the first block of
    /// [`slice::Reuse::SamePath`], once [`Follower::reuse_held_nodes`] was asked for, after
    /// those of [`slice::Reuse::SameParent`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_from: Option<u64>,
    /// The highest block a slice was sent for: a restart forgets the head's slices, and a
    /// block without a version leaves no other trace.
    #[serde(default)]
    pub sent: u64,
}

/// The last block a slice may have been sent for, by what `state` names and the copy's block
/// `n` (its versions and slices too: a build before `sent` kept only those). A stop may have
/// come while the next block's was sent.
fn sent_to(state: &FollowState, n: u64) -> u64 {
    let versions = state.versions.keys().map(|(b, _)| *b);
    let stored = state.stored.keys().map(|(_, last)| *last);
    versions.chain(stored).fold(n.max(state.sent), u64::max) + 1
}

/// A map with tuple keys as a JSON list of pairs.
mod pairs {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<K: Serialize, V: Serialize, S: Serializer>(
        m: &BTreeMap<K, V>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(m.iter())
    }

    pub fn deserialize<
        'de,
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    >(
        d: D,
    ) -> Result<BTreeMap<K, V>, D::Error> {
        Ok(Vec::<(K, V)>::deserialize(d)?.into_iter().collect())
    }
}

pub struct Follower<C: WorkCopy> {
    dir: PathBuf,
    pub copy: C,
    /// The blocks above the copy, oldest first.
    pub head: Vec<BlockDiff>,
    /// The last finalized diffs, oldest first, at most `2^HEAD_LEVELS`.
    window: VecDeque<BlockDiff>,
    pub state: FollowState,
    /// The last block a run before this one may have sent a slice for ([`sent_to`]).
    sent_to: u64,
    /// The storage side, if this follower publishes storage: its slices, and the storage
    /// diffs and small codes of the blocks in `head`.
    pub(super) storage: Option<StorageSlices>,
    storage_head: Vec<Kept>,
    /// The codes given a record in this run: many contracts share one.
    codes: std::collections::HashSet<B256>,
}

fn diff_path(dir: &Path, n: u64) -> PathBuf {
    dir.join("diffs").join(n.to_string())
}

fn side_path(dir: &Path, level: u8, last: u64) -> PathBuf {
    dir.join("sidecars").join(format!("{level}-{last}"))
}

impl<C: WorkCopy> Follower<C> {
    /// Opens the follower in `dir` over `copy`, redoing what a stop cut, and sending again
    /// the version and ready records it kept.
    ///
    /// With `storage`, the slices' storage sections of the blocks up to the copy's (or the
    /// one before it, when a stop came between), it publishes storage too; its source must
    /// have the tries.
    pub fn open(
        dir: &Path,
        copy: C,
        storage: Option<StorageSlices>,
        out: &mut dyn Out,
    ) -> Result<Self> {
        std::fs::create_dir_all(dir.join("diffs"))?;
        std::fs::create_dir_all(dir.join("sidecars"))?;
        let state: FollowState = match std::fs::read(dir.join("follow.json")) {
            Ok(b) => serde_json::from_slice(&b).context("reading follow.json")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FollowState {
                merged: copy.base(),
                ..Default::default()
            },
            Err(e) => return Err(e.into()),
        };
        let (n, _) = copy.block();
        let sent_to = sent_to(&state, n);
        let mut window = VecDeque::new();
        let low = n.saturating_sub(1 << HEAD_LEVELS).max(copy.base());
        for b in low + 1..=n {
            let bytes = std::fs::read(diff_path(dir, b))
                .with_context(|| format!("the diff of finalized block {b} is missing"))?;
            window.push_back(BlockDiff::decode(&bytes)?);
        }
        let mut f = Self {
            dir: dir.to_path_buf(),
            copy,
            head: vec![],
            window,
            state,
            sent_to,
            storage,
            storage_head: vec![],
            codes: Default::default(),
        };
        ensure!(
            f.state.merged == n || f.state.merged + 1 == n,
            "follow.json has merges up to {}, the copy is at {n}",
            f.state.merged
        );
        if f.state.merged < n {
            f.merge(out)?;
        }
        f.prune_sidecars()?;
        // The head is built again from the source; slices of a fork it may have dropped
        // while stopped are not kept. (Kept versions stay: a block that comes back gets the
        // same bytes.)
        f.state.stored.retain(|(_, last), _| *last <= n);
        // Head versions above the copy are written again from the source; the kept bytes
        // stand for those that come back the same.
        // The saved ready record again, after its version: a stop between the save and
        // the version's upload left the version unsent.
        if let Some((slot, r)) = &f.state.ready {
            let ready = Ready::decode(r)?;
            if let Some(v) = f.state.versions.get(&(ready.block, ready.state_root)) {
                out.put_record(
                    versions::id::version(f.copy.chain(), &ready.state_root),
                    v.clone(),
                )?;
            }
            out.put_record(versions::id::ready(f.copy.chain(), *slot), r.clone())?;
        }
        Ok(f)
    }

    /// Packs the small codes into the slices from the first block above the copy on, for good
    /// (docs/state1-storage.md, *Small codes*): called before the first step. The head blocks
    /// are built again after a start, so their slices get section 8; the versions kept of
    /// them say nothing of it, and their codes have the records the run before stored, if
    /// that one published storage. After one of accounts only, a small code of theirs is
    /// missing at those versions.
    ///
    /// Refused over slices that know of no switch (made again after one) up to the last block
    /// sent with packed codes: the head slices sent then would get other codes.
    pub fn pack_codes(&mut self) -> Result<()> {
        ensure!(
            self.head.is_empty(),
            "state1 follow: head blocks before the switch"
        );
        let from = self.copy.block().0 + 1;
        if self
            .storage
            .as_ref()
            .is_some_and(|s| s.codes_from().is_none())
            && let Some(to) = self.state.packed_to
        {
            // One block more: a stop can come between its slice and `follow.json`.
            ensure!(
                from > to + 1,
                "state1 follow: small codes were packed up to block {to}, and the slices \
                 directory does not say so (made again since?). Follow without packing them \
                 until block {} is final, then start packing again",
                to + 1
            );
        }
        let side = self.storage.as_mut();
        side.context("state1 follow: small codes are packed with the storage slices")?
            .pack_from(from)
    }

    /// Removes the sidecars no merge after `merged` reads: a newer half (its last block a
    /// multiple of 2^(level+1)) or an older one whose merge 2^level blocks on is done, any at
    /// or above MAX_LEVEL, and a half-written `.tmp` a stop left. Left by a stop between a
    /// merge's save and its clean-up, or by a build that wrote the top slice's sidecar
    /// whatever came next (issue 177). Only clean-up: a file it cannot remove, or an entry it
    /// cannot read, is logged; only a directory it cannot list fails the open.
    fn prune_sidecars(&self) -> Result<()> {
        let dir = self.dir.join("sidecars");
        for e in std::fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))? {
            let e = match e {
                Ok(e) => e,
                Err(err) => {
                    tracing::warn!("state1 follow: listing {}: {err}", dir.display());
                    continue;
                }
            };
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            // A half-written sidecar a stop left: no writer runs at open.
            let stale = if name.ends_with(".tmp") {
                true
            } else if let Some((level, last)) = name
                .split_once('-')
                .and_then(|(l, n)| Some((l.parse::<u8>().ok()?, n.parse::<u64>().ok()?)))
            {
                // None is read at or above MAX_LEVEL.
                level >= versions::MAX_LEVEL || read_at(level, last) <= self.state.merged
            } else {
                false
            };
            // Only clean-up: a file that cannot go is reported, never a reason not to resume.
            if stale && let Err(err) = std::fs::remove_file(e.path()) {
                tracing::warn!(
                    "state1 follow: {} could not be removed: {err}",
                    e.path().display()
                );
            }
        }
        Ok(())
    }

    /// Takes the chunk counts of the slices by [`slice::Search::Cheapest`] from the first block on
    /// that no earlier run can have sent a slice for. Called right after [`Self::open`]; on
    /// a directory that has the block already it changes nothing.
    pub fn take_cheapest_counts(&mut self) -> Result<()> {
        if self.state.cheapest_from.is_none() {
            self.state.cheapest_from = Some(self.unsent());
            self.save()?;
        }
        Ok(())
    }

    /// Leaves records out of the slices by [`slice::Reuse::SamePath`], from the same block on
    /// and called at the same place as [`Self::take_cheapest_counts`].
    pub fn reuse_held_nodes(&mut self) -> Result<()> {
        if self.state.reuse_from.is_none() {
            self.state.reuse_from = Some(self.unsent());
            self.save()?;
        }
        Ok(())
    }

    /// The first block no run can have sent a slice for.
    fn unsent(&self) -> u64 {
        let now = sent_to(&self.state, self.copy.block().0);
        self.sent_to.max(now) + 1
    }

    /// The rules of a slice that ends at block `last`.
    fn rules(&self, last: u64) -> Rules {
        Rules::at(last, self.state.cheapest_from, self.state.reuse_from)
    }

    fn save(&self) -> Result<()> {
        write_atomic(
            &self.dir.join("follow.json"),
            &serde_json::to_vec(&self.state)?,
        )
    }

    /// The newest block the follower holds: the head's tip, or the copy's.
    pub fn tip(&self) -> (u64, B256) {
        match self.head.last() {
            Some(d) => (d.number, d.hash),
            None => self.copy.block(),
        }
    }

    fn view(&self) -> View<'_> {
        View {
            cut: self.copy.cut(),
            buckets: &self.copy,
            refs: &self.copy,
            above: &self.head,
        }
    }

    /// One step toward the source: a block finalized, a block added at the head, or a
    /// reorganization undone. `false` when there was nothing to do.
    pub fn step(&mut self, src: &mut dyn Source, out: &mut dyn Out) -> Result<bool> {
        self.merge_storage(src, out)?;
        let finalized = src.finalized()?;
        let (copy_n, _) = self.copy.block();
        if finalized > copy_n && !self.head.is_empty() {
            // The block must still be the one the head holds.
            let h = src.header(copy_n + 1)?;
            if h.hash == self.head[0].hash {
                self.finalize(src, out)?;
                return Ok(true);
            }
        }
        let head = src.head()?;
        let (tip, tip_hash) = self.tip();
        if tip > copy_n {
            // A reorganization shows in the hashes: at the tip, or, when the source's head
            // is below the tip, at its head. A node that is only behind is waited for.
            let probe = head.min(tip);
            // At or below the copy's block nothing held is compared: waited for.
            let ours = if probe <= copy_n {
                None
            } else if probe == tip {
                Some(tip_hash)
            } else {
                Some(self.head[(probe - copy_n - 1) as usize].hash)
            };
            if let Some(ours) = ours
                && src.header(probe)?.hash != ours
            {
                self.drop_tip()?;
                return Ok(true);
            }
        }
        if head <= tip {
            return Ok(false);
        }
        let h = src.header(tip + 1)?;
        if h.parent == tip_hash {
            self.add(src, out, h)?;
        } else if tip > copy_n {
            self.drop_tip()?;
        } else {
            bail!(
                "state1 follow: the source's block {} does not follow the working copy's \
                 finalized block {copy_n}",
                tip + 1
            );
        }
        Ok(true)
    }

    /// A reorganization: drops the newest head block and the head slices that end at it.
    fn drop_tip(&mut self) -> Result<()> {
        let d = self.head.pop().expect("a head block");
        self.storage_head.pop();
        self.state.stored.retain(|(_, last), _| *last < d.number);
        self.save()
    }

    /// The diffs from block `first` to the tip, from the window and the head.
    fn diffs_from(&self, first: u64) -> Result<Vec<&BlockDiff>> {
        let all: Vec<&BlockDiff> = self
            .window
            .iter()
            .chain(&self.head)
            .filter(|d| d.number >= first)
            .collect();
        ensure!(
            all.first().map(|d| d.number) == Some(first),
            "state1 follow: no diff of block {first}"
        );
        Ok(all)
    }

    fn add(&mut self, src: &mut dyn Source, out: &mut dyn Out, h: Header) -> Result<()> {
        let edits = src.changes(&h)?;
        let codes = src.codes();
        let view = self.view();
        let changes = view.resolve(&edits)?;
        let d = view.apply(h.number, h.hash, h.parent, h.state_root, &changes)?;
        let n = h.number;
        let codes_from = self.storage.as_ref().and_then(|s| s.codes_from());
        let packed = codes_from.is_some_and(|from| from <= n);
        if let Some(side) = &self.storage {
            let tries = src.tries().context("state1 follow: no storage tries")?;
            let storage = match tries.diff(&h.hash) {
                Some(d) => d.clone(),
                // The storage database's own block: a stop came before the copy took it.
                None => side.kept(n)?.storage,
            };
            // Once they are packed the small codes go into the slices, each other one below.
            let small = codes.iter().filter(|(_, c)| packed && is_packed(c));
            self.storage_head.push(Kept {
                storage,
                codes: small.cloned().collect(),
            });
        }
        self.head.push(d);
        if packed {
            self.state.packed_to = self.state.packed_to.max(Some(n));
        }
        let (chain, cut, s) = (self.copy.chain(), self.copy.cut(), self.copy.base());
        // Only the highest slice that ends here: a lower one lies inside it, and no cover
        // reaches it (aligned slices nest).
        if let Some(level) = (0..=HEAD_LEVELS).rev().find(|l| fits(n, s, *l)) {
            let len = 1u64 << level;
            let range = self.diffs_from(n - len + 1)?;
            let (bc, hc) = range_changes(&range);
            let built = slice::build(chain, cut, level, &h.hash, self.rules(n), &bc, &hc)?;
            for (id, rec) in built.records {
                out.put(id, rec)?;
            }
            let rules = self.rules(n);
            let m7 = match &mut self.storage {
                None => None,
                Some(side) => {
                    let above: Vec<(u64, &Kept)> = self
                        .head
                        .iter()
                        .map(|d| d.number)
                        .zip(&self.storage_head)
                        .collect();
                    let tries = src.tries().context("state1 follow: no storage tries")?;
                    let end = tries.view(n, h.hash)?;
                    side.hand_over(n)?;
                    Some(side.slice(
                        cut,
                        level,
                        n,
                        &h.hash,
                        side.rules_of(n, rules),
                        &above,
                        &end,
                        &mut |id, rec| out.put(id, rec),
                    )?)
                }
            };
            self.state.sent = self.state.sent.max(n);
            self.state.stored.insert(
                (level, n),
                StoredSlice {
                    hash: h.hash,
                    m: built.m,
                    m7,
                },
            );
        }
        if self.storage.is_some() {
            for (hash, code) in codes {
                if (packed && is_packed(&code)) || !self.codes.insert(hash) {
                    continue;
                }
                let ((id, rec), chunks) = code_objects(chain, &hash, &code)?;
                for (address, wire) in chunks {
                    out.put_chunk(address, wire)?;
                }
                out.put(id, rec)?;
            }
        }
        // The version, over the stored slices, and its crown.
        let view = self.view();
        if cut == Cut::Mainnet {
            let crown = view.crown()?;
            for part in 0..3u8 {
                let r = crown_nibbles(part);
                out.put(
                    versions::id::crown(chain, &h.state_root, part),
                    Crown {
                        part,
                        refs: crown[16 * r.start..16 * r.end].to_vec(),
                    }
                    .encode()?,
                )?;
            }
        }
        // A version is sent only after everything it names is stored.
        out.flush()?;
        // A version is keyed by its state root: a block whose root an earlier head block
        // already has (a block that changed nothing) gets that version's bytes, never a
        // second version under the same identifier.
        let kept = self
            .state
            .versions
            .iter()
            .find(|((_, root), _)| *root == h.state_root)
            .map(|(_, b)| b.clone())
            .or_else(|| {
                self.state
                    .finalized_version
                    .as_ref()
                    .filter(|(root, _)| *root == h.state_root)
                    .map(|(_, b)| b.clone())
            });
        let bytes = match kept {
            Some(b) => b,
            None => match self.version_bytes(n)? {
                Some(b) => b,
                None => {
                    // More slices than a version names (not reached while merges keep
                    // up: a cover takes at most two slices a level): the block gets no
                    // version, and no ready record names it.
                    tracing::warn!(
                        "state1 follow: block {n} has no version, its cover is too long"
                    );
                    return self.save();
                }
            },
        };
        self.state.versions.insert((n, h.state_root), bytes.clone());
        let ready = match &self.state.ready {
            Some((slot, _)) if *slot >= h.slot => None,
            _ => Some((
                h.slot,
                Ready {
                    block: n,
                    block_hash: h.hash,
                    state_root: h.state_root,
                }
                .encode()?,
            )),
        };
        if let Some(r) = &ready {
            self.state.ready = Some(r.clone());
        }
        self.save()?;
        // Records, each stored before the next is sent (in an export a barrier): the
        // version after its slices and crown, the ready record after the version.
        out.put_record(versions::id::version(chain, &h.state_root), bytes)?;
        if let Some((slot, r)) = ready {
            out.put_record(versions::id::ready(chain, slot), r)?;
        }
        Ok(())
    }

    /// The version of block `n`, `None` while its cover is longer than a version holds.
    fn version_bytes(&self, n: u64) -> Result<Option<Vec<u8>>> {
        let s = self.copy.base();
        let keys = self.state.stored.keys().copied().collect();
        let c =
            cover(s, n, &keys).with_context(|| format!("state1 follow: no cover of ({s}, {n}]"))?;
        if c.len() > versions::max_cover(self.storage.is_some()) {
            return Ok(None);
        }
        let m7 = self
            .storage
            .as_ref()
            .map(|_| {
                c.iter()
                    .map(|k| {
                        self.state.stored[k].m7.with_context(|| {
                            format!("state1 follow: the slice {k:?} is stored without storage")
                        })
                    })
                    .collect::<Result<Vec<u32>>>()
            })
            .transpose()?;
        let version = Version {
            generation_start: s,
            generation_bits: GENERATION_BITS,
            cut: self.copy.cut(),
            cover: c
                .into_iter()
                .map(|(level, last)| {
                    let st = self.state.stored[&(level, last)];
                    CoverEntry {
                        level,
                        last,
                        hash: st.hash,
                        m: st.m,
                    }
                })
                .collect(),
        };
        match m7 {
            Some(m7) => StorageVersion {
                version,
                m7,
                codes_from: self.storage.as_ref().and_then(|s| s.codes_from()),
            }
            .encode(),
            None => version.encode(),
        }
        .map(Some)
    }

    /// Writes the oldest head block into the copy, then its merges.
    fn finalize(&mut self, src: &mut dyn Source, out: &mut dyn Out) -> Result<()> {
        let d = self.head.remove(0);
        write_atomic(&diff_path(&self.dir, d.number), &d.encode()?)?;
        if let Some(side) = &self.storage {
            side.keep(d.number, &self.storage_head.remove(0))?;
        }
        src.finalize(d.number, d.hash)?;
        self.copy.commit(&d)?;
        self.window.push_back(d);
        while self.window.len() > 1 << HEAD_LEVELS {
            let old = self.window.pop_front().unwrap();
            let _ = std::fs::remove_file(diff_path(&self.dir, old.number));
        }
        self.merge(out)?;
        self.merge_storage(src, out)
    }

    /// The storage side of the merges that end at the copy's block, unless done, and the
    /// chunk counts of the slices stored without theirs (by a follower that published no
    /// storage), from it.
    fn merge_storage(&mut self, src: &mut dyn Source, out: &mut dyn Out) -> Result<()> {
        let (n, hash) = self.copy.block();
        let rules = self.rules(n);
        let Some(side) = &mut self.storage else {
            return Ok(());
        };
        // Where the slices stood before this block's.
        let (merged, merged_hash) = side.merged();
        if merged == n && merged_hash.is_none_or(|h| h == hash) {
            if self
                .state
                .stored
                .iter()
                .all(|((_, last), s)| *last > n || s.m7.is_some())
            {
                return Ok(());
            }
        } else {
            ensure!(
                merged + 1 == n,
                "state1 follow: the storage slices are at block {merged}, the copy at {n} \
                 ({hash})"
            );
            let lower = self
                .state
                .stored
                .iter()
                .find(|((_, last), s)| *last == n && s.hash == hash)
                .filter(|((level, _), _)| *level <= HEAD_LEVELS)
                .and_then(|(_, s)| s.m7);
            let tries = src.tries().context("state1 follow: no storage tries")?;
            let end = tries.view(n, hash)?;
            side.hand_over(n)?;
            let rules = side.rules_of(n, rules);
            // One sink for the records and the flush after them.
            let out = std::cell::RefCell::new(&mut *out);
            side.finalize(
                self.copy.cut(),
                n,
                hash,
                rules,
                lower,
                |_| true,
                &end,
                &mut |id, rec| out.borrow_mut().put(id, rec),
                || out.borrow_mut().flush(),
            )?;
        }
        for ((level, last), s) in &mut self.state.stored {
            if *last <= n && s.m7.is_none() {
                s.m7 = side.m7(*level, *last, &s.hash);
                // Now, not at the next version, which would need the count.
                ensure!(
                    s.m7.is_some() || !in_cover(*level, *last, self.copy.base(), n),
                    "state1 follow: the slice of level {level} that ends at block {last} has \
                     no storage: the backfill that reached block {merged} was run to a later \
                     one"
                );
            }
        }
        self.save()
    }

    /// The merges that end at the copy's block, then `merged` set to it.
    fn merge(&mut self, out: &mut dyn Out) -> Result<()> {
        let (n, hash) = self.copy.block();
        let (chain, cut, s) = (self.copy.chain(), self.copy.cut(), self.copy.base());
        let k0 = 1u64 << HEAD_LEVELS;
        // Only where a merge above reads it ([`read_at`]): not as the newer half of one that
        // does not fit here (and never will).
        if n.is_multiple_of(k0) && n - k0 >= s && fits(read_at(HEAD_LEVELS, n), s, HEAD_LEVELS + 1)
        {
            let range = self.diffs_from(n - k0 + 1)?;
            let range: Vec<&BlockDiff> = range.into_iter().filter(|d| d.number <= n).collect();
            sidecar::of_diffs(&side_path(&self.dir, HEAD_LEVELS, n), &range)?;
        }
        let mut level = HEAD_LEVELS + 1;
        while level <= versions::MAX_LEVEL && fits(n, s, level) {
            let half = 1u64 << (level - 1);
            let older = Sidecar::open(&side_path(&self.dir, level - 1, n - half))?;
            let newer = Sidecar::open(&side_path(&self.dir, level - 1, n))?;
            // A level's sidecar is kept where a merge above reads it ([`read_at`]); only the
            // highest level's slice is sent (a lower one lies inside it, and no cover reaches
            // it).
            let top = !(level < versions::MAX_LEVEL && fits(n, s, level + 1));
            if top {
                let hashes = sidecar::merged_hashes(&older, &newer, &self.copy)?;
                let copy = &self.copy;
                let m = slice::build_streamed(
                    chain,
                    cut,
                    level,
                    &hash,
                    self.rules(n),
                    &mut || Ok(Box::new(sidecar::merged_buckets(&older, &newer, copy))),
                    &hashes,
                    &mut |id, rec| out.put(id, rec),
                )?;
                out.flush()?;
                self.state
                    .stored
                    .insert((level, n), StoredSlice { hash, m, m7: None });
            }
            // The top level has no merge above it, so no sidecar; nor has a top slice that
            // would be the newer half of a merge that does not fit at this block (and never
            // will): only an older half is read later, by the merge 2^level blocks on.
            if level < versions::MAX_LEVEL && fits(read_at(level, n), s, level + 1) {
                sidecar::write_merged(
                    &side_path(&self.dir, level, n),
                    &older,
                    &newer,
                    &self.copy,
                    &self.copy,
                )?;
            }
            level += 1;
        }
        // What a final slice above holds is no longer a cover's, nor its sidecar. A head
        // slice prunes nothing: a reorganization can still drop it.
        let tops: Vec<(u8, u64)> = self
            .state
            .stored
            .keys()
            .copied()
            .filter(|(_, last)| *last <= n)
            .collect();
        self.state.stored.retain(|(l, last), _| {
            !tops
                .iter()
                .any(|(tl, tlast)| tl > l && *tlast >= *last && *tlast - (1u64 << tl) < *last)
        });
        self.state.merged = n;
        // The final block's own version: after a reorganization at `n` the versions hold
        // an orphan's too, under another root.
        if let Some(d) = self.window.back().filter(|d| d.number == n)
            && let Some(b) = self.state.versions.get(&(n, d.state_root))
        {
            self.state.finalized_version = Some((d.state_root, b.clone()));
        }
        self.state.versions.retain(|(b, _), _| *b > n);
        self.save()?;
        // The halves merged into a slice above.
        for l in HEAD_LEVELS..level - 1 {
            for last in [n - (1u64 << l), n] {
                let _ = std::fs::remove_file(side_path(&self.dir, l, last));
            }
        }
        Ok(())
    }
}
