//! The importer's state (`docs/control-index.md`, "The state"): every contract of a covered
//! kind with its controllers, and for each pair the unit its run of control began in. Every
//! base and slice is written from it, so a stopped run writes the same bytes again. One redb
//! database, `control1.redb` in the state directory; a unit is one transaction.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use alloy::primitives::{Address, B256, keccak256};
use anyhow::{Context, Result, bail, ensure};
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use serde::{Deserialize, Serialize};

use super::KindRule;
use super::build::Take;
use super::chain::Transfers;
use super::detect::{Reading, Standing, one};
use super::layout::Entry;

/// Contract ‖ kind → standing ‖ (controller ‖ start u32) in the contract's own order.
const CONTRACTS: TableDefinition<&[u8; 21], &[u8]> = TableDefinition::new("contracts");
/// Controller hash ‖ contract ‖ kind → start.
const PAIRS: TableDefinition<&[u8; 53], u32> = TableDefinition::new("pairs");
/// Start ‖ controller hash ‖ contract ‖ kind.
const STARTS: TableDefinition<&[u8; 57], ()> = TableDefinition::new("starts");
/// Account key ‖ kind → standing ‖ controllers: contracts found in the storage database
/// whose address is not known yet.
const FOUND: TableDefinition<&[u8; 33], &[u8]> = TableDefinition::new("found");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

const FILE: &str = "control1.redb";
const VERSION: u32 = 1;

/// The start of a pair that held when the state began: before every unit a slice can cover.
pub const SINCE_SEED: u32 = 0;

/// How far the seed got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Seed {
    /// Reading the storage database; the next account key.
    Scan(B256),
    /// Looking for the addresses.
    Resolve {
        /// The next block whose logs are read.
        logs_from: u64,
        /// The next address of the walk over all accounts, once one was asked for; `None`
        /// inside: it is through.
        walk: Option<Option<Address>>,
    },
    /// Done, with this many contracts left out by the owner's leave (`--accept-unresolved`).
    Done { accepted: u64 },
}

/// The head of the units reached, decided with them: what is published for them, now or by a
/// later run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Units of the first head.
    pub first: u32,
    /// The base of this head.
    pub base: u32,
    /// The record, as it is put.
    pub head: Vec<u8>,
}

/// Where the index is published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub owner: Address,
    /// Into an export directory, not a node.
    pub export: bool,
    /// The first record may have been put.
    pub begun: bool,
    pub export_len: Option<u64>,
    pub batches: Vec<B256>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    version: u32,
    pub chain_id: u64,
    /// (kind, rule), as the bases and heads state them.
    kinds: Vec<(u8, u16)>,
    /// The block the state is of.
    pub block: u64,
    pub hash: B256,
    pub seed: Seed,
    /// Which pass over the logs and the accounts this is (`--pass`).
    pub pass: u32,
    /// The first block a pass read (`--logs-from`; `None` before the first one): an owner
    /// named only before it is missing, and not counted.
    #[serde(default)]
    pub logs_since: Option<u64>,
    pub plan: Option<Plan>,
    /// Units of the last head published.
    pub published: Option<u32>,
    pub target: Option<Target>,
}

impl Meta {
    /// The block the logs were read from, if that was not the chain's start: a trial's state.
    pub fn late_logs(&self) -> Option<u64> {
        self.logs_since.filter(|n| *n > 0)
    }

    pub fn kinds(&self) -> Vec<KindRule> {
        self.kinds
            .iter()
            .map(|&(kind, rule)| KindRule { kind, rule })
            .collect()
    }

    /// The complete units, if the state is at the end of one.
    pub fn units(&self) -> Option<u32> {
        let n = self.block + 1;
        n.is_multiple_of(crate::addr::layout::UNIT_BLOCKS)
            .then_some((n / crate::addr::layout::UNIT_BLOCKS) as u32)
    }
}

/// A contract as the state keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub standing: Standing,
    /// Controllers in the contract's order, each with the unit its run began in.
    pub controllers: Vec<(Address, u32)>,
}

