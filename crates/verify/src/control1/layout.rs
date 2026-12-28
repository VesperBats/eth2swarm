//! `control1` on Swarm: identifiers and binary records (`docs/control-index.md`, "Identifiers"
//! and "Records").
//!
//! Units, slice grid, bucket target, page size and varints are addr1's (`addr::layout`), but
//! the grid counts units from the base a slice belongs to, and every identifier but the
//! head's names that base. Encodings are canonical, and decoders reject what an encoder would
//! not produce as far as one record or page shows it.

use alloy_primitives::{Address, B256, keccak256};
use anyhow::{Result, bail, ensure};

use super::{KindRule, check_kinds};
use crate::addr::cover::{SliceId, units};
use crate::addr::layout::{L_MAX, MAX_UNITS, PAGE_SIZE, UNIT_BLOCKS, get_varint, put_varint};
use crate::format::{Reader, Writer};

const KIND_PART: u8 = 50;
const KIND_BUCKET: u8 = 51;
const KIND_HEAD: u8 = 52;

/// The level that marks the base itself among the parts (a slice's is at most
/// [`L_MAX`]); its index is 0.
pub const BASE_LEVEL: u8 = 0xff;
/// The base as a part.
pub const BASE: SliceId = (BASE_LEVEL, 0);

/// Entries kept in a controller's record; more go to a spill file.
pub const INLINE_MAX: u64 = 12;
/// Entries of a full spill page: `(4096 − 2) / 21`.
pub const PAGE_ENTRIES: usize = (PAGE_SIZE - 2) / Entry::LEN;

/// `base` or `slice:<level>:<index>`, of a base's sequence.
fn part_name(base: u32, (level, index): SliceId) -> String {
    if level == BASE_LEVEL {
        format!("{base}:base")
    } else {
        format!("{base}:slice:{level}:{index}")
    }
}

/// The descriptor of a base or slice.
pub fn part_id(chain_id: u64, base: u32, part: SliceId) -> B256 {
    keccak256(format!("eth:{chain_id}:control1:{}", part_name(base, part)))
}

pub fn bucket_id(chain_id: u64, base: u32, part: SliceId, bucket: u32) -> B256 {
    keccak256(format!(
        "eth:{chain_id}:control1:{}:bucket:{bucket}",
        part_name(base, part)
    ))
}

pub fn head_topic(chain_id: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:control1:head"))
}

/// Head feed update `n` (Bee's sequence-feed identifier scheme, as addr1's).
pub fn head_id(chain_id: u64, n: u64) -> B256 {
    let mut buf = [0u8; 40];
    buf[..32].copy_from_slice(head_topic(chain_id).as_slice());
    buf[32..].copy_from_slice(&n.to_be_bytes());
    keccak256(buf)
}

pub fn origin_id(chain_id: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:control1:origin"))
}

/// The units a part's state reaches: a base's own `base`, a slice's end.
pub fn part_end(base: u32, part: SliceId) -> u64 {
    if part.0 == BASE_LEVEL {
        base as u64
    } else {
        base as u64 + units(part).end
    }
}

/// A part that can exist.
fn check_part(base: u32, part: SliceId) -> Result<()> {
    let (level, index) = part;
    ensure!(
        part == BASE || level <= L_MAX,
        "part ({level}, {index}): no slice and no base"
    );
    let end = part_end(base, part);
    ensure!(
        base >= 1 && end <= MAX_UNITS,
        "part ({level}, {index}) of base {base} ends at unit {end}"
    );
    Ok(())
}

/// One contract an address controls, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Entry {
    pub contract: Address,
    pub kind: u8,
}

impl Entry {
    pub const LEN: usize = 21;

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.contract.as_slice());
        out.push(self.kind);
    }

    fn decode(buf: &mut &[u8]) -> Result<Self> {
        ensure!(buf.len() >= Self::LEN, "entry truncated");
        let (e, rest) = buf.split_at(Self::LEN);
        *buf = rest;
        ensure!(e[20] > 0, "entry of kind 0");
        Ok(Self {
            contract: Address::from_slice(&e[..20]),
            kind: e[20],
        })
    }
}

fn check_entries(entries: &[Entry]) -> Result<()> {
    ensure!(
        entries.windows(2).all(|w| w[0] < w[1]),
        "entries not strictly ascending by (contract, kind)"
    );
    Ok(())
}

