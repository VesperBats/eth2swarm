//! state1's storage and code records (docs/state1-storage.md, *Records*, kinds 38 to 45),
//! encoded and decoded: the base's companion of an account bucket (38), a large contract's
//! storage path, bucket and node records (39 to 41), the code record (42), the version
//! record with storage (43), and the slices' storage chunks and records below their cut
//! (44, 45). Each encoder decodes what it wrote, so the publisher writes nothing its readers
//! refuse.

use super::records::{Cut, MAX_RECORD, end, finish, put_bytes, reader};
use super::trie::nibbles;
use super::versions::{
    HashGroup, KIND_SLICE_MORE, MAX_PARTS, chunk_of, chunk_split_in, hash_group_bytes,
};
use crate::format::{Reader, header};
use alloy_primitives::{B256, U256, keccak256};
use anyhow::{Result, bail, ensure};

// The version record of kind 43 is the version codec's: it lives in `versions.rs`.
pub use super::versions::{
    KIND_CODES_VERSION, KIND_STORAGE_VERSION, MAX_STORAGE_COVER, StorageVersion,
    decode_any_version, section7_bits,
};

pub const KIND_COMPANION: u8 = 38;
pub const KIND_STORAGE_PATH: u8 = 39;
pub const KIND_STORAGE_BUCKET: u8 = 40;
pub const KIND_STORAGE_NODE: u8 = 41;
pub const KIND_CODE: u8 = 42;
/// `StorageSliceRecord`: a chunk of a slice's section 7 or of a contract's own section.
pub const KIND_STORAGE_SLICE: u8 = 44;
/// `StorageSliceNodeRecord`: below the cut of a contract's section-0 chunk in a slice.
pub const KIND_STORAGE_SLICE_NODE: u8 = 45;

/// The most bucket bits a large contract's trie is cut at.
pub const MAX_BUCKET_BITS: u8 = 28;
/// Checks bucket bits `b`: at most [`MAX_BUCKET_BITS`], and never `4D - 3` (one more than a
/// multiple of 4), whose eight top nodes could not fit one record.
pub fn check_bucket_bits(b: u8) -> Result<()> {
    ensure!(
        b <= MAX_BUCKET_BITS && b % 4 != 1,
        "state1: a storage trie cut at {b} bits"
    );
    Ok(())
}

/// The longest code a code record holds inline.
pub const MAX_INLINE_CODE: usize = 4088;
/// The longest code (EIP-170).
pub const MAX_CODE: usize = 24_576;

/// The identifiers of the storage and code records.
pub mod id {
    use super::*;

    fn named(s: String) -> B256 {
        keccak256(s.as_bytes())
    }

    fn hex_path(path: &[u8]) -> Result<String> {
        path.iter()
            .map(|n| {
                char::from_digit(*n as u32, 16)
                    .ok_or_else(|| anyhow::anyhow!("state1: a path that is not nibbles"))
            })
            .collect()
    }

    /// The companion of the account bucket `bucket` (its 23-bit prefix; 0 in the flat cut).
    pub fn companion(chain: u64, s: u64, bucket: u32) -> B256 {
        named(format!("eth:{chain}:state1:{s}:storage:companion:{bucket}"))
    }

    /// The companion below a split one, at account-key nibble path `path`.
    pub fn companion_at(chain: u64, s: u64, bucket: u32, path: &[u8]) -> Result<B256> {
        ensure!(
            (1..=64).contains(&path.len()),
            "state1: companion path of {}",
            path.len()
        );
        Ok(named(format!(
            "eth:{chain}:state1:{s}:storage:companion:{bucket}:{}",
            hex_path(path)?
        )))
    }

    /// The storage path record of contract `account` (its account key) for the
    /// `(D - 1)`-nibble prefix `prefix`.
    pub fn path(chain: u64, s: u64, account: &B256, prefix: u32) -> B256 {
        named(format!(
            "eth:{chain}:state1:{s}:storage:{account:#x}:path:{prefix}"
        ))
    }

    /// The storage bucket record of contract `account` for the `b`-bit prefix `prefix`.
    pub fn bucket(chain: u64, s: u64, account: &B256, prefix: u32) -> B256 {
        named(format!(
            "eth:{chain}:state1:{s}:storage:{account:#x}:bucket:{prefix}"
        ))
    }

    /// The storage node record of contract `account` at slot-key nibble path `path`.
    pub fn node(chain: u64, s: u64, account: &B256, path: &[u8]) -> Result<B256> {
        ensure!(
            (1..=64).contains(&path.len()),
            "state1: storage node path of {}",
            path.len()
        );
        Ok(named(format!(
            "eth:{chain}:state1:{s}:storage:{account:#x}:node:{}",
            hex_path(path)?
        )))
    }

    /// The code record of the code whose hash is `code_hash`: the same in every base.
    pub fn code(chain: u64, code_hash: &B256) -> B256 {
        named(format!("eth:{chain}:state1:code:{code_hash:#x}"))
    }

    /// Chunk `i` of section 7 of the level-`k` slice whose last block has hash `h`.
    pub fn section7(chain: u64, k: u8, h: &B256, i: u32) -> B256 {
        named(format!("eth:{chain}:state1:slice:{k}:{h:#x}:7:{i}"))
    }

    /// Part `p` of section 7's chunk `i` (docs/state1-storage.md, *Chunk parts*): part 0 is
    /// the chunk's own identifier.
    pub fn section7_part(chain: u64, k: u8, h: &B256, i: u32, p: u32) -> B256 {
        match p {
            0 => section7(chain, k, h, i),
            _ => named(format!(
                "eth:{chain}:state1:slice:{k}:{h:#x}:7:{i}:part:{p}"
            )),
        }
    }

    /// Below the cut of a section-7 group of chunk `i`, at account-key nibble path `path`.
    pub fn section7_at(chain: u64, k: u8, h: &B256, i: u32, path: &[u8]) -> Result<B256> {
        ensure!(
            (1..=64).contains(&path.len()),
            "state1: section-7 path of {}",
            path.len()
        );
        Ok(named(format!(
            "eth:{chain}:state1:slice:{k}:{h:#x}:7:{i}:{}",
            hex_path(path)?
        )))
    }

    /// Chunk `i` of section `t` (0 to `D`) of contract `account`'s own sections in the
    /// level-`k` slice whose last block has hash `h`.
    pub fn contract_section(chain: u64, k: u8, h: &B256, account: &B256, t: u8, i: u32) -> B256 {
        named(format!(
            "eth:{chain}:state1:slice:{k}:{h:#x}:storage:{account:#x}:{t}:{i}"
        ))
    }

    /// Part `p` of a contract section's chunk `i`: part 0 is the chunk's own identifier.
    pub fn contract_section_part(
        chain: u64,
        k: u8,
        h: &B256,
        account: &B256,
        t: u8,
        i: u32,
        p: u32,
    ) -> B256 {
        match p {
            0 => contract_section(chain, k, h, account, t, i),
            _ => named(format!(
                "eth:{chain}:state1:slice:{k}:{h:#x}:storage:{account:#x}:{t}:{i}:part:{p}"
            )),
        }
    }

    /// Below the cut of contract `account`'s section-0 chunk `i`, at slot-key nibble path
    /// `path`.
    pub fn contract_node(
        chain: u64,
        k: u8,
        h: &B256,
        account: &B256,
        i: u32,
        path: &[u8],
    ) -> Result<B256> {
        ensure!(
            (1..=64).contains(&path.len()),
            "state1: storage node path of {}",
            path.len()
        );
        Ok(named(format!(
            "eth:{chain}:state1:slice:{k}:{h:#x}:storage:{account:#x}:0:{i}:{}",
            hex_path(path)?
        )))
    }
}

fn bytes<'a>(r: &mut Reader<'a>) -> Result<&'a [u8]> {
    let len = r.u16()? as usize;
    r.take(len)
}

/// A slot under its key (`keccak256(slot)`), with its value, never zero.
pub type Slot = (B256, U256);

/// The bytes a kind-44 chunk holds for its groups: a record less the header and the part
/// byte. Section 0's `m` search for storage sections divides by this.
pub const STORAGE_CHUNK_ROOM: usize = MAX_RECORD - crate::format::HEADER_LEN - 1;

/// The most bytes of slot entries a bucket holds in a list (form 0). A complete bucket
/// group in a kind-44 chunk takes 7 bytes before its entries (prefix, form, count), so
/// `STORAGE_CHUNK_ROOM - 7`; the base's form-0 record is one byte smaller around the same
/// entries and is held to the same limit, so "fits one record" is one rule for the base
/// and every slice.
pub const MAX_BUCKET_ENTRIES: usize = STORAGE_CHUNK_ROOM - 7;

/// The bytes these slots take as entries: a key, a length byte and the value's bytes each.
pub fn slot_entries_len(slots: &[Slot]) -> usize {
    slots.iter().map(|(_, v)| 33 + v.byte_len().max(1)).sum()
}

/// Whether a bucket of these slots is written as a list (form 0), in the base and in every
/// slice; otherwise it is split into nodes below the cut.
pub fn storage_bucket_fits(slots: &[Slot]) -> bool {
    slot_entries_len(slots) <= MAX_BUCKET_ENTRIES
}

/// Writes a count, then each slot as its key, a u8 length and its value big-endian with no
/// leading zero.
fn put_slots(buf: &mut Vec<u8>, slots: &[Slot]) -> Result<()> {
    buf.extend(u16::try_from(slots.len())?.to_be_bytes());
    for (k, v) in slots {
        ensure!(!v.is_zero(), "state1: slot {k} holding zero");
        let be = v.to_be_bytes::<32>();
        let first = be.iter().position(|b| *b != 0).unwrap_or(32);
        buf.extend(k.as_slice());
        buf.push((32 - first) as u8);
        buf.extend(&be[first..]);
    }
    Ok(())
}

/// Reads the slots [`put_slots`] writes, refusing a zero, a leading zero, a value over 32
/// bytes, keys out of order or outside `starts`.
fn slots(r: &mut Reader, starts: impl Fn(&B256) -> bool) -> Result<Vec<Slot>> {
    let count = r.u16()? as usize;
    let mut out: Vec<Slot> = Vec::with_capacity(count.min(r.0.len() / 34));
    for _ in 0..count {
        let key = r.hash()?;
        let len = r.u8()? as usize;
        ensure!((1..=32).contains(&len), "state1: slot value of {len} bytes");
        let be = r.take(len)?;
        ensure!(be[0] != 0, "state1: slot value with a leading zero");
        ensure!(starts(&key), "state1: slot key {key} outside its record");
        if let Some((last, _)) = out.last() {
            ensure!(*last < key, "state1: slot keys out of order");
        }
        out.push((key, U256::from_be_slice(be)));
    }
    Ok(out)
}

/// Where a companion record, a section-7 group or a record below a section-7 group's cut
/// sits: at the account bucket `prefix` (23 bits; 0 in the flat cut), or below it at an
/// account-key nibble path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    /// The bucket's own record or group. Split, its children are its two 6-nibble paths in
    /// the mainnet cut (mask bits 0 and 1, sixth nibbles 2t and 2t + 1), the 16 first
    /// nibbles in the flat cut.
    Bucket { cut: Cut, prefix: u32 },
    /// Below the bucket, at `path`: at least 6 nibbles inside the bucket in the mainnet cut,
    /// at least 1 in the flat cut. Split, its children are at one nibble more.
    Below {
        cut: Cut,
        prefix: u32,
        path: &'a [u8],
    },
}

