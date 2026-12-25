//! state1 versions: the records of a dataset that follows the chain (docs/state1-versions.md,
//! *As built*). A version is the state at one block, found by its state root: the version
//! record names the base and the cover, the slices that hold what changed since the base.
//! This module holds the identifiers and the byte formats; `ethswarm-verify`'s `vread` reads
//! an account at a version and [`super::slice`] builds slices.

use super::account::Account;
use super::records::{
    Cut, MAX_RECORD, end, finish, leaves, put_accounts, put_bytes, reader, top_nodes,
};
use crate::format::{HEADER_LEN, Reader, header};
use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};

/// `ReadyRecord`: the newest block whose version is stored, written each slot.
pub const KIND_READY: u8 = 30;
/// `VersionRecord`, found by the state root. (state1-versions.md named it 28, which blocks1
/// had already taken; 34 is reserved by lc1's fill record, PR 139.)
pub const KIND_VERSION: u8 = 35;
/// A chunk of one section of a slice in one record, or a part after the first of a chunk in
/// parts.
pub const KIND_SLICE: u8 = 36;
/// Part 0 of a chunk whose groups do not fit one record (`SliceMoreRecord`): the part count,
/// the first group key of every later part, then its own groups. 46 is lc1's batch list.
pub const KIND_SLICE_MORE: u8 = 47;
/// A record below the cut of a slice (kind 37): a node, or the accounts below a path.
pub const KIND_SLICE_NODE: u8 = 37;

/// The most entries a cover has.
pub const MAX_COVER: usize = 64;
/// The highest slice level: a slice of 2^20 blocks.
pub const MAX_LEVEL: u8 = 20;

/// The sections of an account-trie slice: 0 holds account leaf entries by bucket, `t` from
/// 3 to 6 the changed children at depth `t` grouped by their parent at depth `t − 1`.
pub const SECTIONS: [u8; 5] = [0, 3, 4, 5, 6];

/// The bits of a section's group key: the bucket prefix (23, or 0 in the flat cut) for
/// section 0, the parent's position for the others. `None`: the flat cut has no such
/// section.
pub fn group_bits(cut: Cut, section: u8) -> Option<u32> {
    match (cut, section) {
        (Cut::Mainnet, 0) => Some(23),
        (Cut::Mainnet, t @ 3..=6) => Some(4 * (t as u32 - 1)),
        (Cut::Flat, 0) => Some(0),
        _ => None,
    }
}

/// The chunk of a section cut into `m` ranges that holds group key `g`.
pub fn chunk_of(g: u32, m: u32, bits: u32) -> u32 {
    ((g as u64 * m as u64) >> bits) as u32
}

/// Identifiers, as in docs/state1-versions.md, *Identifiers*.
pub mod id {
    use super::*;

    fn named(s: String) -> B256 {
        keccak256(s.as_bytes())
    }

    pub fn version(chain: u64, root: &B256) -> B256 {
        named(format!("eth:{chain}:state1:version:{root:#x}"))
    }

    pub fn crown(chain: u64, root: &B256, part: u8) -> B256 {
        named(format!("eth:{chain}:state1:crown:{root:#x}:{part}"))
    }

    pub fn ready(chain: u64, slot: u64) -> B256 {
        named(format!("eth:{chain}:state1:ready:{slot}"))
    }

    /// Chunk `i` of section `t` of the level-`k` slice whose last block has hash `h`.
    pub fn slice(chain: u64, k: u8, h: &B256, t: u8, i: u32) -> B256 {
        named(format!("eth:{chain}:state1:slice:{k}:{h:#x}:{t}:{i}"))
    }

    /// Part `p` of chunk `i`: part 0 is the chunk's own identifier.
    pub fn slice_part(chain: u64, k: u8, h: &B256, t: u8, i: u32, p: u32) -> B256 {
        match p {
            0 => slice(chain, k, h, t, i),
            _ => named(format!(
                "eth:{chain}:state1:slice:{k}:{h:#x}:{t}:{i}:part:{p}"
            )),
        }
    }

    /// The record below the cut at nibble path `p`, of a bucket in section 0's chunk `i`.
    pub fn slice_node(chain: u64, k: u8, h: &B256, i: u32, p: &[u8]) -> Result<B256> {
        ensure!(p.len() <= 64, "state1: node path of {}", p.len());
        let hex = p
            .iter()
            .map(|n| {
                char::from_digit(*n as u32, 16)
                    .ok_or_else(|| anyhow::anyhow!("state1: node path not nibbles"))
            })
            .collect::<Result<String>>()?;
        Ok(named(format!(
            "eth:{chain}:state1:slice:{k}:{h:#x}:0:{i}:{hex}"
        )))
    }
}

/// One slice of a cover: the `2^level` blocks that end at `last`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverEntry {
    pub level: u8,
    pub last: u64,
    pub hash: B256,
    /// The number of chunks of each section, in the order of [`SECTIONS`]. Zero for a
    /// section the cut does not have.
    pub m: [u32; 5],
}

impl CoverEntry {
    /// The first block the slice holds.
    pub fn first(&self) -> u64 {
        self.last - ((1u64 << self.level) - 1)
    }
}

/// `VersionRecord`: the base and the cover of one state root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// `S`, the base block.
    pub generation_start: u64,
    pub generation_bits: u8,
    pub cut: Cut,
    /// Newest first.
    pub cover: Vec<CoverEntry>,
}

