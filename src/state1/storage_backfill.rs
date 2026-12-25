//! `ethswarm state1-storage-backfill`: the storage slices of the blocks from the base to
//! where a follower that published accounts only stands, so that it can publish storage from
//! there on (docs/state1-storage.md, *The follower*).
//!
//! It works on a copy of the storage database at the base block. The contracts' forms are
//! listed there first, by the base's rule; then each block is replayed from Erigon, and
//! [`StorageSlices`] merges the blocks' diffs as the follower does. Only the slices that the
//! cover of the last block (`to`) names are written: the versions before it are published
//! without storage and stay so, and a slice inside another of that cover is never read. The
//! codes the blocks brought are written too: each as a code record, or a small one in
//! the slices where a follower has begun to pack those ([`StorageSlices::pack_from`]).
//!
//! **Resuming** (the job rule, `.claude/agent/long-jobs.md`). The database and `slices.json`
//! each name the block they are at. The database may be behind (a commit that was not
//! durable, lost in a crash): the blocks between are replayed again without output. It is
//! ahead by one block at most: that block's slices are made then. A later run with a higher
//! `to` goes on from the last; a lower one is refused where the slices of its cover were
//! left out.

use super::code_stage::code_objects;
use super::follow::{Out, fits, read_at};
use super::storage::{Layer, Store, View};
use super::storage_diff::{Kept, block_diff};
use super::storage_replay::{Fetched, Hook, replay_with};
use super::storage_slices::StorageSlices;
use alloy::primitives::B256;
use alloy::providers::DynProvider;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::codes::is_packed;
use ethswarm_verify::state1::records::Cut;
use ethswarm_verify::state1::versions::MAX_LEVEL;
use std::collections::HashSet;

/// Whether the cover of block `to` names the slice of `level` that ends at `n`: the slice
/// above it, if there is one after base block `base`, ends after `to`. Nothing is above
/// [`MAX_LEVEL`].
pub(super) fn in_cover(level: u8, n: u64, base: u64, to: u64) -> bool {
    let above = read_at(level, n);
    level >= MAX_LEVEL || above > to || !fits(above, base, level + 1)
}

pub(super) struct Slices<'a> {
    side: &'a mut StorageSlices,
    out: &'a mut dyn Out,
    chain: u64,
    base: u64,
    to: u64,
    codes: HashSet<B256>,
}

impl<'a> Slices<'a> {
    /// The hook of a replay of `store` to block `to`, which goes on where the two stopped.
    /// Must run on a thread that may block (`out` waits for its sink).
    pub(super) fn start(
        store: &Store,
        side: &'a mut StorageSlices,
        (chain, base): (u64, u64),
        to: u64,
        out: &'a mut dyn Out,
    ) -> Result<Self> {
        side.check_not_handed()?;
        let (at, hash) = store.at()?.context("the storage has no block")?;
        let (merged, _) = side.merged();
        ensure!(
            at <= merged + 1 && merged <= to && at <= to,
            "the storage database is at block {at}, its slices at {merged}, --to is {to}"
        );
        // An earlier run to a later block wrote that block's cover, not this one's.
        if let Some((level, last)) = side.missing(to) {
            bail!(
                "the slice of level {level} that ends at block {last} was left out by an \
                 earlier run to a block after {to}: go on to that block, or start over from a \
                 copy at the base block"
            );
        }
        let mut hook = Self {
            side,
            out,
            chain,
            base,
            to,
            codes: HashSet::new(),
        };
        if at == merged + 1 {
            hook.finalize(store, at, hash)?;
        }
        Ok(hook)
    }

    /// The slices that end at block `n`, which the database is at.
    fn finalize(&mut self, store: &Store, n: u64, hash: B256) -> Result<()> {
        let (base, to) = (self.base, self.to);
        let out = std::cell::RefCell::new(&mut *self.out);
        let search = self.side.search(n);
        self.side.finalize(
            Cut::Mainnet,
            n,
            hash,
            search,
            None,
            |level| in_cover(level, n, base, to),
            &store.view(&[]),
            &mut |id, rec| out.borrow_mut().put(id, rec),
            || out.borrow_mut().flush(),
        )
    }
}

/// The replay runs in the runtime, and the sink waits on it: out of its context.
impl Hook for Slices<'_> {
    fn before(&mut self, below: &View, layer: &mut Layer, block: &Fetched) -> Result<()> {
        tokio::task::block_in_place(|| self.block(below, layer, block))
    }

    fn after(&mut self, store: &Store, block: &Fetched) -> Result<()> {
        if block.number <= self.side.merged().0 {
            return Ok(());
        }
        tokio::task::block_in_place(|| self.finalize(store, block.number, block.hash))
    }
}

impl Slices<'_> {
    /// The block's codes, and its storage diff, kept before the database takes the block.
    fn block(&mut self, below: &View, layer: &mut Layer, block: &Fetched) -> Result<()> {
        let mut kept = Kept {
            storage: block_diff(below, layer, &block.changes)?,
            ..Default::default()
        };
        if block.number <= self.side.merged().0 {
            return Ok(());
        }
        let packed = self.side.codes_from().is_some_and(|n| n <= block.number);
        for (hash, code) in &block.codes {
            if packed && is_packed(code) {
                kept.codes.insert(*hash, code.clone());
            } else if self.codes.insert(*hash) {
                let ((id, rec), chunks) = code_objects(self.chain, hash, code)?;
                for (address, wire) in chunks {
                    self.out.put_chunk(address, wire)?;
                }
                self.out.put(id, rec)?;
            }
        }
        self.out.flush()?;
        self.side.keep(block.number, &kept)
    }
}

/// Refuses a `to` after the chain's last final block.
pub fn check_final(to: u64, last: u64) -> Result<()> {
    ensure!(
        to <= last,
        "--to {to} is not final yet: the last final block is {last}"
    );
    Ok(())
}

/// Runs until block `to`, or a step's end after `hours`; returns whether it is at `to`.
/// Must run on a thread that may block (`out` waits for its sink).
#[allow(clippy::too_many_arguments)]
pub fn run(
    rt: &tokio::runtime::Handle,
    store: &Store,
    side: &mut StorageSlices,
    erigon: DynProvider,
    (chain, base): (u64, u64),
    to: u64,
    hours: f64,
    ahead: usize,
    out: &mut dyn Out,
) -> Result<bool> {
    let started = std::time::Instant::now();
    ensure!(
        store.meta("checked")? == Some(base),
        "the storage database has not passed state1-storage's root check at block {base}"
    );
    if store.meta("forms")?.is_none() {
        ensure!(
            store.block()? == Some(base),
            "the storage database is at {:?}, and the contracts' forms are not listed: they \
             are listed at the base block {base}",
            store.block()?
        );
        // One transaction: a stop starts it over (about 8 minutes on mainnet, 2026-12-22).
        let n = store.seed_forms()?;
        eprintln!(
            "storage backfill: {} large contracts listed",
            n.unwrap_or(0)
        );
    }
    ensure!(
        store.meta("forms")? == Some(base),
        "the contracts' forms were listed at another block than the base {base}"
    );
    let mut hook = Slices::start(store, side, (chain, base), to, out)?;
    let left = hours - started.elapsed().as_secs_f64() / 3600.0;
    rt.block_on(replay_with(store, erigon, to, left, ahead, true, &mut hook))
}
