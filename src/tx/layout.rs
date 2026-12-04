//! `tx1` on Swarm: identifiers and the binary records of the transaction-hash index
//! (`docs/tx-index.md`, "Identifiers" and "Record formats").
//!
//! Units, slice grid, bucket target, page size, varints and the head record are addr1's
//! (`addr::layout`). Encodings are canonical, and decoders reject what an encoder would not
//! produce as far as one record or page shows it: non-shortest varints, records not
//! ascending in bucket order, a block outside the slice, an inline bucket that should have been
//! paged, empty paged counts, non-zero padding.

use alloy::primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};

use crate::addr::layout::{
    L_MAX, PAGE_SIZE, UNIT_BLOCKS, first_block, get_varint, last_block, put_varint, varint_len,
};
use crate::layout::{Reader, Writer};

const KIND_SLICE: u8 = 9;
const KIND_BUCKET: u8 = 10;

// The identifiers are used by the publisher (the follower, M1) and the reader against Bee,
// which come in later parts of M3.

#[cfg_attr(not(test), allow(dead_code))]
pub fn slice_id(chain_id: u64, level: u8, index: u32) -> B256 {
    keccak256(format!("eth:{chain_id}:tx1:slice:{level}:{index}"))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn bucket_id(chain_id: u64, level: u8, index: u32, bucket: u32) -> B256 {
    keccak256(format!(
        "eth:{chain_id}:tx1:bucket:{level}:{index}:{bucket}"
    ))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn head_topic(chain_id: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:tx1:head"))
}

/// Head feed update `n` (Bee's sequence-feed identifier scheme, as addr1's).
#[cfg_attr(not(test), allow(dead_code))]
pub fn head_id(chain_id: u64, n: u64) -> B256 {
    let mut buf = [0u8; 40];
    buf[..32].copy_from_slice(head_topic(chain_id).as_slice());
    buf[32..].copy_from_slice(&n.to_be_bytes());
    keccak256(buf)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn origin_id(chain_id: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:tx1:origin"))
}

/// Fingerprint of transaction hash `t`: `t[4..12]`.
pub fn fingerprint(t: &B256) -> [u8; 8] {
    t[4..12].try_into().unwrap()
}

/// One transaction record: a fingerprint and where the transaction is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TxRecord {
    pub fp: [u8; 8],
    pub block: u64,
    pub position: u32,
}

impl TxRecord {
    /// Encodes the record of a slice whose first block is `base`.
    pub fn encode(&self, out: &mut Vec<u8>, base: u64) {
        out.extend_from_slice(&self.fp);
        put_varint(out, self.block - base);
        put_varint(out, self.position as u64);
    }

    pub fn encoded_len(block: u64, position: u32, base: u64) -> usize {
        8 + varint_len(block - base) + varint_len(position as u64)
    }

    /// Decodes a record of a slice whose blocks are `base..=last`.
    pub fn decode(buf: &mut &[u8], base: u64, last: u64) -> Result<Self> {
        ensure!(buf.len() >= 8, "transaction record truncated");
        let fp: [u8; 8] = buf[..8].try_into()?;
        *buf = &buf[8..];
        let delta = get_varint(buf)?;
        ensure!(
            delta <= last - base,
            "transaction record in block {base} + {delta}, after the slice's last block {last}"
        );
        let position = get_varint(buf)?;
        let position = u32::try_from(position)
            .map_err(|_| anyhow::anyhow!("transaction position {position} above u32"))?;
        Ok(Self {
            fp,
            block: base + delta,
            position,
        })
    }
}

/// Records must be strictly ascending by (fingerprint, block, position): the bucket order,
/// in which no two records are equal (a block has one transaction at each position).
fn check_order(records: &[TxRecord]) -> Result<()> {
    ensure!(
        records.windows(2).all(|w| w[0] < w[1]),
        "transaction records not strictly ascending by (fingerprint, block, position)"
    );
    Ok(())
}

/// A slice can start at a unit boundary inside its own units (the index's first block).
fn valid_first_block(level: u8, index: u32, first: u64) -> bool {
    first.is_multiple_of(UNIT_BLOCKS)
        && (first_block(level, index)..=last_block(level, index)).contains(&first)
}

/// Descriptor of slice `(level, index)` (kind 9, 106 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxSliceRecord {
    pub level: u8,
    pub index: u32,
    /// The first block the slice holds: its grid start, or the index's first block for the
    /// slice the start of an index from a later unit falls into.
    pub first_block: u64,
    pub last_block_hash: B256,
    pub bucket_count: u32,
    pub transactions: u64,
    pub buckets_root: B256,
}

impl TxSliceRecord {
    // Format constant, checked by the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const LEN: usize = 106;

    pub fn last_block(&self) -> u64 {
        last_block(self.level, self.index)
    }

    pub fn encode(&self) -> Vec<u8> {
        assert!(
            valid_first_block(self.level, self.index, self.first_block),
            "slice ({}, {}) cannot start at block {}",
            self.level,
            self.index,
            self.first_block
        );
        let mut w = Writer::new(KIND_SLICE);
        w.u32(UNIT_BLOCKS as u32);
        w.u8(self.level);
        w.u32(self.index);
        w.u64(self.first_block);
        w.u64(self.last_block());
        w.hash(&self.last_block_hash);
        w.u32(self.bucket_count);
        w.u64(self.transactions);
        w.hash(&self.buckets_root);
        w.0
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_SLICE)?;
        let unit = r.u32()?;
        ensure!(
            unit as u64 == UNIT_BLOCKS,
            "slice unit is {unit} blocks, not {UNIT_BLOCKS}"
        );
        let level = r.u8()?;
        ensure!(level <= L_MAX, "slice level {level} above {L_MAX}");
        let index = r.u32()?;
        let (first, last) = (r.u64()?, r.u64()?);
        ensure!(
            valid_first_block(level, index, first) && last == last_block(level, index),
            "slice ({level}, {index}) states blocks {first}..={last}"
        );
        let rec = Self {
            level,
            index,
            first_block: first,
            last_block_hash: r.hash()?,
            bucket_count: r.u32()?,
            transactions: r.u64()?,
            buckets_root: r.hash()?,
        };
        ensure!(rec.bucket_count >= 1, "slice without buckets");
        r.finish()?;
        Ok(rec)
    }
}

