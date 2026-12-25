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
//! before it), its merges (`merged` lags the copy by at most one block; those above the head
//! levels are made beside the follower, [`super::merging`]), the head above the
//! copy (rebuilt from the source). Slices, merges and crowns come out the same from the same
//! blocks and the same switch blocks (`cheapest_from` and `reuse_from`, kept in this
//! directory); version and ready records do not (a version's cover depends on the merges
//! stored by then), so their bytes are kept in `follow.json` before they are sent, and sent
//! again as kept.

use super::code_stage::code_objects;
use super::disk::Disk;
use super::merging::{Job, Merged, Merging, Pace, side_path};
use super::sidecar;
use super::storage_backfill::in_cover;
use super::storage_diff::Kept;
use super::storage_slices::{Past, StorageSlices, Switches, top_level};
use super::storage_tries::Tries;
use super::work::{BlockDiff, Buckets, Edit, Index, Refs, View, cover, range_changes};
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
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Slices of levels 0 to this are built at the head from the diffs; above it, merged at
/// finalization. 64 blocks: the finalized lag is about that, so a head cover has at most a
/// few slices from below the finalized block.
pub const HEAD_LEVELS: u8 = 6;

/// The most blocks held above the copy while a merge runs: no block is finalized then, and
/// each block held takes memory (a few MB on mainnet), each 64 of them an entry of a
/// version's cover. The head waits for the merge there, about seven hours of blocks on; so does
/// one further behind the chain, which would only get there sooner.
pub const MAX_ABOVE: u64 = 2048;

/// How long one step sends a merge's records before it looks for a new block.
const MERGE_TURN: Duration = Duration::from_secs(1);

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
///
/// Read by a merge on its own thread too ([`super::merging`]), and not written meanwhile.
pub trait WorkCopy: Buckets + Refs + Send + Sync + 'static {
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
    /// The last block whose storage slices went by the rules of the backfill this follower took
    /// over from, and those: with the two blocks above, the rules of all its storage slices
    /// ([`Past`]), for a slices directory that is made again (issue 252). Set before the
    /// first such slice is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handed: Option<(u64, Switches)>,
    /// The highest block a slice was sent for: a restart forgets the head's slices, and a
    /// block without a version leaves no other trace.
    #[serde(default)]
    pub sent: u64,
}

impl FollowState {
    /// The rules of the storage slices, after those of a backfill as `handed` names them.
    fn past(&self, (handed, backfill): (u64, Switches)) -> Past {
        let own = Switches {
            cheapest_from: self.cheapest_from,
            reuse_from: self.reuse_from,
        };
        Past {
            handed,
            backfill,
            own,
        }
    }

    /// Whether a follower of a build that did not note `handed` published storage: before the
    /// switches, so by the first rules alone.
    fn published_unnoted(&self) -> bool {
        self.handed.is_none() && self.stored.values().any(|s| s.m7.is_some())
    }
}

/// `handed` of such a follower: every block since is its own.
const UNNOTED: (u64, Switches) = (
    0,
    Switches {
        cheapest_from: None,
        reuse_from: None,
    },
);

/// The rules all storage slices of the follower in `dir` went by, for a slices directory made
/// again ([`StorageSlices::make_like`]).
pub fn storage_past(dir: &Path) -> Result<Past> {
    let path = dir.join("follow.json");
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let state: FollowState =
        serde_json::from_slice(&bytes).with_context(|| format!("reading {}", path.display()))?;
    let unnoted = state.published_unnoted().then_some(UNNOTED);
    let noted = state
        .handed
        .or(unnoted)
        .with_context(|| format!("the follower in {} published no storage", dir.display()))?;
    Ok(state.past(noted))
}

/// The last block a slice may have been sent for, by what `state` names and the copy's block
/// `n` (its versions and slices too: a build before `sent` kept only those). A stop may have
/// come while the next block's was sent.
fn sent_to(state: &FollowState, n: u64) -> u64 {
    let versions = state.versions.keys().map(|(b, _)| *b);
    let stored = state.stored.keys().map(|(_, last)| *last);
    versions.chain(stored).fold(n.max(state.sent), u64::max) + 1
}

