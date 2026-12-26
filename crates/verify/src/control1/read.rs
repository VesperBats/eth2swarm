//! What a control1 reader checks of each record before it uses it (`docs/control-index.md`,
//! "Client lookup"): a head against the origin, a part's descriptor against the part and the
//! head it was read for, a bucket and a page against the controller looked up. The SOC
//! signatures and the files' chunks are checked by the caller ([`crate::soc`],
//! [`crate::file`]). What comes out is the publisher's claim: [`super::safe::check`],
//! [`super::admin::admin`] and [`super::ownable::answer`] prove or refute one entry, and nothing shows an entry that was left out.

use std::cmp::Ordering;

use alloy_primitives::{Address, B256, keccak256};
use anyhow::{Result, ensure};

use super::layout::{
    BASE, BucketBody, BucketRecord, ControllerRecord, HeadRecord, PartRecord, decode_page,
};
use crate::addr::cover::{SliceId, bucket_of, cover, fingerprint};

/// The parts a lookup reads for `head`, newest first, the base last.
pub fn parts(head: &HeadRecord) -> Vec<SliceId> {
    let mut out = cover((head.units - head.base) as u64);
    out.reverse();
    out.push(BASE);
    out
}

/// Head update `n` checked against the origin: `N0 + n` units, on a base the index can have by
/// then.
pub fn head(origin: &HeadRecord, n: u64, payload: &[u8]) -> Result<HeadRecord> {
    let h = HeadRecord::decode(payload)?;
    ensure!(
        h.units as u64 == origin.units as u64 + n,
        "head update {n} has {} units, the origin {}",
        h.units,
        origin.units
    );
    ensure!(
        h.base >= origin.base,
        "head update {n} is on base {}, before the origin's {}",
        h.base,
        origin.base
    );
    ensure!(
        n > 0 || h == *origin,
        "head update 0 differs from the origin"
    );
    Ok(h)
}

/// The origin: the first head, which is on the base it was published with.
pub fn origin(payload: &[u8]) -> Result<HeadRecord> {
    let o = HeadRecord::decode(payload)?;
    ensure!(
        o.base == o.units,
        "an origin of {} units on base {}",
        o.units,
        o.base
    );
    Ok(o)
}

/// The descriptor of `part` of base `base`.
pub fn part(base: u32, part: SliceId, payload: &[u8]) -> Result<PartRecord> {
    let rec = PartRecord::decode(payload)?;
    ensure!(
        (rec.base, rec.part) == (base, part),
        "part {part:?} of base {base} holds the record of {:?} of base {}",
        rec.part,
        rec.base
    );
    Ok(rec)
}

/// The bucket of controller `a` in a part.
pub fn bucket(part: &PartRecord, a: &Address) -> u32 {
    bucket_of(&keccak256(a), part.bucket_count)
}

/// Bucket `k` of `part`.
pub fn bucket_record(part: &PartRecord, payload: &[u8], k: u32) -> Result<BucketRecord> {
    let b = BucketRecord::decode(payload)?;
    ensure!(
        (b.base, b.part, b.bucket) == (part.base, part.part, k),
        "bucket {k} of {:?} of base {} holds bucket {} of {:?} of base {}",
        part.part,
        part.base,
        b.bucket,
        b.part,
        b.base
    );
    Ok(b)
}

/// What a bucket gives for a controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketHit {
    /// The records with the controller's fingerprint (none: not in this part).
    Records(Vec<ControllerRecord>),
    /// The records are in a pages file: search it with [`page`].
    Paged {
        count: u32,
        pages: u32,
        pages_ref: B256,
    },
}

/// The records of `records` with the fingerprint of the controller with hash `h`.
pub fn records_of(mut records: Vec<ControllerRecord>, h: &B256) -> Vec<ControllerRecord> {
    let fp = fingerprint(h);
    records.retain(|r| r.fp == fp);
    records
}

