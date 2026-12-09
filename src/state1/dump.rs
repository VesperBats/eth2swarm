//! The account dump state1's base is built from (docs/state1.md, *Publishing*): geth's
//! `snapshot dump` of a stopped node, converted to a compact file of `key ‖ u8 length ‖ slim
//! account` in key order, resumable (owner's rule, 2026-12-05: a job that runs longer than
//! 8 hours must resume).
//!
//! geth writes one JSON object per line: first `{"root": …}`, then one account per line in
//! key-hash order, `{"balance": "<decimal>", "nonce": n, "root": "0x…", "codeHash": "0x…",
//! "key": "0x…"}` (checked against geth 1.17.11's output on a dev chain,
//! testdata/state1/geth-dev-dump.jsonl). `--start <key>` resumes at a key, inclusive.
//!
//! The command, as `run` spawns it (and as it made the fixture, on a stopped `geth --dev`
//! chain): `geth snapshot dump --nocode --nostorage --datadir <dir> [--start <key>] <block>`.
//! geth 1.17's `snapshot dump` has no `--incompletes`: it walks the flat snapshot by key hash
//! and never needs an address preimage (the flags checked in the help of geth 1.17.7, zbox's
//! mainnet node; the fixture made with geth 1.17.11).
//!
//! The state file is saved before geth starts, so a dump file without one is never this
//! tool's: it is refused rather than truncated.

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
    /// The state root of the block's header (`None` for a sample of Erigon's dump).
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

    /// A new dump of `block`, nothing written.
    pub(crate) fn new(block: u64) -> Self {
        Self {
            block,
            root: None,
            offset: 0,
            accounts: 0,
            last_key: None,
            done: false,
        }
    }

    /// Saves the state beside the dump file `out` (`<out>.state.json`).
    pub(crate) fn save_for(&self, out: &Path) -> Result<()> {
        self.save(out)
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
/// `expect_root`, when given, is checked against geth's first line before any account.
pub fn ingest(
    input: impl BufRead,
    out: &Path,
    state: &mut DumpState,
    expect_root: Option<B256>,
    every: Every,
) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(out)?;
    // Whatever came after the last checkpoint is redone; what came before must be there.
    let len = file.metadata()?.len();
    ensure!(
        len >= state.offset,
        "{} has {len} bytes, fewer than the {} its state records",
        out.display(),
        state.offset
    );
    file.set_len(state.offset)?;
    file.seek(SeekFrom::Start(state.offset))?;
    let mut w = BufWriter::new(file);
    let (mut since, mut at) = (0u64, Instant::now());
    let mut lines = input.lines();
    let first = lines.next().context("geth printed nothing")??;
    let root: RootLine =
        serde_json::from_str(&first).with_context(|| format!("dump's first line {first}"))?;
    check_root(expect_root, root.root)?;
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

fn check_root(want: Option<B256>, got: B256) -> Result<()> {
    if let Some(want) = want {
        ensure!(want == got, "geth dumped state root {got}, not {want}");
    }
    Ok(())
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
        // A state that never got past its first checkpoint holds nothing: a run with another
        // block (a typo corrected) starts over.
        Some(s) if s.offset == 0 && s.accounts == 0 && s.block != block => DumpState {
            block,
            root: None,
            offset: 0,
            accounts: 0,
            last_key: None,
            done: false,
        },
        Some(s) => {
            ensure!(
                s.block == block,
                "{} holds a dump of block {}, not {block}",
                out.display(),
                s.block
            );
            s
        }
        None => {
            // A dump file without its state would be truncated to nothing: refuse it.
            if std::fs::metadata(out).is_ok_and(|m| m.len() > 0) {
                bail!(
                    "{} exists without its state file {}: remove it to start a new dump",
                    out.display(),
                    DumpState::path(out).display()
                );
            }
            DumpState {
                block,
                root: None,
                offset: 0,
                accounts: 0,
                last_key: None,
                done: false,
            }
        }
    };
    if let Some(got) = state.root {
        check_root(expect_root, got)?;
    }
    if state.done {
        eprintln!(
            "dump of block {block} already complete: {} accounts",
            state.accounts
        );
        return Ok(state);
    }
    // Saved before geth starts: a stop before the first checkpoint leaves a state of offset
    // 0, which the next run resumes from.
    state.save(out)?;
    let mut cmd = Command::new(geth);
    cmd.args(["snapshot", "dump", "--nocode", "--nostorage", "--datadir"])
        .arg(datadir);
    match state.next_key() {
        Some(k) if k == B256::ZERO => {
            // The largest key was written: nothing is left to ask geth for.
            state.done = true;
            state.save(out)?;
            return Ok(state);
        }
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
        expect_root,
        Every::default(),
    );
    let status = child.wait()?;
    // An ingest error closes the pipe, and geth then dies of SIGPIPE: report the cause, with
    // geth's status beside it.
    if let Err(e) = result {
        return Err(if status.success() {
            e
        } else {
            e.context(format!("geth snapshot dump ended with {status}"))
        });
    }
    ensure!(status.success(), "geth snapshot dump failed: {status}");
    state.done = true;
    state.save(out)?;
    Ok(state)
}

