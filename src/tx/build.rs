//! Building one tx1 slice with bounded memory (`docs/tx-index.md`, "Building and
//! publishing"): every transaction becomes a 44-byte sort item `t ‖ block ‖ position`, whose
//! byte order follows the bucket number (each bucket is put in bucket order, by fingerprint,
//! block and position, before it is written); the items go through an external sort
//! ([`crate::sort`]), and one pass over the sorted items writes the buckets in order. The bucket count needs the
//! total record size, which follows from each item alone, so it is summed as the items come
//! in and no second pass is needed.
//!
//! Memory: the sort buffer, one bucket, 32 bytes per bucket (for `buckets_root`). Disk: 44
//! bytes per transaction of the slice when they do not fit one buffer.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use alloy::primitives::{B256, keccak256};
use anyhow::{Result, ensure};

use super::layout::{TxBucketBody, TxBucketRecord, TxRecord, TxSliceRecord, pages_file};
use crate::accumulator::{depth_for, root_of};
use crate::addr::layout::{
    BUCKET_TARGET, L_MAX, MAX_FILE, PAGE_SIZE, held_first_block, last_block,
};
use crate::addr::slice::{SliceId, bucket_of_prefix, held};
use crate::sort::{CANCEL_EVERY, ExternalSort, check};
use crate::swarm::file::file_reference;

/// Bytes of one sort item: `t (32) ‖ block (u64) ‖ position (u32)`.
const ITEM: usize = 32 + 8 + 4;

/// What building hands out, in order: a pages file before the bucket that names it, buckets
/// by number.
#[derive(Debug)]
pub enum Output {
    /// A bucket pages file under its Swarm reference.
    File(B256, Vec<u8>),
    /// Bucket `k`'s payload.
    Bucket(u32, Vec<u8>),
}

/// The descriptor and counts of a built slice; its buckets and files went to the caller.
#[derive(Debug, Clone)]
pub struct Built {
    pub record: TxSliceRecord,
    /// Buckets stored as pages files.
    pub paged: u32,
}

/// Builds one slice from transactions pushed in any order.
pub struct TxSliceBuilder {
    slice: SliceId,
    first: u64,
    last: u64,
    sort: ExternalSort<ITEM>,
    /// Encoded size of every record so far.
    total: usize,
    transactions: u64,
    cancel: Arc<AtomicBool>,
}

impl TxSliceBuilder {
    /// A builder for slice `slice` of an index from unit `first_unit`. Sort runs of about
    /// `buffer_bytes` go to a directory of their own under `tmp_parent`, created only if the
    /// transactions do not fit one buffer.
    pub fn new(
        slice: SliceId,
        first_unit: u64,
        tmp_parent: &Path,
        buffer_bytes: usize,
    ) -> Result<Self> {
        let (level, index) = slice;
        ensure!(level <= L_MAX, "slice level {level} above {L_MAX}");
        ensure!(
            !held(slice, first_unit).is_empty(),
            "slice ({level}, {index}) ends before the index starts at unit {first_unit}"
        );
        let cancel = Arc::new(AtomicBool::new(false));
        Ok(Self {
            slice,
            first: held_first_block(level, index, first_unit),
            last: last_block(level, index),
            sort: ExternalSort::new(
                &format!("tx1-slice-{level}-{index}"),
                tmp_parent,
                buffer_bytes,
                cancel.clone(),
            ),
            total: 0,
            transactions: 0,
            cancel,
        })
    }

    /// A flag that, once set, makes the build stop at its next look (every
    /// [`CANCEL_EVERY`] items or buckets): for the follower's background merges.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Adds transaction `t` at `position` in block `block`.
    pub fn push(&mut self, t: &B256, block: u64, position: u32) -> Result<()> {
        let (level, index) = self.slice;
        ensure!(
            (self.first..=self.last).contains(&block),
            "transaction in block {block} outside slice ({level}, {index}), blocks {}..={}",
            self.first,
            self.last
        );
        let mut item = [0u8; ITEM];
        item[..32].copy_from_slice(t.as_slice());
        item[32..40].copy_from_slice(&block.to_be_bytes());
        item[40..44].copy_from_slice(&position.to_be_bytes());
        self.sort.push(item)?;
        self.total += TxRecord::encoded_len(block, position, self.first);
        self.transactions += 1;
        Ok(())
    }

