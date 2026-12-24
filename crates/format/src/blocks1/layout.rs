//! `blocks1` on Swarm: identifiers and records (`docs/blocks1.md`, "Identifiers" and "Record
//! formats").
//!
//! Records use the record encoder (`crate::format`): `"E2S" ‖ 0x01 ‖ kind`, then
//! big-endian fields. Decoders refuse trailing bytes and anchor kinds this build does not
//! verify yet (the accumulator and historical roots, specified but not built). Every record
//! is a write-once SOC, so each encoder runs the checks its decoder runs (`validate`) and
//! refuses to write what no reader would accept.

use alloy_consensus::Header;
use alloy_primitives::{B256, keccak256};
use alloy_rlp::{Decodable, Encodable};
use anyhow::{Context, Result, bail, ensure};

use super::codec::{Codec, FileRef};
use crate::format::{Reader, Writer};

const KIND_HEADER: u8 = 11;
const KIND_ORIGIN: u8 = 12;
const KIND_GROUP: u8 = 13;
const KIND_PERIOD: u8 = 14;
const KIND_END: u8 = 15;
/// After state1's 21 to 26 (docs/explorer-live.md, *Head blocks*).
const KIND_TIP: u8 = 27;
/// Kinds 11 and 27 with a codec for each file (`docs/blocks1.md`, "Compression"). A record
/// whose files are both stored as they are is written as kind 11 or 27, as before, so a
/// dataset that compresses nothing writes the same bytes as one from before codecs.
const KIND_HEADER_PACKED: u8 = 28;
const KIND_TIP_PACKED: u8 = 29;

/// The body and receipts files of a header or tip record: kind `plain`, or `packed` when
/// either file has a codec.
fn write_files(plain: u8, packed: u8, body: &FileRef, receipts: &FileRef) -> Result<Writer> {
    body.codec.validate()?;
    receipts.codec.validate()?;
    let is_packed = body.codec != Codec::None || receipts.codec != Codec::None;
    Ok(Writer::new(if is_packed { packed } else { plain }))
}

fn put_files(w: &mut Writer, packed: bool, body: &FileRef, receipts: &FileRef) {
    for f in [body, receipts] {
        w.hash(&f.reference);
        if packed {
            f.codec.write(w);
        }
    }
}

/// A reader of a record of kind `plain` or `packed`, and which it is.
fn open_files(buf: &[u8], plain: u8, packed: u8) -> Result<(Reader<'_>, bool)> {
    let is_packed = buf.get(4) == Some(&packed);
    Ok((
        Reader::new(buf, if is_packed { packed } else { plain })?,
        is_packed,
    ))
}

fn read_files(r: &mut Reader, packed: bool) -> Result<(FileRef, FileRef)> {
    let mut one = || -> Result<FileRef> {
        Ok(FileRef {
            reference: r.hash()?,
            codec: if packed { Codec::read(r)? } else { Codec::None },
        })
    };
    let body = one()?;
    let receipts = one()?;
    // One encoding per record: a record with neither file packed has the plain kind.
    ensure!(
        !packed || body.codec != Codec::None || receipts.codec != Codec::None,
        "a packed record whose files are both stored as they are"
    );
    Ok((body, receipts))
}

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

/// The tip record of the block with hash `hash`: a block not final yet, named by its hash
/// so that a reorg replaces nothing (docs/explorer-live.md).
pub fn tip_id(chain_id: u64, hash: &B256) -> B256 {
    keccak256(format!("eth:{chain_id}:blocks1:tip:{hash:#x}"))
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
///
/// The header is held decoded, so that a record is encoded from a `Header` and decoded only
/// for the block number it was fetched for (`docs/blocks1.md`, "Reading a header", step 1):
/// neither the publisher nor a reader can leave that check out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderRecord {
    pub anchor: Anchor,
    pub header: Header,
    pub body: FileRef,
    pub receipts: FileRef,
}