impl Place<'_> {
    fn check(&self) -> Result<()> {
        let (cut, prefix) = match *self {
            Place::Bucket { cut, prefix } | Place::Below { cut, prefix, .. } => (cut, prefix),
        };
        match cut {
            Cut::Mainnet => ensure!(prefix < 1 << 23, "state1: bucket prefix {prefix}"),
            Cut::Flat => ensure!(prefix == 0, "state1: flat bucket prefix {prefix}"),
        }
        if let Place::Below { path, .. } = *self {
            ensure!(
                path.len() <= 64 && path.iter().all(|n| *n < 16),
                "state1: an account path of {} nibbles",
                path.len()
            );
            match cut {
                Cut::Mainnet => {
                    ensure!(path.len() >= 6, "state1: a path above its bucket");
                    let six = path[..6].iter().fold(0u32, |a, n| (a << 4) | *n as u32);
                    ensure!(six >> 1 == prefix, "state1: a path outside its bucket");
                }
                Cut::Flat => ensure!(!path.is_empty(), "state1: a path above its bucket"),
            }
        }
        Ok(())
    }

    /// Whether the account key `a` belongs here.
    fn holds(&self, a: &B256) -> bool {
        match *self {
            Place::Bucket { cut: Cut::Flat, .. } => true,
            Place::Bucket { prefix, .. } => super::records::in_bucket(a, prefix),
            Place::Below { path, .. } => nibbles(a).starts_with(path),
        }
    }

    /// Checks a split's mask: some child, and only children that exist.
    fn check_mask(&self, mask: u16) -> Result<()> {
        ensure!(mask != 0, "state1: a split with no child");
        match *self {
            Place::Bucket {
                cut: Cut::Mainnet, ..
            } => ensure!(
                mask < 4,
                "state1: a split bucket record with mask {mask:#x}"
            ),
            Place::Below { path, .. } => {
                ensure!(path.len() < 64, "state1: a split past the key")
            }
            Place::Bucket { .. } => {}
        }
        Ok(())
    }
}

/// One contract in a companion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contract {
    /// Form 0: every slot, sorted by key.
    Small(Vec<Slot>),
    /// Form 1: its trie is cut at these bucket bits, in its own records.
    Large(u8),
}

/// What a companion record holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Companion {
    /// Form 0: every contract with storage below the record's prefix or path, sorted by
    /// account key.
    List(Vec<(B256, Contract)>),
    /// Form 1: split; bit `i` of the mask says child `i` has a companion record.
    Split(u16),
}

impl Companion {
    /// Encodes the companion at `place`, and decodes it back.
    pub fn encode(&self, place: Place) -> Result<Vec<u8>> {
        let mut buf = header(KIND_COMPANION);
        match self {
            Self::List(contracts) => {
                buf.push(0);
                buf.extend(u16::try_from(contracts.len())?.to_be_bytes());
                for (a, c) in contracts {
                    buf.extend(a.as_slice());
                    match c {
                        Contract::Small(s) => {
                            buf.push(0);
                            put_slots(&mut buf, s)?;
                        }
                        Contract::Large(b) => {
                            buf.extend([1, *b]);
                        }
                    }
                }
            }
            Self::Split(mask) => {
                buf.push(1);
                buf.extend(mask.to_be_bytes());
            }
        }
        let rec = finish(buf)?;
        Self::decode(&rec, place)?;
        Ok(rec)
    }

    /// Decodes the companion record at `place`: every account key below it, a split's
    /// children only where they can be. A small contract needs at least one slot (a contract
    /// with no storage is not listed), a large one cut as [`check_bucket_bits`] allows.
    pub fn decode(buf: &[u8], place: Place) -> Result<Self> {
        place.check()?;
        let starts = |a: &B256| place.holds(a);
        let mut r = reader(buf, KIND_COMPANION)?;
        let c = match r.u8()? {
            0 => {
                let count = r.u16()? as usize;
                let mut out: Vec<(B256, Contract)> = Vec::with_capacity(count.min(r.0.len() / 34));
                for _ in 0..count {
                    let a = r.hash()?;
                    ensure!(starts(&a), "state1: contract {a} outside its companion");
                    if let Some((last, _)) = out.last() {
                        ensure!(*last < a, "state1: companion contracts out of order");
                    }
                    let c = match r.u8()? {
                        0 => {
                            let s = slots(&mut r, |_| true)?;
                            ensure!(!s.is_empty(), "state1: small contract {a} with no slot");
                            Contract::Small(s)
                        }
                        1 => {
                            let b = r.u8()?;
                            check_bucket_bits(b)?;
                            Contract::Large(b)
                        }
                        f => bail!("state1: companion contract form {f}"),
                    };
                    out.push((a, c));
                }
                Self::List(out)
            }
            1 => {
                let mask = r.u16()?;
                place.check_mask(mask)?;
                Self::Split(mask)
            }
            f => bail!("state1: companion form {f}"),
        };
        end(&r)?;
        Ok(c)
    }
}

/// `D`, the depth of a storage bucket's top nodes: `⌈b / 4⌉`.
pub fn top_depth(b: u8) -> usize {
    (b as usize).div_ceil(4)
}

/// Whether slot key `k` lies in the `b`-bit storage bucket `prefix`: one prefix rule,
/// [`key_prefix`]'s, and false for any `b` it refuses.
fn in_bucket(k: &B256, b: u8, prefix: u32) -> bool {
    key_prefix(k, b.into()).is_ok_and(|p| p == prefix)
}

/// The first `bits` bits of `key` (at most 32), as a number.
pub fn key_prefix(key: &B256, bits: u32) -> Result<u32> {
    ensure!(bits <= 32, "state1: a prefix of {bits} bits");
    if bits == 0 {
        return Ok(0);
    }
    Ok(u32::from_be_bytes(key[..4].try_into()?) >> (32 - bits))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePath {
    /// The slot key's first `4(D - 1)` bits.
    pub prefix: u32,
    /// The child references of the branch nodes at depths 0 to `D - 1` on the path, zero
    /// for an empty slot.
    pub groups: Vec<[B256; 16]>,
}

impl StoragePath {
    /// Encodes the path record of a contract cut at `b` bits, and decodes it back with that
    /// cut's top depth: a cut at `b` = 0 has no path record.
    pub fn encode(&self, b: u8) -> Result<Vec<u8>> {
        check_bucket_bits(b)?;
        ensure!(b > 0, "state1: a storage path record for a cut at 0 bits");
        let mut buf = header(KIND_STORAGE_PATH);
        buf.extend(self.prefix.to_be_bytes());
        for h in self.groups.iter().flatten() {
            buf.extend(h.as_slice());
        }
        let rec = finish(buf)?;
        Self::decode(&rec, top_depth(b))?;
        Ok(rec)
    }

    /// Decodes the path record of a trie cut with top depth `d` (1 to 7).
    pub fn decode(buf: &[u8], d: usize) -> Result<Self> {
        ensure!((1..=7).contains(&d), "state1: storage path of depth {d}");
        let mut r = reader(buf, KIND_STORAGE_PATH)?;
        let prefix = r.u32()?;
        ensure!(
            (prefix as u64) < 1u64 << (4 * (d - 1)),
            "state1: storage path prefix {prefix} at depth {d}"
        );
        let mut groups = vec![[B256::ZERO; 16]; d];
        for h in groups.iter_mut().flatten() {
            *h = r.hash()?;
        }
        end(&r)?;
        Ok(Self { prefix, groups })
    }
}

/// What a storage bucket or node record holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SBody {
    /// Form 0: every slot below the record's prefix or path, sorted by key.
    Slots(Vec<Slot>),
    /// Form 1: the RLP of the node or nodes at the record's top; empty for an empty slot.
    Nodes(Vec<Vec<u8>>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageBucket {
    /// The slot key's first `b` bits.
    pub prefix: u32,
    pub body: SBody,
}

impl StorageBucket {
    pub fn encode(&self, b: u8) -> Result<Vec<u8>> {
        let mut buf = header(KIND_STORAGE_BUCKET);
        buf.extend(self.prefix.to_be_bytes());
        match &self.body {
            SBody::Slots(s) => {
                ensure!(
                    storage_bucket_fits(s),
                    "state1: a storage bucket of {} bytes of slots, over {MAX_BUCKET_ENTRIES}",
                    slot_entries_len(s)
                );
                buf.push(0);
                put_slots(&mut buf, s)?;
            }
            SBody::Nodes(n) => {
                buf.push(1);
                for node in n {
                    put_bytes(&mut buf, node)?;
                }
            }
        }
        let rec = finish(buf)?;
        Self::decode(&rec, b)?;
        Ok(rec)
    }

    /// Decodes a bucket record of a trie cut at `b` bits: form 1 holds `2^(4D - b)` nodes.
    pub fn decode(buf: &[u8], b: u8) -> Result<Self> {
        check_bucket_bits(b)?;
        let mut r = reader(buf, KIND_STORAGE_BUCKET)?;
        let prefix = r.u32()?;
        ensure!(
            (prefix as u64) < 1u64 << b,
            "state1: storage bucket prefix {prefix} at {b} bits"
        );
        let body = match r.u8()? {
            0 => {
                let sl = slots(&mut r, |k| in_bucket(k, b, prefix))?;
                ensure!(
                    storage_bucket_fits(&sl),
                    "state1: a storage bucket of {} bytes of slots, over {MAX_BUCKET_ENTRIES}",
                    slot_entries_len(&sl)
                );
                SBody::Slots(sl)
            }
            1 => {
                let tops = 1usize << (4 * top_depth(b) - b as usize);
                let nodes: Vec<Vec<u8>> = (0..tops)
                    .map(|_| bytes(&mut r).map(<[u8]>::to_vec))
                    .collect::<Result<_>>()?;
                // An empty bucket is form 0 with no slot: one bucket, one encoding.
                ensure!(
                    nodes.iter().any(|n| !n.is_empty()),
                    "state1: a split storage bucket with no node"
                );
                SBody::Nodes(nodes)
            }
            f => bail!("state1: storage bucket form {f}"),
        };
        end(&r)?;
        Ok(Self { prefix, body })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageNode {
    /// The slot-key nibble path, 1 to 64 nibbles.
    pub path: Vec<u8>,
    /// Slots, or exactly one node.
    pub body: SBody,
}

impl StorageNode {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut buf = header(KIND_STORAGE_NODE);
        put_bytes(&mut buf, &self.path)?;
        match &self.body {
            SBody::Slots(s) => {
                buf.push(0);
                put_slots(&mut buf, s)?;
            }
            SBody::Nodes(n) => {
                ensure!(
                    n.len() == 1 && !n[0].is_empty(),
                    "state1: a storage node record holds one node"
                );
                buf.push(1);
                put_bytes(&mut buf, &n[0])?;
            }
        }
        let rec = finish(buf)?;
        Self::decode(&rec)?;
        Ok(rec)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_STORAGE_NODE)?;
        let path = bytes(&mut r)?.to_vec();
        ensure!(
            (1..=64).contains(&path.len()) && path.iter().all(|n| *n < 16),
            "state1: storage node path of {} nibbles",
            path.len()
        );
        let body = match r.u8()? {
            0 => {
                let s = slots(&mut r, |k| nibbles(k).starts_with(&path))?;
                ensure!(!s.is_empty(), "state1: storage node record with no slot");
                SBody::Slots(s)
            }
            1 => {
                let node = bytes(&mut r)?.to_vec();
                ensure!(!node.is_empty(), "state1: storage node record with no node");
                SBody::Nodes(vec![node])
            }
            f => bail!("state1: storage node form {f}"),
        };
        end(&r)?;
        Ok(Self { path, body })
    }
}

/// The bytes of a code data chunk: every chunk of a long code but its last is full.
pub const CODE_CHUNK: usize = 4096;

/// A code record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeRec {
    /// Form 0: the code, 1 to [`MAX_INLINE_CODE`] bytes.
    Inline(Vec<u8>),
    /// Form 1: code longer than [`MAX_INLINE_CODE`] and at most [`MAX_CODE`] bytes, in
    /// content-addressed chunks of [`CODE_CHUNK`] bytes but the last, named by their
    /// addresses: `⌈length / 4096⌉` of them, 1 to 6.
    Chunks { length: u32, chunks: Vec<B256> },
}

/// The number of data chunks of code of `length` bytes.
pub fn code_chunks(length: usize) -> usize {
    length.div_ceil(CODE_CHUNK)
}

impl CodeRec {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut buf = header(KIND_CODE);
        match self {
            Self::Inline(code) => {
                buf.push(0);
                put_bytes(&mut buf, code)?;
            }
            Self::Chunks { length, chunks } => {
                buf.push(1);
                buf.extend(length.to_be_bytes());
                for c in chunks {
                    buf.extend(c.as_slice());
                }
            }
        }
        let rec = finish(buf)?;
        Self::decode(&rec)?;
        Ok(rec)
    }

    /// Decodes a code record, refusing what has another form: empty code (an account with
    /// none has the empty code hash and no record), inline code over [`MAX_INLINE_CODE`],
    /// chunked code that would fit inline or passes [`MAX_CODE`], and a chunk count other
    /// than the length's.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_CODE)?;
        let c = match r.u8()? {
            0 => {
                let code = bytes(&mut r)?;
                ensure!(
                    (1..=MAX_INLINE_CODE).contains(&code.len()),
                    "state1: inline code of {} bytes",
                    code.len()
                );
                Self::Inline(code.to_vec())
            }
            1 => {
                let length = r.u32()?;
                ensure!(
                    (MAX_INLINE_CODE + 1..=MAX_CODE).contains(&(length as usize)),
                    "state1: chunked code of {length} bytes"
                );
                let chunks = (0..code_chunks(length as usize))
                    .map(|_| r.hash())
                    .collect::<Result<_>>()?;
                Self::Chunks { length, chunks }
            }
            f => bail!("state1: code form {f}"),
        };
        end(&r)?;
        Ok(c)
    }
}

