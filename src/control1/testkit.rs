//! A chain made of contract storage alone, for the tests: blocks that set slots, served as the
//! follower and the readers ask a node; and Safes, proxies and owned contracts on it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result};

use super::OWNER;
use super::admin::ADMIN_SLOT;
use super::chain::{Block, Chain, Changes, Said, Transfers};
use super::detect::{Detector, Touched};
use super::follow::{Options, run};
use super::layout::Entry;
use super::safe::{SENTINEL, SINGLETON_SLOT, SINGLETONS, count_slot, owner_slot, threshold_slot};
use super::state::{Seed, State};
use super::verify::{IndexReader, Store};
use crate::addr::export::{ExportLog, ExportMeta};
use crate::sink::Sink;

type Slots = BTreeMap<(Address, B256), B256>;

/// Blocks by number, each with the whole state after it and what it changed.
#[derive(Clone, Default)]
pub struct TestChain {
    blocks: Vec<(Block, Slots, Changes)>,
    /// Per block, the owners its logs name.
    transfers: Vec<Transfers>,
    /// Contracts whose `owner()` the node does not run to its end.
    pub stuck: BTreeSet<Address>,
}

/// One block's writes.
#[derive(Default)]
pub struct Writes {
    slots: Vec<(Address, B256, B256)>,
    gone: Vec<Address>,
    transfers: Transfers,
}

pub fn word(n: u64) -> B256 {
    B256::from(U256::from(n))
}

/// A Safe's address, or an owner's: told apart by the first byte.
pub fn addr(kind: u8, n: u32) -> Address {
    let mut a = [kind; 20];
    a[1..5].copy_from_slice(&n.to_be_bytes());
    Address::from(a)
}

impl Writes {
    pub fn set(&mut self, a: Address, slot: B256, v: B256) -> &mut Self {
        self.slots.push((a, slot, v));
        self
    }

    /// Emits `OwnershipTransferred` to `owner` (`None`: zero).
    pub fn owned(&mut self, contract: Address, owner: Option<Address>) -> &mut Self {
        self.transfers.insert(contract, owner);
        self
    }

    /// Creates a proxy with an admin, or changes the admin.
    pub fn admin(&mut self, proxy: Address, admin: Address) -> &mut Self {
        self.set(proxy, ADMIN_SLOT, admin.into_word())
    }

    /// Creates a Safe on listed singleton `s`, without owners.
    pub fn proxy(&mut self, safe: Address, s: usize) -> &mut Self {
        self.set(safe, SINGLETON_SLOT, SINGLETONS[s].address.into_word())
    }

    /// Links `owners` as the list of `safe`, as `setup` does.
    pub fn owners(&mut self, safe: Address, owners: &[Address]) -> &mut Self {
        let mut at = SENTINEL;
        for o in owners {
            self.set(safe, owner_slot(&at), o.into_word());
            at = *o;
        }
        self.set(safe, owner_slot(&at), SENTINEL.into_word());
        self.set(safe, count_slot(), word(owners.len() as u64));
        self.set(safe, threshold_slot(), word(1))
    }

    /// `removeOwner(prev, owner)` of a Safe whose list goes `prev`, `owner`, `next`.
    pub fn remove(&mut self, safe: Address, prev: Address, owner: Address, next: Address) {
        self.set(safe, owner_slot(&prev), next.into_word());
        self.set(safe, owner_slot(&owner), B256::ZERO);
    }

    /// `addOwnerWithThreshold(owner)`: in front of `first`.
    pub fn add(&mut self, safe: Address, owner: Address, first: Address) {
        self.set(safe, owner_slot(&owner), first.into_word());
        self.set(safe, owner_slot(&SENTINEL), owner.into_word());
    }

    pub fn delete(&mut self, a: Address) {
        self.gone.push(a);
    }
}

impl TestChain {
    /// A chain of `blocks` blocks, 0 first; `write(n, w)` fills block `n`.
    pub fn new(blocks: u64, write: impl Fn(u64, &mut Writes)) -> Self {
        let mut chain = Self::default();
        for n in 0..blocks {
            let mut w = Writes::default();
            write(n, &mut w);
            chain.push(w);
        }
        chain
    }

    fn push(&mut self, w: Writes) {
        let number = self.blocks.len() as u64;
        let (parent, mut slots) = match self.blocks.last() {
            Some((b, s, _)) => (b.hash, s.clone()),
            None => (B256::ZERO, Slots::new()),
        };
        let mut changes = Changes::new();
        for a in &w.gone {
            slots.retain(|k, _| k.0 != *a);
            changes.entry(*a).or_default().gone = true;
        }
        for (a, slot, v) in &w.slots {
            let t: &mut Touched = changes.entry(*a).or_default();
            t.slots.insert(*slot);
            if *slot == SINGLETON_SLOT {
                t.slot0.insert(*v);
            }
            if v.is_zero() {
                slots.remove(&(*a, *slot));
            } else {
                slots.insert((*a, *slot), *v);
            }
        }
        let block = Block {
            number,
            hash: keccak256(format!("block {number}")),
            parent,
            timestamp: 1_700_000_000 + 12 * number,
        };
        self.blocks.push((block, slots, changes));
        self.transfers.push(w.transfers);
    }

    pub fn at(&self, n: u64) -> &Block {
        &self.blocks[n as usize].0
    }