/// What [`FollowState::handed`] is to be over the slices of `side`. Refused where they, made
/// again after they were lost, went by other rules than those already sent: the same
/// identifiers would get other bytes.
pub(super) fn handover(
    state: &FollowState,
    side: &StorageSlices,
    unnoted: bool,
) -> Result<(u64, Switches)> {
    if side.is_handed() {
        if let Some(noted) = state.handed {
            return Ok(noted);
        }
        // By what switches another follower went on there is not known.
        ensure!(
            unnoted || !(side.went_on() || side.is_like()),
            "state1 follow: another follower has published from these storage slices, and this \
             one has published none"
        );
        return Ok(side.handover());
    }
    let Some(noted) = state.handed.or(unnoted.then_some(UNNOTED)) else {
        ensure!(
            !side.is_like(),
            "state1 follow: these storage slices were made for another follower"
        );
        return Ok(side.handover());
    };
    ensure!(
        side.agrees(&state.past(noted)),
        "state1 follow: this follower has published storage slices, and the ones it is given \
         were made again by other switches. Make them again in a new directory with \
         state1-storage-backfill --switches-of and this follower's working directory"
    );
    Ok(noted)
}

/// Whether the storage slices are done at the copy's block `(n, hash)`, or stand at the one
/// before it; an error anywhere else.
fn side_done(side: &StorageSlices, (n, hash): (u64, B256)) -> Result<bool> {
    let (merged, merged_hash) = side.merged();
    let done = merged == n && merged_hash.is_none_or(|h| h == hash);
    ensure!(
        done || merged + 1 == n,
        "state1 follow: the storage slices are at block {merged}, the copy at {n} ({hash})"
    );
    Ok(done)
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
    /// The merge at the copy's block, while it is made. Before `storage`, so dropped first: its
    /// thread writes in the directory that one's lock holds.
    merging: Option<Merging>,
    /// Shared with a merge that is under way.
    pub copy: Arc<C>,
    /// The blocks above the copy, oldest first.
    pub head: Vec<BlockDiff>,
    index: Index,
    /// The last finalized diffs, oldest first, at most `2^HEAD_LEVELS`.
    window: VecDeque<BlockDiff>,
    pub state: FollowState,
    /// [`FollowState::published_unnoted`], when it was opened.
    unnoted: bool,
    /// The last block a run before this one may have sent a slice for ([`sent_to`]).
    sent_to: u64,
    /// The storage side, if this follower publishes storage: its slices, and the storage
    /// diffs and small codes of the blocks in `head`.
    pub(super) storage: Option<StorageSlices>,
    storage_head: Vec<Kept>,
    /// The codes given a record in this run: many contracts share one.
    codes: std::collections::HashSet<B256>,
    /// How fast a merge's records are sent while the head goes on beside it.
    pub pace: Pace,
    /// How long one step sends them before it looks for a new block.
    pub(super) turn: Duration,
    /// [`MAX_ABOVE`], but in the tests.
    pub(super) max_above: u64,
    /// The chain's head when it was last asked for.
    chain: u64,
    /// Whether a node failed beside the merge when last asked.
    node_failed: bool,
    /// Whether the last step finalized a block: the head goes next.
    finalized_last: bool,
    /// Whether more blocks may wait: the last step added or dropped one, or there was none.
    more_blocks: bool,
}

fn write_state(dir: &Path, state: &FollowState) -> Result<()> {
    write_atomic(&dir.join("follow.json"), &serde_json::to_vec(state)?)
}

fn diff_path(dir: &Path, n: u64) -> PathBuf {
    dir.join("diffs").join(n.to_string())
}

impl<C: WorkCopy> Follower<C> {
    /// Opens the follower in `dir` over `copy`, sending again the version and ready records it
    /// kept. A merge a stop cut is redone by the first steps.
    ///
    /// With `storage`, the slices' storage sections of the blocks up to the copy's (or the
    /// one before it, when a stop came between), it publishes storage too; its source must
    /// have the tries.
    pub fn open(
        dir: &Path,
        copy: impl Into<Arc<C>>,
        storage: Option<StorageSlices>,
        out: &mut dyn Out,
    ) -> Result<Self> {
        let copy = copy.into();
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
        let unnoted = state.published_unnoted();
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
            index: Index::default(),
            window,
            state,
            unnoted,
            sent_to,
            storage,
            storage_head: vec![],
            codes: Default::default(),
            merging: None,
            pace: Pace::new(0),
            turn: MERGE_TURN,
            max_above: MAX_ABOVE,
            chain: 0,
            node_failed: false,
            finalized_last: false,
            more_blocks: true,
        };
        ensure!(
            f.state.merged == n || f.state.merged + 1 == n,
            "follow.json has merges up to {}, the copy is at {n}",
            f.state.merged
        );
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
    /// sent with packed codes: the head slices sent then would get other codes. Refused too,
    /// with nothing noted, over slices the first step would refuse: those at another block, or
    /// of a backfill to a later one, which may still go on.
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
        let (n, _) = self.copy.block();
        let side = self.storage.as_mut();
        let side = side.context("state1 follow: small codes are packed with the storage slices")?;
        // Slices this follower cannot go on from are refused before the switch is noted there: a
        // backfill may still go on in them, and must write code records.
        if side.codes_from().is_none() {
            side_done(side, self.copy.block())?;
            side.check_cover(n)?;
            handover(&self.state, side, self.unnoted)?;
        }
        side.pack_from(from)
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

