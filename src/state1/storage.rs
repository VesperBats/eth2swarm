//! The follower's storage tries (owner's decision, 2026-12-10: the follower keeps them, in
//! redb): every contract's slots, and for a large contract the trie's subtrees cached at
//! every depth down to one chosen for its size, so a block that changes a few of its slots
//! costs a few small range reads, never a pass over millions of slots.
//!
//! A subtree is cached as what it is at its depth ([`Sub`]): a leaf, an extension above a
//! branch, or a branch. This is a function of the slots under its prefix alone, so sixteen
//! of them make their parent's, and the root follows from depth 1. A contract of at most
//! [`SMALL`] slots caches nothing: its root is rebuilt from its slots.
//!
//! Changes are made in [`Layer`]s: what a block changed, over the database and any layers
//! below (the blocks after the last one committed). A layer is committed to the database in
//! one transaction with its block number, so a stop leaves the database at one block, and
//! a run resumes from it.

use alloy::primitives::{B256, keccak256};
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::EMPTY_ROOT;
use ethswarm_verify::state1::rlp;
use ethswarm_verify::state1::trie::{NodeRef, branch_rlp, extension_rlp, leaf_rlp, nibbles};
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Contracts of at most this many slots cache no subtree.
pub const SMALL: u64 = 4096;
/// The slots a cached subtree at the deepest depth holds, on average, at most.
const PER_BUCKET: u64 = 1024;
/// The deepest depth cached.
const MAX_DEPTH: u8 = 7;

/// Account key → id ‖ slot count ‖ depth.
const CONTRACTS: TableDefinition<&[u8; 32], &[u8; 13]> = TableDefinition::new("contracts");
/// Id ‖ slot key → value (big-endian, no leading zeros).
const SLOTS: TableDefinition<&[u8; 36], &[u8]> = TableDefinition::new("slots");
/// Id ‖ depth ‖ prefix → [`Sub`].
const SUBS: TableDefinition<&[u8; 9], &[u8]> = TableDefinition::new("subs");
/// Account key → the cut of a large contract ([`FormRow`]); a contract not listed is small.
const FORMS: TableDefinition<&[u8; 32], &[u8; 10]> = TableDefinition::new("forms");
/// `block`, `next_id`, `forms` (the block [`Store::seed_forms`] listed the forms at), and a
/// job's own cursors.
const META: TableDefinition<&str, u64> = TableDefinition::new("meta");
/// `block`: the hash of the block the database is at.
const HASHES: TableDefinition<&str, &[u8; 32]> = TableDefinition::new("hashes");

/// One contract's slot changes in a block: `wipe` when the account was deleted first (its
/// slots are gone; the ones listed are its new ones).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContractChange {
    pub wipe: bool,
    /// Slot key (hashed) → new value, big-endian without leading zeros; `None`: zero.
    pub slots: BTreeMap<B256, Option<Vec<u8>>>,
}

/// A block's storage changes, by account key.
pub type Changes = BTreeMap<B256, ContractChange>;

/// A contract with slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contract {
    pub id: u32,
    pub count: u64,
    /// The deepest depth of its cached subtrees; 0: none.
    pub depth: u8,
}

impl Contract {
    fn encode(&self) -> [u8; 13] {
        let mut b = [0u8; 13];
        b[..4].copy_from_slice(&self.id.to_be_bytes());
        b[4..12].copy_from_slice(&self.count.to_be_bytes());
        b[12] = self.depth;
        b
    }

    fn decode(b: &[u8; 13]) -> Self {
        Self {
            id: u32::from_be_bytes(b[..4].try_into().expect("4")),
            count: u64::from_be_bytes(b[4..12].try_into().expect("8")),
            depth: b[12],
        }
    }
}

/// How a large contract is cut in the published storage (docs/state1-storage.md, *Choosing
/// `b`*), kept through its life ([`super::storage_diff`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormRow {
    /// Its bucket bits.
    pub b: u8,
    /// The highest `bits_for` its nodes were checked at.
    pub cand: u8,
    /// Its slot entries' bytes.
    pub bytes: u64,
}

impl FormRow {
    fn encode(&self) -> [u8; 10] {
        let mut r = [self.b, self.cand, 0, 0, 0, 0, 0, 0, 0, 0];
        r[2..].copy_from_slice(&self.bytes.to_be_bytes());
        r
    }

    fn decode(r: &[u8; 10]) -> Self {
        Self {
            b: r[0],
            cand: r[1],
            bytes: u64::from_be_bytes(r[2..].try_into().expect("8")),
        }
    }
}

/// The keys of `c`'s slots in the slots table: its id, then any slot key.
fn slot_range(c: &Contract) -> ([u8; 36], [u8; 36]) {
    let mut lo = [0u8; 36];
    lo[..4].copy_from_slice(&c.id.to_be_bytes());
    let mut hi = [0xffu8; 36];
    hi[..4].copy_from_slice(&c.id.to_be_bytes());
    (lo, hi)
}

/// The depth a contract of `count` slots caches down to.
pub fn depth_for(count: u64) -> u8 {
    if count <= SMALL {
        return 0;
    }
    let mut d = 1u8;
    while d < MAX_DEPTH && count > PER_BUCKET << (4 * d) {
        d += 1;
    }
    d
}

/// The trie below a prefix, as the node at the prefix's depth: what a parent needs of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sub {
    /// One slot: the rest of its key's nibbles, and the leaf's value (RLP of the value).
    Leaf(Vec<u8>, Vec<u8>),
    /// An extension (a path of at least one nibble) above a branch.
    Ext(Vec<u8>, NodeRef),
    /// A branch, by its reference.
    Branch(NodeRef),
}

impl Sub {
    fn rlp(&self) -> Option<Vec<u8>> {
        match self {
            Sub::Leaf(p, v) => Some(leaf_rlp(p, v)),
            Sub::Ext(p, c) => Some(extension_rlp(p, c)),
            Sub::Branch(NodeRef::Inline(r)) => Some(r.clone()),
            Sub::Branch(_) => None,
        }
    }

    /// How its parent refers to it.
    fn node_ref(&self) -> NodeRef {
        match (self, self.rlp()) {
            (Sub::Branch(r), _) => r.clone(),
            (_, Some(rlp)) => NodeRef::of(&rlp),
            _ => unreachable!("a leaf or extension has an RLP"),
        }
    }

    /// The node one nibble higher, as the only child below it.
    fn below(self, nib: u8) -> Sub {
        match self {
            Sub::Leaf(p, v) => Sub::Leaf([&[nib][..], &p].concat(), v),
            Sub::Ext(p, c) => Sub::Ext([&[nib][..], &p].concat(), c),
            Sub::Branch(r) => Sub::Ext(vec![nib], r),
        }
    }

