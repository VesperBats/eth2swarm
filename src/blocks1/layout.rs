//! `blocks1` on Swarm: identifiers and records (`docs/blocks1.md`, "Identifiers" and "Record
//! formats").
//!
//! Records use the block store's encoder (`crate::layout`): `"E2S" ‖ 0x01 ‖ kind`, then
//! big-endian fields. Decoders refuse trailing bytes and anchor kinds this build does not
//! verify yet (the accumulator and historical roots, specified but not built). Every record
//! is a write-once SOC, so each encoder runs the checks its decoder runs (`validate`) and
//! refuses to write what no reader would accept.

use alloy::consensus::Header;
use alloy::primitives::{B256, keccak256};
use alloy::rlp::{Decodable, Encodable};
use anyhow::{Context, Result, bail, ensure};

use crate::layout::{Reader, Writer};

const KIND_HEADER: u8 = 11;
const KIND_ORIGIN: u8 = 12;
const KIND_GROUP: u8 = 13;
const KIND_PERIOD: u8 = 14;
const KIND_END: u8 = 15;

/// Blocks per group file.
pub const GROUP_BLOCKS: u64 = 64;

pub fn header_id(chain_id: u64, number: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:blocks1:hdr:{number}"))
}

pub fn origin_id(chain_id: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:blocks1:origin"))
}

pub fn group_id(chain_id: u64, group: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:blocks1:group:{group}"))
}

pub fn period_id(chain_id: u64, period: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:blocks1:period:{period}"))
}

pub fn end_id(chain_id: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:blocks1:end"))
}

/// What a header is verified against, by era (`docs/blocks1.md`, "Anchors").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// Before the Merge: Portal's historical hashes accumulator (specified, not built).
    Accumulator = 1,
    /// The Merge to Capella: the frozen `historical_roots` (specified, not built).
    HistoricalRoots = 2,
    /// Capella onwards: `historical_summaries`.
    HistoricalSummaries = 3,
}

impl Anchor {
    fn decode(v: u8) -> Result<Self> {
        let anchor = match v {
            1 => Self::Accumulator,
            2 => Self::HistoricalRoots,
            3 => Self::HistoricalSummaries,
            _ => bail!("unknown anchor kind {v}"),
        };
        anchor.check_supported()?;
        Ok(anchor)
    }

    /// Kinds 1 and 2 carry proof fields this build does not encode or verify yet.
    fn check_supported(self) -> Result<()> {
        ensure!(
            self == Self::HistoricalSummaries,
            "anchor kind {} is specified but not supported by this build",
            self as u8
        );
        Ok(())
    }
}

/// Block `n`'s record: the header and where its body and receipts are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderRecord {
    pub anchor: Anchor,
    /// Canonical RLP of the header; its keccak256 is the block hash.
    pub header_rlp: Vec<u8>,
    pub body_ref: B256,
    pub receipts_ref: B256,
}

impl HeaderRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut w = Writer::new(KIND_HEADER);
        w.u8(self.anchor as u8);
        w.bytes(&self.header_rlp);
        w.hash(&self.body_ref);
        w.hash(&self.receipts_ref);
        Ok(w.0)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_HEADER)?;
        let rec = Self {
            anchor: Anchor::decode(r.u8()?)?,
            header_rlp: r.bytes()?,
            body_ref: r.hash()?,
            receipts_ref: r.hash()?,
        };
        r.finish()?;
        rec.validate()?;
        Ok(rec)
    }

    fn validate(&self) -> Result<()> {
        self.anchor.check_supported()?;
        ensure!(
            self.header_rlp.len() <= u16::MAX as usize,
            "header RLP of {} bytes",
            self.header_rlp.len()
        );
        Ok(())
    }

    /// The header of block `n`, as the record fetched under `hdr:<n>` holds it: refused
    /// unless the RLP is canonical and the header's own number is `n` (`docs/blocks1.md`,
    /// "Reading a header", step 1). Nothing else ties the record to `n`.
    pub fn header(&self, n: u64) -> Result<Header> {
        let header = Header::decode(&mut self.header_rlp.as_slice()).context("decoding header")?;
        let mut canonical = Vec::with_capacity(self.header_rlp.len());
        header.encode(&mut canonical);
        ensure!(canonical == self.header_rlp, "header RLP is not canonical");
        ensure!(
            header.number == n,
            "record hdr:{n} holds the header of block {}",
            header.number
        );
        Ok(header)
    }
}

