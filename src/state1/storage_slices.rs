//! The storage side of the slices (docs/state1-storage.md, *Slices*), shared by the follower
//! ([`super::follow`]) and the backfill of the blocks before it: section 7, the contract
//! sections and section 8 (the small codes) of every aligned slice, from the blocks' storage
//! diffs and small codes ([`super::storage_diff`]) and the storage database at the slice's last block.
//!
//! It follows the account side's rules: slices of levels 0 to [`HEAD_LEVELS`] are built from
//! the blocks' diffs, those above merged from their halves when their last block is final.
//! A diff file is a slice's start state beside its end, so a merge needs no more than its
//! halves' files. Of the finalized blocks the last `2^HEAD_LEVELS` diffs are kept.
//!
//! In its directory: `diffs/<block>`, `sidecars/<level>-<last>`, and `slices.json`, the
//! finalized slices a cover may name with their section-7 chunk counts.

use super::follow::{HEAD_LEVELS, fits, read_at};
use super::merging::side_path;
use super::sidecar::Check;
use super::storage_backfill::in_cover;
use super::storage_diff::{self as sd, CodeStream, ContractDiff, DiffFile, Items, Kept, Stream};
use crate::addr::export::DirLock;
use crate::addr::io::write_atomic;
use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use ethswarm_verify::state1::codes::section8;
use ethswarm_verify::state1::records::Cut;
use ethswarm_verify::state1::slice::Rules;
use ethswarm_verify::state1::sslice::{EndState, Entry, Form, SliceOf, contract_change, section7};
use ethswarm_verify::state1::storage::{
    Place, Section7Body, decode_section7_below, key_prefix, section7_below_record,
};
use ethswarm_verify::state1::trie::nibbles;
use ethswarm_verify::state1::versions::MAX_LEVEL;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// Where the records go.
pub type Sink<'a> = dyn FnMut(B256, Vec<u8>) -> Result<()> + 'a;

/// A stored slice: its last block's hash and its section 7's chunk count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Built {
    pub level: u8,
    pub last: u64,
    pub hash: B256,
    pub m7: u32,
}

/// From which blocks on a writer of slices uses the switches: the inputs of [`Rules::at`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Switches {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cheapest_from: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_from: Option<u64>,
}

/// The rules all storage slices of a follower went by (issue 252): those of the backfill it
/// took over from up to block `handed`, its own after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Past {
    pub handed: u64,
    pub backfill: Switches,
    pub own: Switches,
}

impl Past {
    /// The rules of the storage slices that end at block `last`.
    pub fn rules(&self, last: u64) -> Rules {
        let s = if last <= self.handed {
            self.backfill
        } else {
            self.own
        };
        Rules::at(last, s.cheapest_from, s.reuse_from)
    }

    /// The blocks at which the rules may change.
    fn turns(&self) -> impl Iterator<Item = u64> {
        let (a, b) = (self.backfill, self.own);
        let from = [a.cheapest_from, a.reuse_from, b.cheapest_from, b.reuse_from];
        let after = self.handed.saturating_add(1);
        from.into_iter().flatten().chain([after])
    }
}

/// `slices.json`. A field this build does not know is refused, here and in [`Built`]: it may
/// name a switch the slices sent from here went by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    chain: u64,
    /// The base block, `S`.
    base: u64,
    /// The final block whose slices are all stored, and its hash.
    merged: u64,
    hash: Option<B256>,
    /// The stored slices up to it that no stored slice above holds.
    slices: Vec<Built>,
    /// The first block whose small codes go into the slices ([`StorageSlices::pack_from`]);
    /// none before the switch, when every code gets a code record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codes_from: Option<u64>,
    /// In a backfill, the first block whose slices take their chunk counts by
    /// `Search::Cheapest` ([`StorageSlices::take_cheapest_counts`]); a follower goes by its
    /// own, but for the blocks up to `handed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cheapest_from: Option<u64>,
    /// In a backfill, the first block whose slices leave out records by `Reuse::SamePath`
    /// ([`StorageSlices::reuse_held_nodes`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reuse_from: Option<u64>,
    /// The last block whose slices a backfill may have begun, once a follower wrote slices
    /// from here ([`StorageSlices::hand_over`]). No backfill goes on after that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handed: Option<u64>,
    /// The follower's past these slices are made again by ([`StorageSlices::make_like`]), in
    /// place of the two switches above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    like: Option<Past>,
    /// Whether every build that wrote here notes `handed`: one that does not drops this too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    notes_handed: bool,
}