/// What the bucket of `a` gives for `a`, checked to be that bucket.
pub fn bucket_records(part: &PartRecord, payload: &[u8], a: &Address) -> Result<BucketHit> {
    Ok(match bucket_record(part, payload, bucket(part, a))?.body {
        BucketBody::Inline(records) => BucketHit::Records(records_of(records, &keccak256(a))),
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

/// One page of a paged bucket, read for `a`: how the page's first fingerprint compares with
/// `a`'s (what the search over the pages steps by), and the records the page has for it.
pub fn page(bytes: &[u8], a: &Address) -> Result<(Ordering, Vec<ControllerRecord>)> {
    let h = keccak256(a);
    let records = decode_page(bytes)?;
    Ok((records[0].fp.cmp(&fingerprint(&h)), records_of(records, &h)))
}

#[cfg(test)]
mod tests {
    use super::super::KindRule;
    use super::*;
    use crate::control1::layout::{Entries, Entry, pages_file};

    fn head_at(base: u32, units: u32) -> HeadRecord {
        HeadRecord {
            base,
            units,
            last_block_hash: B256::ZERO,
            last_block_timestamp: 0,
            kinds: vec![KindRule { kind: 1, rule: 1 }],
        }
    }

    #[test]
    fn a_head_reads_the_cover_from_its_base_and_the_base() {
        assert_eq!(parts(&head_at(100, 100)), vec![BASE]);
        // 13 units after the base: (3, 0), (2, 2), (0, 12).
        assert_eq!(
            parts(&head_at(100, 113)),
            vec![(0, 12), (2, 2), (3, 0), BASE]
        );
    }

    #[test]
    fn heads_follow_the_origin() {
        let o = origin(&head_at(100, 100).encode()).unwrap();
        assert!(origin(&head_at(100, 101).encode()).is_err());
        assert!(head(&o, 3, &head_at(100, 103).encode()).is_ok());
        assert!(head(&o, 3, &head_at(103, 103).encode()).is_ok(), "a rebase");
        assert!(head(&o, 3, &head_at(100, 104).encode()).is_err());
        assert!(head(&o, 3, &head_at(99, 103).encode()).is_err());
        let other = HeadRecord {
            last_block_timestamp: 1,
            ..o.clone()
        };
        assert!(head(&o, 0, &other.encode()).is_err());
    }

    #[test]
    fn a_bucket_is_the_controller_s_of_that_part() {
        let a = Address::repeat_byte(4);
        let rec = PartRecord {
            base: 7,
            part: (0, 1),
            last_block_hash: B256::ZERO,
            bucket_count: 50,
            controllers: 1,
            entries: 1,
            unresolved: 0,
            kinds: vec![KindRule { kind: 1, rule: 1 }],
            buckets_root: B256::ZERO,
        };
        assert!(part(7, (0, 1), &rec.encode()).is_ok());
        assert!(part(7, (0, 2), &rec.encode()).is_err());
        assert!(part(8, (0, 1), &rec.encode()).is_err());
        let mine = ControllerRecord {
            fp: fingerprint(&keccak256(a)),
            entries: Entries::Inline(vec![Entry {
                contract: Address::repeat_byte(9),
                kind: 1,
            }]),
        };
        let other = ControllerRecord {
            fp: [0; 8],
            ..mine.clone()
        };
        let mut b = BucketRecord {
            base: 7,
            part: (0, 1),
            bucket: bucket(&rec, &a),
            body: BucketBody::Inline(vec![other.clone(), mine.clone()]),
        };
        assert_eq!(
            bucket_records(&rec, &b.encode(), &a).unwrap(),
            BucketHit::Records(vec![mine.clone()])
        );
        b.bucket ^= 1;
        assert!(bucket_records(&rec, &b.encode(), &a).is_err());
        b.bucket ^= 1;
        b.base = 8;
        assert!(bucket_records(&rec, &b.encode(), &a).is_err());
        let (first, found) = page(&pages_file(&[other, mine.clone()]), &a).unwrap();
        assert_eq!((first, found), (Ordering::Less, vec![mine]));
    }
}