/// Dumps the accounts of `block` on a dev chain (bee-factory's Anvil, which has no `geth
/// snapshot dump`) from `eth_getProof` for each of `addresses` (read from Anvil's
/// `anvil_dumpState`, which also lists accounts created after `block`: those come back empty
/// and are left out; an account deleted after `block` is missing from it, and the build then
/// fails its root check, so `block` is best the tip). Written through [`ingest`] as geth's dump would be, with the header's
/// state root as its root line, into a new dump file. Whether the addresses were all of the
/// trie is only known when the builder rebuilds the state root from them. Seconds on a dev
/// chain, so not resumable: a stopped one is removed and run again.
pub async fn from_rpc(
    provider: &impl alloy::providers::Provider,
    addresses: &[alloy::primitives::Address],
    block: u64,
    out: &Path,
) -> Result<DumpState> {
    use alloy::primitives::KECCAK256_EMPTY as KECCAK_EMPTY;
    use alloy::primitives::keccak256;
    use ethswarm_verify::state1::account::EMPTY_ROOT;
    let chain = provider
        .get_chain_id()
        .await
        .context("reading the chain ID")?;
    ensure!(
        crate::devnet::DEV_CHAINS.contains(&chain),
        "chain {chain} is not a dev chain ({:?}): dump mainnet with state1-dump-erigon",
        crate::devnet::DEV_CHAINS
    );
    ensure!(
        !out.exists() && !DumpState::path(out).exists(),
        "{} or its state file exists: remove both to dump again",
        out.display()
    );
    let header = crate::chain::fetch_verified_block(provider, block)
        .await?
        .header;
    let mut accounts = std::collections::BTreeMap::new();
    for &address in addresses {
        let p = provider
            .get_proof(address, vec![])
            .number(block)
            .await
            .with_context(|| format!("eth_getProof of {address} at block {block}"))?;
        let account = Account {
            nonce: p.nonce,
            balance: p.balance,
            storage_root: p.storage_hash,
            code_hash: p.code_hash,
        };
        // An empty account is not in the trie (EIP-161): one created after `block`, or never.
        // A node may answer one that does not exist with zero hashes instead of the empty ones.
        let empty = account.nonce == 0
            && account.balance.is_zero()
            && [KECCAK_EMPTY, B256::ZERO].contains(&account.code_hash)
            && [EMPTY_ROOT, B256::ZERO].contains(&account.storage_root);
        if !empty {
            accounts.insert(keccak256(address), account);
        }
    }
    let mut lines = format!("{{\"root\":\"{:#x}\"}}\n", header.state_root);
    for (key, a) in &accounts {
        lines.push_str(&format!(
            "{{\"balance\":\"{}\",\"nonce\":{},\"root\":\"{:#x}\",\"codeHash\":\"{:#x}\",\"key\":\"{key:#x}\"}}\n",
            a.balance, a.nonce, a.storage_root, a.code_hash
        ));
    }
    let mut state = DumpState {
        block,
        root: None,
        offset: 0,
        accounts: 0,
        last_key: None,
        done: false,
    };
    state.save(out)?;
    ingest(
        lines.as_bytes(),
        out,
        &mut state,
        Some(header.state_root),
        Every::default(),
    )?;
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

/// Opens a dump file for reading after checking that it is complete, as long as its state
/// says, and of state root `root`. Returns the file and the dump's state.
pub fn open_complete(path: &Path, root: B256) -> Result<(File, DumpState)> {
    let state =
        DumpState::load(path)?.with_context(|| format!("{} has no state file", path.display()))?;
    ensure!(state.done, "the dump {} is not complete", path.display());
    ensure!(
        state.root == Some(root),
        "the dump {} is of state root {:?}, not {root}",
        path.display(),
        state.root
    );
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    ensure!(
        f.metadata()?.len() == state.offset,
        "{} is not the length its state says",
        path.display()
    );
    Ok((f, state))
}

impl DumpReader<BufReader<File>> {
    /// Opens a complete dump of state root `root` (`open_complete`).
    pub fn open(path: &Path, root: B256) -> Result<Self> {
        Ok(Self::new(BufReader::with_capacity(
            1 << 20,
            open_complete(path, root)?.0,
        )))
    }
}

impl<R: Read> DumpReader<R> {
    /// The next account, with the bytes of the file it took.
    pub fn next_sized(&mut self) -> Option<Result<(B256, Account, u64)>> {
        let mut head = [0u8; 33];
        match self.r.read_exact(&mut head[..1]) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return None,
            Err(e) => return Some(Err(e.into())),
            Ok(()) => {}
        }
        let mut read = || -> Result<(B256, Account, u64)> {
            self.r.read_exact(&mut head[1..])?;
            let mut slim = vec![0u8; head[32] as usize];
            self.r.read_exact(&mut slim)?;
            let account = Account::from_slim(&slim)?;
            Ok((
                B256::from_slice(&head[..32]),
                account,
                33 + slim.len() as u64,
            ))
        };
        Some(read())
    }
}