/// What a controller's record holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entries {
    Inline(Vec<Entry>),
    /// A spill file of `count` entries.
    Spilled {
        count: u64,
        spill_ref: B256,
    },
}

/// One controller's entries in a part, under its fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerRecord {
    pub fp: [u8; 8],
    pub entries: Entries,
}

impl ControllerRecord {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.fp);
        match &self.entries {
            Entries::Inline(es) => {
                put_varint(out, (es.len() as u64) << 1);
                es.iter().for_each(|e| e.encode(out));
            }
            Entries::Spilled { count, spill_ref } => {
                put_varint(out, count << 1 | 1);
                out.extend_from_slice(spill_ref.as_slice());
            }
        }
    }

    /// The encoded size of a record of `count` entries.
    pub fn encoded_len(count: u64) -> usize {
        let body = if count > INLINE_MAX {
            32
        } else {
            count as usize * Entry::LEN
        };
        8 + crate::addr::layout::varint_len(count << 1) + body
    }

    pub fn decode(buf: &mut &[u8]) -> Result<Self> {
        ensure!(buf.len() >= 8, "controller record truncated");
        let fp: [u8; 8] = buf[..8].try_into()?;
        *buf = &buf[8..];
        let n = get_varint(buf)?;
        let count = n >> 1;
        let entries = if n & 1 == 0 {
            ensure!(
                (1..=INLINE_MAX).contains(&count),
                "a record of {count} entries inline"
            );
            let es = (0..count)
                .map(|_| Entry::decode(buf))
                .collect::<Result<Vec<_>>>()?;
            check_entries(&es)?;
            Entries::Inline(es)
        } else {
            ensure!(
                count > INLINE_MAX,
                "a spill file of {count} entries, which fit inline"
            );
            ensure!(buf.len() >= 32, "spill reference truncated");
            let spill_ref = B256::from_slice(&buf[..32]);
            *buf = &buf[32..];
            Entries::Spilled { count, spill_ref }
        };
        Ok(Self { fp, entries })
    }
}

/// Bucket order. Records may share a fingerprint (then in the order of the controllers'
/// whole hashes, which a reader cannot see).
fn check_order(records: &[ControllerRecord]) -> Result<()> {
    ensure!(
        records.windows(2).all(|w| w[0].fp <= w[1].fp),
        "controller records not ascending by fingerprint"
    );
    Ok(())
}

/// The pages of a spill file of `count` entries.
pub fn spill_pages(count: u64) -> u64 {
    count.div_ceil(PAGE_ENTRIES as u64)
}

/// A spill file: pages of [`PAGE_ENTRIES`] entries, `count (u16) ‖ entries`, every page but the
/// last zero-padded to [`PAGE_SIZE`].
pub fn spill_file(entries: &[Entry]) -> Vec<u8> {
    let mut file = Vec::new();
    for page in entries.chunks(PAGE_ENTRIES) {
        file.resize(file.len().next_multiple_of(PAGE_SIZE), 0);
        file.extend((page.len() as u16).to_be_bytes());
        page.iter().for_each(|e| e.encode(&mut file));
    }
    file
}

/// Decodes page `page` of the spill file of `count` entries: as many entries as that page has.
pub fn decode_spill_page(bytes: &[u8], page: u64, count: u64) -> Result<Vec<Entry>> {
    let pages = spill_pages(count);
    ensure!(page < pages, "page {page} of a spill file of {pages}");
    let want = (count - page * PAGE_ENTRIES as u64).min(PAGE_ENTRIES as u64) as usize;
    let last = page + 1 == pages;
    let len = if last {
        2 + want * Entry::LEN
    } else {
        PAGE_SIZE
    };
    ensure!(
        bytes.len() == len && u16::from_be_bytes([bytes[0], bytes[1]]) as usize == want,
        "spill page {page} of {pages}: not {want} entries in {len} bytes"
    );
    let mut rest = &bytes[2..];
    let entries = (0..want)
        .map(|_| Entry::decode(&mut rest))
        .collect::<Result<Vec<_>>>()?;
    check_entries(&entries)?;
    ensure!(
        rest.iter().all(|b| *b == 0),
        "spill page {page}: padding is not zero"
    );
    Ok(entries)
}

