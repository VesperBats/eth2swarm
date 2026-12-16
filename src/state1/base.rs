//! Builds a state1 base from an account dump (docs/state1.md, *Publishing*, steps 1 to 4),
//! into a staging directory that the upload (part 5) sends through the sink in order:
//!
//! - `buckets.bin`: every bucket record, 2^23 of them in the mainnet cut, with the node
//!   records of each split bucket before it;
//! - `paths.bin`: the 2^20 path records;
//! - `crown.bin`, `head.bin`, `origin.bin`.
//!
//! The flat cut stages `buckets.bin` (its one bucket and its node records), `head.bin` and
//! `origin.bin`. `super::upload` sends them.
//!
//! Each file is a sequence of `identifier (32 bytes) ‖ length (u16) ‖ payload`. Nothing is
//! staged past the bucket pass (`buckets.bin` and `tops.bin`; in the flat cut, nothing at
//! all) until the root the records rebuild equals the state root, and
//! the staged files count only once `build.json` says the build is done.
//!
//! The bucket pass is resumable (owner's rule, 2026-12-05): `build.json` records how far it
//! got after every checkpoint, and a resume truncates `buckets.bin` and `tops.bin` to it.
//! The pass after it reads only `tops.bin` (512 MB) and takes minutes, so it is redone whole.

use super::dump::{DumpReader, open_complete};
use crate::addr::io::write_atomic;
use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::{Account, EMPTY_ROOT};
use ethswarm_verify::state1::build::{bucket, group_ref, ref_bytes};
use ethswarm_verify::state1::records::{Crown, Cut, Head, Origin, PathRec, crown_nibbles, id};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const BUCKETS: u32 = 1 << 23;

/// What the base is of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseSpec {
    pub chain: u64,
    pub block: u64,
    pub block_hash: B256,
    /// Header `block`'s state root, which the records must rebuild.
    pub state_root: B256,
    pub mainnet_cut: bool,
}

impl BaseSpec {
    /// Everything but the block hash, which only the head and origin records carry: a
    /// resume may correct it. The state root names the dump, so it is never corrected.
    fn same_records(&self, other: &Self) -> bool {
        Self {
            block_hash: other.block_hash,
            ..self.clone()
        } == *other
    }
}

impl BaseSpec {
    fn cut(&self) -> Cut {
        if self.mainnet_cut {
            Cut::Mainnet
        } else {
            Cut::Flat
        }
    }
}

/// Where a build stands, saved in `build.json` after every checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildState {
    pub spec: BaseSpec,
    /// The dump the build reads (its root is the spec's state root): its accounts, length
    /// and last key, which a resume must find again.
    pub dump_accounts: u64,
    pub dump_len: u64,
    pub dump_last_key: Option<B256>,
    /// The next bucket prefix to build.
    pub next_bucket: u32,
    /// Accounts of the dump consumed, and the bytes of the dump file they take.
    pub accounts: u64,
    pub dump_offset: u64,
    /// Bytes of `buckets.bin` and records in it that are complete.
    pub buckets_offset: u64,
    pub records: u64,
    pub splits: u64,
    /// Set once the records rebuild the state root and everything below head and origin is
    /// staged.
    pub root_checked: bool,
    pub done: bool,
}

fn put(w: &mut impl Write, id: &B256, payload: &[u8]) -> Result<u64> {
    w.write_all(id.as_slice())?;
    w.write_all(&u16::try_from(payload.len())?.to_be_bytes())?;
    w.write_all(payload)?;
    Ok(34 + payload.len() as u64)
}

/// Reads a staged file back: `(identifier, payload)` in order.
#[cfg(test)]
pub fn staged(path: &Path) -> Result<impl Iterator<Item = Result<(B256, Vec<u8>)>> + use<>> {
    Ok(staged_at(path, 0)?.map(|r| r.map(|(id, p, _)| (id, p))))
}

/// Reads a staged file from byte `offset`, a record's start: `(identifier, payload, the
/// offset after it)` in order. A record cut off at the end is an error.
pub fn staged_at(
    path: &Path,
    offset: u64,
) -> Result<impl Iterator<Item = Result<(B256, Vec<u8>, u64)>> + use<>> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = f.metadata()?.len();
    ensure!(
        offset <= len,
        "{} has {len} bytes, fewer than the offset {offset}",
        path.display()
    );
    f.seek(SeekFrom::Start(offset))?;
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut at = offset;
    let name = path.display().to_string();
    Ok(std::iter::from_fn(move || {
        let mut head = [0u8; 34];
        match r.read_exact(&mut head[..1]) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return None,
            Err(e) => return Some(Err(e.into())),
            Ok(()) => {}
        }
        let mut rest = || -> Result<(B256, Vec<u8>, u64)> {
            r.read_exact(&mut head[1..])?;
            let mut payload = vec![0u8; u16::from_be_bytes([head[32], head[33]]) as usize];
            r.read_exact(&mut payload)?;
            at += 34 + payload.len() as u64;
            Ok((B256::from_slice(&head[..32]), payload, at))
        };
        Some(rest().with_context(|| format!("{name}: a record cut off at byte {at}")))
    }))
}

