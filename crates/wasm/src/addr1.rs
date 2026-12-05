//! addr1 behind the module's exports (docs/wasm-readers.md, *addr1*): its records checked and
//! decoded, and an address's records from a bucket, a page of a paged bucket, or a spill
//! page. Stateless, as tx1's: `js/addr1.mjs` keeps the verified payloads and hands them back.
//! Heads are tx1's format and JSON ([`crate::tx1::head_json`]). Blocks (below 2^32), slots and
//! entry counts (below 2^53, a spill file holding at most 2^26 units' entries) are numbers.

use ethswarm_verify::addr::layout::{
    AddressRecord, Entries, Entry, HeadRecord, bucket_id, head_id, origin_id, slice_id,
};
use ethswarm_verify::addr::read::{self, BucketHit, bucket};
use ethswarm_verify::alloy_primitives::Address;
use serde_json::{Value, json};

use crate::tx1::head_json;
use crate::{finish, fixed, input, json_out};

fn entries_json(e: &[Entry]) -> Value {
    Value::Array(
        e.iter()
            .map(|e| json!({ "block": e.block, "slot": e.slot, "roles": e.roles }))
            .collect(),
    )
}

fn records_json(records: &[AddressRecord]) -> Value {
    Value::Array(
        records
            .iter()
            .map(|r| match &r.entries {
                Entries::Inline(e) => json!({ "entries": entries_json(e) }),
                Entries::Spilled { count, spill_ref } => {
                    json!({ "spill": { "count": count, "ref": spill_ref.to_string() } })
                }
            })
            .collect(),
    )
}

/// # Safety
/// As [`crate::input`].
unsafe fn address(ptr: *const u8) -> anyhow::Result<Address> {
    // SAFETY: the caller's input.
    Ok(Address::from(unsafe { fixed::<20>(ptr) }?))
}

/// The SOC identifier of an addr1 record: `kind` 0 the origin, 1 head update `n`, 2 the
/// descriptor of slice `(level, index)`, 3 its bucket `bucket`. 32 bytes.
#[unsafe(no_mangle)]
pub extern "C" fn addr1_identifier(
    chain_id: u64,
    kind: u8,
    n: u64,
    level: u8,
    index: u32,
    bucket: u32,
) -> i32 {
    finish(match kind {
        0 => Ok(origin_id(chain_id).to_vec()),
        1 => Ok(head_id(chain_id, n).to_vec()),
        2 => Ok(slice_id(chain_id, level, index).to_vec()),
        3 => Ok(bucket_id(chain_id, level, index, bucket).to_vec()),
        k => Err(anyhow::anyhow!("addr1 has no record kind {k}")),
    })
}

/// The origin (a verified SOC payload) as a head, `n` 0, as `tx1_origin`'s.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_origin(ptr: *const u8, len: usize) -> i32 {
    finish((|| {
        // SAFETY: the caller's input.
        let o = HeadRecord::decode(unsafe { input(ptr, len) })?;
        json_out(head_json(0, &o))
    })())
}

/// Head update `n` (a verified SOC payload) checked against the origin's payload, as
/// `tx1_head`'s.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_head(
    origin_ptr: *const u8,
    origin_len: usize,
    n: u64,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let origin = HeadRecord::decode(unsafe { input(origin_ptr, origin_len) })?;
        let h = read::head(&origin, n, unsafe { input(ptr, len) })?;
        json_out(head_json(n, &h))
    })())
}

/// The descriptor of slice `(level, index)` of an index from unit `first_unit` (a verified
/// SOC payload), checked to be that slice's from that start, as JSON: `level`, `index`,
/// `firstBlock`, `lastBlock`, `bucketCount`, `addresses`, `appearances`, `roles` (the bits
/// its importer detects), `lastBlockHash`, `bucketsRoot`, and `bucket`, the bucket of the
/// 20-byte address at `address_ptr`.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_slice(
    level: u8,
    index: u32,
    first_unit: u64,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let s = read::slice((level, index), first_unit, unsafe { input(ptr, len) })?;
        json_out(json!({
            "level": s.level,
            "index": s.index,
            "firstBlock": s.first_block,
            "lastBlock": s.last_block(),
            "bucketCount": s.bucket_count,
            "addresses": s.addresses,
            "appearances": s.appearances,
            "roles": s.roles,
            "lastBlockHash": s.last_block_hash.to_string(),
            "bucketsRoot": s.buckets_root.to_string(),
            "bucket": bucket(&s, &a),
        }))
    })())
}

/// What a bucket (a verified SOC payload) of a slice (its descriptor's payload, checked
/// already) gives for the 20-byte address at `address_ptr`, checked to be that address's
/// bucket of that slice: `{ records }`, each record `{ entries: [{ block, slot, roles }] }`
/// or `{ spill: { count, ref } }` (more than one only on a fingerprint collision, none when
/// the slice does not hold the address), or for a paged bucket `{ count, pages, pagesRef }`,
/// whose pages `addr1_page` reads.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_records(
    slice_ptr: *const u8,
    slice_len: usize,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let s = read::slice_record(unsafe { input(slice_ptr, slice_len) })?;
        let a = unsafe { address(address_ptr) }?;
        json_out(
            match read::bucket_records(&s, unsafe { input(ptr, len) }, &a)? {
                BucketHit::Records(r) => json!({ "records": records_json(&r) }),
                BucketHit::Paged {
                    count,
                    pages,
                    pages_ref,
                } => json!({ "count": count, "pages": pages, "pagesRef": pages_ref.to_string() }),
            },
        )
    })())
}

/// One page of a paged bucket (a leaf of its pages file, checked against the file already)
/// of a slice (its descriptor's payload), read for the 20-byte address at `address_ptr`:
/// `{ first, records }`, `first` −1, 0 or 1 as the page's first fingerprint is below, equal
/// to or above the address's.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_page(
    slice_ptr: *const u8,
    slice_len: usize,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let s = read::slice_record(unsafe { input(slice_ptr, slice_len) })?;
        let a = unsafe { address(address_ptr) }?;
        let (first, r) = read::page(&s, unsafe { input(ptr, len) }, &a)?;
        json_out(json!({ "first": first as i8, "records": records_json(&r) }))
    })())
}

/// One page of a spill file (a leaf, checked against the file already) of a record of a
/// slice (its descriptor's payload), `last` 1 for the file's last page: its entries,
/// ascending, `[{ block, slot, roles }]`.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_spill_page(
    slice_ptr: *const u8,
    slice_len: usize,
    last: u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let s = read::slice_record(unsafe { input(slice_ptr, slice_len) })?;
        let e = read::spill_page(&s, unsafe { input(ptr, len) }, last != 0)?;
        json_out(entries_json(&e))
    })())
}
