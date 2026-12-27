//! addr1's tip index behind the module's exports (docs/address-index.md, *Tip index*): the
//! blocks not final yet, by block hash. Stateless: `js/addr1-tip.mjs` keeps what the anchor
//! named (each piece's level, last block and bucket count) and hands it back.

use ethswarm_verify::addr::read::BucketHit;
use ethswarm_verify::addr::tip::{self, Anchor, Piece, TIP_ROLES};
use ethswarm_verify::alloy_primitives::B256;
use serde_json::json;

use crate::addr1::{address, entries_json, records_json};
use crate::{finish, fixed, input, json_out};

/// A piece as the reader hands it back. Its hash is in the identifiers of what is read of it.
fn piece(level: u8, last: u64, buckets: u32) -> anyhow::Result<Piece> {
    anyhow::ensure!(buckets > 0, "a tip piece without buckets");
    tip::first_of(level, last)?;
    Ok(Piece {
        level,
        last,
        hash: B256::ZERO,
        buckets,
    })
}

/// The SOC identifier of the anchor of the block whose hash is at `hash_ptr`. 32 bytes.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_tip_anchor_identifier(chain_id: u64, hash_ptr: *const u8) -> i32 {
    finish((|| {
        // SAFETY: the caller's input.
        let hash = B256::from(unsafe { fixed::<32>(hash_ptr) }?);
        Ok(tip::anchor_id(chain_id, TIP_ROLES, &hash).to_vec())
    })())
}

/// The SOC identifier of bucket `bucket` of the piece of level `level` whose last block's hash
/// is at `hash_ptr`. 32 bytes.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_tip_bucket_identifier(
    chain_id: u64,
    level: u8,
    hash_ptr: *const u8,
    bucket: u32,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's input.
        let hash = B256::from(unsafe { fixed::<32>(hash_ptr) }?);
        Ok(tip::bucket_id(chain_id, TIP_ROLES, level, &hash, bucket).to_vec())
    })())
}

/// The anchor (a verified SOC payload) of the block whose hash is at `hash_ptr` and whose number
/// is `expected` (`u64::MAX`: not known), and what a
/// lookup of the 20-byte address at `address_ptr` reads of it above a finalized index that
/// ends at block `last`, whose hash is at `last_hash_ptr`: `{ block, first, roles, pieces,
/// below }`, `first` the first block the anchor covers, `pieces` `[{ level, last, hash, buckets, bucket }]` newest first, `below` the hash of the
/// block whose anchor goes on below, or null where this one reaches the finalized index
/// (then checked to be on the same chain, else an error; an index that ends past the
/// anchor's block gets no pieces and is not compared).
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_tip_anchor(
    hash_ptr: *const u8,
    expected: u64,
    last: u64,
    last_hash_ptr: *const u8,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let hash = B256::from(unsafe { fixed::<32>(hash_ptr) }?);
        let last_hash = B256::from(unsafe { fixed::<32>(last_hash_ptr) }?);
        let a = unsafe { address(address_ptr) }?;
        let anchor = Anchor::decode(
            unsafe { input(ptr, len) },
            TIP_ROLES,
            &hash,
            (expected != u64::MAX).then_some(expected),
        )?;
        let (pieces, below) = tip::above(&anchor, last, &last_hash)?;
        let pieces: Vec<_> = pieces
            .iter()
            .map(|p| {
                json!({
                    "level": p.level,
                    "last": p.last,
                    "hash": p.hash.to_string(),
                    "buckets": p.buckets,
                    "bucket": tip::bucket(p, &a),
                })
            })
            .collect();
        json_out(json!({
            "block": anchor.block,
            "first": tip::first_covered(anchor.block),
            "roles": anchor.roles,
            "pieces": pieces,
            "below": below.map(|h| h.to_string()),
        }))
    })())
}

/// What the address's bucket (a verified SOC payload) of a piece gives for the 20-byte address
/// at `address_ptr`, as `addr1_records`: `{ records }` or `{ count, pages, pagesRef }`.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_tip_records(
    level: u8,
    last: u64,
    buckets: u32,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let p = piece(level, last, buckets)?;
        json_out(
            match tip::bucket_records(unsafe { input(ptr, len) }, TIP_ROLES, &p, &a)? {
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

/// The address's records in the whole pages file (checked against its reference already) of a
/// paged bucket of a piece, `count` records on `pages` pages as the bucket states.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_tip_pages(
    level: u8,
    last: u64,
    count: u32,
    pages: u32,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let p = piece(level, last, 1)?;
        let r = tip::paged_records(TIP_ROLES, &p, unsafe { input(ptr, len) }, count, pages, &a)?;
        json_out(records_json(&r))
    })())
}

/// The entries, ascending, in the whole spill file (checked against its reference already) of
/// a record of a piece, `count` entries as the record states.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn addr1_tip_spilled(
    level: u8,
    last: u64,
    count: u64,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        let p = piece(level, last, 1)?;
        // SAFETY: the caller's input.
        let e = tip::spilled(TIP_ROLES, &p, unsafe { input(ptr, len) }, count)?;
        json_out(entries_json(&e))
    })())
}
