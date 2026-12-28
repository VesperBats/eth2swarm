//! Builds the storage part of a slice (docs/state1-storage.md, *Slices*): section 7, one
//! entry per contract whose storage changed, and the own sections of the large contracts
//! whose changes do not fit their entry.
//!
//! As the account sections (`super::slice`), every record follows from the two states the
//! slice lies between, however the changes between them were found: a contract's form at
//! each ([`Form`]), its slots that differ ([`SlotDelta`]) and its storage at the end
//! ([`EndState`]). So a merge writes byte for byte what a build from every block would.
//!
//! What a contract's entry is:
//! - Its account was removed with its slots in the slice, and it holds none at the end: form
//!   3. The one thing not read off the two states: the caller says it ([`ContractDelta::gone`]).
//! - Small at the end: form 0, the changed slots, when it was small with at least one slot
//!   at the start and the changes take at most [`SMALL_BYTES`]; otherwise form 2, every slot.
//! - Large at the end with another form or other bucket bits at the start (a re-cut): form 1,
//!   complete, its sections the whole trie.
//! - Large and cut the same at both: form 4, inline, when every changed bucket is a list
//!   that takes its changes ([`StorageBucketEntry::Diff`]) and the changes take at most
//!   [`MAX_INLINE_CHANGES`] bytes; otherwise form 1 with the changed buckets and children in
//!   its sections, by the account sections' rules.

use super::records::{Cut, MAX_RECORD};
use super::slice::{AtStart, Reuse, Rules, Search, StartNode, choose_m_in, held_at_start};
use super::sproof::slot_leaf;
use super::storage::{
    ChildChange, ChunkOf, ContractChange, MAX_INLINE_CHANGES, Place, STORAGE_CHUNK_ROOM,
    Section7Body, Section7Group, Slot, SlotChange, StorageBucketEntry, StorageBucketGroup,
    StorageSliceNode, StorageSliceNodeBody, changes_len, check_bucket_bits, contract_group_bits,
    id, inline_changes_len, key_prefix, section7_below_record, section7_bits, section7_group_bytes,
    slot_entries_len, storage_bucket_fits, storage_bucket_group_bytes, storage_chunk_records,
    top_depth,
};
use super::trie::{Node, NodeRef, branch_rlp, nibbles, subtree_rlp};
use super::versions::{HashGroup, chunk_of, hash_group_bytes};
use alloy_primitives::{B256, U256, keccak256};
use anyhow::{Result, bail, ensure};
use std::collections::BTreeMap;

/// A small contract's slot entries take at most this many bytes, and so do its changes in a
/// slice (`T`, docs/state1-storage.md, *The shape of storage*).
pub const SMALL_BYTES: usize = 1024;

/// Where a built record goes: its identifier and payload.
pub type Sink<'a> = dyn FnMut(B256, Vec<u8>) -> Result<()> + 'a;

/// How a contract's storage is published. A contract without storage is small.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Small,
    /// Cut at these bucket bits.
    Large(u8),
}

/// One slot with its value at the slice's start and at its end, zero for no slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotDelta {
    pub key: B256,
    pub start: U256,
    pub end: U256,
}

/// One contract over a slice. `slots`, by key, may hold slots whose value is the same at
/// both ends (changed and changed back): they are no change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractDelta {
    pub account: B256,
    pub start: Form,
    pub end: Form,
    /// Whether the account was removed with its slots in the slice, and holds none at the end
    /// (it may exist again).
    pub gone: bool,
    pub slots: Vec<SlotDelta>,
}

/// The storage at a slice's last block.
pub trait EndState {
    /// The slots of `account` whose keys start with the `bits` bits of `prefix`, by key.
    fn slots(&self, account: &B256, bits: u32, prefix: u32) -> Result<Vec<Slot>>;
    /// The reference to the node at depth `depth` (1 to 7) and position `position` (its
    /// first `4 · depth` key bits): of the subtree of the slots under it, zero if there are
    /// none. Answered for any trie, also one whose nodes above are not all branches: the
    /// builder finds that out from these.
    fn child(&self, account: &B256, depth: u8, position: u32) -> Result<B256>;
}