const _: () = assert!(MAX_INLINE_CODE + 8 == MAX_RECORD);

/// A slot change in a slice: the slot's key and its new value, zero for a slot set to zero
/// (written as an empty value).
pub type SlotChange = (B256, U256);

fn put_changes(buf: &mut Vec<u8>, changes: &[SlotChange], may_be_empty: bool) -> Result<()> {
    ensure!(
        may_be_empty || !changes.is_empty(),
        "state1: an empty slot diff"
    );
    for w in changes.windows(2) {
        ensure!(w[0].0 < w[1].0, "state1: slot keys out of order");
    }
    buf.extend(u16::try_from(changes.len())?.to_be_bytes());
    for (k, v) in changes {
        let be = v.to_be_bytes::<32>();
        let first = be.iter().position(|b| *b != 0).unwrap_or(32);
        buf.extend(k.as_slice());
        buf.push((32 - first) as u8);
        buf.extend(&be[first..]);
    }
    Ok(())
}

fn changes(
    r: &mut Reader,
    starts: impl Fn(&B256) -> bool,
    may_be_empty: bool,
) -> Result<Vec<SlotChange>> {
    let count = r.u16()? as usize;
    ensure!(may_be_empty || count > 0, "state1: an empty slot diff");
    let mut out: Vec<SlotChange> = Vec::with_capacity(count.min(r.0.len() / 33));
    for _ in 0..count {
        let key = r.hash()?;
        let len = r.u8()? as usize;
        ensure!(len <= 32, "state1: slot value of {len} bytes");
        let be = r.take(len)?;
        ensure!(
            be.first() != Some(&0),
            "state1: slot value with a leading zero"
        );
        ensure!(starts(&key), "state1: slot key {key} outside its group");
        if let Some((last, _)) = out.last() {
            ensure!(*last < key, "state1: slot keys out of order");
        }
        out.push((key, U256::from_be_slice(be)));
    }
    Ok(out)
}

/// The most bytes a form-4 entry's changes take, after its `b`.
pub const MAX_INLINE_CHANGES: usize = 2048;

/// Changed children of one node above a large contract's cut, in a form-4 entry: the
/// parent's depth (0 to `D - 1`), its position (its first `4 · depth` key bits), and each
/// changed child's nibble and reference (zero for a child that is now empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildChange {
    pub depth: u8,
    pub position: u32,
    pub children: Vec<(u8, B256)>,
}

/// What a slice's section 7 holds for one contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractChange {
    /// Form 0: the slots that changed, a zero for one set to zero; small at the slice's first
    /// block and at its last.
    SmallDiff(Vec<SlotChange>),
    /// Form 1: large, cut at `b` bits, with the chunk count of each of its own sections 0
    /// to `D`; `complete` in the slice of a re-cut, whose sections then hold the whole trie.
    Large { b: u8, complete: bool, m: Vec<u32> },
    /// Form 2: every slot at the slice's last block. With no slot, the contract lost all its
    /// storage while the account lives on: a large contract re-cut to small writes this; a
    /// small one may also write form 0 deleting each slot, and which of the two the writer
    /// picks is the spec's form-0-or-2 rule, not this codec's.
    SmallComplete(Vec<Slot>),
    /// Form 3: the account was removed, and its storage with it.
    Gone,
    /// Form 4: large, cut at `b` bits, its changes inline: the changed slots (a zero for one
    /// set to zero) and the changed children above the cut, at most
    /// [`MAX_INLINE_CHANGES`] bytes together.
    LargeInline {
        b: u8,
        slots: Vec<SlotChange>,
        children: Vec<ChildChange>,
    },
}

/// What a section-7 group, or a record below a split one, holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Section7Body {
    /// One entry per contract that changed, sorted by account key: form 0 of a group, part 2
    /// of a record below one.
    List(Vec<(B256, ContractChange)>),
    /// Split along the account key's nibbles, as a companion is: form 1 of a group, part 3 of
    /// a record below one. Bit `i` of the mask says child `i` has a record
    /// (`id::section7_at`).
    Split(u16),
}

/// A group of section 7: the storage changes of the contracts below one account bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section7Group {
    pub prefix: u32,
    pub body: Section7Body,
}

fn put_inline(
    buf: &mut Vec<u8>,
    b: u8,
    slots: &[SlotChange],
    children: &[ChildChange],
) -> Result<()> {
    let start = buf.len();
    put_changes(buf, slots, true)?;
    buf.extend(u16::try_from(children.len())?.to_be_bytes());
    for c in children {
        // The decoder reads the references in nibble order: so must they be written.
        for w in c.children.windows(2) {
            ensure!(
                w[0].0 < w[1].0,
                "state1: child nibbles not strictly ascending in a changed-children entry"
            );
        }
        let mut mask = 0u16;
        for (n, _) in &c.children {
            ensure!(*n < 16, "state1: child nibble {n}");
            mask |= 1 << n;
        }
        buf.push(c.depth);
        buf.extend(c.position.to_be_bytes());
        buf.extend(mask.to_be_bytes());
        for (_, h) in &c.children {
            buf.extend(h.as_slice());
        }
    }
    ensure!(
        buf.len() - start <= MAX_INLINE_CHANGES,
        "state1: {} bytes of inline changes for a contract cut at {b} bits",
        buf.len() - start
    );
    Ok(())
}

fn inline(r: &mut Reader, b: u8) -> Result<ContractChange> {
    let before = r.0.len();
    let slots = changes(r, |_| true, true)?;
    let count = r.u16()? as usize;
    let d = top_depth(b);
    let mut children: Vec<ChildChange> = Vec::with_capacity(count.min(r.0.len() / 39));
    for _ in 0..count {
        let depth = r.u8()?;
        let position = r.u32()?;
        let mask = r.u16()?;
        ensure!(
            (depth as usize) < d,
            "state1: changed children at depth {depth} above a cut at {b} bits"
        );
        ensure!(
            (position as u64) < 1u64 << (4 * depth as u32),
            "state1: position {position} at depth {depth}"
        );
        ensure!(mask != 0, "state1: an empty child change");
        ensure!(
            children
                .last()
                .is_none_or(|l| (l.depth, l.position) < (depth, position)),
            "state1: changed children out of order"
        );
        let mut kids = Vec::new();
        for n in 0..16u8 {
            if mask & (1 << n) != 0 {
                kids.push((n, r.hash()?));
            }
        }
        children.push(ChildChange {
            depth,
            position,
            children: kids,
        });
    }
    ensure!(
        !slots.is_empty() || !children.is_empty(),
        "state1: a form-4 entry with no change"
    );
    ensure!(
        before - r.0.len() <= MAX_INLINE_CHANGES,
        "state1: {} bytes of inline changes",
        before - r.0.len()
    );
    Ok(ContractChange::LargeInline { b, slots, children })
}

/// The bytes a form-4 entry's changes take, which [`MAX_INLINE_CHANGES`] limits.
pub fn inline_changes_len(slots: &[SlotChange], children: &[ChildChange]) -> usize {
    4 + changes_len(slots)
        + children
            .iter()
            .map(|c| 7 + 32 * c.children.len())
            .sum::<usize>()
}

/// The bytes these slot changes take as entries: a key, a length byte and the value's bytes
/// (none for a zero) each.
pub fn changes_len(changes: &[SlotChange]) -> usize {
    changes.iter().map(|(_, v)| 33 + v.byte_len()).sum()
}

fn put_contracts(buf: &mut Vec<u8>, contracts: &[(B256, ContractChange)]) -> Result<()> {
    ensure!(!contracts.is_empty(), "state1: an empty section-7 list");
    buf.extend(u16::try_from(contracts.len())?.to_be_bytes());
    for (a, c) in contracts {
        buf.extend(a.as_slice());
        match c {
            ContractChange::SmallDiff(ch) => {
                buf.push(0);
                put_changes(buf, ch, false)?;
            }
            ContractChange::Large { b, complete, m } => {
                ensure!(
                    m.len() == top_depth(*b) + 1,
                    "state1: {} section counts for a cut at {b} bits",
                    m.len()
                );
                buf.extend([1, *b, *complete as u8]);
                for x in m {
                    buf.extend(x.to_be_bytes());
                }
            }
            ContractChange::SmallComplete(sl) => {
                buf.push(2);
                put_slots(buf, sl)?;
            }
            ContractChange::Gone => buf.push(3),
            ContractChange::LargeInline { b, slots, children } => {
                buf.extend([4, *b]);
                put_inline(buf, *b, slots, children)?;
            }
        }
    }
    Ok(())
}