impl Version {
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_kind(KIND_VERSION, None)
    }

    /// The record of `kind`: 35, or 43 (docs/state1-storage.md, *`VersionRecord` (kind
    /// 43)*) with `m7`, the chunk count of section 7, one per cover entry.
    pub(crate) fn encode_kind(&self, kind: u8, m7: Option<&[u32]>) -> Result<Vec<u8>> {
        if let Some(m7) = m7 {
            ensure!(
                m7.len() == self.cover.len(),
                "state1: {} section-7 counts for {} slices",
                m7.len(),
                self.cover.len()
            );
        }
        let (b, c, p) = self.cut.depths();
        let mut buf = header(kind);
        buf.extend(self.generation_start.to_be_bytes());
        buf.extend([self.generation_bits, b, c, p]);
        buf.push(u8::try_from(self.cover.len())?);
        for (i, e) in self.cover.iter().enumerate() {
            buf.push(e.level);
            buf.extend(e.last.to_be_bytes());
            buf.extend(e.hash.as_slice());
            for m in e.m {
                buf.extend(m.to_be_bytes());
            }
            if let Some(m7) = m7 {
                buf.extend(m7[i].to_be_bytes());
            }
        }
        let rec = finish(buf)?;
        Self::decode_kind(&rec, kind)?;
        Ok(rec)
    }

    /// Decodes a version record and checks its cover (docs/state1-versions.md,
    /// *`VersionRecord`*): at most [`MAX_COVER`] entries, newest first, each of a level of at
    /// most [`MAX_LEVEL`] and ending on a multiple of `2^level`, each starting where the one
    /// after it ends, the oldest starting right after the base block; the number of chunks of
    /// every section the cut has between 1 and its groups, zero for the others.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        Ok(Self::decode_kind(buf, KIND_VERSION)?.0)
    }

    /// Decodes a record of `kind`, 35 or 43, with kind 43's section-7 chunk counts (empty
    /// for kind 35): at most [`MAX_STORAGE_COVER`] entries, and each count
    /// between 1 and the section's groups (2^23 in the mainnet cut, 1 in the flat cut).
    pub(crate) fn decode_kind(buf: &[u8], kind: u8) -> Result<(Self, Vec<u32>)> {
        let storage = match kind {
            KIND_VERSION => false,
            KIND_STORAGE_VERSION => true,
            k => bail!("state1: version record kind {k}"),
        };
        let mut r = reader(buf, kind)?;
        let generation_start = r.u64()?;
        let generation_bits = r.u8()?;
        let cut = Cut::from_depths((r.u8()?, r.u8()?, r.u8()?))?;
        ensure!(
            generation_bits <= MAX_LEVEL,
            "state1: generation bits {generation_bits}"
        );
        let count = r.u8()? as usize;
        ensure!(
            count <= max_cover(storage),
            "state1: a cover of {count} slices"
        );
        let mut cover = Vec::with_capacity(count);
        let mut m7s = Vec::new();
        for _ in 0..count {
            let level = r.u8()?;
            let last = r.u64()?;
            let hash = r.hash()?;
            let mut m = [0u32; 5];
            for x in &mut m {
                *x = r.u32()?;
            }
            if storage {
                let m7 = r.u32()?;
                let bits = section7_bits(cut);
                ensure!(
                    m7 >= 1 && m7 as u64 <= 1u64 << bits,
                    "state1: section 7 in {m7} chunks"
                );
                m7s.push(m7);
            }
            ensure!(level <= MAX_LEVEL, "state1: slice level {level}");
            ensure!(
                last.is_multiple_of(1u64 << level) && last >= 1u64 << level,
                "state1: a level-{level} slice ending at block {last}"
            );
            for (t, x) in SECTIONS.iter().zip(m) {
                match group_bits(cut, *t) {
                    Some(bits) => ensure!(
                        x >= 1 && x as u64 <= 1u64 << bits,
                        "state1: section {t} in {x} chunks"
                    ),
                    None => ensure!(x == 0, "state1: section {t} the cut does not have"),
                }
            }
            cover.push(CoverEntry {
                level,
                last,
                hash,
                m,
            });
        }
        end(&r)?;
        // Without additions: a crafted `u64::MAX` is refused, never an overflow.
        let mut start = generation_start;
        for e in cover.iter().rev() {
            ensure!(
                e.last - (1u64 << e.level) == start,
                "state1: the cover leaves a gap or overlaps at block {start}"
            );
            start = e.last;
        }
        Ok((
            Self {
                generation_start,
                generation_bits,
                cut,
                cover,
            },
            m7s,
        ))
    }

    /// The last block the cover reaches, `M`: the base block for an empty cover.
    pub fn reaches(&self) -> u64 {
        self.cover.first().map_or(self.generation_start, |e| e.last)
    }
}

/// `ReadyRecord`: the newest block whose version, crown and slices are stored, every version
/// from the base up to it included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub block: u64,
    pub block_hash: B256,
    pub state_root: B256,
}

impl Ready {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut buf = header(KIND_READY);
        buf.extend(self.block.to_be_bytes());
        buf.extend(self.block_hash.as_slice());
        buf.extend(self.state_root.as_slice());
        finish(buf)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_READY)?;
        let rec = Self {
            block: r.u64()?,
            block_hash: r.hash()?,
            state_root: r.hash()?,
        };
        end(&r)?;
        Ok(rec)
    }
}

/// What a slice holds for one bucket (section 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketEntry {
    /// Form 0: the accounts that changed, `None` for one removed; the bucket's accounts
    /// before the slice are a list (they fit one record).
    Diff(Vec<(B256, Option<Account>)>),
    /// Form 2: every account of the bucket at the slice's last block.
    Complete(Vec<(B256, Account)>),
    /// Form 1: the bucket's top nodes at the slice's last block (two in the mainnet cut,
    /// the root in the flat cut; empty for an empty slot), each with the mask of its
    /// children that have a record below the cut in this slice.
    Nodes(Vec<(Vec<u8>, u16)>),
}

/// A group of section 0: one bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketGroup {
    pub prefix: u32,
    pub entry: BucketEntry,
}

/// A group of a hash section: the changed children of one node, as `(nibble, reference)`,
/// a reference of zero for a child that is now empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashGroup {
    pub parent: u32,
    pub children: Vec<(u8, B256)>,
}

/// The groups of one chunk of a section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chunk {
    Buckets(Vec<BucketGroup>),
    Hashes(Vec<HashGroup>),
}