    /// The root hash of a trie whose node at depth 0 this is.
    pub fn root(&self) -> B256 {
        match (self, self.rlp()) {
            (Sub::Branch(NodeRef::Hash(h)), _) => *h,
            (_, Some(rlp)) => keccak256(rlp),
            _ => unreachable!("a branch is a hash or inline"),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let (tag, path, rest) = match self {
            Sub::Leaf(p, v) => (0u8, p, v.clone()),
            Sub::Ext(p, c) => (1, p, c.encode()),
            Sub::Branch(c) => (2, &vec![], c.encode()),
        };
        let mut b = vec![tag, path.len() as u8];
        b.extend_from_slice(path);
        b.extend_from_slice(&rest);
        b
    }

    fn decode(b: &[u8]) -> Result<Sub> {
        ensure!(b.len() >= 2, "storage: a subtree of {} bytes", b.len());
        let n = b[1] as usize;
        ensure!(b.len() >= 2 + n, "storage: a short subtree");
        let (path, rest) = (b[2..2 + n].to_vec(), &b[2 + n..]);
        Ok(match b[0] {
            0 => Sub::Leaf(path, rest.to_vec()),
            1 => Sub::Ext(path, NodeRef::decode(rest)?),
            2 => Sub::Branch(NodeRef::decode(rest)?),
            t => bail!("storage: subtree tag {t}"),
        })
    }
}

/// The node at `depth` of `leaves` (nibbles, leaf value), sorted, all sharing their first
/// `depth` nibbles.
pub fn sub_of(leaves: &[([u8; 64], Vec<u8>)], depth: usize) -> Option<Sub> {
    let (first, last) = (leaves.first()?, leaves.last()?);
    if leaves.len() == 1 {
        return Some(Sub::Leaf(first.0[depth..].to_vec(), first.1.clone()));
    }
    let common = (depth..64).take_while(|&i| first.0[i] == last.0[i]).count();
    if common > 0 {
        let child = sub_of(leaves, depth + common).expect("non-empty");
        return Some(Sub::Ext(
            first.0[depth..depth + common].to_vec(),
            child.node_ref(),
        ));
    }
    let mut children: [Option<Sub>; 16] = Default::default();
    let mut start = 0;
    while start < leaves.len() {
        let nib = leaves[start].0[depth];
        let end = start
            + leaves[start..]
                .iter()
                .take_while(|e| e.0[depth] == nib)
                .count();
        children[nib as usize] = sub_of(&leaves[start..end], depth + 1);
        start = end;
    }
    combine(children)
}

/// The node above sixteen children: none, the only one raised a nibble, or a branch.
pub fn combine(children: [Option<Sub>; 16]) -> Option<Sub> {
    let n = children.iter().filter(|c| c.is_some()).count();
    match n {
        0 => None,
        1 => {
            let (nib, c) = children
                .into_iter()
                .enumerate()
                .find_map(|(i, c)| c.map(|c| (i, c)))
                .expect("one");
            Some(c.below(nib as u8))
        }
        _ => {
            let refs: [NodeRef; 16] = std::array::from_fn(|i| {
                children[i].as_ref().map(Sub::node_ref).unwrap_or_default()
            });
            Some(Sub::Branch(NodeRef::of(&branch_rlp(&refs))))
        }
    }
}

/// The root of a trie with this node at depth 0.
pub fn root_of(sub: Option<&Sub>) -> B256 {
    sub.map(Sub::root).unwrap_or(EMPTY_ROOT)
}

/// A slot's leaf: its key's nibbles and the RLP of its value.
fn leaf(k: &B256, v: &[u8]) -> ([u8; 64], Vec<u8>) {
    (nibbles(k), rlp::bytes(v))
}

fn slot_key(id: u32, k: &B256) -> [u8; 36] {
    let mut b = [0u8; 36];
    b[..4].copy_from_slice(&id.to_be_bytes());
    b[4..].copy_from_slice(k.as_slice());
    b
}

fn sub_key(id: u32, depth: u8, prefix: u32) -> [u8; 9] {
    let mut b = [0u8; 9];
    b[..4].copy_from_slice(&id.to_be_bytes());
    b[4] = depth;
    b[5..].copy_from_slice(&prefix.to_be_bytes());
    b
}

/// The first `depth` nibbles of `k`.
pub fn prefix_of(k: &B256, depth: u8) -> u32 {
    if depth == 0 {
        return 0;
    }
    u32::from_be_bytes(k[..4].try_into().expect("4")) >> (32 - 4 * depth as u32)
}

/// The keys under a prefix of `depth` nibbles: the lowest and the highest.
fn prefix_range(prefix: u32, depth: u8) -> (B256, B256) {
    let (mut lo, mut hi) = (B256::ZERO, B256::repeat_byte(0xff));
    if depth > 0 {
        let shift = 32 - 4 * depth as u32;
        let top = prefix << shift;
        let mask = if shift == 32 {
            0
        } else {
            u32::MAX >> (4 * depth as u32)
        };
        lo[..4].copy_from_slice(&top.to_be_bytes());
        hi[..4].copy_from_slice(&(top | mask).to_be_bytes());
    }
    (lo, hi)
}

/// What a block (or a run of the initial load) changes, over what is below it.
#[derive(Debug, Clone, Default)]
pub struct Layer {
    pub contracts: BTreeMap<B256, Option<Contract>>,
    pub slots: BTreeMap<(u32, B256), Option<Vec<u8>>>,
    pub subs: BTreeMap<(u32, u8, u32), Option<Sub>>,
    /// Ids given up (a wipe, or no slot left): their slots and subtrees are deleted at
    /// commit.
    pub freed: BTreeSet<u32>,
    /// The next id after this layer's, if it gave out any.
    pub next_id: Option<u32>,
    /// Every changed contract's storage root.
    pub roots: BTreeMap<B256, B256>,
    /// The contracts whose [`FormRow`] changed; `None`: small.
    pub forms: BTreeMap<B256, Option<FormRow>>,
}

impl Layer {
    /// Puts the layer above this one into it: what a [`View`] reads through the two is read
    /// through the one.
    pub fn take_over(&mut self, above: &Layer) {
        let Layer {
            contracts,
            slots,
            subs,
            freed,
            next_id,
            roots,
            forms,
        } = above;
        self.contracts.extend(contracts);
        self.slots
            .extend(slots.iter().map(|(k, v)| (*k, v.clone())));
        self.subs.extend(subs.iter().map(|(k, v)| (*k, v.clone())));
        self.freed.extend(freed);
        self.next_id = next_id.or(self.next_id);
        self.roots.extend(roots);
        self.forms.extend(forms);
    }
}

/// The storage as of the database's block and the layers above it, oldest first.
pub struct View<'a> {
    db: &'a Store,
    layers: Vec<&'a Layer>,
}

/// The database.
pub struct Store {
    db: Database,
    /// Whether durable commits save the allocator state (`open_quick_repair`).
    quick_repair: bool,
    /// Whether opening it ran redb's full repair.
    repaired: bool,
}

/// How `Store::commit_block_as` commits a block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum BlockCommit {
    /// Synced before the commit returns.
    Durable,
    /// Seen by every later read, synced with a later durable commit (see `commit_block_as`).
    Deferred,
}

impl Store {
    /// Opens (or creates) the database in `path`, with a cache of `cache` bytes. Its
    /// durable commits do not save redb's allocator state: a reopen after a crash runs a
    /// full repair of the whole file (hours at 180 GB), printed with a line a minute.
    pub fn open(path: &Path, cache: usize) -> Result<Self> {
        Self::open_with(path, cache, false)
    }

    /// As `open`, but every durable commit saves redb's allocator state (quick repair), so a
    /// reopen after a crash takes seconds. It writes the state of every 4 GiB region of the
    /// file with each durable commit, besides a second fsync: for a writer that commits
    /// durably rarely (the replay, every `DURABLE_EVERY` blocks), not one per block. A
    /// database last written without it gets the full repair once.
    pub fn open_quick_repair(path: &Path, cache: usize) -> Result<Self> {
        Self::open_with(path, cache, true)
    }

