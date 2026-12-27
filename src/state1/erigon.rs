//! The full state of a block (accounts, storage, code) from an Erigon archive node's RPC,
//! for state1's base, with no node stopped (owner's rule, 2026-12-09: no outage on a client
//! that feeds Swarm). Issue 52, part 4.
//!
//! Only bounded, paged requests: `debug_accountRange` with storage and code left out, at most
//! [`ACCOUNTS_PAGE`] accounts; `debug_storageRangeAt` at most [`SLOTS_PAGE`] slots; and
//! `eth_getCode` once per new code hash. (A single `debug_accountRange` with the storage of
//! XEN inline made the nuc's Erigon grow to 48 GB and be OOM-killed on 2026-12-09.)
//!
//! Erigon walks accounts by address and a contract's slots by their plain key, and with
//! the storage left out it reports every storage root as zero. So each account's storage
//! root is rebuilt here from its slots ([`streamed_root`]); the base's build then checks the
//! state root over all of them. Storage is read for every account with code, and every
//! account without code is asked for one slot: mainnet has accounts with storage and no
//! code (created before EIP-161, a constructor that returned no code, an EIP-7702
//! delegation cleared), 25 in a sample of 2.75 M on 2026-12-09.
//!
//! The work directory holds:
//! - `accounts.unsorted`: one fixed record per account, in address order
//!   (key ‖ nonce u64 ‖ balance u256 ‖ storage root ‖ code hash, all big-endian);
//! - `storage.bin`: per contract with slots, its key ‖ u64 slot count ‖ each slot's hashed
//!   key ‖ u8 length ‖ value (big-endian, no leading zeros), slots in key order, contracts in
//!   address order;
//! - `code.bin`: per new code hash, the hash ‖ u32 length ‖ code;
//! - `state.json`: the cursor, checkpointed after every page with every file's length.
//!
//! When every account is listed, `accounts.unsorted` is sorted by key into the dump file in
//! [`super::dump`]'s format, which `state1-build` reads. A stop resumes from the last
//! checkpoint (files cut back to it); a step ends after `--hours`, and the next run goes on.

use crate::addr::io::write_atomic;
use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::providers::Provider;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use ethswarm_verify::state1::trie::streamed_root;
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::dump::DumpState;

/// Accounts per `debug_accountRange` (Erigon's own cap is 8192).
pub const ACCOUNTS_PAGE: u64 = 8192;
/// Slots per `debug_storageRangeAt`.
pub const SLOTS_PAGE: u64 = 8192;
/// Contracts read at once.
const CONCURRENCY: usize = 4;
/// Requests in flight when every account without code is asked for one slot.
const PROBE_CONCURRENCY: usize = 32;
/// Slots of one contract held in memory before they are sorted on disk.
const SLOTS_IN_MEMORY: usize = 4 << 20;
/// Accounts sorted in memory per run when the dump file is made.
const ACCOUNTS_PER_RUN: usize = 4 << 20;
/// The way a page is read; a resume by a binary that reads it otherwise is refused.
const VERSION: u32 = 2;
/// The system contracts a block's start writes (EIP-4788 beacon roots, EIP-2935 block
/// hashes): before block + 1's first transaction they already hold its writes, so their
/// storage is read after `block`'s last transaction. (The ones a block's end writes,
/// EIP-7002 and EIP-7251, are read before block + 1's first, like every other.) Checked
/// against geth's `eth_getProof` on 2026-12-09.
pub const START_OF_BLOCK: [Address; 2] = [
    alloy::primitives::address!("0x000F3df6D732807Ef1319fB7B8bB8522d0Beac02"),
    alloy::primitives::address!("0x0000F90827F1C53a10cb7A02335B175320002935"),
];

/// One account of `accounts.unsorted`.
const ACCOUNT_LEN: usize = 32 + 8 + 32 + 32 + 32;
/// One slot in a sort run: hashed key ‖ u8 length ‖ value padded to 32 bytes.
const SLOT_LEN: usize = 32 + 1 + 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErigonState {
    /// [`VERSION`]: 0 for a dump begun before accounts without code were asked for storage.
    #[serde(default)]
    pub version: u32,
    pub block: u64,
    /// The block's state root, from its verified header.
    pub state_root: B256,
    /// The hash of block + 1: the storage of `block` is the one before its first
    /// transaction, except for [`START_OF_BLOCK`]'s.
    pub next_hash: B256,
    /// The block's own hash and transaction count: the state after its last transaction,
    /// where [`START_OF_BLOCK`]'s storage is read.
    pub block_hash: B256,
    pub txs: u64,
    /// Where a test sample started (`ETH2SWARM_ERIGON_FROM`); its dump file names no state
    /// root, so `state1-build` refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_from: Option<Address>,
    /// The address to list from; `None` once every account is listed.
    pub next: Option<Address>,
    pub accounts: u64,
    pub contracts: u64,
    pub slots: u64,
    pub codes: u64,
    /// Accounts without code that have storage (among `contracts`).
    #[serde(default)]
    pub codeless_with_storage: u64,
    /// Bytes of each file that are complete.
    pub accounts_len: u64,
    pub storage_len: u64,
    pub code_len: u64,
    pub done: bool,
}