/// Which slice the records belong to.
#[derive(Debug, Clone, Copy)]
pub struct SliceOf<'a> {
    pub chain: u64,
    pub cut: Cut,
    pub level: u8,
    /// The slice's last block's hash.
    pub hash: &'a B256,
    pub rules: Rules,
}

fn leaves(slots: &[Slot]) -> Vec<(B256, Vec<u8>)> {
    slots
        .iter()
        .filter_map(|(k, v)| slot_leaf(*v).map(|l| (*k, l)))
        .collect()
}

/// The slots, of a sorted list, whose keys start with `path`.
fn under<'a>(slots: &'a [Slot], path: &[u8]) -> &'a [Slot] {
    let a = slots.partition_point(|(k, _)| nibbles(k)[..path.len()] < *path);
    let b = slots.partition_point(|(k, _)| nibbles(k)[..path.len()] <= *path);
    &slots[a..b]
}

/// Whether these slots fit one leaf-form record below the cut, at a path of `len` nibbles.
fn node_fits(len: usize, slots: &[Slot]) -> bool {
    // The header, the path with its length, the form and the count.
    crate::format::HEADER_LEN + 2 + len + 1 + 2 + slot_entries_len(slots) <= MAX_RECORD
}

/// The list at the start: the one at the end with the changed slots put back.
fn at_start(end: &[Slot], deltas: &[SlotDelta]) -> Result<Vec<Slot>> {
    let mut m: BTreeMap<B256, U256> = end.iter().copied().collect();
    for d in deltas {
        ensure!(
            m.get(&d.key).copied().unwrap_or_default() == d.end,
            "state1: slot {} is not {} at the slice's end",
            d.key,
            d.end
        );
        if d.start.is_zero() {
            m.remove(&d.key);
        } else {
            m.insert(d.key, d.start);
        }
    }
    Ok(m.into_iter().collect())
}

fn changed(deltas: &[SlotDelta]) -> Vec<SlotChange> {
    deltas.iter().map(|d| (d.key, d.end)).collect()
}

/// The paths of a bucket's top nodes.
fn tops(b: u8, prefix: u32) -> Vec<Vec<u8>> {
    let d = top_depth(b);
    let spread = 4 * d - b as usize;
    (0..1u64 << spread)
        .map(|t| {
            let p = ((prefix as u64) << spread) | t;
            (0..d).rev().map(|i| ((p >> (4 * i)) & 0xf) as u8).collect()
        })
        .collect()
}

/// The records below the cut of one bucket.
type Below = Vec<StorageSliceNode>;

/// A bucket's entry from its slots at both ends (`start` `None`: written complete, a re-cut),
/// and the records below the cut it needs.
fn bucket_entry(
    reuse: Reuse,
    b: u8,
    prefix: u32,
    start: Option<(&[Slot], &[SlotDelta])>,
    end: &[Slot],
) -> Result<(StorageBucketEntry, Below)> {
    let mut below = Vec::new();
    if storage_bucket_fits(end) {
        if let Some((start, deltas)) = start {
            // A group takes its prefix, the form and the count before its entries.
            let changes = changed(deltas);
            if storage_bucket_fits(start) && 7 + changes_len(&changes) <= STORAGE_CHUNK_ROOM {
                return Ok((StorageBucketEntry::Diff(changes), below));
            }
        }
        return Ok((StorageBucketEntry::Complete(end.to_vec()), below));
    }
    let start = match start {
        Some((s, _)) if !storage_bucket_fits(s) => Some(s),
        _ => None,
    };
    let mut nodes = Vec::new();
    for path in tops(b, prefix) {
        let end = under(end, &path);
        let Some(rlp) = subtree_rlp(&leaves(end), path.len())? else {
            nodes.push((vec![], 0));
            continue;
        };
        // A top is held in node form however little lies below it.
        let from = match start {
            Some(s) => subtree_rlp(&leaves(under(s, &path)), path.len())?.map(|rlp| StartNode {
                path: path.clone(),
                rlp,
            }),
            None => None,
        };
        let mask = children(
            reuse,
            &path,
            &rlp,
            end,
            start.unwrap_or_default(),
            from.as_ref(),
            &mut below,
        )?;
        nodes.push((rlp, mask));
    }
    Ok((StorageBucketEntry::Nodes(nodes), below))
}