    fn open_with(path: &Path, cache: usize, quick_repair: bool) -> Result<Self> {
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Dropped when `create` returns, which ends the thread at once.
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let seen = started.clone();
        // redb calls back only at the repair's start and at a few fixed stages, hours apart
        // on a large file; a thread of its own prints a line a minute in between.
        let db = std::thread::scope(|s| {
            let started = &started;
            s.spawn(move || {
                // When the repair was first seen, and the minutes printed since.
                let mut since: Option<(Instant, u64)> = None;
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    wait.recv_timeout(Duration::from_secs(1))
                {
                    if !started.load(Ordering::Relaxed) {
                        continue;
                    }
                    let (t, shown) = since.get_or_insert((Instant::now(), 0));
                    let minutes = t.elapsed().as_secs() / 60;
                    if minutes > *shown {
                        eprintln!("storage database repair: running for {minutes} minutes");
                        *shown = minutes;
                    }
                }
            });
            let db = Database::builder()
                .set_cache_size(cache)
                .set_repair_callback(move |r| {
                    if !seen.swap(true, Ordering::Relaxed) {
                        eprintln!(
                            "storage database: a full repair of the whole file after an \
                             unclean stop (hours on a large one)"
                        );
                    } else {
                        // redb's fixed stages (`Database::do_repair`), not a measure.
                        let stage = match r.progress() {
                            p if p < 0.5 => "the primary commit failed its checksums",
                            p if p < 0.75 => "checksum scan done, rebuilding the allocator",
                            _ => "allocator rebuilt, finishing",
                        };
                        eprintln!("storage database repair: {stage}");
                    }
                })
                .create(path)
                .with_context(|| format!("opening {}", path.display()));
            drop(done);
            db
        })?;
        let repaired = started.load(Ordering::Relaxed);
        if repaired {
            eprintln!("storage database repair: done");
        }
        let mut w = db.begin_write()?;
        w.set_quick_repair(quick_repair);
        {
            w.open_table(CONTRACTS)?;
            w.open_table(SLOTS)?;
            w.open_table(SUBS)?;
            w.open_table(FORMS)?;
            w.open_table(META)?;
            w.open_table(HASHES)?;
        }
        w.commit()?;
        Ok(Self {
            db,
            quick_repair,
            repaired,
        })
    }

    /// Whether opening the database ran redb's full repair.
    pub fn repaired(&self) -> bool {
        self.repaired
    }

    pub fn meta(&self, key: &str) -> Result<Option<u64>> {
        let r = self.db.begin_read()?;
        let t = r.open_table(META)?;
        Ok(t.get(key)?.map(|v| v.value()))
    }

    /// The block the database is at.
    pub fn block(&self) -> Result<Option<u64>> {
        self.meta("block")
    }

    /// The block the database is at, with its hash.
    pub fn at(&self) -> Result<Option<(u64, B256)>> {
        let r = self.db.begin_read()?;
        let n = r.open_table(META)?.get("block")?.map(|v| v.value());
        let h = r
            .open_table(HASHES)?
            .get("block")?
            .map(|v| B256::from(*v.value()));
        Ok(n.zip(h))
    }

    /// Writes `layer` as block `number` (`hash`).
    pub fn commit_block(&self, layer: &Layer, number: u64, hash: B256) -> Result<()> {
        self.commit_with(layer, &[("block", number)], Some(hash))
    }

