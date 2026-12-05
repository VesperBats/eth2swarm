//! The account dump state1's base is built from (docs/state1.md, *Publishing*): geth's
//! `snapshot dump` of a stopped node, converted to a compact file of `key ‖ u8 length ‖ slim
//! account` in key order, resumable (owner's rule, 2026-12-05: a job that runs longer than
//! 8 hours must resume).
//!
//! geth writes one JSON object per line: first `{"root": …}`, then one account per line in
//! key-hash order, `{"balance": "<decimal>", "nonce": n, "root": "0x…", "codeHash": "0x…",
//! "key": "0x…"}` (checked against geth 1.17.11's output on a dev chain,
//! testdata/state1/geth-dev-dump.jsonl). `--start <key>` resumes at a key, inclusive.

use crate::addr::io::write_atomic;
use alloy::primitives::{B256, U256};
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::Account;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where a dump stands, saved beside it after every checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DumpState {
    pub block: u64,
    /// The state root geth reported for the block.
    pub root: Option<B256>,
    /// Bytes of the dump file that are complete.
    pub offset: u64,
    pub accounts: u64,
    pub last_key: Option<B256>,
    pub done: bool,
}

impl DumpState {
    fn path(out: &Path) -> PathBuf {
        let mut p = out.as_os_str().to_owned();
        p.push(".state.json");
        PathBuf::from(p)
    }

    pub fn load(out: &Path) -> Result<Option<Self>> {
        let p = Self::path(out);
        if !p.exists() {
            return Ok(None);
        }
        let s = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
        Ok(Some(serde_json::from_slice(&s)?))
    }

    fn save(&self, out: &Path) -> Result<()> {
        write_atomic(&Self::path(out), &serde_json::to_vec_pretty(self)?)
    }