/// What a bucket holds: its records, or the reference of the pages file with them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxBucketBody {
    Inline(Vec<TxRecord>),
    Paged {
        count: u32,
        pages: u32,
        pages_ref: B256,
    },
}

/// Bucket `bucket` of slice `(level, index)` (kind 10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxBucketRecord {
    pub level: u8,
    pub index: u32,
    pub bucket: u32,
    /// The slice's first block (its descriptor's `first_block`): the base of the block
    /// deltas. Not part of the encoding.
    pub base: u64,
    pub body: TxBucketBody,
}

impl TxBucketRecord {
    /// Header size of an inline bucket (`MAGIC ‖ VERSION ‖ kind ‖ level ‖ index ‖ bucket ‖
    /// paged ‖ count`).
    pub const INLINE_HEADER: usize = 19;

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new(KIND_BUCKET);
        w.u8(self.level);
        w.u32(self.index);
        w.u32(self.bucket);
        match &self.body {
            TxBucketBody::Inline(records) => {
                w.u8(0);
                w.u32(u32::try_from(records.len()).expect("more than 2^32 records"));
                for rec in records {
                    rec.encode(&mut w.0, self.base);
                }
            }
            TxBucketBody::Paged {
                count,
                pages,
                pages_ref,
            } => {
                w.u8(1);
                w.u32(*count);
                w.u32(*pages);
                w.hash(pages_ref);
            }
        }
        w.0
    }

    /// Decodes a bucket of a slice whose first block is `base` (from its descriptor).
    pub fn decode(buf: &[u8], base: u64) -> Result<Self> {
        ensure!(
            buf.len() <= PAGE_SIZE,
            "bucket of {} bytes (should have been paged)",
            buf.len()
        );
        let mut r = Reader::new(buf, KIND_BUCKET)?;
        let level = r.u8()?;
        ensure!(level <= L_MAX, "bucket level {level} above {L_MAX}");
        let index = r.u32()?;
        let bucket = r.u32()?;
        ensure!(
            valid_first_block(level, index, base),
            "bucket of slice ({level}, {index}) decoded from block {base}"
        );
        let last = last_block(level, index);
        let body = match r.u8()? {
            0 => {
                let count = r.u32()?;
                let mut rest = r.0;
                let records = (0..count)
                    .map(|_| TxRecord::decode(&mut rest, base, last))
                    .collect::<Result<Vec<_>>>()?;
                r.0 = rest;
                check_order(&records)?;
                TxBucketBody::Inline(records)
            }
            1 => {
                let (count, pages) = (r.u32()?, r.u32()?);
                ensure!(
                    count > 0 && pages > 0,
                    "paged bucket without records or pages"
                );
                ensure!(
                    pages <= count,
                    "paged bucket with {pages} pages for {count} records"
                );
                TxBucketBody::Paged {
                    count,
                    pages,
                    pages_ref: r.hash()?,
                }
            }
            p => bail!("bucket paged flag {p}"),
        };
        r.finish()?;
        Ok(Self {
            level,
            index,
            bucket,
            base,
            body,
        })
    }
}

