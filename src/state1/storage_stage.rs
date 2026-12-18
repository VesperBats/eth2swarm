//! Stages the storage part of a state1 base (docs/state1-storage.md) from the storage
//! database at the base block: `storage.bin` in the base's staging directory, every
//! companion record in account-bucket order, each large contract's bucket, node and path
//! records after it, in the staged-file format of [`super::base`]
//! (`identifier ‖ length (u16) ‖ payload`).
//!
//! Resumable in steps (owner's rule, 2026-12-06): `storage-build.json` records the next
//! account bucket and the file's length at every checkpoint, and a resume truncates
//! `storage.bin` to it and goes on from that bucket. Every record is a function of the
//! storage alone, so what a resume writes again is what was written before.
//!
//! A step stops only between account buckets: one contract is not split, so a run can pass
//! `--hours` by the time the largest contract's records take (a huge one streamed from the
//! database, [`super::storage_huge`]).

use super::storage::Store;
use super::storage_base::{
    ACCOUNT_BUCKETS, BUCKET_ROOM, COMPANION_ROOM, Counts, MAX_BITS, PER_BUCKET, SMALL_BYTES,
    base_objects, record,
};
use crate::addr::io::write_atomic;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;

/// Account buckets holding contracts between checkpoints.
const STEP: u32 = 1 << 14;

/// The rule a staging cuts contracts by: a version of the layout code, `T`, the bytes a
/// large contract's bucket averages at most, the deepest cut and the records' rooms. A resume under another rule is refused, so `storage.bin`
/// never holds contracts cut by two rules.
pub fn rule() -> String {
    format!(
        "v{RULE_VERSION} T={SMALL_BYTES} per_bucket={PER_BUCKET} max_bits={MAX_BITS} \
         bucket_room={BUCKET_ROOM} companion_room={COMPANION_ROOM}"
    )
}

/// Raised with every change to how contracts are cut or laid out (`bits_of`,
/// `large_objects`, `companion_objects`, and their streamed twins for huge contracts,
/// `storage_huge::bits` and `storage_huge::objects`) or to the record codecs' bytes.
const RULE_VERSION: u32 = 1;

/// How far the staging got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageState {
    pub chain: u64,
    /// [`rule`] of the binary that began it; empty in a state written before it was kept.
    #[serde(default)]
    pub rule: String,
    /// The base block, whose storage the database must hold.
    pub block: u64,
    /// The length of `storage.bin` at the checkpoint.
    pub offset: u64,
    /// The records counted by kind; `next_bucket` is where the staging goes on.
    pub counts: Counts,
    pub done: bool,
}