/// Builds the base of `spec` from the complete dump at `dump` into `out`, resuming a build
/// of the same base. Fails, with nothing staged past the buckets, when the records do not
/// rebuild the state root.
pub fn build(dump: &Path, out: &Path, spec: &BaseSpec) -> Result<BuildState> {
    // Before anything else: the dump must be complete, of the state root and of the block.
    let (_, dumped) = open_complete(dump, spec.state_root)?;
    ensure!(
        dumped.block == spec.block,
        "{} is a dump of block {}, not {}",
        dump.display(),
        dumped.block,
        spec.block
    );
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    // One build per directory at a time.
    let lock_path = out.join("build.lock");
    let lock =
        File::create(&lock_path).with_context(|| format!("creating {}", lock_path.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!(
                "another state1-build, a state1-upload, a state1-upload-storage or a state1-select \
                 holds {}",
                lock_path.display()
            )
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("locking {}", lock_path.display()));
        }
    }
    ensure!(
        !out.join("select.json").exists(),
        "{} holds a part (state1-select), not a build",
        out.display()
    );
    let state_path = out.join("build.json");
    let mut state = if state_path.exists() {
        let mut s: BuildState =
            serde_json::from_slice(&std::fs::read(&state_path)?).with_context(|| {
                format!(
                    "reading {}: a build that cannot be read starts over in a new directory",
                    state_path.display()
                )
            })?;
        ensure!(
            s.spec.same_records(spec),
            "{} holds a build of another base",
            out.display()
        );
        ensure!(
            (s.dump_accounts, s.dump_len, s.dump_last_key)
                == (dumped.accounts, dumped.offset, dumped.last_key),
            "{} was built from another dump than {}",
            out.display(),
            dump.display()
        );
        if s.spec != *spec {
            // An upload that began sent the old head, or will: its records stay as staged.
            ensure!(
                !out.join("upload.json").exists(),
                "the upload of {} began with block hash {}: its head and origin are not \
                 restaged. Build the base for {} in a new directory, and upload that under \
                 another key",
                out.display(),
                s.spec.block_hash,
                spec.block_hash
            );
            // A corrected block hash, which only the head and origin records carry: they are
            // restaged, everything below them stands. build.json says not done first, so
            // the old ones never count; finish() overwrites them.
            eprintln!(
                "state1 build: block hash changed from {} to {}, restaging head and origin",
                s.spec.block_hash, spec.block_hash
            );
            s.spec = spec.clone();
            s.done = false;
            save(out, &s)?;
        }
        s
    } else {
        BuildState {
            spec: spec.clone(),
            dump_accounts: dumped.accounts,
            dump_len: dumped.offset,
            dump_last_key: dumped.last_key,
            next_bucket: 0,
            accounts: 0,
            dump_offset: 0,
            buckets_offset: 0,
            records: 0,
            splits: 0,
            root_checked: false,
            done: false,
        }
    };
    if state.done {
        staged_whole(out, &state)?;
        return Ok(state);
    }
    if !state.root_checked {
        match spec.cut() {
            Cut::Flat => flat(dump, out, &mut state)?,
            Cut::Mainnet => {
                buckets(dump, out, &mut state, Duration::from_secs(60), BUCKETS)?;
                upper(out, &mut state)?;
            }
        }
    }
    finish(out, &mut state)?;
    Ok(state)
}

/// A done build's staged files are all there, `buckets.bin` as long as recorded. Their
/// records are checked when the upload fetches them back (part 5).
fn staged_whole(out: &Path, state: &BuildState) -> Result<()> {
    let mut files = vec!["buckets.bin", "head.bin", "origin.bin"];
    if state.spec.mainnet_cut {
        files.extend(["paths.bin", "crown.bin"]);
    }
    for f in files {
        let len = std::fs::metadata(out.join(f))
            .with_context(|| format!("{} is missing from a done build", f))?
            .len();
        ensure!(len > 0, "{f} is empty in a done build");
    }
    ensure!(
        std::fs::metadata(out.join("buckets.bin"))?.len() == state.buckets_offset,
        "buckets.bin is not the length build.json records"
    );
    Ok(())
}

/// The build staged in `out`, refused unless it is done and its files are whole.
pub fn load_done(out: &Path) -> Result<BuildState> {
    let p = out.join("build.json");
    let state: BuildState = serde_json::from_slice(
        &std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?,
    )
    .with_context(|| format!("reading {}", p.display()))?;
    ensure!(
        state.done,
        "the build in {} is not done: run state1-build to finish it",
        out.display()
    );
    staged_whole(out, &state)?;
    Ok(state)
}

fn save(out: &Path, state: &BuildState) -> Result<()> {
    write_atomic(&out.join("build.json"), &serde_json::to_vec_pretty(state)?)
}

