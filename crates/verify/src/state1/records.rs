//! state1's records and identifiers (docs/state1.md, *Identifiers* and *Record formats*).

use super::account::Account;
use crate::format::{Reader, header};
use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};

pub const KIND_ORIGIN: u8 = 21;
pub const KIND_HEAD: u8 = 22;
pub const KIND_CROWN: u8 = 23;
pub const KIND_PATH: u8 = 24;
pub const KIND_BUCKET: u8 = 25;
pub const KIND_NODE: u8 = 26;

/// The largest record: a SOC's payload.
pub const MAX_RECORD: usize = 4096;

/// How the trie is cut into records, as the head record names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// 2^23 buckets, a crown of the depth-2 hashes, path records down to depth 5.
    Mainnet,
    /// One bucket for the whole trie.
    Flat,
}

impl Cut {
    /// `(bucket_bits, crown_depth, path_depth)`.
    pub fn depths(self) -> (u8, u8, u8) {
        match self {
            Self::Mainnet => (23, 2, 5),
            Self::Flat => (0, 0, 0),
        }
    }

    pub(crate) fn from_depths(d: (u8, u8, u8)) -> Result<Self> {
        match d {
            (23, 2, 5) => Ok(Self::Mainnet),
            (0, 0, 0) => Ok(Self::Flat),
            _ => bail!("state1: unknown cut {d:?}"),
        }
    }
}

/// The identifiers of a dataset's records: `keccak256` of the ASCII names.
pub mod id {
    use super::*;

    fn named(s: String) -> B256 {
        keccak256(s.as_bytes())
    }

    pub fn origin(chain: u64) -> B256 {
        named(format!("eth:{chain}:state1:origin"))
    }

    pub fn head(chain: u64, block_hash: &B256) -> B256 {
        named(format!("eth:{chain}:state1:head:{block_hash:#x}"))
    }

    pub fn crown(chain: u64, s: u64, part: u8) -> B256 {
        named(format!("eth:{chain}:state1:{s}:crown:{part}"))
    }

    pub fn path(chain: u64, s: u64, prefix: u32) -> B256 {
        named(format!("eth:{chain}:state1:{s}:path:{prefix}"))
    }

    pub fn bucket(chain: u64, s: u64, prefix: u32) -> B256 {
        named(format!("eth:{chain}:state1:{s}:bucket:{prefix}"))
    }

    /// The node record at a nibble path of 1 to 64 nibbles.
    pub fn node(chain: u64, s: u64, path: &[u8]) -> Result<B256> {
        ensure!(
            (1..=64).contains(&path.len()),
            "state1: node path of {}",
            path.len()
        );
        let hex = path
            .iter()
            .map(|n| {
                char::from_digit(*n as u32, 16)
                    .ok_or_else(|| anyhow::anyhow!("state1: node path not nibbles"))
            })
            .collect::<Result<String>>()?;
        Ok(named(format!("eth:{chain}:state1:{s}:node:{hex}")))
    }
}

pub(crate) fn finish(buf: Vec<u8>) -> Result<Vec<u8>> {
    ensure!(
        buf.len() <= MAX_RECORD,
        "state1: record of {} bytes",
        buf.len()
    );
    Ok(buf)
}

pub(crate) fn reader(buf: &[u8], kind: u8) -> Result<Reader<'_>> {
    ensure!(
        buf.len() <= MAX_RECORD,
        "state1: record of {} bytes",
        buf.len()
    );
    Reader::new(buf, kind)
}

fn u16_(r: &mut Reader) -> Result<u16> {
    Ok(u16::from_be_bytes(r.take(2)?.try_into()?))
}

fn u64_(r: &mut Reader) -> Result<u64> {
    Ok(u64::from_be_bytes(r.take(8)?.try_into()?))
}

pub(crate) fn end(r: &Reader) -> Result<()> {
    ensure!(r.0.is_empty(), "state1: trailing bytes in a record");
    Ok(())
}

pub(crate) fn put_bytes(buf: &mut Vec<u8>, b: &[u8]) -> Result<()> {
    let len = u16::try_from(b.len())?;
    buf.extend(len.to_be_bytes());
    buf.extend(b);
    Ok(())
}

fn bytes<'a>(r: &mut Reader<'a>) -> Result<&'a [u8]> {
    let len = u16_(r)? as usize;
    r.take(len)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub block: u64,
    pub block_hash: B256,
}