impl Row {
    pub fn reading(&self) -> Reading {
        Reading {
            standing: self.standing,
            controllers: self.controllers.iter().map(|c| c.0).collect(),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = vec![self.standing as u8];
        for (a, start) in &self.controllers {
            out.extend_from_slice(a.as_slice());
            out.extend(start.to_be_bytes());
        }
        out
    }

    fn decode(b: &[u8]) -> Result<Self> {
        ensure!(b.len() % 24 == 1, "a contract row of {} bytes", b.len());
        Ok(Self {
            standing: Standing::from_u8(b[0]).context("a contract's standing")?,
            controllers: b[1..]
                .chunks(24)
                .map(|c| {
                    (
                        Address::from_slice(&c[..20]),
                        u32::from_be_bytes(c[20..].try_into().expect("4")),
                    )
                })
                .collect(),
        })
    }
}

fn entry_key(e: &Entry) -> [u8; 21] {
    let mut k = [0u8; 21];
    k[..20].copy_from_slice(e.contract.as_slice());
    k[20] = e.kind;
    k
}

fn entry_of(k: &[u8]) -> Entry {
    Entry {
        contract: Address::from_slice(&k[..20]),
        kind: k[20],
    }
}

fn pair_key(controller: &Address, e: &Entry) -> [u8; 53] {
    let mut k = [0u8; 53];
    k[..32].copy_from_slice(keccak256(controller).as_slice());
    k[32..].copy_from_slice(&entry_key(e));
    k
}

fn start_key(start: u32, pair: &[u8; 53]) -> [u8; 57] {
    let mut k = [0u8; 57];
    k[..4].copy_from_slice(&start.to_be_bytes());
    k[4..].copy_from_slice(pair);
    k
}

fn found_key(account: &B256, kind: u8) -> [u8; 33] {
    let mut k = [0u8; 33];
    k[..32].copy_from_slice(account.as_slice());
    k[32] = kind;
    k
}

/// Counts for `control stats`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    /// Contracts with controllers, by kind.
    pub kinds: BTreeMap<u8, u64>,
    pub whole: u64,
    pub broken: u64,
    pub not_set_up: u64,
    pub pairs: u64,
    /// Contracts without an address, and those of them with controllers.
    pub unresolved: u64,
    pub unresolved_whole: u64,
}

/// Cheap to clone: a clone reads the same database, for the thread that builds a part.
#[derive(Clone)]
pub struct State {
    db: Arc<Database>,
    meta: Meta,
}

/// The tables of one transaction that changes contracts.
struct Tables<'t> {
    contracts: redb::Table<'t, &'static [u8; 21], &'static [u8]>,
    pairs: redb::Table<'t, &'static [u8; 53], u32>,
    starts: redb::Table<'t, &'static [u8; 57], ()>,
    found: redb::Table<'t, &'static [u8; 33], &'static [u8]>,
}

impl<'t> Tables<'t> {
    fn open(w: &'t redb::WriteTransaction) -> Result<Self> {
        Ok(Self {
            contracts: w.open_table(CONTRACTS)?,
            pairs: w.open_table(PAIRS)?,
            starts: w.open_table(STARTS)?,
            found: w.open_table(FOUND)?,
        })
    }

    fn row(&self, e: &Entry) -> Result<Option<Row>> {
        self.contracts
            .get(&entry_key(e))?
            .map(|v| Row::decode(v.value()))
            .transpose()
    }

    /// Makes contract `e` what `new` says (`None`: not one of its kind). A controller it had
    /// keeps its start; a new one gets `start`.
    fn set(&mut self, e: &Entry, new: Option<&Reading>, start: u32) -> Result<()> {
        let old = self.row(e)?;
        let had = |a: &Address| {
            old.iter()
                .flat_map(|r| &r.controllers)
                .find(|c| c.0 == *a)
                .map(|c| c.1)
        };
        let row = new.map(|n| Row {
            standing: n.standing,
            controllers: n
                .controllers
                .iter()
                .map(|a| (*a, had(a).unwrap_or(start)))
                .collect(),
        });
        for (a, s) in old.iter().flat_map(|r| &r.controllers) {
            let k = pair_key(a, e);
            self.pairs.remove(&k)?;
            self.starts.remove(&start_key(*s, &k))?;
        }
        for (a, s) in row.iter().flat_map(|r| &r.controllers) {
            let k = pair_key(a, e);
            ensure!(
                self.pairs.insert(&k, s)?.is_none(),
                "{a} controls {} twice",
                e.contract
            );
            self.starts.insert(&start_key(*s, &k), ())?;
        }
        match row {
            Some(r) => self
                .contracts
                .insert(&entry_key(e), r.encode().as_slice())?,
            None => self.contracts.remove(&entry_key(e))?,
        };
        Ok(())
    }