fn put_kinds(w: &mut Writer, kinds: &[KindRule]) {
    check_kinds(kinds).expect("covered kinds");
    w.u8(kinds.len() as u8);
    for k in kinds {
        w.u8(k.kind);
        w.0.extend(k.rule.to_be_bytes());
    }
}

fn get_kinds(r: &mut Reader) -> Result<Vec<KindRule>> {
    let kinds = (0..r.u8()?)
        .map(|_| {
            Ok(KindRule {
                kind: r.u8()?,
                rule: r.u16()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    check_kinds(&kinds)?;
    Ok(kinds)
}

fn get_unit(r: &mut Reader) -> Result<()> {
    let unit = r.u32()?;
    ensure!(
        unit as u64 == UNIT_BLOCKS,
        "a unit of {unit} blocks, not {UNIT_BLOCKS}"
    );
    Ok(())
}

/// Descriptor of a base or of one of its slices (kind 50).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartRecord {
    /// The units before the base's end: its state is that of block `64 · base − 1`.
    pub base: u32,
    /// The slice, counted from the base, or [`BASE`].
    pub part: SliceId,
    pub last_block_hash: B256,
    pub bucket_count: u32,
    pub controllers: u64,
    pub entries: u64,
    /// Base only: the contracts found that its entries leave out because their address was not
    /// known. 0 in a base that follows the rules whole.
    pub unresolved: u64,
    pub kinds: Vec<KindRule>,
    pub buckets_root: B256,
}

impl PartRecord {
    pub fn last_block(&self) -> u64 {
        part_end(self.base, self.part) * UNIT_BLOCKS - 1
    }

    pub fn encode(&self) -> Vec<u8> {
        check_part(self.base, self.part).expect("a part");
        assert!(self.part == BASE || self.unresolved == 0);
        let mut w = Writer::new(KIND_PART);
        w.u32(UNIT_BLOCKS as u32);
        w.u32(self.base);
        w.u8(self.part.0);
        w.u32(self.part.1);
        w.u64(self.last_block());
        w.hash(&self.last_block_hash);
        w.u32(self.bucket_count);
        w.u64(self.controllers);
        w.u64(self.entries);
        w.u64(self.unresolved);
        put_kinds(&mut w, &self.kinds);
        w.hash(&self.buckets_root);
        w.0
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_PART)?;
        get_unit(&mut r)?;
        let base = r.u32()?;
        let part = (r.u8()?, r.u32()?);
        check_part(base, part)?;
        let last = r.u64()?;
        let rec = Self {
            base,
            part,
            last_block_hash: r.hash()?,
            bucket_count: r.u32()?,
            controllers: r.u64()?,
            entries: r.u64()?,
            unresolved: r.u64()?,
            kinds: get_kinds(&mut r)?,
            buckets_root: r.hash()?,
        };
        r.finish()?;
        ensure!(
            last == rec.last_block(),
            "part {part:?} of base {base} states last block {last}"
        );
        ensure!(rec.bucket_count >= 1, "a part without buckets");
        ensure!(
            rec.controllers <= rec.entries,
            "{} controllers with {} entries",
            rec.controllers,
            rec.entries
        );
        ensure!(
            part == BASE || rec.unresolved == 0,
            "a slice with {} unresolved contracts",
            rec.unresolved
        );
        Ok(rec)
    }
}

/// What a bucket holds: its records, or the reference of the pages file with them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketBody {
    Inline(Vec<ControllerRecord>),
    Paged {
        count: u32,
        pages: u32,
        pages_ref: B256,
    },
}

/// Bucket `bucket` of a part (kind 51).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketRecord {
    pub base: u32,
    pub part: SliceId,
    pub bucket: u32,
    pub body: BucketBody,
}