/// The steps from a node to its children that are referenced by hash: the nibbles, the
/// reference and the mask bit. An embedded child has no record.
fn child_steps(node: &[u8]) -> Result<Vec<(Vec<u8>, B256, u8)>> {
    Ok(match Node::decode(node)? {
        Node::Leaf { .. } => vec![],
        Node::Extension { path, child } => match child {
            NodeRef::Hash(h) => vec![(path, h, 0)],
            _ => vec![],
        },
        Node::Branch { children } => children
            .iter()
            .enumerate()
            .filter_map(|(i, c)| match c {
                NodeRef::Hash(h) => Some((vec![i as u8], *h, i as u8)),
                _ => None,
            })
            .collect(),
    })
}

/// The records below the node at `path` (RLP `rlp`, slots `end`) that the slice writes, and
/// the mask of its children it writes one of: `super::slice`'s rule. `from` is where the
/// start's nodes at and below `path` are reached from ([`AtStart::below`]).
fn children(
    reuse: Reuse,
    path: &[u8],
    rlp: &[u8],
    end: &[Slot],
    start: &[Slot],
    from: Option<&StartNode>,
    out: &mut Below,
) -> Result<u16> {
    let node_at = |p: &[u8]| {
        let slots = under(start, p);
        if slots.is_empty() || node_fits(p.len(), slots) {
            return Ok(None);
        }
        subtree_rlp(&leaves(slots), p.len())
    };
    let mut mask = 0u16;
    for (step, h, bit) in child_steps(rlp)? {
        let child = [path, &step[..]].concat();
        let there = held_at_start(reuse, path, from, &child, &NodeRef::Hash(h), &node_at)?;
        if matches!(there, AtStart::Held) {
            continue;
        }
        mask |= 1 << bit;
        let end_under = under(end, &child);
        ensure!(
            !end_under.is_empty(),
            "state1: a storage child with no slot"
        );
        let body = if node_fits(child.len(), end_under) {
            StorageSliceNodeBody::Slots(end_under.to_vec())
        } else {
            let rlp = subtree_rlp(&leaves(end_under), child.len())?.expect("slots");
            ensure!(
                keccak256(&rlp) == h,
                "state1: a storage trie and its slots differ"
            );
            let below = there.below(&child, &node_at)?;
            let m = children(reuse, &child, &rlp, end_under, start, below.as_ref(), out)?;
            StorageSliceNodeBody::Node(rlp, m)
        };
        out.push(StorageSliceNode { path: child, body });
    }
    Ok(mask)
}

/// The reference to the node at `depth` above these slots, zero for none. Depths 1 to 7: a
/// node there is never shorter than 32 bytes.
pub fn node_reference(slots: &[Slot], depth: usize) -> Result<B256> {
    match subtree_rlp(&leaves(slots), depth)? {
        None => Ok(B256::ZERO),
        Some(rlp) => {
            ensure!(
                rlp.len() >= 32,
                "state1: a storage node of {} bytes above the cut",
                rlp.len()
            );
            Ok(keccak256(rlp))
        }
    }
}

/// A large contract's own sections, before they are cut into chunks.
struct Sections {
    /// By bucket prefix: each group's bytes, whether it is a diff, and its records below
    /// the cut.
    buckets: Vec<(u32, Vec<u8>, bool, Below)>,
    /// Sections 1 to `D`, their groups by the parent's position.
    hashes: Vec<Vec<HashGroup>>,
}