fn contracts(r: &mut Reader, place: Place) -> Result<Vec<(B256, ContractChange)>> {
    let count = r.u16()? as usize;
    ensure!(count > 0, "state1: an empty section-7 list");
    let mut out: Vec<(B256, ContractChange)> = Vec::with_capacity(count.min(r.0.len() / 33));
    for _ in 0..count {
        let a = r.hash()?;
        ensure!(
            place.holds(&a),
            "state1: contract {a} outside its section-7 group"
        );
        if let Some((last, _)) = out.last() {
            ensure!(*last < a, "state1: section-7 contracts out of order");
        }
        let c = match r.u8()? {
            0 => ContractChange::SmallDiff(changes(r, |_| true, false)?),
            1 => {
                let b = r.u8()?;
                check_bucket_bits(b)?;
                let complete = match r.u8()? {
                    0 => false,
                    1 => true,
                    f => bail!("state1: contract {a}'s complete flag {f}"),
                };
                let mut m = Vec::with_capacity(top_depth(b) + 1);
                for t in 0..=top_depth(b) {
                    let x = r.u32()?;
                    let bits = contract_group_bits(b, t as u8)?;
                    ensure!(
                        x >= 1 && x as u64 <= 1u64 << bits,
                        "state1: contract {a}'s section {t} in {x} chunks"
                    );
                    m.push(x);
                }
                ContractChange::Large { b, complete, m }
            }
            2 => {
                // No slot: a contract that lost all its storage in the slice (a large one
                // re-cut to small, or a small one written complete). The companion never
                // lists such a contract, but a slice must say it is now empty.
                ContractChange::SmallComplete(slots(r, |_| true)?)
            }
            3 => ContractChange::Gone,
            4 => {
                let b = r.u8()?;
                check_bucket_bits(b)?;
                inline(r, b)?
            }
            f => bail!("state1: section-7 contract form {f}"),
        };
        out.push((a, c));
    }
    Ok(out)
}

/// A section-7 group's body in a chunk: form 0 a list, form 1 a split.
fn put_section7_body(buf: &mut Vec<u8>, body: &Section7Body) -> Result<()> {
    match body {
        Section7Body::List(c) => {
            buf.push(0);
            put_contracts(buf, c)?;
        }
        Section7Body::Split(mask) => {
            buf.push(1);
            buf.extend(mask.to_be_bytes());
        }
    }
    Ok(())
}

fn section7_body(r: &mut Reader, place: Place) -> Result<Section7Body> {
    place.check()?;
    Ok(match r.u8()? {
        0 => Section7Body::List(contracts(r, place)?),
        1 => {
            let mask = r.u16()?;
            place.check_mask(mask)?;
            Section7Body::Split(mask)
        }
        f => bail!("state1: section-7 group form {f}"),
    })
}

/// The bits of the group key of a large contract's own section `t`: the `b`-bit bucket
/// prefix for section 0, the parent's `4(t - 1)`-bit position for 1 to `D`.
pub fn contract_group_bits(b: u8, t: u8) -> Result<u32> {
    let d = top_depth(b) as u8;
    match t {
        0 => Ok(b as u32),
        t if t <= d => Ok(4 * (t as u32 - 1)),
        t => bail!("state1: section {t} of a contract cut at {b} bits"),
    }
}

/// What a contract's own section 0 holds for one storage bucket, as the account slices'
/// section 0 does with slot entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageBucketEntry {
    /// Form 0: the slots that changed, a zero for one set to zero.
    Diff(Vec<SlotChange>),
    /// Form 2: every slot of the bucket at the slice's last block.
    Complete(Vec<Slot>),
    /// Form 1: the bucket's `2^(4D - b)` top nodes at the slice's last block (empty for an
    /// empty slot), each with the mask of its children that have a record below the cut.
    Nodes(Vec<(Vec<u8>, u16)>),
}

/// A group of a contract's section 0: one storage bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageBucketGroup {
    pub prefix: u32,
    pub entry: StorageBucketEntry,
}

/// The groups of one kind-44 chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageChunk {
    /// Part 0: section 7.
    Section7(Vec<Section7Group>),
    /// Part 1, section 0 of a contract.
    Buckets(Vec<StorageBucketGroup>),
    /// Part 1, section 1 to `D` of a contract: hash groups, as the account slices'.
    Hashes(Vec<HashGroup>),
}

/// Which chunk a kind-44 record is, for its decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkOf {
    /// Chunk `i` of `m` of section 7, in a dataset of this cut.
    Section7 { cut: Cut, i: u32, m: u32 },
    /// Chunk `i` of `m` of section `t` of a contract cut at `b` bits.
    Contract { b: u8, t: u8, i: u32, m: u32 },
}

/// The bytes a section-7 group takes in a chunk.
pub fn section7_group_bytes(g: &Section7Group) -> Result<Vec<u8>> {
    let mut buf = g.prefix.to_be_bytes().to_vec();
    put_section7_body(&mut buf, &g.body)?;
    Ok(buf)
}

/// The bytes a contract's bucket group takes in a chunk.
pub fn storage_bucket_group_bytes(g: &StorageBucketGroup) -> Result<Vec<u8>> {
    let mut buf = g.prefix.to_be_bytes().to_vec();
    match &g.entry {
        StorageBucketEntry::Diff(ch) => {
            buf.push(0);
            put_changes(&mut buf, ch, false)?;
        }
        StorageBucketEntry::Complete(sl) => {
            buf.push(2);
            put_slots(&mut buf, sl)?;
        }
        StorageBucketEntry::Nodes(tops) => {
            buf.push(1);
            for (node, mask) in tops {
                put_bytes(&mut buf, node)?;
                buf.extend(mask.to_be_bytes());
            }
        }
    }
    Ok(buf)
}

/// The kind-44 record of the chunk `of` names, from its groups' bytes in group order,
/// decoded back before it is returned.
pub fn storage_chunk_record(of: ChunkOf, groups: &[Vec<u8>]) -> Result<Vec<u8>> {
    let rec = chunk_bytes(of, groups)?;
    StorageChunk::decode(&rec, of)?;
    Ok(rec)
}

fn chunk_bytes(of: ChunkOf, groups: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut buf = header(KIND_STORAGE_SLICE);
    buf.push(part_byte(of));
    for g in groups {
        buf.extend(g);
    }
    finish(buf)
}

/// The size of a kind-44 chunk record holding groups of these sizes: the header and the
/// part byte, then the groups.
pub fn storage_chunk_size(group_sizes: impl IntoIterator<Item = usize>) -> usize {
    crate::format::HEADER_LEN + 1 + group_sizes.into_iter().sum::<usize>()
}

impl StorageChunk {
    /// Encodes the chunk `of` names, and decodes it back.
    pub fn encode(&self, of: ChunkOf) -> Result<Vec<u8>> {
        let groups = match self {
            Self::Section7(g) => g
                .iter()
                .map(section7_group_bytes)
                .collect::<Result<Vec<_>>>()?,
            Self::Buckets(g) => g
                .iter()
                .map(storage_bucket_group_bytes)
                .collect::<Result<Vec<_>>>()?,
            Self::Hashes(g) => g.iter().map(hash_group_bytes).collect::<Result<Vec<_>>>()?,
        };
        let rec = chunk_bytes(of, &groups)?;
        ensure!(
            Self::decode(&rec, of)? == *self,
            "state1: a storage chunk that is not the one `of` names"
        );
        Ok(rec)
    }

    /// Decodes the chunk `of` names, refusing a group outside the chunk's range or out of
    /// order, a part other than the chunk's, and every form error.
    pub fn decode(buf: &[u8], of: ChunkOf) -> Result<Self> {
        Self::decode_body(reader(buf, KIND_STORAGE_SLICE)?, of, |_| Ok(vec![])).map(|(c, _)| c)
    }

    /// The group keys, in order.
    fn keys(&self) -> Vec<u32> {
        match self {
            Self::Section7(g) => g.iter().map(|g| g.prefix).collect(),
            Self::Buckets(g) => g.iter().map(|g| g.prefix).collect(),
            Self::Hashes(g) => g.iter().map(|g| g.parent).collect(),
        }
    }

    /// The part byte, what `index` reads after it (a kind-47 record's index), then the
    /// groups.
    fn decode_body(
        mut r: Reader,
        of: ChunkOf,
        index: impl FnOnce(&mut Reader) -> Result<Vec<u32>>,
    ) -> Result<(Self, Vec<u32>)> {
        let part = r.u8()?;
        let (want, bits, i, m) = match of {
            ChunkOf::Section7 { cut, i, m } => (0, section7_bits(cut), i, m),
            ChunkOf::Contract { b, t, i, m } => {
                check_bucket_bits(b)?;
                (1, contract_group_bits(b, t)?, i, m)
            }
        };
        ensure!(
            part == want,
            "state1: storage chunk part {part}, expected {want}"
        );
        ensure!(
            m >= 1 && m as u64 <= 1u64 << bits && i < m,
            "state1: chunk {i} of {m} over {bits} bits"
        );
        let index = index(&mut r)?;
        ensure!(
            index
                .iter()
                .all(|g| (*g as u64) < 1u64 << bits && chunk_of(*g, m, bits) == i),
            "state1: a storage chunk's index names a group outside chunk {i} of {m}"
        );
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
                "state1: groups out of order in a storage chunk"
            );
            last = Some(g);
            Ok(g)
        };
        let chunk = match of {
            ChunkOf::Section7 { cut, .. } => {
                let mut groups = Vec::new();
                while !r.0.is_empty() {
                    let prefix = key(&mut r)?;
                    let body = section7_body(&mut r, Place::Bucket { cut, prefix })?;
                    groups.push(Section7Group { prefix, body });
                }
                Self::Section7(groups)
            }
            ChunkOf::Contract { b, t: 0, .. } => {
                let tops = 1usize << (4 * top_depth(b) - b as usize);
                let mut groups = Vec::new();
                while !r.0.is_empty() {
                    let prefix = key(&mut r)?;
                    let entry = match r.u8()? {
                        0 => StorageBucketEntry::Diff(changes(
                            &mut r,
                            |k| in_bucket(k, b, prefix),
                            false,
                        )?),
                        2 => StorageBucketEntry::Complete(slots(&mut r, |k| {
                            in_bucket(k, b, prefix)
                        })?),
                        1 => {
                            let mut nodes = Vec::with_capacity(tops);
                            for _ in 0..tops {
                                let node = bytes(&mut r)?.to_vec();
                                let mask = r.u16()?;
                                ensure!(
                                    !node.is_empty() || mask == 0,
                                    "state1: children below an empty slot"
                                );
                                nodes.push((node, mask));
                            }
                            // An empty bucket is form 2 with no slot: one encoding.
                            ensure!(
                                nodes.iter().any(|(n, _)| !n.is_empty()),
                                "state1: a split storage bucket with no node"
                            );
                            StorageBucketEntry::Nodes(nodes)
                        }
                        f => bail!("state1: storage bucket form {f} in a slice"),
                    };
                    groups.push(StorageBucketGroup { prefix, entry });
                }
                Self::Buckets(groups)
            }
            ChunkOf::Contract { .. } => {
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
                Self::Hashes(groups)
            }
        };
        end(&r)?;
        Ok((chunk, index))
    }
}