fn state_path(work: &Path) -> PathBuf {
    work.join("state.json")
}

impl ErigonState {
    fn save(&self, work: &Path) -> Result<()> {
        write_atomic(&state_path(work), &serde_json::to_vec_pretty(self)?)
    }
}

/// One account of a page, as Erigon lists it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    balance: String,
    nonce: u64,
    code_hash: B256,
    address: Address,
    key: B256,
}

/// A contract's storage, read: its root and its slots in key order (in memory, or in a
/// sorted file when there are many).
struct Storage {
    root: B256,
    slots: Slots,
}

enum Slots {
    Memory(Vec<(B256, Vec<u8>)>),
    File(PathBuf, u64),
}

/// A value of `debug_storageRangeAt` as the trie holds it: big-endian, no leading zeros.
fn trimmed(v: &B256) -> Vec<u8> {
    let z = v.iter().take_while(|b| **b == 0).count();
    v[z..].to_vec()
}

fn rlp_value(v: &[u8]) -> Vec<u8> {
    ethswarm_verify::state1::rlp::bytes(v)
}

async fn call(provider: &impl Provider, method: &'static str, params: Value) -> Result<Value> {
    let mut wait = Duration::from_secs(1);
    for attempt in 1..=6 {
        match provider
            .raw_request::<_, Value>(method.into(), &params)
            .await
        {
            Ok(v) => return Ok(v),
            Err(e) if attempt < 6 => {
                tracing::warn!(
                    "{method} failed (attempt {attempt}): {:#}; trying again",
                    anyhow::Error::from(e)
                );
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            Err(e) => return Err(e).with_context(|| format!("{method} {params}")),
        }
    }
    unreachable!()
}

/// The storage of `address` before transaction `tx` of the block `at`, its root rebuilt
/// from its slots.
async fn storage(
    provider: &impl Provider,
    (at, tx): (B256, u64),
    // Erigon's index: transaction `tx` not yet applied; `tx` = the count is after the last,
    // before the block's end. Checked on Erigon 3.8.1 only.
    address: Address,
    spill: &Path,
) -> Result<Storage> {
    let mut slots: Vec<(B256, [u8; 33])> = Vec::new();
    let mut runs: Vec<PathBuf> = Vec::new();
    let mut start = B256::ZERO;
    let mut pages = 0u64;
    loop {
        let r = call(
            provider,
            "debug_storageRangeAt",
            serde_json::json!([at, tx, address, start, SLOTS_PAGE]),
        )
        .await?;
        let map = r["storage"]
            .as_object()
            .with_context(|| format!("storage of {address}: no map in {r}"))?;
        ensure!(
            map.len() as u64 <= SLOTS_PAGE,
            "storage of {address}: {} slots for a page of {SLOTS_PAGE}",
            map.len()
        );
        for (hashed, e) in map {
            let hashed: B256 = hashed.parse().context("a hashed slot key")?;
            let key: B256 = e["key"].as_str().context("a slot's key")?.parse()?;
            ensure!(
                keccak256(key) == hashed,
                "storage of {address}: slot {key} listed under {hashed}"
            );
            let value: B256 = e["value"].as_str().context("a slot's value")?.parse()?;
            let t = trimmed(&value);
            if t.is_empty() {
                continue; // a zero slot is not in the trie
            }
            let mut padded = [0u8; 33];
            padded[0] = t.len() as u8;
            padded[33 - t.len()..].copy_from_slice(&t);
            slots.push((hashed, padded));
        }
        pages += 1;
        if pages.is_multiple_of(100) {
            eprintln!(
                "state1-dump-erigon: {address}: {} pages of slots so far",
                pages
            );
        }
        if slots.len() >= SLOTS_IN_MEMORY {
            runs.push(spill_run(spill, runs.len(), &mut slots)?);
        }
        match r["nextKey"].as_str() {
            None => break,
            Some(k) => {
                let k: B256 = k.parse().context("nextKey")?;
                ensure!(k > start, "storage of {address}: nextKey {k} after {start}");
                start = k;
            }
        }
    }
    let unpad = |p: &[u8; 33]| p[33 - p[0] as usize..].to_vec();
    if runs.is_empty() {
        slots.sort_unstable_by_key(|s| s.0);
        ensure!(
            slots.windows(2).all(|w| w[0].0 < w[1].0),
            "storage of {address}: a slot listed twice"
        );
        let slots: Vec<(B256, Vec<u8>)> = slots.iter().map(|(k, v)| (*k, unpad(v))).collect();
        let root = streamed_root(slots.iter().map(|(k, v)| Ok((*k, rlp_value(v)))))?;
        return Ok(Storage {
            root,
            slots: Slots::Memory(slots),
        });
    }
    if !slots.is_empty() {
        runs.push(spill_run(spill, runs.len(), &mut slots)?);
    }
    let merged = spill.with_extension("merged");
    let n = merge_runs(&runs, &merged, SLOT_LEN)?;
    for r in &runs {
        std::fs::remove_file(r)?;
    }
    let root = streamed_root(read_slots(&merged)?.map(|r| r.map(|(k, v)| (k, rlp_value(&v)))))?;
    Ok(Storage {
        root,
        slots: Slots::File(merged, n),
    })
}

/// Whether `address` has a slot before transaction `tx` of block `at`.
async fn has_storage(
    provider: &impl Provider,
    (at, tx): (B256, u64),
    address: Address,
) -> Result<bool> {
    let r = call(
        provider,
        "debug_storageRangeAt",
        serde_json::json!([at, tx, address, B256::ZERO, 1]),
    )
    .await?;
    let map = r["storage"]
        .as_object()
        .with_context(|| format!("storage of {address}: no map in {r}"))?;
    Ok(!map.is_empty())
}

fn spill_run(spill: &Path, i: usize, slots: &mut Vec<(B256, [u8; 33])>) -> Result<PathBuf> {
    slots.sort_unstable_by_key(|s| s.0);
    let path = spill.with_extension(format!("run{i}"));
    let mut w = BufWriter::new(File::create(&path)?);
    for (k, v) in slots.drain(..) {
        w.write_all(k.as_slice())?;
        w.write_all(&v)?;
    }
    w.into_inner()?.sync_all()?;
    Ok(path)
}

/// Merges files of fixed `len`-byte records, each sorted, into `out`: every record once in
/// byte order, a record twice refused. Returns the count.
fn merge_runs(runs: &[PathBuf], out: &Path, len: usize) -> Result<u64> {
    let mut readers: Vec<BufReader<File>> = runs
        .iter()
        .map(|p| Ok(BufReader::with_capacity(1 << 20, File::open(p)?)))
        .collect::<Result<_>>()?;
    let next = |r: &mut BufReader<File>| -> Result<Option<Vec<u8>>> {
        let mut b = vec![0u8; len];
        match r.read_exact(&mut b) {
            Ok(()) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e.into()),
        }
    };
    let mut heads: std::collections::BinaryHeap<std::cmp::Reverse<(Vec<u8>, usize)>> =
        Default::default();
    for (i, r) in readers.iter_mut().enumerate() {
        if let Some(b) = next(r)? {
            heads.push(std::cmp::Reverse((b, i)));
        }
    }
    let mut w = BufWriter::with_capacity(1 << 20, File::create(out)?);
    let mut last: Option<Vec<u8>> = None;
    let mut n = 0u64;
    while let Some(std::cmp::Reverse((b, i))) = heads.pop() {
        if let Some(l) = &last {
            ensure!(
                l[..32] != b[..32],
                "a key twice in the runs: {}",
                B256::from_slice(&b[..32])
            );
        }
        w.write_all(&b)?;
        n += 1;
        if let Some(nb) = next(&mut readers[i])? {
            heads.push(std::cmp::Reverse((nb, i)));
        }
        last = Some(b);
    }
    w.into_inner()?.sync_all()?;
    Ok(n)
}