impl Origin {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut buf = header(KIND_ORIGIN);
        buf.extend(self.block.to_be_bytes());
        buf.extend(self.block_hash.as_slice());
        finish(buf)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_ORIGIN)?;
        let o = Self {
            block: u64_(&mut r)?,
            block_hash: r.hash()?,
        };
        end(&r)?;
        Ok(o)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub block: u64,
    pub generation_start: u64,
    pub generation_bits: u8,
    pub cut: Cut,
    pub cover: u16,
}

impl Head {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let (b, c, p) = self.cut.depths();
        let mut buf = header(KIND_HEAD);
        buf.extend(self.block.to_be_bytes());
        buf.extend(self.generation_start.to_be_bytes());
        buf.extend([self.generation_bits, b, c, p]);
        buf.extend(self.cover.to_be_bytes());
        // The publisher writes nothing its readers refuse.
        let rec = finish(buf)?;
        Self::decode(&rec)?;
        Ok(rec)
    }

    /// Decodes a head record, refusing what this version cannot read: a generation length
    /// other than 2^0, 2^16 or 2^20, a start off that grid, an unknown cut, a non-zero cover.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_HEAD)?;
        let block = u64_(&mut r)?;
        let generation_start = u64_(&mut r)?;
        let generation_bits = r.u8()?;
        let cut = Cut::from_depths((r.u8()?, r.u8()?, r.u8()?))?;
        let cover = u16_(&mut r)?;
        end(&r)?;
        ensure!(
            matches!(generation_bits, 0 | 16 | 20),
            "state1: generation bits {generation_bits}"
        );
        ensure!(
            generation_start % (1u64 << generation_bits) == 0,
            "state1: generation start {generation_start} off its grid"
        );
        ensure!(cover == 0, "state1: a head with {cover} slices");
        Ok(Self {
            block,
            generation_start,
            generation_bits,
            cut,
            cover,
        })
    }
}

/// The depth-1 nibbles a crown part covers.
pub fn crown_nibbles(part: u8) -> std::ops::Range<usize> {
    let first = 6 * part as usize;
    first..(first + 6).min(16)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crown {
    pub part: u8,
    /// 16 references per depth-1 nibble, in key order; zero for an empty slot.
    pub refs: Vec<B256>,
}

impl Crown {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(self.part <= 2, "state1: crown part {}", self.part);
        ensure!(
            self.refs.len() == 16 * crown_nibbles(self.part).len(),
            "state1: crown size"
        );
        let mut buf = header(KIND_CROWN);
        buf.push(self.part);
        for h in &self.refs {
            buf.extend(h.as_slice());
        }
        finish(buf)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_CROWN)?;
        let part = r.u8()?;
        ensure!(part <= 2, "state1: crown part {part}");
        let refs = (0..16 * crown_nibbles(part).len())
            .map(|_| r.hash())
            .collect::<Result<_>>()?;
        end(&r)?;
        Ok(Self { part, refs })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRec {
    /// The key's first 20 bits.
    pub prefix: u32,
    /// The child references of the branch nodes at depths 2, 3, 4 and 5 on the path.
    pub groups: [[B256; 16]; 4],
}

impl PathRec {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(self.prefix < 1 << 20, "state1: path prefix {}", self.prefix);
        let mut buf = header(KIND_PATH);
        buf.extend(self.prefix.to_be_bytes());
        for h in self.groups.iter().flatten() {
            buf.extend(h.as_slice());
        }
        finish(buf)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_PATH)?;
        let prefix = r.u32()?;
        ensure!(prefix < 1 << 20, "state1: path prefix {prefix}");
        let mut groups = [[B256::ZERO; 16]; 4];
        for h in groups.iter_mut().flatten() {
            *h = r.hash()?;
        }
        end(&r)?;
        Ok(Self { prefix, groups })
    }
}

/// What a bucket or node record holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// Form 0: every account below the record's prefix or path, sorted by key.
    Leaves(Vec<(B256, Account)>),
    /// Form 1: the RLP of the node or nodes at the record's top; empty for an empty slot.
    Nodes(Vec<Vec<u8>>),
}

fn put_leaves(buf: &mut Vec<u8>, accounts: &[(B256, Account)]) -> Result<()> {
    buf.push(0);
    put_accounts(buf, accounts)
}