/// The records of the chunk `of` names, from its groups' bytes in group order: one kind-44
/// record when they fit it, else in parts as the account sections' (`versions::chunk_records`):
/// part 0 of kind 47, with the part byte before the index, then kind-44 records. Each is
/// decoded back before it is returned.
pub fn storage_chunk_records(of: ChunkOf, groups: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
    for g in groups {
        ensure!(
            g.len() <= STORAGE_CHUNK_ROOM,
            "state1: a storage slice group of {} bytes",
            g.len()
        );
    }
    let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
    let split = chunk_split_in(&sizes, STORAGE_CHUNK_ROOM)
        .ok_or_else(|| anyhow::anyhow!("state1: a storage chunk of more than {MAX_PARTS} parts"))?;
    if split.len() == 1 {
        return Ok(vec![storage_chunk_record(of, groups)?]);
    }
    let mut parts = Vec::with_capacity(split.len());
    let mut at = 0;
    for n in &split {
        parts.push(&groups[at..at + n]);
        at += n;
    }
    let mut first = header(KIND_SLICE_MORE);
    first.push(part_byte(of));
    first.extend(u16::try_from(parts.len())?.to_be_bytes());
    for p in &parts[1..] {
        first.extend(&p[0][..4]);
    }
    for g in parts[0] {
        first.extend(g);
    }
    let first = finish(first)?;
    decode_more(&first, of)?;
    let mut out = vec![first];
    for p in &parts[1..] {
        out.push(storage_chunk_record(of, p)?);
    }
    Ok(out)
}

fn part_byte(of: ChunkOf) -> u8 {
    match of {
        ChunkOf::Section7 { .. } => 0,
        ChunkOf::Contract { .. } => 1,
    }
}

/// Part 0 of a chunk in parts: its groups, and the first group key of each later part.
fn decode_more(buf: &[u8], of: ChunkOf) -> Result<(StorageChunk, Vec<u32>)> {
    let (head, index) = StorageChunk::decode_body(reader(buf, KIND_SLICE_MORE)?, of, |r| {
        let count = r.u16()? as usize;
        ensure!(
            (2..=MAX_PARTS).contains(&count),
            "state1: a storage chunk of {count} parts"
        );
        let index = (1..count).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
        ensure!(
            index.windows(2).all(|w| w[0] < w[1]),
            "state1: a storage chunk's parts out of order"
        );
        Ok(index)
    })?;
    ensure!(
        head.keys().last().is_none_or(|l| *l < index[0]),
        "state1: part 0 of a storage chunk reaches past part 1"
    );
    Ok((head, index))
}

/// Reads, of the chunk `of` names, the part that holds group key `want` if the chunk has it:
/// the whole chunk when it is one record, else part 0 and at most the one part its index
/// names, checked as `versions::read_chunk` does. `part` names the record of each part.
pub fn read_storage_chunk(
    fetch: &mut dyn FnMut(B256) -> Result<Vec<u8>>,
    part: impl Fn(u32) -> B256,
    of: ChunkOf,
    want: u32,
) -> Result<StorageChunk> {
    let buf = fetch(part(0))?;
    if buf.get(crate::format::HEADER_LEN - 1) != Some(&KIND_SLICE_MORE) {
        return StorageChunk::decode(&buf, of);
    }
    let (head, index) = decode_more(&buf, of)?;
    let j = index.partition_point(|f| *f <= want);
    if j == 0 {
        return Ok(head);
    }
    let chunk = StorageChunk::decode(&fetch(part(j as u32))?, of)?;
    let keys = chunk.keys();
    ensure!(
        keys.first() == Some(&index[j - 1]),
        "state1: part {j} of a storage chunk does not start where its index says"
    );
    ensure!(
        index
            .get(j)
            .is_none_or(|next| keys.last().is_some_and(|l| l < next)),
        "state1: part {j} of a storage chunk reaches past part {}",
        j + 1
    );
    Ok(chunk)
}

/// A kind-44 record below a split section-7 group (`id::section7_at`), at `place` (a
/// [`Place::Below`]): part 2, its path and the entries of the contracts below it; or part
/// 3, its path and the mask of its children that hold a record.
pub fn section7_below_record(body: &Section7Body, place: Place) -> Result<Vec<u8>> {
    let Place::Below { path, .. } = place else {
        bail!("state1: a record below a section-7 group needs its path")
    };
    let mut buf = header(KIND_STORAGE_SLICE);
    match body {
        Section7Body::List(c) => {
            buf.push(2);
            put_bytes(&mut buf, path)?;
            put_contracts(&mut buf, c)?;
        }
        Section7Body::Split(mask) => {
            buf.push(3);
            put_bytes(&mut buf, path)?;
            buf.extend(mask.to_be_bytes());
        }
    }
    let rec = finish(buf)?;
    ensure!(
        decode_section7_below(&rec, place)? == *body,
        "state1: a section-7 record that does not read back"
    );
    Ok(rec)
}

/// Decodes a record below a split section-7 group, at `place` (a [`Place::Below`]), whose
/// path the record repeats.
pub fn decode_section7_below(buf: &[u8], place: Place) -> Result<Section7Body> {
    let Place::Below { path, .. } = place else {
        bail!("state1: a record below a section-7 group needs its path")
    };
    place.check()?;
    let mut r = reader(buf, KIND_STORAGE_SLICE)?;
    let part = r.u8()?;
    ensure!(
        part == 2 || part == 3,
        "state1: storage chunk part {part} below a section-7 group"
    );
    ensure!(
        bytes(&mut r)? == path,
        "state1: a section-7 record for another path"
    );
    let body = if part == 2 {
        Section7Body::List(contracts(&mut r, place)?)
    } else {
        let mask = r.u16()?;
        place.check_mask(mask)?;
        Section7Body::Split(mask)
    };
    end(&r)?;
    Ok(body)
}

/// What a record below the cut of a contract's section 0 in a slice holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageSliceNodeBody {
    /// Form 0: every slot below the path at the slice's last block.
    Slots(Vec<Slot>),
    /// Form 1: the node at the path, with the mask of its children that have a record in
    /// this slice (bit 0 for an extension's one child).
    Node(Vec<u8>, u16),
}

/// `StorageSliceNodeRecord` (kind 45): kind 37 with slot entries in place of accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSliceNode {
    pub path: Vec<u8>,
    pub body: StorageSliceNodeBody,
}