fn put_account(buf: &mut Vec<u8>, key: &B256, a: Option<&Account>) -> Result<()> {
    buf.extend(key.as_slice());
    match a {
        Some(a) => {
            let slim = a.slim_rlp();
            buf.push(u8::try_from(slim.len())?);
            buf.extend(slim);
        }
        None => buf.push(0),
    }
    Ok(())
}

/// The bytes a bucket group takes in a chunk. A chunk holding nothing but a complete group is
/// exactly as large as the base's leaf-form bucket record of the same accounts, so a bucket
/// fits a slice chunk alone exactly when it fits a base record.
pub fn bucket_group_bytes(g: &BucketGroup) -> Result<Vec<u8>> {
    let mut buf = g.prefix.to_be_bytes().to_vec();
    match &g.entry {
        BucketEntry::Diff(changes) => {
            ensure!(!changes.is_empty(), "state1: an empty bucket diff");
            buf.push(0);
            buf.extend(u16::try_from(changes.len())?.to_be_bytes());
            for (k, a) in changes {
                put_account(&mut buf, k, a.as_ref())?;
            }
        }
        BucketEntry::Complete(accounts) => {
            buf.push(2);
            put_accounts(&mut buf, accounts)?;
        }
        BucketEntry::Nodes(tops) => {
            buf.push(1);
            for (node, mask) in tops {
                put_bytes(&mut buf, node)?;
                buf.extend(mask.to_be_bytes());
            }
        }
    }
    Ok(buf)
}

/// The bytes a hash group takes in a chunk.
pub fn hash_group_bytes(g: &HashGroup) -> Result<Vec<u8>> {
    ensure!(!g.children.is_empty(), "state1: an empty hash group");
    let mut mask = 0u16;
    for w in g.children.windows(2) {
        ensure!(w[0].0 < w[1].0, "state1: hash group children out of order");
    }
    for (n, _) in &g.children {
        ensure!(*n < 16, "state1: child nibble {n}");
        mask |= 1 << n;
    }
    let mut buf = g.parent.to_be_bytes().to_vec();
    buf.extend(mask.to_be_bytes());
    for (_, h) in &g.children {
        buf.extend(h.as_slice());
    }
    Ok(buf)
}

/// A chunk's record from its groups' bytes, in group order: one that fits a record.
pub fn chunk_record(groups: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut buf = header(KIND_SLICE);
    for g in groups {
        buf.extend(g);
    }
    finish(buf)
}

/// The most parts a chunk has: part 0 then holds its index alone (2 + 4 · 1,022 bytes).
pub const MAX_PARTS: usize = 1023;

/// How a chunk whose groups have these sizes (in order) is split into parts: the number of
/// groups in each. One part when they fit one record; else as many whole groups in each part
/// as fit, in order, part 0's room less its index (which may leave part 0 without a group),
/// every later part holding at least one. `None`: more than [`MAX_PARTS`] parts, or a group
/// larger than a record's room (which no writer makes: `chunk_records` refuses it first).
pub fn chunk_split(sizes: &[usize]) -> Option<Vec<usize>> {
    chunk_split_in(sizes, CHUNK_ROOM)
}

/// The bytes a kind-36 chunk holds for its groups: a record less the header.
pub const CHUNK_ROOM: usize = MAX_RECORD - HEADER_LEN;

/// [`chunk_split`] for chunks whose records hold `room` bytes of groups (one less in the
/// storage sections, `storage::STORAGE_CHUNK_ROOM`).
pub fn chunk_split_in(sizes: &[usize], room: usize) -> Option<Vec<usize>> {
    if sizes.iter().sum::<usize>() <= room {
        return Some(vec![sizes.len()]);
    }
    // Part 0's room depends on the part count, its index's length: packed again until the
    // count it was packed for is the count it makes (the count only grows from 2).
    let mut parts_for = 2usize;
    loop {
        if parts_for > MAX_PARTS {
            return None;
        }
        let mut parts = vec![0usize];
        let mut left = room - (2 + 4 * (parts_for - 1));
        for s in sizes {
            if *s > left && (parts.len() == 1 || *parts.last().expect("a part") > 0) {
                parts.push(0);
                left = room;
            }
            left = left.checked_sub(*s)?;
            *parts.last_mut().expect("a part") += 1;
        }
        if parts.len() == parts_for {
            return Some(parts);
        }
        parts_for = parts.len().max(parts_for + 1);
    }
}

/// A chunk's records from its groups' bytes, in group order, split as [`chunk_split`] says:
/// a chunk that fits one record is that record alone, as [`chunk_record`] writes it. Else
/// part 0 is a `SliceMoreRecord`: the part count `P` (u16, at least 2), the first group key
/// of each part after it (u32 each), then its own groups; parts 1 to `P − 1` are
/// `SliceRecord`s. A reader so fetches part 0 and at most one more.
pub fn chunk_records(groups: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
    for g in groups {
        ensure!(
            chunk_size([g.len()]) <= MAX_RECORD,
            "state1: a slice group of {} bytes",
            g.len()
        );
    }
    let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
    let split = chunk_split(&sizes)
        .ok_or_else(|| anyhow::anyhow!("state1: a slice chunk of more than {MAX_PARTS} parts"))?;
    if split.len() == 1 {
        return Ok(vec![chunk_record(groups)?]);
    }
    let mut parts = Vec::with_capacity(split.len());
    let mut at = 0;
    for n in &split {
        parts.push(&groups[at..at + n]);
        at += n;
    }
    let mut first = header(KIND_SLICE_MORE);
    first.extend(u16::try_from(parts.len())?.to_be_bytes());
    for p in &parts[1..] {
        first.extend(&p[0][..4]);
    }
    for g in parts[0] {
        first.extend(g);
    }
    let mut out = vec![finish(first)?];
    for p in &parts[1..] {
        out.push(chunk_record(p)?);
    }
    Ok(out)
}