/// A bucket pages file: records in pages of `count (u16) ‖ records`, filled greedily in bucket
/// order, each page but the last zero-padded to [`PAGE_SIZE`].
pub fn pages_file(records: &[TxRecord], base: u64) -> Vec<u8> {
    let mut file = Vec::new();
    let mut body = Vec::new();
    let mut count = 0u16;
    let flush = |file: &mut Vec<u8>, body: &[u8], count: u16, last: bool| {
        let start = file.len();
        file.extend(count.to_be_bytes());
        file.extend_from_slice(body);
        if !last {
            file.resize(start + PAGE_SIZE, 0);
        }
    };
    let mut enc = Vec::new();
    for rec in records {
        enc.clear();
        rec.encode(&mut enc, base);
        if count > 0 && 2 + body.len() + enc.len() > PAGE_SIZE {
            flush(&mut file, &body, count, false);
            body.clear();
            count = 0;
        }
        body.extend_from_slice(&enc);
        count += 1;
    }
    if count > 0 {
        flush(&mut file, &body, count, true);
    }
    file
}

/// Decodes one page of a bucket pages file of a slice whose blocks are `base..=last`.
pub fn decode_page(page: &[u8], base: u64, last: u64) -> Result<Vec<TxRecord>> {
    ensure!(page.len() <= PAGE_SIZE, "page of {} bytes", page.len());
    ensure!(page.len() >= 2, "bucket page truncated");
    let count = u16::from_be_bytes([page[0], page[1]]);
    ensure!(count > 0, "empty bucket page");
    let mut rest = &page[2..];
    let records = (0..count)
        .map(|_| TxRecord::decode(&mut rest, base, last))
        .collect::<Result<Vec<_>>>()?;
    check_order(&records)?;
    if !rest.is_empty() {
        ensure!(
            page.len() == PAGE_SIZE && rest.iter().all(|b| *b == 0),
            "page has trailing bytes that are not padding"
        );
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_namespaced() {
        assert_eq!(slice_id(1, 3, 7), keccak256("eth:1:tx1:slice:3:7"),);
        assert_eq!(bucket_id(1, 0, 2, 5), keccak256("eth:1:tx1:bucket:0:2:5"));
        assert_eq!(origin_id(100), keccak256("eth:100:tx1:origin"));
        assert_ne!(head_id(1, 0), crate::addr::layout::head_id(1, 0));
        let mut pre = head_topic(1).to_vec();
        pre.extend(9u64.to_be_bytes());
        assert_eq!(head_id(1, 9), keccak256(pre));
    }

    #[test]
    fn slice_record_round_trips_and_checks_its_blocks() {
        let rec = TxSliceRecord {
            level: 2,
            index: 4,
            first_block: first_block(2, 4) + 64,
            last_block_hash: B256::repeat_byte(3),
            bucket_count: 7,
            transactions: 1234,
            buckets_root: B256::repeat_byte(9),
        };
        let enc = rec.encode();
        assert_eq!(enc.len(), TxSliceRecord::LEN);
        assert_eq!(&enc[..5], b"E2S\x01\x09");
        assert_eq!(TxSliceRecord::decode(&enc).unwrap(), rec);
        let mut bad = enc.clone();
        bad[14..22].copy_from_slice(&(first_block(2, 4) + 1).to_be_bytes());
        assert!(
            TxSliceRecord::decode(&bad).is_err(),
            "first block off a unit"
        );
        let mut zero = rec.clone();
        zero.bucket_count = 0;
        assert!(TxSliceRecord::decode(&zero.encode()).is_err());
    }

    #[test]
    fn records_reject_blocks_outside_the_slice_and_long_varints() {
        let base = first_block(0, 10);
        let last = last_block(0, 10);
        let rec = TxRecord {
            fp: [1; 8],
            block: last,
            position: 300,
        };
        let mut enc = Vec::new();
        rec.encode(&mut enc, base);
        assert_eq!(enc.len(), TxRecord::encoded_len(last, 300, base));
        assert_eq!(TxRecord::decode(&mut &enc[..], base, last).unwrap(), rec);
        assert!(TxRecord::decode(&mut &enc[..], base, last - 1).is_err());
        let mut long = [1u8; 8].to_vec();
        long.extend([0x80, 0x00, 0x00]); // delta 0 in two bytes
        assert!(TxRecord::decode(&mut &long[..], base, last).is_err());
    }

    #[test]
    fn buckets_check_order_and_size() {
        let base = first_block(1, 0);
        let rec = |fp: u8, position: u32| TxRecord {
            fp: [fp; 8],
            block: base + 3,
            position,
        };
        let b = TxBucketRecord {
            level: 1,
            index: 0,
            bucket: 2,
            base,
            body: TxBucketBody::Inline(vec![rec(1, 0), rec(1, 2), rec(5, 1)]),
        };
        let enc = b.encode();
        assert_eq!(&enc[..5], b"E2S\x01\x0a");
        assert_eq!(TxBucketRecord::decode(&enc, base).unwrap(), b);
        let unsorted = TxBucketRecord {
            body: TxBucketBody::Inline(vec![rec(1, 2), rec(1, 0)]),
            ..b.clone()
        };
        assert!(TxBucketRecord::decode(&unsorted.encode(), base).is_err());
        let paged = TxBucketRecord {
            body: TxBucketBody::Paged {
                count: 3,
                pages: 1,
                pages_ref: B256::repeat_byte(4),
            },
            ..b
        };
        assert_eq!(
            TxBucketRecord::decode(&paged.encode(), base).unwrap(),
            paged
        );
    }

    #[test]
    fn pages_fill_greedily_and_pad() {
        let base = 0;
        let records: Vec<TxRecord> = (0..800u32)
            .map(|i| TxRecord {
                fp: (i as u64).to_be_bytes(),
                block: (i % 64) as u64,
                position: i,
            })
            .collect();
        let file = pages_file(&records, base);
        let pages: Vec<&[u8]> = file.chunks(PAGE_SIZE).collect();
        assert!(pages.len() > 1);
        let mut back = Vec::new();
        for p in &pages {
            back.extend(decode_page(p, base, 63).unwrap());
        }
        assert_eq!(back, records);
        let mut dirty = pages[0].to_vec();
        *dirty.last_mut().unwrap() = 1;
        assert!(decode_page(&dirty, base, 63).is_err());
    }
}