    /// Gives `contract` its address if it was found without one: from then on it is known,
    /// as it was when the state began.
    fn resolve(&mut self, contract: &Address, kind: u8) -> Result<bool> {
        let Some(found) = self
            .found
            .remove(&found_key(&keccak256(contract), kind))?
            .map(|v| Row::decode(v.value()))
            .transpose()?
        else {
            return Ok(false);
        };
        self.set(
            &Entry {
                contract: *contract,
                kind,
            },
            Some(&found.reading()),
            SINCE_SEED,
        )?;
        Ok(true)
    }
}

/// What the state holds of the contracts whose ownership passed on.
pub fn owned(t: &Transfers) -> impl Iterator<Item = (Entry, Option<Reading>)> + '_ {
    t.iter().map(|(contract, owner)| {
        let e = Entry {
            contract: *contract,
            kind: super::OWNER,
        };
        (e, owner.map(one))
    })
}

fn put_meta(w: &redb::WriteTransaction, meta: &Meta) -> Result<()> {
    w.open_table(META)?
        .insert("state", serde_json::to_vec(meta)?.as_slice())?;
    Ok(())
}

impl State {
    fn database(dir: &Path) -> Result<Database> {
        let path = dir.join(FILE);
        let db = Database::builder()
            .set_cache_size(256 << 20)
            .create(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        Ok(db)
    }

    /// The state in `dir`, or `None` where none was begun.
    pub fn open(dir: &Path) -> Result<Option<Self>> {
        if !dir.join(FILE).exists() {
            return Ok(None);
        }
        let db = Self::database(dir)?;
        let r = db.begin_read()?;
        let raw = match r.open_table(META) {
            Ok(t) => t.get("state")?.map(|v| v.value().to_vec()),
            // Stopped before its first transaction.
            Err(redb::TableError::TableDoesNotExist(_)) => None,
            Err(e) => return Err(e.into()),
        };
        drop(r);
        let Some(raw) = raw else { return Ok(None) };
        let meta: Meta = serde_json::from_slice(&raw).context("the state's own record")?;
        ensure!(
            meta.version == VERSION,
            "a state of version {}, this build reads {VERSION}",
            meta.version
        );
        ensure!(
            meta.kinds() == super::detect::kinds(),
            "the state covers {:?}, this build finds {:?}: another kind or rule needs a new \
             state and a new base (docs/control-index.md, \"Kinds and rules\")",
            meta.kinds(),
            super::detect::kinds()
        );
        Ok(Some(Self {
            db: Arc::new(db),
            meta,
        }))
    }

    /// A new state in `dir`, of block `block`: empty, to be seeded.
    pub fn create(dir: &Path, chain_id: u64, block: u64, hash: B256) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        ensure!(
            Self::open(dir)?.is_none(),
            "{} holds a state already",
            dir.display()
        );
        let meta = Meta {
            version: VERSION,
            chain_id,
            kinds: super::detect::kinds()
                .iter()
                .map(|k| (k.kind, k.rule))
                .collect(),
            block,
            hash,
            seed: Seed::Scan(B256::ZERO),
            pass: 1,
            logs_since: None,
            plan: None,
            published: None,
            target: None,
        };
        let db = Self::database(dir)?;
        let w = db.begin_write()?;
        Tables::open(&w)?;
        put_meta(&w, &meta)?;
        w.commit()?;
        Ok(Self {
            db: Arc::new(db),
            meta,
        })
    }

    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    /// Saves a change of the state's own record alone.
    pub fn save(&mut self, change: impl FnOnce(&mut Meta)) -> Result<()> {
        let mut meta = self.meta.clone();
        change(&mut meta);
        let w = self.db.begin_write()?;
        put_meta(&w, &meta)?;
        w.commit()?;
        self.meta = meta;
        Ok(())
    }

