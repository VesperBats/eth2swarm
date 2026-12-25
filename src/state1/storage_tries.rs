//! The follower's storage tries over the blocks it holds: the database at the finalized
//! block ([`super::storage`]) and a layer for each block above it, by hash. With slices on
//! ([`Tries::with_slices`]) each block's storage diff too ([`super::storage_diff`]).

use super::follow::Header;
use super::storage::{Changes, Layer, Store, View};
use super::storage_diff::{StorageDiff, block_diff};
use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

struct Above {
    number: u64,
    parent: B256,
    layer: Layer,
    diff: StorageDiff,
}

/// The blocks of one [`Group`], as many as a merge above the head levels spans at least.
const GROUP: u64 = 64;

/// The layers of [`GROUP`] blocks in a row as one, for views that hold them all: hundreds of
/// blocks wait above the database while a merge runs ([`super::merging`]), and a lookup asks
/// each layer.
struct Group {
    /// Its first block, and that one's parent.
    first: u64,
    parent: B256,
    layer: Layer,
}

pub struct Tries {
    /// Shared with a merge that runs beside the follower ([`super::merging`]).
    store: Arc<Store>,
    /// The blocks above the database's, by hash.
    layers: HashMap<B256, Above>,
    /// Groups of them, by the hash of their last block, whose number is a multiple of
    /// [`GROUP`].
    groups: HashMap<B256, Group>,
    /// Whether blocks' storage diffs are made, for slices with storage.
    slices: bool,
}

impl Tries {
    pub fn new(store: Store) -> Self {
        Self {
            store: Arc::new(store),
            layers: HashMap::new(),
            groups: HashMap::new(),
            slices: false,
        }
    }

    /// As [`Tries::new`], with a storage diff for each block: the database must hold the
    /// contracts' forms ([`Store::seed_forms`]).
    pub fn with_slices(store: Store) -> Result<Self> {
        ensure!(
            store.meta("forms")?.is_some(),
            "the storage database does not list the contracts' forms: run \
             state1-storage-backfill on it from the base block first"
        );
        Ok(Self {
            slices: true,
            ..Self::new(store)
        })
    }

    pub fn slices(&self) -> bool {
        self.slices
    }

    /// The database's block and its hash.
    pub fn at(&self) -> Result<(u64, B256)> {
        self.store.at()?.context("the storage has no block")
    }

    /// The database, for a reader on another thread: at [`Self::at`] until the next
    /// [`Self::finalize`].
    pub fn shared(&self) -> Arc<Store> {
        self.store.clone()
    }

    #[cfg(test)]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The layers from the database's block to block `number` (`hash`), oldest first.
    fn layers_to(&self, number: u64, hash: B256) -> Result<Vec<&Layer>> {
        let (base, base_hash) = self.at()?;
        let mut out = vec![];
        let (mut n, mut h) = (number, hash);
        while n > base {
            if let Some(g) = self.groups.get(&h).filter(|g| g.first > base) {
                out.push(&g.layer);
                (n, h) = (g.first - 1, g.parent);
                continue;
            }
            let a = self
                .layers
                .get(&h)
                .with_context(|| format!("state1 follow: no storage of block {n} ({h})"))?;
            ensure!(
                a.number == n,
                "state1 follow: the storage of {h} is of block {}",
                a.number
            );
            out.push(&a.layer);
            (n, h) = (n - 1, a.parent);
        }
        ensure!(
            n == base && h == base_hash,
            "state1 follow: block {number} is not on the storage's block {base}"
        );
        out.reverse();
        Ok(out)
    }

    /// The storage as of block `number` (`hash`): the database's, or one above it.
    pub fn view(&self, number: u64, hash: B256) -> Result<View<'_>> {
        Ok(self.store.view(&self.layers_to(number, hash)?))
    }

    /// The changed contracts' storage roots after block `h`: from a new layer over its
    /// parent's, or, for the database's own block (a stop between finalizing the storage
    /// and the copy), from the database.
    pub fn apply(&mut self, h: &Header, changes: &Changes) -> Result<BTreeMap<B256, B256>> {
        let (base, base_hash) = self.at()?;
        if h.number == base {
            ensure!(
                h.hash == base_hash,
                "state1 follow: block {} is not the storage's",
                h.number
            );
            let view = self.store.view(&[]);
            return changes
                .keys()
                .map(|k| Ok((*k, view.contract_root(k)?)))
                .collect();
        }
        let (layer, diff) = {
            let below = self.view(h.number - 1, h.parent)?;
            let mut layer = below.apply(changes)?;
            let diff = if self.slices {
                block_diff(&below, &mut layer, changes)?
            } else {
                StorageDiff::new()
            };
            (layer, diff)
        };
        let roots = layer.roots.clone();
        self.layers.insert(
            h.hash,
            Above {
                number: h.number,
                parent: h.parent,
                layer,
                diff,
            },
        );
        if h.number.is_multiple_of(GROUP) {
            self.group(h.number, h.hash);
        }
        Ok(roots)
    }

    /// Makes the group that ends at block `number` (`hash`), if all its blocks are above the
    /// database's.
    fn group(&mut self, number: u64, hash: B256) {
        let mut run = vec![];
        let mut h = hash;
        while run.len() < GROUP as usize {
            let Some(a) = self.layers.get(&h) else {
                return;
            };
            run.push(a);
            h = a.parent;
        }
        let mut layer = Layer::default();
        for a in run.iter().rev() {
            layer.take_over(&a.layer);
        }
        let first = number + 1 - GROUP;
        let parent = h;
        self.groups.insert(
            hash,
            Group {
                first,
                parent,
                layer,
            },
        );
    }

    /// The storage diff of a block above the database's; `None` for the database's own (it
    /// is among those kept on disk).
    pub fn diff(&self, hash: &B256) -> Option<&StorageDiff> {
        self.layers.get(hash).map(|a| &a.diff)
    }

    /// Writes the block's layer into the database; the layers it leaves behind (other
    /// forks) are dropped.
    pub fn finalize(&mut self, number: u64, hash: B256) -> Result<()> {
        match self.layers.remove(&hash) {
            Some(a) => {
                ensure!(
                    a.number == number,
                    "state1 follow: the storage of {hash} is of block {}",
                    a.number
                );
                self.store.commit_block(&a.layer, number, hash)?;
            }
            // Written before a stop.
            None => ensure!(
                self.store.at()? == Some((number, hash)),
                "state1 follow: no storage of the final block {number}"
            ),
        }
        self.layers.retain(|_, a| a.number > number);
        self.groups.retain(|_, g| g.first > number);
        Ok(())
    }
}
