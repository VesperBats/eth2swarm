//! control1 behind the module's exports (docs/wasm-readers.md, *control1*): its records checked
//! and decoded, the parts a lookup reads, and what proven state says of an entry.
//! Stateless: `js/control1.mjs` keeps the verified payloads and hands them back. Units and
//! blocks stay below 2^53; the counts and the timestamp are the publisher's, written as
//! numbers too (`JSON.parse` would round one from 2^53 on, which no honest publisher reaches,
//! and a spill file has the pages its count needs or is refused).

use ethswarm_verify::alloy_primitives::{Address, B256};
use ethswarm_verify::control1::layout::{
    ControllerRecord, Entries, Entry, HeadRecord, PartRecord, bucket_id, decode_spill_page,
    head_id, origin_id, part_id, spill_pages,
};
use ethswarm_verify::control1::read::{self, BucketHit};
use ethswarm_verify::control1::{KindRule, admin, kind_name, ownable, safe};
use serde_json::{Value, json};

use crate::{finish, fixed, input, json_out};

/// The kinds a record covers: `name` is null for one this module does not know, `known` also
/// says that the module's rule is the one the record was made by.
fn kinds_json(kinds: &[KindRule]) -> Value {
    Value::Array(
        kinds
            .iter()
            .map(|k| {
                json!({
                    "kind": k.kind,
                    "rule": k.rule,
                    "name": kind_name(k.kind),
                    "known": ethswarm_verify::control1::KNOWN.contains(k),
                })
            })
            .collect(),
    )
}

/// `firstUnit` is the base's: the slices are counted from it.
fn head_json(n: u64, h: &HeadRecord) -> Value {
    json!({
        "n": n,
        "firstUnit": h.base,
        "units": h.units,
        "firstBlock": h.base as u64 * ethswarm_verify::addr::layout::UNIT_BLOCKS,
        "lastBlock": h.last_block(),
        "lastBlockHash": h.last_block_hash.to_string(),
        "lastBlockTimestamp": h.last_block_timestamp,
        "kinds": kinds_json(&h.kinds),
        "slices": read::parts(h).iter().map(|(l, i)| json!([l, i])).collect::<Vec<_>>(),
    })
}

fn entries_json(es: &[Entry]) -> Value {
    Value::Array(
        es.iter()
            .map(|e| json!({ "contract": e.contract.to_string(), "kind": e.kind }))
            .collect(),
    )
}

fn records_json(records: &[ControllerRecord]) -> Value {
    Value::Array(
        records
            .iter()
            .map(|r| match &r.entries {
                Entries::Inline(es) => json!({ "count": es.len(), "entries": entries_json(es) }),
                Entries::Spilled { count, spill_ref } => json!({
                    "count": count,
                    "spill": { "ref": spill_ref.to_string(), "pages": spill_pages(*count) },
                }),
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

/// The SOC identifier of a control1 record: `kind` 0 the origin, 1 head update `n`, 2 the
/// descriptor of part `(level, index)` on base `base` (level 255, index 0: the base itself), 3
/// its bucket `bucket`. 32 bytes.
#[unsafe(no_mangle)]
pub extern "C" fn control1_identifier(
    chain_id: u64,
    kind: u8,
    n: u64,
    base: u32,
    level: u8,
    index: u32,
    bucket: u32,
) -> i32 {
    finish(match kind {
        0 => Ok(origin_id(chain_id).to_vec()),
        1 => Ok(head_id(chain_id, n).to_vec()),
        2 => Ok(part_id(chain_id, base, (level, index)).to_vec()),
        3 => Ok(bucket_id(chain_id, base, (level, index), bucket).to_vec()),
        k => Err(anyhow::anyhow!("control1 has no record kind {k}")),
    })
}

/// The origin (a verified SOC payload) as a head, `n` 0: `firstUnit` (its base), `units`,
/// `firstBlock` (the first after the base), `lastBlock`, `lastBlockHash`,
/// `lastBlockTimestamp`, `kinds` (`[{ kind, rule, name, known }]`), and `slices`, the parts a
/// lookup reads for it as `[level, index]`, newest first, the base (`[255, 0]`) last.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_origin(ptr: *const u8, len: usize) -> i32 {
    finish((|| {
        // SAFETY: the caller's input.
        json_out(head_json(0, &read::origin(unsafe { input(ptr, len) })?))
    })())
}

/// Head update `n` (a verified SOC payload) checked against the origin's payload, as JSON as
/// [`control1_origin`]'s.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_head(
    origin_ptr: *const u8,
    origin_len: usize,
    n: u64,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let origin = read::origin(unsafe { input(origin_ptr, origin_len) })?;
        let h = read::head(&origin, n, unsafe { input(ptr, len) })?;
        json_out(head_json(n, &h))
    })())
}

/// The descriptor of part `(level, index)` on base `base` (a verified SOC payload), checked to
/// be that part's, as JSON: `level`, `index`, `lastBlock`, `lastBlockHash`, `bucketCount`,
/// `controllers`, `entries`, `unresolved`, `kinds`, `bucketsRoot`, and `bucket`, the bucket of
/// the 20-byte address at `address_ptr`.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_slice(
    level: u8,
    index: u32,
    base: u64,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let base = u32::try_from(base)?;
        let s = read::part(base, (level, index), unsafe { input(ptr, len) })?;
        json_out(json!({
            "level": level,
            "index": index,
            "lastBlock": s.last_block(),
            "lastBlockHash": s.last_block_hash.to_string(),
            "bucketCount": s.bucket_count,
            "controllers": s.controllers,
            "entries": s.entries,
            "unresolved": s.unresolved,
            "kinds": kinds_json(&s.kinds),
            "bucketsRoot": s.buckets_root.to_string(),
            "bucket": read::bucket(&s, &a),
        }))
    })())
}