    /// state1's storage database after block `n`, in `path`: the contracts by hash alone.
    pub fn storage_db(&self, path: &Path, n: u64) {
        use crate::state1::storage::{Changes, Store};
        let (block, slots, _) = &self.blocks[n as usize];
        let mut all = Changes::new();
        for ((c, slot), v) in slots {
            let v = U256::from_be_bytes(v.0).to_be_bytes_trimmed_vec();
            let c = all.entry(keccak256(c)).or_default();
            c.slots.insert(keccak256(slot), Some(v));
        }
        let store = Store::open(path, 1 << 24).unwrap();
        let layer = store.view(&[]).apply(&all).unwrap();
        store
            .commit_block(&layer, block.number, block.hash)
            .unwrap();
    }

    /// The owners named up to block `n`.
    fn owners(&self, n: u64) -> Transfers {
        let all = self.transfers[..=n as usize].iter().flatten();
        all.map(|(c, o)| (*c, *o)).collect()
    }

    /// Who controls what, and how, after block `n`, by the rules, read whole: what the index
    /// must say.
    pub async fn truth(&self, n: u64) -> BTreeSet<(Address, Entry)> {
        let (block, slots, _) = &self.blocks[n as usize];
        let contracts: BTreeSet<Address> = slots.keys().map(|k| k.0).collect();
        let mut out = BTreeSet::new();
        for contract in contracts {
            for d in Detector::ALL {
                let r = d
                    .read(|s| self.slot(block.hash, contract, s))
                    .await
                    .unwrap();
                let e = Entry {
                    contract,
                    kind: d.kind(),
                };
                out.extend(r.into_iter().flat_map(|r| r.controllers).map(|a| (a, e)));
            }
        }
        for (contract, o) in self.owners(n) {
            out.extend(o.map(|a| {
                (
                    a,
                    Entry {
                        contract,
                        kind: OWNER,
                    },
                )
            }));
        }
        out
    }

    /// A seeded state after block `n`, as `control seed` leaves it, in `dir`.
    pub async fn seed(&self, dir: &Path, n: u64) -> State {
        let (block, slots, _) = &self.blocks[n as usize];
        let mut s = State::create(dir, 1, block.number, block.hash).unwrap();
        let contracts: BTreeSet<Address> = slots.keys().map(|k| k.0).collect();
        let mut found = Vec::new();
        for c in &contracts {
            for d in Detector::ALL {
                let r = d
                    .read(|slot| self.slot(block.hash, *c, slot))
                    .await
                    .unwrap();
                found.extend(r.map(|r| (keccak256(c), d.kind(), r)));
            }
        }
        let resolve = Seed::Resolve {
            logs_from: 0,
            walk: None,
        };
        s.add_found(&found, resolve.clone()).unwrap();
        let all: Vec<Address> = contracts.into_iter().collect();
        s.resolve(&all, &self.owners(n), resolve).unwrap();
        assert_eq!(s.unresolved().unwrap(), (0, 0));
        s.save(|m| m.seed = Seed::Done { accepted: 0 }).unwrap();
        s
    }
}

impl Chain for TestChain {
    async fn finalized(&self) -> Result<u64> {
        Ok(self.blocks.len() as u64 - 1)
    }

    async fn block(&self, number: u64) -> Result<Block> {
        Ok(self.blocks.get(number as usize).context("no block")?.0)
    }

    async fn changes(&self, block: &Block) -> Result<Changes> {
        Ok(self.blocks[block.number as usize].2.clone())
    }

    async fn transfers(&self, block: &Block) -> Result<Transfers> {
        Ok(self.transfers[block.number as usize].clone())
    }

    /// As its events say.
    async fn owner(&self, at: B256, contract: Address) -> Result<Said> {
        if self.stuck.contains(&contract) {
            return Ok(Said::NotRun("out of gas".into()));
        }
        let n = self.blocks.iter().position(|b| b.0.hash == at);
        let owners = self.owners(n.context("no block of that hash")? as u64);
        let owner = owners.get(&contract).copied().flatten();
        Ok(owner.map_or(Said::Nothing, Said::Owner))
    }

    async fn slot(&self, at: B256, contract: Address, slot: B256) -> Result<B256> {
        let b = self
            .blocks
            .iter()
            .find(|b| b.0.hash == at)
            .context("no block of that hash")?;
        Ok(b.1.get(&(contract, slot)).copied().unwrap_or_default())
    }
}

pub fn key() -> PrivateKeySigner {
    PrivateKeySigner::from_bytes(&B256::repeat_byte(0x51)).unwrap()
}

/// An empty directory of this name.
pub fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("e2s-control1-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The export's sink, as `control follow --out` opens it.
pub fn sink(state: &State, out: &Path) -> Sink {
    let key = key();
    let meta = ExportMeta::for_dataset("control1", 1, key.address());
    let resume = state
        .meta()
        .target
        .as_ref()
        .and_then(|t| t.export_len)
        .or_else(|| crate::addr::export::unsaved(out).then_some(0));
    Sink::dir(ExportLog::open(out, &meta, resume).unwrap(), key)
}

/// Follows `chain` to `to` units into the export `out`.
pub async fn follow(chain: &TestChain, state: &mut State, out: &Path, to: u32, rebase: u32) {
    let s = sink(state, out);
    run(chain, state, &s, &options(to, rebase)).await.unwrap();
}

pub fn options(to: u32, rebase: u32) -> Options {
    Options {
        rebase_units: rebase,
        concurrency: 4,
        to_unit: Some(to),
        hours: std::time::Duration::from_secs(3600),
    }
}

pub fn reader(out: &Path) -> IndexReader {
    let (store, meta) = Store::export(out).unwrap();
    IndexReader {
        store,
        owner: meta.owner,
        chain_id: meta.chain_id,
    }
}