    /// Adds contracts of the storage database, found by account key, and moves the scan on.
    pub fn add_found(&mut self, found: &[(B256, u8, Reading)], seed: Seed) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(FOUND)?;
            for (key, kind, r) in found {
                let row = Row {
                    standing: r.standing,
                    controllers: r.controllers.iter().map(|a| (*a, SINCE_SEED)).collect(),
                };
                t.insert(&found_key(key, *kind), row.encode().as_slice())?;
            }
        }
        let meta = Meta {
            seed,
            ..self.meta.clone()
        };
        put_meta(&w, &meta)?;
        w.commit()?;
        self.meta = meta;
        Ok(())
    }

    /// Gives those of `candidates` that are found contracts their address, takes the owners
    /// the logs name, and moves the seed on. Returns how many were found contracts.
    pub fn resolve(
        &mut self,
        candidates: &[Address],
        owners: &Transfers,
        seed: Seed,
    ) -> Result<u64> {
        let w = self.db.begin_write()?;
        let mut n = 0;
        {
            let mut t = Tables::open(&w)?;
            for a in candidates {
                for k in &self.meta.kinds {
                    n += u64::from(t.resolve(a, k.0)?);
                }
            }
            for (e, r) in owned(owners) {
                t.set(&e, r.as_ref(), SINCE_SEED)?;
            }
        }
        let meta = Meta {
            seed,
            ..self.meta.clone()
        };
        put_meta(&w, &meta)?;
        w.commit()?;
        self.meta = meta;
        Ok(n)
    }

    /// Which of `accounts` were found without an address, by kind.
    pub fn found(&self, accounts: &[Address], kind: u8) -> Result<Vec<Option<Row>>> {
        let r = self.db.begin_read()?;
        let t = r.open_table(FOUND)?;
        if t.is_empty()? {
            return Ok(vec![None; accounts.len()]);
        }
        accounts
            .iter()
            .map(|a| {
                t.get(&found_key(&keccak256(a), kind))?
                    .map(|v| Row::decode(v.value()))
                    .transpose()
            })
            .collect()
    }

    /// Contracts of `kind`, in the order asked for.
    pub fn rows(&self, contracts: &[Address], kind: u8) -> Result<Vec<Option<Row>>> {
        let r = self.db.begin_read()?;
        let t = r.open_table(CONTRACTS)?;
        contracts
            .iter()
            .map(|a| {
                t.get(&entry_key(&Entry { contract: *a, kind }))?
                    .map(|v| Row::decode(v.value()))
                    .transpose()
            })
            .collect()
    }

    /// Moves the state to block `block` (`hash`), in one transaction: `known` are addresses
    /// met on the way that may belong to a contract found without one, `read` the contracts read
    /// again at that block. A pair that is new gets the unit the block is in as its start.
    pub fn advance(
        &mut self,
        (block, hash): (u64, B256),
        known: &[Address],
        read: &[(Entry, Option<Reading>)],
        plan: Option<Plan>,
    ) -> Result<()> {
        ensure!(
            matches!(self.meta.seed, Seed::Done { .. }),
            "the state is not seeded yet: control seed first"
        );
        ensure!(block > self.meta.block, "block {block} is not a later one");
        let start = u32::try_from(block / crate::addr::layout::UNIT_BLOCKS)?;
        let w = self.db.begin_write()?;
        {
            let mut t = Tables::open(&w)?;
            for a in known {
                for k in &self.meta.kinds {
                    t.resolve(a, k.0)?;
                }
            }
            for (e, r) in read {
                t.set(e, r.as_ref(), start)?;
            }
        }
        let meta = Meta {
            block,
            hash,
            plan: plan.or_else(|| self.meta.plan.clone()),
            ..self.meta.clone()
        };
        put_meta(&w, &meta)?;
        w.commit()?;
        self.meta = meta;
        Ok(())
    }

    /// Every pair, sorted as a base wants them.
    pub fn scan_all(&self, take: &mut Take) -> Result<()> {
        let r = self.db.begin_read()?;
        for row in r.open_table(PAIRS)?.iter()? {
            let k = row?.0;
            let k = k.value();
            take(B256::from_slice(&k[..32]), entry_of(&k[32..]))?;
        }
        Ok(())
    }

    /// The pairs whose run began in unit `from` or later, by start.
    pub fn since(&self, from: u32) -> Result<Vec<(B256, Entry)>> {
        let r = self.db.begin_read()?;
        let mut lo = [0u8; 57];
        lo[..4].copy_from_slice(&from.to_be_bytes());
        r.open_table(STARTS)?
            .range::<&[u8; 57]>(&lo..)?
            .map(|row| {
                let k = row?.0;
                let k = k.value();
                Ok((B256::from_slice(&k[4..36]), entry_of(&k[36..])))
            })
            .collect()
    }

    pub fn counts(&self) -> Result<Counts> {
        let r = self.db.begin_read()?;
        let mut c = Counts {
            pairs: r.open_table(PAIRS)?.len()?,
            ..Default::default()
        };
        for row in r.open_table(CONTRACTS)?.iter()? {
            let (k, v) = row?;
            match Row::decode(v.value())?.standing {
                Standing::Whole => {
                    c.whole += 1;
                    *c.kinds.entry(entry_of(k.value()).kind).or_default() += 1;
                }
                Standing::Broken => c.broken += 1,
                Standing::NotSetUp => c.not_set_up += 1,
            }
        }
        (c.unresolved, c.unresolved_whole) = self.unresolved()?;
        Ok(c)
    }

    /// The contracts found without an address, and those of them that have controllers: the
    /// ones a base leaves out.
    pub fn unresolved(&self) -> Result<(u64, u64)> {
        let r = self.db.begin_read()?;
        let t = r.open_table(FOUND)?;
        let mut whole = 0;
        for row in t.iter()? {
            whole += u64::from(Row::decode(row?.1.value())?.standing == Standing::Whole);
        }
        Ok((t.len()?, whole))
    }

    /// Whether a contract found is still without an address.
    pub fn some_open(&self) -> Result<bool> {
        Ok(!self.db.begin_read()?.open_table(FOUND)?.is_empty()?)
    }

    /// The first `n` account keys of contracts with controllers and without an address, for a
    /// message.
    pub fn some_unresolved(&self, n: usize) -> Result<Vec<B256>> {
        let r = self.db.begin_read()?;
        r.open_table(FOUND)?
            .iter()?
            .filter_map(|row| {
                let key = |(k, v): (redb::AccessGuard<&[u8; 33]>, redb::AccessGuard<&[u8]>)| {
                    let whole = Row::decode(v.value())?.standing == Standing::Whole;
                    Ok(whole.then(|| B256::from_slice(&k.value()[..32])))
                };
                row.map_err(Into::into).and_then(key).transpose()
            })
            .take(n)
            .collect()
    }

    /// Checks the tables against each other: each contract's controllers are its pairs, and
    /// the pairs' starts agree. For tests and `control stats`.
    pub fn check(&self) -> Result<()> {
        let r = self.db.begin_read()?;
        let (contracts, pairs, starts) = (
            r.open_table(CONTRACTS)?,
            r.open_table(PAIRS)?,
            r.open_table(STARTS)?,
        );
        let mut n = 0;
        for row in contracts.iter()? {
            let (k, v) = row?;
            let e = entry_of(k.value());
            for (a, s) in Row::decode(v.value())?.controllers {
                n += 1;
                let key = pair_key(&a, &e);
                let got = pairs.get(&key)?.map(|v| v.value());
                if got != Some(s) || starts.get(&start_key(s, &key))?.is_none() {
                    bail!("{a} of {}: start {s}, its pair says {got:?}", e.contract);
                }
            }
        }
        ensure!(
            (pairs.len()?, starts.len()?) == (n, n),
            "{n} controllers listed, {} pairs, {} starts",
            pairs.len()?,
            starts.len()?
        );
        Ok(())
    }
}