/// What a bucket (a verified SOC payload) of a part (its descriptor's payload, checked
/// already) gives for the 20-byte address at `address_ptr`, checked to be that address's
/// bucket: `{ records }`, each `{ count, entries: [{ contract, kind }] }` or `{ count, spill:
/// { ref, pages } }`, or for a paged bucket `{ count, pages, pagesRef }`.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_records(
    part_ptr: *const u8,
    part_len: usize,
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let s = PartRecord::decode(unsafe { input(part_ptr, part_len) })?;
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

/// One page of a paged bucket (a leaf of its pages file, checked against the file already),
/// read for the 20-byte address at `address_ptr`: `{ first, records }`, `first` −1, 0 or 1 as
/// the page's first fingerprint is below, equal to or above the address's, `records` as
/// [`control1_records`]'s.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_page(address_ptr: *const u8, ptr: *const u8, len: usize) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let (first, r) = read::page(unsafe { input(ptr, len) }, &a)?;
        json_out(json!({ "first": first as i8, "records": records_json(&r) }))
    })())
}

/// Page `page` of the spill file of a record of `count` entries (a leaf of the file, checked
/// already): `[{ contract, kind }]`, in their order.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_spill_page(
    page: u64,
    count: u64,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's input.
        let es = decode_spill_page(unsafe { input(ptr, len) }, page, count)?;
        json_out(entries_json(&es))
    })())
}

/// The storage slots that say whether the 20-byte address at `address_ptr` owns a Safe, 32
/// bytes each, in the order [`control1_safe_check`] takes their values.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_safe_slots(address_ptr: *const u8) -> i32 {
    finish((|| {
        // SAFETY: the caller's input.
        let a = unsafe { address(address_ptr) }?;
        Ok(safe::check_slots(&a).concat())
    })())
}

/// What the proven values of [`control1_safe_slots`]'s slots (four of 32 bytes at
/// `values_ptr`) say of the address: `{ result: "controls", singleton, version, l2, threshold,
/// owners }` (the last two decimal strings), `{ result: "refuted", reason: "notOnList",
/// singleton, version, l2 }`, or `{ result: "refuted", reason: "notListed" }` for a contract
/// that is no Safe on a listed singleton.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_safe_check(address_ptr: *const u8, values_ptr: *const u8) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let raw = unsafe { fixed::<128>(values_ptr) }?;
        let values: [B256; 4] = std::array::from_fn(|i| B256::from_slice(&raw[32 * i..][..32]));
        let named = |s: &safe::Singleton| json!({ "singleton": s.address.to_string(), "version": s.version, "l2": s.l2 });
        json_out(match safe::check(&a, &values) {
            safe::Check::Owner {
                singleton,
                owners,
                threshold,
            } => {
                let mut v = named(singleton);
                v["result"] = "controls".into();
                v["owners"] = owners.to_string().into();
                v["threshold"] = threshold.to_string().into();
                v
            }
            safe::Check::NotOwner { singleton } => {
                let mut v = named(singleton);
                v["result"] = "refuted".into();
                v["reason"] = "notOnList".into();
                v
            }
            safe::Check::NotListed => json!({ "result": "refuted", "reason": "notListed" }),
        })
    })())
}

/// The slot of an EIP-1967 proxy's admin, 32 bytes.
#[unsafe(no_mangle)]
pub extern "C" fn control1_admin_slot() -> i32 {
    finish(Ok(admin::ADMIN_SLOT.to_vec()))
}

/// What the proven value of [`control1_admin_slot`] (32 bytes at `value_ptr`) says of the
/// 20-byte address at `address_ptr`: `{ result: "controls" }`, or `{ result: "refuted",
/// reason }`, `reason` `"otherAdmin"` (with `admin`) or `"noAdmin"`.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_admin_check(address_ptr: *const u8, value_ptr: *const u8) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let v = B256::from(unsafe { fixed::<32>(value_ptr) }?);
        json_out(match admin::admin(&v) {
            Some(x) if x == a => json!({ "result": "controls" }),
            Some(x) => {
                json!({ "result": "refuted", "reason": "otherAdmin", "admin": x.to_string() })
            }
            None => json!({ "result": "refuted", "reason": "noAdmin" }),
        })
    })())
}

/// The call data of `owner()`, 4 bytes.
#[unsafe(no_mangle)]
pub extern "C" fn control1_owner_call() -> i32 {
    finish(Ok(ownable::OWNER_CALL.to_vec()))
}

/// What `owner()` returned, run over proven state, says of the 20-byte address at
/// `address_ptr`: `{ result: "controls" }`, or `{ result: "refuted", reason }`, `reason`
/// `"otherOwner"` (with `owner`), `"noOwner"` (it answers zero: the ownership was given up)
/// or `"noAnswer"` (it returns no address).
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn control1_owner_check(
    address_ptr: *const u8,
    ptr: *const u8,
    len: usize,
) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let a = unsafe { address(address_ptr) }?;
        let refuted = |reason| json!({ "result": "refuted", "reason": reason });
        json_out(match ownable::answer(unsafe { input(ptr, len) }) {
            None => refuted("noAnswer"),
            Some(x) if x.is_zero() => refuted("noOwner"),
            Some(x) if x == a => json!({ "result": "controls" }),
            Some(x) => {
                let mut v = refuted("otherOwner");
                v["owner"] = x.to_string().into();
                v
            }
        })
    })())
}
