//! Builds a slice of the account trie (docs/state1-versions.md, *Slices* and *Below the
//! cut*, as built): from the accounts of every bucket the slice changed, at its first
//! block's parent (`start`) and at its last block (`end`), and the changed children of the
//! hash groups at depths 3 to 6.
//!
//! A bucket's entry follows from those two states alone, so every slice that ends at the
//! same block from the same start by the same [`Rules`] is byte for byte the same, however it was computed:
//! - Its accounts at `end` do not fit one record (the base's rule): form 1, its top nodes at
//!   `end`, and below them the records the representation at `start` does not already hold.
//!   All of them when the bucket was a list at `start`. Otherwise a child of a written node
//!   is skipped when `start` holds a record of the same node at the same path, whatever the
//!   nodes above it were there ([`StartNode`]): an extension that splits or joins above a
//!   subtree does not have it written again. ([`Reuse::SameParent`] is the rule before.)
//! - They fit, the bucket was a list at `start`, and its changes fit a chunk alone: form 0,
//!   the changes.
//! - Otherwise form 2, every account.

use super::account::Account;
use super::build::{Entry, halves, stored_of, trie_entries};
use super::records::{Cut, MAX_RECORD, leaves_size};
use super::trie::{Node, NodeRef, nibbles, subtree_rlp};
use super::versions::{
    self, BucketEntry, BucketGroup, HashGroup, SECTIONS, SliceNode, SliceNodeBody,
    bucket_group_bytes, chunk_of, chunk_records, chunk_size, group_bits, hash_group_bytes,
};
use alloy_primitives::B256;
use anyhow::{Result, bail, ensure};

/// The records below the cut of one bucket, by path.
type Below = Vec<(Vec<u8>, SliceNode)>;

/// One bucket the slice changed: its accounts before the slice's first block and after its
/// last, each sorted by key.
#[derive(Debug, Clone)]
pub struct BucketChange {
    pub prefix: u32,
    pub start: Vec<Entry>,
    pub end: Vec<Entry>,
}

/// One changed child at depth `depth` (3 to 6) of the node at `parent`, the key's first
/// `depth − 1` nibbles; zero for a child that is now empty.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HashChange {
    pub depth: u8,
    pub parent: u32,
    pub nibble: u8,
    pub reference: B256,
}

/// A built slice: every record by identifier, and the chunk count of each section for its
/// cover entry.
#[derive(Debug, Clone, Default)]
pub struct Built {
    pub records: Vec<(B256, Vec<u8>)>,
    pub m: [u32; 5],
}

/// Which records below the cut a slice leaves out because the bucket at its start holds them
/// (docs/state1-versions.md, *Below the cut*). A reader reads slices of both rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reuse {
    /// Those of the same node at the same path.
    SamePath,
    /// The rule before issue 228, and still the one a writer uses until it is told to switch:
    /// only a child that the node at its parent's own path at the start names by the same
    /// step.
    SameParent,
}

impl Reuse {
    /// The rule for a slice whose last block is `last`, where `from` is the first block of
    /// [`Self::SamePath`], if there is one.
    pub fn at(last: u64, from: Option<u64>) -> Self {
        match from {
            Some(from) if last >= from => Self::SamePath,
            _ => Self::SameParent,
        }
    }
}

/// Whether accounts fit one leaf-form bucket record, or one chunk as a complete group alone.
pub fn bucket_fits(accounts: &[Entry]) -> bool {
    leaves_size(4, accounts) <= MAX_RECORD
}

/// Whether accounts fit one leaf-form node record at a path of `len` nibbles.
fn node_fits(len: usize, accounts: &[Entry]) -> bool {
    leaves_size(2 + len, accounts) <= MAX_RECORD
}

/// The accounts, of a sorted list, whose keys start with `path`.
fn under<'a>(accounts: &'a [Entry], path: &[u8]) -> &'a [Entry] {
    let a = accounts.partition_point(|(k, _)| nibbles(k)[..path.len()] < *path);
    let b = accounts.partition_point(|(k, _)| nibbles(k)[..path.len()] <= *path);
    &accounts[a..b]
}