impl HeaderRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.anchor.check_supported()?;
        let mut rlp = Vec::with_capacity(self.header.length());
        self.header.encode(&mut rlp);
        ensure!(
            rlp.len() <= u16::MAX as usize,
            "header RLP of {} bytes",
            rlp.len()
        );
        let mut w = write_files(KIND_HEADER, KIND_HEADER_PACKED, &self.body, &self.receipts)?;
        let packed = w.0[4] == KIND_HEADER_PACKED;
        w.u8(self.anchor as u8);
        w.bytes(&rlp);
        put_files(&mut w, packed, &self.body, &self.receipts);
        Ok(w.0)
    }

    /// The record fetched under `hdr:<n>`: refused unless its header RLP is canonical and the
    /// header's own number is `n`. Nothing else ties the record to `n`.
    pub fn decode(buf: &[u8], n: u64) -> Result<Self> {
        let (mut r, packed) = open_files(buf, KIND_HEADER, KIND_HEADER_PACKED)?;
        let anchor = Anchor::decode(r.u8()?)?;
        let rlp = r.bytes()?;
        let header = Header::decode(&mut rlp.as_slice()).context("decoding header")?;
        let (body, receipts) = read_files(&mut r, packed)?;
        let rec = Self {
            anchor,
            header,
            body,
            receipts,
        };
        r.finish()?;
        let mut canonical = Vec::with_capacity(rlp.len());
        rec.header.encode(&mut canonical);
        ensure!(canonical == rlp, "header RLP is not canonical");
        ensure!(
            rec.header.number == n,
            "record hdr:{n} holds the header of block {}",
            rec.header.number
        );
        Ok(rec)
    }

    /// The block hash: keccak256 of the header's RLP.
    pub fn hash(&self) -> B256 {
        self.header.hash_slow()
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

/// A block not final yet, under `tip:<hash>`: its header and where its body and receipts
/// are, as [`HeaderRecord`] without an anchor. The reader verifies it by its hash alone,
/// which the light client's optimistic update, or a verified child's parent hash, names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TipRecord {
    pub header: Header,
    pub body: FileRef,
    pub receipts: FileRef,
}

impl TipRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut rlp = Vec::with_capacity(self.header.length());
        self.header.encode(&mut rlp);
        ensure!(
            rlp.len() <= u16::MAX as usize,
            "header RLP of {} bytes",
            rlp.len()
        );
        let mut w = write_files(KIND_TIP, KIND_TIP_PACKED, &self.body, &self.receipts)?;
        let packed = w.0[4] == KIND_TIP_PACKED;
        w.bytes(&rlp);
        put_files(&mut w, packed, &self.body, &self.receipts);
        Ok(w.0)
    }

    /// The record fetched under `tip:<hash>`: refused unless its header RLP is canonical
    /// and hashes to `hash`.
    pub fn decode(buf: &[u8], hash: &B256) -> Result<Self> {
        let (mut r, packed) = open_files(buf, KIND_TIP, KIND_TIP_PACKED)?;
        let rlp = r.bytes()?;
        let header = Header::decode(&mut rlp.as_slice()).context("decoding header")?;
        let (body, receipts) = read_files(&mut r, packed)?;
        let rec = Self {
            header,
            body,
            receipts,
        };
        r.finish()?;
        let mut canonical = Vec::with_capacity(rlp.len());
        rec.header.encode(&mut canonical);
        ensure!(canonical == rlp, "header RLP is not canonical");
        let actual = keccak256(&rlp);
        ensure!(
            actual == *hash,
            "record tip:{hash} holds the header of block {actual}"
        );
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

/// The dataset's last block, written once when the follower stops for good, after the
/// record of the period that block ends (`docs/blocks1.md`, "`EndRecord` (kind 15)").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndRecord {
    pub last_block: u64,
    pub last_block_hash: B256,
    /// The period `last_block` ends; its period record exists before this record.
    pub last_period: u64,
}