pub struct StorageSlices {
    dir: PathBuf,
    state: State,
    /// The last finalized blocks' diffs, oldest first, at most `2^HEAD_LEVELS`.
    window: VecDeque<(u64, Kept)>,
    _lock: DirLock,
}

/// The highest level whose slice ends at `n` after the base `s`.
pub(super) fn top_level(n: u64, s: u64) -> Option<u8> {
    (0..=MAX_LEVEL).take_while(|l| fits(n, s, *l)).last()
}

impl StorageSlices {
    /// Opens the directory for base block `base` of `chain`, new or resumed.
    pub fn open(dir: &Path, chain: u64, base: u64) -> Result<Self> {
        // The follower's working copy names its files alike.
        ensure!(
            !["follow.json", "work.json"]
                .iter()
                .any(|f| dir.join(f).exists()),
            "{} is a follower's working directory: the storage slices need their own",
            dir.display()
        );
        for d in ["diffs", "sidecars"] {
            std::fs::create_dir_all(dir.join(d))?;
        }
        let lock = DirLock::acquire(dir, "slices.lock", "state1-follow or backfill")?;
        let path = dir.join("slices.json");
        let state: State = match std::fs::read(&path) {
            Ok(b) => {
                serde_json::from_slice(&b).with_context(|| format!("reading {}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                chain,
                base,
                merged: base,
                hash: None,
                slices: vec![],
                codes_from: None,
                cheapest_from: None,
                reuse_from: None,
                handed: None,
                like: None,
                notes_handed: true,
            },
            Err(e) => return Err(e.into()),
        };
        ensure!(
            (state.chain, state.base) == (chain, base),
            "{} is of chain {}, base block {}",
            path.display(),
            state.chain,
            state.base
        );
        let mut window = VecDeque::new();
        let low = state.merged.saturating_sub(1 << HEAD_LEVELS).max(base);
        for n in low + 1..=state.merged {
            window.push_back((n, sd::read(&dir.join("diffs").join(n.to_string()))?));
        }
        // A spool a stop left; none is written before this returns.
        for e in std::fs::read_dir(dir)?.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("entries")
                && name.ends_with(".tmp")
                && let Err(err) = std::fs::remove_file(e.path())
            {
                tracing::warn!(
                    "state1 storage: {} could not be removed: {err}",
                    e.path().display()
                );
            }
        }
        let s = Self {
            dir: dir.to_path_buf(),
            state,
            window,
            _lock: lock,
        };
        s.prune()?;
        Ok(s)
    }

    /// The final block whose slices are all stored, and its hash (none at the base).
    pub fn merged(&self) -> (u64, Option<B256>) {
        (self.state.merged, self.state.hash)
    }

    /// The first block whose small codes go into the slices, once they are packed.
    pub fn codes_from(&self) -> Option<u64> {
        self.state.codes_from
    }

    /// Packs the small codes from block `n` on, which no slice stored so far may reach, unless
    /// they are packed already. Kept for good: the slices from there on have section 8.
    pub fn pack_from(&mut self, n: u64) -> Result<()> {
        if self.state.codes_from.is_some() {
            return Ok(());
        }
        ensure!(
            n > self.state.merged,
            "state1 storage: small codes from block {n} on, after the slices up to block {}",
            self.state.merged
        );
        self.state.codes_from = Some(n);
        self.save()
    }

    /// The codes a diff file gets: none at all before the switch.
    fn packed<'a>(&self, codes: CodeStream<'a>) -> Option<CodeStream<'a>> {
        self.state.codes_from.map(|_| codes)
    }

    /// Takes the chunk counts of a backfill's slices by `Search::Cheapest` from the block
    /// after the next: a stop may have cut the next one's. On a directory that has the block
    /// already it changes nothing.
    pub fn take_cheapest_counts(&mut self) -> Result<()> {
        if self.state.cheapest_from.is_none() {
            self.check_switchable()?;
            self.state.cheapest_from = Some(self.state.merged + 2);
            self.save()?;
        }
        Ok(())
    }

    /// Leaves records out of a backfill's slices by `Reuse::SamePath`, from the same block on
    /// as [`Self::take_cheapest_counts`].
    pub fn reuse_held_nodes(&mut self) -> Result<()> {
        if self.state.reuse_from.is_none() {
            self.check_switchable()?;
            self.state.reuse_from = Some(self.state.merged + 2);
            self.save()?;
        }
        Ok(())
    }

    /// Refuses a switch where it could change slices already sent: in a directory a follower of
    /// a build that did not note it may have written from, and one made like a follower's.
    fn check_switchable(&self) -> Result<()> {
        ensure!(
            self.state.notes_handed,
            "{} is from an older build, and a state1-follow may have published from it: go on \
             there without the switch, or start over in a new directory",
            self.dir.display()
        );
        ensure!(
            self.state.like.is_none(),
            "{} is made by a follower's switches: it takes no other",
            self.dir.display()
        );
        Ok(())
    }

    /// Makes the slices by the rules a follower's went by, whose directory was lost: the same
    /// bytes again. In a new directory, or one made so before.
    pub fn make_like(&mut self, past: Past) -> Result<()> {
        if self.state.like == Some(past) {
            return Ok(());
        }
        let new = self.state.notes_handed && self.state.merged == self.state.base;
        ensure!(
            new || self.state.like.is_some(),
            "{} was begun without the follower's switches, or by an older build: start over in a \
             new directory",
            self.dir.display()
        );
        ensure!(
            self.agrees(&past),
            "the follower's switches are not those {} was begun by: start over in a new directory",
            self.dir.display()
        );
        self.state.like = Some(past);
        self.save()
    }

    /// Whether the slices up to the block after the last finished one, which may have been
    /// begun, went by the rules of `past`.
    pub fn agrees(&self, past: &Past) -> bool {
        let to = self.state.merged + 1;
        let mine = [self.state.cheapest_from, self.state.reuse_from];
        let like = self.state.like.iter().flat_map(Past::turns);
        let turns = past.turns().chain(like).chain(mine.into_iter().flatten());
        turns
            .chain([self.state.base + 1])
            .filter(|n| (self.state.base + 1..=to).contains(n))
            .all(|n| self.rules(n) == past.rules(n))
    }

    /// The last block whose slices go by a backfill's rules, and those, as a follower that
    /// takes the slices over now, or took them over, notes them.
    pub fn handover(&self) -> (u64, Switches) {
        if let Some(past) = &self.state.like {
            return (past.handed, past.backfill);
        }
        let switches = Switches {
            cheapest_from: self.state.cheapest_from,
            reuse_from: self.state.reuse_from,
        };
        let handed = self.state.handed.unwrap_or(self.state.merged + 1);
        (handed, switches)
    }

    /// Whether these are made again by a follower's past ([`Self::make_like`]).
    pub fn is_like(&self) -> bool {
        self.state.like.is_some()
    }

    /// Whether a follower has finished blocks here since it took the slices over.
    pub fn went_on(&self) -> bool {
        self.state.handed.is_some_and(|h| self.state.merged >= h)
    }

    /// Whether a follower has written slices from here.
    pub fn is_handed(&self) -> bool {
        self.state.handed.is_some()
    }

    /// Called before a follower writes the slices of block `n` from here. The first time, the
    /// block after the last whose slices are all stored may have been begun by a backfill, so
    /// its slices stay with the backfill's rules ([`Past`]). Refused, with nothing noted, if
    /// the cover of `n` names a slice that is not here.
    pub fn hand_over(&mut self, n: u64) -> Result<()> {
        if self.state.handed.is_none() {
            self.check_cover(n)?;
            self.state.handed = Some(self.state.merged + 1);
            self.save()?;
        }
        Ok(())
    }

    /// Refuses slices a follower cannot go on from at block `n`: a backfill to a later block
    /// left one of its cover out.
    pub fn check_cover(&self, n: u64) -> Result<()> {
        if let Some((level, last)) = self.missing(n) {
            anyhow::bail!(
                "state1 follow: the slice of level {level} that ends at block {last} has no \
                 storage: the backfill that reached block {} was run to a block after {n}",
                self.state.merged
            );
        }
        Ok(())
    }

    /// Refuses a backfill once a follower wrote slices from here: it may have sent some of
    /// the blocks above by its own rules, which a backfill does not know.
    pub fn check_not_handed(&self) -> Result<()> {
        ensure!(
            self.state.handed.is_none(),
            "a state1-follow may have published from {}: a backfill cannot go on there",
            self.dir.display()
        );
        Ok(())
    }

    /// A backfill's rules for a slice that ends at block `last`.
    pub fn rules(&self, last: u64) -> Rules {
        match &self.state.like {
            Some(past) => past.rules(last),
            None => Rules::at(last, self.state.cheapest_from, self.state.reuse_from),
        }
    }

    fn save(&self) -> Result<()> {
        write_atomic(
            &self.dir.join("slices.json"),
            &serde_json::to_vec(&self.state)?,
        )
    }

    /// The section-7 chunk count of a stored finalized slice.
    pub fn m7(&self, level: u8, last: u64, hash: &B256) -> Option<u32> {
        self.state
            .slices
            .iter()
            .find(|b| (b.level, b.last, b.hash) == (level, last, *hash))
            .map(|b| b.m7)
    }

    /// The first slice in the cover of block `to`, among those up to [`Self::merged`], that
    /// is not stored, as (level, last block): a backfill to a later block leaves out those
    /// that its own cover does not name.
    pub fn missing(&self, to: u64) -> Option<(u8, u64)> {
        let s = self.state.base;
        let stored: std::collections::BTreeSet<_> = self
            .state
            .slices
            .iter()
            .map(|b| (b.level, b.last))
            .collect();
        (s + 1..=self.state.merged.min(to))
            .filter_map(|n| Some((top_level(n, s)?, n)))
            .find(|(level, n)| in_cover(*level, *n, s, to) && !stored.contains(&(*level, *n)))
    }

    fn diff_path(&self, n: u64) -> PathBuf {
        self.dir.join("diffs").join(n.to_string())
    }

    fn side_path(&self, level: u8, last: u64) -> PathBuf {
        side_path(&self.dir, level, last)
    }

    /// Keeps the diff of block `n`, about to be final: called before the storage database
    /// takes the block, whose start state is gone after it.
    pub fn keep(&self, n: u64, diff: &Kept) -> Result<()> {
        sd::write(
            &self.diff_path(n),
            sd::stream(&diff.storage),
            self.packed(sd::code_stream(&diff.codes)),
        )
    }

    /// The diff kept for block `n`.
    pub fn kept(&self, n: u64) -> Result<Kept> {
        sd::read(&self.diff_path(n))
    }

    /// The slice of `level` that ends at block `last` (`hash`), from its blocks' diffs: the
    /// finalized ones here, and `head`, the blocks above them, oldest first. `end` is the
    /// storage at `last`. Returns its section 7's chunk count.
    #[allow(clippy::too_many_arguments)]
    pub fn slice(
        &self,
        cut: Cut,
        level: u8,
        last: u64,
        hash: &B256,
        rules: Rules,
        head: &[(u64, &Kept)],
        end: &dyn EndState,
        sink: &mut Sink,
    ) -> Result<u32> {
        let first = last + 1 - (1 << level);
        let range: Vec<(u64, &Kept)> = self
            .window
            .iter()
            .map(|(n, d)| (*n, d))
            .chain(head.iter().copied())
            .filter(|(n, _)| (first..=last).contains(n))
            .collect();
        ensure!(
            range.iter().map(|(n, _)| *n).eq(first..=last),
            "state1 storage: diffs missing among blocks {first} to {last}"
        );
        let diff = sd::union(range.iter().map(|(_, d)| &d.storage));
        let codes = sd::union_codes(range.iter().map(|(_, d)| &d.codes));
        let of = SliceOf {
            chain: self.state.chain,
            cut,
            level,
            hash,
            rules,
        };
        let packed = self.state.codes_from.is_some_and(|n| n <= last);
        let codes = packed.then(|| sd::code_stream(&codes));
        build(&self.dir, of, codes, sd::stream(&diff), end, sink)
    }

    /// Block `n` (`hash`) is final, its diff kept ([`Self::keep`]) and in the storage
    /// database, which `end` reads: the slices that end at it are merged, and stored
    /// (`flush` returns once every record is) where `emit` says so of the highest one. The
    /// follower stores all of those above the head levels; it stored the lower ones at the
    /// head (`lower`, their chunk count).
    #[allow(clippy::too_many_arguments)]
    pub fn finalize(
        &mut self,
        cut: Cut,
        n: u64,
        hash: B256,
        rules: Rules,
        lower: Option<u32>,
        emit: impl Fn(u8) -> bool,
        end: &dyn EndState,
        sink: &mut Sink,
        flush: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let merge = self.begin(cut, n, hash, rules, emit)?;
        let m7 = match merge.top {
            Some(level) if merge.emit && level <= HEAD_LEVELS && lower.is_none() => {
                Some(self.slice(cut, level, n, &hash, rules, &[], end, sink)?)
            }
            Some(level) if level <= HEAD_LEVELS => lower,
            _ => merge.run(end, &|| Ok(()), sink)?,
        };
        flush()?;
        self.complete(&merge, m7)
    }

    /// The first part of [`Self::finalize`]: takes block `n`'s diff among the kept ones and
    /// returns the merge of the slices that end there, which needs no more of `self` than its
    /// files. Head slices can be built ([`Self::slice`]) while it runs; what it makes counts
    /// from [`Self::complete`] on, and after a stop before that it is made again.
    pub fn begin(
        &mut self,
        cut: Cut,
        n: u64,
        hash: B256,
        rules: Rules,
        emit: impl Fn(u8) -> bool,
    ) -> Result<StorageMerge> {
        ensure!(
            n == self.state.merged + 1,
            "state1 storage: block {n} after block {}",
            self.state.merged
        );
        let s = self.state.base;
        self.window.push_back((n, self.kept(n)?));
        let low = n.saturating_sub(1 << HEAD_LEVELS);
        self.window.retain(|(b, _)| *b > low);
        let k0 = 1u64 << HEAD_LEVELS;
        if fits(n, s, HEAD_LEVELS) && fits(read_at(HEAD_LEVELS, n), s, HEAD_LEVELS + 1) {
            let range = || {
                let last = self.window.iter().filter(|(b, _)| *b > n - k0);
                last.map(|(_, d)| d)
            };
            let codes = sd::union_codes(range().map(|d| &d.codes));
            sd::write(
                &self.side_path(HEAD_LEVELS, n),
                sd::stream(&sd::union(range().map(|d| &d.storage))),
                self.packed(sd::code_stream(&codes)),
            )?;
        }
        let top = top_level(n, s);
        Ok(StorageMerge {
            dir: self.dir.clone(),
            chain: self.state.chain,
            cut,
            n,
            hash,
            rules,
            codes_from: self.state.codes_from,
            top,
            emit: top.is_some_and(emit),
        })
    }

    /// The last part of [`Self::finalize`], once every record of `merge` is stored: its top
    /// slice, of `m7` section-7 chunks, takes the place of those it holds.
    pub fn complete(&mut self, merge: &StorageMerge, m7: Option<u32>) -> Result<()> {
        let (n, hash) = (merge.n, merge.hash);
        ensure!(
            n == self.state.merged + 1,
            "state1 storage: the merge at block {n} is done after block {}",
            self.state.merged
        );
        if let Some(level) = merge.top {
            // What this slice holds is no longer a cover's.
            let first = n - (1 << level);
            self.state.slices.retain(|b| b.last <= first);
            if let Some(m7) = m7 {
                self.state.slices.push(Built {
                    level,
                    last: n,
                    hash,
                    m7,
                });
            }
        }
        self.state.merged = n;
        self.state.hash = Some(hash);
        self.save()?;
        // The block that left the window.
        if let Some(b) = n.checked_sub(1 << HEAD_LEVELS) {
            let _ = std::fs::remove_file(self.diff_path(b));
        }
        if merge.top.is_some_and(|t| t >= HEAD_LEVELS) {
            self.prune()?;
        }
        Ok(())
    }

    /// Removes the sidecars no merge after `merged` reads, and what a stop left half
    /// written: only clean-up, so a file that cannot go is logged.
    fn prune(&self) -> Result<()> {
        let (s, merged) = (self.state.base, self.state.merged);
        let dir = self.dir.join("sidecars");
        for e in std::fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))? {
            let Ok(e) = e else { continue };
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let stale = name.ends_with(".tmp")
                || name
                    .split_once('-')
                    .and_then(|(l, n)| Some((l.parse::<u8>().ok()?, n.parse::<u64>().ok()?)))
                    .is_some_and(|(level, last)| {
                        let at = read_at(level, last);
                        level >= MAX_LEVEL || at <= merged || !fits(at, s, level + 1)
                    });
            if stale && let Err(err) = std::fs::remove_file(e.path()) {
                tracing::warn!(
                    "state1 storage: {} could not be removed: {err}",
                    e.path().display()
                );
            }
        }
        Ok(())
    }
}

