//! addr1's **tip index**: the addresses of blocks that are not final yet, named by block hash
//! (`docs/address-index.md`, "Tip index (unfinalized blocks)"). A block's **anchor** names the
//! **pieces** that cover the blocks up to it: a block of its own ([`BLOCK_LEVEL`]) or
//! [`GROUP_BLOCKS`] blocks ([`GROUP_LEVEL`]); a piece is its **buckets**. Everything is
//! determined by the block hash and the role set, so a reorg replaces nothing.
//!
//! The address records, spill files and bucket pages are the finalized index's
//! ([`super::layout`]).

use alloy_primitives::{Address, B256, keccak256};
use anyhow::{Result, bail, ensure};

use super::cover::bucket_of;
use super::layout::{
    AddressRecord, BucketBody, Entries, Entry, PAGE_SIZE, bucket_pages_file, check_fp_order,
    decode_bucket_page, decode_spill_page, pages, spill_file,
};
use super::read::{BucketHit, address_hash, records_of};
use crate::format::{Reader, Writer};

/// The level of a piece that is one block.
pub const BLOCK_LEVEL: u8 = 0;
/// The level of a piece of [`GROUP_BLOCKS`] blocks.
pub const GROUP_LEVEL: u8 = 3;
/// Blocks of a group: aligned, so a unit of the finalized index ends where a group does.
pub const GROUP_BLOCKS: u64 = 1 << GROUP_LEVEL;
/// The groups an anchor names (fewer only where the chain has fewer): 512 blocks.
pub const ANCHOR_GROUPS: u64 = 64;
/// The roles the tip index detects: `FROM`, `TO`, `TOPIC`, `BLOCK` and `AUTH`. Not `EMITTER`
/// and `WORD`, which an address's list does not show by default, and not `TRACE`.
pub const TIP_ROLES: u8 = 0xcb;

// A kind added here goes into `catalog::Dataset::known_kinds` (the head's) too.
pub(crate) const KIND_ANCHOR: u8 = 7;
pub(crate) const KIND_BUCKET: u8 = 8;

/// The anchor of the block with hash `hash`, for role set `roles`.
pub fn anchor_id(chain_id: u64, roles: u8, hash: &B256) -> B256 {
    keccak256(format!("eth:{chain_id}:addr1:tip:{roles}:{hash:#x}"))
}

/// Bucket `bucket` of the piece of level `level` whose last block has hash `hash`.
pub fn bucket_id(chain_id: u64, roles: u8, level: u8, hash: &B256, bucket: u32) -> B256 {
    keccak256(format!(
        "eth:{chain_id}:addr1:tip:{roles}:{level}:{hash:#x}:{bucket}"
    ))
}

/// The first block of the piece of level `level` that ends at block `last`.
pub fn first_of(level: u8, last: u64) -> Result<u64> {
    match level {
        BLOCK_LEVEL => Ok(last),
        GROUP_LEVEL if (last + 1).is_multiple_of(GROUP_BLOCKS) => Ok(last + 1 - GROUP_BLOCKS),
        GROUP_LEVEL => bail!("a group of the tip index does not end at block {last}"),
        _ => bail!("the tip index has no level {level}"),
    }
}

/// A piece as an anchor names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Named {
    /// The hash of its last block.
    pub hash: B256,
    /// Its bucket count.
    pub buckets: u32,
}

/// A piece with its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub level: u8,
    /// Its last block.
    pub last: u64,
    pub hash: B256,
    pub buckets: u32,
}

/// What covers the blocks up to `block` (kind 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    pub roles: u8,
    pub block: u64,
    /// The hash of the last block before the first one covered; zero when that is block 0.
    pub below: B256,
    /// The complete groups, oldest first.
    pub groups: Vec<Named>,
    /// The blocks after the last group, oldest first: `block` is the last of them, or ends
    /// the last group.
    pub blocks: Vec<Named>,
}

/// How many groups and single blocks the anchor of `block` names.
pub fn shape(block: u64) -> (u64, u64) {
    let n = block + 1;
    ((n / GROUP_BLOCKS).min(ANCHOR_GROUPS), n % GROUP_BLOCKS)
}

