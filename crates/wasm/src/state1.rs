//! state1 behind the module's exports (docs/wasm-readers.md, *state1*): the step API of
//! `ethswarm_verify::state1::step` as handles. A step asks for one record at a time by its
//! SOC identifier; `js/state1.mjs` fetches it (checking the SOC against the owner) and feeds
//! its payload, until the step is done. The module keeps the records a step was fed, so a
//! handle lives until [`s1_drop`].
//!
//! Two kinds of step, one handle space: an open ([`s1_open`]: the origin, the head and the
//! crown, giving the base) and a read ([`s1_read`]: one account, or its absence, proved
//! against the state root of the base's block, from an open that is done). Numbers that can
//! pass 2^53 (a nonce, a balance) are written as `0x` hex strings.

use std::cell::RefCell;
use std::collections::HashMap;

use ethswarm_verify::alloy_primitives::{B256, keccak256};
use ethswarm_verify::state1::account::Account;
use ethswarm_verify::state1::read::Base;
use ethswarm_verify::state1::records::{Cut, id};
use ethswarm_verify::state1::step::{Need, OpenBase, StateRead, read_over};
use serde_json::{Value, json};

use crate::blocks1::header_rlp;
use crate::{finish, fixed, input, json_out};

enum Step {
    Open(OpenBase),
    Read(StateRead),
}

thread_local! {
    static STEPS: RefCell<Handles> = RefCell::new(Handles::default());
}

#[derive(Default)]
struct Handles {
    next: u32,
    live: HashMap<u32, Step>,
}

fn keep(step: Step) -> Vec<u8> {
    STEPS.with(|c| {
        let mut c = c.borrow_mut();
        c.next = c.next.wrapping_add(1).max(1);
        while c.live.contains_key(&c.next) {
            c.next = c.next.wrapping_add(1).max(1);
        }
        let h = c.next;
        c.live.insert(h, step);
        h.to_le_bytes().to_vec()
    })
}

fn with_step<T>(h: u32, f: impl FnOnce(&mut Step) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let mut s = STEPS
        .with(|c| c.borrow_mut().live.remove(&h))
        .ok_or_else(|| anyhow::anyhow!("no state1 step {h}"))?;
    let result = f(&mut s);
    STEPS.with(|c| c.borrow_mut().live.insert(h, s));
    result
}

fn account_json(a: &Option<Account>) -> Value {
    a.as_ref().map_or(Value::Null, |a| {
        json!({
            "nonce": format!("{:#x}", a.nonce),
            "balance": format!("{:#x}", a.balance),
            "storageRoot": a.storage_root.to_string(),
            "codeHash": a.code_hash.to_string(),
        })
    })
}

fn base_json(b: &Base) -> Value {
    json!({
        "block": b.origin.block,
        "blockHash": b.origin.block_hash.to_string(),
        "cut": match b.cut {
            Cut::Mainnet => "mainnet",
            Cut::Flat => "flat",
        },
    })
}

fn need_json<T>(n: Need<T>, done: impl FnOnce(&T) -> Value) -> Value {
    match n {
        Need::Record(id) => json!({ "need": "record", "id": id.to_string() }),
        Need::Done(t) => json!({ "need": "done", "done": done(&t) }),
    }
}

/// The SOC identifier of a record of the base at block `s`: `kind` 0 the origin, 1 crown
/// part `n`, 2 the path record of 5-nibble prefix `n`, 3 the bucket record of 23-bit prefix
/// `n`. 32 bytes. (The head's identifier needs the block hash: the open step asks for it.)
#[unsafe(no_mangle)]
pub extern "C" fn state1_identifier(chain_id: u64, kind: u8, s: u64, n: u32) -> i32 {
    finish(match kind {
        0 => Ok(id::origin(chain_id).to_vec()),
        1 if n < 3 => Ok(id::crown(chain_id, s, n as u8).to_vec()),
        2 if n < 1 << 20 => Ok(id::path(chain_id, s, n).to_vec()),
        3 if n < 1 << 23 => Ok(id::bucket(chain_id, s, n).to_vec()),
        k => Err(anyhow::anyhow!("state1 has no record kind {k} with {n}")),
    })
}

/// A new open of the base of `chain_id`. Returns the handle (`u32` LE).
#[unsafe(no_mangle)]
pub extern "C" fn s1_open(chain_id: u64) -> i32 {
    finish(Ok(keep(Step::Open(OpenBase::new(chain_id)))))
}