/// How a section's chunk count is searched. The search is part of the format: it decides
/// each group's chunk and so every identifier of the slice. A reader takes the count from
/// the version record and does not repeat the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Search {
    /// The count at which the section costs the fewest records ([`choose_m`]).
    Cheapest,
    /// The rule before it (PR 180, issue 232): the first count at which every chunk fits one
    /// record, and at four times the lower bound the first at which every chunk fits its
    /// parts. What a publisher uses until it is told to change.
    FirstFit,
}

impl Search {
    /// The search for a slice that ends at block `last`, by a publisher that takes the
    /// cheapest counts from block `from` on, if it does.
    pub fn at(last: u64, from: Option<u64>) -> Self {
        match from {
            Some(from) if last >= from => Self::Cheapest,
            _ => Self::FirstFit,
        }
    }
}

/// What a publisher chooses for a slice. Both are recorded nowhere in it: a reader reads
/// slices of all of them, but a slice sent again must be written by the same ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    /// How its sections' chunk counts are searched.
    pub search: Search,
    /// Which records below the cut it leaves out.
    pub reuse: Reuse,
}

impl Rules {
    /// The rules for a slice that ends at block `last`, by a publisher that takes the
    /// cheapest counts from block `cheapest_from` on and reuses held nodes from block
    /// `reuse_from` on, if it does.
    pub fn at(last: u64, cheapest_from: Option<u64>, reuse_from: Option<u64>) -> Self {
        Self {
            search: Search::at(last, cheapest_from),
            reuse: Reuse::at(last, reuse_from),
        }
    }
}

/// The number of chunks for groups `(key, size)` (sorted), by [`Search::Cheapest`]. The
/// counts tried go from `lo = ⌈total / room⌉` in steps of `max(1, ⌊m / 64⌋)` up to `4·lo` (a
/// step that would pass it lands on it), never past `2^bits`. Of those at which every chunk
/// fits in at most [`versions::MAX_PARTS`] parts, the one of the lowest cost is taken, the
/// smallest on a tie: the records the section is written in (a chunk in parts counts each
/// part) plus [`SPLIT_COST`] for each chunk in parts, which costs its readers a round trip.
///
/// So a crowded spot (adjacent groups that do not fit one record together) costs its own
/// parts and does not raise the count for the rest of the section. If no count up to `4·lo`
/// fits, the steps go on to the first that does; `2^bits` always fits, each group alone.
pub fn choose_m(groups: &[(u32, usize)], bits: u32) -> u32 {
    choose_m_in(groups, bits, versions::CHUNK_ROOM, Search::Cheapest)
}

/// [`choose_m`] by `search`, for chunks whose records hold `room` bytes of groups: the
/// storage sections' hold one less (`storage::STORAGE_CHUNK_ROOM`).
pub fn choose_m_in(groups: &[(u32, usize)], bits: u32, room: usize, search: Search) -> u32 {
    let total: usize = groups.iter().map(|(_, s)| s).sum();
    let max = 1u64 << bits;
    let lo = (total.div_ceil(room) as u64).clamp(1, max);
    let hi = (lo * MAX_FACTOR).min(max);
    let mut best: Option<(u64, u64)> = None;
    let mut m = lo;
    loop {
        // Below 4·lo first fit takes no count at which a chunk is split.
        let whole = search == Search::FirstFit && m < hi;
        if let Some(c) = cost(groups, m, bits, room, whole) {
            match search {
                Search::FirstFit if c.split == 0 || m >= hi => return m as u32,
                Search::FirstFit => {}
                Search::Cheapest => {
                    let c = c.records + SPLIT_COST * c.split;
                    if best.is_none_or(|(least, _)| c < least) {
                        best = Some((c, m));
                    }
                }
            }
        }
        // A count costs at least itself: past the least cost none is cheaper.
        if let Some((least, at)) = best
            && (m >= hi || m >= least)
        {
            return at as u32;
        }
        if m == max {
            return m as u32;
        }
        // The step lands on 4·lo before it goes past it.
        let cap = if m < hi { hi } else { max };
        m = (m + (m / 64).max(1)).min(cap);
    }
}

