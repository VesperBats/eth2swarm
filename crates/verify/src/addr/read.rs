//! What a reader of addr1 checks of each record before it uses it (`docs/address-index.md`,
//! "Client lookup"), for the browser's reader: a head against the origin (tx1 shares the head
//! format, this check and the slices a lookup reads), a slice descriptor against the slice it
//! was read for, a bucket or a page of a paged bucket against the address looked up, a spill
//! page against its slice. The SOC signatures and the files' chunks are checked by the caller
//! ([`crate::soc`], [`crate::file`]); the entries are index claims until a block shows them.

use std::cmp::Ordering;

use alloy_primitives::{Address, B256, keccak256};
use anyhow::{Result, ensure};

use super::cover::{SliceId, bucket_of, fingerprint, held, resolve};
use super::layout::{
    AddressRecord, BucketBody, BucketRecord, Entry, HeadRecord, SliceRecord, decode_bucket_page,
    held_first_block, spill_page as decode_spill,
};

/// The slices a lookup reads for head `head`, newest first: the resolved cover (pending
/// merges expanded), without the slices that end before the index's start. The same for
/// addr1 and tx1.
pub fn slices(head: &HeadRecord) -> Vec<SliceId> {
    let mut out: Vec<SliceId> = resolve(head.units, &head.pending)
        .into_iter()
        .filter(|s| !held(*s, head.first_unit).is_empty())
        .collect();
    out.reverse();
    out
}

/// Head update `n` of an index whose origin is `origin`: it announces `N0 + n` units and the
/// origin's start.
pub fn head(origin: &HeadRecord, n: u64, payload: &[u8]) -> Result<HeadRecord> {
    let head = HeadRecord::decode(payload)?;
    ensure!(
        Some(head.units) == origin.units.checked_add(n),
        "head update {n} announces {} units, expected {} + {n}",
        head.units,
        origin.units
    );
    ensure!(
        head.first_unit == origin.first_unit,
        "head update {n} starts at block {}, the origin at {}",
        head.first_block(),
        origin.first_block()
    );
    Ok(head)
}

/// The descriptor of slice `s` in an index from unit `first_unit`: the record of `s`, starting
/// where that index makes it start.
pub fn slice(s: SliceId, first_unit: u64, payload: &[u8]) -> Result<SliceRecord> {
    let rec = SliceRecord::decode(payload)?;
    ensure!(
        (rec.level, rec.index) == s,
        "slice ({}, {}) holds the record of ({}, {})",
        s.0,
        s.1,
        rec.level,
        rec.index
    );
    ensure!(
        !held(s, first_unit).is_empty(),
        "slice ({}, {}) ends before the index starts at unit {first_unit}",
        s.0,
        s.1
    );
    let first = held_first_block(s.0, s.1, first_unit);
    ensure!(
        rec.first_block == first,
        "slice ({}, {}) starts at block {}, the index makes it start at {first}",
        s.0,
        s.1,
        rec.first_block
    );
    Ok(rec)
}

/// A descriptor's payload decoded again, once [`slice`] has checked it (the browser's module
/// keeps no state between calls).
pub fn slice_record(payload: &[u8]) -> Result<SliceRecord> {
    SliceRecord::decode(payload)
}

/// The hash an address's bucket and fingerprint come from.
pub fn address_hash(a: &Address) -> B256 {
    keccak256(a.as_slice())
}

/// The bucket of address `a` in a slice with descriptor `slice`.
pub fn bucket(slice: &SliceRecord, a: &Address) -> u32 {
    bucket_of(&address_hash(a), slice.bucket_count)
}

fn matching(records: Vec<AddressRecord>, a: &Address) -> Vec<AddressRecord> {
    let fp = fingerprint(&address_hash(a));
    records.into_iter().filter(|r| r.fp == fp).collect()
}

/// What a bucket gives for an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketHit {
    /// The records with the address's fingerprint, from an inline bucket (usually one, none
    /// when the slice does not hold the address, more on a fingerprint collision).
    Records(Vec<AddressRecord>),
    /// The records are in a pages file: search its pages ([`page`]).
    Paged {
        count: u32,
        pages: u32,
        pages_ref: B256,
    },
}

/// Decodes bucket `payload` of slice `slice`, checks that it is the bucket `a` belongs to, and
/// returns what it gives for `a`.
pub fn bucket_records(slice: &SliceRecord, payload: &[u8], a: &Address) -> Result<BucketHit> {
    let b = BucketRecord::decode(payload, slice.first_block)?;
    ensure!(
        (b.level, b.index) == (slice.level, slice.index),
        "bucket of slice ({}, {}) where ({}, {}) was asked",
        b.level,
        b.index,
        slice.level,
        slice.index
    );
    let k = bucket(slice, a);
    ensure!(b.bucket == k, "bucket {} where {k} was asked", b.bucket);
    Ok(match b.body {
        BucketBody::Inline(records) => BucketHit::Records(matching(records, a)),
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

/// One page of a paged bucket of `slice`, read for address `a`: how the page's first
/// fingerprint compares with `a`'s (the search over the pages steps by it, as tx1's: `a`'s
/// records start on the last page whose first fingerprint is below it, or on page 0, and run
/// on into the pages whose first fingerprint equals it), and `a`'s records on the page.
pub fn page(
    slice: &SliceRecord,
    page: &[u8],
    a: &Address,
) -> Result<(Ordering, Vec<AddressRecord>)> {
    let records = decode_bucket_page(page, slice.first_block, slice.last_block())?;
    let first = records[0].fp;
    Ok((
        first.cmp(&fingerprint(&address_hash(a))),
        matching(records, a),
    ))
}

/// One page of a spill file of a record of `slice`, read on its own (a full page unless it is
/// the last, which is unpadded): its entries, ascending.
pub fn spill_page(slice: &SliceRecord, page: &[u8], last_page: bool) -> Result<Vec<Entry>> {
    decode_spill(page, slice.first_block, slice.last_block(), last_page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::B256;

    fn origin() -> HeadRecord {
        HeadRecord {
            first_unit: 5,
            units: 13,
            last_block_hash: B256::ZERO,
            last_block_timestamp: 0,
            pending: vec![],
        }
    }

    #[test]
    fn a_head_announces_n0_plus_n_units_from_the_origin_s_start() {
        let o = origin();
        let h = HeadRecord {
            units: 15,
            ..o.clone()
        };
        assert_eq!(head(&o, 2, &h.encode()).unwrap(), h);
        assert!(head(&o, 1, &h.encode()).is_err());
        let moved = HeadRecord {
            first_unit: 6,
            ..h.clone()
        };
        assert!(head(&o, 2, &moved.encode()).is_err());
        assert!(head(&o, u64::MAX, &h.encode()).is_err());
    }
}