/// Writes one slice's section 8 (`codes`, once the small codes are packed), contract sections
/// and section 7. The entries of section 7, which is written last and reads them twice, wait in
/// a file of `dir`, one for each level: a merge may run beside a slice of the head's.
fn build(
    dir: &Path,
    of: SliceOf,
    codes: Option<CodeStream>,
    diffs: Stream,
    end: &dyn EndState,
    sink: &mut Sink,
) -> Result<u32> {
    if let Some(codes) = codes {
        section8(of.chain, of.level, of.hash, codes, sink)?;
    }
    let path = dir.join(format!("entries-{}.tmp", of.level));
    let mut spool = BufWriter::with_capacity(
        1 << 20,
        File::create(&path).with_context(|| format!("creating {}", path.display()))?,
    );
    for c in diffs {
        let (account, mut c): (B256, ContractDiff) = c?;
        // Removed in the slice, and created again with slots: a contract like any other.
        c.gone = c.gone && c.end == Form::Small && end.slots(&account, 0, 0)?.is_empty();
        if let Some(change) = contract_change(of, &c.delta(account), end, sink)? {
            let rec = spool_entry(&(account, change))?;
            spool.write_all(&u16::try_from(rec.len())?.to_be_bytes())?;
            spool.write_all(account.as_slice())?;
            spool.write_all(&rec)?;
        }
    }
    spool.into_inner().map_err(|e| e.into_error())?;
    let m = section7(of, &mut || read_spool(&path), sink)?;
    std::fs::remove_file(&path)?;
    Ok(m)
}