/// Reads, of chunk `i` of section `t` of slice `(k, h)` (a section of `m` chunks), the part
/// that holds group key `want` if the chunk has it: the whole chunk when it is one record,
/// else part 0 and the one part its index names (docs/state1-versions.md, *Chunk parts*).
/// Each part's groups are checked against the index: a part's first group is the index's
/// key, and its groups end before the next part's.
#[allow(clippy::too_many_arguments)]
pub fn read_chunk(
    fetch: &mut dyn FnMut(B256) -> Result<Vec<u8>>,
    chain: u64,
    k: u8,
    h: &B256,
    cut: Cut,
    t: u8,
    i: u32,
    m: u32,
    want: u32,
) -> Result<Chunk> {
    let buf = fetch(id::slice_part(chain, k, h, t, i, 0))?;
    if buf.len() < HEADER_LEN || buf[HEADER_LEN - 1] != KIND_SLICE_MORE {
        return Chunk::decode(&buf, cut, t, i, m);
    }
    let mut r = reader(&buf, KIND_SLICE_MORE)?;
    let count = u16::from_be_bytes(r.take(2)?.try_into()?) as usize;
    ensure!(
        (2..=MAX_PARTS).contains(&count),
        "state1: a slice chunk of {count} parts"
    );
    let mut index = Vec::with_capacity(count - 1);
    for _ in 1..count {
        index.push(u32::from_be_bytes(r.take(4)?.try_into()?));
    }
    ensure!(
        index.windows(2).all(|w| w[0] < w[1]),
        "state1: a slice chunk's parts out of order"
    );
    let bits =
        group_bits(cut, t).ok_or_else(|| anyhow::anyhow!("state1: section {t} in this cut"))?;
    ensure!(
        m >= 1
            && index
                .iter()
                .all(|g| (*g as u64) < 1u64 << bits && chunk_of(*g, m, bits) == i),
        "state1: a slice chunk's index names a group outside chunk {i} of {m}"
    );
    // Part 0 may hold no group: when the first does not fit beside the index.
    let head = Chunk::decode_body(r, cut, t, i, m)?;
    ensure!(
        head.keys().last().is_none_or(|l| *l < index[0]),
        "state1: part 0 of a slice chunk reaches past part 1"
    );
    let j = index.partition_point(|f| *f <= want);
    if j == 0 {
        return Ok(head);
    }
    let part = Chunk::decode(
        &fetch(id::slice_part(chain, k, h, t, i, j as u32))?,
        cut,
        t,
        i,
        m,
    )?;
    let keys = part.keys();
    ensure!(
        keys.first() == Some(&index[j - 1]),
        "state1: part {j} of a slice chunk does not start where its index says"
    );
    ensure!(
        index
            .get(j)
            .is_none_or(|next| keys.last().is_some_and(|l| l < next)),
        "state1: part {j} of a slice chunk reaches past part {}",
        j + 1
    );
    Ok(part)
}

/// The size of a chunk's record holding groups of these sizes.
pub fn chunk_size(group_sizes: impl IntoIterator<Item = usize>) -> usize {
    HEADER_LEN + group_sizes.into_iter().sum::<usize>()
}

/// Whether `key` lies in the 23-bit bucket `prefix` (or anywhere, in the flat cut).
fn in_bucket(cut: Cut, key: &B256, prefix: u32) -> bool {
    cut == Cut::Flat || super::records::in_bucket(key, prefix)
}

impl Chunk {
    /// Decodes chunk `i` of section `t` of a slice whose section has `m` chunks, held in one
    /// record (or one part of a chunk after its first), refusing a group outside the chunk's
    /// range or out of order, and every form error. A chunk in parts is read with
    /// [`read_chunk`].
    pub fn decode(buf: &[u8], cut: Cut, t: u8, i: u32, m: u32) -> Result<Self> {
        Self::decode_body(reader(buf, KIND_SLICE)?, cut, t, i, m)
    }

    /// The group keys, in order.
    fn keys(&self) -> Vec<u32> {
        match self {
            Self::Buckets(g) => g.iter().map(|g| g.prefix).collect(),
            Self::Hashes(g) => g.iter().map(|g| g.parent).collect(),
        }
    }

    /// The groups of a record's body.
    fn decode_body(mut r: Reader, cut: Cut, t: u8, i: u32, m: u32) -> Result<Self> {
        let bits =
            group_bits(cut, t).ok_or_else(|| anyhow::anyhow!("state1: section {t} in this cut"))?;
        let mut last: Option<u32> = None;
        let mut key = |r: &mut Reader| -> Result<u32> {
            let g = r.u32()?;
            ensure!(
                (g as u64) < 1u64 << bits,
                "state1: group key {g} of {bits} bits"
            );
            ensure!(
                chunk_of(g, m, bits) == i,
                "state1: group {g} outside chunk {i} of {m}"
            );
            ensure!(
                last.is_none_or(|l| l < g),
                "state1: groups out of order in a slice chunk"
            );
            last = Some(g);
            Ok(g)
        };
        if t == 0 {
            let mut groups = Vec::new();
            while !r.0.is_empty() {
                let prefix = key(&mut r)?;
                let entry = match r.u8()? {
                    0 => {
                        let n = r.u16()? as usize;
                        ensure!(n > 0, "state1: an empty bucket diff");
                        let mut changes: Vec<(B256, Option<Account>)> =
                            Vec::with_capacity(n.min(r.0.len() / 33));
                        for _ in 0..n {
                            let k = r.hash()?;
                            let len = r.u8()? as usize;
                            let a = match len {
                                0 => None,
                                _ => Some(Account::from_slim(r.take(len)?)?),
                            };
                            ensure!(
                                in_bucket(cut, &k, prefix),
                                "state1: key {k} outside its bucket"
                            );
                            ensure!(
                                changes.last().is_none_or(|(l, _)| *l < k),
                                "state1: keys out of order"
                            );
                            changes.push((k, a));
                        }
                        BucketEntry::Diff(changes)
                    }
                    2 => BucketEntry::Complete(leaves(&mut r, |k| in_bucket(cut, k, prefix))?),
                    1 => {
                        let mut tops = Vec::new();
                        for _ in 0..top_nodes(cut) {
                            let node = r.bytes()?;
                            let mask = r.u16()?;
                            ensure!(
                                !node.is_empty() || mask == 0,
                                "state1: children below an empty slot"
                            );
                            tops.push((node, mask));
                        }
                        BucketEntry::Nodes(tops)
                    }
                    f => bail!("state1: bucket form {f} in a slice"),
                };
                groups.push(BucketGroup { prefix, entry });
            }
            Ok(Self::Buckets(groups))
        } else {
            let mut groups = Vec::new();
            while !r.0.is_empty() {
                let parent = key(&mut r)?;
                let mask = r.u16()?;
                ensure!(mask != 0, "state1: an empty hash group");
                let mut children = Vec::new();
                for n in 0..16u8 {
                    if mask & (1 << n) != 0 {
                        children.push((n, r.hash()?));
                    }
                }
                groups.push(HashGroup { parent, children });
            }
            Ok(Self::Hashes(groups))
        }
    }
}