/// Every bucket with a slot and every group of the trie: a re-cut.
fn complete(slots: &[Slot], b: u8) -> Result<Sections> {
    let d = top_depth(b);
    let mut buckets = Vec::new();
    let mut level: BTreeMap<u32, B256> = BTreeMap::new();
    let mut i = 0;
    while i < slots.len() {
        let q = key_prefix(&slots[i].0, b.into())?;
        let end =
            i + slots[i..].partition_point(|(k, _)| key_prefix(k, b.into()).is_ok_and(|p| p <= q));
        let mine = &slots[i..end];
        let (entry, below) = bucket_entry(Reuse::SamePath, b, q, None, mine)?;
        buckets.push((
            q,
            storage_bucket_group_bytes(&StorageBucketGroup { prefix: q, entry })?,
            false,
            below,
        ));
        if d > 0 {
            for path in tops(b, q) {
                let h = node_reference(under(mine, &path), d)?;
                if h != B256::ZERO {
                    let p = path.iter().fold(0u32, |a, n| (a << 4) | *n as u32);
                    level.insert(p, h);
                }
            }
        }
        i = end;
    }
    let mut hashes = vec![vec![]; d];
    for t in (1..=d).rev() {
        let mut parents: BTreeMap<u32, Vec<(u8, B256)>> = BTreeMap::new();
        for (p, h) in &level {
            parents
                .entry(p >> 4)
                .or_default()
                .push(((p & 0xf) as u8, *h));
        }
        level = parents
            .iter()
            .map(|(p, ch)| {
                ensure!(
                    ch.len() > 1,
                    "state1: a storage trie cut at {b} bits whose node {p} at depth {} is no \
                     branch",
                    t - 1
                );
                let mut refs: [NodeRef; 16] = Default::default();
                for (n, h) in ch {
                    refs[*n as usize] = NodeRef::Hash(*h);
                }
                Ok((*p, keccak256(branch_rlp(&refs))))
            })
            .collect::<Result<_>>()?;
        hashes[t - 1] = parents
            .into_iter()
            .map(|(parent, children)| HashGroup { parent, children })
            .collect();
    }
    Ok(Sections { buckets, hashes })
}

/// The buckets and children that changed of a contract cut the same at both ends.
fn incremental(
    reuse: Reuse,
    account: &B256,
    b: u8,
    deltas: &[SlotDelta],
    state: &dyn EndState,
) -> Result<Sections> {
    let d = top_depth(b);
    let mut buckets = Vec::new();
    let mut level: BTreeMap<u32, B256> = BTreeMap::new();
    let mut i = 0;
    while i < deltas.len() {
        let q = key_prefix(&deltas[i].key, b.into())?;
        let next =
            i + deltas[i..].partition_point(|x| key_prefix(&x.key, b.into()).is_ok_and(|p| p <= q));
        let mine = &deltas[i..next];
        let end = state.slots(account, b.into(), q)?;
        // Cut at 0 bits, this bucket is all the contract holds; above that the check of the
        // root below finds a contract without slots.
        ensure!(
            d > 0 || !end.is_empty(),
            "state1: large contract {account} with no slot"
        );
        let start = at_start(&end, mine)?;
        let (entry, below) = bucket_entry(reuse, b, q, Some((&start, mine)), &end)?;
        let diff = matches!(entry, StorageBucketEntry::Diff(_));
        buckets.push((
            q,
            storage_bucket_group_bytes(&StorageBucketGroup { prefix: q, entry })?,
            diff,
            below,
        ));
        if d > 0 {
            for x in mine {
                let p = key_prefix(&x.key, 4 * d as u32)?;
                if let std::collections::btree_map::Entry::Vacant(e) = level.entry(p) {
                    let path = &nibbles(&x.key)[..d];
                    e.insert(node_reference(under(&end, path), d)?);
                }
            }
        }
        i = next;
    }
    let mut hashes = vec![vec![]; d];
    for t in (1..=d).rev() {
        let mut groups: Vec<HashGroup> = Vec::new();
        for (p, h) in &level {
            let (parent, child) = (p >> 4, ((p & 0xf) as u8, *h));
            match groups.last_mut() {
                Some(g) if g.parent == parent => g.children.push(child),
                _ => groups.push(HashGroup {
                    parent,
                    children: vec![child],
                }),
            }
        }
        // A node above the cut is a branch or nothing, and the root is there: one left with a
        // single child (all others gone, or its first one new) is a re-cut the caller
        // missed, and no reader could rebuild it.
        for g in &groups {
            let mut left = 0;
            for n in 0..16u8 {
                left += match g.children.iter().find(|(c, _)| *c == n) {
                    Some((_, h)) => *h != B256::ZERO,
                    None => {
                        state.child(account, t as u8, (g.parent << 4) | n as u32)? != B256::ZERO
                    }
                } as u32;
                if left > 1 {
                    break;
                }
            }
            ensure!(
                left > 1 || (left == 0 && t > 1),
                "state1: contract {account} cut at {b} bits, whose node {} at depth {} is no \
                 branch",
                g.parent,
                t - 1
            );
        }
        if t > 1 {
            level = groups
                .iter()
                .map(|g| Ok((g.parent, state.child(account, t as u8 - 1, g.parent)?)))
                .collect::<Result<_>>()?;
        }
        hashes[t - 1] = groups;
    }
    Ok(Sections { buckets, hashes })
}