impl<R: Read> Iterator for DumpReader<R> {
    type Item = Result<(B256, Account)>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_sized().map(|r| r.map(|(k, a, _)| (k, a)))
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
        ingest(geth_output(None).as_bytes(), &whole, &mut s, None, every).unwrap();
        assert_eq!(s.accounts, 26);
        // A run that stopped after its checkpoint at 8 accounts, with bytes written past it.
        let part = tmp("part");
        let mut p = fresh();
        let eight: String = geth_output(None)
            .lines()
            .take(9)
            .map(|l| format!("{l}\n"))
            .collect();
        ingest(eight.as_bytes(), &part, &mut p, None, every).unwrap();
        let mut f = OpenOptions::new().append(true).open(&part).unwrap();
        f.write_all(&[0xff; 50]).unwrap();
        // The resume reloads the saved state, truncates, and asks geth from the next key.
        let mut p = DumpState::load(&part).unwrap().unwrap();
        assert_eq!(p.accounts, 8);
        ingest(
            geth_output(p.next_key()).as_bytes(),
            &part,
            &mut p,
            None,
            every,
        )
        .unwrap();
        assert_eq!(p, s);
        assert_eq!(
            std::fs::read(&part).unwrap(),
            std::fs::read(&whole).unwrap()
        );
        p.done = true;
        p.save(&part).unwrap();
        let back: Vec<_> = DumpReader::open(&part, s.root.unwrap())
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(back.len(), 26);
        assert!(back.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(DumpReader::open(&part, B256::repeat_byte(1)).is_err());
        // A dump file shorter than its state records is refused, not padded.
        std::fs::write(&part, [0u8; 10]).unwrap();
        let mut p = DumpState::load(&part).unwrap().unwrap();
        p.done = false;
        assert!(
            ingest(
                geth_output(p.next_key()).as_bytes(),
                &part,
                &mut p,
                None,
                every
            )
            .is_err()
        );
        assert_eq!(std::fs::metadata(&part).unwrap().len(), 10);
    }

    #[test]
    fn a_wrong_expected_root_fails_before_any_account() {
        let out = tmp("expect");
        let mut s = fresh();
        let wrong = Some(B256::repeat_byte(2));
        assert!(
            ingest(
                geth_output(None).as_bytes(),
                &out,
                &mut s,
                wrong,
                Every::default()
            )
            .is_err()
        );
        assert_eq!(s.accounts, 0);
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 0);
    }

    #[test]
    fn the_dump_refuses_a_changed_root_and_keys_out_of_order() {
        let out = tmp("refuse");
        let mut s = fresh();
        s.root = Some(B256::repeat_byte(1));
        assert!(
            ingest(
                geth_output(None).as_bytes(),
                &out,
                &mut s,
                None,
                Every::default()
            )
            .is_err()
        );
        let mut lines: Vec<&str> = DEV.lines().collect();
        lines.swap(2, 3);
        let mut s = fresh();
        assert!(
            ingest(
                lines.join("\n").as_bytes(),
                &out,
                &mut s,
                None,
                Every::default()
            )
            .is_err()
        );
    }
}