/// What a record below the cut of a slice holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SliceNodeBody {
    /// Form 0: every account below the path at the slice's last block.
    Leaves(Vec<(B256, Account)>),
    /// Form 1: the node at the path, with the mask of its children that have a record in
    /// this slice (bit 0 for an extension's one child).
    Node(Vec<u8>, u16),
}

/// A record below the cut of a slice (kind 37). Its leaf form is laid out as the base's
/// `NodeRecord`, so the same accounts fit both or neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceNode {
    pub path: Vec<u8>,
    pub body: SliceNodeBody,
}

impl SliceNode {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            self.path.len() <= 64 && self.path.iter().all(|n| *n < 16),
            "state1: a node path of {} nibbles",
            self.path.len()
        );
        let mut buf = header(KIND_SLICE_NODE);
        put_bytes(&mut buf, &self.path)?;
        match &self.body {
            SliceNodeBody::Leaves(accounts) => {
                ensure!(
                    !accounts.is_empty(),
                    "state1: a node record with no account"
                );
                buf.push(0);
                put_accounts(&mut buf, accounts)?;
            }
            SliceNodeBody::Node(node, mask) => {
                ensure!(!node.is_empty(), "state1: an empty node in a node record");
                buf.push(1);
                put_bytes(&mut buf, node)?;
                buf.extend(mask.to_be_bytes());
            }
        }
        let rec = finish(buf)?;
        Self::decode(&rec)?;
        Ok(rec)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_SLICE_NODE)?;
        let path = r.bytes()?;
        ensure!(
            path.len() <= 64 && path.iter().all(|n| *n < 16),
            "state1: a node path of {} nibbles",
            path.len()
        );
        let body = match r.u8()? {
            0 => {
                let accounts = leaves(&mut r, |k| super::records::under(k, &path))?;
                ensure!(
                    !accounts.is_empty(),
                    "state1: a node record with no account"
                );
                SliceNodeBody::Leaves(accounts)
            }
            1 => {
                let node = r.bytes()?;
                ensure!(!node.is_empty(), "state1: an empty node in a node record");
                SliceNodeBody::Node(node, r.u16()?)
            }
            f => bail!("state1: node form {f} in a slice"),
        };
        end(&r)?;
        Ok(Self { path, body })
    }
}

/// `VersionRecord` with storage: kind 35 with section 7's chunk count per cover entry.
pub const KIND_STORAGE_VERSION: u8 = 43;

/// The same with one u64 behind the header: the first block whose small codes are packed into
/// the slices ([`super::codes`]). A slice of the cover that ends at it or later has section 8;
/// a code of an earlier block has a code record, as every code has at kind 43.
pub const KIND_CODES_VERSION: u8 = 49;

/// The most entries a cover of kind 43 or 49 has: 65 bytes an entry.
pub const MAX_STORAGE_COVER: usize = 62;

/// The most entries a version's cover has, with storage (kinds 43 and 49) or without (kind 35). A
/// block whose cover is longer gets no version.
pub fn max_cover(storage: bool) -> usize {
    if storage {
        MAX_STORAGE_COVER
    } else {
        MAX_COVER
    }
}

/// The bits of section 7's group key: the account bucket's prefix (23, or 0 in the flat
/// cut).
pub fn section7_bits(cut: Cut) -> u32 {
    // Section 7 is grouped as section 0 is: by the account bucket.
    group_bits(cut, 0).expect("every cut has a section 0")
}

/// `VersionRecord` with storage (kind 43, or 49 with the small codes in the slices).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageVersion {
    pub version: Version,
    /// Section 7's chunk count, one per cover entry, in cover order.
    pub m7: Vec<u32>,
    /// The first block whose small codes are in the slices (kind 49), or `None` (kind 43).
    pub codes_from: Option<u64>,
}

impl StorageVersion {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let rec = self
            .version
            .encode_kind(KIND_STORAGE_VERSION, Some(&self.m7))?;
        let Some(from) = self.codes_from else {
            return Ok(rec);
        };
        let mut buf = header(KIND_CODES_VERSION);
        buf.extend(from.to_be_bytes());
        buf.extend(&rec[HEADER_LEN..]);
        let rec = super::records::finish(buf)?;
        ensure!(
            Self::decode(&rec)? == *self,
            "state1: a version record that does not read back"
        );
        Ok(rec)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        if buf.get(HEADER_LEN - 1) != Some(&KIND_CODES_VERSION) {
            let (version, m7) = Version::decode_kind(buf, KIND_STORAGE_VERSION)?;
            return Ok(Self {
                version,
                m7,
                codes_from: None,
            });
        }
        let from = reader(buf, KIND_CODES_VERSION)?.u64()?;
        let mut rest = header(KIND_STORAGE_VERSION);
        rest.extend(&buf[HEADER_LEN + 8..]);
        let (version, m7) = Version::decode_kind(&rest, KIND_STORAGE_VERSION)?;
        // Otherwise no slice has a small code: kind 43 says that.
        ensure!(
            version.generation_start < from
                && version.cover.first().is_some_and(|e| from <= e.last),
            "state1: small codes from block {from} on, outside the version's cover"
        );
        Ok(Self {
            version,
            m7,
            codes_from: Some(from),
        })
    }
}

