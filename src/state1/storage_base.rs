//! The storage part of a state1 base (docs/state1-storage.md): for each contract with
//! storage, its form (small, inline in its account bucket's companion record, or large, cut
//! at `b` bucket bits), and the objects the base writes for it: companion records, storage
//! path and bucket records, and node records below a split bucket. The objects are
//! described here; their bytes are the record codecs' (`ethswarm_verify::state1::storage`).
//! Every object is a function of the storage alone, so a rerun emits the same ones.

use alloy::primitives::{B256, U256, keccak256};
use anyhow::{Result, bail, ensure};
use ethswarm_verify::state1::account::EMPTY_ROOT;
use ethswarm_verify::state1::rlp;
use ethswarm_verify::state1::trie::{NodeRef, branch_rlp, nibbles, streamed_root, subtree_rlp};

/// The deepest bucket bits.
pub const MAX_BITS: u32 = 28;
/// The entry bytes a large contract's bucket averages at most: two thirds of a record
/// (state1-storage.md, *Choosing `b`*).
pub const PER_BUCKET: u64 = 2722;

/// One slot entry's bytes: the key, a length and the value.
pub fn entry_len(value: &[u8]) -> u64 {
    32 + 1 + value.len() as u64
}

/// The bucket bits of a large contract whose slot entries take `bytes`, before the branch
/// check: the smallest at which a bucket averages at most [`PER_BUCKET`] bytes, never one
/// more than a multiple of 4 (a top of eight nodes does not fit a record).
pub fn bits_for(bytes: u64) -> u32 {
    let mut b = 0;
    while b < MAX_BITS && bytes > PER_BUCKET << b {
        b += 1;
    }
    if b % 4 == 1 { b + 1 } else { b }
}

fn nibble(k: &B256, i: usize) -> u8 {
    let byte = k[i / 2];
    if i.is_multiple_of(2) {
        byte >> 4
    } else {
        byte & 15
    }
}

/// The first depth at which a node on an existing path is not a branch, among the depths
/// below `depth`: a group of keys sharing `k` nibbles is a branch at depth `k` only if its
/// first and last key differ at nibble `k`. `keys` sorted.
pub fn first_non_branch(keys: &[B256], depth: usize) -> Option<usize> {
    for k in 0..depth {
        let mut start = 0;
        while start < keys.len() {
            let mut end = start + 1;
            while end < keys.len()
                && (0..k).all(|i| nibble(&keys[end], i) == nibble(&keys[start], i))
            {
                end += 1;
            }
            if nibble(&keys[start], k) == nibble(&keys[end - 1], k) {
                return Some(k);
            }
            start = end;
        }
    }
    None
}

/// A small contract's slot entries take at most this many bytes (owner's decision,
/// 2026-12-10: `T` = 1,024 to start).
pub const SMALL_BYTES: u64 = ethswarm_verify::state1::sslice::SMALL_BYTES as u64;
/// Slot entries a storage bucket record holds, in the base and in slices (the codecs').
pub const BUCKET_ROOM: u64 = ethswarm_verify::state1::storage::MAX_BUCKET_ENTRIES as u64;
/// A companion record's room for entries: 4,096 less the header, form and count.
pub const COMPANION_ROOM: u64 = 4096 - 5 - 1 - 2;

/// A slot: its hashed key and its value, big-endian without leading zeros.
pub type Slot = (B256, Vec<u8>);

/// A contract's entry in a companion record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompanionEntry {
    Small(Vec<Slot>),
    Large(u8),
}

impl CompanionEntry {
    /// Its bytes in a companion record, after the account key.
    fn len(&self) -> u64 {
        match self {
            Self::Small(slots) => 1 + 2 + slots.iter().map(|(_, v)| entry_len(v)).sum::<u64>(),
            Self::Large(_) => 1 + 1,
        }
    }
}

/// A companion record's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Companion {
    List(Vec<(B256, CompanionEntry)>),
    /// The children holding a record: bits 0 and 1 for the bucket's own record (its two
    /// 6-nibble paths), a nibble's bit below that.
    Split(u16),
}

/// A storage bucket's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bucket {
    Slots(Vec<Slot>),
    /// The RLP of each of its top nodes, `None` for an empty one.
    Split(Vec<Option<Vec<u8>>>),
}

/// A storage node record's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeForm {
    Slots(Vec<Slot>),
    Node(Vec<u8>),
}

/// One object of the storage base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object {
    /// The companion of account bucket `bucket` (23 bits), at account nibble path `path`
    /// below it (empty: the bucket's own record).
    Companion {
        bucket: u32,
        path: Vec<u8>,
        record: Companion,
    },
    /// A large contract's path record of `(D − 1)`-nibble prefix `prefix`: the children of
    /// the branch nodes at depths 0 to `D − 1` on it.
    Path {
        account: B256,
        /// The contract's bucket bits.
        bits: u8,
        prefix: u64,
        groups: Vec<[NodeRef; 16]>,
    },
    /// A large contract's bucket of `b`-bit prefix `prefix`.
    Bucket {
        account: B256,
        /// The contract's bucket bits.
        bits: u8,
        prefix: u64,
        bucket: Bucket,
    },
    /// A node record below a split bucket, at slot-key nibble path `path`.
    Node {
        account: B256,
        path: Vec<u8>,
        node: NodeForm,
    },
}

/// The leading `bits` bits of a key.
pub fn prefix(k: &B256, bits: u32) -> u64 {
    if bits == 0 {
        return 0;
    }
    u64::from_be_bytes(k[..8].try_into().expect("8")) >> (64 - bits)
}

