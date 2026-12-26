//! Building a base or a slice (`docs/control-index.md`, "Building"): the entries come sorted
//! by controller hash, contract and kind, twice (the bucket count needs the size of every
//! record first), and go out as spill files, pages files and buckets, in order. Memory: one
//! controller's entries, one bucket's records and 32 bytes per bucket.

use alloy::primitives::{B256, keccak256};
use anyhow::{Result, ensure};

use super::KindRule;
use super::layout::{
    BucketBody, BucketRecord, ControllerRecord, Entries, Entry, INLINE_MAX, PartRecord, pages_file,
    spill_file,
};
use crate::accumulator::{depth_for, root_of};
use crate::addr::layout::{BUCKET_TARGET, MAX_FILE, PAGE_SIZE};
use crate::addr::slice::{SliceId, bucket_of};
use crate::swarm::file::file_reference;
use ethswarm_verify::addr::cover::fingerprint;

/// What building hands out, in order: a file before the bucket that names it, buckets by
/// number.
#[derive(Debug)]
pub enum Output {
    File(B256, Vec<u8>),
    Bucket(u32, Vec<u8>),
}

/// What the descriptor says besides what the entries give.
#[derive(Debug, Clone)]
pub struct Part<'a> {
    pub base: u32,
    pub part: SliceId,
    pub last_block_hash: B256,
    pub unresolved: u64,
    pub kinds: &'a [KindRule],
}

/// Takes one entry of a scan: the controller's hash, and what it controls.
pub type Take<'a> = dyn FnMut(B256, Entry) -> Result<()> + 'a;
/// Hands every entry to its argument, strictly ascending by (hash, contract, kind).
pub type Scan<'a> = dyn Fn(&mut Take) -> Result<()> + 'a;

#[derive(Debug, Clone)]
pub struct Built {
    pub record: PartRecord,
    pub spilled: u64,
    pub paged: u32,
}

/// Groups a scan by controller: `each` gets a controller's hash and entries.
fn by_controller(
    scan: &Scan,
    each: &mut dyn FnMut(B256, &mut Vec<Entry>) -> Result<()>,
) -> Result<()> {
    let mut at: Option<B256> = None;
    let mut entries: Vec<Entry> = Vec::new();
    scan(&mut |h, e| {
        if at != Some(h) {
            if let Some(done) = at.replace(h) {
                ensure!(done < h, "controllers out of order");
                each(done, &mut entries)?;
                entries.clear();
            }
        } else {
            ensure!(
                entries.last().is_none_or(|l| *l < e),
                "entries of controller {h} out of order"
            );
        }
        entries.push(e);
        Ok(())
    })?;
    match at {
        Some(done) => each(done, &mut entries),
        None => Ok(()),
    }
}

/// Builds the part: files and buckets go to `emit` as they are made, the descriptor is
/// returned. `force_buckets` overrides the bucket count (tests).
pub fn build(
    part: &Part,
    scan: &Scan,
    force_buckets: Option<u32>,
    emit: &mut dyn FnMut(Output) -> Result<()>,
) -> Result<Built> {
    let (mut total, mut controllers, mut count) = (0usize, 0u64, 0u64);
    by_controller(scan, &mut |_, es| {
        total += ControllerRecord::encoded_len(es.len() as u64);
        controllers += 1;
        count += es.len() as u64;
        Ok(())
    })?;
    let bucket_count = match force_buckets {
        Some(b) => b,
        None => u32::try_from(total.div_ceil(BUCKET_TARGET).max(1))?,
    };

    let mut leaves = Vec::with_capacity(bucket_count as usize);
    let (mut paged, mut spilled) = (0u32, 0u64);
    let mut flush = |k: u32,
                     group: &mut Vec<ControllerRecord>,
                     emit: &mut dyn FnMut(Output) -> Result<()>|
     -> Result<()> {
        // The scan is in the order of the controllers' whole hashes; the bucket's is by
        // fingerprint, and the sort is stable.
        group.sort_by_key(|r| r.fp);
        let mut size = Vec::new();
        group.iter().for_each(|r| r.encode(&mut size));
        let body = if BucketRecord::INLINE_HEADER + size.len() > PAGE_SIZE {
            let file = pages_file(group);
            check_file(part, "the pages file of a bucket", file.len())?;
            let pages_ref = file_reference(&file);
            let body = BucketBody::Paged {
                count: group.len() as u32,
                pages: file.len().div_ceil(PAGE_SIZE) as u32,
                pages_ref,
            };
            emit(Output::File(pages_ref, file))?;
            paged += 1;
            body
        } else {
            BucketBody::Inline(std::mem::take(group))
        };
        group.clear();
        let payload = BucketRecord {
            base: part.base,
            part: part.part,
            bucket: k,
            body,
        }
        .encode();
        leaves.push(keccak256(&payload));
        emit(Output::Bucket(k, payload))
    };

    let mut group: Vec<ControllerRecord> = Vec::new();
    let (mut k, mut seen) = (0u32, 0u64);
    by_controller(scan, &mut |h, es| {
        let to = bucket_of(&h, bucket_count);
        while k < to {
            flush(k, &mut group, emit)?;
            k += 1;
        }
        seen += es.len() as u64;
        let entries = if es.len() as u64 > INLINE_MAX {
            let file = spill_file(es);
            check_file(part, "the spill file of a controller", file.len())?;
            let spill_ref = file_reference(&file);
            emit(Output::File(spill_ref, file))?;
            spilled += 1;
            Entries::Spilled {
                count: es.len() as u64,
                spill_ref,
            }
        } else {
            Entries::Inline(es.clone())
        };
        group.push(ControllerRecord {
            fp: fingerprint(&h),
            entries,
        });
        Ok(())
    })?;
    while k < bucket_count {
        flush(k, &mut group, emit)?;
        k += 1;
    }
    ensure!(seen == count, "the state changed while it was read");
    let depth = depth_for(leaves.len());
    Ok(Built {
        record: PartRecord {
            base: part.base,
            part: part.part,
            last_block_hash: part.last_block_hash,
            bucket_count,
            controllers,
            entries: count,
            unresolved: part.unresolved,
            kinds: part.kinds.to_vec(),
            buckets_root: root_of(leaves, depth),
        },
        spilled,
        paged,
    })
}

fn check_file(part: &Part, what: &str, len: usize) -> Result<()> {
    ensure!(
        len <= MAX_FILE,
        "{what} in part {:?} of base {} is {len} bytes, above the {MAX_FILE} a client reads",
        part.part,
        part.base
    );
    Ok(())
}

/// A scan over entries in memory, which it sorts.
pub fn sorted(mut entries: Vec<(B256, Entry)>) -> impl Fn(&mut Take) -> Result<()> {
    entries.sort_unstable();
    move |take| entries.iter().try_for_each(|(h, e)| take(*h, *e))
}
