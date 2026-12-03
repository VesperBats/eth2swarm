//! Reading tx1 (`docs/tx-index.md`, "Client lookup"), without I/O: which slices to read,
//! which bucket of a slice holds a hash, and the candidates a bucket or a page gives. The
//! caller fetches the chunks; a candidate is only an answer once it is verified against the
//! block (blocks1), which this module does not do.

use alloy::primitives::B256;
use anyhow::{Result, ensure};

use super::layout::{
    TxBucketBody, TxBucketRecord, TxRecord, TxSliceRecord, decode_page, fingerprint,
};
use crate::addr::layout::{HeadRecord, PAGE_SIZE};
use crate::addr::slice::{SliceId, bucket_of, held, resolve};

/// The slices a lookup reads for head `head`, newest first: the resolved cover (pending
/// merges expanded), without the slices that end before the index's start.
#[cfg_attr(not(test), allow(dead_code))]
pub fn slices(head: &HeadRecord) -> Vec<SliceId> {
    let mut out: Vec<SliceId> = resolve(head.units, &head.pending)
        .into_iter()
        .filter(|s| !held(*s, head.first_unit).is_empty())
        .collect();
    out.reverse();
    out
}

/// The bucket of `t` in a slice with descriptor `slice`.
pub fn bucket(slice: &TxSliceRecord, t: &B256) -> u32 {
    bucket_of(t, slice.bucket_count)
}

/// What a bucket gives for a hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketHit {
    /// Candidates `(block, position)` from an inline bucket (empty: not in this slice).
    Candidates(Vec<(u64, u32)>),
    /// The records are in a pages file: search its pages ([`page_candidates`],
    /// [`page_first_fp`]).
    Paged { pages: u32, pages_ref: B256 },
}

/// Decodes bucket `payload` of slice `slice`, checks that it is the bucket `t` belongs to,
/// and returns what it gives for `t`.
pub fn bucket_candidates(slice: &TxSliceRecord, payload: &[u8], t: &B256) -> Result<BucketHit> {
    let b = TxBucketRecord::decode(payload, slice.first_block)?;
    ensure!(
        (b.level, b.index) == (slice.level, slice.index),
        "bucket of slice ({}, {}) where ({}, {}) was asked",
        b.level,
        b.index,
        slice.level,
        slice.index
    );
    ensure!(
        b.bucket == bucket(slice, t),
        "bucket {} where {} was asked",
        b.bucket,
        bucket(slice, t)
    );
    Ok(match b.body {
        TxBucketBody::Inline(records) => BucketHit::Candidates(matching(&records, t)),
        TxBucketBody::Paged {
            pages, pages_ref, ..
        } => BucketHit::Paged { pages, pages_ref },
    })
}

fn matching(records: &[TxRecord], t: &B256) -> Vec<(u64, u32)> {
    let fp = fingerprint(t);
    records
        .iter()
        .filter(|r| r.fp == fp)
        .map(|r| (r.block, r.position))
        .collect()
}

/// The fingerprint of the first record of a page: what a binary search over the pages of a
/// paged bucket compares. The records for one fingerprint start on the last page whose first
/// fingerprint is below it (or on page 0), and may run on into the following pages while
/// their first fingerprint equals it.
// For the reader against Bee, which comes in a later part of M3.
#[cfg_attr(not(test), allow(dead_code))]
pub fn page_first_fp(page: &[u8]) -> Result<[u8; 8]> {
    ensure!(page.len() >= 2 + 8, "bucket page truncated");
    Ok(page[2..10].try_into().unwrap())
}

/// The candidates one page of a paged bucket of slice `slice` gives for `t`.
pub fn page_candidates(slice: &TxSliceRecord, page: &[u8], t: &B256) -> Result<Vec<(u64, u32)>> {
    let records = decode_page(page, slice.first_block, slice.last_block())?;
    Ok(matching(&records, t))
}

/// Every candidate for `t` in a slice held in memory: its bucket payloads (index = bucket
/// number) and the pages files they name, by reference. For tools and tests; a client reads
/// one bucket and, for a paged one, a few pages.
pub fn find(
    slice: &TxSliceRecord,
    buckets: &[Vec<u8>],
    files: &[(B256, Vec<u8>)],
    t: &B256,
) -> Result<Vec<(u64, u32)>> {
    ensure!(
        buckets.len() == slice.bucket_count as usize,
        "{} buckets for a slice of {}",
        buckets.len(),
        slice.bucket_count
    );
    let k = bucket(slice, t) as usize;
    match bucket_candidates(slice, &buckets[k], t)? {
        BucketHit::Candidates(c) => Ok(c),
        BucketHit::Paged { pages, pages_ref } => {
            let (_, file) = files
                .iter()
                .find(|(r, _)| *r == pages_ref)
                .ok_or_else(|| anyhow::anyhow!("pages file {pages_ref} missing"))?;
            let chunks: Vec<&[u8]> = file.chunks(PAGE_SIZE).collect();
            ensure!(
                chunks.len() == pages as usize,
                "pages file of {} pages, bucket says {pages}",
                chunks.len()
            );
            let mut out = Vec::new();
            for page in chunks {
                out.extend(page_candidates(slice, page, t)?);
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_are_the_resolved_cover_newest_first_from_the_start() {
        let head = HeadRecord {
            first_unit: 5,
            units: 13,
            last_block_hash: B256::ZERO,
            last_block_timestamp: 0,
            pending: vec![],
        };
        // Cover of 13 = (3, 0), (2, 2), (0, 12); all end after unit 5.
        assert_eq!(slices(&head), vec![(0, 12), (2, 2), (3, 0)]);
        let later = HeadRecord {
            first_unit: 9,
            ..head
        };
        assert_eq!(slices(&later), vec![(0, 12), (2, 2)]);
    }

    #[test]
    fn a_page_names_its_first_fingerprint() {
        use crate::tx::layout::pages_file;
        let records: Vec<TxRecord> = (0..3u32)
            .map(|i| TxRecord {
                fp: [i as u8 + 7; 8],
                block: 1,
                position: i,
            })
            .collect();
        assert_eq!(page_first_fp(&pages_file(&records, 0)).unwrap(), [7; 8]);
        assert!(page_first_fp(&[0, 1, 2]).is_err());
    }
}