/// The dataset's first block, fixed for its life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginRecord {
    pub first_block: u64,
    pub first_block_hash: B256,
}

impl OriginRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new(KIND_ORIGIN);
        w.u64(self.first_block);
        w.hash(&self.first_block_hash);
        Ok(w.0)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_ORIGIN)?;
        let rec = Self {
            first_block: r.u64()?,
            first_block_hash: r.hash()?,
        };
        r.finish()?;
        Ok(rec)
    }
}

/// The headers of a complete group, for the parent-hash walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRecord {
    /// `max(64·g, origin first_block)`.
    pub first_block: u64,
    /// Headers in the file: 64, fewer only in the dataset's first group.
    pub count: u8,
    /// Swarm reference of the concatenated header RLPs, oldest first.
    pub headers_ref: B256,
}

impl GroupRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut w = Writer::new(KIND_GROUP);
        w.u64(self.first_block);
        w.u8(self.count);
        w.hash(&self.headers_ref);
        Ok(w.0)
    }

    /// The record of group `group`: refused if it describes another.
    pub fn decode(buf: &[u8], group: u64) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_GROUP)?;
        let rec = Self {
            first_block: r.u64()?,
            count: r.u8()?,
            headers_ref: r.hash()?,
        };
        r.finish()?;
        rec.validate()?;
        ensure!(
            rec.first_block / GROUP_BLOCKS == group,
            "group {group}'s record starts at block {}",
            rec.first_block
        );
        Ok(rec)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=GROUP_BLOCKS).contains(&(self.count as u64)),
            "group of {} headers",
            self.count
        );
        ensure!(
            self.first_block % GROUP_BLOCKS + self.count as u64 == GROUP_BLOCKS,
            "group from block {} with {} headers does not end on a group boundary",
            self.first_block,
            self.count
        );
        Ok(())
    }
}

/// A closed period: where its proofs file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodRecord {
    pub anchor: Anchor,
    pub period: u64,
    /// First and last execution block of the period that the dataset holds.
    pub first_block: u64,
    pub last_block: u64,
    pub proofs_ref: B256,
}

impl PeriodRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut w = Writer::new(KIND_PERIOD);
        w.u8(self.anchor as u8);
        w.u64(self.period);
        w.u64(self.first_block);
        w.u64(self.last_block);
        w.hash(&self.proofs_ref);
        Ok(w.0)
    }

    /// The record of period `period`: refused if it describes another.
    pub fn decode(buf: &[u8], period: u64) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_PERIOD)?;
        let rec = Self {
            anchor: Anchor::decode(r.u8()?)?,
            period: r.u64()?,
            first_block: r.u64()?,
            last_block: r.u64()?,
            proofs_ref: r.hash()?,
        };
        r.finish()?;
        rec.validate()?;
        ensure!(
            rec.period == period,
            "period {period}'s record describes period {}",
            rec.period
        );
        Ok(rec)
    }

    fn validate(&self) -> Result<()> {
        self.anchor.check_supported()?;
        ensure!(
            self.first_block <= self.last_block,
            "period {} from block {} to {}",
            self.period,
            self.first_block,
            self.last_block
        );
        Ok(())
    }
}

/// The dataset's last block, written once when the follower stops for good
/// (`docs/blocks1.md`, "`EndRecord` (kind 15)").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndRecord {
    pub last_block: u64,
    pub last_block_hash: B256,
    /// The epoch `e` whose `lc1` record `finality:<e>` finalizes `last_block`.
    pub finality_epoch: u64,
}