impl StorageSliceNode {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut buf = header(KIND_STORAGE_SLICE_NODE);
        put_bytes(&mut buf, &self.path)?;
        match &self.body {
            StorageSliceNodeBody::Slots(sl) => {
                buf.push(0);
                put_slots(&mut buf, sl)?;
            }
            StorageSliceNodeBody::Node(node, mask) => {
                buf.push(1);
                put_bytes(&mut buf, node)?;
                buf.extend(mask.to_be_bytes());
            }
        }
        let rec = finish(buf)?;
        ensure!(
            Self::decode(&rec)? == *self,
            "state1: a storage slice node that does not read back"
        );
        Ok(rec)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_STORAGE_SLICE_NODE)?;
        let path = bytes(&mut r)?.to_vec();
        ensure!(
            (1..=64).contains(&path.len()) && path.iter().all(|n| *n < 16),
            "state1: storage node path of {} nibbles",
            path.len()
        );
        let body = match r.u8()? {
            0 => {
                let sl = slots(&mut r, |k| nibbles(k).starts_with(&path))?;
                ensure!(!sl.is_empty(), "state1: storage node record with no slot");
                StorageSliceNodeBody::Slots(sl)
            }
            1 => {
                let node = bytes(&mut r)?.to_vec();
                ensure!(!node.is_empty(), "state1: an empty node in a node record");
                StorageSliceNodeBody::Node(node, r.u16()?)
            }
            f => bail!("state1: storage node form {f} in a slice"),
        };
        end(&r)?;
        Ok(Self { path, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state1::versions::{CoverEntry, Version};

    const FLAT: Place<'static> = Place::Bucket {
        cut: Cut::Flat,
        prefix: 0,
    };

    fn slot(k: u8, v: u64) -> Slot {
        (B256::repeat_byte(k), U256::from(v))
    }

    /// A key whose first nibbles are `nibs`, the rest `fill`.
    fn key(nibs: &[u8], fill: u8) -> B256 {
        let mut n = [fill; 64];
        n[..nibs.len()].copy_from_slice(nibs);
        B256::new(std::array::from_fn(|i| (n[2 * i] << 4) | n[2 * i + 1]))
    }

    fn with_kind_byte(mut rec: Vec<u8>, at: usize, v: u8) -> Vec<u8> {
        rec[at] = v;
        rec
    }

    #[test]
    fn identifiers_are_the_spec_strings() {
        let a = B256::repeat_byte(0xab);
        let named = |s: &str| keccak256(s.as_bytes());
        assert_eq!(
            id::companion(1, 26573507, 5),
            named("eth:1:state1:26573507:storage:companion:5")
        );
        assert_eq!(
            id::companion_at(1, 9, 5, &[0, 0, 0, 0, 0, 0xa]).unwrap(),
            named("eth:1:state1:9:storage:companion:5:00000a")
        );
        let ah = format!("{a:#x}");
        assert_eq!(
            id::path(1, 9, &a, 3),
            named(&format!("eth:1:state1:9:storage:{ah}:path:3"))
        );
        assert_eq!(
            id::bucket(1, 9, &a, 300),
            named(&format!("eth:1:state1:9:storage:{ah}:bucket:300"))
        );
        assert_eq!(
            id::node(1, 9, &a, &[0xf, 1]).unwrap(),
            named(&format!("eth:1:state1:9:storage:{ah}:node:f1"))
        );
        assert_eq!(id::code(1, &a), named(&format!("eth:1:state1:code:{ah}")));
        let h = B256::repeat_byte(0x01);
        let hh = format!("{h:#x}");
        assert_eq!(
            id::section7(1, 4, &h, 2),
            named(&format!("eth:1:state1:slice:4:{hh}:7:2"))
        );
        // Part 0 of a chunk is at the chunk's own identifier.
        assert_eq!(id::section7_part(1, 4, &h, 2, 0), id::section7(1, 4, &h, 2));
        assert_eq!(
            id::section7_part(1, 4, &h, 2, 3),
            named(&format!("eth:1:state1:slice:4:{hh}:7:2:part:3"))
        );
        assert_eq!(
            id::contract_section_part(1, 4, &h, &a, 3, 7, 0),
            id::contract_section(1, 4, &h, &a, 3, 7)
        );
        assert_eq!(
            id::contract_section_part(1, 4, &h, &a, 3, 7, 5),
            named(&format!(
                "eth:1:state1:slice:4:{hh}:storage:{ah}:3:7:part:5"
            ))
        );
        assert_eq!(
            id::section7_at(1, 4, &h, 2, &[1, 2, 3, 4, 5, 6]).unwrap(),
            named(&format!("eth:1:state1:slice:4:{hh}:7:2:123456"))
        );
        assert_eq!(
            id::contract_section(1, 4, &h, &a, 3, 7),
            named(&format!("eth:1:state1:slice:4:{hh}:storage:{ah}:3:7"))
        );
        assert_eq!(
            id::contract_node(1, 4, &h, &a, 7, &[0xc]).unwrap(),
            named(&format!("eth:1:state1:slice:4:{hh}:storage:{ah}:0:7:c"))
        );
        assert!(id::node(1, 9, &a, &[]).is_err());
        assert!(id::node(1, 9, &a, &[16]).is_err());
        assert!(id::companion_at(1, 9, 5, &[0; 65]).is_err());
    }

    /// A storage chunk in parts reads by the one part its index names, and an index or a
    /// part that does not fit the others is refused.
    #[test]
    fn a_storage_chunk_in_parts_refuses_what_does_not_fit() {
        // Section 3 of a contract cut at 12 bits: 8 bits of group keys, here chunk 0 of 2.
        let of = ChunkOf::Contract {
            b: 12,
            t: 3,
            i: 0,
            m: 2,
        };
        let groups: Vec<Vec<u8>> = (0..24u32)
            .map(|parent| {
                let children = (0..16u8)
                    .map(|n| (n, keccak256([parent as u8, n])))
                    .collect();
                hash_group_bytes(&HashGroup { parent, children }).unwrap()
            })
            .collect();
        let recs = storage_chunk_records(of, &groups).unwrap();
        assert!(recs.len() >= 3, "{} parts", recs.len());
        let read = |recs: &[Vec<u8>], want: u32| {
            read_storage_chunk(
                &mut |id| {
                    let p = U256::from_be_bytes(id.0).to::<usize>();
                    recs.get(p)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("no part"))
                },
                |p| B256::from(U256::from(p)),
                of,
                want,
            )
        };
        for want in 0..24 {
            assert!(read(&recs, want).unwrap().keys().contains(&want));
        }
        let first: Vec<u32> = recs[1..]
            .iter()
            .map(|r| StorageChunk::decode(r, of).unwrap().keys()[0])
            .collect();
        // Part 0: the header, the part byte, the count, then each later part's first key.
        let count = crate::format::HEADER_LEN + 1;
        let with_count = |n: u16| {
            let mut r = recs.clone();
            r[0][count..count + 2].copy_from_slice(&n.to_be_bytes());
            r
        };
        let with_index = |j: usize, key: u32| {
            let mut r = recs.clone();
            let at = count + 2 + 4 * j;
            r[0][at..at + 4].copy_from_slice(&key.to_be_bytes());
            r
        };
        for (bad, want, says) in [
            (with_count(1), 0, "a storage chunk of 1 parts"),
            (with_count(MAX_PARTS as u16 + 1), 0, "a storage chunk of"),
            (with_index(1, first[0]), 0, "parts out of order"),
            (with_index(recs.len() - 2, 200), 0, "outside chunk 0 of 2"),
            (
                with_index(0, first[0] - 1),
                0,
                "part 0 of a storage chunk reaches",
            ),
            (with_index(0, first[0] + 1), first[0] + 1, "does not start"),
            (with_index(1, first[1] - 1), first[0], "reaches past part 2"),
        ] {
            let e = read(&bad, want).unwrap_err().to_string();
            assert!(e.contains(says), "{e}, not: {says}");
        }
    }

    #[test]
    fn companions_round_trip_and_refuse_what_the_spec_refuses() {
        let list = Companion::List(vec![
            (
                B256::repeat_byte(1),
                Contract::Small(vec![slot(1, 1), slot(2, u64::MAX)]),
            ),
            (B256::repeat_byte(2), Contract::Large(12)),
        ]);
        let rec = list.encode(FLAT).unwrap();
        assert_eq!(Companion::decode(&rec, FLAT).unwrap(), list);
        // Every bucket has one, an empty list where no contract has storage.
        let empty = Companion::List(vec![]);
        assert_eq!(
            Companion::decode(&empty.encode(FLAT).unwrap(), FLAT).unwrap(),
            empty
        );
        let split = Companion::Split(0b11);
        assert_eq!(
            Companion::decode(&split.encode(FLAT).unwrap(), FLAT).unwrap(),
            split
        );
        // A contract outside the record's place: keys 0x01.. and 0x02.. lie in different
        // mainnet buckets, and below different paths.
        let first = Place::Bucket {
            cut: Cut::Mainnet,
            prefix: super::key_prefix(&B256::repeat_byte(1), 23).unwrap(),
        };
        assert!(Companion::decode(&rec, first).is_err());
        let below = Place::Below {
            cut: Cut::Flat,
            prefix: 0,
            path: &[0, 1],
        };
        assert!(Companion::decode(&rec, below).is_err());
        // A mainnet bucket's own split has two children; below it, a child per nibble.
        let bucket = Place::Bucket {
            cut: Cut::Mainnet,
            prefix: 7,
        };
        assert!(Companion::Split(0b11).encode(bucket).is_ok());
        assert!(Companion::Split(0b100).encode(bucket).is_err());
        let six = [0, 0, 0, 0, 0, 0xe];
        let under = Place::Below {
            cut: Cut::Mainnet,
            prefix: 7,
            path: &six,
        };
        assert!(Companion::Split(0xffff).encode(under).is_ok());
        // A path above its bucket, outside it, or a split at a full key.
        for path in [&six[..5], &[0, 0, 0, 0, 0, 0xc][..]] {
            let p = Place::Below {
                cut: Cut::Mainnet,
                prefix: 7,
                path,
            };
            assert!(Companion::Split(1).encode(p).is_err(), "{path:?}");
        }
        let full = [0u8; 64];
        let at_key = Place::Below {
            cut: Cut::Flat,
            prefix: 0,
            path: &full,
        };
        assert!(Companion::Split(1).encode(at_key).is_err());
        assert!(
            Companion::List(vec![])
                .encode(Place::Bucket {
                    cut: Cut::Flat,
                    prefix: 1
                })
                .is_err()
        );
        for bad in [
            // Out of order, or twice.
            Companion::List(vec![
                (B256::repeat_byte(2), Contract::Large(2)),
                (B256::repeat_byte(1), Contract::Large(2)),
            ]),
            Companion::List(vec![
                (B256::repeat_byte(1), Contract::Large(2)),
                (B256::repeat_byte(1), Contract::Large(2)),
            ]),
            // A small contract with no slot, a slot holding zero, slots out of order.
            Companion::List(vec![(B256::ZERO, Contract::Small(vec![]))]),
            Companion::List(vec![(B256::ZERO, Contract::Small(vec![slot(1, 0)]))]),
            Companion::List(vec![(
                B256::ZERO,
                Contract::Small(vec![slot(2, 1), slot(1, 1)]),
            )]),
            // A cut past 28 bits, a split with no child.
            Companion::List(vec![(B256::ZERO, Contract::Large(29))]),
            Companion::List(vec![(B256::ZERO, Contract::Large(9))]),
            Companion::Split(0),
        ] {
            assert!(bad.encode(FLAT).is_err(), "{bad:?}");
        }
        // A value with a leading zero, and one of 33 bytes, written by hand.
        let mut rec = header(KIND_COMPANION);
        rec.extend([0, 0, 1]);
        rec.extend([0u8; 32]);
        rec.extend([0, 0, 1]);
        rec.extend([7u8; 32]);
        let mut lead = rec.clone();
        lead.extend([2, 0, 5]);
        assert!(Companion::decode(&lead, FLAT).is_err());
        let mut long = rec.clone();
        long.push(33);
        long.extend([1u8; 33]);
        assert!(Companion::decode(&long, FLAT).is_err());
        let mut ok = rec;
        ok.extend([1, 5]);
        assert!(Companion::decode(&ok, FLAT).is_ok());
        // Trailing bytes, another kind.
        let mut trailing = ok.clone();
        trailing.push(0);
        assert!(Companion::decode(&trailing, FLAT).is_err());
        assert!(Companion::decode(&with_kind_byte(ok, 4, KIND_CODE), FLAT).is_err());
    }

    #[test]
    fn storage_paths_buckets_and_nodes_round_trip() {
        // b = 6: D = 2, a path record of two groups, buckets of 4 top nodes.
        let path = StoragePath {
            prefix: 0xa,
            groups: vec![[B256::repeat_byte(3); 16], [B256::ZERO; 16]],
        };
        assert_eq!(
            StoragePath::decode(&path.encode(6).unwrap(), 2).unwrap(),
            path
        );
        assert!(StoragePath::decode(&path.encode(6).unwrap(), 3).is_err());
        assert!(path.encode(10).is_err(), "two groups for a cut of depth 3");
        assert!(path.encode(4).is_err(), "two groups for a cut of depth 1");
        assert!(path.encode(0).is_err(), "no path record at 0 bits");
        let wide = StoragePath {
            prefix: 16,
            ..path.clone()
        };
        assert!(wide.encode(6).is_err(), "prefix of more than 4(D - 1) bits");
        assert!(
            StoragePath {
                prefix: 0,
                groups: vec![]
            }
            .encode(6)
            .is_err()
        );

        let q = 0b101101u32;
        let k = |fill| key(&[0xb, 0x4], fill);
        let bucket = StorageBucket {
            prefix: q,
            body: SBody::Slots(vec![(k(1), U256::from(5u64)), (k(2), U256::from(6u64))]),
        };
        assert_eq!(
            StorageBucket::decode(&bucket.encode(6).unwrap(), 6).unwrap(),
            bucket
        );
        let outside = StorageBucket {
            prefix: q,
            body: SBody::Slots(vec![(key(&[0xc], 0), U256::from(1u64))]),
        };
        assert!(outside.encode(6).is_err());
        let nodes = StorageBucket {
            prefix: q,
            body: SBody::Nodes(vec![vec![0xc0; 40], vec![], vec![], vec![0xc1; 33]]),
        };
        assert_eq!(
            StorageBucket::decode(&nodes.encode(6).unwrap(), 6).unwrap(),
            nodes
        );
        assert!(nodes.encode(8).is_err(), "b = 8 has one top node");
        let empty_split = StorageBucket {
            prefix: q,
            body: SBody::Nodes(vec![vec![]; 4]),
        };
        assert!(empty_split.encode(6).is_err(), "an empty bucket is form 0");
        assert!(bucket.encode(29).is_err());
        assert!(bucket.encode(5).is_err(), "4D - 3 bits: eight top nodes");
        assert!(check_bucket_bits(1).is_err() && check_bucket_bits(0).is_ok());
        assert!(check_bucket_bits(28).is_ok() && check_bucket_bits(25).is_err());
        assert!(
            StorageBucket {
                prefix: 64,
                ..bucket.clone()
            }
            .encode(6)
            .is_err()
        );
        // b = 0: one bucket, its one top node the root.
        let whole = StorageBucket {
            prefix: 0,
            body: SBody::Nodes(vec![vec![0xc2; 50]]),
        };
        assert_eq!(
            StorageBucket::decode(&whole.encode(0).unwrap(), 0).unwrap(),
            whole
        );

        let node = StorageNode {
            path: vec![0xb, 0x4, 0x1],
            body: SBody::Slots(vec![(key(&[0xb, 0x4, 0x1], 9), U256::from(1u64))]),
        };
        assert_eq!(StorageNode::decode(&node.encode().unwrap()).unwrap(), node);
        for bad in [
            StorageNode {
                path: vec![0xb, 0x4, 0x2],
                ..node.clone()
            },
            StorageNode {
                path: vec![],
                ..node.clone()
            },
            StorageNode {
                path: node.path.clone(),
                body: SBody::Slots(vec![]),
            },
            StorageNode {
                path: node.path.clone(),
                body: SBody::Nodes(vec![vec![]]),
            },
            StorageNode {
                path: node.path.clone(),
                body: SBody::Nodes(vec![vec![1], vec![2]]),
            },
        ] {
            assert!(bad.encode().is_err(), "{bad:?}");
        }
        assert_eq!(top_depth(0), 0);
        assert_eq!(top_depth(1), 1);
        assert_eq!(top_depth(4), 1);
        assert_eq!(top_depth(28), 7);
        assert_eq!(key_prefix(&key(&[0xb, 0x4], 0), 6).unwrap(), q);
        assert_eq!(key_prefix(&key(&[0xb, 0x4], 0), 0).unwrap(), 0);
        assert!(key_prefix(&B256::ZERO, 33).is_err());
    }

    #[test]
    fn code_records_take_one_form_each() {
        let inline = CodeRec::Inline(vec![0x60; MAX_INLINE_CODE]);
        let rec = inline.encode().unwrap();
        assert_eq!(rec.len(), MAX_RECORD);
        assert_eq!(CodeRec::decode(&rec).unwrap(), inline);
        for (length, n) in [
            (MAX_INLINE_CODE + 1, 1),
            (4097, 2),
            (8192, 2),
            (8193, 3),
            (MAX_CODE, 6),
        ] {
            let c = CodeRec::Chunks {
                length: length as u32,
                chunks: vec![B256::repeat_byte(4); n],
            };
            assert_eq!(
                CodeRec::decode(&c.encode().unwrap()).unwrap(),
                c,
                "{length}"
            );
        }
        for bad in [
            CodeRec::Inline(vec![]),
            CodeRec::Inline(vec![0; MAX_INLINE_CODE + 1]),
            CodeRec::Chunks {
                length: MAX_INLINE_CODE as u32,
                chunks: vec![B256::ZERO],
            },
            CodeRec::Chunks {
                length: MAX_CODE as u32 + 1,
                chunks: vec![B256::ZERO; 7],
            },
            // A chunk count other than the length's.
            CodeRec::Chunks {
                length: 8193,
                chunks: vec![B256::ZERO; 2],
            },
            CodeRec::Chunks {
                length: 8192,
                chunks: vec![B256::ZERO; 3],
            },
        ] {
            assert!(bad.encode().is_err(), "{bad:?}");
        }
    }

    fn cover() -> Version {
        Version {
            generation_start: 100,
            generation_bits: 18,
            cut: Cut::Mainnet,
            cover: vec![
                CoverEntry {
                    level: 0,
                    last: 105,
                    hash: B256::repeat_byte(1),
                    m: [3, 1, 2, 4, 5],
                },
                CoverEntry {
                    level: 2,
                    last: 104,
                    hash: B256::repeat_byte(2),
                    m: [3, 1, 2, 4, 5],
                },
            ],
        }
    }

    #[test]
    fn a_storage_version_is_kind_35_with_section_7() {
        let v = StorageVersion {
            version: cover(),
            m7: vec![7, 1 << 23],
            codes_from: None,
        };
        let rec = v.encode().unwrap();
        assert_eq!(rec[4], KIND_STORAGE_VERSION);
        // 65 bytes an entry, after kind 35's 18 bytes of base.
        assert_eq!(rec.len(), cover().encode().unwrap().len() + 4 * 2);
        assert_eq!(StorageVersion::decode(&rec).unwrap(), v);
        // An account reader takes either kind.
        assert_eq!(
            decode_any_version(&rec).unwrap(),
            (cover(), Some(vec![7, 1 << 23]), None)
        );
        assert_eq!(
            decode_any_version(&cover().encode().unwrap()).unwrap(),
            (cover(), None, None)
        );
        assert!(
            Version::decode(&rec).is_err(),
            "kind 35's decoder refuses 43"
        );
        // Kind 49 has the first block of the small codes besides.
        let from = v.version.cover[0].last;
        let codes = StorageVersion {
            codes_from: Some(from),
            ..v.clone()
        };
        let other = codes.encode().unwrap();
        assert_eq!((other[4], &other[13..]), (KIND_CODES_VERSION, &rec[5..]));
        assert_eq!(other[5..13], from.to_be_bytes());
        assert_eq!(StorageVersion::decode(&other).unwrap(), codes);
        for bad in [v.version.generation_start, from + 1] {
            let bad = StorageVersion {
                codes_from: Some(bad),
                ..v.clone()
            };
            assert!(bad.encode().is_err(), "{:?}", bad.codes_from);
        }
        assert_eq!(
            decode_any_version(&other).unwrap(),
            (cover(), Some(vec![7, 1 << 23]), Some(from))
        );
        for m7 in [vec![0, 1], vec![1, (1 << 23) + 1], vec![1]] {
            let bad = StorageVersion {
                version: cover(),
                m7,
                codes_from: None,
            };
            assert!(bad.encode().is_err(), "{:?}", bad.m7);
        }
        let mut flat = cover();
        flat.cut = Cut::Flat;
        for e in &mut flat.cover {
            e.m = [1, 0, 0, 0, 0];
        }
        assert!(
            StorageVersion {
                version: flat.clone(),
                m7: vec![1, 2],
                codes_from: None,
            }
            .encode()
            .is_err(),
            "the flat cut has one section-7 group"
        );
        // At most 62 entries: 62 level-0 slices fit a record, 63 do not.
        let long = |n: u64| Version {
            generation_start: 0,
            generation_bits: 18,
            cut: Cut::Mainnet,
            cover: (1..=n)
                .rev()
                .map(|last| CoverEntry {
                    level: 0,
                    last,
                    hash: B256::ZERO,
                    m: [1; 5],
                })
                .collect(),
        };
        assert!(
            StorageVersion {
                version: long(62),
                m7: vec![1; 62],
                codes_from: Some(62),
            }
            .encode()
            .is_ok()
        );
        assert!(
            StorageVersion {
                version: long(63),
                m7: vec![1; 63],
                codes_from: None,
            }
            .encode()
            .is_err()
        );
    }

    #[test]
    fn a_full_bucket_fits_the_base_and_a_slice_alike() {
        // 62 entries of 65 bytes and one of 53: 4,083 bytes, the most a list holds.
        let full = |last: U256| -> Vec<Slot> {
            (1..=63u8)
                .map(|i| {
                    (
                        B256::with_last_byte(i),
                        if i < 63 { U256::MAX } else { last },
                    )
                })
                .collect()
        };
        let fits = full(U256::from(1u64) << 152);
        assert_eq!(slot_entries_len(&fits), MAX_BUCKET_ENTRIES);
        assert!(storage_bucket_fits(&fits));
        let base = StorageBucket {
            prefix: 0,
            body: SBody::Slots(fits.clone()),
        }
        .encode(0)
        .unwrap();
        let of = ChunkOf::Contract {
            b: 0,
            t: 0,
            i: 0,
            m: 1,
        };
        let slice = StorageChunk::Buckets(vec![StorageBucketGroup {
            prefix: 0,
            entry: StorageBucketEntry::Complete(fits),
        }])
        .encode(of)
        .unwrap();
        assert_eq!(slice.len(), MAX_RECORD);
        assert_eq!(base.len() + 1, slice.len(), "the part byte");
        // One byte more is refused in both, so a writer splits it in both.
        let over = full(U256::from(1u64) << 160);
        assert!(!storage_bucket_fits(&over));
        // A base record of 4,084 bytes of slots is exactly MAX_RECORD long, and still refused.
        let mut long = base.clone();
        let at = long.len() - 20;
        long.insert(at, 1);
        let at = long.len() - 22;
        long[at] = 21;
        assert_eq!(long.len(), MAX_RECORD);
        let err = StorageBucket::decode(&long, 0).unwrap_err().to_string();
        assert!(err.contains("4084 bytes of slots"), "{err}");
        assert_eq!(
            StorageBucket::decode(&base, 0).unwrap().body,
            SBody::Slots(full(U256::from(1u64) << 152))
        );
        assert!(
            StorageBucket {
                prefix: 0,
                body: SBody::Slots(over.clone()),
            }
            .encode(0)
            .is_err()
        );
        assert!(
            StorageChunk::Buckets(vec![StorageBucketGroup {
                prefix: 0,
                entry: StorageBucketEntry::Complete(over),
            }])
            .encode(of)
            .is_err()
        );
    }

    #[test]
    fn a_contract_that_lost_all_its_slots_is_complete_and_empty() {
        let a = key(&[0, 0, 0, 0, 0, 2], 1);
        let chunk = StorageChunk::Section7(vec![Section7Group {
            prefix: 1,
            body: Section7Body::List(vec![(a, ContractChange::SmallComplete(vec![]))]),
        }]);
        let of = ChunkOf::Section7 {
            cut: Cut::Mainnet,
            i: 0,
            m: 1,
        };
        let rec = chunk.encode(of).unwrap();
        assert_eq!(StorageChunk::decode(&rec, of).unwrap(), chunk);
    }

    #[test]
    fn section_7_chunks_round_trip_and_stay_in_their_range() {
        let a = key(&[0, 0, 0, 0, 0, 2], 1);
        let b = key(&[0, 0, 0, 0, 0, 3], 2);
        let chunk = StorageChunk::Section7(vec![
            Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![
                    (a, ContractChange::SmallDiff(vec![slot(1, 0), slot(2, 9)])),
                    (
                        b,
                        ContractChange::Large {
                            b: 6,
                            complete: true,
                            m: vec![3, 1, 2],
                        },
                    ),
                ]),
            },
            Section7Group {
                prefix: 2,
                body: Section7Body::Split(0b10),
            },
        ]);
        let of = ChunkOf::Section7 {
            cut: Cut::Mainnet,
            i: 0,
            m: 1,
        };
        let rec = chunk.encode(of).unwrap();
        assert_eq!(rec[5], 0, "part 0");
        assert_eq!(StorageChunk::decode(&rec, of).unwrap(), chunk);
        // The same bytes as another chunk, or as a contract's section, are refused.
        assert!(
            StorageChunk::decode(
                &rec,
                ChunkOf::Section7 {
                    cut: Cut::Mainnet,
                    i: 0,
                    m: 1 << 23
                }
            )
            .is_err()
        );
        assert!(
            StorageChunk::decode(
                &rec,
                ChunkOf::Contract {
                    b: 6,
                    t: 0,
                    i: 0,
                    m: 1
                }
            )
            .is_err()
        );
        for bad in [
            // A contract below another bucket.
            StorageChunk::Section7(vec![Section7Group {
                prefix: 2,
                body: Section7Body::List(vec![(a, ContractChange::Gone)]),
            }]),
            // An empty group, an empty diff.
            StorageChunk::Section7(vec![Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![]),
            }]),
            StorageChunk::Section7(vec![Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![(a, ContractChange::SmallDiff(vec![]))]),
            }]),
            // A large contract's section counts: one per section 0 to D, each in range.
            StorageChunk::Section7(vec![Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![(
                    a,
                    ContractChange::Large {
                        b: 6,
                        complete: false,
                        m: vec![3, 1],
                    },
                )]),
            }]),
            StorageChunk::Section7(vec![Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![(
                    a,
                    ContractChange::Large {
                        b: 6,
                        complete: false,
                        m: vec![65, 1, 1],
                    },
                )]),
            }]),
            StorageChunk::Section7(vec![Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![(
                    a,
                    ContractChange::Large {
                        b: 6,
                        complete: false,
                        m: vec![1, 2, 1],
                    },
                )]),
            }]),
            // Groups out of order.
            StorageChunk::Section7(vec![
                Section7Group {
                    prefix: 2,
                    body: Section7Body::Split(1),
                },
                Section7Group {
                    prefix: 1,
                    body: Section7Body::Split(1),
                },
            ]),
        ] {
            assert!(bad.encode(of).is_err(), "{bad:?}");
        }
        // A group outside its chunk: chunk 0 of 2 holds the lower half of the prefixes.
        let high = StorageChunk::Section7(vec![Section7Group {
            prefix: 1 << 22,
            body: Section7Body::Split(1),
        }]);
        assert!(
            high.encode(ChunkOf::Section7 {
                cut: Cut::Mainnet,
                i: 0,
                m: 2
            })
            .is_err()
        );
        assert!(
            high.encode(ChunkOf::Section7 {
                cut: Cut::Mainnet,
                i: 1,
                m: 2
            })
            .is_ok()
        );

        // Form 4: a large contract's few changes inline.
        let few = ContractChange::LargeInline {
            b: 6,
            slots: vec![slot(1, 0), slot(2, 3)],
            children: vec![
                ChildChange {
                    depth: 0,
                    position: 0,
                    children: vec![(0xb, B256::repeat_byte(5))],
                },
                ChildChange {
                    depth: 1,
                    position: 0xb,
                    children: vec![(4, B256::ZERO), (5, B256::repeat_byte(6))],
                },
            ],
        };
        let inline = StorageChunk::Section7(vec![Section7Group {
            prefix: 1,
            body: Section7Body::List(vec![(a, few)]),
        }]);
        assert_eq!(
            StorageChunk::decode(&inline.encode(of).unwrap(), of).unwrap(),
            inline
        );
        // The limit counts the entries and both counts: 4 + 49 · 41 + 35 = 2,048 bytes fit,
        // one more does not.
        let sized = |last: u64| {
            let mut slots: Vec<_> = (0..49).map(|i| slot(i, u64::MAX)).collect();
            slots.push(slot(49, last));
            StorageChunk::Section7(vec![Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![(
                    a,
                    ContractChange::LargeInline {
                        b: 6,
                        slots,
                        children: vec![],
                    },
                )]),
            }])
        };
        let full = sized(0xffff);
        assert_eq!(
            StorageChunk::decode(&full.encode(of).unwrap(), of).unwrap(),
            full
        );
        assert!(sized(0x1_0000).encode(of).is_err());
        let child = |depth, position| ChildChange {
            depth,
            position,
            children: vec![(1, B256::ZERO)],
        };
        for bad in [
            // Nothing changed; a child at the cut's depth or past its position's bits; out of
            // order; more than 2,048 bytes; a cut of 4D - 3 bits.
            ContractChange::LargeInline {
                b: 6,
                slots: vec![],
                children: vec![],
            },
            ContractChange::LargeInline {
                b: 6,
                slots: vec![],
                children: vec![child(2, 0)],
            },
            ContractChange::LargeInline {
                b: 6,
                slots: vec![],
                children: vec![child(1, 16)],
            },
            ContractChange::LargeInline {
                b: 6,
                slots: vec![],
                children: vec![child(1, 2), child(1, 1)],
            },
            ContractChange::LargeInline {
                b: 6,
                slots: (0..64).map(|i| slot(i, u64::MAX)).collect(),
                children: vec![],
            },
            ContractChange::LargeInline {
                b: 5,
                slots: vec![slot(1, 1)],
                children: vec![],
            },
            ContractChange::Large {
                b: 5,
                complete: false,
                m: vec![1, 1, 1],
            },
        ] {
            let chunk = StorageChunk::Section7(vec![Section7Group {
                prefix: 1,
                body: Section7Body::List(vec![(a, bad.clone())]),
            }]);
            assert!(chunk.encode(of).is_err(), "{bad:?}");
        }

        // References in another order than their nibbles', or a nibble twice.
        for kids in [
            vec![(5, B256::repeat_byte(1)), (4, B256::repeat_byte(2))],
            vec![(4, B256::repeat_byte(1)), (4, B256::repeat_byte(2))],
        ] {
            let swapped = Section7Body::List(vec![(
                a,
                ContractChange::LargeInline {
                    b: 6,
                    slots: vec![],
                    children: vec![ChildChange {
                        depth: 1,
                        position: 0,
                        children: kids,
                    }],
                },
            )]);
            let place = Place::Below {
                cut: Cut::Mainnet,
                prefix: 1,
                path: &[0, 0, 0, 0, 0, 2],
            };
            assert!(section7_below_record(&swapped, place).is_err());
        }

        // Below a split group: part 2 a list, part 3 a split, each with its path.
        let below = Section7Body::List(vec![(a, ContractChange::Gone)]);
        let at = |path| Place::Below {
            cut: Cut::Mainnet,
            prefix: 1,
            path,
        };
        let path = [0, 0, 0, 0, 0, 2];
        let rec = section7_below_record(&below, at(&path)).unwrap();
        assert_eq!(decode_section7_below(&rec, at(&path)).unwrap(), below);
        assert_eq!(rec[5], 2, "part 2");
        assert!(decode_section7_below(&rec, at(&[0, 0, 0, 0, 0, 3])).is_err());
        let split = section7_below_record(&Section7Body::Split(0xffff), at(&path)).unwrap();
        assert_eq!(split[5], 3, "part 3");
        assert_eq!(
            decode_section7_below(&split, at(&path)).unwrap(),
            Section7Body::Split(0xffff)
        );
        // A record that names another path than the one it is fetched for.
        let deeper = [0, 0, 0, 0, 0, 2, 7];
        let other = section7_below_record(&Section7Body::Split(1), at(&deeper)).unwrap();
        assert!(decode_section7_below(&other, at(&path)).is_err());
        assert!(
            decode_section7_below(&rec, at(&[0])).is_err(),
            "above its bucket"
        );
        assert!(decode_section7_below(&rec, FLAT).is_err(), "no path");
        // A section-7 group's own split has two children in the mainnet cut.
        let wide = StorageChunk::Section7(vec![Section7Group {
            prefix: 1,
            body: Section7Body::Split(0b100),
        }]);
        assert!(wide.encode(of).is_err());
        // The chunk builder checks what it builds, and sizes count the part byte.
        let g = section7_group_bytes(&Section7Group {
            prefix: 2,
            body: Section7Body::Split(1),
        })
        .unwrap();
        let rec = storage_chunk_record(of, std::slice::from_ref(&g)).unwrap();
        assert_eq!(rec.len(), storage_chunk_size([g.len()]));
        assert!(
            storage_chunk_record(of, &[g.clone(), g]).is_err(),
            "a group twice"
        );
    }

    #[test]
    fn contract_sections_round_trip() {
        // b = 6, D = 2: section 0 keyed by 6 bits, sections 1 and 2 by 0 and 4 bits.
        let k = key(&[0xb, 0x4], 1);
        let buckets = StorageChunk::Buckets(vec![
            StorageBucketGroup {
                prefix: 0b101101,
                entry: StorageBucketEntry::Diff(vec![(k, U256::ZERO)]),
            },
            StorageBucketGroup {
                prefix: 0b101110,
                entry: StorageBucketEntry::Nodes(vec![
                    (vec![0xc0; 40], 0b101),
                    (vec![], 0),
                    (vec![], 0),
                    (vec![0xc1; 40], 0),
                ]),
            },
            StorageBucketGroup {
                prefix: 0b101111,
                entry: StorageBucketEntry::Complete(vec![(key(&[0xb, 0xc], 0), U256::from(1u64))]),
            },
        ]);
        let of = ChunkOf::Contract {
            b: 6,
            t: 0,
            i: 0,
            m: 1,
        };
        let rec = buckets.encode(of).unwrap();
        assert_eq!(rec[5], 1, "part 1");
        assert_eq!(StorageChunk::decode(&rec, of).unwrap(), buckets);
        let all_empty = StorageChunk::Buckets(vec![StorageBucketGroup {
            prefix: 0,
            entry: StorageBucketEntry::Nodes(vec![(vec![], 0); 4]),
        }]);
        assert!(all_empty.encode(of).is_err(), "an empty bucket is form 2");
        let empty_with_children = StorageChunk::Buckets(vec![StorageBucketGroup {
            prefix: 0,
            entry: StorageBucketEntry::Nodes(vec![
                (vec![], 1),
                (vec![], 0),
                (vec![], 0),
                (vec![], 0),
            ]),
        }]);
        assert!(empty_with_children.encode(of).is_err());
        let wrong_bucket = StorageChunk::Buckets(vec![StorageBucketGroup {
            prefix: 0,
            entry: StorageBucketEntry::Diff(vec![(k, U256::from(1u64))]),
        }]);
        assert!(wrong_bucket.encode(of).is_err());

        let hashes = StorageChunk::Hashes(vec![HashGroup {
            parent: 0xb,
            children: vec![(4, B256::repeat_byte(9)), (5, B256::ZERO)],
        }]);
        let of2 = ChunkOf::Contract {
            b: 6,
            t: 2,
            i: 0,
            m: 1,
        };
        assert_eq!(
            StorageChunk::decode(&hashes.encode(of2).unwrap(), of2).unwrap(),
            hashes
        );
        // Section 1 has the root alone (group key 0), section 3 does not exist at D = 2.
        let of1 = ChunkOf::Contract {
            b: 6,
            t: 1,
            i: 0,
            m: 1,
        };
        assert!(hashes.encode(of1).is_err());
        assert!(
            hashes
                .encode(ChunkOf::Contract {
                    b: 6,
                    t: 3,
                    i: 0,
                    m: 1
                })
                .is_err()
        );
        assert_eq!(contract_group_bits(28, 7).unwrap(), 24);
        assert!(contract_group_bits(0, 1).is_err());
    }

    #[test]
    fn storage_slice_nodes_round_trip() {
        let path = vec![0xb, 0x4, 0x1];
        for body in [
            StorageSliceNodeBody::Slots(vec![(key(&path, 3), U256::from(2u64))]),
            StorageSliceNodeBody::Node(vec![0xc0; 40], 0b11),
        ] {
            let n = StorageSliceNode {
                path: path.clone(),
                body,
            };
            assert_eq!(StorageSliceNode::decode(&n.encode().unwrap()).unwrap(), n);
        }
        for bad in [
            StorageSliceNode {
                path: path.clone(),
                body: StorageSliceNodeBody::Slots(vec![]),
            },
            StorageSliceNode {
                path: path.clone(),
                body: StorageSliceNodeBody::Slots(vec![(key(&[0xc], 0), U256::from(1u64))]),
            },
            StorageSliceNode {
                path: path.clone(),
                body: StorageSliceNodeBody::Node(vec![], 0),
            },
            StorageSliceNode {
                path: vec![],
                body: StorageSliceNodeBody::Node(vec![1], 0),
            },
            StorageSliceNode {
                path: vec![16],
                body: StorageSliceNodeBody::Node(vec![1], 0),
            },
        ] {
            assert!(bad.encode().is_err(), "{bad:?}");
        }
    }
}