/// Cuts groups (their key and bytes, by key) into the chunks of a section, empty ones
/// included, and hands each record to `sink` with its chunk and part. Returns `m`.
fn pack(
    groups: Vec<(u32, Vec<u8>)>,
    bits: u32,
    search: Search,
    of: impl Fn(u32, u32) -> ChunkOf,
    sink: &mut dyn FnMut(u32, u32, Vec<u8>) -> Result<()>,
) -> Result<u32> {
    let sizes: Vec<(u32, usize)> = groups.iter().map(|(g, b)| (*g, b.len())).collect();
    let m = choose_m_in(&sizes, bits, STORAGE_CHUNK_ROOM, search);
    let mut groups = groups.into_iter().peekable();
    for i in 0..m {
        let mut mine = Vec::new();
        while let Some((_, bytes)) = groups.next_if(|(g, _)| chunk_of(*g, m, bits) == i) {
            mine.push(bytes);
        }
        for (p, rec) in storage_chunk_records(of(i, m), &mine)?
            .into_iter()
            .enumerate()
        {
            sink(i, p as u32, rec)?;
        }
    }
    ensure!(
        groups.next().is_none(),
        "state1: storage groups out of order"
    );
    Ok(m)
}

/// The section-7 entry of one contract, `None` if its storage is the same at both ends. The
/// records of its own sections (form 1) go to `sink`.
pub fn contract_change(
    of: SliceOf,
    delta: &ContractDelta,
    state: &dyn EndState,
    sink: &mut Sink,
) -> Result<Option<ContractChange>> {
    let account = &delta.account;
    for f in [delta.start, delta.end] {
        if let Form::Large(b) = f {
            check_bucket_bits(b)?;
        }
    }
    ensure!(
        delta.slots.windows(2).all(|w| w[0].key < w[1].key),
        "state1: the slots of {account} out of order"
    );
    let slots: Vec<SlotDelta> = delta
        .slots
        .iter()
        .filter(|s| s.start != s.end)
        .copied()
        .collect();
    if slots.is_empty() && (delta.gone || delta.start == delta.end) {
        return Ok(None);
    }
    if delta.gone {
        // Whatever it held went with it; it held nothing if every change came and went.
        ensure!(
            slots.iter().all(|s| s.end.is_zero()),
            "state1: account {account} is gone and holds a slot"
        );
        return Ok(Some(ContractChange::Gone));
    }
    let b = match delta.end {
        Form::Small => {
            let end = state.slots(account, 0, 0)?;
            ensure!(
                slot_entries_len(&end) <= SMALL_BYTES,
                "state1: small contract {account} of {} bytes of slots",
                slot_entries_len(&end)
            );
            let changes = changed(&slots);
            let listed = delta.start == Form::Small && !at_start(&end, &slots)?.is_empty();
            return Ok(Some(if listed && changes_len(&changes) <= SMALL_BYTES {
                ContractChange::SmallDiff(changes)
            } else {
                ContractChange::SmallComplete(end)
            }));
        }
        Form::Large(b) => b,
    };
    let recut = delta.start != delta.end;
    let sections = if recut {
        let all = state.slots(account, 0, 0)?;
        ensure!(
            !all.is_empty(),
            "state1: large contract {account} with no slot"
        );
        complete(&all, b)?
    } else {
        incremental(of.rules.reuse, account, b, &slots, state)?
    };
    if !recut && sections.buckets.iter().all(|(_, _, diff, _)| *diff) {
        let changes = changed(&slots);
        let children: Vec<ChildChange> = sections
            .hashes
            .iter()
            .enumerate()
            .flat_map(|(depth, gs)| {
                gs.iter().map(move |g| ChildChange {
                    depth: depth as u8,
                    position: g.parent,
                    children: g.children.clone(),
                })
            })
            .collect();
        if inline_changes_len(&changes, &children) <= MAX_INLINE_CHANGES {
            return Ok(Some(ContractChange::LargeInline {
                b,
                slots: changes,
                children,
            }));
        }
    }
    let SliceOf {
        chain,
        level,
        hash,
        rules,
        ..
    } = of;
    let mut m = Vec::with_capacity(sections.hashes.len() + 1);
    let bits = contract_group_bits(b, 0)?;
    let mut groups = Vec::with_capacity(sections.buckets.len());
    let mut below = Vec::new();
    for (q, bytes, _, nodes) in sections.buckets {
        groups.push((q, bytes));
        if !nodes.is_empty() {
            below.push((q, nodes));
        }
    }
    let m0 = pack(
        groups,
        bits,
        rules.search,
        |i, m| ChunkOf::Contract { b, t: 0, i, m },
        &mut |i, p, rec| {
            sink(
                id::contract_section_part(chain, level, hash, account, 0, i, p),
                rec,
            )
        },
    )?;
    m.push(m0);
    for (q, nodes) in below {
        let i = chunk_of(q, m0, bits);
        for n in nodes {
            sink(
                id::contract_node(chain, level, hash, account, i, &n.path)?,
                n.encode()?,
            )?;
        }
    }
    for (n, groups) in sections.hashes.into_iter().enumerate() {
        let t = n as u8 + 1;
        let groups = groups
            .iter()
            .map(|g| Ok((g.parent, hash_group_bytes(g)?)))
            .collect::<Result<Vec<_>>>()?;
        m.push(pack(
            groups,
            contract_group_bits(b, t)?,
            rules.search,
            |i, m| ChunkOf::Contract { b, t, i, m },
            &mut |i, p, rec| {
                sink(
                    id::contract_section_part(chain, level, hash, account, t, i, p),
                    rec,
                )
            },
        )?);
    }
    Ok(Some(ContractChange::Large {
        b,
        complete: recut,
        m,
    }))
}