    /// The rules of a storage slice that ends at block `n`, and of all those that end after it.
    /// Called before it is sent: notes here and with the storage slices that they are this
    /// follower's now.
    fn storage_rules(&mut self, n: u64) -> Result<Rules> {
        let side = self.storage.as_mut().context("no storage side")?;
        if !side.is_handed() || self.state.handed.is_none() {
            side.check_cover(n)?;
            let handed = handover(&self.state, side, self.unnoted)?;
            // There first: no backfill goes on after a stop between the two, and what is noted
            // here then says the same rules.
            side.hand_over(n)?;
            self.state.handed = Some(handed);
            write_state(&self.dir, &self.state)?;
        }
        let handed = self.state.handed.context("noted above")?;
        Ok(self.state.past(handed).rules(n))
    }

    fn save(&self) -> Result<()> {
        write_state(&self.dir, &self.state)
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
            buckets: &*self.copy,
            refs: &*self.copy,
            above: &self.head,
            index: Some(&self.index),
        }
    }

    /// The merge under way: the block it ends at, its records sent and the time since its
    /// start.
    pub fn merging(&self) -> Option<(u64, u64, Duration)> {
        let m = self.merging.as_ref()?;
        Some((m.last, m.sent, m.started.elapsed()))
    }

    /// Whether the head waits for the merge under way: where the chain's, as last seen, is more than
    /// [`MAX_ABOVE`] blocks above the copy, or where a new version could not name its slices.
    /// That is so when its cover is full, when the merge's account side was stored without
    /// the storage side (a stop between the two, by a build before issue 144), and when this
    /// follower took storage over and the slices the merge replaces have none.
    fn waits_for_merge(&self) -> bool {
        let Some(m) = &self.merging else {
            return false;
        };
        let stored = self.state.stored.keys().copied().collect();
        let full = cover(self.copy.base(), self.tip().0, &stored)
            .is_some_and(|c| c.len() >= versions::max_cover(self.storage.is_some()));
        let bare = |((_, last), s): (&(u8, u64), &StoredSlice)| *last <= m.last && s.m7.is_none();
        !m.accounts
            || self.chain > m.last + self.max_above
            || full
            || (self.storage.is_some() && self.state.stored.iter().any(bare))
    }

    /// One step toward the source: a block finalized, a block added at the head, a
    /// reorganization undone, or some of a merge's records sent. `false` when there was
    /// nothing to do.
    ///
    /// While a merge runs no block is finalized, and the head goes on. The blocks that became
    /// final meanwhile are then finalized in turn with the head's, so that it stays at the tip.
    pub fn step(&mut self, src: &mut dyn Source, out: &mut dyn Out) -> Result<bool> {
        if self.merging.is_none() {
            self.merge(src, out)?;
        }
        // Each block looked for beside the merge asks for the chain's head, below; here only a
        // start does. Once the head waits, it does so until the merge is done, and no node is
        // asked: one that is down does not end the merge.
        if self.merging.is_some() && self.chain == 0 && !self.waits_for_merge() {
            self.chain = self.asked(src.head())?.unwrap_or(0);
        }
        let waits = self.waits_for_merge();
        if let Some(m) = &mut self.merging {
            // A short turn while blocks wait to be added, and no pace while none can be.
            // A node that failed is left alone for longer: each try takes about as long.
            let turn = if self.more_blocks && !waits {
                self.turn / 20
            } else if std::mem::take(&mut self.node_failed) {
                self.turn * 15
            } else {
                self.turn
            };
            let pace = (!waits).then_some(&mut self.pace);
            let put = &mut |id, rec| out.put(id, rec);
            if let Some(done) = m.pump(Instant::now() + turn, pace, put)? {
                self.merged(done, out)?;
                return Ok(true);
            }
            if waits {
                return Ok(true);
            }
        }
        self.more_blocks = false;
        let (copy_n, _) = self.copy.block();
        let more = self.merging.is_none() && !self.head.is_empty() && src.finalized()? > copy_n;
        let head_first = std::mem::take(&mut self.finalized_last);
        if more && !head_first {
            // The block must still be the one the head holds.
            let h = src.header(copy_n + 1)?;
            if h.hash == self.head[0].hash {
                self.finalize(src, out)?;
                self.finalized_last = true;
                return Ok(true);
            }
        }
        let Some(head) = self.asked(src.head())? else {
            return Ok(true);
        };
        self.chain = head;
        if self.waits_for_merge() {
            return Ok(true);
        }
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
            if let Some(ours) = ours {
                let Some(theirs) = self.asked(src.header(probe))? else {
                    return Ok(true);
                };
                if theirs.hash != ours {
                    self.drop_tip()?;
                    self.more_blocks = true;
                    return Ok(true);
                }
            }
        }
        if head <= tip {
            // The merge's records, or the final block left for the next step.
            return Ok(self.merging.is_some() || (more && head_first));
        }
        let Some(h) = self.asked(src.header(tip + 1))? else {
            return Ok(true);
        };
        if h.parent == tip_hash {
            let Some(edits) = self.asked(src.changes(&h))? else {
                return Ok(true);
            };
            self.add(src, out, h, edits)?;
            self.more_blocks = true;
        } else if tip > copy_n {
            self.drop_tip()?;
            self.more_blocks = true;
        } else {
            bail!(
                "state1 follow: the source's block {} does not follow the working copy's \
                 finalized block {copy_n}",
                tip + 1
            );
        }
        Ok(true)
    }

    /// What a node answered. While a merge runs, which needs none, a failure is logged and
    /// means no new block for now (`None`): it would lose the merge. Any failure of the source,
    /// a lasting one too: that ends the follower once the merge is stored.
    fn asked<T>(&mut self, answer: Result<T>) -> Result<Option<T>> {
        match answer {
            Err(e) if self.merging.is_some() => {
                tracing::warn!("state1 follow: no new block beside the merge: {e:#}");
                self.node_failed = true;
                Ok(None)
            }
            answer => {
                self.node_failed = false;
                answer.map(Some)
            }
        }
    }

    /// A reorganization: drops the newest head block and the head slices that end at it.
    fn drop_tip(&mut self) -> Result<()> {
        let d = self.head.pop().expect("a head block");
        self.index.remove(&d, false);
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

    /// Adds block `h`, which changed `edits`.
    fn add(
        &mut self,
        src: &mut dyn Source,
        out: &mut dyn Out,
        h: Header,
        edits: Vec<(B256, Edit)>,
    ) -> Result<()> {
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
        self.index.push(&d);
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
            let m7 = match self.storage.is_some() {
                false => None,
                true => {
                    let rules = self.storage_rules(n)?;
                    let side = self.storage.as_ref().context("no storage side")?;
                    let above: Vec<(u64, &Kept)> = self
                        .head
                        .iter()
                        .map(|d| d.number)
                        .zip(&self.storage_head)
                        .collect();
                    let tries = src.tries().context("state1 follow: no storage tries")?;
                    let end = tries.view(n, h.hash)?;
                    Some(side.slice(
                        cut,
                        level,
                        n,
                        &h.hash,
                        rules,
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
        self.index.remove(&d, true);
        write_atomic(&diff_path(&self.dir, d.number), &d.encode()?)?;
        if let Some(side) = &self.storage {
            side.keep(d.number, &self.storage_head.remove(0))?;
        }
        src.finalize(d.number, d.hash)?;
        Arc::get_mut(&mut self.copy)
            .context("state1 follow: a merge still reads the working copy")?
            .commit(&d)?;
        self.window.push_back(d);
        while self.window.len() > 1 << HEAD_LEVELS {
            let old = self.window.pop_front().unwrap();
            let _ = std::fs::remove_file(diff_path(&self.dir, old.number));
        }
        self.merge(src, out)
    }

    /// The merges that end at the copy's block, unless they are done: made here where none is
    /// above the head levels, else begun on a thread of their own ([`Merging`]), whose records
    /// the next steps send.
    fn merge(&mut self, src: &mut dyn Source, out: &mut dyn Out) -> Result<()> {
        let (n, hash) = self.copy.block();
        let accounts = self.state.merged < n;
        let storage = match &self.storage {
            None => false,
            Some(side) => !side_done(side, (n, hash))?,
        };
        let top = top_level(n, self.copy.base()).filter(|t| *t > HEAD_LEVELS);
        if accounts {
            self.halves_of_head()?;
        }
        let Some(top) = top.filter(|_| accounts || storage) else {
            if accounts {
                self.merged_accounts(None)?;
            }
            if storage {
                self.finalize_storage(src, out)?;
            }
            return self.storage_counts();
        };
        let rules = self.rules(n);
        let storage = match storage {
            true => {
                let rules = self.storage_rules(n)?;
                let side = self.storage.as_mut().context("no storage side")?;
                let tries = src.tries().context("state1 follow: no storage tries")?;
                ensure!(
                    tries.at()? == (n, hash),
                    "state1 follow: the storage is not at block {n} ({hash})"
                );
                let merge = side.begin(self.copy.cut(), n, hash, rules, |_| true)?;
                Some((merge, tries.shared()))
            }
            false => None,
        };
        self.merging = Some(Merging::start(Job {
            dir: self.dir.clone(),
            copy: self.copy.clone(),
            top,
            rules,
            accounts,
            storage,
        })?);
        Ok(())
    }

    /// A merge's records are all handed to `out`: once they are stored, its slices take the
    /// place of those they hold. The storage side first: a stop between the two leaves the
    /// account side to be made again, with the slices below it still named.
    fn merged(&mut self, done: Merged, out: &mut dyn Out) -> Result<()> {
        out.flush()?;
        self.merging = None;
        if let (Some(side), Some((merge, m7))) = (&mut self.storage, &done.storage) {
            side.complete(merge, *m7)?;
        }
        if let Some(m) = done.accounts {
            self.merged_accounts(Some((done.top, m)))?;
        }
        self.storage_counts()
    }

    /// The storage side of the copy's block where no slice above the head levels ends at it.
    fn finalize_storage(&mut self, src: &mut dyn Source, out: &mut dyn Out) -> Result<()> {
        let (n, hash) = self.copy.block();
        let rules = self.storage_rules(n)?;
        let side = self.storage.as_mut().context("no storage side")?;
        let lower = self
            .state
            .stored
            .iter()
            .find(|((_, last), s)| *last == n && s.hash == hash)
            .filter(|((level, _), _)| *level <= HEAD_LEVELS)
            .and_then(|(_, s)| s.m7);
        let tries = src.tries().context("state1 follow: no storage tries")?;
        let end = tries.view(n, hash)?;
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
        )
    }

    /// The storage chunk counts of the final slices stored without theirs (merged just now, or
    /// by a follower that published no storage), from the storage side.
    fn storage_counts(&mut self) -> Result<()> {
        let (n, _) = self.copy.block();
        let Some(side) = &self.storage else {
            return Ok(());
        };
        let merged = side.merged().0;
        let mut changed = false;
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
                changed |= s.m7.is_some();
            }
        }
        // Not before `handed` is noted: on disk they tell a follower that did not note it. The
        // next block's save has both.
        if changed && self.state.handed.is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// The sidecar of the head's highest level that ends at the copy's block, from the
    /// blocks' diffs: only where a merge above reads it ([`read_at`]), not as the newer half
    /// of one that does not fit here (and never will).
    fn halves_of_head(&self) -> Result<()> {
        let (n, _) = self.copy.block();
        let s = self.copy.base();
        let k0 = 1u64 << HEAD_LEVELS;
        if n.is_multiple_of(k0) && n - k0 >= s && fits(read_at(HEAD_LEVELS, n), s, HEAD_LEVELS + 1)
        {
            let range = self.diffs_from(n - k0 + 1)?;
            let range: Vec<&BlockDiff> = range.into_iter().filter(|d| d.number <= n).collect();
            sidecar::of_diffs(&side_path(&self.dir, HEAD_LEVELS, n), &range)?;
        }
        Ok(())
    }

    /// The account side of the copy's block is done: `merged` set to it, with the slice
    /// merged there, if one was (its level and chunk counts).
    fn merged_accounts(&mut self, top: Option<(u8, [u32; 5])>) -> Result<()> {
        let (n, hash) = self.copy.block();
        if let Some((level, m)) = top {
            self.state
                .stored
                .insert((level, n), StoredSlice { hash, m, m7: None });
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
        for l in HEAD_LEVELS..top.map_or(HEAD_LEVELS, |(level, _)| level) {
            for last in [n - (1u64 << l), n] {
                let _ = std::fs::remove_file(side_path(&self.dir, l, last));
            }
        }
        Ok(())
    }
}
