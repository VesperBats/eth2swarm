//! Stages the code records of a state1 base (docs/state1-storage.md, *Code*): one per code
//! hash of the base's accounts, inline up to 4,088 bytes, else naming the content-addressed
//! chunks of the code, which are staged beside them, each distinct chunk once. A code record
//! is the same in every base (its identifier names only the chain and the hash); each base
//! stages all of its codes.
//!
//! The code comes from our own Erigon: its dump's `code.bin` ([`super::erigon`]) holds the
//! code of every hash at the dump's block; the code deployed after it, up to the base block,
//! is found in the blocks' traces (the prestate tracer names each account's new code hash)
//! and read with `eth_getCode` at the block that deployed it, its hash checked.
//!
//! In four phases, each resumable from `code-build.json` in the staging directory (owner's
//! rule, 2026-12-06):
//!
//! 1. `need`: the code hashes of the base's account dump, sorted, into `code-need.bin`, and
//!    those Erigon's dump lacks into `code-missing.bin`: one pass over the dump and
//!    `code.bin` (about 40 GB read on mainnet), not split by `--hours`;
//! 2. `find`: the blocks after Erigon's dump traced up to the
//!    base block, the cursor checkpointed: for each missing hash, the last [`CANDIDATES`]
//!    accounts that took it, with their blocks (an account can change its code again later in
//!    the same block, so there is more than one);
//! 3. `fetch`: the code of each found hash into `code-extra.bin` (`hash ‖ u32 length ‖
//!    code`, as `code.bin`), read from its candidates until one hashes to it, checkpointed;
//! 4. `stage`: `code-records.bin` (`identifier ‖ u16 length ‖ payload`, as
//!    [`super::base`] stages) and `code-chunks.bin` (`address ‖ u16 length ‖ span ‖ data`),
//!    from `code.bin` and `code-extra.bin` in file order, each needed hash once; the input
//!    and output offsets checkpointed, outputs cut back to them on a resume.
//!
//! Code longer than EIP-170's 24,576 bytes (deployed before the limit) has no record form:
//! such hashes are listed in the state, `too_long`, and left out, for the owner to decide.

use super::dump::{DumpReader, open_complete};
use super::storage_replay::{call, word};
use crate::addr::io::write_atomic;
use crate::swarm::bmt::cac_address;
use alloy::primitives::{Address, B256, keccak256};
use alloy::providers::DynProvider;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::EMPTY_CODE;
use ethswarm_verify::state1::storage::{CODE_CHUNK, CodeRec, MAX_CODE, MAX_INLINE_CODE, id};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

/// Blocks traced between checkpoints of the `find` phase.
const FIND_STEP: u64 = 1000;
/// Traces in flight.
const AHEAD: usize = 16;
/// Codes staged between checkpoints.
const STAGE_STEP: u64 = 100_000;
/// Accounts kept per missing hash, to read its code from.
pub const CANDIDATES: usize = 4;
/// Codes fetched between checkpoints.
const FETCH_STEP: usize = 100;

/// What the code staging is of: the base's block and dump, and Erigon's dump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSpec {
    pub chain: u64,
    /// The base block, and its state root (the account dump's).
    pub block: u64,
    pub state_root: B256,
    /// Erigon's dump: its block, and `code.bin`'s length.
    pub erigon_block: u64,
    pub erigon_code_len: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeState {
    pub spec: Option<CodeSpec>,
    /// Phase 1 done: the needed and missing hashes counted.
    pub need: Option<u64>,
    pub missing: Option<u64>,
    /// Phase 2: the next block to trace, and what was found (hash → accounts that took it,
    /// with their blocks).
    pub find_next: u64,
    pub found: BTreeMap<B256, Vec<(Address, u64)>>,
    pub find_done: bool,
    /// Phase 3: the hashes fetched (the first ones of `found`), and `code-extra.bin`'s
    /// length.
    pub fetched: usize,
    pub extra_len: u64,
    pub fetch_done: bool,
    /// Phase 4: the offsets reached in `code.bin` and `code-extra.bin`, in
    /// `code-records.bin` and `code-chunks.bin`, and what was staged.
    pub in_erigon: u64,
    pub in_extra: u64,
    pub out_records: u64,
    pub out_chunks: u64,
    pub records: u64,
    pub chunks: u64,
    pub too_long: Vec<B256>,
    pub done: bool,
}