/// A contract's entry: small if its slots fit [`SMALL_BYTES`], else large with its bits.
pub fn entry(slots: &[Slot]) -> CompanionEntry {
    if slots.iter().map(|(_, v)| entry_len(v)).sum::<u64>() <= SMALL_BYTES {
        CompanionEntry::Small(slots.to_vec())
    } else {
        CompanionEntry::Large(bits_of(slots) as u8)
    }
}

/// A large contract's bucket bits: by size, then lowered until every node above the cut is
/// a branch (state1-storage.md, *Choosing `b`*). `slots` sorted by key.
pub fn bits_of(slots: &[Slot]) -> u32 {
    let bits = bits_for(slots.iter().map(|(_, v)| entry_len(v)).sum());
    let keys: Vec<B256> = slots.iter().map(|(k, _)| *k).collect();
    match first_non_branch(&keys, bits.div_ceil(4) as usize) {
        Some(k) => bits.min(4 * k as u32),
        None => bits,
    }
}

fn leaf_entries(slots: &[Slot]) -> Vec<(B256, Vec<u8>)> {
    slots.iter().map(|(k, v)| (*k, rlp::bytes(v))).collect()
}

/// The reference to the node at `depth` above `slots` (all sharing `depth` nibbles).
#[cfg(test)]
fn node_ref(slots: &[Slot], depth: usize) -> Result<NodeRef> {
    Ok(match subtree_rlp(&leaf_entries(slots), depth)? {
        Some(n) => NodeRef::of(&n),
        None => NodeRef::Empty,
    })
}

fn fits(slots: &[Slot], room: u64) -> bool {
    slots.iter().map(|(_, v)| entry_len(v)).sum::<u64>() <= room
}

/// The slots whose keys start with `path` (nibbles), from sorted `slots`.
fn under<'a>(slots: &'a [Slot], path: &[u8]) -> &'a [Slot] {
    let start = slots.partition_point(|(k, _)| nibbles(k)[..path.len()] < *path);
    let end = start + slots[start..].partition_point(|(k, _)| nibbles(k)[..path.len()] == *path);
    &slots[start..end]
}