impl BucketRecord {
    /// Bytes before the records of an inline bucket.
    pub const INLINE_HEADER: usize = 23;

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new(KIND_BUCKET);
        w.u32(self.base);
        w.u8(self.part.0);
        w.u32(self.part.1);
        w.u32(self.bucket);
        match &self.body {
            BucketBody::Inline(records) => {
                w.u8(0);
                w.u32(records.len() as u32);
                records.iter().for_each(|r| r.encode(&mut w.0));
            }
            BucketBody::Paged {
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

    pub fn decode(buf: &[u8]) -> Result<Self> {
        ensure!(
            buf.len() <= PAGE_SIZE,
            "a bucket of {} bytes (should have been paged)",
            buf.len()
        );
        let mut r = Reader::new(buf, KIND_BUCKET)?;
        let base = r.u32()?;
        let part = (r.u8()?, r.u32()?);
        check_part(base, part)?;
        let bucket = r.u32()?;
        let body = match r.u8()? {
            0 => {
                let count = r.u32()?;
                let records = (0..count)
                    .map(|_| ControllerRecord::decode(&mut r.0))
                    .collect::<Result<Vec<_>>>()?;
                check_order(&records)?;
                BucketBody::Inline(records)
            }
            1 => {
                let (count, pages) = (r.u32()?, r.u32()?);
                ensure!(
                    (1..=count).contains(&pages),
                    "a paged bucket of {count} records in {pages} pages"
                );
                BucketBody::Paged {
                    count,
                    pages,
                    pages_ref: r.hash()?,
                }
            }
            p => bail!("bucket paged flag {p}"),
        };
        r.finish()?;
        Ok(Self {
            base,
            part,
            bucket,
            body,
        })
    }
}

/// A bucket pages file: records in pages of `count (u16) ‖ records`, filled greedily in bucket
/// order, each page but the last zero-padded to [`PAGE_SIZE`].
pub fn pages_file(records: &[ControllerRecord]) -> Vec<u8> {
    let mut file: Vec<u8> = Vec::new();
    let mut start = 0;
    let mut count = 0u16;
    let mut enc = Vec::new();
    for rec in records {
        enc.clear();
        rec.encode(&mut enc);
        if count == 0 || file.len() - start + enc.len() > PAGE_SIZE {
            file.resize(file.len().next_multiple_of(PAGE_SIZE), 0);
            start = file.len();
            file.extend([0, 0]);
            count = 0;
        }
        file.extend_from_slice(&enc);
        count += 1;
        file[start..start + 2].copy_from_slice(&count.to_be_bytes());
    }
    file
}

/// Decodes one page of a bucket pages file.
pub fn decode_page(page: &[u8]) -> Result<Vec<ControllerRecord>> {
    ensure!(
        (2..=PAGE_SIZE).contains(&page.len()),
        "a page of {} bytes",
        page.len()
    );
    let count = u16::from_be_bytes([page[0], page[1]]);
    ensure!(count > 0, "empty bucket page");
    let mut rest = &page[2..];
    let records = (0..count)
        .map(|_| ControllerRecord::decode(&mut rest))
        .collect::<Result<Vec<_>>>()?;
    check_order(&records)?;
    ensure!(
        rest.is_empty() || (page.len() == PAGE_SIZE && rest.iter().all(|b| *b == 0)),
        "page has trailing bytes that are not padding"
    );
    Ok(records)
}

/// Head update `n`, and the origin, a copy of update 0 (kind 52).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadRecord {
    /// The base the head's slices are counted from.
    pub base: u32,
    /// `N`: the head is of the state after block `64 · N − 1`.
    pub units: u32,
    pub last_block_hash: B256,
    pub last_block_timestamp: u64,
    pub kinds: Vec<KindRule>,
}

impl HeadRecord {
    pub fn last_block(&self) -> u64 {
        self.units as u64 * UNIT_BLOCKS - 1
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new(KIND_HEAD);
        w.u32(UNIT_BLOCKS as u32);
        w.u32(self.base);
        w.u32(self.units);
        w.u64(self.last_block());
        w.hash(&self.last_block_hash);
        w.u64(self.last_block_timestamp);
        put_kinds(&mut w, &self.kinds);
        w.0
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf, KIND_HEAD)?;
        get_unit(&mut r)?;
        let (base, units) = (r.u32()?, r.u32()?);
        ensure!(
            base >= 1 && base <= units && units as u64 <= MAX_UNITS,
            "a head of {units} units on base {base}"
        );
        let last = r.u64()?;
        let rec = Self {
            base,
            units,
            last_block_hash: r.hash()?,
            last_block_timestamp: r.u64()?,
            kinds: get_kinds(&mut r)?,
        };
        r.finish()?;
        ensure!(
            last == rec.last_block(),
            "a head of {units} units states last block {last}"
        );
        Ok(rec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAFES: KindRule = KindRule { kind: 1, rule: 1 };

    fn e(n: u32) -> Entry {
        let mut a = [0u8; 20];
        a[..4].copy_from_slice(&n.to_be_bytes());
        Entry {
            contract: Address::from(a),
            kind: 1,
        }
    }

    fn inline(fp: u8, n: u32) -> ControllerRecord {
        ControllerRecord {
            fp: [fp; 8],
            entries: Entries::Inline((0..n).map(e).collect()),
        }
    }

    fn part() -> PartRecord {
        PartRecord {
            base: 100,
            part: (2, 3),
            last_block_hash: B256::repeat_byte(3),
            bucket_count: 7,
            controllers: 5,
            entries: 9,
            unresolved: 0,
            kinds: vec![SAFES, KindRule { kind: 7, rule: 2 }],
            buckets_root: B256::repeat_byte(9),
        }
    }

    /// The catalog's list of what a reader knows: a kind missing there would make it skip an
    /// entry it can read.
    #[test]
    fn the_catalog_knows_every_kind() {
        let mut kinds: Vec<u64> = include_str!("layout.rs")
            .lines()
            // Of any visibility; not this line, which has quotes.
            .filter(|l| !l.contains('"'))
            .filter_map(|l| l.split_once("const KIND_")?.1.split_once("u8 = "))
            .map(|(_, v)| v.trim_end_matches(';').parse().unwrap())
            .collect();
        kinds.sort();
        assert_eq!(kinds, crate::catalog::Dataset::Control1.known_kinds());
    }

    #[test]
    fn identifiers_name_the_base() {
        assert_eq!(part_id(1, 9, BASE), keccak256("eth:1:control1:9:base"));
        assert_eq!(
            part_id(1, 9, (3, 7)),
            keccak256("eth:1:control1:9:slice:3:7")
        );
        assert_eq!(
            bucket_id(1, 9, BASE, 5),
            keccak256("eth:1:control1:9:base:bucket:5")
        );
        assert_eq!(
            bucket_id(1, 9, (0, 2), 5),
            keccak256("eth:1:control1:9:slice:0:2:bucket:5")
        );
        assert_eq!(origin_id(5), keccak256("eth:5:control1:origin"));
        let mut pre = keccak256("eth:1:control1:head").to_vec();
        pre.extend(9u64.to_be_bytes());
        assert_eq!(head_id(1, 9), keccak256(pre));
    }

    #[test]
    fn a_part_round_trips_and_checks_itself() {
        let rec = part();
        // Units 112..116 of the chain, (2, 3) from base 100.
        assert_eq!(rec.last_block(), 116 * 64 - 1);
        let enc = rec.encode();
        assert_eq!(&enc[..5], b"E2S\x01\x32");
        assert_eq!(PartRecord::decode(&enc).unwrap(), rec);
        let base = PartRecord {
            part: BASE,
            unresolved: 4,
            ..rec.clone()
        };
        assert_eq!(base.last_block(), 100 * 64 - 1);
        assert_eq!(PartRecord::decode(&base.encode()).unwrap(), base);
        let bad = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = enc.clone();
            f(&mut b);
            assert!(PartRecord::decode(&b).is_err());
        };
        bad(&|b| b[13] = 17); // level 17
        bad(&|b| b[25] ^= 1); // another last block
        bad(&|b| b[61] = 0); // no buckets
        bad(&|b| b[85] = 1); // unresolved contracts in a slice
        bad(&|b| b.push(0));
        let twice = PartRecord {
            kinds: vec![SAFES],
            ..rec
        }
        .encode();
        let mut two = twice.clone();
        two[86] = 2;
        two.splice(90..90, [1, 0, 1]);
        assert!(PartRecord::decode(&two).is_err(), "a kind listed twice");
    }