    /// Builds the slice: every pages file and bucket goes to `emit` as it is made, in order,
    /// and the descriptor is returned. `force_buckets` overrides the bucket count (tests).
    pub fn finish(
        self,
        last_block_hash: B256,
        force_buckets: Option<u32>,
        emit: &mut dyn FnMut(Output) -> Result<()>,
    ) -> Result<Built> {
        let (level, index) = self.slice;
        let first = self.first;
        let bucket_count = match force_buckets {
            Some(b) => b,
            None => u32::try_from(self.total.div_ceil(BUCKET_TARGET).max(1))?,
        };
        let (cancel, pushed) = (self.cancel, self.transactions);
        let mut sorted = self.sort.finish()?;

        let mut leaves = Vec::with_capacity(bucket_count as usize);
        let mut paged = 0u32;
        let mut emit_bucket = |k: u32, group: &mut Vec<TxRecord>| -> Result<()> {
            if u64::from(k).is_multiple_of(CANCEL_EVERY) {
                check(&cancel)?;
            }
            // Bucket order: (fingerprint, block, position), strictly: a bucket the decoder
            // refuses must never be written (bucket SOCs are write-once).
            group.sort_unstable();
            ensure!(
                group.windows(2).all(|w| w[0] < w[1]),
                "slice ({level}, {index}): bucket {k} holds a transaction twice"
            );
            let inline_len = TxBucketRecord::INLINE_HEADER
                + group
                    .iter()
                    .map(|r| TxRecord::encoded_len(r.block, r.position, first))
                    .sum::<usize>();
            let body = if inline_len > PAGE_SIZE {
                let file = pages_file(group, first);
                ensure!(
                    file.len() <= MAX_FILE,
                    "slice ({level}, {index}): bucket {k} needs a pages file of {} bytes, above \
                     the {MAX_FILE} a client reads",
                    file.len()
                );
                let pages_ref = file_reference(&file);
                let body = TxBucketBody::Paged {
                    count: group.len() as u32,
                    pages: file.len().div_ceil(PAGE_SIZE) as u32,
                    pages_ref,
                };
                emit(Output::File(pages_ref, file))?;
                paged += 1;
                body
            } else {
                TxBucketBody::Inline(std::mem::take(group))
            };
            group.clear();
            let payload = TxBucketRecord {
                level,
                index,
                bucket: k,
                base: first,
                body,
            }
            .encode();
            leaves.push(keccak256(&payload));
            emit(Output::Bucket(k, payload))
        };

        let mut group: Vec<TxRecord> = Vec::new();
        let mut group_k = 0u32;
        let mut items = 0u64;
        while let Some(item) = sorted.next_item()? {
            items += 1;
            if items.is_multiple_of(CANCEL_EVERY) {
                check(&cancel)?;
            }
            let k = bucket_of_prefix(
                u32::from_be_bytes(item[..4].try_into().unwrap()),
                bucket_count,
            );
            while group_k < k {
                emit_bucket(group_k, &mut group)?;
                group_k += 1;
            }
            group.push(TxRecord {
                fp: item[4..12].try_into().unwrap(),
                block: u64::from_be_bytes(item[32..40].try_into().unwrap()),
                position: u32::from_be_bytes(item[40..44].try_into().unwrap()),
            });
        }
        while group_k < bucket_count {
            emit_bucket(group_k, &mut group)?;
            group_k += 1;
        }
        drop(emit_bucket);
        ensure!(
            items == pushed,
            "slice ({level}, {index}): {pushed} transactions pushed, {items} sorted"
        );
        let depth = depth_for(leaves.len());
        Ok(Built {
            record: TxSliceRecord {
                level,
                index,
                first_block: first,
                last_block_hash,
                bucket_count,
                transactions: items,
                buckets_root: root_of(leaves, depth),
            },
            paged,
        })
    }
}

/// A slice built in memory: its descriptor, bucket payloads (index = bucket number) and pages
/// files with their references.
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct BuiltSlice {
    pub record: TxSliceRecord,
    pub buckets: Vec<Vec<u8>>,
    pub files: Vec<(B256, Vec<u8>)>,
    pub paged: u32,
}

/// Builds slice `slice` of an index from unit `first_unit` from its transactions
/// `(t, block, position)`, in memory.
#[cfg(test)]
pub fn build_slice(
    slice: SliceId,
    first_unit: u64,
    txs: &[(B256, u64, u32)],
    last_block_hash: B256,
) -> Result<BuiltSlice> {
    build_with(
        slice,
        first_unit,
        txs,
        last_block_hash,
        None,
        usize::MAX / 2,
    )
}