impl EndRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new(KIND_END);
        w.u64(self.last_block);
        w.hash(&self.last_block_hash);
        w.u64(self.finality_epoch);
        Ok(w.0)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_END)?;
        let rec = Self {
            last_block: r.u64()?,
            last_block_hash: r.hash()?,
            finality_epoch: r.u64()?,
        };
        r.finish()?;
        Ok(rec)
    }

    /// Checks the record against the finalized execution block (number, hash) that the
    /// light client verified from `finality:<finality_epoch>`: the last block's hash comes
    /// from the light client, never from the record alone.
    pub fn check_finalized(&self, number: u64, hash: B256) -> Result<()> {
        ensure!(
            number == self.last_block && hash == self.last_block_hash,
            "end record names block {} ({}), but finality:{} finalizes block {number} ({hash})",
            self.last_block,
            self.last_block_hash,
            self.finality_epoch
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_roundtrip() {
        let h = HeaderRecord {
            anchor: Anchor::HistoricalSummaries,
            header_rlp: vec![0xf9, 2, 0x10, 7],
            body_ref: keccak256(b"body"),
            receipts_ref: keccak256(b"receipts"),
        };
        assert_eq!(HeaderRecord::decode(&h.encode().unwrap()).unwrap(), h);

        let o = OriginRecord {
            first_block: 24_000_000,
            first_block_hash: keccak256(b"first"),
        };
        assert_eq!(OriginRecord::decode(&o.encode().unwrap()).unwrap(), o);
        assert!(HeaderRecord::decode(&o.encode().unwrap()).is_err());

        let g = GroupRecord {
            first_block: 24_000_000,
            count: 64,
            headers_ref: keccak256(b"headers"),
        };
        assert_eq!(
            GroupRecord::decode(&g.encode().unwrap(), 375_000).unwrap(),
            g
        );
        assert!(GroupRecord::decode(&g.encode().unwrap(), 375_001).is_err());

        let p = PeriodRecord {
            anchor: Anchor::HistoricalSummaries,
            period: 1_600,
            first_block: 24_000_000,
            last_block: 24_008_000,
            proofs_ref: keccak256(b"proofs"),
        };
        assert_eq!(
            PeriodRecord::decode(&p.encode().unwrap(), 1_600).unwrap(),
            p
        );
        assert!(PeriodRecord::decode(&p.encode().unwrap(), 1_601).is_err());

        let e = EndRecord {
            last_block: 24_050_000,
            last_block_hash: keccak256(b"last"),
            finality_epoch: 413_000,
        };
        assert_eq!(EndRecord::decode(&e.encode().unwrap()).unwrap(), e);
        assert_eq!(&e.encode().unwrap()[..5], b"E2S\x01\x0f");
        assert!(OriginRecord::decode(&e.encode().unwrap()).is_err());
    }

    #[test]
    fn end_record_is_checked_against_finality() {
        let e = EndRecord {
            last_block: 24_050_000,
            last_block_hash: keccak256(b"last"),
            finality_epoch: 413_000,
        };
        assert!(e.check_finalized(24_050_000, keccak256(b"last")).is_ok());
        assert!(e.check_finalized(24_050_001, keccak256(b"last")).is_err());
        assert!(e.check_finalized(24_050_000, keccak256(b"other")).is_err());
    }

    #[test]
    fn kind_bytes_are_blocks1s() {
        let h = HeaderRecord {
            anchor: Anchor::HistoricalSummaries,
            header_rlp: vec![],
            body_ref: B256::ZERO,
            receipts_ref: B256::ZERO,
        };
        assert_eq!(&h.encode().unwrap()[..5], b"E2S\x01\x0b");
    }

    #[test]
    fn anchors_not_built_are_refused() {
        let mut h = HeaderRecord {
            anchor: Anchor::HistoricalSummaries,
            header_rlp: vec![0xc0],
            body_ref: B256::ZERO,
            receipts_ref: B256::ZERO,
        }
        .encode()
        .unwrap();
        for (v, msg) in [(1, "not supported"), (2, "not supported"), (4, "unknown")] {
            h[5] = v;
            let e = HeaderRecord::decode(&h).unwrap_err().to_string();
            assert!(e.contains(msg), "{v}: {e}");
        }
    }

    #[test]
    fn groups_end_on_a_boundary() {
        // Encoded by hand, so that the decoder's checks are tested on their own.
        let enc = |first_block, count| {
            let mut w = Writer::new(KIND_GROUP);
            w.u64(first_block);
            w.u8(count);
            w.hash(&B256::ZERO);
            w.0
        };
        // The dataset's first group may be short, if it ends on the boundary.
        assert!(GroupRecord::decode(&enc(130, 62), 2).is_ok());
        assert!(GroupRecord::decode(&enc(130, 64), 2).is_err());
        assert!(GroupRecord::decode(&enc(128, 63), 2).is_err());
        assert!(GroupRecord::decode(&enc(128, 0), 2).is_err());
        assert!(GroupRecord::decode(&enc(128, 65), 2).is_err());
    }

    #[test]
    fn records_decode_would_reject_are_not_encoded() {
        for anchor in [Anchor::Accumulator, Anchor::HistoricalRoots] {
            let h = HeaderRecord {
                anchor,
                header_rlp: vec![0xc0],
                body_ref: B256::ZERO,
                receipts_ref: B256::ZERO,
            };
            assert!(h.encode().is_err(), "{anchor:?}");
            let p = PeriodRecord {
                anchor,
                period: 700,
                first_block: 1,
                last_block: 2,
                proofs_ref: B256::ZERO,
            };
            assert!(p.encode().is_err(), "{anchor:?}");
        }
        let h = HeaderRecord {
            anchor: Anchor::HistoricalSummaries,
            header_rlp: vec![0; 65_536],
            body_ref: B256::ZERO,
            receipts_ref: B256::ZERO,
        };
        assert!(h.encode().is_err());
        for (first_block, count) in [(130, 64), (128, 63), (128, 0), (128, 65)] {
            let g = GroupRecord {
                first_block,
                count,
                headers_ref: B256::ZERO,
            };
            assert!(g.encode().is_err(), "{first_block}, {count}");
        }
        let p = PeriodRecord {
            anchor: Anchor::HistoricalSummaries,
            period: 1_600,
            first_block: 24_000_001,
            last_block: 24_000_000,
            proofs_ref: B256::ZERO,
        };
        assert!(p.encode().is_err());
    }

    #[test]
    fn a_header_record_holds_block_n() {
        let header = Header {
            number: 24_000_000,
            ..Default::default()
        };
        let mut rlp = Vec::new();
        header.encode(&mut rlp);
        let mut rec = HeaderRecord {
            anchor: Anchor::HistoricalSummaries,
            header_rlp: rlp,
            body_ref: B256::ZERO,
            receipts_ref: B256::ZERO,
        };
        assert_eq!(rec.header(24_000_000).unwrap().number, 24_000_000);
        let e = rec.header(24_000_001).unwrap_err().to_string();
        assert!(e.contains("block 24000000"), "{e}");
        rec.header_rlp.push(0);
        assert!(rec.header(24_000_000).is_err());
    }

    #[test]
    fn identifiers_are_the_specs() {
        assert_eq!(
            header_id(1, 24_000_000),
            keccak256("eth:1:blocks1:hdr:24000000")
        );
        assert_eq!(period_id(1, 758), keccak256("eth:1:blocks1:period:758"));
        assert_eq!(group_id(1, 3), keccak256("eth:1:blocks1:group:3"));
        assert_eq!(origin_id(1), keccak256("eth:1:blocks1:origin"));
        assert_eq!(end_id(1), keccak256("eth:1:blocks1:end"));
    }
}