/// A contract's entry in section 7.
pub type Entry = (B256, ContractChange);

/// The section-7 entries of a slice by account key, as often as [`section7`] asks.
pub type Entries<'a> = dyn FnMut() -> Result<Box<dyn Iterator<Item = Result<Entry>> + 'a>> + 'a;

fn bucket_of(cut: Cut, account: &B256) -> Result<u32> {
    match cut {
        Cut::Mainnet => key_prefix(account, 23),
        Cut::Flat => Ok(0),
    }
}

/// Builds section 7 from its entries, which are read twice (the sizes that decide `m`, then
/// the records): each record goes to `sink` once. Returns `m`. A slice in which no contract
/// changed has one empty chunk.
pub fn section7(of: SliceOf, entries: &mut Entries, sink: &mut Sink) -> Result<u32> {
    let SliceOf {
        chain,
        cut,
        level,
        hash,
        rules,
    } = of;
    let bits = section7_bits(cut);
    let mut sizes: Vec<(u32, usize)> = Vec::new();
    groups(cut, entries()?, &mut |prefix, list| {
        sizes.push((prefix, group(cut, prefix, list)?.0.len()));
        Ok(())
    })?;
    let m = choose_m_in(&sizes, bits, STORAGE_CHUNK_ROOM, rules.search);
    let mut at = 0u32;
    let mut seen = 0usize;
    let mut chunk: Vec<Vec<u8>> = Vec::new();
    let flush = |i: u32, chunk: &mut Vec<Vec<u8>>, sink: &mut Sink| -> Result<()> {
        let recs = storage_chunk_records(ChunkOf::Section7 { cut, i, m }, &std::mem::take(chunk))?;
        for (p, rec) in recs.into_iter().enumerate() {
            sink(id::section7_part(chain, level, hash, i, p as u32), rec)?;
        }
        Ok(())
    };
    groups(cut, entries()?, &mut |prefix, list| {
        let (bytes, below) = group(cut, prefix, list)?;
        ensure!(
            sizes.get(seen) == Some(&(prefix, bytes.len())),
            "state1: section 7's entries differ between passes"
        );
        seen += 1;
        let i = chunk_of(prefix, m, bits);
        while at < i {
            flush(at, &mut chunk, sink)?;
            at += 1;
        }
        for (path, rec) in below {
            sink(id::section7_at(chain, level, hash, i, &path)?, rec)?;
        }
        chunk.push(bytes);
        Ok(())
    })?;
    ensure!(
        seen == sizes.len(),
        "state1: section 7's entries differ between passes"
    );
    while at < m {
        flush(at, &mut chunk, sink)?;
        at += 1;
    }
    Ok(m)
}