/// A new read, from the open `open` that is done, of the account whose key (keccak256 of
/// the address) is `key` (32 bytes), proved against the header whose RLP is the input: the
/// verified header of the base's block (taken as given, as `blocks1_body` takes it). The
/// module checks that its number and hash are the base's origin's (docs/state1.md, *Reading
/// an account*, step 1) and takes the state root from the same bytes. Returns `0` and the
/// handle (`u32` LE), or, for a header of the base's block at another hash, which shows the
/// base wrong (the header is blocks1's), `1` and the message: the caller drops the base and
/// opens it again. RLP that is not a header of the base's block is refused (`ERR`), the base
/// not in question.
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn s1_read(open: u32, ptr: *const u8, len: usize, key: *const u8) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let (rlp, key) = unsafe { (input(ptr, len), B256::from(fixed::<32>(key)?)) };
        let header = header_rlp(rlp)?;
        let hash = keccak256(rlp);
        let base = with_step(open, |s| match s {
            Step::Open(o) => match o.next()? {
                Need::Done(base) => Ok(base),
                Need::Record(_) => Err(anyhow::anyhow!(
                    "state1 step {open}: the base is not open yet"
                )),
            },
            Step::Read(_) => Err(anyhow::anyhow!("state1 step {open} is a read, not an open")),
        })?;
        let o = &base.origin;
        anyhow::ensure!(
            header.number == o.block,
            "state1: a header of block {}, the base is at {}",
            header.number,
            o.block
        );
        if hash != o.block_hash {
            let mut out = vec![1];
            out.extend(
                format!(
                    "state1: the base names block {} with hash {}, the verified header has {hash}",
                    o.block, o.block_hash
                )
                .into_bytes(),
            );
            return Ok(out);
        }
        let mut out = vec![0];
        out.extend(keep(Step::Read(StateRead::new(
            base,
            header.state_root,
            key,
        ))));
        Ok(out)
    })())
}

/// What step `h` needs next, as JSON: `{need: "record", id}` (the identifier of the record
/// to feed, `0x` hex), or `{need: "done", done}`: for an open the base, `{block, blockHash,
/// cut}` (`cut` `"mainnet"` or `"flat"`), whose header the caller verifies before a read;
/// for a read the account, `{nonce, balance, storageRoot, codeHash}`, or `null` (proved
/// absent). Fails once the step is over ([`s1_over`]).
#[unsafe(no_mangle)]
pub extern "C" fn s1_next(h: u32) -> i32 {
    finish(with_step(h, |s| {
        json_out(match s {
            Step::Open(o) => need_json(o.next()?, base_json),
            Step::Read(r) => need_json(r.next()?, account_json),
        })
    }))
}

/// Feeds step `h` the payload (of a SOC the caller checked against the owner) of record
/// `id` (32 bytes), which [`s1_next`] asked for. A refusal concerns that record, which is not
/// kept, unless it ended the step ([`s1_over`]).
///
/// # Safety
/// See the module's calling convention.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn s1_feed(h: u32, id: *const u8, ptr: *const u8, len: usize) -> i32 {
    finish((|| {
        // SAFETY: the caller's inputs.
        let (id, payload) = unsafe { (B256::from(fixed::<32>(id)?), input(ptr, len).to_vec()) };
        with_step(h, |s| match s {
            Step::Open(o) => o.feed(id, payload),
            Step::Read(r) => r.feed(id, payload),
        })?;
        Ok(Vec::new())
    })())
}

/// Whether step `h` is over (one byte, 1 or 0): it refuses everything, and the caller starts
/// again with a new open (`ethswarm_verify::state1::step::read_over`); for a read whose root
/// did not rebuild, the base's crown is a suspect too.
#[unsafe(no_mangle)]
pub extern "C" fn s1_over(h: u32) -> i32 {
    finish(with_step(h, |s| {
        let next = match s {
            Step::Open(o) => o.next().map(|_| ()),
            Step::Read(r) => r.next().map(|_| ()),
        };
        Ok(vec![matches!(next, Err(e) if read_over(&e)) as u8])
    }))
}

/// The origin an open `h` has been fed, as JSON `{block, blockHash}`, or `null` before it is
/// (`OpenBase::origin`): not proved until header `block` is verified and its hash is
/// `blockHash`. With it the caller knows the crown's identifiers and may fetch the crown
/// ahead.
#[unsafe(no_mangle)]
pub extern "C" fn s1_origin(h: u32) -> i32 {
    finish(with_step(h, |s| match s {
        Step::Open(o) => json_out(o.origin().map_or(
            Value::Null,
            |o| json!({ "block": o.block, "blockHash": o.block_hash.to_string() }),
        )),
        Step::Read(_) => Err(anyhow::anyhow!("state1 step {h} is a read, not an open")),
    }))
}

/// Drops step `h` and the records it holds.
#[unsafe(no_mangle)]
pub extern "C" fn s1_drop(h: u32) -> i32 {
    finish(STEPS.with(|c| {
        c.borrow_mut()
            .live
            .remove(&h)
            .map(|_| Vec::new())
            .ok_or_else(|| anyhow::anyhow!("no state1 step {h}"))
    }))
}