fn save(out: &Path, s: &CodeState) -> Result<()> {
    write_atomic(&out.join("code-build.json"), &serde_json::to_vec_pretty(s)?)
}

fn write_hashes(path: &Path, hashes: &[B256]) -> Result<()> {
    let mut buf = Vec::with_capacity(hashes.len() * 32);
    for h in hashes {
        buf.extend_from_slice(h.as_slice());
    }
    write_atomic(path, &buf)
}

fn read_hashes(path: &Path) -> Result<HashSet<B256>> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    ensure!(b.len() % 32 == 0, "{} is cut off", path.display());
    Ok(b.chunks(32).map(B256::from_slice).collect())
}

/// Reads `hash ‖ u32 length ‖ code` entries of `path` from `from` to `to`, calling `f` with
/// each and the offset after it; stops when `f` says so.
fn for_each_code(
    path: &Path,
    from: u64,
    to: u64,
    mut f: impl FnMut(B256, Vec<u8>, u64) -> Result<bool>,
) -> Result<()> {
    if from >= to {
        return Ok(());
    }
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    file.seek(SeekFrom::Start(from))?;
    let mut r = BufReader::with_capacity(1 << 20, file).take(to - from);
    let mut at = from;
    while at < to {
        let mut head = [0u8; 36];
        r.read_exact(&mut head)
            .with_context(|| format!("{}: an entry cut off at {at}", path.display()))?;
        let n = u32::from_be_bytes(head[32..].try_into()?) as usize;
        let mut code = vec![0u8; n];
        r.read_exact(&mut code)?;
        at += 36 + n as u64;
        if !f(B256::from_slice(&head[..32]), code, at)? {
            break;
        }
    }
    Ok(())
}

/// A staged object: its identifier or address, and its bytes.
pub type Staged = (B256, Vec<u8>);

/// The records of one code: its code record, and its data chunks (`address`, `span ‖ data`).
pub fn code_objects(chain: u64, hash: &B256, code: &[u8]) -> Result<(Staged, Vec<Staged>)> {
    ensure!(
        keccak256(code) == *hash,
        "the code of {hash} does not hash to it"
    );
    ensure!(
        !code.is_empty() && code.len() <= MAX_CODE,
        "code of {}",
        code.len()
    );
    let (rec, chunks) = if code.len() <= MAX_INLINE_CODE {
        (CodeRec::Inline(code.to_vec()), vec![])
    } else {
        let chunks: Vec<(B256, Vec<u8>)> = code
            .chunks(CODE_CHUNK)
            .map(|c| {
                let span = c.len() as u64;
                let mut wire = span.to_le_bytes().to_vec();
                wire.extend_from_slice(c);
                (cac_address(span, c), wire)
            })
            .collect();
        (
            CodeRec::Chunks {
                length: u32::try_from(code.len())?,
                chunks: chunks.iter().map(|(a, _)| *a).collect(),
            },
            chunks,
        )
    };
    Ok(((id::code(chain, hash), rec.encode()?), chunks))
}

/// Adds to `found` the accounts of block `n`'s prestate diff `trace` that took a code hash
/// in `missing`, keeping the last [`CANDIDATES`] of each hash.
fn new_code(
    trace: &serde_json::Value,
    n: u64,
    missing: &HashSet<B256>,
    found: &mut BTreeMap<B256, Vec<(Address, u64)>>,
) -> Result<()> {
    for tx in trace.as_array().context("a block trace is not a list")? {
        let post = tx["result"]["post"]
            .as_object()
            .context("a diff without post")?;
        for (a, acc) in post {
            if let Some(c) = acc.get("codeHash") {
                let h = word(c)?;
                if missing.contains(&h) {
                    let a: Address = a.parse()?;
                    let v = found.entry(h).or_default();
                    if !v.contains(&(a, n)) {
                        if v.len() == CANDIDATES {
                            v.remove(0);
                        }
                        v.push((a, n));
                    }
                }
            }
        }
    }
    Ok(())
}

fn put(w: &mut impl Write, key: &B256, payload: &[u8]) -> Result<u64> {
    w.write_all(key.as_slice())?;
    w.write_all(&u16::try_from(payload.len())?.to_be_bytes())?;
    w.write_all(payload)?;
    Ok(34 + payload.len() as u64)
}