impl Anchor {
    /// The first block covered.
    pub fn first_block(&self) -> u64 {
        first_covered(self.block)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.check()?;
        let mut w = Writer::new(KIND_ANCHOR);
        w.u8(self.roles);
        w.u64(self.block);
        w.hash(&self.below);
        for p in self.groups.iter().chain(&self.blocks) {
            w.hash(&p.hash);
            w.u32(p.buckets);
        }
        Ok(w.0)
    }

    /// The anchor `payload` holds, read as the one of the block with hash `hash`. Its `block`
    /// is what the publisher states, and must be `expected` where the caller knows the number: a
    /// light-client header need not name it, but an anchor another one's `below` leads to is of
    /// the block before that one's [`Self::first_block`].
    pub fn decode(payload: &[u8], roles: u8, hash: &B256, expected: Option<u64>) -> Result<Self> {
        let mut r = Reader::new(payload, KIND_ANCHOR)?;
        let got = r.u8()?;
        ensure!(
            got == roles,
            "a tip anchor of roles {got:#04x}, not {roles:#04x}"
        );
        let block = r.u64()?;
        ensure!(block < u32::MAX as u64, "a tip anchor of block {block}");
        let below = r.hash()?;
        let (groups, blocks) = shape(block);
        let mut named = |n: u64| -> Result<Vec<Named>> {
            (0..n)
                .map(|_| {
                    Ok(Named {
                        hash: r.hash()?,
                        buckets: r.u32()?,
                    })
                })
                .collect()
        };
        let a = Self {
            roles,
            block,
            below,
            groups: named(groups)?,
            blocks: named(blocks)?,
        };
        r.finish()?;
        a.check()?;
        ensure!(
            a.hash() == *hash,
            "the tip anchor of block {hash} is another block's, {}",
            a.hash()
        );
        ensure!(
            expected.is_none_or(|n| n == block),
            "the tip anchor of block {hash} is of block {block}, not {}",
            expected.unwrap_or_default()
        );
        Ok(a)
    }

    fn check(&self) -> Result<()> {
        ensure!(
            (self.groups.len() as u64, self.blocks.len() as u64) == shape(self.block),
            "a tip anchor of block {} with {} groups and {} blocks",
            self.block,
            self.groups.len(),
            self.blocks.len()
        );
        ensure!(
            (self.below == B256::ZERO) == (self.first_block() == 0),
            "a tip anchor from block {} on that names {} below it",
            self.first_block(),
            self.below
        );
        ensure!(
            self.groups
                .iter()
                .chain(&self.blocks)
                .all(|p| p.buckets > 0),
            "a tip piece without buckets"
        );
        Ok(())
    }

    /// The hash of its block.
    pub fn hash(&self) -> B256 {
        // `shape` names at least one piece for any block.
        self.blocks
            .last()
            .or(self.groups.last())
            .map_or(B256::ZERO, |p| p.hash)
    }

    /// The pieces, newest first.
    pub fn pieces(&self) -> Vec<Piece> {
        let place = |level, last, p: &Named| Piece {
            level,
            last,
            hash: p.hash,
            buckets: p.buckets,
        };
        let blocks =
            (self.blocks.iter().rev().zip(0..)).map(|(p, i)| place(BLOCK_LEVEL, self.block - i, p));
        // Of the last group; none is named when there is no complete one.
        let end = (self.block + 1) / GROUP_BLOCKS * GROUP_BLOCKS;
        let groups = (self.groups.iter().rev().zip(0..))
            .map(|(p, i)| place(GROUP_LEVEL, end - 1 - i * GROUP_BLOCKS, p));
        blocks.chain(groups).collect()
    }