/// The flat cut: one bucket for the whole trie, built in memory (small chains only).
fn flat(dump: &Path, out: &Path, state: &mut BuildState) -> Result<()> {
    let spec = &state.spec;
    let accounts: Vec<(B256, Account)> =
        DumpReader::open(dump, spec.state_root)?.collect::<Result<_>>()?;
    let built = bucket(spec.chain, spec.block, Cut::Flat, 0, &accounts)?;
    let root = match ref_bytes(&built.tops[0])? {
        h if h == B256::ZERO => EMPTY_ROOT,
        h => h,
    };
    ensure!(
        root == spec.state_root,
        "the dump rebuilds state root {root}, not {}",
        spec.state_root
    );
    let mut w = BufWriter::new(File::create(out.join("buckets.bin"))?);
    let mut offset = 0;
    for (id, rec) in &built.records {
        offset += put(&mut w, id, rec)?;
    }
    w.flush()?;
    w.get_ref().sync_all()?;
    state.accounts = accounts.len() as u64;
    state.records = built.records.len() as u64;
    state.splits = built.split as u64;
    state.buckets_offset = offset;
    state.next_bucket = 1;
    state.root_checked = true;
    save(out, state)
}

/// The mainnet cut's bucket pass: every bucket in prefix order, with the two depth-6
/// references of each into `tops.bin` (64 bytes a bucket, at its prefix's offset), up to
/// bucket `until` (tests stop early to resume).
fn buckets(
    dump: &Path,
    out: &Path,
    state: &mut BuildState,
    every: Duration,
    until: u32,
) -> Result<()> {
    let (chain, s) = (state.spec.chain, state.spec.block);
    let open = |name: &str| {
        OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(out.join(name))
    };
    // Whatever came after the last checkpoint is redone; what came before must be there.
    let resume = |name: &str, at: u64| -> Result<File> {
        let mut f = open(name)?;
        let len = f.metadata()?.len();
        ensure!(
            len >= at,
            "{name} has {len} bytes, fewer than the {at} build.json records"
        );
        f.set_len(at)?;
        f.seek(SeekFrom::Start(at))?;
        Ok(f)
    };
    let bf = resume("buckets.bin", state.buckets_offset)?;
    let tf = resume("tops.bin", state.next_bucket as u64 * 64)?;
    let (mut bw, mut tw) = (
        BufWriter::with_capacity(1 << 22, bf),
        BufWriter::with_capacity(1 << 20, tf),
    );

    let (mut df, _) = open_complete(dump, state.spec.state_root)?;
    df.seek(SeekFrom::Start(state.dump_offset))?;
    let mut reader = DumpReader::new(BufReader::with_capacity(1 << 22, df));
    let mut accounts = std::iter::from_fn(|| reader.next_sized()).peekable();
    let mut at = Instant::now();
    let mut last: Option<B256> = None;
    while state.next_bucket < until {
        let b = state.next_bucket;
        let mut mine = Vec::new();
        let mut bytes = 0u64;
        while let Some(next) = accounts.peek() {
            let (k, _, _) = next.as_ref().map_err(|e| anyhow::anyhow!("{e:#}"))?;
            let kb = u32::from_be_bytes(k[..4].try_into()?) >> 9;
            ensure!(kb >= b, "dump keys out of order at {k}");
            if kb != b {
                break;
            }
            let (k, a, size) = accounts.next().unwrap()?;
            if let Some(l) = last {
                ensure!(k > l, "dump keys out of order at {k}");
            }
            last = Some(k);
            bytes += size;
            mine.push((k, a));
        }
        let built = bucket(chain, s, Cut::Mainnet, b, &mine)?;
        for (id, rec) in &built.records {
            state.buckets_offset += put(&mut bw, id, rec)?;
        }
        tw.write_all(ref_bytes(&built.tops[0])?.as_slice())?;
        tw.write_all(ref_bytes(&built.tops[1])?.as_slice())?;
        state.records += built.records.len() as u64;
        state.splits += built.split as u64;
        state.accounts += mine.len() as u64;
        state.dump_offset += bytes;
        state.next_bucket += 1;
        if at.elapsed() >= every || state.next_bucket == until {
            for w in [&mut bw as &mut BufWriter<File>, &mut tw] {
                w.flush()?;
                w.get_ref().sync_all()?;
            }
            save(out, state)?;
            at = Instant::now();
            eprintln!(
                "state1 build: {} of {BUCKETS} buckets, {} accounts, {} split",
                state.next_bucket, state.accounts, state.splits
            );
        }
    }
    if until == BUCKETS {
        ensure!(
            accounts.next().is_none(),
            "the dump has accounts past the last bucket"
        );
    }
    Ok(())
}