/// What a section cut into some number of chunks is written in.
struct Cost {
    /// Its records: one for every chunk, and one for every later part.
    records: u64,
    /// Its chunks in parts.
    split: u64,
}

/// The cost of cutting `groups` into `m` chunks, `None` if a chunk does not fit in
/// [`versions::MAX_PARTS`] parts, or, where they are to stay `whole`, in one.
fn cost(groups: &[(u32, usize)], m: u64, bits: u32, room: usize, whole: bool) -> Option<Cost> {
    let mut c = Cost {
        records: m,
        split: 0,
    };
    for chunk in
        groups.chunk_by(|a, b| chunk_of(a.0, m as u32, bits) == chunk_of(b.0, m as u32, bits))
    {
        if chunk.iter().map(|(_, s)| s).sum::<usize>() <= room {
            continue;
        }
        if whole {
            return None;
        }
        let sizes: Vec<usize> = chunk.iter().map(|(_, s)| *s).collect();
        c.records += versions::chunk_split_in(&sizes, room)?.len() as u64 - 1;
        c.split += 1;
    }
    Some(c)
}

/// How far above its lower bound the chunk-count search goes (`choose_m`).
const MAX_FACTOR: u64 = 4;

/// What a chunk in parts counts beside its records in the search (`choose_m`), in records.
const SPLIT_COST: u64 = 4;

/// Which slice a record belongs to: its chain, level and last block's hash.
#[derive(Clone, Copy)]
struct Of<'a>(u64, u8, &'a B256);

/// Writes the chunks of one section in order, as its groups arrive in ascending key: every
/// chunk from the last one written up to a group's, empty ones included.
struct Packer<'a> {
    of: Of<'a>,
    t: u8,
    m: u32,
    bits: u32,
    /// The chunk being filled, and its groups' bytes.
    at: u32,
    groups: Vec<Vec<u8>>,
}

impl<'a> Packer<'a> {
    fn new(of: Of<'a>, t: u8, m: u32, bits: u32) -> Self {
        Self {
            of,
            t,
            m,
            bits,
            at: 0,
            groups: vec![],
        }
    }

    fn flush(&mut self, sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>) -> Result<()> {
        let Of(chain, level, hash) = self.of;
        for (p, rec) in chunk_records(&std::mem::take(&mut self.groups))?
            .into_iter()
            .enumerate()
        {
            sink(
                versions::id::slice_part(chain, level, hash, self.t, self.at, p as u32),
                rec,
            )?;
        }
        self.at += 1;
        Ok(())
    }

    fn push(
        &mut self,
        g: u32,
        bytes: Vec<u8>,
        sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let i = chunk_of(g, self.m, self.bits);
        ensure!(i >= self.at, "state1: groups out of order");
        while self.at < i {
            self.flush(sink)?;
        }
        self.groups.push(bytes);
        Ok(())
    }

    fn finish(mut self, sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>) -> Result<()> {
        while self.at < self.m {
            self.flush(sink)?;
        }
        Ok(())
    }
}