fn read_slots(path: &Path) -> Result<impl Iterator<Item = Result<(B256, Vec<u8>)>>> {
    let mut r = BufReader::with_capacity(1 << 20, File::open(path)?);
    Ok(std::iter::from_fn(move || {
        let mut b = [0u8; SLOT_LEN];
        match r.read_exact(&mut b) {
            Ok(()) => {
                let l = b[32] as usize;
                Some(Ok((B256::from_slice(&b[..32]), b[SLOT_LEN - l..].to_vec())))
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => None,
            Err(e) => Some(Err(e.into())),
        }
    }))
}

/// The open files of a work directory, cut back to the state's checkpoint.
struct Files {
    accounts: BufWriter<File>,
    storage: BufWriter<File>,
    code: BufWriter<File>,
}

fn open_at(path: &Path, len: u64) -> Result<BufWriter<File>> {
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let have = f.metadata()?.len();
    ensure!(
        have >= len,
        "{} has {have} bytes, fewer than the {len} its state records",
        path.display()
    );
    f.set_len(len)?;
    f.seek(SeekFrom::Start(len))?;
    Ok(BufWriter::with_capacity(1 << 20, f))
}

/// The code hashes `code.bin` holds up to `len`.
fn code_hashes(path: &Path, len: u64) -> Result<HashSet<B256>> {
    let mut out = HashSet::new();
    if len == 0 {
        return Ok(out);
    }
    let mut r = BufReader::with_capacity(1 << 20, File::open(path)?).take(len);
    loop {
        let mut head = [0u8; 36];
        match r.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
        out.insert(B256::from_slice(&head[..32]));
        let n = u32::from_be_bytes(head[32..].try_into().unwrap()) as u64;
        std::io::copy(&mut (&mut r).take(n), &mut std::io::sink())?;
    }
    Ok(out)
}

/// Dumps the full state of `block` from the Erigon at `provider` into `work`, then the
/// account dump file `out`. Resumes a dump of the same block. Returns the state when the
/// step ends: `done`, or stopped after `hours` with the cursor saved.
pub async fn run(
    provider: &impl Provider,
    block: u64,
    work: &Path,
    out: &Path,
    hours: f64,
) -> Result<ErigonState> {
    ensure!(
        hours.is_finite() && hours > 0.0 && hours <= 8.0,
        "--hours {hours}: a step of more than 0 and at most 8 hours (.claude/agent/long-jobs.md)"
    );
    std::fs::create_dir_all(work)?;
    let _lock = super::upload::lock(work, "dump.lock", "another state1-dump-erigon")?;
    let mut state = match std::fs::read(state_path(work)) {
        Ok(s) => {
            let s: ErigonState = serde_json::from_slice(&s)?;
            ensure!(
                s.block == block,
                "{} holds a dump of block {}, not {block}",
                work.display(),
                s.block
            );
            ensure!(
                s.done || s.version == VERSION,
                "{} holds a dump read by version {} of this tool, not {VERSION}: start it again",
                work.display(),
                s.version
            );
            // The block the dump continues from is still the node's.
            if s.next.is_some() {
                let h = crate::chain::fetch_verified_block(provider, block).await?;
                ensure!(
                    h.hash == s.block_hash,
                    "block {block} is now {}, the dump began at {}",
                    h.hash,
                    s.block_hash
                );
            }
            s
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let header = crate::chain::fetch_verified_block(provider, block).await?;
            let next = crate::chain::fetch_verified_block(provider, block + 1).await?;
            let txs = header.body.transactions.len() as u64;
            // A test may start a new dump elsewhere than at the first address: a sample.
            let sample_from: Option<Address> = match std::env::var("ETH2SWARM_ERIGON_FROM") {
                Ok(a) => {
                    let a: Address = a.parse().context("ETH2SWARM_ERIGON_FROM")?;
                    (a != Address::ZERO).then(|| {
                        eprintln!("state1-dump-erigon: a sample from {a}, not a dump of the state");
                        a
                    })
                }
                Err(_) => None,
            };
            ensure!(
                next.header.parent_hash == header.hash,
                "block {} does not follow block {block}",
                block + 1
            );
            refuse_another(
                out,
                block,
                sample_from.is_none().then_some(header.header.state_root),
                false,
            )?;
            let s = ErigonState {
                version: VERSION,
                block,
                state_root: header.header.state_root,
                next_hash: next.hash,
                block_hash: header.hash,
                txs,
                sample_from,
                next: Some(sample_from.unwrap_or(Address::ZERO)),
                accounts: 0,
                contracts: 0,
                slots: 0,
                codes: 0,
                codeless_with_storage: 0,
                accounts_len: 0,
                storage_len: 0,
                code_len: 0,
                done: false,
            };
            s.save(work)?;
            s
        }
        Err(e) => return Err(e.into()),
    };
    let stop = Instant::now() + Duration::from_secs_f64(hours * 3600.0);
    if state.done {
        // Finished: the dump file is written again if it is missing or cut.
        let root = state.sample_from.is_none().then_some(state.state_root);
        let written = DumpState::load(out).ok().flatten().is_some_and(|d| {
            d.done
                && d.block == state.block
                && d.root == root
                && d.accounts == state.accounts
                && std::fs::metadata(out).is_ok_and(|m| m.len() == d.offset)
        });
        if written {
            return Ok(state);
        }
        ensure!(
            state.version == VERSION,
            "{} holds a dump read by version {} of this tool, and {} is missing or cut: start it again",
            work.display(),
            state.version,
            out.display()
        );
    }
    if state.next.is_some() {
        // A resume reads its page again from the start: what a stopped run spilled is waste.
        let spill = work.join("spill");
        if spill.exists() {
            std::fs::remove_dir_all(&spill)?;
        }
        list(provider, work, &mut state, stop).await?;
        if state.next.is_none() {
            // The sort is a step of its own.
            eprintln!("state1-dump-erigon: every account is listed; run again to sort them");
        }
        return Ok(state);
    }
    sort_accounts(work, out, &state)?;
    state.done = true;
    state.save(work)?;
    Ok(state)
}

/// Lists accounts page by page from the cursor until every account is listed or `stop`.
async fn list(
    provider: &impl Provider,
    work: &Path,
    state: &mut ErigonState,
    stop: Instant,
) -> Result<()> {
    let mut files = Files {
        accounts: open_at(&work.join("accounts.unsorted"), state.accounts_len)?,
        storage: open_at(&work.join("storage.bin"), state.storage_len)?,
        code: open_at(&work.join("code.bin"), state.code_len)?,
    };
    let mut seen = code_hashes(&work.join("code.bin"), state.code_len)?;
    let block = format!("{:#x}", state.block);
    let (next_hash, block_at) = ((state.next_hash, 0), (state.block_hash, state.txs));
    let spill_dir = work.join("spill");
    std::fs::create_dir_all(&spill_dir)?;
    let (mut since, mut at) = (0u64, Instant::now());
    while let Some(from) = state.next {
        if Instant::now() >= stop {
            eprintln!(
                "state1-dump-erigon: the step's time is up at {from} after {} accounts; run again to go on",
                state.accounts
            );
            return Ok(());
        }
        let r = call(
            provider,
            "debug_accountRange",
            serde_json::json!([block, from, ACCOUNTS_PAGE, true, true]),
        )
        .await?;
        let map = r["accounts"]
            .as_object()
            .with_context(|| format!("debug_accountRange from {from}: no accounts in {r}"))?;
        ensure!(
            map.len() as u64 <= ACCOUNTS_PAGE,
            "{} accounts in a page",
            map.len()
        );
        let mut page: Vec<Listed> = map
            .values()
            .map(|v| serde_json::from_value(v.clone()).context("an account of debug_accountRange"))
            .collect::<Result<_>>()?;
        page.sort_by_key(|a| a.address);
        if let Some(first) = page.first() {
            ensure!(
                first.address >= from,
                "a page from {from} starts at {}",
                first.address
            );
        }
        for a in &page {
            ensure!(
                keccak256(a.address) == a.key,
                "{}: key {} is not its hash",
                a.address,
                a.key
            );
        }
        // Mainnet has accounts with storage and no code (created before EIP-161, a
        // constructor that returned no code, an EIP-7702 delegation cleared): each account
        // without code is asked for one slot.
        let probes: Vec<bool> =
            futures::stream::iter(page.iter().filter(|a| a.code_hash == EMPTY_CODE))
                .map(|a| {
                    let at = next_hash;
                    async move { has_storage(provider, at, a.address).await }
                })
                .buffered(PROBE_CONCURRENCY)
                .try_collect()
                .await?;
        let mut probes = probes.into_iter();
        // Storage of the page's contracts, a few at a time, in address order.
        let mut contracts: Vec<(usize, Address)> = Vec::new();
        for (i, a) in page.iter().enumerate() {
            if a.code_hash != EMPTY_CODE || probes.next() == Some(true) {
                contracts.push((i, a.address));
            }
        }
        // Each contract's storage is written as it comes, in address order, so a page holds
        // at most CONCURRENCY contracts in memory.
        let mut read =
            futures::stream::iter(contracts)
                .map(|(i, addr)| {
                    let spill = spill_dir.join(format!("{addr}"));
                    let at = if START_OF_BLOCK.contains(&addr) {
                        block_at
                    } else {
                        next_hash
                    };
                    async move {
                        Ok::<_, anyhow::Error>((i, storage(provider, at, addr, &spill).await?))
                    }
                })
                .buffered(CONCURRENCY);
        let mut roots = vec![EMPTY_ROOT; page.len()];
        while let Some((i, s)) = read.try_next().await? {
            roots[i] = s.root;
            let n = match &s.slots {
                Slots::Memory(v) => v.len() as u64,
                Slots::File(_, n) => *n,
            };
            if n == 0 {
                continue;
            }
            files.storage.write_all(page[i].key.as_slice())?;
            files.storage.write_all(&n.to_be_bytes())?;
            state.storage_len += 40;
            let mut put = |k: &B256, v: &[u8]| -> Result<()> {
                files.storage.write_all(k.as_slice())?;
                files.storage.write_all(&[v.len() as u8])?;
                files.storage.write_all(v)?;
                state.storage_len += 33 + v.len() as u64;
                Ok(())
            };
            match s.slots {
                Slots::Memory(v) => {
                    for (k, val) in &v {
                        put(k, val)?;
                    }
                }
                Slots::File(path, _) => {
                    for r in read_slots(&path)? {
                        let (k, val) = r?;
                        put(&k, &val)?;
                    }
                    std::fs::remove_file(&path)?;
                }
            }
            state.contracts += 1;
            state.codeless_with_storage += u64::from(page[i].code_hash == EMPTY_CODE);
            state.slots += n;
        }
        for (a, root) in page.iter().zip(&roots) {
            let balance = U256::from_str_radix(&a.balance, 10)
                .with_context(|| format!("{}: balance {}", a.address, a.balance))?;
            files.accounts.write_all(a.key.as_slice())?;
            files.accounts.write_all(&a.nonce.to_be_bytes())?;
            files.accounts.write_all(&balance.to_be_bytes::<32>())?;
            files.accounts.write_all(root.as_slice())?;
            files.accounts.write_all(a.code_hash.as_slice())?;
            state.accounts_len += ACCOUNT_LEN as u64;
            state.accounts += 1;
            if a.code_hash != EMPTY_CODE && seen.insert(a.code_hash) {
                let code = call(
                    provider,
                    "eth_getCode",
                    serde_json::json!([a.address, block]),
                )
                .await?;
                let code: alloy::primitives::Bytes =
                    serde_json::from_value(code).context("eth_getCode")?;
                ensure!(
                    keccak256(&code) == a.code_hash,
                    "{}: its code does not hash to {}",
                    a.address,
                    a.code_hash
                );
                files.code.write_all(a.code_hash.as_slice())?;
                files
                    .code
                    .write_all(&u32::try_from(code.len())?.to_be_bytes())?;
                files.code.write_all(&code)?;
                state.code_len += 36 + code.len() as u64;
                state.codes += 1;
            }
        }
        state.next = match r["next"].as_str() {
            None | Some("") => None,
            Some(n) => Some(next_address(n)?),
        };
        if let Some(n) = state.next {
            ensure!(n > from, "the page from {from} names {n} next");
            if let Some(last) = page.last() {
                ensure!(
                    n > last.address,
                    "the next page starts at {n}, after {}",
                    last.address
                );
            }
        }
        // Checkpoint: the files, then the state that names their lengths.
        for f in [&mut files.accounts, &mut files.storage, &mut files.code] {
            f.flush()?;
            f.get_ref().sync_all()?;
        }
        state.save(work)?;
        since += page.len() as u64;
        if at.elapsed() >= Duration::from_secs(60) {
            eprintln!(
                "state1-dump-erigon: {} accounts ({:.0}/s), {} contracts, {} slots, {} codes, at {:?}",
                state.accounts,
                since as f64 / at.elapsed().as_secs_f64(),
                state.contracts,
                state.slots,
                state.codes,
                state.next
            );
            (since, at) = (0, Instant::now());
        }
    }
    Ok(())
}

/// The address `next` of `debug_accountRange` names: base64 of its 20 bytes, or hex.
/// Erigon's `next`: base64 of the 20 bytes (always 28 characters; from `0xd310…` to
/// `0xd31f…` it begins with `0x` too), or hex (`0x` and 40 digits).
pub(crate) fn next_address(n: &str) -> Result<Address> {
    let b = match n.strip_prefix("0x") {
        Some(h) if h.len() == 40 => alloy::hex::decode(h).with_context(|| format!("next {n}"))?,
        _ => base64_decode(n).with_context(|| format!("next {n}"))?,
    };
    ensure!(b.len() == 20, "next {n}: {} bytes", b.len());
    Ok(Address::from_slice(&b))
}

fn base64_decode(s: &str) -> Result<Vec<u8>> {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = A
            .iter()
            .position(|a| *a == c)
            .with_context(|| format!("base64 {s}"))? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

/// Refuses an `out` whose state names another dump (another block, or a sample where a
/// full dump is, or the other way round), a finished one unless `own` (this work
/// directory's sort writes it again), or cannot be read.
fn refuse_another(out: &Path, block: u64, root: Option<B256>, own: bool) -> Result<()> {
    let d = DumpState::load(out).with_context(|| {
        format!(
            "{}'s state cannot be read; remove it or give another --out",
            out.display()
        )
    })?;
    let Some(d) = d else {
        ensure!(
            !std::fs::metadata(out).is_ok_and(|m| m.len() > 0),
            "{} exists without its state file: remove it or give another --out",
            out.display()
        );
        return Ok(());
    };
    {
        ensure!(
            d.block == block && d.root == root && (own || !d.done),
            "{} holds another dump (block {}, root {:?}, done {}); give another --out",
            out.display(),
            d.block,
            d.root,
            d.done
        );
    }
    Ok(())
}

/// Sorts `accounts.unsorted` by key into the dump file `out` ([`super::dump`]'s format),
/// with its state of `state_root`. Started over if a run of it stopped.
fn sort_accounts(work: &Path, out: &Path, state: &ErigonState) -> Result<()> {
    if state.accounts == 0 {
        bail!("no account listed");
    }
    refuse_another(
        out,
        state.block,
        state.sample_from.is_none().then_some(state.state_root),
        true,
    )?;
    let unsorted = work.join("accounts.unsorted");
    let mut r = BufReader::with_capacity(1 << 20, File::open(&unsorted)?).take(state.accounts_len);
    let mut runs = Vec::new();
    loop {
        let mut chunk = Vec::with_capacity(ACCOUNTS_PER_RUN * ACCOUNT_LEN);
        (&mut r)
            .take((ACCOUNTS_PER_RUN * ACCOUNT_LEN) as u64)
            .read_to_end(&mut chunk)?;
        if chunk.is_empty() {
            break;
        }
        ensure!(
            chunk.len() % ACCOUNT_LEN == 0,
            "accounts.unsorted is cut inside an account"
        );
        let mut recs: Vec<&[u8]> = chunk.chunks(ACCOUNT_LEN).collect();
        recs.sort_unstable();
        let path = work.join(format!("accounts.run{}", runs.len()));
        let mut w = BufWriter::new(File::create(&path)?);
        for rec in recs {
            w.write_all(rec)?;
        }
        w.into_inner()?.sync_all()?;
        runs.push(path);
    }
    let sorted = work.join("accounts.sorted");
    let n = merge_runs(&runs, &sorted, ACCOUNT_LEN)?;
    for p in &runs {
        std::fs::remove_file(p)?;
    }
    ensure!(
        n == state.accounts,
        "{n} accounts sorted, {} listed",
        state.accounts
    );
    // The dump file and its state, as `state1-dump` writes them.
    let mut dump = DumpState::new(state.block);
    dump.root = state.sample_from.is_none().then_some(state.state_root);
    // Not finished until the last byte: a stop in between leaves a state that says so.
    dump.save_for(out)?;
    let mut w = BufWriter::with_capacity(1 << 20, File::create(out)?);
    let mut rd = BufReader::with_capacity(1 << 20, File::open(&sorted)?);
    let mut rec = [0u8; ACCOUNT_LEN];
    for _ in 0..n {
        rd.read_exact(&mut rec)?;
        let account = Account {
            nonce: u64::from_be_bytes(rec[32..40].try_into().unwrap()),
            balance: U256::from_be_slice(&rec[40..72]),
            storage_root: B256::from_slice(&rec[72..104]),
            code_hash: B256::from_slice(&rec[104..136]),
        };
        let slim = account.slim_rlp();
        w.write_all(&rec[..32])?;
        w.write_all(&[u8::try_from(slim.len())?])?;
        w.write_all(&slim)?;
        dump.offset += 33 + slim.len() as u64;
        dump.accounts += 1;
        dump.last_key = Some(B256::from_slice(&rec[..32]));
    }
    w.into_inner()?.sync_all()?;
    std::fs::remove_file(&sorted)?;
    dump.done = true;
    dump.save_for(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erigons_next_decodes() {
        // Erigon's `next` in a page from 0x00 (2026-12-09, mainnet).
        let a = next_address("AAAAAAAAAAD/////////////6dM=").unwrap();
        assert_eq!(
            a,
            "0x0000000000000000ffffffffffffffffffffe9d3"
                .parse::<Address>()
                .unwrap()
        );
        assert_eq!(
            next_address("0x00000000000000000000000000000000000000ff")
                .unwrap()
                .0[19],
            0xff
        );
        // Base64 that begins with `0x` (claude-review on PR 132).
        assert_eq!(
            next_address("0xAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap(),
            "0xd310000000000000000000000000000000000000"
                .parse::<Address>()
                .unwrap()
        );
        assert!(next_address("0x1234").is_err());
        // Every value of the first 12 bits, in base64.
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let b64 = |b: &[u8]| {
            let mut o = String::new();
            for c in b.chunks(3) {
                let n = (c[0] as u32) << 16
                    | (*c.get(1).unwrap_or(&0) as u32) << 8
                    | *c.get(2).unwrap_or(&0) as u32;
                for i in 0..=c.len() {
                    o.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
                }
                o.extend(std::iter::repeat_n('=', 3 - c.len()));
            }
            o
        };
        for p in 0u16..4096 {
            let mut a = [0x5au8; 20];
            a[0] = (p >> 4) as u8;
            a[1] = (p as u8) << 4 | 0x5;
            let n = b64(&a);
            assert_eq!(n.len(), 28);
            assert_eq!(next_address(&n).unwrap(), Address::from(a), "{n}");
        }
    }

    fn sort_case(name: &str) -> (PathBuf, PathBuf, ErigonState) {
        let dir = std::env::temp_dir().join(format!("e2s-erigon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Five accounts, out of key order.
        let mut recs = Vec::new();
        for k in [9u8, 3, 7, 1, 5] {
            let mut r = [0u8; ACCOUNT_LEN];
            r[0] = k;
            r[39] = k; // nonce
            r[71] = k * 10; // balance
            r[72..104].copy_from_slice(EMPTY_ROOT.as_slice());
            r[104..136].copy_from_slice(EMPTY_CODE.as_slice());
            recs.extend_from_slice(&r);
        }
        std::fs::write(dir.join("accounts.unsorted"), &recs).unwrap();
        let state = ErigonState {
            version: VERSION,
            block: 7,
            state_root: B256::repeat_byte(0xab),
            next_hash: B256::ZERO,
            block_hash: B256::ZERO,
            txs: 0,
            sample_from: None,
            next: None,
            accounts: 5,
            contracts: 0,
            slots: 0,
            codes: 0,
            codeless_with_storage: 0,
            accounts_len: recs.len() as u64,
            storage_len: 0,
            code_len: 0,
            done: false,
        };
        let out = dir.join("dump.bin");
        (dir, out, state)
    }

    #[test]
    fn the_sort_writes_the_dump_in_key_order_and_again_after_a_stop() {
        let (dir, out, state) = sort_case("sort");
        sort_accounts(&dir, &out, &state).unwrap();
        let mut r = super::super::dump::DumpReader::open(&out, state.state_root).unwrap();
        let mut keys = Vec::new();
        while let Some(a) = r.next_sized() {
            let (k, account, _) = a.unwrap();
            assert_eq!(account.nonce, k[0] as u64);
            assert_eq!(account.balance, U256::from(k[0] as u64 * 10));
            keys.push(k[0]);
        }
        assert_eq!(keys, [1, 3, 5, 7, 9]);
        let whole = std::fs::read(&out).unwrap();
        // A stop while the file is written: its state says not done, the file is cut.
        let mut d = DumpState::load(&out).unwrap().unwrap();
        d.done = false;
        d.save_for(&out).unwrap();
        std::fs::write(&out, &whole[..10]).unwrap();
        sort_accounts(&dir, &out, &state).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), whole);
        // A stop between the dump's state and the work state's `done`: sorted again.
        sort_accounts(&dir, &out, &state).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), whole);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn another_dump_in_out_is_refused() {
        let (dir, out, state) = sort_case("refuse");
        let root = Some(state.state_root);
        // Nothing there: a new dump and the sort go on.
        refuse_another(&out, 7, root, false).unwrap();
        // A file without its state.
        std::fs::write(&out, b"x").unwrap();
        assert!(refuse_another(&out, 7, root, true).is_err());
        std::fs::remove_file(&out).unwrap();
        sort_accounts(&dir, &out, &state).unwrap();
        // Another block; a sample against a full dump; a finished one for a new dump.
        assert!(refuse_another(&out, 8, root, true).is_err());
        assert!(refuse_another(&out, 7, None, true).is_err());
        assert!(refuse_another(&out, 7, root, false).is_err());
        refuse_another(&out, 7, root, true).unwrap();
        let mut sample = state.clone();
        sample.sample_from = Some(Address::repeat_byte(1));
        assert!(sort_accounts(&dir, &out, &sample).is_err());
        // An unreadable state.
        let sp = dir.join("dump.bin.state.json");
        assert!(sp.exists());
        std::fs::write(&sp, b"{").unwrap();
        assert!(refuse_another(&out, 7, root, true).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn runs_merge_in_order_and_a_key_twice_is_refused() {
        let dir = std::env::temp_dir().join(format!("e2s-erigon-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rec = |k: u8, v: u8| [vec![k; 32], vec![v; SLOT_LEN - 32]].concat();
        let write = |name: &str, recs: &[Vec<u8>]| {
            let p = dir.join(name);
            std::fs::write(&p, recs.concat()).unwrap();
            p
        };
        let a = write("a", &[rec(1, 0), rec(4, 0), rec(9, 0)]);
        let b = write("b", &[rec(2, 0), rec(3, 0)]);
        let out = dir.join("out");
        assert_eq!(merge_runs(&[a.clone(), b], &out, SLOT_LEN).unwrap(), 5);
        let got = std::fs::read(&out).unwrap();
        let keys: Vec<u8> = got.chunks(SLOT_LEN).map(|c| c[0]).collect();
        assert_eq!(keys, [1, 2, 3, 4, 9]);
        let c = write("c", &[rec(4, 1)]);
        assert!(merge_runs(&[a, c], &out, SLOT_LEN).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_value_is_trimmed_and_zero_is_none() {
        assert_eq!(trimmed(&B256::ZERO), Vec::<u8>::new());
        let mut v = B256::ZERO;
        v.0[31] = 7;
        v.0[30] = 1;
        assert_eq!(trimmed(&v), vec![1, 7]);
    }
}