impl EndRecord {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new(KIND_END);
        w.u64(self.last_block);
        w.hash(&self.last_block_hash);
        w.u64(self.last_period);
        Ok(w.0)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_END)?;
        let rec = Self {
            last_block: r.u64()?,
            last_block_hash: r.hash()?,
            last_period: r.u64()?,
        };
        r.finish()?;
        Ok(rec)
    }

    /// Checks the record against the record of its last period and the hash of
    /// `hdr:<last_block>` as the reader verified it through that period's entry: the last
    /// block's hash comes from the anchor, never from this record alone.
    pub fn check(&self, period: &PeriodRecord, verified_hash: B256) -> Result<()> {
        ensure!(
            period.period == self.last_period && period.last_block == self.last_block,
            "end record names block {} in period {}, but period {}'s record ends at block {}",
            self.last_block,
            self.last_period,
            period.period,
            period.last_block
        );
        ensure!(
            verified_hash == self.last_block_hash,
            "end record names {} for block {}, the anchor proves {verified_hash}",
            self.last_block_hash,
            self.last_block
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks1::codec::MAX_DECODED;

    fn header(number: u64) -> Header {
        Header {
            number,
            ..Default::default()
        }
    }

    fn header_record(anchor: Anchor, number: u64) -> HeaderRecord {
        HeaderRecord {
            anchor,
            header: header(number),
            body: FileRef::plain(keccak256(b"body")),
            receipts: FileRef::plain(keccak256(b"receipts")),
        }
    }

    fn period_record(first_block: u64, last_block: u64) -> PeriodRecord {
        PeriodRecord {
            anchor: Anchor::HistoricalSummaries,
            period: 1_600,
            first_block,
            last_block,
            proofs_ref: keccak256(b"proofs"),
        }
    }

    #[test]
    fn records_roundtrip() {
        let h = header_record(Anchor::HistoricalSummaries, 24_000_000);
        let enc = h.encode().unwrap();
        assert_eq!(HeaderRecord::decode(&enc, 24_000_000).unwrap(), h);
        assert_eq!(&enc[..5], b"E2S\x01\x0b");
        let mut rlp = Vec::new();
        h.header.encode(&mut rlp);
        assert_eq!(h.hash(), keccak256(&rlp));

        let o = OriginRecord {
            first_block: 24_000_000,
            first_block_hash: keccak256(b"first"),
        };
        assert_eq!(OriginRecord::decode(&o.encode().unwrap()).unwrap(), o);
        assert!(HeaderRecord::decode(&o.encode().unwrap(), 24_000_000).is_err());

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

        let p = period_record(24_000_000, 24_008_000);
        assert_eq!(
            PeriodRecord::decode(&p.encode().unwrap(), 1_600).unwrap(),
            p
        );
        assert!(PeriodRecord::decode(&p.encode().unwrap(), 1_601).is_err());

        let e = EndRecord {
            last_block: 24_008_000,
            last_block_hash: keccak256(b"last"),
            last_period: 1_600,
        };
        assert_eq!(EndRecord::decode(&e.encode().unwrap()).unwrap(), e);
        assert_eq!(&e.encode().unwrap()[..5], b"E2S\x01\x0f");
        assert!(OriginRecord::decode(&e.encode().unwrap()).is_err());
    }

    #[test]
    fn a_tip_record_holds_the_block_of_its_hash() {
        let rec = TipRecord {
            header: header(7),
            body: FileRef::plain(keccak256(b"body")),
            receipts: FileRef::plain(keccak256(b"receipts")),
        };
        let hash = rec.header.hash_slow();
        let buf = rec.encode().unwrap();
        assert_eq!(TipRecord::decode(&buf, &hash).unwrap(), rec);
        assert!(TipRecord::decode(&buf, &header(8).hash_slow()).is_err());
        // Another kind's payload is refused.
        let hdr = header_record(Anchor::HistoricalSummaries, 7)
            .encode()
            .unwrap();
        assert!(TipRecord::decode(&hdr, &hash).is_err());
        assert_eq!(
            tip_id(1, &hash),
            keccak256(format!(
                "eth:1:blocks1:tip:0x{}",
                alloy_primitives::hex::encode(hash)
            ))
        );
    }

    #[test]
    fn a_header_record_holds_block_n() {
        let enc = header_record(Anchor::HistoricalSummaries, 24_000_000)
            .encode()
            .unwrap();
        let e = HeaderRecord::decode(&enc, 24_000_001)
            .unwrap_err()
            .to_string();
        assert!(e.contains("block 24000000"), "{e}");

        // A non-canonical RLP (a long-form list length) is refused.
        let mut rlp = Vec::new();
        header(24_000_000).encode(&mut rlp);
        assert_eq!(rlp[0], 0xf9);
        let mut long = vec![0xfa, 0];
        long.extend_from_slice(&rlp[1..]);
        let mut w = Writer::new(KIND_HEADER);
        w.u8(Anchor::HistoricalSummaries as u8);
        w.bytes(&long);
        w.hash(&B256::ZERO);
        w.hash(&B256::ZERO);
        assert!(HeaderRecord::decode(&w.0, 24_000_000).is_err());
    }

    fn packed(name: &[u8], length: u32) -> FileRef {
        FileRef {
            reference: keccak256(name),
            codec: Codec::Zstd { length },
        }
    }

    #[test]
    fn packed_records_name_their_codecs_and_plain_ones_stay_as_before() {
        // Without a codec, the bytes of a record from before codecs: kind 11, two references.
        let plain = header_record(Anchor::HistoricalSummaries, 9)
            .encode()
            .unwrap();
        assert_eq!(plain[4], KIND_HEADER);
        let mut rlp = Vec::new();
        header(9).encode(&mut rlp);
        assert_eq!(plain.len(), 5 + 1 + 2 + rlp.len() + 64);

        for (body, receipts) in [
            (packed(b"body", 164_000), packed(b"receipts", 1)),
            (packed(b"body", 0), FileRef::plain(keccak256(b"receipts"))),
            (FileRef::plain(keccak256(b"body")), packed(b"receipts", 7)),
        ] {
            let h = HeaderRecord {
                body,
                receipts,
                ..header_record(Anchor::HistoricalSummaries, 9)
            };
            let enc = h.encode().unwrap();
            assert_eq!(&enc[..5], b"E2S\x01\x1c");
            assert_eq!(HeaderRecord::decode(&enc, 9).unwrap(), h);
            assert!(TipRecord::decode(&enc, &h.hash()).is_err());

            let t = TipRecord {
                header: header(9),
                body,
                receipts,
            };
            let enc = t.encode().unwrap();
            assert_eq!(&enc[..5], b"E2S\x01\x1d");
            assert_eq!(TipRecord::decode(&enc, &t.header.hash_slow()).unwrap(), t);
            assert!(HeaderRecord::decode(&enc, 9).is_err());
        }
    }

    #[test]
    fn a_packed_record_without_a_codec_or_over_the_bound_is_refused() {
        let mut rlp = Vec::new();
        header(9).encode(&mut rlp);
        let enc = |codecs: [u8; 2], length: u32| {
            let mut w = Writer::new(KIND_HEADER_PACKED);
            w.u8(Anchor::HistoricalSummaries as u8);
            w.bytes(&rlp);
            for c in codecs {
                w.hash(&B256::ZERO);
                w.u8(c);
                if c == Codec::ID_ZSTD {
                    w.u32(length);
                }
            }
            w.0
        };
        assert!(HeaderRecord::decode(&enc([1, 0], 5), 9).is_ok());
        let e = HeaderRecord::decode(&enc([0, 0], 5), 9).unwrap_err();
        assert!(
            format!("{e:#}").contains("both stored as they are"),
            "{e:#}"
        );
        assert!(HeaderRecord::decode(&enc([2, 0], 5), 9).is_err());
        assert!(HeaderRecord::decode(&enc([1, 1], MAX_DECODED + 1), 9).is_err());
        let h = HeaderRecord {
            body: packed(b"body", MAX_DECODED + 1),
            ..header_record(Anchor::HistoricalSummaries, 9)
        };
        assert!(h.encode().is_err());
    }

    #[test]
    fn end_record_is_checked_against_its_period() {
        let e = EndRecord {
            last_block: 24_008_000,
            last_block_hash: keccak256(b"last"),
            last_period: 1_600,
        };
        let p = period_record(24_000_000, 24_008_000);
        assert!(e.check(&p, keccak256(b"last")).is_ok());
        assert!(e.check(&p, keccak256(b"other")).is_err());
        assert!(
            e.check(&period_record(24_000_000, 24_007_999), keccak256(b"last"))
                .is_err()
        );
        let mut later = p.clone();
        later.period = 1_601;
        assert!(e.check(&later, keccak256(b"last")).is_err());
    }

    #[test]
    fn anchors_not_built_are_refused() {
        let mut h = header_record(Anchor::HistoricalSummaries, 1)
            .encode()
            .unwrap();
        for (v, msg) in [(1, "not supported"), (2, "not supported"), (4, "unknown")] {
            h[5] = v;
            let e = HeaderRecord::decode(&h, 1).unwrap_err().to_string();
            assert!(e.contains(msg), "{v}: {e}");
        }
    }

    #[test]
    fn records_decode_would_reject_are_not_encoded() {
        for anchor in [Anchor::Accumulator, Anchor::HistoricalRoots] {
            assert!(header_record(anchor, 1).encode().is_err(), "{anchor:?}");
            let mut p = period_record(1, 2);
            p.anchor = anchor;
            assert!(p.encode().is_err(), "{anchor:?}");
        }
        let mut h = header_record(Anchor::HistoricalSummaries, 1);
        h.header.extra_data = vec![0; 65_536].into();
        assert!(h.encode().is_err());
        for (first_block, count) in [(130, 64), (128, 63), (128, 0), (128, 65)] {
            let g = GroupRecord {
                first_block,
                count,
                headers_ref: B256::ZERO,
            };
            assert!(g.encode().is_err(), "{first_block}, {count}");
        }
        assert!(period_record(24_000_001, 24_000_000).encode().is_err());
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