/// Checks one bucket change and computes its section-0 group: its bytes, and the records
/// below the cut it needs. A function of the change alone, so the two passes of
/// [`build_streamed`] agree.
fn bucket_group(cut: Cut, reuse: Reuse, c: &BucketChange) -> Result<(Vec<u8>, Below)> {
    let depth = match cut {
        Cut::Mainnet => 6,
        Cut::Flat => 0,
    };
    for list in [&c.start, &c.end] {
        for w in list.windows(2) {
            ensure!(w[0].0 < w[1].0, "state1: accounts not strictly ascending");
        }
        ensure!(
            list.iter().all(|(k, _)| match cut {
                Cut::Mainnet => super::records::in_bucket(k, c.prefix),
                Cut::Flat => c.prefix == 0,
            }),
            "state1: an account outside bucket {}",
            c.prefix
        );
    }
    ensure!(
        c.start != c.end,
        "state1: bucket {} did not change",
        c.prefix
    );
    let listed_at_start = bucket_fits(&c.start);
    let mut nodes = Vec::new();
    let entry = if !bucket_fits(&c.end) {
        let mut tops = Vec::new();
        for ((path, end), (_, start)) in halves(cut, c.prefix, &c.end)
            .into_iter()
            .zip(halves(cut, c.prefix, &c.start))
        {
            let rlp = subtree_rlp(&trie_entries(end), depth)?;
            let Some(rlp) = rlp else {
                tops.push((vec![], 0));
                continue;
            };
            // A top is held in node form however little lies below it.
            let from = if listed_at_start {
                None
            } else {
                subtree_rlp(&trie_entries(start), depth)?.map(|rlp| StartNode {
                    path: path.clone(),
                    rlp,
                })
            };
            let mask = children(reuse, &path, &rlp, end, start, from.as_ref(), &mut nodes)?;
            tops.push((rlp, mask));
        }
        BucketEntry::Nodes(tops)
    } else {
        let diff = diff(&c.start, &c.end);
        let as_diff = BucketGroup {
            prefix: c.prefix,
            entry: BucketEntry::Diff(diff),
        };
        if listed_at_start && chunk_size([bucket_group_bytes(&as_diff)?.len()]) <= MAX_RECORD {
            as_diff.entry
        } else {
            BucketEntry::Complete(c.end.clone())
        }
    };
    let bytes = bucket_group_bytes(&BucketGroup {
        prefix: c.prefix,
        entry,
    })?;
    Ok((bytes, nodes))
}

/// The groups of hash section `t`, from changes sorted by (depth, parent, nibble).
fn hash_groups(cut: Cut, t: u8, bits: u32, sorted: &[HashChange]) -> Result<Vec<(u32, Vec<u8>)>> {
    let mut groups: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut current: Option<HashGroup> = None;
    for h in sorted.iter().filter(|h| h.depth == t) {
        ensure!(
            cut == Cut::Mainnet,
            "state1: a hash entry at depth {} in this cut",
            h.depth
        );
        ensure!(
            (h.parent as u64) < 1u64 << bits,
            "state1: parent {} at depth {t}",
            h.parent
        );
        ensure!(h.nibble < 16, "state1: nibble {}", h.nibble);
        match &mut current {
            Some(g) if g.parent == h.parent => g.children.push((h.nibble, h.reference)),
            _ => {
                if let Some(g) = current.take() {
                    groups.push((g.parent, hash_group_bytes(&g)?));
                }
                current = Some(HashGroup {
                    parent: h.parent,
                    children: vec![(h.nibble, h.reference)],
                });
            }
        }
    }
    if let Some(g) = current {
        groups.push((g.parent, hash_group_bytes(&g)?));
    }
    Ok(groups)
}

/// Builds the slice of level `level` whose last block has hash `hash`, in memory.
pub fn build(
    chain: u64,
    cut: Cut,
    level: u8,
    hash: &B256,
    rules: Rules,
    buckets: &[BucketChange],
    hashes: &[HashChange],
) -> Result<Built> {
    let mut records = Vec::new();
    let m = build_streamed(
        chain,
        cut,
        level,
        hash,
        rules,
        &mut || Ok(Box::new(buckets.iter().cloned().map(Ok))),
        hashes,
        &mut |id, rec| {
            records.push((id, rec));
            Ok(())
        },
    )?;
    Ok(Built { records, m })
}

/// The bucket changes of a slice in ascending prefix, as often as [`build_streamed`] asks.
pub type Changes<'a> =
    dyn FnMut() -> Result<Box<dyn Iterator<Item = Result<BucketChange>> + 'a>> + 'a;