/// A count, then each account as its key, a length and its slim encoding: the accounts of
/// every leaf form, here and in state1-versions' slices.
pub(crate) fn put_accounts(buf: &mut Vec<u8>, accounts: &[(B256, Account)]) -> Result<()> {
    buf.extend(u16::try_from(accounts.len())?.to_be_bytes());
    for (k, a) in accounts {
        let slim = a.slim_rlp();
        buf.extend(k.as_slice());
        buf.push(u8::try_from(slim.len())?);
        buf.extend(slim);
    }
    Ok(())
}

/// Reads the accounts [`put_accounts`] writes, refusing keys out of order or outside `starts`.
pub(crate) fn leaves(
    r: &mut Reader,
    starts: impl Fn(&B256) -> bool,
) -> Result<Vec<(B256, Account)>> {
    let count = u16_(r)? as usize;
    // A count the record's bytes cannot hold allocates no more than they could.
    let mut out: Vec<(B256, Account)> = Vec::with_capacity(count.min(r.0.len() / 34));
    for _ in 0..count {
        let key = r.hash()?;
        let len = r.u8()? as usize;
        let account = Account::from_slim(r.take(len)?)?;
        ensure!(starts(&key), "state1: key {key} outside its record");
        if let Some((last, _)) = out.last() {
            ensure!(*last < key, "state1: keys out of order");
        }
        out.push((key, account));
    }
    Ok(out)
}

/// The record size of a leaf form with these accounts and `fixed` bytes before the form.
pub fn leaves_size(fixed: usize, accounts: &[(B256, Account)]) -> usize {
    5 + fixed
        + 1
        + 2
        + accounts
            .iter()
            .map(|(_, a)| 33 + a.slim_rlp().len())
            .sum::<usize>()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    /// The key's first 23 bits; 0 in the flat cut.
    pub prefix: u32,
    pub body: Body,
}

/// Whether `key` starts with the 23-bit `prefix`.
pub fn in_bucket(key: &B256, prefix: u32) -> bool {
    (u32::from_be_bytes(key[..4].try_into().unwrap()) >> 9) == prefix
}

impl Bucket {
    pub fn encode(&self, cut: Cut) -> Result<Vec<u8>> {
        let mut buf = header(KIND_BUCKET);
        buf.extend(self.prefix.to_be_bytes());
        match &self.body {
            Body::Leaves(a) => put_leaves(&mut buf, a)?,
            Body::Nodes(n) => {
                ensure!(n.len() == top_nodes(cut), "state1: {} top nodes", n.len());
                buf.push(1);
                for node in n {
                    put_bytes(&mut buf, node)?;
                }
            }
        }
        let rec = finish(buf)?;
        Self::decode(&rec, cut)?;
        Ok(rec)
    }

    pub fn decode(buf: &[u8], cut: Cut) -> Result<Self> {
        let mut r = reader(buf, KIND_BUCKET)?;
        let prefix = r.u32()?;
        match cut {
            Cut::Mainnet => ensure!(prefix < 1 << 23, "state1: bucket prefix {prefix}"),
            Cut::Flat => ensure!(prefix == 0, "state1: flat bucket prefix {prefix}"),
        }
        let body = match r.u8()? {
            0 => Body::Leaves(leaves(&mut r, |k| {
                cut == Cut::Flat || in_bucket(k, prefix)
            })?),
            1 => Body::Nodes(
                (0..top_nodes(cut))
                    .map(|_| bytes(&mut r).map(<[u8]>::to_vec))
                    .collect::<Result<_>>()?,
            ),
            f => bail!("state1: bucket form {f}"),
        };
        end(&r)?;
        Ok(Self { prefix, body })
    }
}