/// Hands the entries to `f` account bucket by account bucket.
fn groups(
    cut: Cut,
    entries: Box<dyn Iterator<Item = Result<Entry>> + '_>,
    f: &mut dyn FnMut(u32, &[Entry]) -> Result<()>,
) -> Result<()> {
    let mut prefix = 0;
    let mut list: Vec<Entry> = Vec::new();
    for e in entries {
        let e = e?;
        let p = bucket_of(cut, &e.0)?;
        if let Some((last, _)) = list.last() {
            ensure!(*last < e.0, "state1: section-7 entries out of order");
            if p != prefix {
                f(prefix, &list)?;
                list.clear();
            }
        }
        prefix = p;
        list.push(e);
    }
    if !list.is_empty() {
        f(prefix, &list)?;
    }
    Ok(())
}

/// Records below a split group: the path and the payload.
type GroupBelow = Vec<(Vec<u8>, Vec<u8>)>;

/// The bytes a section-7 list of these entries takes: its count and the entries. `None`
/// above `room`, found without encoding them all: anyone can grind more contracts into one
/// account bucket than a list's count can hold.
fn list_len(list: &[Entry], room: usize) -> Result<Option<usize>> {
    let mut len = 2;
    for e in list {
        // One entry's group: the prefix, the form and the count before it.
        len += section7_group_bytes(&Section7Group {
            prefix: 0,
            body: Section7Body::List(vec![e.clone()]),
        })?
        .len()
            - 7;
        if len > room {
            return Ok(None);
        }
    }
    Ok(Some(len))
}

/// A section-7 group's bytes, split along the account key where its entries do not fit a
/// chunk alone, and the records below it then.
fn group(cut: Cut, prefix: u32, list: &[Entry]) -> Result<(Vec<u8>, GroupBelow)> {
    // The prefix and the form come before the list.
    if list_len(list, STORAGE_CHUNK_ROOM - 5)?.is_some() {
        let bytes = section7_group_bytes(&Section7Group {
            prefix,
            body: Section7Body::List(list.to_vec()),
        })?;
        return Ok((bytes, vec![]));
    }
    let mut below = Vec::new();
    let mut mask = 0u16;
    // The bucket's children: its two 6-nibble paths, or the first nibbles in the flat cut.
    let depth = match cut {
        Cut::Mainnet => 6,
        Cut::Flat => 1,
    };
    for part in by_nibble(list, depth) {
        let path = nibbles(&part[0].0)[..depth].to_vec();
        mask |= match cut {
            Cut::Mainnet => 1 << (path[5] & 1),
            Cut::Flat => 1 << path[0],
        };
        below_group(cut, prefix, path, part, &mut below)?;
    }
    let bytes = section7_group_bytes(&Section7Group {
        prefix,
        body: Section7Body::Split(mask),
    })?;
    Ok((bytes, below))
}

/// The runs of `list` that share their first `depth` nibbles.
fn by_nibble(list: &[Entry], depth: usize) -> impl Iterator<Item = &[Entry]> {
    list.chunk_by(move |a, b| nibbles(&a.0)[..depth] == nibbles(&b.0)[..depth])
}