/// Builds a slice with its bucket changes streamed: `buckets` is read twice (the sizes that
/// decide section 0's `m`, then the records), and each record goes to `sink` once, never
/// held. Returns the chunk counts. The bytes are those of [`build`].
#[allow(clippy::too_many_arguments)]
pub fn build_streamed(
    chain: u64,
    cut: Cut,
    level: u8,
    hash: &B256,
    rules: Rules,
    buckets: &mut Changes,
    hashes: &[HashChange],
    sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
) -> Result<[u32; 5]> {
    let of = Of(chain, level, hash);
    let mut m = [0u32; 5];
    // Section 0, first pass: the size of each group.
    let bits0 = group_bits(cut, 0).expect("section 0");
    let mut sizes: Vec<(u32, usize)> = Vec::new();
    for c in buckets()? {
        let c = c?;
        ensure!(
            sizes.last().is_none_or(|(p, _)| *p < c.prefix),
            "state1: buckets out of order"
        );
        sizes.push((c.prefix, bucket_group(cut, rules.reuse, &c)?.0.len()));
    }
    m[0] = choose_m_in(&sizes, bits0, versions::CHUNK_ROOM, rules.search);
    // Second pass: the records below the cut and the chunks, in order.
    let mut packer = Packer::new(of, 0, m[0], bits0);
    let mut seen = 0usize;
    for c in buckets()? {
        let c = c?;
        ensure!(
            sizes.get(seen).map(|s| s.0) == Some(c.prefix),
            "state1: the bucket changes differ between passes"
        );
        seen += 1;
        let (bytes, below) = bucket_group(cut, rules.reuse, &c)?;
        let i = chunk_of(c.prefix, m[0], bits0);
        for (path, node) in below {
            sink(
                versions::id::slice_node(chain, level, hash, i, &path)?,
                node.encode()?,
            )?;
        }
        packer.push(c.prefix, bytes, sink)?;
    }
    ensure!(
        seen == sizes.len(),
        "state1: the bucket changes differ between passes"
    );
    packer.finish(sink)?;

    // The hash sections.
    let mut sorted = hashes.to_vec();
    sorted.sort();
    for h in &sorted {
        ensure!(
            cut == Cut::Mainnet && (3..=6).contains(&h.depth),
            "state1: a hash entry at depth {} in this cut",
            h.depth
        );
    }
    for w in sorted.windows(2) {
        ensure!(
            (w[0].depth, w[0].parent, w[0].nibble) != (w[1].depth, w[1].parent, w[1].nibble),
            "state1: a child changed twice in one slice"
        );
    }
    for (si, t) in SECTIONS.iter().enumerate().skip(1) {
        let Some(bits) = group_bits(cut, *t) else {
            continue;
        };
        let groups = hash_groups(cut, *t, bits, &sorted)?;
        let sizes: Vec<(u32, usize)> = groups.iter().map(|(g, b)| (*g, b.len())).collect();
        m[si] = choose_m_in(&sizes, bits, versions::CHUNK_ROOM, rules.search);
        let mut packer = Packer::new(of, *t, m[si], bits);
        for (g, bytes) in groups {
            packer.push(g, bytes, sink)?;
        }
        packer.finish(sink)?;
    }
    Ok(m)
}

/// The changes from `start` to `end`: each key whose account differs, `None` if removed.
pub fn diff(start: &[Entry], end: &[Entry]) -> Vec<(B256, Option<Account>)> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < start.len() || j < end.len() {
        match (start.get(i), end.get(j)) {
            (Some((a, x)), Some((b, y))) if a == b => {
                if x != y {
                    out.push((*b, Some(y.clone())));
                }
                i += 1;
                j += 1;
            }
            (Some((a, _)), Some((b, _))) if a < b => {
                out.push((*a, None));
                i += 1;
            }
            (Some((a, _)), None) => {
                out.push((*a, None));
                i += 1;
            }
            (_, Some((b, y))) => {
                out.push((*b, Some(y.clone())));
                j += 1;
            }
            (None, None) => unreachable!(),
        }
    }
    out
}

/// The step from a node to its child at `nibble` (the extension's path for an extension).
fn child_steps(node: &Node) -> Vec<(Vec<u8>, NodeRef, u8)> {
    match node {
        Node::Leaf { .. } => vec![],
        Node::Extension { path, child } => vec![(path.clone(), child.clone(), 0)],
        Node::Branch { children } => children
            .iter()
            .enumerate()
            .filter(|(_, c)| **c != NodeRef::Empty)
            .map(|(i, c)| (vec![i as u8], c.clone(), i as u8))
            .collect(),
    }
}