/// The merge of the storage sides of the slices that end at a final block
/// ([`StorageSlices::begin`]).
pub struct StorageMerge {
    dir: PathBuf,
    chain: u64,
    cut: Cut,
    n: u64,
    hash: B256,
    rules: Rules,
    /// The first block whose small codes are packed ([`StorageSlices::pack_from`]).
    codes_from: Option<u64>,
    /// The highest level that ends there.
    top: Option<u8>,
    /// Whether that one is stored.
    emit: bool,
}

impl StorageMerge {
    /// Writes the sidecars of the levels above the head's, each from its halves', and then
    /// the top slice, whose section-7 chunk count it returns (none if it is not stored, or
    /// one of the head's levels). `end` is the storage at the merge's block; `check` is asked
    /// all along, and its error ends the merge.
    pub fn run(&self, end: &dyn EndState, check: Check, sink: &mut Sink) -> Result<Option<u32>> {
        let Some(top) = self.top.filter(|t| *t > HEAD_LEVELS) else {
            return Ok(None);
        };
        for level in HEAD_LEVELS + 1..=top {
            let half = 1u64 << (level - 1);
            let older = DiffFile::open(&side_path(&self.dir, level - 1, self.n - half), check)?;
            let newer = DiffFile::open(&side_path(&self.dir, level - 1, self.n), check)?;
            sd::write(
                &side_path(&self.dir, level, self.n),
                checked(sd::merged(older.contracts(), newer.contracts()), check),
                self.codes_from
                    .map(|_| checked(sd::merged_codes(older.codes(), newer.codes()), check)),
            )?;
        }
        if !self.emit {
            return Ok(None);
        }
        let all = DiffFile::open(&side_path(&self.dir, top, self.n), check)?;
        let of = SliceOf {
            chain: self.chain,
            cut: self.cut,
            level: top,
            hash: &self.hash,
            rules: self.rules,
        };
        let packed = self.codes_from.is_some_and(|from| from <= self.n);
        let codes = packed.then(|| checked(all.codes(), check));
        build(
            &self.dir,
            of,
            codes,
            checked(all.contracts(), check),
            end,
            sink,
        )
        .map(Some)
    }
}