fn below_group(
    cut: Cut,
    prefix: u32,
    path: Vec<u8>,
    list: &[Entry],
    out: &mut GroupBelow,
) -> Result<()> {
    // The record: the header, the part, the path with its length, then the list.
    let room = MAX_RECORD - (crate::format::HEADER_LEN + 1 + 2 + path.len());
    let body = if list_len(list, room)?.is_some() {
        Section7Body::List(list.to_vec())
    } else {
        if path.len() == 64 {
            bail!("state1: a contract's section-7 entry of more than {room} bytes");
        }
        let mut mask = 0u16;
        for part in by_nibble(list, path.len() + 1) {
            let n = nibbles(&part[0].0)[path.len()];
            mask |= 1 << n;
            below_group(cut, prefix, [&path[..], &[n]].concat(), part, out)?;
        }
        Section7Body::Split(mask)
    };
    let rec = section7_below_record(
        &body,
        Place::Below {
            cut,
            prefix,
            path: &path,
        },
    )?;
    out.push((path, rec));
    Ok(())
}

/// The buckets of [`complete_for_tests`]: prefix, entry and the records below the cut.
#[cfg(any(test, feature = "testkit"))]
pub type TestBuckets = Vec<(u32, StorageBucketEntry, Below)>;

/// A contract written complete, as entries: the tests make a base's records of it.
#[cfg(any(test, feature = "testkit"))]
pub fn complete_for_tests(slots: &[Slot], b: u8) -> Result<(TestBuckets, Vec<Vec<HashGroup>>)> {
    let mut buckets = Vec::new();
    for q in 0..1u32 << b {
        let mine: Vec<Slot> = slots
            .iter()
            .filter(|(k, _)| key_prefix(k, b.into()).is_ok_and(|p| p == q))
            .copied()
            .collect();
        let (entry, below) = bucket_entry(Reuse::SamePath, b, q, None, &mine)?;
        buckets.push((q, entry, below));
    }
    Ok((buckets, complete(slots, b)?.hashes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// As `super::slice`'s test of the same name, for slots: some of them deep enough, or
    /// small enough, to be embedded in their parent.
    #[test]
    fn a_split_bucket_writes_only_the_nodes_the_start_does_not_hold() {
        let nodes = |below: Below| -> BTreeSet<(Vec<u8>, B256)> {
            below
                .into_iter()
                .map(|n| {
                    let body = match n.body {
                        StorageSliceNodeBody::Slots(s) => format!("{s:?}"),
                        StorageSliceNodeBody::Node(n, _) => format!("{n:?}"),
                    };
                    (n.path, keccak256(body))
                })
                .collect()
        };
        let list =
            |s: &BTreeMap<B256, U256>| -> Vec<Slot> { s.iter().map(|(k, v)| (*k, *v)).collect() };
        let mut reused = 0;
        for seed in 0..12u64 {
            let pool = crate::state1::testkit::clustered_keys(seed, 500);
            let mut state: BTreeMap<B256, U256> =
                pool[..420].iter().map(|k| (*k, U256::ONE)).collect();
            // One, four and two top nodes: every key shares its first 8 bits.
            let b = [0u8, 2, 7][seed as usize % 3];
            let q = key_prefix(&pool[0], b.into()).unwrap();
            let entry = |start: Option<(&[Slot], &[SlotDelta])>, end: &[Slot]| {
                nodes(bucket_entry(Reuse::SamePath, b, q, start, end).unwrap().1)
            };
            let complete = |s: &[Slot]| entry(None, s);
            let mut held = complete(&list(&state));
            for n in 0..12u64 {
                let before = state.clone();
                for j in 0..1 + n % 3 {
                    let r = keccak256([seed, n, j].map(u64::to_be_bytes).concat());
                    let k = pool[u16::from_be_bytes([r[0], r[1]]) as usize % pool.len()];
                    if r[2] % 4 == 0 || state.remove(&k).is_none() {
                        state.insert(k, U256::from(100 + n));
                    }
                }
                let (start, end) = (list(&before), list(&state));
                assert!(!storage_bucket_fits(&start) && !storage_bucket_fits(&end));
                let written = entry(Some((&start, &[])), &end);
                let all = complete(&end);
                assert_eq!(
                    written,
                    all.difference(&held).cloned().collect(),
                    "seed {seed}, change {n}"
                );
                reused += all.len() - written.len();
                held = all;
            }
        }
        assert!(reused > 0);
    }
}