/// A node of a bucket as the representation at the slice's start holds it in node form: where
/// the search for what lies below it goes on from.
#[derive(Debug, Clone)]
pub(super) struct StartNode {
    pub path: Vec<u8>,
    pub rlp: Vec<u8>,
}

/// What the start holds at a path.
pub(super) enum AtStart {
    /// A record of the node asked for: nothing is written there.
    Held,
    /// Another node there.
    Changed,
    /// No record of a node found there by the rule: none is there, only a leaf-form record
    /// further up holds it, or ([`Reuse::SameParent`]) it is not one step below the parent's
    /// own path. The start's extension that passes the path, if one does: from it
    /// everything the start holds below the path is reached.
    Absent(Option<StartNode>),
}

/// The RLP of the start's node at a path, if the start holds it in node form.
type NodeAt<'a> = dyn Fn(&[u8]) -> Result<Option<Vec<u8>>> + 'a;

impl AtStart {
    /// Where the start's nodes below `path`, the path asked for, are reached from.
    pub(super) fn below(self, path: &[u8], node_at: &NodeAt) -> Result<Option<StartNode>> {
        Ok(match self {
            Self::Held => None,
            Self::Changed => node_at(path)?.map(|rlp| StartNode {
                path: path.to_vec(),
                rlp,
            }),
            Self::Absent(n) => n,
        })
    }
}

/// Whether the start holds a record of the node `reference` names at `target`, a path below
/// `from`: followed down the start's own nodes, the way a reader finds a record in an older
/// source.
pub(super) fn held_at_start(
    reuse: Reuse,
    parent: &[u8],
    from: Option<&StartNode>,
    target: &[u8],
    reference: &NodeRef,
    node_at: &NodeAt,
) -> Result<AtStart> {
    // The old rule: from the parent's own path, and in one step.
    let one_step = reuse == Reuse::SameParent;
    let mut at = from.filter(|n| !one_step || n.path == parent).cloned();
    while let Some(n) = at {
        let rest = &target[n.path.len()..];
        let (step, named) = match Node::decode(&n.rlp)? {
            Node::Leaf { .. } => break,
            Node::Extension { path, child } => (path, child),
            Node::Branch { children } => (vec![rest[0]], children[rest[0] as usize].clone()),
        };
        if step.len() > rest.len() && step.starts_with(rest) {
            return Ok(AtStart::Absent(Some(n)));
        }
        if named == NodeRef::Empty || !rest.starts_with(&step) {
            break;
        }
        let path = [&n.path[..], &step].concat();
        if path.len() == target.len() {
            return Ok(if named == *reference {
                AtStart::Held
            } else {
                AtStart::Changed
            });
        }
        if one_step {
            break;
        }
        at = node_at(&path)?.map(|rlp| StartNode { path, rlp });
    }
    Ok(AtStart::Absent(None))
}