    /// The key to resume at: the one after the last key written.
    fn next_key(&self) -> Option<B256> {
        self.last_key
            .map(|k| B256::from(U256::from_be_bytes(k.0).wrapping_add(U256::from(1u8))))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RootLine {
    root: B256,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountLine {
    balance: String,
    nonce: u64,
    root: B256,
    code_hash: B256,
    key: B256,
}

/// Parses one account line of geth's dump.
fn parse_account(line: &str) -> Result<(B256, Account)> {
    let a: AccountLine = serde_json::from_str(line).with_context(|| format!("dump line {line}"))?;
    let balance =
        U256::from_str_radix(&a.balance, 10).with_context(|| format!("balance {}", a.balance))?;
    Ok((
        a.key,
        Account {
            nonce: a.nonce,
            balance,
            storage_root: a.root,
            code_hash: a.code_hash,
        },
    ))
}

/// How often the dump is made durable.
#[derive(Clone, Copy)]
pub struct Every {
    pub accounts: u64,
    pub time: Duration,
}

impl Default for Every {
    fn default() -> Self {
        Self {
            accounts: 1_000_000,
            time: Duration::from_secs(60),
        }
    }
}

/// Reads geth's dump output from `input` into the dump file at `out`, continuing `state`.
/// Returns when `input` ends, with every account written and checkpointed; a crash in
/// between loses at most what came after the last checkpoint, which a resume redoes.
pub fn ingest(input: impl BufRead, out: &Path, state: &mut DumpState, every: Every) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(out)?;
    // Whatever came after the last checkpoint is redone.
    file.set_len(state.offset)?;
    file.seek(SeekFrom::Start(state.offset))?;
    let mut w = BufWriter::new(file);
    let (mut since, mut at) = (0u64, Instant::now());
    let mut lines = input.lines();
    let first = lines.next().context("geth printed nothing")??;
    let root: RootLine =
        serde_json::from_str(&first).with_context(|| format!("dump's first line {first}"))?;
    match state.root {
        Some(r) => ensure!(
            r == root.root,
            "the dump's root changed from {r} to {}",
            root.root
        ),
        None => state.root = Some(root.root),
    }
    let mut offset = state.offset;
    for line in lines {
        let line = line?;
        let (key, account) = parse_account(&line)?;
        if let Some(last) = state.last_key {
            ensure!(key > last, "dump keys out of order: {key} after {last}");
        }
        let slim = account.slim_rlp();
        w.write_all(key.as_slice())?;
        w.write_all(&[u8::try_from(slim.len())?])?;
        w.write_all(&slim)?;
        offset += 33 + slim.len() as u64;
        state.last_key = Some(key);
        state.accounts += 1;
        since += 1;
        if since >= every.accounts || at.elapsed() >= every.time {
            checkpoint(&mut w, offset, state, out)?;
            (since, at) = (0, Instant::now());
        }
    }
    checkpoint(&mut w, offset, state, out)
}

fn checkpoint(
    w: &mut BufWriter<File>,
    offset: u64,
    state: &mut DumpState,
    out: &Path,
) -> Result<()> {
    w.flush()?;
    w.get_ref().sync_all()?;
    state.offset = offset;
    state.save(out)
}

/// Dumps the accounts of `block` from the stopped geth at `datadir` into `out`, resuming a
/// dump of the same block that stopped.
pub fn run(
    geth: &Path,
    datadir: &Path,
    block: u64,
    out: &Path,
    expect_root: Option<B256>,
) -> Result<DumpState> {
    let mut state = match DumpState::load(out)? {
        Some(s) => {
            ensure!(
                s.block == block,
                "{} holds a dump of block {}, not {block}",
                out.display(),
                s.block
            );
            s
        }
        None => DumpState {
            block,
            root: None,
            offset: 0,
            accounts: 0,
            last_key: None,
            done: false,
        },
    };
    if state.done {
        eprintln!(
            "dump of block {block} already complete: {} accounts",
            state.accounts
        );
        return Ok(state);
    }
    let mut cmd = Command::new(geth);
    cmd.args(["snapshot", "dump", "--nocode", "--nostorage", "--datadir"])
        .arg(datadir);
    match state.next_key() {
        Some(k) if k == B256::ZERO => bail!("the last key written was the largest key"),
        Some(k) => {
            eprintln!(
                "resuming the dump of block {block} at {k} after {} accounts",
                state.accounts
            );
            cmd.arg("--start").arg(format!("{k:#x}"));
        }
        None => {}
    }
    cmd.arg(block.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting {}", geth.display()))?;
    let stdout = child.stdout.take().context("geth's output")?;
    let result = ingest(
        BufReader::with_capacity(1 << 20, stdout),
        out,
        &mut state,
        Every::default(),
    );
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "geth snapshot dump failed: {status}");
    if let (Some(want), Some(got)) = (expect_root, state.root) {
        ensure!(want == got, "geth dumped state root {got}, not {want}");
    }
    state.done = true;
    state.save(out)?;
    Ok(state)
}

/// Reads a dump file back: each account in key order.
pub struct DumpReader<R> {
    r: R,
}

impl<R: Read> DumpReader<R> {
    /// Reads the accounts of a dump file positioned at an account's start.
    pub fn new(r: R) -> Self {
        Self { r }
    }
}

impl DumpReader<BufReader<File>> {
    pub fn open(path: &Path) -> Result<Self> {
        let state = DumpState::load(path)?
            .with_context(|| format!("{} has no state file", path.display()))?;
        ensure!(state.done, "the dump {} is not complete", path.display());
        let f = File::open(path)?;
        ensure!(
            f.metadata()?.len() == state.offset,
            "{} is not the length its state says",
            path.display()
        );
        Ok(Self {
            r: BufReader::with_capacity(1 << 20, f),
        })
    }
}

impl<R: Read> Iterator for DumpReader<R> {
    type Item = Result<(B256, Account)>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut head = [0u8; 33];
        match self.r.read_exact(&mut head[..1]) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return None,
            Err(e) => return Some(Err(e.into())),
            Ok(()) => {}
        }
        let mut read = || -> Result<(B256, Account)> {
            self.r.read_exact(&mut head[1..])?;
            let mut slim = vec![0u8; head[32] as usize];
            self.r.read_exact(&mut slim)?;
            Ok((B256::from_slice(&head[..32]), Account::from_slim(&slim)?))
        };
        Some(read())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = include_str!("../../testdata/state1/geth-dev-dump.jsonl");

    /// What geth prints for `--start`: the root line, then the accounts from `start` on.
    fn geth_output(start: Option<B256>) -> String {
        let mut lines = DEV.lines();
        let mut out = format!("{}\n", lines.next().unwrap());
        for l in lines {
            if start.is_none_or(|s| parse_account(l).unwrap().0 >= s) {
                out += l;
                out += "\n";
            }
        }
        out
    }

    fn fresh() -> DumpState {
        DumpState {
            block: 9,
            root: None,
            offset: 0,
            accounts: 0,
            last_key: None,
            done: false,
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("state1-dump-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("dump.bin")
    }

    #[test]
    fn a_resumed_dump_is_the_uninterrupted_one() {
        let whole = tmp("whole");
        let mut s = fresh();
        let every = Every {
            accounts: 4,
            time: Duration::from_secs(3600),
        };
        ingest(geth_output(None).as_bytes(), &whole, &mut s, every).unwrap();
        assert_eq!(s.accounts, 26);
        // A run that stopped after its checkpoint at 8 accounts, with bytes written past it.
        let part = tmp("part");
        let mut p = fresh();
        let eight: String = geth_output(None)
            .lines()
            .take(9)
            .map(|l| format!("{l}\n"))
            .collect();
        ingest(eight.as_bytes(), &part, &mut p, every).unwrap();
        let mut f = OpenOptions::new().append(true).open(&part).unwrap();
        f.write_all(&[0xff; 50]).unwrap();
        // The resume reloads the saved state, truncates, and asks geth from the next key.
        let mut p = DumpState::load(&part).unwrap().unwrap();
        assert_eq!(p.accounts, 8);
        ingest(geth_output(p.next_key()).as_bytes(), &part, &mut p, every).unwrap();
        assert_eq!(p, s);
        assert_eq!(
            std::fs::read(&part).unwrap(),
            std::fs::read(&whole).unwrap()
        );
        p.done = true;
        p.save(&part).unwrap();
        let back: Vec<_> = DumpReader::open(&part)
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(back.len(), 26);
        assert!(back.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn the_dump_refuses_a_changed_root_and_keys_out_of_order() {
        let out = tmp("refuse");
        let mut s = fresh();
        s.root = Some(B256::repeat_byte(1));
        assert!(ingest(geth_output(None).as_bytes(), &out, &mut s, Every::default()).is_err());
        let mut lines: Vec<&str> = DEV.lines().collect();
        lines.swap(2, 3);
        let mut s = fresh();
        assert!(ingest(lines.join("\n").as_bytes(), &out, &mut s, Every::default()).is_err());
    }
}