/// Opens `path` for writing at `offset`, cutting off what a stopped run wrote past it.
fn resume_file(path: &Path, offset: u64) -> Result<BufWriter<File>> {
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let len = f.metadata()?.len();
    ensure!(
        len >= offset,
        "{} has {len} bytes, fewer than its checkpoint's {offset}",
        path.display()
    );
    f.set_len(offset)?;
    let mut w = BufWriter::with_capacity(1 << 22, f);
    w.seek(SeekFrom::Start(offset))?;
    Ok(w)
}

/// Stages the code records of the base `spec` into `out` for at most `hours`, from where an
/// earlier run stopped: `erigon_code` is Erigon's dump's `code.bin`, `dump` the base's
/// account dump, `erigon` our Erigon (traces and code of the blocks after its dump).
pub async fn stage(
    erigon: &DynProvider,
    erigon_code: &Path,
    dump: &Path,
    out: &Path,
    spec: CodeSpec,
    hours: f64,
) -> Result<CodeState> {
    ensure!(
        spec.erigon_block <= spec.block,
        "Erigon's dump is after the base"
    );
    std::fs::create_dir_all(out)?;
    let _lock = super::upload::lock(
        out,
        "code.lock",
        "another state1-code-stage or a state1-upload-storage",
    )?;
    super::storage_stage::check_base_dir(out, spec.chain, spec.block, false)?;
    let path = out.join("code-build.json");
    let mut s: CodeState = if path.exists() {
        serde_json::from_slice(&std::fs::read(&path)?)?
    } else {
        CodeState::default()
    };
    match &s.spec {
        Some(had) => ensure!(
            *had == spec,
            "{} is of another base: {had:?}",
            path.display()
        ),
        None => {
            s.spec = Some(spec.clone());
            s.find_next = spec.erigon_block + 1;
            save(out, &s)?;
        }
    }
    let start = Instant::now();
    let over = || start.elapsed().as_secs_f64() >= hours * 3600.0;

    // 1: the hashes needed, and those Erigon's dump lacks.
    if s.need.is_none() {
        let (file, state) = open_complete(dump, spec.state_root)?;
        ensure!(
            state.block == spec.block,
            "the dump is of block {}",
            state.block
        );
        let mut need = HashSet::new();
        for a in DumpReader::new(BufReader::with_capacity(1 << 22, file).take(state.offset)) {
            let (_, a) = a?;
            if a.code_hash != EMPTY_CODE {
                need.insert(a.code_hash);
            }
        }
        let mut missing = need.clone();
        for_each_code(erigon_code, 0, spec.erigon_code_len, |h, _, _| {
            missing.remove(&h);
            Ok(true)
        })?;
        let mut need: Vec<B256> = need.into_iter().collect();
        need.sort();
        let mut missing: Vec<B256> = missing.into_iter().collect();
        missing.sort();
        write_hashes(&out.join("code-need.bin"), &need)?;
        write_hashes(&out.join("code-missing.bin"), &missing)?;
        s.need = Some(need.len() as u64);
        s.missing = Some(missing.len() as u64);
        save(out, &s)?;
        eprintln!(
            "code: {} hashes needed, {} not in Erigon's dump",
            need.len(),
            missing.len()
        );
    }

    // 2: the blocks after Erigon's dump, traced until each missing hash is found.
    if !s.find_done {
        let missing = read_hashes(&out.join("code-missing.bin"))?;
        // To the base block: the latest accounts to take a hash are the likeliest to hold it.
        // None when every hash is in Erigon's dump: then no block needs tracing (and a trace
        // that fails would stop a stage that has all it needs). Otherwise every block to the
        // base, for the latest accounts that took each hash.
        while !missing.is_empty() && s.find_next <= spec.block {
            let to = (s.find_next + FIND_STEP - 1).min(spec.block);
            let mut blocks = futures::stream::iter(s.find_next..=to)
                .map(|n| {
                    let e = erigon.clone();
                    async move {
                        let t = call(
                            &e,
                            "debug_traceBlockByNumber",
                            json!([format!("{n:#x}"), {"tracer": "prestateTracer",
                                "tracerConfig": {"diffMode": true, "disableCode": true,
                                                 "disableStorage": true}}]),
                        )
                        .await?;
                        anyhow::Ok((n, t))
                    }
                })
                .buffered(AHEAD);
            while let Some(r) = blocks.next().await {
                let (n, t) = r?;
                new_code(&t, n, &missing, &mut s.found)?;
            }
            s.find_next = to + 1;
            save(out, &s)?;
            eprintln!(
                "code: traced to block {to} of {}, {} of {} missing hashes found",
                spec.block,
                s.found.len(),
                missing.len()
            );
            if over() {
                return Ok(s);
            }
        }
        if s.found.len() < missing.len() {
            let lost: Vec<&B256> = missing
                .iter()
                .filter(|h| !s.found.contains_key(*h))
                .collect();
            bail!(
                "code: {} hashes of the base are neither in Erigon's dump nor deployed after it, e.g. {}",
                lost.len(),
                lost[0]
            );
        }
        s.find_done = true;
        save(out, &s)?;
    }

    // 3: their code, read from an account that took it, at the end of its block.
    if !s.fetch_done {
        let mut w = resume_file(&out.join("code-extra.bin"), s.extra_len)?;
        let todo: Vec<(B256, Vec<(Address, u64)>)> = s
            .found
            .iter()
            .skip(s.fetched)
            .map(|(h, c)| (*h, c.clone()))
            .collect();
        for step in todo.chunks(FETCH_STEP) {
            for (h, cands) in step {
                let mut code = None;
                // The latest first.
                for (a, n) in cands.iter().rev() {
                    let c = call(erigon, "eth_getCode", json!([a, format!("{n:#x}")])).await?;
                    let c = alloy::primitives::hex::decode(c.as_str().context("eth_getCode")?)?;
                    if keccak256(&c) == *h {
                        code = Some(c);
                        break;
                    }
                }
                let code = code.with_context(|| {
                    format!("code {h}: none of its accounts {cands:?} holds it at its block's end")
                })?;
                w.write_all(h.as_slice())?;
                w.write_all(&u32::try_from(code.len())?.to_be_bytes())?;
                w.write_all(&code)?;
                s.extra_len += 36 + code.len() as u64;
            }
            w.flush()?;
            w.get_ref().sync_data()?;
            s.fetched += step.len();
            save(out, &s)?;
            if over() {
                return Ok(s);
            }
        }
        s.fetch_done = true;
        save(out, &s)?;
    }

    // 4: the records, Erigon's codes first, then the ones found after it.
    if !s.done {
        let need = read_hashes(&out.join("code-need.bin"))?;
        let mut records = resume_file(&out.join("code-records.bin"), s.out_records)?;
        let mut chunks = resume_file(&out.join("code-chunks.bin"), s.out_chunks)?;
        let extra = out.join("code-extra.bin");
        let extra_len = s.extra_len;
        // Each distinct chunk once: the chunks staged before this run, read back.
        let mut seen: HashSet<B256> = HashSet::new();
        for r in super::base::staged_at(&out.join("code-chunks.bin"), 0)? {
            let (a, _, at) = r?;
            if at > s.out_chunks {
                break;
            }
            seen.insert(a);
        }
        let inputs = [
            (erigon_code.to_path_buf(), spec.erigon_code_len, false),
            (extra, extra_len, true),
        ];
        for (input, len, is_extra) in inputs {
            loop {
                let from = if is_extra { s.in_extra } else { s.in_erigon };
                if from >= len {
                    break;
                }
                let mut next = s.clone();
                let mut n = 0u64;
                for_each_code(&input, from, len, |h, code, at| {
                    if need.contains(&h) {
                        if code.len() > MAX_CODE {
                            next.too_long.push(h);
                        } else {
                            let ((id, rec), cs) = code_objects(spec.chain, &h, &code)?;
                            next.out_records += put(&mut records, &id, &rec)?;
                            next.records += 1;
                            for (a, wire) in cs {
                                if seen.insert(a) {
                                    next.out_chunks += put(&mut chunks, &a, &wire)?;
                                    next.chunks += 1;
                                }
                            }
                        }
                    }
                    if is_extra {
                        next.in_extra = at;
                    } else {
                        next.in_erigon = at;
                    }
                    n += 1;
                    Ok(n < STAGE_STEP)
                })?;
                records.flush()?;
                chunks.flush()?;
                records.get_ref().sync_data()?;
                chunks.get_ref().sync_data()?;
                s = next;
                save(out, &s)?;
                eprintln!("code: {} records and {} chunks staged", s.records, s.chunks);
                if over() {
                    return Ok(s);
                }
            }
        }
        ensure!(
            s.records + s.too_long.len() as u64 == s.need.unwrap_or(0),
            "code: {} records and {} too long for {} hashes needed",
            s.records,
            s.too_long.len(),
            s.need.unwrap_or(0)
        );
        s.done = true;
        save(out, &s)?;
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ethswarm_verify::state1::storage::code_chunks;

    #[test]
    fn code_is_inline_or_in_chunks_named_by_its_record() {
        let short = vec![0x60u8; 100];
        let ((id1, rec), cs) = code_objects(1, &keccak256(&short), &short).unwrap();
        assert_eq!(id1, id::code(1, &keccak256(&short)));
        assert!(cs.is_empty());
        assert_eq!(CodeRec::decode(&rec).unwrap(), CodeRec::Inline(short));

        let long: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        let ((_, rec), cs) = code_objects(1, &keccak256(&long), &long).unwrap();
        assert_eq!(cs.len(), code_chunks(long.len()));
        let CodeRec::Chunks { length, chunks } = CodeRec::decode(&rec).unwrap() else {
            panic!("chunks")
        };
        assert_eq!(length as usize, long.len());
        let mut back = vec![];
        for ((a, wire), named) in cs.iter().zip(&chunks) {
            assert_eq!(a, named);
            let span = u64::from_le_bytes(wire[..8].try_into().unwrap());
            assert_eq!(span as usize, wire.len() - 8);
            assert_eq!(cac_address(span, &wire[8..]), *a);
            back.extend_from_slice(&wire[8..]);
        }
        assert_eq!(back, long);

        assert!(code_objects(1, &B256::ZERO, &long).is_err(), "wrong hash");
    }

    #[test]
    fn new_code_is_found_in_a_prestate_diff() {
        // As our Erigon traces block 26,573,000 (debug_traceBlockByNumber, the prestate
        // tracer in diff mode, code and storage left out): a contract created.
        let h: B256 = "0x1e483b601b94a17fd7e0c4aec5a4a99131ff675ff3a4c7abb0e6a65d540ba9d7"
            .parse()
            .unwrap();
        let t = json!([
            {"txHash": "0x01", "result": {"pre": {}, "post": {
                "0xf1c8f2435822f656a82d2686e9eddd1049e6566e": {"codeHash": h, "nonce": 1},
                "0x00000000000000000000000000000000000000aa": {"balance": "0x1"}}}},
            {"txHash": "0x02", "result": {"pre": {}, "post": {
                "0x00000000000000000000000000000000000000bb": {"codeHash": h, "nonce": 1}}}}
        ]);
        let missing: HashSet<B256> = [h].into();
        let mut found = BTreeMap::new();
        new_code(&t, 26_573_000, &missing, &mut found).unwrap();
        new_code(&t, 26_573_000, &missing, &mut found).unwrap();
        assert_eq!(found[&h].len(), 2, "each account once");
        assert_eq!(
            found[&h][0].0,
            "0xf1c8f2435822f656a82d2686e9eddd1049e6566e"
                .parse::<Address>()
                .unwrap()
        );
        new_code(&t, 26_573_001, &missing, &mut found).unwrap();
        new_code(&t, 26_573_002, &missing, &mut found).unwrap();
        assert_eq!(found[&h].len(), CANDIDATES);
        assert_eq!(found[&h].last().unwrap().1, 26_573_002, "the latest kept");
        assert!(new_code(&json!({}), 1, &missing, &mut found).is_err());
    }

    #[test]
    fn code_entries_read_in_steps_from_an_offset() {
        let dir = std::env::temp_dir().join(format!("code-stage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("code.bin");
        let mut buf = vec![];
        let codes: Vec<Vec<u8>> = (1..5u8).map(|i| vec![i; i as usize * 10]).collect();
        for c in &codes {
            buf.extend_from_slice(keccak256(c).as_slice());
            buf.extend_from_slice(&(c.len() as u32).to_be_bytes());
            buf.extend_from_slice(c);
        }
        std::fs::write(&p, &buf).unwrap();
        let mut seen = vec![];
        let mut at = 0;
        for_each_code(&p, 0, buf.len() as u64, |h, c, next| {
            assert_eq!(keccak256(&c), h);
            seen.push(c);
            at = next;
            Ok(seen.len() < 2)
        })
        .unwrap();
        assert_eq!(seen.len(), 2);
        for_each_code(&p, at, buf.len() as u64, |_, c, _| {
            seen.push(c);
            Ok(true)
        })
        .unwrap();
        assert_eq!(seen, codes);
        assert!(for_each_code(&p, 0, buf.len() as u64 - 1, |_, _, _| Ok(true)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