/// The records below the node at `path` (RLP `rlp`, accounts `end`) that the slice writes,
/// and the mask of its children it writes a record of. `from` is where the start's nodes at
/// and below `path` are reached from ([`AtStart::below`]), `None` if the start holds no
/// record below it.
fn children(
    reuse: Reuse,
    path: &[u8],
    rlp: &[u8],
    end: &[Entry],
    start: &[Entry],
    from: Option<&StartNode>,
    out: &mut Below,
) -> Result<u16> {
    let node_at = |p: &[u8]| {
        let accounts = under(start, p);
        if accounts.is_empty() || node_fits(p.len(), accounts) {
            return Ok(None);
        }
        subtree_rlp(&trie_entries(accounts), p.len())
    };
    let node = Node::decode(rlp)?;
    let mut mask = 0u16;
    for (step, reference, bit) in child_steps(&node) {
        let child: Vec<u8> = [path, &step[..]].concat();
        let there = held_at_start(reuse, path, from, &child, &reference, &node_at)?;
        if matches!(there, AtStart::Held) {
            continue;
        }
        mask |= 1 << bit;
        let end_under = under(end, &child);
        ensure!(!end_under.is_empty(), "state1: a child with no account");
        let body = if node_fits(child.len(), end_under) {
            SliceNodeBody::Leaves(end_under.to_vec())
        } else {
            let child_rlp = subtree_rlp(&trie_entries(end_under), child.len())?.expect("accounts");
            let NodeRef::Hash(h) = reference else {
                bail!("state1: an embedded account-trie node")
            };
            ensure!(
                stored_of(Some(&child_rlp))? == h,
                "state1: the trie and its accounts differ"
            );
            let below = there.below(&child, &node_at)?;
            let m = children(
                reuse,
                &child,
                &child_rlp,
                end_under,
                start,
                below.as_ref(),
                out,
            )?;
            SliceNodeBody::Node(child_rlp, m)
        };
        out.push((child.clone(), SliceNode { path: child, body }));
    }
    Ok(mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(groups: &[(u32, usize)], m: u32) -> u64 {
        cost(groups, m as u64, 23, versions::CHUNK_ROOM, false)
            .unwrap()
            .records
    }

    fn first_fit(groups: &[(u32, usize)]) -> u32 {
        choose_m_in(groups, 23, versions::CHUNK_ROOM, Search::FirstFit)
    }

    /// 20,000 groups of 300 bytes, packed four times as densely in the lower half of the key
    /// space: the lower bound is 1,467 chunks.
    fn uneven() -> Vec<(u32, usize)> {
        (0..20_000u32)
            .map(|i| match i.checked_sub(16_000) {
                None => (i * 262, 300),
                Some(j) => ((1 << 22) + j * 1048, 300),
            })
            .collect()
    }

    /// 20,000 groups of 60 to 360 bytes at scattered keys, as a slice's are.
    fn scattered() -> Vec<(u32, usize)> {
        let mut groups: Vec<(u32, usize)> = (0..20_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 9, i))
            .map(|(g, i)| (g ^ (g >> 7), 60 + (i as usize * 7919) % 300))
            .collect();
        groups.sort();
        groups.dedup_by_key(|(g, _)| *g);
        groups
    }

    /// The search is part of the format (it decides `m`, so the chunk of every group and the
    /// identifier of every record below the cut). These numbers pin it.
    #[test]
    fn the_chunk_count_search_is_pinned() {
        let groups = scattered();
        let m = choose_m(&groups, 23);
        assert_eq!(
            (first_fit(&groups), m, records(&groups, m)),
            (1641, 1431, 1447)
        );
        // Each group alone fits; the count never passes 2^bits.
        assert_eq!(choose_m(&[(0, 4000), (1, 4000)], 1), 2);
        assert_eq!(choose_m(&[], 23), 1);
        // A chunk in parts counts four records more: here four chunks, one of them empty,
        // cost less than two of which one is in parts (three records and four).
        let pair = [(0u32, 2100usize), (3 << 20, 2100), (1 << 22, 3000)];
        assert_eq!(choose_m(&pair, 23), 4);
        // A pair that shares no chunk at any count tried: the lower bound, one chunk in parts.
        assert_eq!(choose_m(&[(0, 2100), (1, 2100)], 23), 2);
    }

    /// The rule before it, a publisher's until it is told to take the cheapest counts.
    #[test]
    fn the_first_fit_search_is_pinned() {
        assert_eq!(first_fit(&uneven()), 2464);
        // A dense spot (two adjacent buckets whose groups do not fit one record together)
        // stops the search at four times its lower bound.
        assert_eq!(first_fit(&[(0, 2100), (1, 2100)]), 8);
        // The step lands on 4·lo: here 300, where the pair's chunk fits two parts.
        let mut landing = vec![(0u32, 2100usize), (1, 2100)];
        landing.extend((1..=300u32).map(|i| (i * 20_000, 1000)));
        let lo = (4200 + 300_000usize).div_ceil(4091) as u32;
        assert_eq!(first_fit(&landing), 4 * lo);
        assert_eq!(first_fit(&heavy()), 8224);
    }

    /// 1,100 groups in one spot that cannot share a part, more than the 1,022 a chunk's parts
    /// hold (part 0 is all index at 1,023 parts).
    fn heavy() -> Vec<(u32, usize)> {
        (0..1100u32).map(|g| (g, 4000)).collect()
    }

    /// A crowded spot costs in proportion to its own bytes, whatever the section holds beside
    /// it (issue 232). Kept at the count of the section without it, it would add the parts
    /// its groups need and a split. The search takes nothing dearer among the counts it tries,
    /// which start higher by the spot's own bytes and lie 1/64 apart.
    #[test]
    fn a_crowded_spot_costs_its_own_bytes() {
        let plain = scattered();
        let before = records(&plain, choose_m(&plain, 23));
        for n in [2u32, 10, 100, 1000] {
            // Adjacent groups of 2,100 bytes, no two of which fit one record: `n` records.
            let first = 6_000_000;
            let mut groups = plain.clone();
            groups.retain(|(g, _)| !(first..first + n).contains(g));
            let at = groups.partition_point(|(g, _)| *g < first);
            groups.splice(at..at, (0..n).map(|i| (first + i, 2100)));
            let after = records(&groups, choose_m(&groups, 23));
            let own = n as u64 + (n as usize * 2100).div_ceil(4091) as u64;
            assert!(
                after <= before + before / 32 + own + 2 * SPLIT_COST,
                "{n} groups: {before} records before, {after} after"
            );
            // The rule before it took four times the lower bound for any of them.
            let total: usize = groups.iter().map(|(_, s)| s).sum();
            let four = 4 * total.div_ceil(4091) as u64;
            assert!(records(&groups, first_fit(&groups)) >= four, "{n} groups");
        }
    }

    /// Past the parts a chunk holds, no count up to `4·lo` may fit: the steps go on to the
    /// first that does, at or past 2^23 / 1,022 ≈ 8,208. These numbers pin them.
    #[test]
    fn a_spot_past_the_parts_of_a_chunk_raises_the_count() {
        assert_eq!(choose_m(&heavy(), 23), 8224);
    }

    /// Over random changes of a bucket whose trie has long extensions: a slice writes a
    /// record exactly where the bucket at its start holds none of the same node.
    #[test]
    fn a_split_bucket_writes_only_the_nodes_the_start_does_not_hold() {
        use alloy_primitives::{U256, keccak256};
        use std::collections::{BTreeMap, BTreeSet};
        let entry = |i: u64| Account {
            nonce: i,
            balance: U256::from(i),
            storage_root: keccak256(i.to_be_bytes()),
            code_hash: keccak256((i + 1).to_be_bytes()),
        };
        let bucket =
            |s: &BTreeMap<B256, Account>| -> Vec<Entry> { s.clone().into_iter().collect() };
        let nodes = |start: Vec<Entry>, end: Vec<Entry>| -> BTreeSet<(Vec<u8>, B256)> {
            let c = BucketChange {
                prefix: 0,
                start,
                end,
            };
            bucket_group(Cut::Flat, Reuse::SamePath, &c)
                .unwrap()
                .1
                .into_iter()
                .map(|(p, n)| {
                    // The node without its mask, which says what this slice holds.
                    let body = match n.body {
                        SliceNodeBody::Leaves(l) => format!("{l:?}"),
                        SliceNodeBody::Node(n, _) => format!("{n:?}"),
                    };
                    (p, keccak256(body))
                })
                .collect()
        };
        let mut reused = 0;
        for seed in 0..12u64 {
            let pool = crate::state1::testkit::clustered_keys(seed, 260);
            let mut state: BTreeMap<B256, Account> =
                pool[..220].iter().map(|k| (*k, entry(1))).collect();
            let mut held = nodes(vec![], bucket(&state));
            for n in 0..12u64 {
                let start = bucket(&state);
                for j in 0..1 + n % 3 {
                    let r = keccak256([seed, n, j].map(u64::to_be_bytes).concat());
                    let k = pool[u16::from_be_bytes([r[0], r[1]]) as usize % pool.len()];
                    if r[2] % 4 == 0 || state.remove(&k).is_none() {
                        state.insert(k, entry(100 + n));
                    }
                }
                let end = bucket(&state);
                assert!(!bucket_fits(&start) && !bucket_fits(&end));
                let all = nodes(vec![], end.clone());
                let written = nodes(start, end);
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