/// The mainnet cut's levels above the buckets: the root check, then the path records and
/// the crown.
fn upper(out: &Path, state: &mut BuildState) -> Result<()> {
    let spec = state.spec.clone();
    let tops_path = out.join("tops.bin");
    ensure!(
        std::fs::metadata(&tops_path)?.len() == BUCKETS as u64 * 64,
        "tops.bin is incomplete"
    );
    // Depth-5 references, one per 512 bytes of tops (16 depth-6 references).
    let mut r = BufReader::with_capacity(1 << 22, File::open(&tops_path)?);
    let mut r5 = vec![B256::ZERO; 1 << 20];
    let mut group = [B256::ZERO; 16];
    let mut buf = [0u8; 512];
    for slot in r5.iter_mut() {
        r.read_exact(&mut buf)?;
        for (g, c) in group.iter_mut().zip(buf.chunks(32)) {
            *g = B256::from_slice(c);
        }
        *slot = group_ref(&group)?;
    }
    let up = |below: &[B256]| -> Result<Vec<B256>> {
        below.chunks(16).map(|g| group_ref(g.try_into()?)).collect()
    };
    let r4 = up(&r5)?;
    let r3 = up(&r4)?;
    let r2 = up(&r3)?;
    let r1 = up(&r2)?;
    // The mainnet cut refuses an empty trie (docs/state1.md, *The flat cut*).
    let root = group_ref(r1.as_slice().try_into()?)?;
    ensure!(root != B256::ZERO, "the mainnet cut refuses an empty trie");
    ensure!(
        root == spec.state_root,
        "the dump rebuilds state root {root}, not {}",
        spec.state_root
    );
    let mut r = BufReader::with_capacity(1 << 22, File::open(&tops_path)?);
    let mut w = BufWriter::with_capacity(1 << 22, File::create(out.join("paths.bin"))?);
    let group16 =
        |refs: &[B256], i: usize| -> [B256; 16] { refs[16 * i..16 * i + 16].try_into().unwrap() };
    for p in 0..(1usize << 20) {
        r.read_exact(&mut buf)?;
        let mut tops = [B256::ZERO; 16];
        for (g, c) in tops.iter_mut().zip(buf.chunks(32)) {
            *g = B256::from_slice(c);
        }
        let rec = PathRec {
            prefix: p as u32,
            groups: [
                group16(&r3, p >> 12),
                group16(&r4, p >> 8),
                group16(&r5, p >> 4),
                tops,
            ],
        };
        put(
            &mut w,
            &id::path(spec.chain, spec.block, p as u32),
            &rec.encode()?,
        )?;
    }
    w.flush()?;
    w.get_ref().sync_all()?;
    let mut w = BufWriter::new(File::create(out.join("crown.bin"))?);
    for part in 0..3u8 {
        let n = crown_nibbles(part);
        let refs = r2[16 * n.start..16 * n.end].to_vec();
        put(
            &mut w,
            &id::crown(spec.chain, spec.block, part),
            &Crown { part, refs }.encode()?,
        )?;
    }
    w.flush()?;
    w.get_ref().sync_all()?;
    state.root_checked = true;
    save(out, state)
}

