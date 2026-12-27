//! Reading addr1's **tip index**: the pieces above a finalized index, and for one address its
//! bucket of a piece and its records there. The records and files themselves are the format
//! crate's, re-exported here.

use alloy_primitives::{Address, B256};
use anyhow::{Result, ensure};

pub use ethswarm_format::addr::tip::{
    ANCHOR_GROUPS, Anchor, BLOCK_LEVEL, Bucket, GROUP_BLOCKS, GROUP_LEVEL, Named, Piece, TIP_ROLES,
    anchor_id, bucket_id, first_covered, first_of, paged, shape, spilled,
};

use super::cover::bucket_of;
use super::layout::{AddressRecord, BucketBody};
use super::read::{BucketHit, address_hash, records_of};

/// The pieces a reader adds to a finalized index that ends at block `last`, hash
/// `last_hash` (the last of a unit), newest first, and the hash of the block whose anchor
/// goes on below, if `anchor` does not reach that far down. An error when `anchor`'s
/// chain does not hold that block: the two indexes disagree. None when the finalized
/// index reaches as far; one that reaches past its block is not compared.
pub fn above(anchor: &Anchor, last: u64, last_hash: &B256) -> Result<(Vec<Piece>, Option<B256>)> {
    ensure!(
        (last + 1).is_multiple_of(GROUP_BLOCKS),
        "a finalized index that ends at block {last}, inside a group"
    );
    if last >= anchor.block {
        ensure!(
            last > anchor.block || anchor.hash() == *last_hash,
            "block {last} is {} at the head, and {last_hash} in the finalized index",
            anchor.hash()
        );
        return Ok((Vec::new(), None));
    }
    let mut pieces = anchor.pieces();
    let first = anchor.first_block();
    if last + 1 < first {
        return Ok((pieces, Some(anchor.below)));
    }
    let at = if last + 1 == first {
        anchor.below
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

/// `a`'s records in the pages file of a paged bucket of `piece`, read whole and checked by
/// [`paged`].
pub fn paged_records(
    roles: u8,
    piece: &Piece,
    file: &[u8],
    count: u32,
    page_count: u32,
    a: &Address,
) -> Result<Vec<AddressRecord>> {
    let records = paged(roles, piece, file, count, page_count)?;
    Ok(records_of(records, &address_hash(a)))
}

#[cfg(test)]
mod tests {
    use alloy_primitives::keccak256;

    use super::super::cover::fingerprint;
    use super::super::layout::{Entries, Entry, PAGE_SIZE, bucket_pages_file};
    use super::*;

    const PIECE: Piece = Piece {
        level: GROUP_LEVEL,
        last: 1007,
        hash: B256::ZERO,
        buckets: 1,
    };

    fn address(i: u64) -> Address {
        Address::left_padding_from(&i.to_be_bytes())
    }

    fn record(i: u64) -> AddressRecord {
        AddressRecord {
            fp: fingerprint(&address_hash(&address(i))),
            entries: Entries::Inline(vec![Entry {
                block: 1000 + i / 500,
                slot: (i % 500) as u32 + 1,
                roles: 2,
            }]),
        }
    }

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
    fn a_reader_takes_the_pieces_above_the_finalized_index() {
        let a = anchor(1002); // groups to 999, then 1000, 1001, 1002; from 488 on
        assert_eq!(a.first_block(), 488);
        let (p, below) = above(&a, 959, &hash(959)).unwrap();
        assert_eq!(below, None);
        let lasts: Vec<u64> = p.iter().map(|p| p.last).collect();
        assert_eq!(lasts, [1002, 1001, 1000, 999, 991, 983, 975, 967]);
        // Its last block is on another branch.
        assert!(above(&a, 959, &hash(1)).is_err());
        assert!(above(&a, 958, &hash(958)).is_err());
        // Exactly down to what is covered, and further.
        assert_eq!(above(&a, 487, &hash(487)).unwrap().0.len(), 67);
        assert!(above(&a, 487, &hash(1)).is_err());
        assert_eq!(above(&a, 447, &hash(447)).unwrap().1, Some(hash(487)));
        // The finalized index is as far, or further.
        assert_eq!(above(&a, 1007, &hash(1007)).unwrap(), (vec![], None));
        let a = anchor(1007);
        assert_eq!(above(&a, 1007, &hash(1007)).unwrap(), (vec![], None));
        assert!(above(&a, 1007, &hash(1)).is_err());
    }

    #[test]
    fn a_bucket_gives_the_records_of_the_address_asked_for() {
        let enc = Bucket {
            roles: TIP_ROLES,
            level: GROUP_LEVEL,
            last: 1007,
            bucket: 0,
            body: BucketBody::Inline(vec![record(7)]),
        }
        .encode()
        .unwrap();
        assert_eq!(
            bucket_records(&enc, TIP_ROLES, &PIECE, &address(7)).unwrap(),
            BucketHit::Records(vec![record(7)])
        );
        assert_eq!(
            bucket_records(&enc, TIP_ROLES, &PIECE, &address(8)).unwrap(),
            BucketHit::Records(vec![])
        );
    }

    #[test]
    fn a_paged_bucket_gives_the_records_of_the_address_asked_for() {
        let mut records: Vec<AddressRecord> = (0..600).map(record).collect();
        records.sort_by_key(|r| r.fp);
        let file = bucket_pages_file(&records, 1000);
        let n = file.len().div_ceil(PAGE_SIZE) as u32;
        assert!(n > 1);
        let got = |a| paged_records(TIP_ROLES, &PIECE, &file, 600, n, &a).unwrap();
        assert_eq!(got(address(7)), [record(7)]);
        assert_eq!(got(address(600)), []);
        assert!(paged_records(TIP_ROLES, &PIECE, &file, 599, n, &address(7)).is_err());
    }
}