    #[test]
    fn a_head_round_trips_and_checks_itself() {
        let h = HeadRecord {
            base: 5,
            units: 9,
            last_block_hash: B256::repeat_byte(1),
            last_block_timestamp: 77,
            kinds: vec![SAFES],
        };
        assert_eq!(HeadRecord::decode(&h.encode()).unwrap(), h);
        let below = HeadRecord {
            units: 4,
            ..h.clone()
        };
        assert!(HeadRecord::decode(&below.encode()).is_err());
    }

    #[test]
    fn records_are_inline_up_to_the_limit_and_only_then() {
        let mut enc = Vec::new();
        inline(3, INLINE_MAX as u32).encode(&mut enc);
        assert_eq!(enc.len(), ControllerRecord::encoded_len(INLINE_MAX));
        assert!(ControllerRecord::decode(&mut &enc[..]).is_ok());
        let mut enc = Vec::new();
        inline(3, INLINE_MAX as u32 + 1).encode(&mut enc);
        assert!(ControllerRecord::decode(&mut &enc[..]).is_err());
        let spilled = |count| ControllerRecord {
            fp: [1; 8],
            entries: Entries::Spilled {
                count,
                spill_ref: B256::repeat_byte(2),
            },
        };
        for (count, ok) in [(INLINE_MAX, false), (INLINE_MAX + 1, true), (1 << 20, true)] {
            let mut enc = Vec::new();
            spilled(count).encode(&mut enc);
            let got = ControllerRecord::decode(&mut &enc[..]);
            assert_eq!(got.is_ok(), ok, "{count}");
            if ok {
                assert_eq!(enc.len(), ControllerRecord::encoded_len(count));
                assert_eq!(got.unwrap(), spilled(count));
            }
        }
        // Entries out of order, twice, and of kind 0.
        for es in [
            vec![e(2), e(1)],
            vec![e(1), e(1)],
            vec![Entry { kind: 0, ..e(1) }],
        ] {
            let mut enc = Vec::new();
            ControllerRecord {
                fp: [1; 8],
                entries: Entries::Inline(es),
            }
            .encode(&mut enc);
            assert!(ControllerRecord::decode(&mut &enc[..]).is_err());
        }
    }