/// The node records below a node held in a record at `path`, whose RLP is `node`: one at
/// each child's path, slots if they fit, else the child node and its children in turn.
fn nodes_below(
    account: B256,
    slots: &[Slot],
    path: &[u8],
    node: &[u8],
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<()> {
    use ethswarm_verify::state1::trie::Node;
    // An embedded child (under 32 bytes) has no record of its own: it is in its parent's
    // RLP (state1-storage.md, *Embedded nodes*).
    let children: Vec<Vec<u8>> = match Node::decode(node)? {
        Node::Leaf { .. } => vec![],
        Node::Extension { path: k, child } => match child {
            NodeRef::Hash(_) => vec![[path, &k[..]].concat()],
            _ => vec![],
        },
        Node::Branch { children } => (0..16u8)
            .filter(|&i| matches!(children[i as usize], NodeRef::Hash(_)))
            .map(|i| [path, &[i][..]].concat())
            .collect(),
    };
    for p in children {
        let below = under(slots, &p);
        // The record: header, the path with its u16 length, the form, the count.
        let room = 4096 - 5 - (2 + p.len() as u64) - 1 - 2;
        if fits(below, room) {
            emit(Object::Node {
                account,
                path: p,
                node: NodeForm::Slots(below.to_vec()),
            })?;
        } else {
            let n = subtree_rlp(&leaf_entries(below), p.len())?.expect("non-empty");
            emit(Object::Node {
                account,
                path: p.clone(),
                node: NodeForm::Node(n.clone()),
            })?;
            nodes_below(account, below, &p, &n, emit)?;
        }
    }
    Ok(())
}

/// The objects of bucket `b` of a large contract cut at `bits`, whose slots are `mine`
/// (sorted by key): the bucket record, and the node records below it if it splits. Returns
/// the references at depth `D` under the bucket, in prefix order, for the path records.
pub(crate) fn bucket_objects(
    account: B256,
    mine: &[Slot],
    bits: u32,
    b: u64,
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<Vec<NodeRef>> {
    let depth = bits.div_ceil(4) as usize;
    let tops = 1usize << (4 * depth as u32 - bits);
    let mut top_nodes = Vec::with_capacity(tops);
    for t in 0..tops {
        let d_prefix = (b << (4 * depth as u32 - bits)) | t as u64;
        let path: Vec<u8> = (0..depth)
            .map(|j| ((d_prefix >> (4 * (depth - 1 - j))) & 15) as u8)
            .collect();
        let sub = under(mine, &path);
        let n = subtree_rlp(&leaf_entries(sub), depth)?;
        top_nodes.push((path, sub, n));
    }
    if fits(mine, BUCKET_ROOM) {
        emit(Object::Bucket {
            account,
            bits: bits as u8,
            prefix: b,
            bucket: Bucket::Slots(mine.to_vec()),
        })?;
    } else {
        emit(Object::Bucket {
            account,
            bits: bits as u8,
            prefix: b,
            bucket: Bucket::Split(top_nodes.iter().map(|(_, _, n)| n.clone()).collect()),
        })?;
        for (path, sub, n) in &top_nodes {
            if let Some(n) = n {
                nodes_below(account, sub, path, n, emit)?;
            }
        }
    }
    Ok(top_nodes
        .iter()
        .map(|(_, _, n)| n.as_deref().map_or(NodeRef::Empty, NodeRef::of))
        .collect())
}

/// Memory: all of the contract's slots, and `2 · 16^D` references for its path records (at
/// `D` = 6, about 1.3 GB; `D` = 7 only for a contract of over a hundred million slots).
///
/// The objects of one large contract cut at `bits`: every bucket (with node records below a
/// split one) in prefix order, then every path record. `slots` sorted by key. Returns the
/// storage root the records rebuild.
pub fn large_objects(
    account: B256,
    slots: &[Slot],
    bits: u32,
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<B256> {
    let depth = bits.div_ceil(4) as usize;
    // The references at depth `depth`, by its nibble prefix, for the path records.
    let mut refs: Vec<NodeRef> = vec![NodeRef::Empty; 1 << (4 * depth)];
    let mut i = 0;
    for b in 0..1u64 << bits {
        let end = i + slots[i..].partition_point(|(k, _)| prefix(k, bits) == b);
        let mine = &slots[i..end];
        i = end;
        let first = (b << (4 * depth as u32 - bits)) as usize;
        for (t, r) in bucket_objects(account, mine, bits, b, emit)?
            .into_iter()
            .enumerate()
        {
            refs[first + t] = r;
        }
    }
    let root_of = |r: &NodeRef| match r {
        NodeRef::Empty => EMPTY_ROOT,
        NodeRef::Hash(h) => *h,
        NodeRef::Inline(n) => keccak256(n),
    };
    if depth == 0 {
        return Ok(root_of(&refs[0]));
    }
    // The branch nodes above, depth by depth up to the root: groups[k][p] are the children
    // of the node at the k-nibble prefix p.
    let mut groups: Vec<Vec<[NodeRef; 16]>> = vec![vec![]; depth];
    let mut below = refs;
    for k in (0..depth).rev() {
        let level: Vec<[NodeRef; 16]> = below
            .chunks(16)
            .map(|c| std::array::from_fn(|j| c[j].clone()))
            .collect();
        below = level
            .iter()
            .map(|g| {
                if g.iter().all(|r| *r == NodeRef::Empty) {
                    NodeRef::Empty
                } else {
                    NodeRef::of(&branch_rlp(g))
                }
            })
            .collect();
        groups[k] = level;
    }
    for q in 0..1u64 << (4 * (depth - 1)) {
        let path: Vec<[NodeRef; 16]> = (0..depth)
            .map(|k| groups[k][(q >> (4 * (depth - 1 - k))) as usize].clone())
            .collect();
        emit(Object::Path {
            account,
            bits: bits as u8,
            prefix: q,
            groups: path,
        })?;
    }
    Ok(root_of(&below[0]))
}

/// The companion objects of one account bucket from its contracts' entries, sorted by
/// account key: one record if they fit, else split along the account key's nibbles.
pub fn companion_objects(
    bucket: u32,
    entries: &[(B256, CompanionEntry)],
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<()> {
    companion_at(bucket, entries, &[], emit)
}

fn companion_at(
    bucket: u32,
    entries: &[(B256, CompanionEntry)],
    path: &[u8],
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<()> {
    let bytes: u64 = entries.iter().map(|(_, e)| 32 + e.len()).sum();
    if bytes <= COMPANION_ROOM {
        return emit(Object::Companion {
            bucket,
            path: path.to_vec(),
            record: Companion::List(entries.to_vec()),
        });
    }
    // The children: the bucket's two 6-nibble paths, or the next nibble below a path.
    let children: Vec<(u16, Vec<u8>)> = if path.is_empty() {
        let base: Vec<u8> = (0..5)
            .map(|j| ((bucket >> (19 - 4 * j)) & 15) as u8)
            .collect();
        (0..2u8)
            .map(|low| {
                let sixth = (((bucket & 7) << 1) as u8) | low;
                (low as u16, [&base[..], &[sixth]].concat())
            })
            .collect()
    } else {
        (0..16u8)
            .map(|n| (n as u16, [path, &[n][..]].concat()))
            .collect()
    };
    let mut mask = 0u16;
    let mut parts = vec![];
    for (bit, p) in children {
        let start = entries.partition_point(|(k, _)| nibbles(k)[..p.len()] < *p);
        let end = start + entries[start..].partition_point(|(k, _)| nibbles(k)[..p.len()] == *p);
        if end > start {
            mask |= 1 << bit;
            parts.push((p, start..end));
        }
    }
    emit(Object::Companion {
        bucket,
        path: path.to_vec(),
        record: Companion::Split(mask),
    })?;
    for (p, r) in parts {
        companion_at(bucket, &entries[r], &p, emit)?;
    }
    Ok(())
}

/// Account buckets (23-bit prefixes).
pub const ACCOUNT_BUCKETS: u32 = 1 << 23;

/// The storage base's objects from account bucket `from` on, in account-key order: each
/// large contract's objects as it comes, each bucket's companion after its contracts, an
/// empty companion for every bucket without one, up to bucket `to` (`ACCOUNT_BUCKETS` for a
/// whole base; less only in tests). Stops at a bucket boundary once `go` says so, and returns
/// the next bucket to start from (`to` when done), so a run in steps emits every object once
/// and the same ones.
///
/// Memory: one contract's slots, except a contract of more than [`HUGE_SLOTS`] slots,
/// which is read from the database twice instead ([`super::storage_huge`]). Such a
/// contract's records are emitted before its root is checked: on an error, what was emitted
/// since the last bucket boundary is not part of the base (the staging's resume cuts it off).
/// The caller keeps the database unwritten while this runs (the staging opens it alone):
/// each pass over a huge contract reads it in a transaction of its own.
pub fn base_objects(
    store: &super::storage::Store,
    from: u32,
    to: u32,
    go: impl FnMut() -> bool,
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<u32> {
    base_objects_upto(store, from, to, HUGE_SLOTS, go, emit)
}

/// The slots above which a contract's objects are streamed from the database instead of
/// built from its slots in memory: 4 Mi slots, a few hundred MB. Mainnet's largest, XEN,
/// has about 175 M (some 50 GB in memory). The objects are the same either way.
pub const HUGE_SLOTS: u64 = 1 << 22;

/// [`base_objects`] with the threshold of a huge contract given: lower only in tests, which
/// stream every contract to compare.
pub(crate) fn base_objects_upto(
    store: &super::storage::Store,
    from: u32,
    to: u32,
    huge: u64,
    mut go: impl FnMut() -> bool,
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<u32> {
    if from >= to {
        return Ok(from);
    }
    let mut start = [0u8; 32];
    start[..4].copy_from_slice(&(from << 9).to_be_bytes());
    let mut next = from;
    let mut current: Option<(u32, Vec<(B256, CompanionEntry)>)> = None;
    let mut stopped = false;
    let view = store.view(&[]);
    store.for_each_contract_slots_upto(&B256::from(start), huge, |key, contract, slots| {
        let b = prefix(&key, 23) as u32;
        if b >= to {
            return Ok(false);
        }
        if current.as_ref().map(|c| c.0) != Some(b) {
            if let Some((cb, entries)) = current.take() {
                companion_objects(cb, &entries, emit)?;
                next = cb + 1;
            }
            if !go() {
                stopped = true;
                return Ok(false);
            }
            for empty in next..b {
                companion_objects(empty, &[], emit)?;
            }
            current = Some((b, vec![]));
        }
        let Some(slots) = slots else {
            // A huge contract: streamed, its records checked against its root at the end.
            // What it emitted before a failed check is past the staging's checkpoint, which
            // a resume cuts off.
            let Some(bits) = super::storage_huge::bits(store, &contract)? else {
                // Small after all (only below the mainnet threshold, in tests).
                let slots = super::storage_huge::load(store, &contract)?;
                current
                    .as_mut()
                    .expect("set")
                    .1
                    .push((key, CompanionEntry::Small(slots)));
                return Ok(true);
            };
            // A contract of over `SMALL` slots has cached subtrees (the store rebuilds them
            // whenever `depth_for` is above its depth), so its root is never read from all
            // its slots; at depth 0 only in tests, a few slots.
            ensure!(
                contract.depth > 0 || contract.count <= super::storage::SMALL,
                "storage: account bucket {b}: {key} has {} slots and no cached subtrees",
                contract.count
            );
            let root = super::storage_huge::objects(store, key, &contract, bits, emit)?;
            let want = view.root(&contract)?;
            ensure!(
                root == want,
                "storage: account bucket {b}: the records of {key} rebuild {root}, its storage \
                 root is {want}"
            );
            current
                .as_mut()
                .expect("set")
                .1
                .push((key, CompanionEntry::Large(bits as u8)));
            return Ok(true);
        };
        let e = entry(slots);
        if let CompanionEntry::Large(bits) = e {
            // The records must rebuild the contract's storage root before any is written: the
            // database's cached root, or for a contract without cached subtrees the root of
            // the slots already read.
            let mut objects = vec![];
            let root = large_objects(key, slots, bits as u32, &mut |o| {
                objects.push(o);
                Ok(())
            })?;
            let want = if contract.depth == 0 {
                streamed_root(slots.iter().map(|(k, v)| Ok((*k, rlp::bytes(v)))))?
            } else {
                view.root(&contract)?
            };
            ensure!(
                root == want,
                "storage: account bucket {b}: the records of {key} rebuild {root}, its storage \
                 root is {want}"
            );
            for o in objects {
                emit(o)?;
            }
        }
        current.as_mut().expect("set").1.push((key, e));
        Ok(true)
    })?;
    if stopped {
        return Ok(next);
    }
    if let Some((cb, entries)) = current.take() {
        companion_objects(cb, &entries, emit)?;
        next = cb + 1;
    }
    while next < to {
        if !go() {
            return Ok(next);
        }
        companion_objects(next, &[], emit)?;
        next += 1;
    }
    Ok(next)
}

/// The base's objects counted by kind, from [`base_objects`]: what it takes in records.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Counts {
    pub companions: u64,
    pub companion_splits: u64,
    pub small_contracts: u64,
    pub large_contracts: u64,
    pub paths: u64,
    pub buckets: u64,
    pub split_buckets: u64,
    pub nodes: u64,
    pub next_bucket: u32,
}

impl Counts {
    pub fn add(&mut self, o: &Object) {
        match o {
            Object::Companion { record, .. } => {
                self.companions += 1;
                match record {
                    Companion::Split(_) => self.companion_splits += 1,
                    Companion::List(l) => {
                        for (_, e) in l {
                            match e {
                                CompanionEntry::Small(_) => self.small_contracts += 1,
                                CompanionEntry::Large(_) => self.large_contracts += 1,
                            }
                        }
                    }
                }
            }
            Object::Path { .. } => self.paths += 1,
            Object::Bucket { bucket, .. } => {
                self.buckets += 1;
                if matches!(bucket, Bucket::Split(_)) {
                    self.split_buckets += 1;
                }
            }
            Object::Node { .. } => self.nodes += 1,
        }
    }
}

/// The identifier and bytes of `object` in the base of block `s` on chain `chain` (mainnet
/// cut), from the record codecs.
pub fn record(chain: u64, s: u64, object: &Object) -> Result<(B256, Vec<u8>)> {
    use ethswarm_verify::state1::records::Cut;
    use ethswarm_verify::state1::storage as codec;
    let slots = |s: &[Slot]| -> Vec<codec::Slot> {
        s.iter()
            .map(|(k, v)| (*k, U256::from_be_slice(v)))
            .collect()
    };
    let hash = |r: &NodeRef| -> Result<B256> {
        match r {
            NodeRef::Empty => Ok(B256::ZERO),
            NodeRef::Hash(h) => Ok(*h),
            NodeRef::Inline(_) => bail!("storage: an embedded node at or above the cut"),
        }
    };
    Ok(match object {
        Object::Companion {
            bucket,
            path,
            record,
        } => {
            let rec = match record {
                Companion::List(l) => codec::Companion::List(
                    l.iter()
                        .map(|(a, e)| {
                            (
                                *a,
                                match e {
                                    CompanionEntry::Small(s) => codec::Contract::Small(slots(s)),
                                    CompanionEntry::Large(b) => codec::Contract::Large(*b),
                                },
                            )
                        })
                        .collect(),
                ),
                Companion::Split(m) => codec::Companion::Split(*m),
            };
            if path.is_empty() {
                let place = codec::Place::Bucket {
                    cut: Cut::Mainnet,
                    prefix: *bucket,
                };
                (codec::id::companion(chain, s, *bucket), rec.encode(place)?)
            } else {
                let place = codec::Place::Below {
                    cut: Cut::Mainnet,
                    prefix: *bucket,
                    path,
                };
                (
                    codec::id::companion_at(chain, s, *bucket, path)?,
                    rec.encode(place)?,
                )
            }
        }
        Object::Path {
            account,
            bits,
            prefix,
            groups,
        } => {
            let rec = codec::StoragePath {
                prefix: u32::try_from(*prefix)?,
                groups: groups
                    .iter()
                    .map(|g| -> Result<[B256; 16]> {
                        let mut out = [B256::ZERO; 16];
                        for (o, r) in out.iter_mut().zip(g) {
                            *o = hash(r)?;
                        }
                        Ok(out)
                    })
                    .collect::<Result<_>>()?,
            };
            (
                codec::id::path(chain, s, account, rec.prefix),
                rec.encode(*bits)?,
            )
        }
        Object::Bucket {
            account,
            bits,
            prefix,
            bucket,
        } => {
            let rec = codec::StorageBucket {
                prefix: u32::try_from(*prefix)?,
                body: match bucket {
                    Bucket::Slots(s) => codec::SBody::Slots(slots(s)),
                    Bucket::Split(n) => codec::SBody::Nodes(
                        n.iter().map(|n| n.clone().unwrap_or_default()).collect(),
                    ),
                },
            };
            (
                codec::id::bucket(chain, s, account, rec.prefix),
                rec.encode(*bits)?,
            )
        }
        Object::Node {
            account,
            path,
            node,
        } => {
            let rec = codec::StorageNode {
                path: path.clone(),
                body: match node {
                    NodeForm::Slots(s) => codec::SBody::Slots(slots(s)),
                    NodeForm::Node(n) => codec::SBody::Nodes(vec![n.clone()]),
                },
            };
            (codec::id::node(chain, s, account, path)?, rec.encode()?)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::keccak256;
    use ethswarm_verify::state1::trie::Node;

    fn slots(n: u32, seed: u8, value_len: usize) -> Vec<Slot> {
        let mut s: Vec<Slot> = (0..n)
            .map(|i| {
                let k = keccak256([&[seed][..], &i.to_be_bytes()[..]].concat());
                let mut v = vec![0xabu8; value_len];
                v[0] = 1 + (i % 200) as u8;
                (k, v)
            })
            .collect();
        s.sort();
        s
    }

    fn root(slots: &[Slot]) -> B256 {
        match subtree_rlp(&leaf_entries(slots), 0).unwrap() {
            Some(n) => keccak256(n),
            None => unreachable!(),
        }
    }

    /// A reader of the objects: the value of `key`, checked against `root`.
    fn read(objects: &[Object], bits: u32, key: &B256, root: B256) -> Option<Vec<u8>> {
        let depth = bits.div_ceil(4) as usize;
        let nib = nibbles(key);
        let b = prefix(key, bits);
        let bucket = objects
            .iter()
            .find_map(|o| match o {
                Object::Bucket { prefix, bucket, .. } if *prefix == b => Some(bucket.clone()),
                _ => None,
            })
            .expect("every bucket written");
        let top = (prefix(key, 4 * depth as u32) & ((1 << (4 * depth as u32 - bits)) - 1)) as usize;
        let tops = 1usize << (4 * depth as u32 - bits);
        // The bucket's top nodes' references, and the key's walk below its own.
        let (refs, value) = match &bucket {
            Bucket::Slots(s) => {
                let refs: Vec<NodeRef> = (0..tops)
                    .map(|t| {
                        let d = (b << (4 * depth as u32 - bits)) | t as u64;
                        let path: Vec<u8> = (0..depth)
                            .map(|j| ((d >> (4 * (depth - 1 - j))) & 15) as u8)
                            .collect();
                        node_ref(under(s, &path), depth).unwrap()
                    })
                    .collect();
                (
                    refs,
                    s.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()),
                )
            }
            Bucket::Split(ns) => {
                let refs: Vec<NodeRef> = ns
                    .iter()
                    .map(|n| n.as_deref().map_or(NodeRef::Empty, NodeRef::of))
                    .collect();
                let mut value = None;
                if let Some(n) = &ns[top] {
                    let (mut node, mut at) = (n.clone(), depth);
                    loop {
                        let next = match Node::decode(&node).unwrap() {
                            Node::Leaf { path, value: v } => {
                                if path[..] == nib[at..] {
                                    value = Some(rlp::as_bytes(&v).unwrap().to_vec());
                                }
                                break;
                            }
                            Node::Extension { path, .. } => {
                                if nib[at..at + path.len()] != path[..] {
                                    break;
                                }
                                at + path.len()
                            }
                            Node::Branch { children } => {
                                if children[nib[at] as usize] == NodeRef::Empty {
                                    break;
                                }
                                at + 1
                            }
                        };
                        let child_ref = match Node::decode(&node).unwrap() {
                            Node::Extension { child, .. } => child,
                            Node::Branch { children } => children[nib[at] as usize].clone(),
                            Node::Leaf { .. } => unreachable!(),
                        };
                        let rec = objects
                            .iter()
                            .find_map(|o| match o {
                                Object::Node { path, node, .. } if path[..] == nib[..next] => {
                                    Some(node.clone())
                                }
                                _ => None,
                            })
                            .expect("a record at every child");
                        match rec {
                            NodeForm::Slots(s) => {
                                assert_eq!(node_ref(&s, next).unwrap(), child_ref);
                                value = s.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                                break;
                            }
                            NodeForm::Node(n) => {
                                assert_eq!(NodeRef::of(&n), child_ref);
                                node = n;
                                at = next;
                            }
                        }
                    }
                }
                (refs, value)
            }
        };
        // Up through the path record's groups to the root.
        let rebuilt = if depth == 0 {
            match &refs[0] {
                NodeRef::Hash(h) => *h,
                NodeRef::Inline(n) => keccak256(n),
                NodeRef::Empty => unreachable!(),
            }
        } else {
            let q = prefix(key, 4 * (depth as u32 - 1));
            let groups = objects
                .iter()
                .find_map(|o| match o {
                    Object::Path { prefix, groups, .. } if *prefix == q => Some(groups.clone()),
                    _ => None,
                })
                .expect("every path written");
            let first = (b << (4 * depth as u32 - bits)) as usize & 15 & !(tops - 1);
            for (t, r) in refs.iter().enumerate() {
                assert_eq!(groups[depth - 1][first + t], *r, "bucket against its group");
            }
            for k in (1..depth).rev() {
                let r = NodeRef::of(&branch_rlp(&groups[k]));
                assert_eq!(
                    groups[k - 1][nib[k - 1] as usize],
                    r,
                    "group {k} against its parent"
                );
            }
            keccak256(branch_rlp(&groups[0]))
        };
        assert_eq!(rebuilt, root);
        value
    }

    fn check(slots: &[Slot], bits: u32) -> Vec<Object> {
        let account = B256::repeat_byte(7);
        let mut objects = vec![];
        let rebuilt = large_objects(account, slots, bits, &mut |o| {
            objects.push(o);
            Ok(())
        })
        .unwrap();
        assert_eq!(rebuilt, root(slots), "the root the records rebuild");
        let buckets = objects
            .iter()
            .filter(|o| matches!(o, Object::Bucket { .. }))
            .count();
        assert_eq!(buckets, 1 << bits);
        let r = root(slots);
        for (k, v) in slots.iter().step_by(7) {
            assert_eq!(read(&objects, bits, k, r).as_ref(), Some(v));
        }
        let absent = keccak256(b"absent");
        assert_eq!(read(&objects, bits, &absent, r), None);
        // Every object is a record the codecs write and read back.
        let mut ids = std::collections::HashSet::new();
        for o in &objects {
            let (id, rec) = record(1, 9, o).unwrap();
            assert!(rec.len() <= 4096);
            assert!(ids.insert(id), "one identifier per record");
        }
        objects
    }

    #[test]
    fn large_contracts_are_cut_and_read_back_at_every_kind_of_bits() {
        for (n, bits) in [(60, 0), (200, 2), (400, 3), (900, 4), (3000, 6)] {
            let s = slots(n, n as u8, 12);
            check(&s, bits);
        }
    }

    #[test]
    fn an_overfull_bucket_is_split_and_read_through_its_nodes() {
        // 400 slots of 65 bytes at 2 bits: four buckets of about 100, each over a record.
        let s = slots(400, 9, 32);
        let objects = check(&s, 2);
        assert!(objects.iter().any(|o| matches!(
            o,
            Object::Bucket {
                bucket: Bucket::Split(_),
                ..
            }
        )));
        assert!(objects.iter().any(|o| matches!(o, Object::Node { .. })));
        // At 0 bits: the root itself is split.
        check(&s, 0);
    }

    #[test]
    fn the_base_runs_in_steps_and_emits_every_bucket_once() {
        use crate::state1::storage::{ContractChange, Store};
        let dir = std::env::temp_dir().join(format!("state1-storage-base-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("s.redb"), 1 << 24).unwrap();
        // Three contracts: two small ones in one account bucket, a large one elsewhere, all
        // in the first 2^16 account buckets, the ones the test runs over.
        const TO: u32 = 1 << 16;
        let mut changes = std::collections::BTreeMap::new();
        let mut put = |key: B256, s: Vec<Slot>| {
            changes.insert(
                key,
                ContractChange {
                    wipe: false,
                    slots: s.into_iter().map(|(k, v)| (k, Some(v))).collect(),
                },
            );
        };
        let mut a = [0u8; 32];
        a[1] = 0x10;
        put(B256::from(a), slots(3, 1, 4));
        a[31] = 1;
        put(B256::from(a), slots(5, 2, 4));
        let mut l = [0u8; 32];
        l[0] = 0x01;
        l[1] = 0xf0;
        put(B256::from(l), slots(300, 3, 20));
        let layer = store.view(&[]).apply(&changes).unwrap();
        store.commit_block(&layer, 1, B256::ZERO).unwrap();
        let run = |stop_every: u32| {
            let (mut all, mut from, mut n) = (vec![], 0u32, 0u32);
            while from < TO {
                from = base_objects(
                    &store,
                    from,
                    TO,
                    || {
                        n += 1;
                        n % stop_every != 0
                    },
                    &mut |o| {
                        all.push(o);
                        Ok(())
                    },
                )
                .unwrap();
            }
            all
        };
        let once = run(u32::MAX);
        assert_eq!(run(1_003), once, "a run in steps emits the same objects");
        let mut c = Counts::default();
        once.iter().for_each(|o| c.add(o));
        assert_eq!(c.companions, TO as u64);
        assert_eq!((c.small_contracts, c.large_contracts), (2, 1));
        let bits = bits_of(&slots(300, 3, 20));
        assert_eq!(c.buckets, 1 << bits);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn small_and_large_entries_follow_the_threshold() {
        let small = slots(10, 1, 20);
        assert!(matches!(entry(&small), CompanionEntry::Small(_)));
        let big = slots(100, 2, 20);
        assert_eq!(entry(&big), CompanionEntry::Large(bits_of(&big) as u8));
        assert_eq!(bits_of(&big), 2);
    }

    fn one_fit(bucket: u32, entries: &[(B256, CompanionEntry)]) -> Vec<Object> {
        let mut out = vec![];
        companion_objects(bucket, entries, &mut |o| {
            out.push(o);
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn a_full_companion_is_split_along_the_account_key() {
        let bucket = 0x2a_bcdeu32 & ((1 << 23) - 1);
        // Account keys in the bucket: its 23 bits, then anything.
        let mut entries: Vec<(B256, CompanionEntry)> = (0..40u32)
            .map(|i| {
                let h = keccak256(i.to_be_bytes());
                let mut k = [0u8; 32];
                let top = ((bucket as u64) << 41)
                    | (u64::from_be_bytes(h[..8].try_into().unwrap()) >> 23);
                k[..8].copy_from_slice(&top.to_be_bytes());
                k[8..].copy_from_slice(&h[8..]);
                (B256::from(k), entry(&slots(8, i as u8, 20)))
            })
            .collect();
        entries.sort_by_key(|e| e.0);
        let mut objects = vec![];
        companion_objects(bucket, &entries, &mut |o| {
            objects.push(o);
            Ok(())
        })
        .unwrap();
        // The bucket's own record is a split, and every contract is listed exactly once,
        // under a path its key starts with.
        assert!(
            matches!(&objects[0], Object::Companion { path, record: Companion::Split(m), .. } if path.is_empty() && *m != 0 && *m < 4)
        );
        let mut listed = vec![];
        for o in &objects {
            if let Object::Companion {
                path,
                record: Companion::List(l),
                ..
            } = o
            {
                assert!(path.len() >= 6);
                for (k, _) in l {
                    assert_eq!(nibbles(k)[..path.len()], path[..]);
                    listed.push(*k);
                }
            }
        }
        listed.sort();
        assert_eq!(listed, entries.iter().map(|e| e.0).collect::<Vec<_>>());
        // Each companion, the split ones too, is a record the codecs write and read back.
        for o in objects.iter().chain(&one_fit(bucket, &entries[..3])) {
            record(1, 9, o).unwrap();
        }
        // A bucket that fits: one list.
        let mut one = vec![];
        companion_objects(bucket, &entries[..3], &mut |o| {
            one.push(o);
            Ok(())
        })
        .unwrap();
        assert!(
            matches!(&one[..], [Object::Companion { record: Companion::List(l), .. }] if l.len() == 3)
        );
    }

    /// The records this writer stages, read through the published reader
    /// (`ethswarm_verify::state1::read::Base`, its `slot` in `sread.rs`: what the wasm module
    /// reads slots with, through `SlotRead`): large contracts cut at 0, 3, 4 and 6 bits (split
    /// buckets with one and two top nodes, a node record of nodes, path records at depth 2),
    /// small contracts and a split companion, every slot and an absent one (issue 177;
    /// before, each side was tested against a reader or a writer of its own).
    #[test]
    fn the_published_reader_reads_what_this_writer_stages() {
        use ethswarm_verify::state1::account::Account;
        use ethswarm_verify::state1::read::Base;
        use ethswarm_verify::state1::records::{Cut, Origin};
        use std::collections::{BTreeSet, HashMap};
        const CHAIN: u64 = 1;
        const S: u64 = 9;
        // A slot: its raw key (what a reader asks for), its trie key, its value.
        type Raw = (B256, B256, Vec<u8>);
        // Slot `i` of a contract keyed `seed`: the raw slot, its key, a value of `len` bytes.
        let contract = |n: u32, seed: u8, len: usize| -> Vec<Raw> {
            let mut v: Vec<_> = (0..n)
                .map(|i| {
                    let raw = keccak256([&[seed, 0xee][..], &i.to_be_bytes()[..]].concat());
                    let mut value = vec![0xabu8; len];
                    value[0] = 1 + (i % 200) as u8;
                    (raw, keccak256(raw), value)
                })
                .collect();
            v.sort_by_key(|(_, k, _)| *k);
            v
        };
        let keyed =
            |c: &[Raw]| -> Vec<Slot> { c.iter().map(|(_, k, v)| (*k, v.clone())).collect() };
        // Account keys in one account bucket, enough contracts to split its companion.
        let bucket = 0x15_e6f7u32;
        let in_bucket = |i: u32| -> B256 {
            let h = keccak256([&b"acct"[..], &i.to_be_bytes()[..]].concat());
            let top =
                ((bucket as u64) << 41) | (u64::from_be_bytes(h[..8].try_into().unwrap()) >> 23);
            let mut k = [0u8; 32];
            k[..8].copy_from_slice(&top.to_be_bytes());
            k[8..].copy_from_slice(&h[8..]);
            B256::from(k)
        };
        let mut contracts: Vec<(B256, Vec<Raw>)> = (0..40u32)
            .map(|i| (in_bucket(i), contract(8, i as u8, 20)))
            .collect();
        // Large contracts among them, each cut at other bits (asserted below). `class` sorts a
        // slot's key into a group and `quota` says how many of each group to take, so that
        // chosen buckets overflow a record and are split.
        let large = |seed: u8, len: usize, class: &dyn Fn(&B256) -> usize, quota: &[usize]| {
            let mut v: Vec<Raw> = Vec::new();
            let mut taken = vec![0; quota.len()];
            let mut i = 0u32;
            while taken.iter().zip(quota).any(|(t, q)| t < q) {
                let raw = keccak256([&[seed, 0xee][..], &i.to_be_bytes()[..]].concat());
                let key = keccak256(raw);
                i += 1;
                let c = class(&key);
                if taken[c] < quota[c] {
                    taken[c] += 1;
                    // A value of its own for every slot, so a read of a neighbour fails.
                    let mut value = vec![0xab; len];
                    value[0] = 1 + (i % 251) as u8;
                    value[len - 1] = (i % 256) as u8;
                    v.push((raw, key, value));
                }
            }
            v.sort_by_key(|(_, k, _)| *k);
            v
        };
        // b = 0: one bucket record, no path record.
        let zero = large(0x90, 20, &|_| 0, &[25]);
        // b = 3: 150 of 300 slots under the 3-bit prefix 3, so that bucket is split, with two
        // top nodes; 70 of them share the first byte 0x60, more than a node record of slots
        // holds, so a node record below holds nodes.
        let three = large(
            0x91,
            32,
            &|k| {
                if k[0] == 0x60 {
                    0
                } else if k[0] >> 5 == 3 {
                    1
                } else {
                    2
                }
            },
            &[70, 80, 150],
        );
        // b = 4: one top node a bucket; 150 of 400 slots under key bytes below 0x20 split the
        // buckets 0 and 1.
        let four = large(0x93, 32, &|k| usize::from(k[0] >= 0x20), &[150, 250]);
        // b = 6: path records at depth 2, four top nodes per bucket.
        let six = large(0x92, 32, &|_| 0, &[1000]);
        let mut wanted_bits = vec![];
        for (n, (c, bits)) in [(zero, 0), (three, 3), (four, 4), (six, 6)]
            .into_iter()
            .enumerate()
        {
            let account = in_bucket(1000 + n as u32);
            wanted_bits.push((account, bits));
            contracts.push((account, c));
        }
        contracts.sort_by_key(|c| c.0);

        let mut records: HashMap<B256, Vec<u8>> = HashMap::new();
        let mut put = |o: Object| -> Result<()> {
            let (id, rec) = record(CHAIN, S, &o)?;
            assert!(
                records.insert(id, rec).is_none(),
                "one record per identifier"
            );
            Ok(())
        };
        let mut entries = vec![];
        // The accounts whose large contract wrote a split bucket, a node record of nodes.
        let (mut split, mut nodes) = (BTreeSet::new(), BTreeSet::new());
        for (account, c) in &contracts {
            let slots = keyed(c);
            let e = entry(&slots);
            if let Some((_, want)) = wanted_bits.iter().find(|(a, _)| a == account) {
                assert_eq!(e, CompanionEntry::Large(*want), "the bits of {account}");
            }
            if let CompanionEntry::Large(bits) = e {
                large_objects(*account, &slots, bits as u32, &mut |o| {
                    if matches!(
                        &o,
                        Object::Bucket {
                            bucket: Bucket::Split(_),
                            ..
                        }
                    ) {
                        split.insert(*account);
                    }
                    if matches!(
                        &o,
                        Object::Node {
                            node: NodeForm::Node(_),
                            ..
                        }
                    ) {
                        nodes.insert(*account);
                    }
                    put(o)
                })
                .unwrap();
            }
            entries.push((*account, e));
        }
        // b = 3 and 4 have their split buckets; b = 3 a node record of nodes too.
        let (three_at, four_at) = (wanted_bits[1].0, wanted_bits[2].0);
        assert!(
            split.contains(&three_at) && split.contains(&four_at),
            "{split:?}"
        );
        assert!(nodes.contains(&three_at), "{nodes:?}");
        let mut companion_split = false;
        companion_objects(bucket, &entries, &mut |o| {
            companion_split |= matches!(
                &o,
                Object::Companion {
                    record: Companion::Split(_),
                    ..
                }
            );
            put(o)
        })
        .unwrap();
        assert!(companion_split, "the companion is split");

        let base = Base {
            chain: CHAIN,
            origin: Origin {
                block: S,
                block_hash: B256::repeat_byte(0xbb),
            },
            cut: Cut::Mainnet,
            crown: vec![],
        };
        let mut fetch = |id: B256| {
            records
                .get(&id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no record {id}"))
        };
        for (account, c) in &contracts {
            let state = Account {
                nonce: 1,
                balance: U256::ZERO,
                storage_root: root(&keyed(c)),
                code_hash: keccak256(b"code"),
            };
            for (raw, _, value) in c {
                let got = base.slot(account, &state, raw, &mut fetch).unwrap();
                assert_eq!(got, U256::from_be_slice(value), "slot {raw} of {account}");
            }
            let absent = keccak256(b"never written");
            assert_eq!(
                base.slot(account, &state, &absent, &mut fetch).unwrap(),
                U256::ZERO
            );
        }
    }
}