    /// The pieces a reader adds to a finalized index that ends at block `last`, hash
    /// `last_hash` (the last of a unit), newest first, and the hash of the block whose anchor
    /// goes on below, if this one does not reach that far down. An error when this anchor's
    /// chain does not hold that block: the two indexes disagree. None when the finalized
    /// index reaches as far; one that reaches past this block is not compared.
    pub fn above(&self, last: u64, last_hash: &B256) -> Result<(Vec<Piece>, Option<B256>)> {
        ensure!(
            (last + 1).is_multiple_of(GROUP_BLOCKS),
            "a finalized index that ends at block {last}, inside a group"
        );
        if last >= self.block {
            ensure!(
                last > self.block || self.hash() == *last_hash,
                "block {last} is {} at the head, and {last_hash} in the finalized index",
                self.hash()
            );
            return Ok((Vec::new(), None));
        }
        let mut pieces = self.pieces();
        let first = self.first_block();
        if last + 1 < first {
            return Ok((pieces, Some(self.below)));
        }
        let at = if last + 1 == first {
            self.below
        } else {
            // A group ends at `last`: it is among them.
            pieces
                .iter()
                .find(|p| p.last == last)
                .map_or(B256::ZERO, |p| p.hash)
        };
        ensure!(
            at == *last_hash,
            "block {last} is {at} below the head, and {last_hash} in the finalized index"
        );
        pieces.retain(|p| p.last > last);
        Ok((pieces, None))
    }
}

/// The first block the anchor of `block` covers.
pub fn first_covered(block: u64) -> u64 {
    ((block + 1) / GROUP_BLOCKS - shape(block).0) * GROUP_BLOCKS
}

/// Bucket `bucket` of a piece (kind 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    pub roles: u8,
    pub level: u8,
    /// The piece's last block.
    pub last: u64,
    pub bucket: u32,
    pub body: BucketBody,
}