/// Refuses a staging directory that holds a part (`state1-select`), or the base of another
/// chain, block or cut (`build.json`).
/// `mainnet` asks for a base of the mainnet cut (the storage records); the code records do
/// not depend on the cut.
pub(crate) fn check_base_dir(out: &Path, chain: u64, block: u64, mainnet: bool) -> Result<()> {
    // The directory's base, if one is built or building there, is the base of this block.
    ensure!(
        !out.join("select.json").exists(),
        "{} holds a part (state1-select), not a base",
        out.display()
    );
    let build = out.join("build.json");
    if build.exists() {
        let b: super::base::BuildState = serde_json::from_slice(&std::fs::read(&build)?)
            .with_context(|| format!("reading {}", build.display()))?;
        ensure!(
            (b.spec.chain, b.spec.block) == (chain, block) && (b.spec.mainnet_cut || !mainnet),
            "{} is the base of chain {} block {}{}, not of chain {chain} block {block}",
            out.display(),
            b.spec.chain,
            b.spec.block,
            if mainnet && !b.spec.mainnet_cut {
                " (flat cut: storage records are of the mainnet cut only)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

fn save(out: &Path, state: &StageState) -> Result<()> {
    write_atomic(
        &out.join("storage-build.json"),
        &serde_json::to_vec_pretty(state)?,
    )
}

/// Stages the storage records of the base of `block` on `chain` into `out` for at most
/// `hours`, from where an earlier run stopped. Returns the state: `done` once every
/// account bucket is staged.
pub fn stage(store: &Store, out: &Path, chain: u64, block: u64, hours: f64) -> Result<StageState> {
    stage_to(store, out, chain, block, hours, ACCOUNT_BUCKETS)
}

/// [`stage`] up to account bucket `to`: less than all of them only in tests.
fn stage_to(
    store: &Store,
    out: &Path,
    chain: u64,
    block: u64,
    hours: f64,
    to: u32,
) -> Result<StageState> {
    let at = store.block()?.context("the storage is not loaded")?;
    ensure!(
        at == block,
        "the storage database is at block {at}, not the base block {block}"
    );
    std::fs::create_dir_all(out)?;
    // One run at a time: two would cut and append the same file.
    let _lock = super::upload::lock(
        out,
        "storage.lock",
        "another state1-storage-stage or a state1-upload-storage",
    )?;
    check_base_dir(out, chain, block, true)?;
    let path = out.join("storage-build.json");
    let mut state = if path.exists() {
        let s: StageState = serde_json::from_slice(&std::fs::read(&path)?)?;
        ensure!(
            s.rule == rule(),
            "{} was staged under {}, this binary cuts by {}: stage it again from the start",
            path.display(),
            if s.rule.is_empty() {
                "an unrecorded rule"
            } else {
                &s.rule
            },
            rule()
        );
        ensure!(
            (s.chain, s.block) == (chain, block),
            "{} is of chain {} block {}, not chain {chain} block {block}",
            path.display(),
            s.chain,
            s.block
        );
        s
    } else {
        StageState {
            chain,
            rule: rule(),
            block,
            offset: 0,
            counts: Counts::default(),
            done: false,
        }
    };
    let bin = out.join("storage.bin");
    if state.done {
        let len = std::fs::metadata(&bin).map(|m| m.len()).unwrap_or(0);
        ensure!(
            len == state.offset,
            "{} has {len} bytes, the finished staging {}",
            bin.display(),
            state.offset
        );
        return Ok(state);
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&bin)?;
    let len = file.metadata()?.len();
    ensure!(
        len >= state.offset,
        "storage.bin has {len} bytes, fewer than its checkpoint's {}",
        state.offset
    );
    // What a stopped run wrote past its checkpoint is written again.
    file.set_len(state.offset)?;
    let mut w = BufWriter::with_capacity(1 << 22, file);
    std::io::Seek::seek(&mut w, std::io::SeekFrom::Start(state.offset))?;
    let start = Instant::now();
    let over = || start.elapsed().as_secs_f64() >= hours * 3600.0;
    // At least one step a run, so a run always gets on.
    while state.counts.next_bucket < to {
        let from = state.counts.next_bucket;
        let mut seen = 0u32;
        let mut counts = state.counts.clone();
        let mut offset = state.offset;
        let next = base_objects(
            store,
            from,
            to,
            || {
                seen += 1;
                // The clock is read every 1,024 buckets; the first of a step always goes, so
                // a run gets on.
                seen <= STEP && (!seen.is_multiple_of(1024) || !over())
            },
            &mut |o| {
                let (id, payload) = record(chain, block, &o)?;
                w.write_all(id.as_slice())?;
                w.write_all(&u16::try_from(payload.len())?.to_be_bytes())?;
                w.write_all(&payload)?;
                offset += 34 + payload.len() as u64;
                counts.add(&o);
                Ok(())
            },
        )?;
        ensure!(
            next > from,
            "storage: no progress from account bucket {from}"
        );
        w.flush()?;
        w.get_ref().sync_data()?;
        counts.next_bucket = next;
        state.counts = counts;
        state.offset = offset;
        state.done = next == to;
        save(out, &state)?;
        eprintln!(
            "storage base: account bucket {next} of {to}, {} bytes staged",
            state.offset
        );
        if over() {
            break;
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state1::base::staged;
    use crate::state1::storage::{Changes, ContractChange};
    use alloy::primitives::{B256, keccak256};

    /// A database at block 5 with small and large contracts.
    fn store(dir: &Path) -> Store {
        let store = Store::open(&dir.join("db.redb"), 64 << 20).unwrap();
        let mut changes = Changes::new();
        for c in 0..40u32 {
            let n: u32 = if c % 10 == 0 { 300 } else { 3 };
            let slots = (0..n)
                .map(|i| {
                    let k = keccak256([c.to_be_bytes(), i.to_be_bytes()].concat());
                    (k, Some(vec![1, (i % 250) as u8 + 1]))
                })
                .collect();
            // Account keys in the first 2^16 account buckets of 2^23.
            let mut a = keccak256(c.to_be_bytes());
            a[0] = 0;
            changes.insert(a, ContractChange { wipe: false, slots });
        }
        let layer = store.view(&[]).apply(&changes).unwrap();
        store.commit_block(&layer, 5, B256::repeat_byte(5)).unwrap();
        store
    }

    #[test]
    fn the_staging_resumes_and_writes_what_one_run_writes() {
        let dir = std::env::temp_dir().join(format!("storage-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = store(&dir);
        const TO: u32 = 1 << 16;
        assert!(
            stage(&store, &dir.join("x"), 1, 6, 1.0).is_err(),
            "wrong block"
        );
        // One run.
        let whole = dir.join("whole");
        let s = stage_to(&store, &whole, 1, 5, 1.0, TO).unwrap();
        assert!(s.done);
        assert_eq!(s.counts.next_bucket, TO);
        assert_eq!(s.counts.large_contracts, 4);
        assert_eq!(s.counts.small_contracts, 36);
        assert_eq!(s.counts.companions, TO as u64);
        // Steps of no time: each run does one step. A torn write past the checkpoint is
        // cut off.
        let steps = dir.join("steps");
        let mut runs = 0;
        loop {
            let s = stage_to(&store, &steps, 1, 5, 0.0, TO).unwrap();
            runs += 1;
            if s.done {
                break;
            }
            let mut f = OpenOptions::new()
                .append(true)
                .open(steps.join("storage.bin"))
                .unwrap();
            f.write_all(b"torn").unwrap();
        }
        assert!(runs > 1);
        assert_eq!(
            std::fs::read(whole.join("storage.bin")).unwrap(),
            std::fs::read(steps.join("storage.bin")).unwrap()
        );
        // Every staged record has its own identifier.
        let mut ids = std::collections::HashSet::new();
        for r in staged(&whole.join("storage.bin")).unwrap() {
            assert!(ids.insert(r.unwrap().0));
        }
        // A done staging stays done.
        assert!(stage_to(&store, &whole, 1, 5, 1.0, TO).unwrap().done);
        assert!(
            stage_to(&store, &whole, 2, 5, 1.0, TO).is_err(),
            "another chain"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