/// Decodes a version record of any kind, as an account reader must (docs/state1-storage.md,
/// *`VersionRecord` (kind 43)*): the version, section 7's chunk counts for one with
/// storage, and the first block whose small codes are in the slices for kind 49.
pub fn decode_any_version(buf: &[u8]) -> Result<(Version, Option<Vec<u32>>, Option<u64>)> {
    match buf.get(HEADER_LEN - 1) {
        Some(&KIND_STORAGE_VERSION | &KIND_CODES_VERSION) => {
            let v = StorageVersion::decode(buf)?;
            Ok((v.version, Some(v.m7), v.codes_from))
        }
        _ => Ok((Version::decode(buf)?, None, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(level: u8, last: u64) -> CoverEntry {
        CoverEntry {
            level,
            last,
            hash: B256::repeat_byte(level),
            m: [3, 1, 2, 4, 5],
        }
    }

    fn version(s: u64, cover: Vec<CoverEntry>) -> Version {
        Version {
            generation_start: s,
            generation_bits: 18,
            cut: Cut::Mainnet,
            cover,
        }
    }

    #[test]
    fn a_cover_tiles_from_the_base_on_absolute_boundaries() {
        // Base at 100 (off the 2^18 grid): 101..=104, 105..=112, 113..=128, 129.
        let v = version(
            100,
            vec![entry(0, 129), entry(4, 128), entry(3, 112), entry(2, 104)],
        );
        let rec = v.encode().unwrap();
        assert_eq!(Version::decode(&rec).unwrap(), v);
        assert_eq!(v.reaches(), 129);
        assert_eq!(v.cover[3].first(), 101);
        // An empty cover: the version of the base block itself.
        assert_eq!(version(100, vec![]).reaches(), 100);
        for bad in [
            vec![entry(0, 129), entry(4, 128), entry(2, 104)], // a gap
            vec![entry(1, 102), entry(0, 101)],                // overlap
            vec![entry(2, 102)],                               // off its grid
            vec![entry(0, 101), entry(0, 102)],                // oldest first
        ] {
            assert!(version(100, bad).encode().is_err());
        }
    }

    #[test]
    fn a_section_count_must_fit_its_cut() {
        let mut e = entry(0, 101);
        e.m[1] = 257; // section 3 has 256 groups
        assert!(version(100, vec![e]).encode().is_err());
        let flat = Version {
            generation_start: 100,
            generation_bits: 0,
            cut: Cut::Flat,
            cover: vec![CoverEntry {
                level: 0,
                last: 101,
                hash: B256::ZERO,
                m: [1, 0, 0, 0, 0],
            }],
        };
        assert_eq!(Version::decode(&flat.encode().unwrap()).unwrap(), flat);
        let mut two = flat.clone();
        two.cover[0].m[0] = 2;
        assert!(two.encode().is_err());
    }

    #[test]
    fn a_chunk_refuses_groups_outside_its_range() {
        let g = |parent| HashGroup {
            parent,
            children: vec![(1, B256::repeat_byte(1)), (9, B256::ZERO)],
        };
        let bytes = |gs: &[HashGroup]| {
            chunk_record(
                &gs.iter()
                    .map(|g| hash_group_bytes(g).unwrap())
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        // Section 3, 8 bits, in 4 chunks: chunk 1 holds parents 64 to 127.
        let rec = bytes(&[g(64), g(127)]);
        assert_eq!(
            Chunk::decode(&rec, Cut::Mainnet, 3, 1, 4).unwrap(),
            Chunk::Hashes(vec![g(64), g(127)])
        );
        assert!(Chunk::decode(&rec, Cut::Mainnet, 3, 0, 4).is_err());
        assert!(Chunk::decode(&bytes(&[g(127), g(64)]), Cut::Mainnet, 3, 1, 4).is_err());
        assert!(Chunk::decode(&bytes(&[g(63)]), Cut::Mainnet, 3, 1, 4).is_err());
        // An empty chunk is a chunk.
        assert_eq!(
            Chunk::decode(&chunk_record(&[]).unwrap(), Cut::Mainnet, 3, 2, 4).unwrap(),
            Chunk::Hashes(vec![])
        );
    }

    #[test]
    fn a_chunk_too_full_for_a_record_is_read_in_parts() {
        // Section 6, 20 bits, in one chunk: 300 groups of 34 + 32 · 16 bytes do not fit one
        // record.
        let gs: Vec<HashGroup> = (0..300u32)
            .map(|parent| HashGroup {
                parent: parent * 7,
                children: (0..16u8).map(|n| (n, B256::repeat_byte(n + 1))).collect(),
            })
            .collect();
        let bytes: Vec<Vec<u8>> = gs.iter().map(|g| hash_group_bytes(g).unwrap()).collect();
        let parts = chunk_records(&bytes).unwrap();
        assert!(parts.len() > 2);
        assert!(parts.iter().all(|p| p.len() <= MAX_RECORD));
        assert_eq!(parts[0][4], KIND_SLICE_MORE);
        assert!(parts[1..].iter().all(|p| p[4] == KIND_SLICE));
        let h = B256::repeat_byte(9);
        // Reads `want` from these parts, and counts the records fetched.
        let read = |parts: &[Vec<u8>], want: u32| {
            let held: std::collections::HashMap<B256, Vec<u8>> = parts
                .iter()
                .enumerate()
                .map(|(p, r)| (id::slice_part(1, 3, &h, 6, 0, p as u32), r.clone()))
                .collect();
            let mut n = 0;
            let mut fetch = |id: B256| {
                n += 1;
                held.get(&id)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("missing {id}"))
            };
            let c = read_chunk(&mut fetch, 1, 3, &h, Cut::Mainnet, 6, 0, 1, want);
            c.map(|c| (c, n))
        };
        // Every group is found, in two records at most; and only once.
        let mut seen = Vec::new();
        for g in &gs {
            let (c, n) = read(&parts, g.parent).unwrap();
            assert!(n <= 2);
            let Chunk::Hashes(found) = c else { panic!() };
            assert!(found.contains(g));
            seen.extend(found);
        }
        seen.sort_by_key(|g| g.parent);
        seen.dedup();
        assert_eq!(seen, gs);
        // A chunk that fits is the one record it always was.
        assert_eq!(
            chunk_records(&bytes[..2]).unwrap(),
            vec![chunk_record(&bytes[..2]).unwrap()]
        );
        // A part missing: the read asks for it. Parts swapped: not where the index says.
        let last = gs.last().unwrap().parent;
        assert!(read(&parts[..1], last).is_err());
        let mut swapped = parts.clone();
        swapped.swap(1, 2);
        let mid = {
            let Chunk::Hashes(p1) = Chunk::decode(&parts[1], Cut::Mainnet, 6, 0, 1).unwrap() else {
                panic!()
            };
            p1[0].parent
        };
        assert!(read(&swapped, mid).is_err());
        // The split: one part when it fits; part 0 left without a group when its index
        // leaves no room for the first; no more than MAX_PARTS parts.
        assert_eq!(chunk_split(&[100, 200]), Some(vec![2]));
        assert_eq!(chunk_split(&[4091, 10]), Some(vec![0, 1, 1]));
        assert_eq!(
            chunk_split(&[4000; MAX_PARTS - 1]).map(|s| s.len()),
            Some(MAX_PARTS)
        );
        assert_eq!(chunk_split(&[4000; MAX_PARTS + 1]), None);
        // An index key outside the chunk (the last, so the index stays ascending): refused.
        let mut outside = parts.clone();
        let at = 5 + 2 + 4 * (parts.len() - 2);
        outside[0][at..at + 4].copy_from_slice(&(1u32 << 20).to_be_bytes());
        let e = format!("{:#}", read(&outside, 0).unwrap_err());
        assert!(e.contains("index names a group outside"), "{e}");
        // The other refusals of part 0's index and of a part's bounds.
        let refused = |edit: &dyn Fn(&mut Vec<Vec<u8>>), want: u32, what: &str| {
            let mut p = parts.clone();
            edit(&mut p);
            let e = format!("{:#}", read(&p, want).unwrap_err());
            assert!(e.contains(what), "{what}: {e}");
        };
        // A count outside 2 to MAX_PARTS.
        refused(
            &|p| p[0][5..7].copy_from_slice(&1u16.to_be_bytes()),
            0,
            "parts",
        );
        refused(
            &|p| p[0][5..7].copy_from_slice(&(MAX_PARTS as u16 + 1).to_be_bytes()),
            0,
            "parts",
        );
        // An index that does not ascend: its first two keys swapped.
        refused(
            &|p| {
                let (a, b) = (p[0][7..11].to_vec(), p[0][11..15].to_vec());
                p[0][7..11].copy_from_slice(&b);
                p[0][11..15].copy_from_slice(&a);
            },
            0,
            "out of order",
        );
        // Part 0 reaching past part 1: part 1's first key lowered to part 0's first group's.
        let first = gs[0].parent;
        refused(
            &|p| p[0][7..11].copy_from_slice(&first.to_be_bytes()),
            0,
            "reaches past part 1",
        );
        // A part reaching past the next: part 2's first key lowered into part 1's groups,
        // and the read of a key in part 1.
        let Chunk::Hashes(p1) = Chunk::decode(&parts[1], Cut::Mainnet, 6, 0, 1).unwrap() else {
            panic!()
        };
        let (start1, inside) = (p1[0].parent, p1[1].parent);
        refused(
            &|p| p[0][11..15].copy_from_slice(&inside.to_be_bytes()),
            start1,
            "reaches past part 2",
        );
        // Part 0 without a group (its first does not fit beside the index) reads too: a
        // bucket group of nearly a record, then a small one, in section 0's chunk 0 of 1.
        let in_bucket = |p: u32, n: u64| -> Vec<(B256, Account)> {
            let mut v: Vec<(B256, Account)> = accounts(n)
                .into_iter()
                .map(|(mut k, a)| {
                    let w = (u32::from_be_bytes(k[..4].try_into().unwrap()) & 0x1ff) | (p << 9);
                    k.0[..4].copy_from_slice(&w.to_be_bytes());
                    (k, a)
                })
                .collect();
            v.sort_by_key(|(k, _)| *k);
            v
        };
        let n = (1..200u64)
            .take_while(|n| {
                let g = BucketGroup {
                    prefix: 5,
                    entry: BucketEntry::Complete(in_bucket(5, *n)),
                };
                chunk_size([bucket_group_bytes(&g).unwrap().len()]) <= MAX_RECORD
            })
            .last()
            .unwrap();
        let groups = [
            BucketGroup {
                prefix: 5,
                entry: BucketEntry::Complete(in_bucket(5, n)),
            },
            BucketGroup {
                prefix: 6,
                entry: BucketEntry::Complete(in_bucket(6, 3)),
            },
        ];
        let gb: Vec<Vec<u8>> = groups
            .iter()
            .map(|g| bucket_group_bytes(g).unwrap())
            .collect();
        let sizes: Vec<usize> = gb.iter().map(Vec::len).collect();
        assert_eq!(chunk_split(&sizes).unwrap()[0], 0, "{sizes:?}");
        let held: std::collections::HashMap<B256, Vec<u8>> = chunk_records(&gb)
            .unwrap()
            .into_iter()
            .enumerate()
            .map(|(p, r)| (id::slice_part(1, 3, &h, 0, 0, p as u32), r))
            .collect();
        let mut fetch = |id: B256| {
            held.get(&id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing {id}"))
        };
        for (g, want) in groups.iter().zip([5u32, 6]) {
            let Chunk::Buckets(found) =
                read_chunk(&mut fetch, 1, 3, &h, Cut::Mainnet, 0, 0, 1, want).unwrap()
            else {
                panic!()
            };
            assert!(found.contains(g));
        }
        // Part 0 alone is no chunk.
        assert!(Chunk::decode(&parts[0], Cut::Mainnet, 6, 0, 1).is_err());
    }

    fn accounts(n: u64) -> Vec<(B256, Account)> {
        let mut v: Vec<(B256, Account)> = (0..n)
            .map(|i| {
                (
                    keccak256(i.to_be_bytes()),
                    Account {
                        nonce: i,
                        balance: alloy_primitives::U256::from(i) << 64,
                        storage_root: super::super::account::EMPTY_ROOT,
                        code_hash: super::super::account::EMPTY_CODE,
                    },
                )
            })
            .collect();
        v.sort_by_key(|e| e.0);
        v
    }

    #[test]
    fn leaf_forms_are_as_large_as_the_base_records() {
        use super::super::records::leaves_size;
        for n in [1, 7, 40] {
            let a = accounts(n);
            // A chunk holding one complete group, against the base's leaf-form bucket.
            let g = bucket_group_bytes(&BucketGroup {
                prefix: 0,
                entry: BucketEntry::Complete(a.clone()),
            })
            .unwrap();
            assert_eq!(chunk_record(&[g]).unwrap().len(), leaves_size(4, &a));
            // A leaf-form record below the cut, against the base's leaf-form node record: the
            // same accounts at the root, and moved under a path of seven nibbles.
            let path = vec![3, 4, 5, 6, 7, 8, 9];
            let mut moved: Vec<(B256, Account)> = a
                .iter()
                .map(|(k, x)| {
                    let mut k = *k;
                    k.0[..3].copy_from_slice(&[0x34, 0x56, 0x78]);
                    k.0[3] = 0x90 | (k.0[3] & 0x0f);
                    (k, x.clone())
                })
                .collect();
            moved.sort_by_key(|e| e.0);
            moved.dedup_by_key(|e| e.0);
            for (path, l) in [(vec![], a.clone()), (path, moved)] {
                let rec = SliceNode {
                    path: path.clone(),
                    body: SliceNodeBody::Leaves(l.clone()),
                };
                assert_eq!(rec.encode().unwrap().len(), leaves_size(2 + path.len(), &l));
            }
        }
    }

    #[test]
    fn identifiers_are_the_spec_strings() {
        let h = B256::repeat_byte(0xab);
        let hx = format!("0x{}", "ab".repeat(32));
        assert_eq!(
            id::version(1, &h),
            keccak256(format!("eth:1:state1:version:{hx}"))
        );
        assert_eq!(
            id::crown(1, &h, 2),
            keccak256(format!("eth:1:state1:crown:{hx}:2"))
        );
        assert_eq!(id::ready(1, 77), keccak256(b"eth:1:state1:ready:77"));
        assert_eq!(
            id::slice(1, 3, &h, 6, 12),
            keccak256(format!("eth:1:state1:slice:3:{hx}:6:12"))
        );
        assert_eq!(
            id::slice_part(1, 3, &h, 6, 12, 2),
            keccak256(format!("eth:1:state1:slice:3:{hx}:6:12:part:2"))
        );
        assert_eq!(
            id::slice_part(1, 3, &h, 6, 12, 0),
            id::slice(1, 3, &h, 6, 12)
        );
        assert_eq!(
            id::slice_node(1, 3, &h, 12, &[0, 10, 15]).unwrap(),
            keccak256(format!("eth:1:state1:slice:3:{hx}:0:12:0af"))
        );
        assert!(id::slice_node(1, 3, &h, 12, &[16]).is_err());
    }

    #[test]
    fn a_ready_record_reads_back() {
        let r = Ready {
            block: 26_573_600,
            block_hash: B256::repeat_byte(1),
            state_root: B256::repeat_byte(2),
        };
        let rec = r.encode().unwrap();
        assert_eq!(rec[4], KIND_READY);
        assert_eq!(Ready::decode(&rec).unwrap(), r);
        assert!(Ready::decode(&rec[..rec.len() - 1]).is_err());
        let mut long = rec.clone();
        long.push(0);
        assert!(Ready::decode(&long).is_err());
        assert!(Version::decode(&rec).is_err());
    }

    #[test]
    fn a_cover_at_the_end_of_u64_is_refused_without_overflow() {
        // Encode by hand: `encode` checks the same rules.
        let raw = |s: u64, cover: &[(u8, u64)]| {
            let mut buf = header(KIND_VERSION);
            buf.extend(s.to_be_bytes());
            let (b, c, p) = Cut::Mainnet.depths();
            buf.extend([18, b, c, p]);
            buf.push(cover.len() as u8);
            for (level, last) in cover {
                buf.push(*level);
                buf.extend(last.to_be_bytes());
                buf.extend([0u8; 32]);
                for m in [1u32, 1, 1, 1, 1] {
                    buf.extend(m.to_be_bytes());
                }
            }
            buf
        };
        // The layout `raw` writes is the one `encode` writes.
        let ok = raw(100, &[(0, 101)]);
        assert_eq!(Version::decode(&ok).unwrap().encode().unwrap(), ok);
        // The last block there is.
        let v = Version::decode(&raw(u64::MAX - 1, &[(0, u64::MAX)])).unwrap();
        assert_eq!(v.cover[0].first(), u64::MAX);
        for bad in [
            raw(u64::MAX, &[(0, 1)]),
            raw(u64::MAX, &[(0, u64::MAX)]),
            raw(100, &[(0, u64::MAX), (0, 101)]),
            // A slice ending below its own length (the subtraction's guard).
            raw(0, &[(3, 4)]),
        ] {
            assert!(Version::decode(&bad).is_err());
        }
    }
}