impl Bucket {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let base = first_of(self.level, self.last)?;
        let mut w = Writer::new(KIND_BUCKET);
        w.u8(self.roles);
        w.u8(self.level);
        w.u64(self.last);
        w.u32(self.bucket);
        match &self.body {
            BucketBody::Inline(records) => {
                w.u8(0);
                w.u32(u32::try_from(records.len())?);
                for rec in records {
                    rec.encode(&mut w.0, base);
                }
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
        Ok(w.0)
    }

    /// `payload`, read as bucket `bucket` of `piece`: it must be that bucket.
    pub fn decode(payload: &[u8], roles: u8, piece: &Piece, bucket: u32) -> Result<Self> {
        ensure!(
            payload.len() <= PAGE_SIZE,
            "tip bucket of {} bytes (should have been paged)",
            payload.len()
        );
        let base = first_of(piece.level, piece.last)?;
        let mut r = Reader::new(payload, KIND_BUCKET)?;
        let got = (r.u8()?, r.u8()?, r.u64()?, r.u32()?);
        let want = (roles, piece.level, piece.last, bucket);
        ensure!(
            got == want,
            "a tip bucket of (roles, level, last block, bucket) {got:?}, not {want:?}"
        );
        let body = match r.u8()? {
            0 => {
                let count = r.u32()?;
                let mut rest = r.0;
                let records = (0..count)
                    .map(|_| AddressRecord::decode(&mut rest, base, piece.last))
                    .collect::<Result<Vec<_>>>()?;
                r.0 = rest;
                check_fp_order(&records)?;
                check_roles(&records, roles)?;
                BucketBody::Inline(records)
            }
            1 => {
                let (count, pages) = (r.u32()?, r.u32()?);
                ensure!(
                    pages > 0 && pages <= count,
                    "paged tip bucket with {pages} pages for {count} records"
                );
                BucketBody::Paged {
                    count,
                    pages,
                    pages_ref: r.hash()?,
                }
            }
            p => bail!("tip bucket paged flag {p}"),
        };
        r.finish()?;
        Ok(Self {
            roles,
            level: piece.level,
            last: piece.last,
            bucket,
            body,
        })
    }
}

/// No entry has a role the index says it does not hold.
fn check_entry_roles(entries: &[Entry], roles: u8) -> Result<()> {
    match entries.iter().find(|e| e.roles & !roles != 0) {
        Some(e) => bail!(
            "a tip entry of roles {:#04x}, not all in {roles:#04x}",
            e.roles
        ),
        None => Ok(()),
    }
}

fn check_roles(records: &[AddressRecord], roles: u8) -> Result<()> {
    records.iter().try_for_each(|r| match &r.entries {
        Entries::Inline(e) => check_entry_roles(e, roles),
        Entries::Spilled { .. } => Ok(()), // `spilled` checks them
    })
}

/// The bucket of address `a` in `piece`.
pub fn bucket(piece: &Piece, a: &Address) -> u32 {
    bucket_of(&address_hash(a), piece.buckets)
}

/// What bucket `payload` of `piece`, the one `a` belongs to, gives for `a`.
pub fn bucket_records(payload: &[u8], roles: u8, piece: &Piece, a: &Address) -> Result<BucketHit> {
    let b = Bucket::decode(payload, roles, piece, bucket(piece, a))?;
    Ok(match b.body {
        BucketBody::Inline(records) => BucketHit::Records(records_of(records, &address_hash(a))),
        BucketBody::Paged {
            count,
            pages,
            pages_ref,
        } => BucketHit::Paged {
            count,
            pages,
            pages_ref,
        },
    })
}

/// `a`'s records in the pages file of a paged bucket of `piece`, read whole (`count` records
/// on `page_count` pages, from the bucket): exactly the file the publisher writes for its records.
pub fn paged_records(
    roles: u8,
    piece: &Piece,
    file: &[u8],
    count: u32,
    page_count: u32,
    a: &Address,
) -> Result<Vec<AddressRecord>> {
    let base = first_of(piece.level, piece.last)?;
    let file_pages = pages(file)?;
    ensure!(
        file_pages.len() == page_count as usize,
        "the pages file of a tip bucket has {} pages, its record says {page_count}",
        file_pages.len()
    );
    let mut records = Vec::new();
    for page in file_pages {
        records.extend(decode_bucket_page(page, base, piece.last)?);
    }
    check_fp_order(&records)?;
    ensure!(
        records.len() == count as usize && bucket_pages_file(&records, base) == file,
        "the pages file of a tip bucket is not the one of its {count} records"
    );
    check_roles(&records, roles)?;
    Ok(records_of(records, &address_hash(a)))
}

/// The entries in the spill file of a record of `piece`, read whole (`count` entries, from
/// the record): exactly the file the publisher writes for them.
pub fn spilled(roles: u8, piece: &Piece, file: &[u8], count: u64) -> Result<Vec<Entry>> {
    let base = first_of(piece.level, piece.last)?;
    let mut entries: Vec<Entry> = Vec::new();
    for page in pages(file)? {
        entries.extend(decode_spill_page(page, base, piece.last)?);
    }
    ensure!(
        entries
            .windows(2)
            .all(|w| (w[0].block, w[0].slot) < (w[1].block, w[1].slot)),
        "spill entries not ascending across pages"
    );
    ensure!(
        entries.len() as u64 == count && spill_file(&entries) == file,
        "a tip spill file is not the one of its {count} entries"
    );
    check_entry_roles(&entries, roles)?;
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::super::cover::fingerprint;
    use super::*;

    fn hash(n: u64) -> B256 {
        keccak256(n.to_be_bytes())
    }

    fn anchor(block: u64) -> Anchor {
        let (groups, blocks) = shape(block);
        let end = (block + 1) / GROUP_BLOCKS;
        let first = first_covered(block);
        Anchor {
            roles: TIP_ROLES,
            block,
            below: if first == 0 {
                B256::ZERO
            } else {
                hash(first - 1)
            },
            groups: (end - groups..end)
                .map(|g| Named {
                    hash: hash(g * GROUP_BLOCKS + GROUP_BLOCKS - 1),
                    buckets: 40,
                })
                .collect(),
            blocks: (block + 1 - blocks..=block)
                .map(|b| Named {
                    hash: hash(b),
                    buckets: 5,
                })
                .collect(),
        }
    }

    #[test]
    fn an_anchor_is_one_record_and_its_pieces_tile_its_blocks() {
        for block in [0, 6, 7, 8, 510, 511, 512, 519, 26_710_015, 26_710_022] {
            let a = anchor(block);
            let enc = a.encode().unwrap();
            assert!(enc.len() <= PAGE_SIZE, "{}", enc.len());
            assert_eq!(
                Anchor::decode(&enc, TIP_ROLES, &hash(block), None).unwrap(),
                a
            );
            let mut next = block;
            for p in a.pieces() {
                assert_eq!((p.last, p.hash), (next, hash(next)));
                next = first_of(p.level, p.last).unwrap().wrapping_sub(1);
            }
            assert_eq!(next.wrapping_add(1), a.first_block());
        }
        assert_eq!(anchor(26_710_022).first_block(), 26_710_016 - 512);
    }

    #[test]
    fn an_anchor_of_another_block_role_set_or_shape_is_refused() {
        let a = anchor(1000);
        let enc = a.encode().unwrap();
        assert!(Anchor::decode(&enc, TIP_ROLES, &hash(999), None).is_err());
        // One that is validly encoded and named, of another block than the reader goes on at.
        assert!(Anchor::decode(&enc, TIP_ROLES, &hash(1000), Some(1000)).is_ok());
        let e = Anchor::decode(&enc, TIP_ROLES, &hash(1000), Some(1008)).unwrap_err();
        assert!(e.to_string().ends_with("is of block 1000, not 1008"), "{e}");
        assert!(Anchor::decode(&enc, 0xdf, &hash(1000), None).is_err());
        assert!(Anchor::decode(&enc[..enc.len() - 1], TIP_ROLES, &hash(1000), None).is_err());
        assert!(Anchor::decode(&[&enc[..], &[0]].concat(), TIP_ROLES, &hash(1000), None).is_err());
        let mut short = a.clone();
        short.groups.remove(0);
        assert!(short.encode().is_err());
        let mut empty = a.clone();
        empty.blocks[0].buckets = 0;
        assert!(empty.encode().is_err());
        let mut from_zero = a;
        from_zero.below = B256::ZERO;
        assert!(from_zero.encode().is_err());
    }

    #[test]
    fn a_reader_takes_the_pieces_above_the_finalized_index() {
        let a = anchor(1002); // groups to 999, then 1000, 1001, 1002; from 488 on
        assert_eq!(a.first_block(), 488);
        let (p, below) = a.above(959, &hash(959)).unwrap();
        assert_eq!(below, None);
        let lasts: Vec<u64> = p.iter().map(|p| p.last).collect();
        assert_eq!(lasts, [1002, 1001, 1000, 999, 991, 983, 975, 967]);
        // Its last block is on another branch.
        assert!(a.above(959, &hash(1)).is_err());
        assert!(a.above(958, &hash(958)).is_err());
        // Exactly down to what is covered, and further.
        assert_eq!(a.above(487, &hash(487)).unwrap().0.len(), 67);
        assert!(a.above(487, &hash(1)).is_err());
        assert_eq!(a.above(447, &hash(447)).unwrap().1, Some(hash(487)));
        // The finalized index is as far, or further.
        assert_eq!(a.above(1007, &hash(1007)).unwrap(), (vec![], None));
        let a = anchor(1007);
        assert_eq!(a.above(1007, &hash(1007)).unwrap(), (vec![], None));
        assert!(a.above(1007, &hash(1)).is_err());
    }

    #[test]
    fn a_bucket_is_read_as_the_one_asked_for() {
        let a = Address::repeat_byte(7);
        let piece = Piece {
            level: GROUP_LEVEL,
            last: 1007,
            hash: hash(1007),
            buckets: 1,
        };
        let rec = AddressRecord {
            fp: fingerprint(&address_hash(&a)),
            entries: Entries::Inline(vec![Entry {
                block: 1003,
                slot: 4,
                roles: 1,
            }]),
        };
        let b = Bucket {
            roles: TIP_ROLES,
            level: GROUP_LEVEL,
            last: 1007,
            bucket: 0,
            body: BucketBody::Inline(vec![rec.clone()]),
        };
        let enc = b.encode().unwrap();
        assert_eq!(Bucket::decode(&enc, TIP_ROLES, &piece, 0).unwrap(), b);
        assert_eq!(
            bucket_records(&enc, TIP_ROLES, &piece, &a).unwrap(),
            BucketHit::Records(vec![rec])
        );
        assert_eq!(
            bucket_records(&enc, TIP_ROLES, &piece, &Address::ZERO).unwrap(),
            BucketHit::Records(vec![])
        );
        assert!(Bucket::decode(&enc, TIP_ROLES, &piece, 1).is_err());
        assert!(Bucket::decode(&enc, 0xdf, &piece, 0).is_err());
        // An entry of a role the index says it does not hold.
        let mut wrong = b.clone();
        let BucketBody::Inline(records) = &mut wrong.body else {
            unreachable!()
        };
        let Entries::Inline(e) = &mut records[0].entries else {
            unreachable!()
        };
        e[0].roles = 0x20;
        assert!(Bucket::decode(&wrong.encode().unwrap(), TIP_ROLES, &piece, 0).is_err());
        let other = Piece {
            last: 1015,
            ..piece
        };
        assert!(Bucket::decode(&enc, TIP_ROLES, &other, 0).is_err());
        assert!(first_of(GROUP_LEVEL, 1006).is_err());
        assert!(first_of(1, 1007).is_err());
    }

    #[test]
    fn a_file_is_read_whole_and_only_as_the_publisher_writes_it() {
        let piece = Piece {
            level: GROUP_LEVEL,
            last: 1007,
            hash: hash(1007),
            buckets: 1,
        };
        let entries: Vec<Entry> = (0..4000)
            .map(|i| Entry {
                block: 1000 + i / 500,
                slot: (i % 500) as u32 + 1,
                roles: 2,
            })
            .collect();
        let file = spill_file(&entries);
        assert!(file.len() > PAGE_SIZE);
        assert_eq!(spilled(TIP_ROLES, &piece, &file, 4000).unwrap(), entries);
        assert!(spilled(TIP_ROLES, &piece, &file, 3999).is_err());
        // A role the index says it does not hold.
        assert!(spilled(TIP_ROLES & !entries[0].roles, &piece, &file, 4000).is_err());
        let swapped = [&file[PAGE_SIZE..], &file[..PAGE_SIZE]].concat();
        assert!(spilled(TIP_ROLES, &piece, &swapped, 4000).is_err());

        let mut records: Vec<AddressRecord> = (0..600u64)
            .map(|i| AddressRecord {
                fp: fingerprint(&address_hash(&Address::left_padding_from(&i.to_be_bytes()))),
                entries: Entries::Inline(vec![entries[i as usize]]),
            })
            .collect();
        records.sort_by_key(|r| r.fp);
        let file = bucket_pages_file(&records, 1000);
        assert!(file.len() > PAGE_SIZE);
        let a = Address::left_padding_from(&7u64.to_be_bytes());
        let n = (file.len().div_ceil(PAGE_SIZE)) as u32;
        let got = paged_records(TIP_ROLES, &piece, &file, 600, n, &a).unwrap();
        assert_eq!(got[0].entries, Entries::Inline(vec![entries[7]]));
        assert!(paged_records(TIP_ROLES, &piece, &file, 599, n, &a).is_err());
        assert!(paged_records(TIP_ROLES & !entries[7].roles, &piece, &file, 600, n, &a).is_err());
        assert!(paged_records(TIP_ROLES, &piece, &file, 600, n + 1, &a).is_err());
    }

    #[test]
    fn identifiers() {
        let h = B256::repeat_byte(0xab);
        assert_eq!(
            anchor_id(1, TIP_ROLES, &h),
            keccak256(format!("eth:1:addr1:tip:203:0x{}", "ab".repeat(32)))
        );
        assert_eq!(
            bucket_id(1, TIP_ROLES, 3, &h, 12),
            keccak256(format!("eth:1:addr1:tip:203:3:0x{}:12", "ab".repeat(32)))
        );
    }
}