pub(crate) fn top_nodes(cut: Cut) -> usize {
    match cut {
        Cut::Mainnet => 2,
        Cut::Flat => 1,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRec {
    /// The nibble path, 1 to 64 nibbles.
    pub path: Vec<u8>,
    /// Leaves, or exactly one node.
    pub body: Body,
}

/// Whether `key` starts with the nibble `path`.
pub fn under(key: &B256, path: &[u8]) -> bool {
    super::trie::nibbles(key).starts_with(path)
}

impl NodeRec {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            (1..=64).contains(&self.path.len()),
            "state1: node path of {}",
            self.path.len()
        );
        ensure!(
            self.path.iter().all(|n| *n < 16),
            "state1: node path not nibbles"
        );
        let mut buf = header(KIND_NODE);
        put_bytes(&mut buf, &self.path)?;
        match &self.body {
            Body::Leaves(a) => put_leaves(&mut buf, a)?,
            Body::Nodes(n) => {
                ensure!(
                    n.len() == 1 && !n[0].is_empty(),
                    "state1: a node record holds one node"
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
        let mut r = reader(buf, KIND_NODE)?;
        let path = bytes(&mut r)?.to_vec();
        ensure!(
            (1..=64).contains(&path.len()),
            "state1: node path of {}",
            path.len()
        );
        ensure!(
            path.iter().all(|n| *n < 16),
            "state1: node path not nibbles"
        );
        let body = match r.u8()? {
            0 => Body::Leaves(leaves(&mut r, |k| under(k, &path))?),
            1 => {
                let node = bytes(&mut r)?.to_vec();
                ensure!(!node.is_empty(), "state1: empty node in a node record");
                Body::Nodes(vec![node])
            }
            f => bail!("state1: node form {f}"),
        };
        end(&r)?;
        Ok(Self { path, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state1::account::{EMPTY_CODE, EMPTY_ROOT};
    use alloy_primitives::U256;

    fn acct(n: u64) -> Account {
        Account {
            nonce: n,
            balance: U256::from(n * 1000),
            storage_root: EMPTY_ROOT,
            code_hash: EMPTY_CODE,
        }
    }

    #[test]
    fn records_round_trip() {
        let o = Origin {
            block: 7,
            block_hash: B256::repeat_byte(3),
        };
        assert_eq!(Origin::decode(&o.encode().unwrap()).unwrap(), o);
        let h = Head {
            block: 7,
            generation_start: 7,
            generation_bits: 0,
            cut: Cut::Mainnet,
            cover: 0,
        };
        assert_eq!(Head::decode(&h.encode().unwrap()).unwrap(), h);
        for part in 0..3 {
            let c = Crown {
                part,
                refs: vec![B256::repeat_byte(part); 16 * crown_nibbles(part).len()],
            };
            let enc = c.encode().unwrap();
            assert_eq!(enc.len(), 6 + c.refs.len() * 32);
            assert_eq!(Crown::decode(&enc).unwrap(), c);
        }
        let p = PathRec {
            prefix: 0xabcde,
            groups: [[B256::repeat_byte(1); 16]; 4],
        };
        assert_eq!(PathRec::decode(&p.encode().unwrap()).unwrap(), p);
        let mut k = B256::repeat_byte(0x55);
        k.0[..3].copy_from_slice(&[0x12, 0x34, 0x56]);
        let prefix = 0x123456 >> 1;
        let b = Bucket {
            prefix,
            body: Body::Leaves(vec![(k, acct(1))]),
        };
        assert_eq!(
            Bucket::decode(&b.encode(Cut::Mainnet).unwrap(), Cut::Mainnet).unwrap(),
            b
        );
        let s = Bucket {
            prefix,
            body: Body::Nodes(vec![vec![], vec![0xc0]]),
        };
        assert_eq!(
            Bucket::decode(&s.encode(Cut::Mainnet).unwrap(), Cut::Mainnet).unwrap(),
            s
        );
        let n = NodeRec {
            path: vec![1, 2, 3],
            body: Body::Nodes(vec![vec![0xc1, 0x01]]),
        };
        assert_eq!(NodeRec::decode(&n.encode().unwrap()).unwrap(), n);
    }

    /// A head record, valid, with byte `at` set to `v`.
    fn head_with(at: usize, v: u8) -> Vec<u8> {
        let h = Head {
            block: 1 << 16,
            generation_start: 1 << 16,
            generation_bits: 16,
            cut: Cut::Mainnet,
            cover: 0,
        };
        let mut buf = h.encode().unwrap();
        buf[at] = v;
        buf
    }

    fn raw_bucket(prefix: u32, accounts: &[(B256, Account)]) -> Vec<u8> {
        let mut buf = header(KIND_BUCKET);
        buf.extend(prefix.to_be_bytes());
        put_leaves(&mut buf, accounts).unwrap();
        buf
    }

    fn raw_node(path: &[u8], accounts: &[(B256, Account)]) -> Vec<u8> {
        let mut buf = header(KIND_NODE);
        put_bytes(&mut buf, path).unwrap();
        put_leaves(&mut buf, accounts).unwrap();
        buf
    }

    #[test]
    fn decoders_refuse_what_the_spec_refuses() {
        // Head: generation bits 1 and 17, a start off the 2^16 grid, a cover, a cut.
        assert!(Head::decode(&head_with(5, 0)).is_ok());
        assert!(Head::decode(&head_with(21, 1)).is_err());
        assert!(Head::decode(&head_with(21, 17)).is_err());
        assert!(
            Head::decode(&head_with(20, 1)).is_err(),
            "start off the grid"
        );
        assert!(Head::decode(&head_with(26, 1)).is_err(), "a cover");
        assert!(Head::decode(&head_with(22, 22)).is_err(), "cut (22, 2, 5)");
        let mut trailing = Origin {
            block: 1,
            block_hash: B256::ZERO,
        }
        .encode()
        .unwrap();
        trailing.push(0);
        assert!(Origin::decode(&trailing).is_err());
        // Leaves: a key outside the bucket or the node's path, keys out of order.
        let k = |b: u8| B256::with_last_byte(b);
        assert!(Bucket::decode(&raw_bucket(0, &[(k(1), acct(1))]), Cut::Mainnet).is_ok());
        assert!(Bucket::decode(&raw_bucket(1, &[(k(1), acct(1))]), Cut::Mainnet).is_err());
        assert!(Bucket::decode(&raw_bucket(1 << 23, &[]), Cut::Mainnet).is_err());
        assert!(Bucket::decode(&raw_bucket(1, &[]), Cut::Flat).is_err());
        let unsorted = [(k(2), acct(1)), (k(1), acct(2))];
        assert!(Bucket::decode(&raw_bucket(0, &unsorted), Cut::Mainnet).is_err());
        assert!(NodeRec::decode(&raw_node(&[0], &unsorted)).is_err());
        assert!(NodeRec::decode(&raw_node(&[1], &[(k(1), acct(1))])).is_err());
        assert!(NodeRec::decode(&raw_node(&[], &[])).is_err());
        assert!(NodeRec::decode(&raw_node(&[16], &[])).is_err());
        // A count its bytes cannot hold.
        let mut short = raw_bucket(0, &[]);
        let n = short.len();
        short[n - 2..].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(Bucket::decode(&short, Cut::Mainnet).is_err());
    }

    #[test]
    fn encoders_refuse_what_decoders_refuse() {
        let bad_head = Head {
            block: 5,
            generation_start: 5,
            generation_bits: 16,
            cut: Cut::Flat,
            cover: 0,
        };
        assert!(bad_head.encode().is_err());
        let k = |b: u8| B256::with_last_byte(b);
        assert!(
            Bucket {
                prefix: 1,
                body: Body::Leaves(vec![(k(1), acct(1))])
            }
            .encode(Cut::Mainnet)
            .is_err()
        );
        assert!(
            NodeRec {
                path: vec![1],
                body: Body::Leaves(vec![(k(1), acct(1))])
            }
            .encode()
            .is_err()
        );
        assert!(
            NodeRec {
                path: vec![],
                body: Body::Leaves(vec![])
            }
            .encode()
            .is_err()
        );
        assert!(id::node(1, 1, &[16]).is_err());
        assert!(id::node(1, 1, &[]).is_err());
        // Too large for a chunk.
        let many: Vec<_> = (0..120u64)
            .map(|i| (B256::left_padding_from(&i.to_be_bytes()), acct(i)))
            .collect();
        assert!(
            Bucket {
                prefix: 0,
                body: Body::Leaves(many)
            }
            .encode(Cut::Flat)
            .is_err()
        );
    }

    #[test]
    fn identifiers_are_the_spec_strings() {
        assert_eq!(id::origin(1), keccak256(b"eth:1:state1:origin"));
        assert_eq!(id::bucket(1, 99, 5), keccak256(b"eth:1:state1:99:bucket:5"));
        assert_eq!(
            id::node(1, 99, &[0, 10, 15]).unwrap(),
            keccak256(b"eth:1:state1:99:node:0af")
        );
        let h = B256::repeat_byte(0xab);
        assert_eq!(
            id::head(1, &h),
            keccak256(format!("eth:1:state1:head:0x{}", "ab".repeat(32)))
        );
    }
}