/// The head and origin records, staged once the root is checked.
fn finish(out: &Path, state: &mut BuildState) -> Result<()> {
    ensure!(state.root_checked, "the root was not checked");
    let spec = &state.spec;
    let head = Head {
        block: spec.block,
        generation_start: spec.block,
        generation_bits: 0,
        cut: spec.cut(),
        cover: 0,
    };
    let mut w = File::create(out.join("head.bin"))?;
    put(
        &mut w,
        &id::head(spec.chain, &spec.block_hash),
        &head.encode()?,
    )?;
    w.sync_all()?;
    let origin = Origin {
        block: spec.block,
        block_hash: spec.block_hash,
    };
    let mut w = File::create(out.join("origin.bin"))?;
    put(&mut w, &id::origin(spec.chain), &origin.encode()?)?;
    w.sync_all()?;
    state.done = true;
    staged_whole(out, state)?;
    save(out, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state1::dump::{DumpState, Every, ingest};
    use ethswarm_verify::state1::read::Base;
    use std::collections::HashMap;
    use std::path::PathBuf;

    const DEV: &str = include_str!("../../testdata/state1/geth-dev-dump.jsonl");
    const DEV_ROOT: &str = "0x38cf346d1b14e47dd5dcc18444ded9b3480ba9d616a59aa9a056b6f0091c07a9";

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("state1-base-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn records(out: &Path) -> HashMap<B256, Vec<u8>> {
        let mut all = HashMap::new();
        for f in [
            "buckets.bin",
            "paths.bin",
            "crown.bin",
            "head.bin",
            "origin.bin",
        ] {
            if out.join(f).exists() {
                for r in staged(&out.join(f)).unwrap() {
                    let (id, p) = r.unwrap();
                    all.insert(id, p);
                }
            }
        }
        all
    }

    #[test]
    fn a_staged_file_reads_on_from_an_offset_and_refuses_a_cut_record() {
        let dir = tmp("staged-at");
        let path = dir.join("f.bin");
        let mut w = Vec::new();
        let ids: Vec<B256> = (1..=3u8).map(B256::repeat_byte).collect();
        let mut ends = Vec::new();
        let mut at = 0;
        for (i, id) in ids.iter().enumerate() {
            at += put(&mut w, id, &vec![i as u8; i * 7]).unwrap();
            ends.push(at);
        }
        std::fs::write(&path, &w).unwrap();
        let all: Vec<_> = staged_at(&path, 0).unwrap().map(Result::unwrap).collect();
        assert_eq!(
            all.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
            ids.iter()
                .copied()
                .zip(ends.iter().copied())
                .collect::<Vec<_>>()
        );
        // From the end of the first record: the other two, with the same offsets.
        let rest: Vec<_> = staged_at(&path, ends[0])
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rest, all[1..]);
        assert_eq!(staged_at(&path, ends[2]).unwrap().count(), 0);
        assert!(staged_at(&path, ends[2] + 1).is_err());
        // A record cut off is an error, not the end.
        std::fs::write(&path, &w[..w.len() - 1]).unwrap();
        let last = staged_at(&path, ends[1]).unwrap().next().unwrap();
        assert!(last.unwrap_err().to_string().contains("cut off"));
    }

    #[test]
    fn a_geth_dev_dump_builds_its_state_root_and_reads_back() {
        let dir = tmp("dev");
        let dump = dir.join("dump.bin");
        let mut s = DumpState {
            block: 9,
            root: None,
            offset: 0,
            accounts: 0,
            last_key: None,
            done: false,
        };
        ingest(DEV.as_bytes(), &dump, &mut s, None, Every::default()).unwrap();
        s.done = true;
        std::fs::write(
            dump.with_extension("bin.state.json"),
            serde_json::to_vec(&s).unwrap(),
        )
        .unwrap();
        let root: B256 = DEV_ROOT.parse().unwrap();
        let spec = BaseSpec {
            chain: 1337,
            block: 9,
            block_hash: B256::repeat_byte(9),
            state_root: root,
            mainnet_cut: false,
        };
        let out = dir.join("base");
        let built = build(&dump, &out, &spec).unwrap();
        assert!(built.done && built.root_checked);
        assert_eq!(built.accounts, 26);
        let err = crate::state1::select::select(&out, &dir.join("part"), 1).unwrap_err();
        assert!(format!("{err}").contains("flat cut"), "{err}");
        // Every account reads back against the state root.
        let all = records(&out);
        let mut fetch = |id: B256| all.get(&id).cloned().context("no record");
        let base = Base::open(1337, &mut fetch).unwrap();
        for acct in DumpReader::open(&dump, root).unwrap() {
            let (k, a) = acct.unwrap();
            assert_eq!(base.account(root, &k, &mut fetch).unwrap(), Some(a));
        }
        // A wrong state root stops the build before head and origin are staged.
        let wrong = BaseSpec {
            state_root: B256::repeat_byte(1),
            ..spec
        };
        let out2 = dir.join("wrong");
        // Refused by the dump's own root, before anything is created.
        assert!(build(&dump, &out2, &wrong).is_err());
        assert!(!out2.exists());
        // A dump whose state file claims that root reaches the builder's root check, which
        // stops it with nothing staged.
        let claimed = dir.join("claimed.bin");
        std::fs::copy(&dump, &claimed).unwrap();
        let mut cs = s.clone();
        cs.root = Some(wrong.state_root);
        std::fs::write(
            claimed.with_extension("bin.state.json"),
            serde_json::to_vec(&cs).unwrap(),
        )
        .unwrap();
        let err = build(&claimed, &out2, &wrong).unwrap_err();
        assert!(format!("{err}").contains("rebuilds state root"), "{err}");
        for f in ["buckets.bin", "head.bin", "origin.bin", "build.json"] {
            assert!(!out2.join(f).exists(), "{f}");
        }
        // A corrected block hash restages head and origin over the same build.
        let fixed = BaseSpec {
            block_hash: B256::repeat_byte(7),
            ..spec.clone()
        };
        let rebuilt = build(&dump, &out, &fixed).unwrap();
        assert!(rebuilt.done && rebuilt.spec == fixed);
        assert!(records(&out).contains_key(&id::head(1337, &fixed.block_hash)));
        // Not once its upload began: the head it sent stays the staged one.
        std::fs::write(out.join("upload.json"), b"{}").unwrap();
        let err = build(&dump, &out, &spec).unwrap_err();
        assert!(format!("{err}").contains("upload of"), "{err}");
        assert!(records(&out).contains_key(&id::head(1337, &fixed.block_hash)));
        std::fs::remove_file(out.join("upload.json")).unwrap();
        // Another chain or another block is refused.
        for other in [
            BaseSpec {
                chain: 1,
                ..spec.clone()
            },
            BaseSpec {
                block: 10,
                ..spec.clone()
            },
        ] {
            assert!(build(&dump, &out, &other).is_err());
        }
        // A build.json of another state root, or of another dump with the same count and
        // length, is refused.
        let saved = std::fs::read(out.join("build.json")).unwrap();
        let state: BuildState = serde_json::from_slice(&saved).unwrap();
        for changed in [
            BuildState {
                spec: BaseSpec {
                    state_root: B256::repeat_byte(3),
                    ..fixed.clone()
                },
                ..state.clone()
            },
            BuildState {
                dump_last_key: Some(B256::repeat_byte(4)),
                ..state.clone()
            },
        ] {
            save(&out, &changed).unwrap();
            assert!(build(&dump, &out, &fixed).is_err());
        }
        std::fs::write(out.join("build.json"), saved).unwrap();
        assert!(build(&dump, &out, &fixed).unwrap().done);
        // A done build missing a staged file is refused.
        std::fs::remove_file(out.join("origin.bin")).unwrap();
        assert!(build(&dump, &out, &fixed).is_err());
        // A resume whose staged files are shorter than build.json records is refused.
        let out3 = dir.join("short");
        std::fs::create_dir_all(&out3).unwrap();
        let mut state = BuildState {
            spec: BaseSpec {
                mainnet_cut: true,
                ..spec
            },
            dump_accounts: 26,
            dump_len: s.offset,
            dump_last_key: s.last_key,
            next_bucket: 0,
            accounts: 0,
            dump_offset: 0,
            buckets_offset: 100,
            records: 0,
            splits: 0,
            root_checked: false,
            done: false,
        };
        let err = buckets(&dump, &out3, &mut state, Duration::from_secs(60), 1).unwrap_err();
        assert!(format!("{err}").contains("fewer than"), "{err}");
        assert_eq!(
            std::fs::metadata(out3.join("buckets.bin")).unwrap().len(),
            0
        );
    }

    /// The mainnet cut over a small trie that meets the structural requirement: the first
    /// six nibbles of every key from {0, 1}, so every node down to depth 5 has two
    /// children. Builds all 2^23 buckets three times: a whole build and a resumed one, about
    /// 3.1 GB each (`buckets.bin` 386 MB, `tops.bin` 512 MiB, `paths.bin` 2.2 GB) and both
    /// on disk at once, about 6.2 GB at the peak under the temp directory; then one whose
    /// dump rebuilds another root, which stops at about 0.9 GB. The test removes them. Run with `cargo test --release -- --ignored mainnet_cut`.
    #[test]
    #[ignore]
    fn mainnet_cut_builds_resumes_and_reads_back() {
        use alloy::primitives::{U256, keccak256};
        use ethswarm_verify::state1::account::EMPTY_CODE;
        let dir = tmp("mainnet");
        let mut accounts: Vec<(B256, Account)> = (0..256u64)
            .map(|i| {
                let mut k = keccak256(i.to_be_bytes());
                let six = (i % 64) as u32;
                // Nibbles 0..6 are the six bits of `six`, one per nibble.
                let bits: u32 =
                    (0..6).fold(0, |acc, n| acc | (((six >> (5 - n)) & 1) << (4 * (5 - n))));
                k.0[0] = (bits >> 16) as u8;
                k.0[1] = (bits >> 8) as u8;
                k.0[2] = bits as u8;
                (
                    k,
                    Account {
                        nonce: i,
                        balance: U256::from(i),
                        storage_root: EMPTY_ROOT,
                        code_hash: EMPTY_CODE,
                    },
                )
            })
            .collect();
        accounts.sort_by_key(|(k, _)| *k);
        accounts.dedup_by_key(|(k, _)| *k);
        let mut hb = alloy_trie::HashBuilder::default();
        for (k, a) in &accounts {
            hb.add_leaf(alloy_trie::Nibbles::unpack(k), &a.full_rlp());
        }
        let root = hb.root();
        let spec = BaseSpec {
            chain: 1,
            block: 5,
            block_hash: B256::repeat_byte(5),
            state_root: root,
            mainnet_cut: true,
        };
        let dump = write_dump(&dir.join("dump.bin"), &accounts, root);
        let len = std::fs::metadata(&dump).unwrap().len();
        // Uninterrupted, then interrupted halfway with bytes past the checkpoint, resumed.
        let whole_dir = dir.join("whole");
        let built = build(&dump, &whole_dir, &spec).unwrap();
        assert!(built.done);
        assert_eq!(
            built.records, BUCKETS as u64,
            "no bucket of 4 accounts splits"
        );
        let out = dir.join("base");
        std::fs::create_dir_all(&out).unwrap();
        let mut state = BuildState {
            spec: spec.clone(),
            dump_accounts: accounts.len() as u64,
            dump_len: len,
            dump_last_key: accounts.last().map(|(k, _)| *k),
            next_bucket: 0,
            accounts: 0,
            dump_offset: 0,
            buckets_offset: 0,
            records: 0,
            splits: 0,
            root_checked: false,
            done: false,
        };
        buckets(
            &dump,
            &out,
            &mut state,
            Duration::from_secs(3600),
            BUCKETS / 2 + 3,
        )
        .unwrap();
        for f in ["buckets.bin", "tops.bin"] {
            let mut w = OpenOptions::new().append(true).open(out.join(f)).unwrap();
            w.write_all(&[0xee; 100]).unwrap();
        }
        let resumed = build(&dump, &out, &spec).unwrap();
        assert_eq!(resumed, built);
        for f in [
            "buckets.bin",
            "tops.bin",
            "paths.bin",
            "crown.bin",
            "head.bin",
            "origin.bin",
        ] {
            assert!(same_file(&out.join(f), &whole_dir.join(f)), "{f}");
        }
        // Every account reads back, from the records on its path only.
        let mut wanted =
            std::collections::HashSet::from([id::origin(1), id::head(1, &spec.block_hash)]);
        wanted.extend((0..3).map(|p| id::crown(1, 5, p)));
        for (k, _) in &accounts {
            let b = u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9;
            wanted.extend([id::path(1, 5, b >> 3), id::bucket(1, 5, b)]);
        }
        let all = records_in(&out, &wanted);
        let mut fetch = |id: B256| all.get(&id).cloned().context("no record");
        let base = Base::open(1, &mut fetch).unwrap();
        for (k, a) in &accounts {
            assert_eq!(base.account(root, k, &mut fetch).unwrap().as_ref(), Some(a));
        }
        // A part (state1-select): the keys under nibble 1 read back from its records alone,
        // proved against the same root; a key under nibble 0 finds no path record.
        let part = dir.join("part");
        let (pst, sel) = crate::state1::select::select(&whole_dir, &part, 1).unwrap();
        assert_eq!((sel.buckets, sel.paths, sel.nodes), (1 << 19, 1 << 16, 0));
        assert_eq!(pst.spec, spec);
        let in_part = records(&part);
        let mut fetch = |id: B256| in_part.get(&id).cloned().context("no record");
        let base = Base::open(1, &mut fetch).unwrap();
        let (mut inside, mut outside) = (0, 0);
        for (k, a) in &accounts {
            if k[0] >> 4 == 1 {
                assert_eq!(base.account(root, k, &mut fetch).unwrap().as_ref(), Some(a));
                inside += 1;
            } else {
                assert!(base.account(root, k, &mut fetch).is_err());
                outside += 1;
            }
        }
        assert!(inside > 0 && outside > 0);
        std::fs::remove_dir_all(&part).unwrap();
        std::fs::remove_dir_all(&whole_dir).unwrap();
        std::fs::remove_dir_all(&out).unwrap();

        // A dump that rebuilds another root, under the state file's root: the bucket pass
        // completes, the check above it stops the build, and nothing past it is staged.
        let mut changed = accounts.clone();
        changed[100].1.balance += U256::from(1u8);
        let bad_dump = write_dump(&dir.join("bad.bin"), &changed, root);
        let bad_out = dir.join("bad");
        let err = build(&bad_dump, &bad_out, &spec).unwrap_err();
        assert!(format!("{err}").contains("rebuilds state root"), "{err}");
        for f in ["paths.bin", "crown.bin", "head.bin", "origin.bin"] {
            assert!(!bad_out.join(f).exists(), "{f}");
        }
        let st: BuildState =
            serde_json::from_slice(&std::fs::read(bad_out.join("build.json")).unwrap()).unwrap();
        assert!(!st.root_checked && !st.done && st.next_bucket == BUCKETS);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A part of a base with a split bucket on each side of the nibble: the part keeps the
    /// node records of its own split bucket only, and its accounts read back through them.
    #[test]
    fn a_part_keeps_its_split_buckets_node_records() {
        use alloy::primitives::{U256, keccak256};
        use ethswarm_verify::state1::account::EMPTY_CODE;
        let dir = tmp("part-split");
        // 300 accounts in bucket (1 << 19) + 5 (nibble 1) and 300 in bucket 7 (nibble 0).
        let mut accounts: Vec<(B256, Account)> = (0..600u64)
            .map(|i| {
                let mut k = keccak256(i.to_be_bytes());
                let b: u32 = if i < 300 { (1 << 19) + 5 } else { 7 };
                let top = (b << 9) | (u32::from_be_bytes(k[..4].try_into().unwrap()) & 0x1ff);
                k.0[..4].copy_from_slice(&top.to_be_bytes());
                (
                    k,
                    Account {
                        nonce: i,
                        balance: U256::from(i),
                        storage_root: EMPTY_ROOT,
                        code_hash: EMPTY_CODE,
                    },
                )
            })
            .collect();
        // And the dense trie a mainnet cut needs above the buckets: the first six nibbles
        // 0 or 1 in every combination, as in the test above.
        accounts.extend((0..64u64).map(|six| {
            let mut k = keccak256((1000 + six).to_be_bytes());
            let bits: u32 = (0..6).fold(0, |acc, n| {
                acc | ((((six as u32) >> (5 - n)) & 1) << (4 * (5 - n)))
            });
            k.0[0] = (bits >> 16) as u8;
            k.0[1] = (bits >> 8) as u8;
            k.0[2] = bits as u8;
            (
                k,
                Account {
                    nonce: six,
                    balance: U256::from(six),
                    storage_root: EMPTY_ROOT,
                    code_hash: EMPTY_CODE,
                },
            )
        }));
        accounts.sort_by_key(|(k, _)| *k);
        accounts.dedup_by_key(|(k, _)| *k);
        let mut hb = alloy_trie::HashBuilder::default();
        for (k, a) in &accounts {
            hb.add_leaf(alloy_trie::Nibbles::unpack(k), &a.full_rlp());
        }
        let root = hb.root();
        let spec = BaseSpec {
            chain: 1,
            block: 5,
            block_hash: B256::repeat_byte(5),
            state_root: root,
            mainnet_cut: true,
        };
        let dump = write_dump(&dir.join("dump.bin"), &accounts, root);
        let whole = dir.join("whole");
        let built = build(&dump, &whole, &spec).unwrap();
        assert_eq!(built.splits, 2, "both dense buckets split");
        let part = dir.join("part");
        let (pst, sel) = crate::state1::select::select(&whole, &part, 1).unwrap();
        assert_eq!(pst.splits, 1);
        assert!(sel.nodes > 0);
        assert!(
            sel.nodes < built.records - BUCKETS as u64,
            "the other split bucket's node records stay out"
        );
        let kinds = staged(&part.join("buckets.bin"))
            .unwrap()
            .map(|r| r.unwrap().1[4])
            .fold((0u64, 0u64), |(b, n), k| match k {
                ethswarm_verify::state1::records::KIND_BUCKET => (b + 1, n),
                ethswarm_verify::state1::records::KIND_NODE => (b, n + 1),
                k => panic!("kind {k} in the part's buckets.bin"),
            });
        assert_eq!(
            kinds,
            (1 << 19, sel.nodes),
            "the part's file holds what it counts"
        );
        assert_eq!(pst.records, kinds.0 + kinds.1);
        // A done part is taken as it is; another nibble into it, a part into its own base,
        // and a part into a directory whose upload began without one are refused.
        use crate::state1::select::select;
        assert_eq!(
            select(&whole, &part, 1).unwrap().1,
            sel,
            "a done part is taken"
        );
        let refused = |r: Result<_>, text: &str| {
            let err = r.map(|_: (BuildState, _)| ()).unwrap_err();
            assert!(format!("{err:#}").contains(text), "{err:#}");
        };
        refused(select(&whole, &part, 2), "holds the part of nibble 1");
        refused(select(&whole, &whole, 1), "another directory than its base");
        let begun = dir.join("begun");
        std::fs::create_dir_all(&begun).unwrap();
        std::fs::write(begun.join("upload.json"), b"{}").unwrap();
        refused(select(&whole, &begun, 1), "holds an upload but no part");
        let err = build(&dump, &part, &spec).unwrap_err();
        assert!(format!("{err}").contains("holds a part"), "{err}");
        let in_part = records(&part);
        let mut fetch = |id: B256| in_part.get(&id).cloned().context("no record");
        let base = Base::open(1, &mut fetch).unwrap();
        for (k, a) in &accounts {
            let got = base.account(root, k, &mut fetch);
            if k[0] >> 4 == 1 {
                assert_eq!(got.unwrap().as_ref(), Some(a));
            } else {
                assert!(got.is_err());
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A dump file of `accounts` (sorted) and its state, complete, of state root `root`.
    fn write_dump(path: &Path, accounts: &[(B256, Account)], root: B256) -> PathBuf {
        let mut f = BufWriter::new(File::create(path).unwrap());
        for (k, a) in accounts {
            let slim = a.slim_rlp();
            f.write_all(k.as_slice()).unwrap();
            f.write_all(&[slim.len() as u8]).unwrap();
            f.write_all(&slim).unwrap();
        }
        f.flush().unwrap();
        let st = DumpState {
            block: 5,
            root: Some(root),
            offset: std::fs::metadata(path).unwrap().len(),
            accounts: accounts.len() as u64,
            last_key: accounts.last().map(|(k, _)| *k),
            done: true,
        };
        std::fs::write(
            path.with_extension("bin.state.json"),
            serde_json::to_vec(&st).unwrap(),
        )
        .unwrap();
        path.to_path_buf()
    }

    /// Whether two files hold the same bytes, read in pieces.
    fn same_file(a: &Path, b: &Path) -> bool {
        let (mut a, mut b) = (
            BufReader::new(File::open(a).unwrap()),
            BufReader::new(File::open(b).unwrap()),
        );
        let (mut x, mut y) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
        loop {
            let n = a.read(&mut x).unwrap();
            if n == 0 {
                return b.read(&mut y).unwrap() == 0;
            }
            if b.read_exact(&mut y[..n]).is_err() || x[..n] != y[..n] {
                return false;
            }
        }
    }

    /// The staged records of `out` whose identifiers are in `ids`.
    fn records_in(out: &Path, ids: &std::collections::HashSet<B256>) -> HashMap<B256, Vec<u8>> {
        let mut all = HashMap::new();
        for f in [
            "buckets.bin",
            "paths.bin",
            "crown.bin",
            "head.bin",
            "origin.bin",
        ] {
            for r in staged(&out.join(f)).unwrap() {
                let (id, p) = r.unwrap();
                if ids.contains(&id) {
                    all.insert(id, p);
                }
            }
        }
        all
    }
}