/// [`build_slice`] with the bucket count and the sort buffer set (tests).
#[cfg(test)]
pub fn build_with(
    slice: SliceId,
    first_unit: u64,
    txs: &[(B256, u64, u32)],
    last_block_hash: B256,
    force_buckets: Option<u32>,
    buffer_bytes: usize,
) -> Result<BuiltSlice> {
    let buffer_bytes = buffer_bytes.min((txs.len() + 1) * ITEM);
    let mut b = TxSliceBuilder::new(slice, first_unit, &std::env::temp_dir(), buffer_bytes)?;
    for (t, block, position) in txs {
        b.push(t, *block, *position)?;
    }
    let (mut buckets, mut files) = (Vec::new(), Vec::new());
    let built = b.finish(last_block_hash, force_buckets, &mut |out| {
        match out {
            Output::File(r, f) => files.push((r, f)),
            Output::Bucket(k, p) => {
                ensure!(k as usize == buckets.len(), "bucket {k} out of order");
                buckets.push(p)
            }
        }
        Ok(())
    })?;
    Ok(BuiltSlice {
        record: built.record,
        buckets,
        files,
        paged: built.paged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addr::layout::first_block;
    use crate::tx::lookup::find;

    fn hash(i: u64) -> B256 {
        keccak256(i.to_be_bytes())
    }

    fn txs(slice: SliceId, per_block: u32) -> Vec<(B256, u64, u32)> {
        let (first, last) = (first_block(slice.0, slice.1), last_block(slice.0, slice.1));
        (first..=last)
            .flat_map(|b| (0..per_block).map(move |p| (hash(b * 1000 + p as u64), b, p)))
            .collect()
    }

    #[test]
    fn every_transaction_is_found_and_runs_change_nothing() {
        let slice = (1, 3);
        let all = txs(slice, 20);
        let mem = build_slice(slice, 0, &all, B256::repeat_byte(1)).unwrap();
        assert_eq!(mem.record.transactions, all.len() as u64);
        assert!(mem.record.bucket_count > 1);
        // Tiny buffers: many runs, merged in rounds. Same bytes.
        let runs = build_with(slice, 0, &all, B256::repeat_byte(1), None, ITEM * 9).unwrap();
        assert_eq!(runs.record, mem.record);
        assert_eq!(runs.buckets, mem.buckets);
        for (t, block, position) in &all {
            let hits = find(&mem.record, &mem.buckets, &mem.files, t).unwrap();
            assert!(hits.contains(&(*block, *position)), "{t} not found");
        }
        assert!(
            find(&mem.record, &mem.buckets, &mem.files, &hash(u64::MAX))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_cancelled_build_stops() {
        let mut b = TxSliceBuilder::new((0, 0), 0, &std::env::temp_dir(), 1 << 20).unwrap();
        b.push(&hash(1), 0, 0).unwrap();
        b.cancel_flag()
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let err = b.finish(B256::ZERO, None, &mut |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
    }

    #[test]
    fn a_transaction_pushed_twice_fails_the_build() {
        let mut b = TxSliceBuilder::new((0, 0), 0, &std::env::temp_dir(), 1 << 20).unwrap();
        b.push(&hash(1), 3, 0).unwrap();
        b.push(&hash(1), 3, 0).unwrap();
        let err = b.finish(B256::ZERO, None, &mut |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("twice"), "{err}");
    }

    #[test]
    fn empty_slice_has_one_empty_bucket() {
        let b = build_slice((0, 5), 0, &[], B256::ZERO).unwrap();
        assert_eq!(b.record.bucket_count, 1);
        assert_eq!(b.buckets.len(), 1);
        assert_eq!(b.record.transactions, 0);
    }

    #[test]
    fn rejects_blocks_outside_the_slice_and_its_start() {
        let mut b = TxSliceBuilder::new((2, 1), 5, &std::env::temp_dir(), 1 << 16).unwrap();
        // Slice (2, 1) is units 4..8; an index from unit 5 holds it from block 320.
        assert!(b.push(&hash(1), 319, 0).is_err());
        assert!(b.push(&hash(1), 320, 0).is_ok());
        assert!(b.push(&hash(1), 512, 0).is_err());
        assert!(TxSliceBuilder::new((2, 1), 8, &std::env::temp_dir(), 1 << 16).is_err());
    }

    #[test]
    fn a_crowded_bucket_is_paged() {
        let slice = (0, 0);
        let all: Vec<_> = (0..1000u32)
            .map(|i| (hash(i as u64), (i % 64) as u64, i))
            .collect();
        let b = build_with(slice, 0, &all, B256::ZERO, Some(1), usize::MAX / 2).unwrap();
        assert_eq!(b.paged, 1);
        assert_eq!(b.files.len(), 1);
        for (t, block, position) in &all {
            let hits = find(&b.record, &b.buckets, &b.files, t).unwrap();
            assert_eq!(hits, vec![(*block, *position)]);
        }
    }
}