    #[test]
    fn spill_files_have_full_pages() {
        let es: Vec<Entry> = (0..PAGE_ENTRIES as u32 * 2 + 1).map(e).collect();
        let file = spill_file(&es);
        assert_eq!(file.len(), 2 * PAGE_SIZE + 2 + Entry::LEN);
        let n = es.len() as u64;
        assert_eq!(spill_pages(n), 3);
        let read: Vec<Entry> = file
            .chunks(PAGE_SIZE)
            .enumerate()
            .flat_map(|(i, p)| decode_spill_page(p, i as u64, n).unwrap())
            .collect();
        assert_eq!(read, es);
        assert!(decode_spill_page(&file[..PAGE_SIZE], 0, 100).is_err());
        assert!(decode_spill_page(&file[..PAGE_SIZE], 3, n).is_err());
        assert!(decode_spill_page(&file[2 * PAGE_SIZE..], 2, n + 1).is_err());
        let mut dirty = file[..PAGE_SIZE].to_vec();
        dirty[PAGE_SIZE - 1] = 1;
        assert!(decode_spill_page(&dirty, 0, n).is_err());
    }

    #[test]
    fn buckets_and_pages_round_trip() {
        let records: Vec<ControllerRecord> = (0..40).map(|i| inline(i, 12)).collect();
        let b = |body| BucketRecord {
            base: 100,
            part: BASE,
            bucket: 2,
            body,
        };
        let small = b(BucketBody::Inline(records[..3].to_vec()));
        let enc = small.encode();
        assert_eq!(
            enc.len(),
            BucketRecord::INLINE_HEADER + 3 * ControllerRecord::encoded_len(12)
        );
        assert_eq!(BucketRecord::decode(&enc).unwrap(), small);
        assert!(
            BucketRecord::decode(&b(BucketBody::Inline(records.clone())).encode()).is_err(),
            "too large for one chunk"
        );
        let unordered = vec![records[2].clone(), records[1].clone()];
        assert!(BucketRecord::decode(&b(BucketBody::Inline(unordered)).encode()).is_err());
        let file = pages_file(&records);
        let pages: Vec<&[u8]> = file.chunks(PAGE_SIZE).collect();
        assert_eq!(pages.len(), 3);
        let read: Vec<ControllerRecord> =
            pages.iter().flat_map(|p| decode_page(p).unwrap()).collect();
        assert_eq!(read, records);
        assert!(decode_page(&[0, 0]).is_err());
        let paged = b(BucketBody::Paged {
            count: 40,
            pages: 3,
            pages_ref: B256::repeat_byte(4),
        });
        assert_eq!(BucketRecord::decode(&paged.encode()).unwrap(), paged);
    }
}