    pub fn view<'a>(&'a self, layers: &[&'a Layer]) -> View<'a> {
        View {
            db: self,
            layers: layers.to_vec(),
        }
    }

    /// Writes `layer` and the cursors in `meta`, in one transaction.
    pub fn commit(&self, layer: &Layer, meta: &[(&str, u64)]) -> Result<()> {
        self.commit_with(layer, meta, None)
    }

    pub fn commit_with(
        &self,
        layer: &Layer,
        meta: &[(&str, u64)],
        hash: Option<B256>,
    ) -> Result<()> {
        self.commit_durable(layer, meta, hash, true)
    }

    /// Commits block `number` (`hash`), durably or not. A deferred commit is seen by every
    /// later read, and a clean close normally keeps it (redb's drop makes a durable commit,
    /// but ignores its error). A crash, a kill, a failed close or a drop on a thread that
    /// unwinds a panic (redb's drop then commits nothing) takes the database back to the
    /// last durable commit, block number included. Only a caller that resumes from the
    /// database's own block may defer: the replay applies the same blocks again, where
    /// `state1-follow` would refuse storage behind its working copy.
    pub(super) fn commit_block_as(
        &self,
        layer: &Layer,
        number: u64,
        hash: B256,
        how: BlockCommit,
    ) -> Result<()> {
        self.commit_durable(
            layer,
            &[("block", number)],
            Some(hash),
            how == BlockCommit::Durable,
        )
    }

    fn commit_durable(
        &self,
        layer: &Layer,
        meta: &[(&str, u64)],
        hash: Option<B256>,
        durable: bool,
    ) -> Result<()> {
        let mut w = self.db.begin_write()?;
        if durable {
            // Without it, a durable commit deletes the saved allocator state.
            w.set_quick_repair(self.quick_repair);
        } else {
            w.set_durability(redb::Durability::None);
        }
        {
            let mut contracts = w.open_table(CONTRACTS)?;
            for (k, c) in &layer.contracts {
                match c {
                    Some(c) => contracts.insert(&k.0, &c.encode())?,
                    None => contracts.remove(&k.0)?,
                };
            }
            let mut slots = w.open_table(SLOTS)?;
            for ((id, k), v) in &layer.slots {
                match v {
                    Some(v) => slots.insert(&slot_key(*id, k), v.as_slice())?,
                    None => slots.remove(&slot_key(*id, k))?,
                };
            }
            let mut subs = w.open_table(SUBS)?;
            for ((id, d, p), s) in &layer.subs {
                match s {
                    Some(s) => subs.insert(&sub_key(*id, *d, *p), s.encode().as_slice())?,
                    None => subs.remove(&sub_key(*id, *d, *p))?,
                };
            }
            for id in &layer.freed {
                let lo = slot_key(*id, &B256::ZERO);
                let hi = slot_key(*id, &B256::repeat_byte(0xff));
                slots.retain_in::<&[u8; 36], _>(&lo..=&hi, |_, _| false)?;
                let (lo, hi) = (sub_key(*id, 0, 0), sub_key(*id, 0xff, u32::MAX));
                subs.retain_in::<&[u8; 9], _>(&lo..=&hi, |_, _| false)?;
            }
            let mut forms = w.open_table(FORMS)?;
            for (k, f) in &layer.forms {
                match f {
                    Some(f) => forms.insert(&k.0, &f.encode())?,
                    None => forms.remove(&k.0)?,
                };
            }
            let mut m = w.open_table(META)?;
            if let Some(n) = layer.next_id {
                m.insert("next_id", n as u64)?;
            }
            for (k, v) in meta {
                m.insert(*k, *v)?;
            }
            if let Some(h) = hash {
                w.open_table(HASHES)?.insert("block", &h.0)?;
            }
        }
        w.commit()?;
        Ok(())
    }

    /// Lists the form of every large contract, by the base's rule
    /// ([`super::storage_base::entry`]), as of the database's block, which must be the
    /// base's: from there on the forms follow the blocks. One pass over the slots in the
    /// table's order (by id), one transaction; done once (`forms` in the meta table).
    /// Returns the large contracts listed, or `None` if they were already.
    pub fn seed_forms(&self) -> Result<Option<u64>> {
        use super::storage_base::{SMALL_BYTES, bits_for, entry_len};
        use super::storage_huge::BranchCheck;
        if self.meta("forms")?.is_some() {
            return Ok(None);
        }
        let block = self.block()?.context("the storage has no block")?;
        let mut rows: std::collections::HashMap<u32, FormRow> = Default::default();
        let mut close = |id: u32, bytes: u64, check: BranchCheck| {
            if bytes > SMALL_BYTES {
                let cand = bits_for(bytes);
                let b = check
                    .first_non_branch(cand.div_ceil(4) as usize)
                    .map_or(cand, |k| cand.min(4 * k as u32));
                rows.insert(
                    id,
                    FormRow {
                        b: b as u8,
                        cand: cand as u8,
                        bytes,
                    },
                );
            }
        };
        let r = self.db.begin_read()?;
        let mut at: Option<(u32, u64, BranchCheck)> = None;
        let (mut seen, mut report) = (0u64, Instant::now());
        for e in r.open_table(SLOTS)?.iter()? {
            let (k, v) = e?;
            let k = k.value();
            let id = u32::from_be_bytes(k[..4].try_into().expect("4"));
            if at.as_ref().is_none_or(|(i, ..)| *i != id)
                && let Some((i, bytes, check)) = at.replace((id, 0, BranchCheck::default()))
            {
                close(i, bytes, check);
            }
            let (_, bytes, check) = at.as_mut().expect("set");
            *bytes += entry_len(v.value());
            check.push(B256::from_slice(&k[4..]));
            seen += 1;
            if report.elapsed() >= Duration::from_secs(60) {
                eprintln!("storage forms: {seen} slots read");
                report = Instant::now();
            }
        }
        if let Some((i, bytes, check)) = at {
            close(i, bytes, check);
        }
        let mut n = 0;
        let mut w = self.db.begin_write()?;
        w.set_quick_repair(self.quick_repair);
        {
            let mut forms = w.open_table(FORMS)?;
            for e in r.open_table(CONTRACTS)?.iter()? {
                let (k, c) = e?;
                if let Some(row) = rows.get(&Contract::decode(c.value()).id) {
                    forms.insert(k.value(), &row.encode())?;
                    n += 1;
                }
            }
            w.open_table(META)?.insert("forms", block)?;
        }
        ensure!(
            n == rows.len() as u64,
            "storage: {} contracts with slots are not listed",
            rows.len() as u64 - n
        );
        w.commit()?;
        Ok(Some(n))
    }

    /// Slots, contracts and cached subtrees, counted.
    pub fn counts(&self) -> Result<(u64, u64, u64)> {
        let r = self.db.begin_read()?;
        Ok((
            r.open_table(CONTRACTS)?.len()?,
            r.open_table(SLOTS)?.len()?,
            r.open_table(SUBS)?.len()?,
        ))
    }

    /// Every contract from account key `from` on with its slots, in account-key order: the
    /// account key, the contract, and its slot keys and values in key order (values
    /// big-endian without leading zeros), until `f` returns false. Read-only; for the
    /// storage base and `state1-storage-stats`.
    pub fn for_each_contract_slots(
        &self,
        from: &B256,
        mut f: impl FnMut(B256, Contract, &[(B256, Vec<u8>)]) -> Result<bool>,
    ) -> Result<()> {
        self.for_each_contract_slots_upto(from, u64::MAX, |k, c, s| {
            f(k, c, s.expect("every contract's slots are read"))
        })
    }

    /// [`Self::for_each_contract_slots`], with the slots of a contract of more than `max`
    /// slots left unread (`None`): its slots are read by [`Self::for_each_slot`], so memory
    /// is bounded by `max` slots, not by the largest contract (XEN: about 175 M slots).
    pub fn for_each_contract_slots_upto(
        &self,
        from: &B256,
        max: u64,
        mut f: impl FnMut(B256, Contract, Option<&[(B256, Vec<u8>)]>) -> Result<bool>,
    ) -> Result<()> {
        let r = self.db.begin_read()?;
        let contracts = r.open_table(CONTRACTS)?;
        let slots = r.open_table(SLOTS)?;
        let mut buf = Vec::new();
        let from: &[u8; 32] = from.as_ref();
        for e in contracts.range::<&[u8; 32]>(from..)? {
            let (k, c) = e?;
            let c = Contract::decode(c.value());
            if c.count > max {
                if !f(B256::from(*k.value()), c, None)? {
                    break;
                }
                continue;
            }
            buf.clear();
            let (lo, hi) = slot_range(&c);
            for s in slots.range::<&[u8; 36]>(&lo..=&hi)? {
                let (sk, v) = s?;
                buf.push((B256::from_slice(&sk.value()[4..]), v.value().to_vec()));
            }
            if !f(B256::from(*k.value()), c, Some(&buf))? {
                break;
            }
        }
        Ok(())
    }

    /// Every contract from account key `from` on, in account-key order, with the values of
    /// `asked` (hashed slots; an empty value: zero), until `f` returns false. One read per
    /// contract and slot, not its storage: for `control seed`, which looks for contracts by
    /// a few fixed slots.
    pub fn for_each_contract_at_slots<const N: usize>(
        &self,
        from: &B256,
        asked: &[B256; N],
        mut f: impl FnMut(B256, [&[u8]; N]) -> Result<bool>,
    ) -> Result<()> {
        let r = self.db.begin_read()?;
        let contracts = r.open_table(CONTRACTS)?;
        let slots = r.open_table(SLOTS)?;
        let from: &[u8; 32] = from.as_ref();
        for e in contracts.range::<&[u8; 32]>(from..)? {
            let (k, c) = e?;
            let mut at = [0u8; 36];
            at[..4].copy_from_slice(&Contract::decode(c.value()).id.to_be_bytes());
            let mut read = [const { None }; N];
            for (v, slot) in read.iter_mut().zip(asked) {
                at[4..].copy_from_slice(slot.as_slice());
                *v = slots.get(&at)?;
            }
            let values = read.each_ref().map(|v| match v {
                Some(v) => v.value(),
                None => &[],
            });
            if !f(B256::from(*k.value()), values)? {
                break;
            }
        }
        Ok(())
    }

    /// Every slot of `c` in key order, one at a time, in a read transaction of its own.
    pub fn for_each_slot(
        &self,
        c: &Contract,
        mut f: impl FnMut(B256, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let r = self.db.begin_read()?;
        let slots = r.open_table(SLOTS)?;
        let (lo, hi) = slot_range(c);
        for s in slots.range::<&[u8; 36]>(&lo..=&hi)? {
            let (sk, v) = s?;
            f(B256::from_slice(&sk.value()[4..]), v.value())?;
        }
        Ok(())
    }

    /// Every contract's storage root, in account-key order, from its cached subtrees or
    /// its slots.
    pub fn for_each_root(&self, mut f: impl FnMut(B256, B256) -> Result<()>) -> Result<()> {
        let r = self.db.begin_read()?;
        let contracts = r.open_table(CONTRACTS)?;
        let view = self.view(&[]);
        for e in contracts.iter()? {
            let (k, c) = e?;
            let c = Contract::decode(c.value());
            f(B256::from(*k.value()), view.root(&c)?)?;
        }
        Ok(())
    }
}

impl View<'_> {
    /// Reads what applying `changes` reads, the results dropped: only to bring their pages
    /// into the caches. Each contract and its changed slots; for a contract with cached
    /// subtrees, the slots under each changed prefix at its depth, and the subtrees of the
    /// levels above, the root's included. No hashing. A wiped contract is skipped: the apply
    /// reads none of it.
    pub fn warm(&self, changes: &Changes) -> Result<()> {
        let cur = Layer::default();
        for (key, c) in changes.iter().filter(|(_, c)| !c.wipe) {
            let Some(ct) = self.contract(&cur, key)? else {
                continue;
            };
            for k in c.slots.keys() {
                self.slot(&cur, ct.id, k)?;
            }
            if ct.depth == 0 {
                continue;
            }
            let mut level: BTreeSet<u32> = c.slots.keys().map(|k| prefix_of(k, ct.depth)).collect();
            for p in &level {
                let (lo, hi) = prefix_range(*p, ct.depth);
                self.slots(&cur, ct.id, lo, hi)?;
            }
            for d in (1..ct.depth).rev() {
                level = level.iter().map(|p| p >> 4).collect();
                for p in &level {
                    for i in 0..16u32 {
                        self.sub(&cur, ct.id, d + 1, (p << 4) | i)?;
                    }
                }
            }
            for i in 0..16u32 {
                self.sub(&cur, ct.id, 1, i)?;
            }
        }
        Ok(())
    }

    /// This view with one more layer on top.
    pub fn over<'b>(&'b self, layer: &'b Layer) -> View<'b> {
        let mut layers: Vec<&'b Layer> = self.layers.clone();
        layers.push(layer);
        View {
            db: self.db,
            layers,
        }
    }

    pub fn contract_of(&self, key: &B256) -> Result<Option<Contract>> {
        self.contract(&Layer::default(), key)
    }

    pub fn slot_of(&self, c: &Contract, k: &B256) -> Result<Option<Vec<u8>>> {
        self.slot(&Layer::default(), c.id, k)
    }

    /// The contract's slots whose keys start with the `bits` bits of `prefix`, sorted.
    pub fn range(&self, c: &Contract, bits: u32, prefix: u32) -> Result<Vec<(B256, Vec<u8>)>> {
        let (mut lo, mut hi) = (B256::ZERO, B256::repeat_byte(0xff));
        if bits > 0 {
            ensure!(
                bits <= 32 && (prefix as u64) >> bits == 0,
                "storage: a prefix of {bits} bits"
            );
            let top = ((prefix as u64) << (32 - bits)) as u32;
            let rest = (u32::MAX as u64 >> bits) as u32;
            lo[..4].copy_from_slice(&top.to_be_bytes());
            hi[..4].copy_from_slice(&(top | rest).to_be_bytes());
        }
        self.slots(&Layer::default(), c.id, lo, hi)
    }

    /// The contract's cut; `None`: small. Refused before [`Store::seed_forms`].
    pub fn form(&self, key: &B256) -> Result<Option<FormRow>> {
        for l in self.layers.iter().rev() {
            if let Some(f) = l.forms.get(key) {
                return Ok(*f);
            }
        }
        let r = self.db.db.begin_read()?;
        ensure!(
            r.open_table(META)?.get("forms")?.is_some(),
            "storage: the contracts' forms are not listed in this database"
        );
        let t = r.open_table(FORMS)?;
        Ok(t.get(&key.0)?.map(|v| FormRow::decode(v.value())))
    }

    /// The node of `c`'s trie at `depth` (up to 7) and nibble prefix `prefix`.
    fn node(&self, c: &Contract, depth: u8, prefix: u32) -> Result<Option<Sub>> {
        let cur = Layer::default();
        if c.depth == 0 || depth > c.depth {
            return self.sub_from_slots(&cur, c.id, depth, prefix);
        }
        if depth > 0 {
            return self.sub(&cur, c.id, depth, prefix);
        }
        let mut ch: [Option<Sub>; 16] = Default::default();
        for (i, s) in ch.iter_mut().enumerate() {
            *s = self.sub(&cur, c.id, 1, i as u32)?;
        }
        Ok(combine(ch))
    }

    /// Whether the node at `depth` and position `prefix` is a branch; `None`: not there.
    /// Where no subtree is cached the keys tell, and nothing is hashed: the slots of a
    /// branch at `depth` part at that nibble, so the first and the last of them do.
    fn is_branch(&self, c: &Contract, depth: u8, prefix: u32) -> Result<Option<bool>> {
        if c.depth > 0 && depth <= c.depth {
            let node = self.node(c, depth, prefix)?;
            return Ok(node.map(|s| matches!(s, Sub::Branch(_))));
        }
        let slots = self.range(c, 4 * depth as u32, prefix)?;
        let nibble = |k: &B256| nibbles(k)[depth as usize];
        Ok(match (slots.first(), slots.last()) {
            (Some((a, _)), Some((z, _))) => Some(nibble(a) != nibble(z)),
            _ => None,
        })
    }

    /// Whether each node above `depth` on the paths of these slot keys is a branch, or not
    /// there. A node many paths share is looked at once.
    pub fn branches_above<'k>(
        &self,
        c: &Contract,
        depth: u8,
        keys: impl Iterator<Item = &'k B256>,
    ) -> Result<bool> {
        let keys: Vec<&B256> = keys.collect();
        for t in 0..depth {
            let at: BTreeSet<u32> = keys.iter().map(|k| prefix_of(k, t)).collect();
            for p in at {
                if self.is_branch(c, t, p)? == Some(false) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// The cut the rule gives a contract of `bytes` of slot entries, more than a small
    /// one's: by size, lowered to the first depth at which a node is not a branch.
    pub fn form_by_rule(&self, c: &Contract, bytes: u64) -> Result<FormRow> {
        let cand = super::storage_base::bits_for(bytes) as u8;
        let row = |b| Ok(FormRow { b, cand, bytes });
        let mut level = vec![0u32];
        for depth in 0..cand.div_ceil(4) {
            let mut next = Vec::new();
            for p in level {
                match self.is_branch(c, depth, p)? {
                    None => {}
                    Some(true) => next.extend((0..16).map(|i| (p << 4) | i)),
                    Some(false) => return row(cand.min(4 * depth)),
                }
            }
            level = next;
        }
        row(cand)
    }

    fn contract(&self, cur: &Layer, key: &B256) -> Result<Option<Contract>> {
        if let Some(c) = cur.contracts.get(key) {
            return Ok(*c);
        }
        for l in self.layers.iter().rev() {
            if let Some(c) = l.contracts.get(key) {
                return Ok(*c);
            }
        }
        let r = self.db.db.begin_read()?;
        let t = r.open_table(CONTRACTS)?;
        Ok(t.get(&key.0)?.map(|v| Contract::decode(v.value())))
    }

    fn next_id(&self, cur: &Layer) -> Result<u32> {
        if let Some(n) = cur.next_id {
            return Ok(n);
        }
        for l in self.layers.iter().rev() {
            if let Some(n) = l.next_id {
                return Ok(n);
            }
        }
        Ok(self.db.meta("next_id")?.unwrap_or(0) as u32)
    }

    fn slot(&self, cur: &Layer, id: u32, k: &B256) -> Result<Option<Vec<u8>>> {
        if let Some(v) = cur.slots.get(&(id, *k)) {
            return Ok(v.clone());
        }
        for l in self.layers.iter().rev() {
            if let Some(v) = l.slots.get(&(id, *k)) {
                return Ok(v.clone());
            }
        }
        let r = self.db.db.begin_read()?;
        let t = r.open_table(SLOTS)?;
        Ok(t.get(&slot_key(id, k))?.map(|v| v.value().to_vec()))
    }

    /// The slots of `id` from `lo` to `hi`, sorted.
    fn slots(&self, cur: &Layer, id: u32, lo: B256, hi: B256) -> Result<Vec<(B256, Vec<u8>)>> {
        let mut m: BTreeMap<B256, Option<Vec<u8>>> = BTreeMap::new();
        {
            let r = self.db.db.begin_read()?;
            let t = r.open_table(SLOTS)?;
            for e in t.range::<&[u8; 36]>(&slot_key(id, &lo)..=&slot_key(id, &hi))? {
                let (k, v) = e?;
                m.insert(B256::from_slice(&k.value()[4..]), Some(v.value().to_vec()));
            }
        }
        for l in self.layers.iter().copied().chain([cur]) {
            for ((_, k), v) in l.slots.range((id, lo)..=(id, hi)) {
                m.insert(*k, v.clone());
            }
        }
        Ok(m.into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect())
    }

    fn sub(&self, cur: &Layer, id: u32, depth: u8, prefix: u32) -> Result<Option<Sub>> {
        if let Some(s) = cur.subs.get(&(id, depth, prefix)) {
            return Ok(s.clone());
        }
        for l in self.layers.iter().rev() {
            if let Some(s) = l.subs.get(&(id, depth, prefix)) {
                return Ok(s.clone());
            }
        }
        let r = self.db.db.begin_read()?;
        let t = r.open_table(SUBS)?;
        t.get(&sub_key(id, depth, prefix))?
            .map(|v| Sub::decode(v.value()))
            .transpose()
    }

    /// The cached subtrees of `id` at `depth`, by prefix.
    fn subs_at(&self, cur: &Layer, id: u32, depth: u8) -> Result<BTreeSet<u32>> {
        let mut m: BTreeMap<u32, bool> = BTreeMap::new();
        {
            let r = self.db.db.begin_read()?;
            let t = r.open_table(SUBS)?;
            for e in t.range::<&[u8; 9]>(&sub_key(id, depth, 0)..=&sub_key(id, depth, u32::MAX))? {
                let (k, _) = e?;
                m.insert(
                    u32::from_be_bytes(k.value()[5..].try_into().expect("4")),
                    true,
                );
            }
        }
        for l in self.layers.iter().copied().chain([cur]) {
            for ((_, _, p), s) in l.subs.range((id, depth, 0)..=(id, depth, u32::MAX)) {
                m.insert(*p, s.is_some());
            }
        }
        Ok(m.into_iter().filter(|(_, v)| *v).map(|(p, _)| p).collect())
    }

    /// The node at `depth` of the slots under `prefix`, from the slots.
    fn sub_from_slots(&self, cur: &Layer, id: u32, depth: u8, prefix: u32) -> Result<Option<Sub>> {
        let (lo, hi) = prefix_range(prefix, depth);
        let leaves: Vec<_> = self
            .slots(cur, id, lo, hi)?
            .iter()
            .map(|(k, v)| leaf(k, v))
            .collect();
        Ok(sub_of(&leaves, depth as usize))
    }

    /// The storage root of the account under `key` as of the view.
    pub fn contract_root(&self, key: &B256) -> Result<B256> {
        let cur = Layer::default();
        match self.contract(&cur, key)? {
            Some(c) => self.root_in(&cur, &c),
            None => Ok(EMPTY_ROOT),
        }
    }

    /// The root of a contract as of the view, from its cached subtrees or its slots.
    pub fn root(&self, c: &Contract) -> Result<B256> {
        let cur = Layer::default();
        self.root_in(&cur, c)
    }

    fn root_in(&self, cur: &Layer, c: &Contract) -> Result<B256> {
        if c.depth == 0 {
            return Ok(root_of(self.sub_from_slots(cur, c.id, 0, 0)?.as_ref()));
        }
        let mut ch: [Option<Sub>; 16] = Default::default();
        for (i, s) in ch.iter_mut().enumerate() {
            *s = self.sub(cur, c.id, 1, i as u32)?;
        }
        Ok(root_of(combine(ch).as_ref()))
    }

    /// Caches every subtree of `id` down to `depth` (none for 0), from its slots, and
    /// clears the ones it had down to `old`.
    fn rebuild(&self, cur: &mut Layer, id: u32, old: u8, depth: u8) -> Result<()> {
        for d in 1..=old.max(depth) {
            for p in self.subs_at(cur, id, d)? {
                cur.subs.insert((id, d, p), None);
            }
        }
        if depth == 0 {
            return Ok(());
        }
        // The deepest level from the slots, streamed by prefix.
        let mut level: BTreeMap<u32, Sub> = BTreeMap::new();
        let all = self.slots(cur, id, B256::ZERO, B256::repeat_byte(0xff))?;
        let mut i = 0;
        while i < all.len() {
            let p = prefix_of(&all[i].0, depth);
            let j = i + all[i..]
                .iter()
                .take_while(|(k, _)| prefix_of(k, depth) == p)
                .count();
            let leaves: Vec<_> = all[i..j].iter().map(|(k, v)| leaf(k, v)).collect();
            level.insert(p, sub_of(&leaves, depth as usize).expect("non-empty"));
            i = j;
        }
        for d in (1..=depth).rev() {
            let mut up: BTreeMap<u32, [Option<Sub>; 16]> = BTreeMap::new();
            for (p, s) in &level {
                cur.subs.insert((id, d, *p), Some(s.clone()));
                up.entry(p >> 4).or_default()[(p & 0xf) as usize] = Some(s.clone());
            }
            level = up
                .into_iter()
                .filter_map(|(p, ch)| combine(ch).map(|s| (p, s)))
                .collect();
        }
        Ok(())
    }

    /// Applies one block's changes, over the view: the layer it makes, with every changed
    /// contract's root.
    pub fn apply(&self, changes: &Changes) -> Result<Layer> {
        let mut cur = Layer::default();
        for (key, change) in changes {
            let root = self.apply_one(&mut cur, key, change)?;
            cur.roots.insert(*key, root);
        }
        Ok(cur)
    }

    fn apply_one(&self, cur: &mut Layer, key: &B256, change: &ContractChange) -> Result<B256> {
        let mut c = self.contract(cur, key)?;
        if change.wipe
            && let Some(old) = c.take()
        {
            cur.freed.insert(old.id);
        }
        let mut c = match c {
            Some(c) => c,
            None if change.slots.values().any(Option::is_some) => {
                let id = self.next_id(cur)?;
                cur.next_id = Some(id.checked_add(1).context("storage: ids run out")?);
                Contract {
                    id,
                    count: 0,
                    depth: 0,
                }
            }
            None => {
                if change.wipe {
                    cur.contracts.insert(*key, None);
                }
                return Ok(EMPTY_ROOT);
            }
        };
        let mut touched = BTreeSet::new();
        for (k, v) in &change.slots {
            let old = self.slot(cur, c.id, k)?;
            match (&old, v) {
                (None, Some(_)) => c.count += 1,
                (Some(_), None) => c.count -= 1,
                _ => {}
            }
            if old != *v {
                cur.slots.insert((c.id, *k), v.clone());
                touched.insert(*k);
            }
        }
        if c.count == 0 {
            cur.freed.insert(c.id);
            cur.contracts.insert(*key, None);
            return Ok(EMPTY_ROOT);
        }
        let target = depth_for(c.count);
        if target > c.depth || target + 1 < c.depth {
            self.rebuild(cur, c.id, c.depth, target)?;
            c.depth = target;
        } else if c.depth > 0 && !touched.is_empty() {
            let mut level: BTreeSet<u32> = touched.iter().map(|k| prefix_of(k, c.depth)).collect();
            for p in &level {
                let s = self.sub_from_slots(cur, c.id, c.depth, *p)?;
                cur.subs.insert((c.id, c.depth, *p), s);
            }
            for d in (1..c.depth).rev() {
                level = level.iter().map(|p| p >> 4).collect();
                for p in &level {
                    let mut ch: [Option<Sub>; 16] = Default::default();
                    for (i, s) in ch.iter_mut().enumerate() {
                        *s = self.sub(cur, c.id, d + 1, (p << 4) | i as u32)?;
                    }
                    cur.subs.insert((c.id, d, *p), combine(ch));
                }
            }
        }
        cur.contracts.insert(*key, Some(c));
        self.root_in(cur, &c)
    }
}

/// The most slots of a contract the slice builder reads whole: about 2.6 GB (256 bytes a slot
/// measured on the same allocations, 2026-12-22). It reads
/// one whole in every slice at whose two ends the contract is cut differently, a merge over
/// an earlier re-cut included. More than that has to be streamed, as `storage_huge.rs` does
/// for the base, which is not built for slices: the builder stops with the contract's name.
const MAX_WHOLE: u64 = 10_000_000;

fn whole_fits(slots: u64) -> bool {
    slots <= MAX_WHOLE
}

/// The storage at the view's block, for the slice builder.
impl ethswarm_verify::state1::sslice::EndState for View<'_> {
    fn slots(
        &self,
        account: &B256,
        bits: u32,
        prefix: u32,
    ) -> Result<Vec<ethswarm_verify::state1::storage::Slot>> {
        let Some(c) = self.contract_of(account)? else {
            return Ok(vec![]);
        };
        ensure!(
            bits > 0 || whole_fits(c.count),
            "storage: contract {account} holds {} slots, too many to write whole (a re-cut) \
             from memory",
            c.count
        );
        Ok(self
            .range(&c, bits, prefix)?
            .into_iter()
            .map(|(k, v)| (k, alloy::primitives::U256::from_be_slice(&v)))
            .collect())
    }

    fn child(&self, account: &B256, depth: u8, position: u32) -> Result<B256> {
        let Some(c) = self.contract_of(account)? else {
            return Ok(B256::ZERO);
        };
        Ok(
            match self.node(&c, depth, position)?.map(|s| s.node_ref()) {
                None => B256::ZERO,
                Some(NodeRef::Hash(h)) => h,
                Some(_) => bail!("storage: a node of {account} at depth {depth} under 32 bytes"),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ethswarm_verify::state1::trie::streamed_root;

    struct Tmp(std::path::PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_contract_read_whole_has_a_limit() {
        assert!(whole_fits(MAX_WHOLE));
        assert!(!whole_fits(MAX_WHOLE + 1));
    }

    fn tmp(name: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("e2s-storage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }

    /// A deterministic pseudo-random stream.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn expected(m: &BTreeMap<B256, Vec<u8>>) -> B256 {
        streamed_root(m.iter().map(|(k, v)| Ok((*k, rlp::bytes(v))))).unwrap()
    }

    /// Block `i`'s change: one new slot of one contract.
    fn one_slot(i: u64) -> Changes {
        [(
            B256::repeat_byte(5),
            ContractChange {
                wipe: false,
                slots: [(keccak256(i.to_be_bytes()), Some(vec![1]))].into(),
            },
        )]
        .into()
    }

    #[test]
    fn commits_that_are_not_durable_are_read_at_once_and_kept_by_a_clean_close() {
        let t = tmp("durable");
        let path = t.0.join("s.redb");
        {
            let store = Store::open(&path, 1 << 24).unwrap();
            for n in 1..=10u64 {
                let layer = store.view(&[]).apply(&one_slot(n)).unwrap();
                let how = if n == 10 {
                    BlockCommit::Durable
                } else {
                    BlockCommit::Deferred
                };
                store
                    .commit_block_as(&layer, n, B256::repeat_byte(n as u8), how)
                    .unwrap();
                // Seen at once, durable or not.
                assert_eq!(store.block().unwrap(), Some(n));
            }
            let layer = store.view(&[]).apply(&one_slot(11)).unwrap();
            store
                .commit_block_as(&layer, 11, B256::repeat_byte(11), BlockCommit::Deferred)
                .unwrap();
        }
        // Reopened after a clean close: the last commit is kept, and its slots agree with
        // its block (the crash tests below for a crash).
        let store = Store::open(&path, 1 << 24).unwrap();
        assert_eq!(store.block().unwrap(), Some(11));
        assert_eq!(store.counts().unwrap().1, 11);
    }

    /// The commits of the crash tests, run in a child process killed after them; the
    /// environment says the database and whether it is opened with quick repair.
    #[test]
    #[ignore = "a child of the crash tests"]
    fn crash_child() {
        // Run on its own (--ignored), it has nothing to do.
        let Some(path) = std::env::var_os("E2S_STORAGE_CRASH_DB") else {
            return;
        };
        let quick = std::env::var_os("E2S_STORAGE_CRASH_QUICK").is_some();
        let store = Store::open_with(Path::new(&path), 1 << 24, quick).unwrap();
        // An open alone, as state1-storage-stage's and -stats' (they commit nothing).
        let open_only = std::env::var_os("E2S_STORAGE_CRASH_OPEN_ONLY").is_some();
        for n in (1..=11u64).filter(|_| !open_only) {
            let layer = store.view(&[]).apply(&one_slot(n)).unwrap();
            let how = if n == 10 {
                BlockCommit::Durable
            } else {
                BlockCommit::Deferred
            };
            store
                .commit_block_as(&layer, n, B256::repeat_byte(n as u8), how)
                .unwrap();
        }
        // No drop: the commit of block 11 is never made durable. SIGKILL, like a kill of
        // the job, dumps no core; abort only if no `kill` can be run. The mark goes to the
        // real stderr: the child runs with --nocapture.
        eprintln!("{CRASH_MARK}");
        let _ = std::process::Command::new("kill")
            .args(["-9", &std::process::id().to_string()])
            .status();
        std::process::abort();
    }

    /// What the crash child prints right before its kill (after its commits, or its open).
    const CRASH_MARK: &str = "e2s storage crash child: about to be killed";

    /// Runs `crash_child` and reopens its database.
    fn crash(name: &str, quick: bool) -> (Tmp, Store) {
        let t = tmp(name);
        let path = t.0.join("s.redb");
        crash_at(&path, quick, false);
        let store = Store::open_with(&path, 1 << 24, quick).unwrap();
        (t, store)
    }

    /// Runs `crash_child` on `path`: its commits, or (`open_only`) its open alone. Returns
    /// the child's stderr.
    fn crash_at(path: &Path, quick: bool, open_only: bool) -> String {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "state1::storage::tests::crash_child",
                "--ignored",
                "--nocapture",
            ])
            .env("E2S_STORAGE_CRASH_DB", path);
        if quick {
            child.env("E2S_STORAGE_CRASH_QUICK", "1");
        }
        if open_only {
            child.env("E2S_STORAGE_CRASH_OPEN_ONLY", "1");
        }
        let out = child.output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(CRASH_MARK),
            "the child did not reach its crash: {}\n{err}",
            String::from_utf8_lossy(&out.stdout)
        );
        err.into_owned()
    }

    #[test]
    fn a_crash_goes_back_to_the_last_durable_commit_without_a_full_repair() {
        let (_t, store) = crash("crash-quick", true);
        assert_eq!(store.block().unwrap(), Some(10));
        assert_eq!(store.counts().unwrap().1, 10);
        assert!(!store.repaired(), "a full repair ran");
    }

    /// What state1-storage-stage's quick-repair open rests on: a full repair at an open with
    /// quick repair, then a kill with no block committed, leaves the next open quick. The
    /// open's own commit (its tables, with quick repair set) is what saves the allocator
    /// state.
    #[test]
    fn an_open_with_quick_repair_alone_saves_the_allocator_state() {
        let t = tmp("crash-open-only");
        let path = t.0.join("s.redb");
        crash_at(&path, false, false);
        let err = crash_at(&path, true, true);
        assert!(
            err.contains("storage database: a full repair"),
            "the open-only child ran no full repair: {err}"
        );
        let store = Store::open_with(&path, 1 << 24, true).unwrap();
        assert!(!store.repaired(), "a full repair ran again");
        assert_eq!(store.block().unwrap(), Some(10));
    }

    #[test]
    fn without_quick_repair_a_crash_costs_a_full_repair() {
        let (_t, store) = crash("crash-full", false);
        assert_eq!(store.block().unwrap(), Some(10));
        assert_eq!(store.counts().unwrap().1, 10);
        assert!(store.repaired(), "no full repair ran");
    }

    #[test]
    fn warming_reads_and_changes_nothing() {
        let t = tmp("warm");
        let store = Store::open(&t.0.join("s.redb"), 1 << 24).unwrap();
        let key = B256::repeat_byte(3);
        let slots = |n: u64, v: u8| ContractChange {
            wipe: false,
            slots: (0..n)
                .map(|i| (keccak256(i.to_be_bytes()), Some(vec![v, 1])))
                .collect(),
        };
        let layer = store
            .view(&[])
            .apply(&[(key, slots(20_000, 1))].into())
            .unwrap();
        store.commit_block(&layer, 1, B256::ZERO).unwrap();
        let before = store.counts().unwrap();
        let c: Changes = [(key, slots(50, 2)), (B256::repeat_byte(4), slots(2, 2))].into();
        store.view(&[]).warm(&c).unwrap();
        assert_eq!(store.counts().unwrap(), before);
        assert!(
            store
                .view(&[])
                .contract(&Layer::default(), &key)
                .unwrap()
                .unwrap()
                .depth
                >= 2,
            "deep enough that the levels above the cached one are read too"
        );
    }

    #[test]
    fn depths_grow_with_the_slots() {
        assert_eq!(depth_for(0), 0);
        assert_eq!(depth_for(SMALL), 0);
        assert_eq!(depth_for(SMALL + 1), 1);
        assert_eq!(depth_for(16 * 1024), 1);
        assert_eq!(depth_for(16 * 1024 + 1), 2);
        assert_eq!(depth_for(u64::MAX), MAX_DEPTH);
    }

    #[test]
    fn prefixes_and_their_ranges_agree() {
        let k = B256::repeat_byte(0xab);
        assert_eq!(prefix_of(&k, 0), 0);
        assert_eq!(prefix_of(&k, 3), 0xaba);
        let (lo, hi) = prefix_range(0xaba, 3);
        assert!(lo <= k && k <= hi);
        assert_eq!(prefix_of(&lo, 3), 0xaba);
        assert_eq!(prefix_of(&hi, 3), 0xaba);
        assert_eq!(prefix_range(0, 0), (B256::ZERO, B256::repeat_byte(0xff)));
        let (lo, hi) = prefix_range(0x1234567, 7);
        assert_eq!(&lo[..4], &[0x12, 0x34, 0x56, 0x70]);
        assert_eq!(&hi[..4], &[0x12, 0x34, 0x56, 0x7f]);
    }

    #[test]
    fn subtrees_encode_and_decode() {
        for s in [
            Sub::Leaf(vec![1, 2, 3], vec![0x82, 1, 2]),
            Sub::Ext(vec![4], NodeRef::Hash(B256::repeat_byte(7))),
            Sub::Branch(NodeRef::Hash(B256::repeat_byte(9))),
        ] {
            assert_eq!(Sub::decode(&s.encode()).unwrap(), s);
        }
    }

    /// Random blocks over contracts small and large, with deletions, wipes and contracts
    /// that grow past and shrink below the cached depths: every root the layers give is
    /// the root rebuilt from all the slots, through layers stacked, committed and reopened.
    #[test]
    fn every_root_is_the_root_of_all_the_slots() {
        let t = tmp("roots");
        let path = t.0.join("s.redb");
        let mut rng = Rng(0x9e3779b97f4a7c15);
        let accounts: Vec<B256> = (0..6u8).map(|i| keccak256([i])).collect();
        let mut truth: BTreeMap<B256, BTreeMap<B256, Vec<u8>>> = BTreeMap::new();
        let mut layers: Vec<Layer> = vec![];
        let mut store = Store::open(&path, 1 << 24).unwrap();
        for block in 0..40u64 {
            let mut changes = Changes::new();
            for (ai, a) in accounts.iter().enumerate() {
                if rng.next().is_multiple_of(3) {
                    continue;
                }
                let mut ch = ContractChange::default();
                let t = truth.entry(*a).or_default();
                if ai == 5 && block % 9 == 4 {
                    ch.wipe = true;
                    t.clear();
                }
                // Account 0 grows fast to a cached depth of 2, then shrinks.
                let n = match (ai, block) {
                    (0, 0..=14) => 3000,
                    (0, _) => 1500,
                    _ => 1 + rng.next() % 40,
                };
                let keys: Vec<B256> = t.keys().copied().collect();
                for _ in 0..n {
                    let delete = !keys.is_empty()
                        && (rng.next().is_multiple_of(4) || (ai == 0 && block > 14));
                    let k = if delete || (!keys.is_empty() && rng.next().is_multiple_of(5)) {
                        keys[(rng.next() % keys.len() as u64) as usize]
                    } else {
                        keccak256(rng.next().to_be_bytes())
                    };
                    let v = if delete {
                        None
                    } else {
                        let x = rng.next() >> (rng.next() % 64);
                        let b = x.to_be_bytes();
                        let z = b.iter().take_while(|b| **b == 0).count();
                        (z < 8).then(|| b[z..].to_vec())
                    };
                    match &v {
                        Some(v) => t.insert(k, v.clone()),
                        None => t.remove(&k),
                    };
                    ch.slots.insert(k, v);
                }
                changes.insert(*a, ch);
            }
            let layer = {
                let refs: Vec<&Layer> = layers.iter().collect();
                store.view(&refs).apply(&changes).unwrap()
            };
            for (a, root) in &layer.roots {
                assert_eq!(*root, expected(&truth[a]), "block {block}");
            }
            layers.push(layer);
            // Commit all but the last three, as finality would; reopen now and then.
            while layers.len() > 3 {
                let l = layers.remove(0);
                store.commit(&l, &[("block", block)]).unwrap();
            }
            if block % 10 == 9 {
                drop(store);
                store = Store::open(&path, 1 << 24).unwrap();
            }
        }
        for l in layers.drain(..) {
            store.commit(&l, &[("block", 39)]).unwrap();
        }
        let mut seen = 0;
        store
            .for_each_root(|a, root| {
                assert_eq!(root, expected(&truth[&a]));
                seen += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, truth.values().filter(|t| !t.is_empty()).count());
        let (contracts, slots, _) = store.counts().unwrap();
        assert_eq!(contracts, seen as u64);
        assert_eq!(slots, truth.values().map(|t| t.len() as u64).sum::<u64>());
        assert_eq!(store.block().unwrap(), Some(39));
    }
}
