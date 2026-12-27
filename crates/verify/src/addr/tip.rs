//! Reading addr1's **tip index** for one address: which bucket of a piece is its, and its
//! records there. The records and files themselves are the format crate's, re-exported here.

use alloy_primitives::Address;
use anyhow::Result;

pub use ethswarm_format::addr::tip::*;

use super::cover::bucket_of;
use super::layout::{AddressRecord, BucketBody};
use super::read::{BucketHit, address_hash, records_of};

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
    use alloy_primitives::B256;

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