/// `items`, with `check` asked before each.
fn checked<'a, T: 'a>(items: Items<'a, T>, check: Check<'a>) -> Items<'a, T> {
    Box::new(items.map(move |c| check().and(c)))
}

/// Where a spooled entry says it lies: seven nibbles of its own account key.
fn spool_place(path: &[u8], prefix: u32) -> Place<'_> {
    Place::Below {
        cut: Cut::Mainnet,
        prefix,
        path,
    }
}

/// One section-7 entry's bytes in the spool: a section-7 record that holds it alone.
fn spool_entry(e: &Entry) -> Result<Vec<u8>> {
    let k = nibbles(&e.0);
    section7_below_record(
        &Section7Body::List(vec![e.clone()]),
        spool_place(&k[..7], key_prefix(&e.0, 23)?),
    )
}

fn read_spool<'a>(path: &Path) -> Result<Box<dyn Iterator<Item = Result<Entry>> + 'a>> {
    let f = File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut left = f.metadata()?.len();
    let mut r = BufReader::with_capacity(1 << 20, f);
    Ok(Box::new(std::iter::from_fn(move || {
        if left == 0 {
            return None;
        }
        let mut next = || -> Result<Entry> {
            let mut len = [0u8; 2];
            r.read_exact(&mut len)?;
            let mut account = [0u8; 32];
            r.read_exact(&mut account)?;
            let mut rec = vec![0u8; u16::from_be_bytes(len) as usize];
            r.read_exact(&mut rec)?;
            left -= 34 + rec.len() as u64;
            let account = B256::from(account);
            let k = nibbles(&account);
            match decode_section7_below(&rec, spool_place(&k[..7], key_prefix(&account, 23)?))? {
                Section7Body::List(mut l) if l.len() == 1 => Ok(l.pop().expect("one")),
                _ => anyhow::bail!("state1 storage: a spooled entry that is not one"),
            }
        };
        let e = next();
        if e.is_err() {
            left = 0;
        }
        Some(e)
    })))
}

/// The slices up to `n` as a map, for tests and reports.
impl StorageSlices {
    pub fn stored(&self) -> BTreeMap<(u8, u64), u32> {
        self.state
            .slices
            .iter()
            .map(|b| ((b.level, b.last), b.m7))
            .collect()
    }
}
