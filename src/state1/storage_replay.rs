//! Bringing the follower's storage tries ([`super::storage`]) to its base block (owner's
//! decision, 2026-12-10: base 26,573,507, storage replayed from Erigon's dump at
//! 26,476,544). Three jobs, each resumable from what the database records:
//!
//! - `load`: Erigon's `storage.bin` ([`super::erigon`]) into the database, contract by
//!   contract, its cursor committed with each group of contracts;
//! - `replay`: block by block from the database's block to a target, each block's storage
//!   changes from our own Erigon: its `prestateTracer` diff of every transaction, and the
//!   slots the system calls write (EIP-4788 and EIP-2935 at the block's start, EIP-7002 and
//!   EIP-7251 at its end), read at the block's end with `eth_getStorageAt`; each block
//!   committed with its number;
//! - `check`: every account's storage root against a dump of the target block (geth's, of
//!   its own state), so nothing the replay derived is trusted unchecked. It refuses a dump
//!   of another block than the database's. With `--wipe-absent` it also wipes the storage
//!   of at most 16 accounts the dump does not have (or has bare), when they are the only
//!   difference.
//!
//! A contract created and self-destructed in one transaction stays in Erigon's diff `post`;
//! each account a block gives its first nonce is therefore asked for its nonce at the
//! block's end, and one at 0 is gone ([`block_changes`]).
//!
//! Every read of the node is bounded: one block's trace, single slots, single nonces.

use super::storage::{BlockCommit, Changes, Contract, Layer, Store, View, depth_for, sub_of};
use alloy::primitives::{Address, B256, U256, address, keccak256};
use alloy::providers::{DynProvider, Provider};
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::EMPTY_ROOT;
use ethswarm_verify::state1::rlp;
use ethswarm_verify::state1::trie::nibbles;
use futures::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

const BEACON_ROOTS: Address = address!("0x000F3df6D732807Ef1319fB7B8bB8522d0Beac02");
const HISTORY: Address = address!("0x0000F90827F1C53a10cb7A02335B175320002935");
const WITHDRAWALS: Address = address!("0x00000961Ef480Eb55e80D19ad83579A64c007002");
const CONSOLIDATIONS: Address = address!("0x0000BBdDc7CE488642fb579F8B00f3a590007251");
/// The ring buffers' length (EIP-4788, EIP-2935).
const RING: u64 = 8191;
/// Blocks fetched ahead of the one applied.
const AHEAD: usize = 16;
/// Blocks whose reads are warmed ahead of the one applied.
const WARM: usize = 8;
/// Blocks between durable commits of the replay.
const DURABLE_EVERY: u64 = 64;
/// Threads that warm a block's reads.
const WARM_THREADS: usize = 16;
/// Slots written per load transaction.
const LOAD_GROUP: u64 = 4 << 20;

/// The trimmed form of a 32-byte value; `None` for zero.
fn trimmed(v: &B256) -> Option<Vec<u8>> {
    let z = v.iter().take_while(|b| **b == 0).count();
    (z < 32).then(|| v[z..].to_vec())
}

pub(crate) fn word(v: &Value) -> Result<B256> {
    let s = v.as_str().with_context(|| format!("not a hex word: {v}"))?;
    let u: U256 = s.parse().with_context(|| format!("not a hex word: {s}"))?;
    Ok(B256::from(u))
}

/// One contract's slots as the load reads them, grouped by the depth it caches at.
fn load_contract(
    r: &mut impl Read,
    key: B256,
    n: u64,
    id: u32,
    layer: &mut Layer,
    store: &Store,
) -> Result<()> {
    let depth = depth_for(n);
    // The deepest cached level, built bucket by bucket as the slots stream past.
    let mut level: BTreeMap<u32, super::storage::Sub> = BTreeMap::new();
    let mut bucket: Vec<([u8; 64], Vec<u8>)> = vec![];
    let mut bucket_p = None;
    let mut last: Option<B256> = None;
    let flush =
        |bucket: &mut Vec<([u8; 64], Vec<u8>)>, p: Option<u32>, level: &mut BTreeMap<_, _>| {
            if let Some(p) = p
                && let Some(s) = sub_of(bucket, depth as usize)
            {
                level.insert(p, s);
            }
            bucket.clear();
        };
    for _ in 0..n {
        let mut k = [0u8; 33];
        r.read_exact(&mut k)?;
        let mut v = vec![0u8; k[32] as usize];
        r.read_exact(&mut v)?;
        let slot = B256::from_slice(&k[..32]);
        ensure!(
            last < Some(slot),
            "storage.bin: slots of {key} not in order"
        );
        ensure!(
            !v.is_empty() && v[0] != 0,
            "storage.bin: a value not trimmed"
        );
        last = Some(slot);
        if depth > 0 {
            let p = super::storage::prefix_of(&slot, depth);
            if bucket_p != Some(p) {
                flush(&mut bucket, bucket_p, &mut level);
                bucket_p = Some(p);
            }
            bucket.push((nibbles(&slot), rlp::bytes(&v)));
        }
        layer.slots.insert((id, slot), Some(v));
        if layer.slots.len() as u64 >= LOAD_GROUP {
            // A part of a large contract; the cursor does not move.
            store.commit(&std::mem::take(layer), &[])?;
        }
    }
    flush(&mut bucket, bucket_p, &mut level);
    for d in (1..=depth).rev() {
        let mut up: BTreeMap<u32, [Option<super::storage::Sub>; 16]> = BTreeMap::new();
        for (p, s) in &level {
            layer.subs.insert((id, d, *p), Some(s.clone()));
            up.entry(p >> 4).or_default()[(p & 0xf) as usize] = Some(s.clone());
        }
        level = up
            .into_iter()
            .filter_map(|(p, ch)| super::storage::combine(ch).map(|s| (p, s)))
            .collect();
    }
    layer.contracts.insert(
        key,
        Some(Contract {
            id,
            count: n,
            depth,
        }),
    );
    Ok(())
}

/// Loads `storage.bin` (its first `len` bytes, as Erigon's state says) of block `block`.
/// Returns whether it is done; a step ends after `hours`.
pub fn load(
    store: &Store,
    storage_bin: &Path,
    len: u64,
    (block, block_hash): (u64, B256),
    hours: f64,
) -> Result<bool> {
    if store.meta("load_done")? == Some(1) {
        return Ok(true);
    }
    let mut offset = store.meta("load_offset")?.unwrap_or(0);
    let mut id = store.meta("next_id")?.unwrap_or(0) as u32;
    let mut f =
        File::open(storage_bin).with_context(|| format!("opening {}", storage_bin.display()))?;
    ensure!(
        f.metadata()?.len() >= len,
        "{} is shorter than its state says",
        storage_bin.display()
    );
    f.seek(SeekFrom::Start(offset))?;
    let mut r = BufReader::with_capacity(4 << 20, f.take(len - offset));
    let (start, mut report) = (Instant::now(), Instant::now());
    let mut layer = Layer::default();
    let mut contracts = 0u64;
    while offset < len {
        let mut head = [0u8; 40];
        r.read_exact(&mut head)?;
        let key = B256::from_slice(&head[..32]);
        let n = u64::from_be_bytes(head[32..].try_into().expect("8"));
        // A contract's slots are its own bytes: count them as they are read.
        let mut counted = CountingReader { r: &mut r, n: 0 };
        load_contract(&mut counted, key, n, id, &mut layer, store)?;
        offset += 40 + counted.n;
        id += 1;
        contracts += 1;
        if layer.slots.len() as u64 >= LOAD_GROUP / 4
            || offset == len
            || contracts.is_multiple_of(100_000)
        {
            let done = u64::from(offset == len);
            // The cursor and the next id move together, so a resume gives every contract
            // after the cursor the id it had.
            let mut meta = vec![
                ("load_offset", offset),
                ("next_id", id as u64),
                ("load_done", done),
            ];
            if done == 1 {
                meta.push(("block", block));
            }
            store.commit_with(
                &std::mem::take(&mut layer),
                &meta,
                (done == 1).then_some(block_hash),
            )?;
            if report.elapsed() >= Duration::from_secs(60) {
                eprintln!(
                    "storage load: {offset} of {len} bytes ({:.1}%), {id} contracts",
                    100.0 * offset as f64 / len as f64
                );
                report = Instant::now();
            }
            if done == 0 && start.elapsed().as_secs_f64() >= hours * 3600.0 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

struct CountingReader<'a, R> {
    r: &'a mut R,
    n: u64,
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.r.read(buf)?;
        self.n += n as u64;
        Ok(n)
    }
}

/// Checks that an account a diff has in `pre` and not in `post` can have been deleted:
/// since Cancun (EIP-6780) only an account left empty is (EIP-161), and a contract only
/// when it was created in the same transaction, so before it the account had no nonce, no
/// code and no slots. Anything else is refused, naming the address, rather than taken as a
/// deletion (a tracer that leaves a contract out of `post` for a SELFDESTRUCT that did not
/// remove it would otherwise wipe its storage unseen).
pub fn check_deleted(address: &str, pre: &Value) -> Result<()> {
    let nonce = nonce_of(&pre["nonce"])?;
    let code = has_code(pre)?;
    let slots = pre["storage"].as_object().is_some_and(|m| !m.is_empty());
    ensure!(
        nonce == 0 && !code && !slots,
        "{address} is in a trace's pre and not in its post, but it had a nonce, code or \
         slots before: not a deletion since Cancun (EIP-6780); refused"
    );
    Ok(())
}

/// A block's storage changes from its transactions' `prestateTracer` diffs, in order: an
/// account in a diff's `pre` and not in its `post` was deleted ([`check_deleted`]), one in
/// `post` with a nonce that had none before was created with nothing before ([`is_new`]); a
/// slot in `pre` and not in `post` became zero.
pub fn trace_changes(trace: &Value) -> Result<Changes> {
    let mut out = Changes::new();
    for tx in trace.as_array().context("a block trace is not a list")? {
        let r = &tx["result"];
        let (pre, post) = (
            r["pre"].as_object().context("a diff without pre")?,
            r["post"].as_object().context("a diff without post")?,
        );
        let mut addrs: Vec<&String> = pre.keys().chain(post.keys()).collect();
        addrs.sort();
        addrs.dedup();
        for a in addrs {
            let key = keccak256(
                a.parse::<Address>()
                    .with_context(|| format!("address {a}"))?,
            );
            let c = out.entry(key).or_default();
            let Some(after) = post.get(a) else {
                // Deleted: whatever it held is gone.
                check_deleted(a, &pre[a])?;
                c.wipe = true;
                c.slots.clear();
                continue;
            };
            if is_new(pre, a, after)? {
                // Created by this transaction, so it held nothing before it: not what an
                // earlier transaction of the block left for a contract that Erigon kept in
                // `post` although it self-destructed there (see [`block_changes`]). Its
                // slots are cleared, without a wipe: a database this code builds holds none
                // for it, and an account's first transaction (about 25 a block) adds no
                // change. (The one database the replay before PR 162 built is at its target
                // and repaired by the check's `--wipe-absent`; none is resumed.)
                c.slots.clear();
            }
            let before = pre.get(a).and_then(|p| p["storage"].as_object());
            let now = after["storage"].as_object();
            for (slot, v) in now.into_iter().flatten() {
                c.slots
                    .insert(keccak256(word(&json!(slot))?), trimmed(&word(v)?));
            }
            for slot in before.into_iter().flatten().map(|(s, _)| s) {
                if now.is_none_or(|n| !n.contains_key(slot)) {
                    c.slots.insert(keccak256(word(&json!(slot))?), None);
                }
            }
        }
    }
    out.retain(|_, c| c.wipe || !c.slots.is_empty());
    Ok(out)
}

/// A nonce as a diff gives it: none (0), a number, or a hex string (`"0x"`: 0).
pub(super) fn nonce_of(v: &Value) -> Result<u64> {
    Ok(match v {
        Value::Null => 0,
        Value::Number(n) => n.as_u64().context("a nonce")?,
        Value::String(s) => match s.trim_start_matches("0x") {
            "" => 0,
            h => u64::from_str_radix(h, 16).with_context(|| format!("a nonce: {s}"))?,
        },
        v => bail!("a nonce: {v}"),
    })
}

/// Whether a diff's account has code: a code hash (Erigon gives zero for none) or the code.
fn has_code(v: &Value) -> Result<bool> {
    Ok(match &v["codeHash"] {
        Value::Null => false,
        h => {
            let c = word(h)?;
            c != B256::ZERO && c != ethswarm_verify::state1::account::EMPTY_CODE
        }
    } || v["code"]
        .as_str()
        .is_some_and(|c| !c.is_empty() && c != "0x"))
}

/// Whether a transaction's diff shows `a` created: given a nonce in `post` and none before
/// (not in `pre`, or there with nonce 0 and no code: an address paid before). Such an
/// account held no storage before the transaction: storage needs code or a nonce (a
/// contract's own, or an EIP-7702 delegation's).
fn is_new(pre: &serde_json::Map<String, Value>, a: &str, after: &Value) -> Result<bool> {
    if nonce_of(&after["nonce"])? == 0 {
        return Ok(false);
    }
    Ok(match pre.get(a) {
        None => true,
        Some(before) => nonce_of(&before["nonce"])? == 0 && !has_code(before)?,
    })
}

/// The contracts a block's transactions created: an account that a diff's `post` gives a
/// nonce of at least 1 and that had none before (not in its `pre`, or there with nonce 0 and
/// no code: an address paid before its contract was deployed). Code is not required: a
/// constructor that self-destructs leaves none. This takes in every account's first
/// transaction too (about 25 a block on nuc's Erigon, 2026-12-14): each costs one nonce
/// read, made eight at a time, next to the block's trace of about 2 s.
pub fn created_contracts(trace: &Value) -> Result<Vec<Address>> {
    let mut out = vec![];
    for tx in trace.as_array().context("a block trace is not a list")? {
        let r = &tx["result"];
        let (pre, post) = (
            r["pre"].as_object().context("a diff without pre")?,
            r["post"].as_object().context("a diff without post")?,
        );
        for (a, after) in post {
            if is_new(pre, a, after)? {
                out.push(
                    a.parse::<Address>()
                        .with_context(|| format!("address {a}"))?,
                );
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Drops from `changes` the contracts in `vanished`: created in the block and gone at its
/// end, so they had no storage before it and have none after.
pub fn drop_vanished(changes: &mut Changes, vanished: &[Address]) {
    for a in vanished {
        changes.remove(&keccak256(a));
    }
}

/// The slots the system calls of block `number` (at `timestamp`) write.
pub fn system_slots(number: u64, timestamp: u64) -> Vec<(Address, B256)> {
    let w = |n: u64| B256::from(U256::from(n));
    let t = timestamp % RING;
    let mut v = vec![
        (BEACON_ROOTS, w(t)),
        (BEACON_ROOTS, w(t + RING)),
        (HISTORY, w((number - 1) % RING)),
    ];
    for a in [WITHDRAWALS, CONSOLIDATIONS] {
        v.extend((0..4).map(|i| (a, w(i))));
    }
    v
}

pub(crate) async fn call(p: &DynProvider, method: &'static str, params: Value) -> Result<Value> {
    let v = call_unless(p, method, params, |_, _| false).await?;
    v.map_err(|(code, message)| anyhow::anyhow!("{method}: {message} ({code})"))
}

/// [`call`], but an error of the node that `answers` takes for the answer is one: its code and
/// message inside.
pub(crate) async fn call_unless(
    p: &DynProvider,
    method: &'static str,
    params: Value,
    answers: fn(i64, &str) -> bool,
) -> Result<std::result::Result<Value, (i64, String)>> {
    let mut wait = Duration::from_secs(1);
    for attempt in 1..=5 {
        match tokio::time::timeout(
            // A backstop behind the client's own bound (`--rpc-timeout`).
            crate::chain::rpc_timeout().saturating_add(Duration::from_secs(30)),
            p.raw_request::<_, Value>(method.into(), &params),
        )
        .await
        {
            Ok(Ok(v)) => return Ok(Ok(v)),
            Ok(Err(ref e))
                if let Some(r) = e.as_error_resp()
                    && answers(r.code, &r.message) =>
            {
                return Ok(Err((r.code, r.message.to_string())));
            }
            // The cause chain: a timeout is the source of the transport error.
            Ok(Err(e)) if attempt < 5 => {
                tracing::warn!("{method} failed ({attempt}): {:#}", anyhow::Error::from(e))
            }
            Err(_) if attempt < 5 => tracing::warn!("{method} timed out ({attempt})"),
            Ok(Err(e)) => return Err(e).with_context(|| format!("{method} {params}")),
            Err(_) => bail!("{method} {params}: timed out"),
        }
        tokio::time::sleep(wait).await;
        wait *= 2;
    }
    unreachable!()
}

/// One block, read: its hash, its parent's, its storage changes, and, if asked for, the
/// codes it brought.
pub struct Fetched {
    pub number: u64,
    pub hash: B256,
    pub parent: B256,
    pub changes: Changes,
    pub codes: Vec<(B256, Vec<u8>)>,
}

/// What a replay does besides, around each block's commit.
pub trait Hook {
    /// Before the block's layer, over `below`, is committed.
    fn before(&mut self, below: &View, layer: &mut Layer, block: &Fetched) -> Result<()>;
    /// After it.
    fn after(&mut self, store: &Store, block: &Fetched) -> Result<()>;
}

/// Nothing besides.
struct Plain;

impl Hook for Plain {
    fn before(&mut self, _: &View, _: &mut Layer, _: &Fetched) -> Result<()> {
        Ok(())
    }
    fn after(&mut self, _: &Store, _: &Fetched) -> Result<()> {
        Ok(())
    }
}

async fn fetch(erigon: &DynProvider, number: u64, codes: bool) -> Result<Fetched> {
    let b = call(
        erigon,
        "eth_getBlockByNumber",
        json!([format!("{number:#x}"), false]),
    )
    .await?;
    let hash = word(&b["hash"])?;
    let parent = word(&b["parentHash"])?;
    let ts = u64::from_str_radix(
        b["timestamp"]
            .as_str()
            .context("no timestamp")?
            .trim_start_matches("0x"),
        16,
    )?;
    let (trace, changes, vanished) = block_changes(erigon, number, hash, ts).await?;
    let codes = if codes {
        super::rpc_source::new_codes(erigon, hash, &trace, &vanished).await?
    } else {
        vec![]
    };
    Ok(Fetched {
        number,
        hash,
        parent,
        changes,
        codes,
    })
}

/// Block `number` (`hash`, at `ts`): its trace, its storage changes from the trace and the
/// system calls, and the contracts it created that are gone at its end.
///
/// Erigon's diff keeps a contract created and self-destructed in the same transaction
/// (EIP-6780) in `post`, with its code, nonce 1 and the slots it wrote, where geth leaves it
/// out (blocks 26,524,765, 26,526,831, 26,526,836 and 26,526,840: four such contracts gave
/// the replay storage of accounts the target's state does not have). So every contract the
/// block created is asked for its nonce at the block's end: a contract starts at nonce 1
/// (EIP-161), so 0 means it is gone, and its storage is dropped.
pub async fn block_changes(
    erigon: &DynProvider,
    number: u64,
    hash: B256,
    ts: u64,
) -> Result<(Value, Changes, Vec<Address>)> {
    let t = call(
        erigon,
        "debug_traceBlockByHash",
        json!([hash, {"tracer": "prestateTracer",
                      "tracerConfig": {"diffMode": true, "disableCode": true}}]),
    )
    .await?;
    let mut changes = trace_changes(&t)?;
    let created = created_contracts(&t)?;
    let nonces: Vec<u64> = futures::stream::iter(created.iter().cloned())
        .map(|a| async move {
            let n = call(
                erigon,
                "eth_getTransactionCount",
                json!([a, {"blockHash": hash}]),
            )
            .await?;
            // A nonce of 0 drops the contract: an empty answer is refused, not read as 0.
            ensure!(
                n.as_str()
                    .is_some_and(|s| s.len() > 2 && s.starts_with("0x")),
                "a nonce: {n}"
            );
            nonce_of(&n)
        })
        .buffered(8)
        .try_collect()
        .await?;
    let vanished: Vec<Address> = created
        .into_iter()
        .zip(nonces)
        .filter(|(_, n)| *n == 0)
        .map(|(a, _)| a)
        .collect();
    drop_vanished(&mut changes, &vanished);
    let sys = system_slots(number, ts);
    let values: Vec<B256> = futures::stream::iter(sys.iter().cloned())
        .map(|(a, s)| async move {
            word(
                &call(
                    erigon,
                    "eth_getStorageAt",
                    json!([a, s, {"blockHash": hash}]),
                )
                .await?,
            )
        })
        .buffered(sys.len())
        .try_collect()
        .await?;
    for ((a, s), v) in sys.into_iter().zip(values) {
        // Read at the block's end: whatever the block's transactions wrote is in it too.
        changes
            .entry(keccak256(a))
            .or_default()
            .slots
            .insert(keccak256(s), trimmed(&v));
    }
    Ok((t, changes, vanished))
}

/// Reads what applying `changes` reads ([`super::storage::View::warm`]) on [`WARM_THREADS`]
/// threads of `s`: only to bring their pages into the caches before the block is applied.
/// Reads only, no hashing; the scope joins them with the apply of the block before, so a
/// warm that outlasts it delays that block (to be measured on the nuc's replay).
fn warm<'s, 'e: 's>(s: &'s std::thread::Scope<'s, 'e>, store: &'e Store, changes: &'e Changes) {
    let mut parts: Vec<Changes> = vec![Changes::new(); WARM_THREADS];
    for (i, (k, c)) in changes.iter().enumerate() {
        parts[i % WARM_THREADS].insert(*k, c.clone());
    }
    for part in parts.into_iter().filter(|p| !p.is_empty()) {
        s.spawn(move || {
            let _ = store.view(&[]).warm(&part);
        });
    }
}

/// A spawned fetch, aborted when dropped.
struct Abort<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Abort<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T> std::future::Future for Abort<T> {
    type Output = std::result::Result<T, tokio::task::JoinError>;
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        std::pin::Pin::new(&mut self.0).poll(cx)
    }
}

/// Replays blocks from the database's block + 1 to `to` from `erigon`. Returns whether it
/// reached `to`; a step ends after `hours`.
pub async fn replay(store: &Store, erigon: DynProvider, to: u64, hours: f64) -> Result<bool> {
    replay_with(store, erigon, to, hours, AHEAD, false, &mut Plain).await
}

/// [`replay`], with `ahead` blocks fetched at once, their codes too if `codes`, and `hook` called around each
/// block's commit. The hook may block: a thread of the caller's own drives this.
pub async fn replay_with(
    store: &Store,
    erigon: DynProvider,
    to: u64,
    hours: f64,
    ahead: usize,
    codes: bool,
    hook: &mut dyn Hook,
) -> Result<bool> {
    let from = store.block()?.context("the storage is not loaded")? + 1;
    if from > to {
        return Ok(true);
    }
    // The first block must be the child of the database's.
    let mut parent: Option<B256> = store.at()?.map(|(_, h)| h);
    let (start, mut report) = (Instant::now(), Instant::now());
    // Fetches run as tasks of their own, so they go on while a block is applied; each is
    // aborted when the replay returns.
    let mut blocks = futures::stream::iter(from..=to)
        .map(|n| {
            let e = erigon.clone();
            Abort(tokio::spawn(async move { fetch(&e, n, codes).await }))
        })
        .buffered(ahead.max(1));
    // A fetch that failed: the blocks before it are applied first.
    let mut failed: Option<anyhow::Error> = None;
    // Each block is warmed once, when it enters the queue, while the blocks before it are
    // applied: its reads are spread over many threads, where applying it reads one slot at
    // a time and waits on the disk for each.
    let mut queue: VecDeque<Fetched> = VecDeque::new();
    loop {
        let mut fresh = Vec::new();
        while failed.is_none() && queue.len() + fresh.len() <= WARM {
            match blocks.next().await {
                Some(f) => match f.context("a block fetch panicked").and_then(|f| f) {
                    Ok(f) => fresh.push(f),
                    Err(e) => failed = Some(e),
                },
                None => break,
            }
        }
        if queue.is_empty() && fresh.is_empty() {
            if let Some(e) = failed {
                return Err(e);
            }
            break;
        }
        let new = fresh.len();
        let f = match queue.pop_front() {
            Some(f) => {
                queue.extend(fresh);
                f
            }
            None => {
                let mut fresh = fresh.into_iter();
                let f = fresh.next().context("no block")?;
                queue.extend(fresh);
                f
            }
        };
        let warming: Vec<&Changes> = queue.iter().rev().take(new).map(|b| &b.changes).collect();
        let mut layer = std::thread::scope(|s| {
            for changes in warming {
                warm(s, store, changes);
            }
            store.view(&[]).apply(&f.changes)
        })?;
        if let Some(p) = parent {
            ensure!(
                f.parent == p,
                "block {} is not the child of the one before",
                f.number
            );
        }
        // Durable every DURABLE_EVERY blocks and at the step's end: the fsync of a 180 GB
        // database every block was most of a block's time on the nuc.
        let stop = f.number < to && start.elapsed().as_secs_f64() >= hours * 3600.0;
        let durable = f.number == to || stop || f.number.is_multiple_of(DURABLE_EVERY);
        let how = if durable {
            BlockCommit::Durable
        } else {
            BlockCommit::Deferred
        };
        hook.before(&store.view(&[]), &mut layer, &f)?;
        store.commit_block_as(&layer, f.number, f.hash, how)?;
        hook.after(store, &f)?;
        parent = Some(f.hash);
        if report.elapsed() >= Duration::from_secs(60) {
            eprintln!("storage replay: block {} of {to}", f.number);
            report = Instant::now();
        }
        if stop {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The most accounts `--wipe-absent` wipes: more points at a wrong dump or database, not
/// at a few contracts the replay kept by mistake.
pub const WIPE_ABSENT_MAX: usize = 16;

/// Compares every account's storage root with `dump` (of the database's block). Returns
/// the number of accounts with storage, or the first mismatches.
///
/// With `wipe_absent`, accounts that have storage here and none in the dump (not in it at
/// all, or in it bare: no nonce, no code, the empty root) are not mismatches but wiped, in one commit at the
/// database's block, when they are the only difference and at most [`WIPE_ABSENT_MAX`]: the
/// dump's state gives them no storage (the repair of the contracts the replay kept before
/// [`block_changes`] dropped those gone by their block's end).
pub fn check(store: &Store, dump: &Path, root: B256, wipe_absent: bool) -> Result<u64> {
    let (number, hash) = store.at()?.context("the storage has no block")?;
    let (file, state) = super::dump::open_complete(dump, root)?;
    ensure!(
        state.block == number,
        "the dump {} is of block {}, the storage of block {number}",
        dump.display(),
        state.block
    );
    let mut d = super::dump::DumpReader::new(BufReader::with_capacity(1 << 20, file));
    let mut ours: Vec<(B256, B256)> = vec![];
    let mut contracts = 0u64;
    let mut bad: Vec<String> = vec![];
    // Accounts to wipe, with what the dump has of them.
    let mut absent: Vec<(B256, &str)> = vec![];
    // Each account of the dump: its key, storage root, and whether it is bare (no nonce and
    // no code, as what is left of a contract gone by its block's end and paid since).
    let mut next_dump = || -> Result<Option<(B256, B256, bool)>> {
        Ok(d.next_sized().transpose()?.map(|(k, a, _)| {
            let bare = a.nonce == 0 && a.code_hash == ethswarm_verify::state1::account::EMPTY_CODE;
            (k, a.storage_root, bare)
        }))
    };
    let mut cur = next_dump()?;
    let mut compare = |key: B256, root: B256, cur: &mut Option<(B256, B256, bool)>| -> Result<()> {
        // Accounts of the dump before `key` have no storage of ours.
        while let Some((k, r, _)) = *cur {
            if k >= key {
                break;
            }
            if r != EMPTY_ROOT && bad.len() < 20 {
                bad.push(format!("{k}: dump {r}, ours none"));
            }
            *cur = next_dump()?;
        }
        match *cur {
            Some((k, r, true))
                if k == key && r == EMPTY_ROOT && root != EMPTY_ROOT && wipe_absent =>
            {
                absent.push((key, "in the dump bare"));
                *cur = next_dump()?;
            }
            Some((k, r, _)) if k == key => {
                if r != root && bad.len() < 20 {
                    bad.push(format!("{k}: dump {r}, ours {root}"));
                }
                *cur = next_dump()?;
            }
            _ if root != EMPTY_ROOT && wipe_absent => absent.push((key, "not in the dump")),
            _ if root != EMPTY_ROOT && bad.len() < 20 => {
                bad.push(format!("{key}: not in the dump, ours {root}"))
            }
            _ => {}
        }
        // Refused at once, not after the whole pass.
        ensure!(
            absent.len() <= WIPE_ABSENT_MAX,
            "more than {WIPE_ABSENT_MAX} accounts have storage and none in the dump (the first: \
             {}): more than --wipe-absent wipes; refused",
            absent[0].0
        );
        Ok(())
    };
    store.for_each_root(|k, r| {
        ours.push((k, r));
        if ours.len() >= 1 << 16 {
            for (k, r) in ours.drain(..) {
                compare(k, r, &mut cur)?;
            }
        }
        contracts += 1;
        Ok(())
    })?;
    for (k, r) in ours.drain(..) {
        compare(k, r, &mut cur)?;
    }
    while let Some((k, r, _)) = cur {
        if r != EMPTY_ROOT && bad.len() < 20 {
            bad.push(format!("{k}: dump {r}, ours none"));
        }
        cur = next_dump()?;
    }
    ensure!(
        bad.is_empty(),
        "storage roots differ from the dump:\n{}{}",
        bad.join("\n"),
        absent
            .iter()
            .map(|(k, what)| format!("\n{k}: {what}, would be wiped"))
            .collect::<String>()
    );
    if !absent.is_empty() {
        let changes: Changes = absent
            .iter()
            .map(|(k, _)| {
                (
                    *k,
                    super::storage::ContractChange {
                        wipe: true,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let layer = store.view(&[]).apply(&changes)?;
        for (k, _) in &absent {
            ensure!(
                layer.roots.get(k) == Some(&EMPTY_ROOT),
                "{k}: still has storage after its wipe"
            );
        }
        store.commit_block(&layer, number, hash)?;
        for (k, what) in &absent {
            eprintln!("{k}: {what}, its storage wiped");
        }
        contracts -= absent.len() as u64;
    }
    Ok(contracts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trace_gives_slots_set_cleared_and_accounts_deleted() {
        let one = "0x0000000000000000000000000000000000000000000000000000000000000001";
        let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
        let a = "0x0668c9bf6a6936b9eb5a19f61c663070beff2f9b";
        let b = "0xc9f30372aaac51e655903de97d08a14df3cde889";
        let t = json!([
            {"txHash": "0x01", "result": {
                "pre": {a: {"storage": {one: one, zero: one}}, b: {"balance": "0x1"}},
                "post": {a: {"storage": {one: "0x0000000000000000000000000000000000000000000000000000000000000102"}}}}},
            {"txHash": "0x02", "result": {
                "pre": {},
                "post": {b: {"storage": {zero: one}}}}}
        ]);
        let c = trace_changes(&t).unwrap();
        let ka = keccak256(a.parse::<Address>().unwrap());
        let kb = keccak256(b.parse::<Address>().unwrap());
        let s = |x: &str| keccak256(word(&json!(x)).unwrap());
        assert!(!c[&ka].wipe);
        assert_eq!(c[&ka].slots[&s(one)], Some(vec![1, 2]));
        assert_eq!(c[&ka].slots[&s(zero)], None);
        // b was deleted by the first and given a slot by the second.
        assert!(c[&kb].wipe);
        assert_eq!(c[&kb].slots[&s(zero)], Some(vec![1]));
        // A contract left out of post is not taken as deleted.
        let code = "0x1111111111111111111111111111111111111111111111111111111111111111";
        for pre in [
            json!({"balance": "0x1", "codeHash": code}),
            json!({"balance": "0x1", "nonce": 3}),
            json!({"storage": {one: one}}),
        ] {
            let t = json!([{"txHash": "0x01", "result": {"pre": {a: pre}, "post": {}}}]);
            assert!(trace_changes(&t).is_err());
            assert!(super::super::rpc_source::trace_fields(&t).is_err());
        }
    }

    #[test]
    fn a_contract_created_and_gone_by_the_blocks_end_leaves_no_storage() {
        let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
        let slot = "0x0000000000000000000000000000000000000000000000000000000000000025";
        let code = "0xe61c8bfa9fe203356df44cebf4bef5906f9131d54aaeaf64251a083a5fbc7af7";
        // Block 26,524,765's transaction 21, as Erigon gives it: 0x1047… created and
        // self-destructed, still in post.
        let gone = "0x1047f735bd66a19689e78a710a2fa5de4cadf0ef";
        let kept = "0x3d2d6a2fb6c186f2fc45e496606719c1e1b729eb";
        let old = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
        // A constructor that wrote a slot and self-destructed: nonce 1, no code.
        let ctor = "0x00000000000000000000000000000000000000c1";
        // An address paid before its contract was deployed there.
        let funded = "0x00000000000000000000000000000000000000f1";
        // An account's first transaction: not a contract.
        let first = "0x00000000000000000000000000000000000000e1";
        let t = json!([{"txHash": "0x01", "result": {
        "pre": {
            old: {"balance": "0x1", "codeHash": code, "nonce": 1},
            funded: {"balance": "0x9"},
            first: {"balance": "0x9"}
        },
        "post": {
            gone: {"codeHash": code, "nonce": 1, "storage": {zero: slot}},
            kept: {"codeHash": code, "nonce": 1, "storage": {zero: slot}},
            ctor: {"nonce": 1, "codeHash": zero, "storage": {zero: slot}},
            funded: {"codeHash": code, "nonce": 1},
            first: {"balance": "0x1", "nonce": 1},
            old: {"balance": "0x2", "nonce": 2},
            "0x00000000000000000000000000000000000000aa": {"balance": "0x5"},
            "0x00000000000000000000000000000000000000bb": {"balance": "0x5", "codeHash": zero}
        }}}]);
        let created = created_contracts(&t).unwrap();
        let p = |a: &str| a.parse::<Address>().unwrap();
        let (gone, kept) = (p(gone), p(kept));
        // Accounts that had no nonce before and have one now, with code or without (and an
        // account's first transaction); not an existing contract, nor new accounts only paid.
        assert_eq!(created, vec![p(ctor), p(first), p(funded), gone, kept]);
        let mut c = trace_changes(&t).unwrap();
        // An account's first transaction adds no storage change.
        assert!(!c.contains_key(&keccak256(p(first))));
        assert!(c.contains_key(&keccak256(gone)));
        drop_vanished(&mut c, &[gone]);
        assert!(!c.contains_key(&keccak256(gone)));
        assert!(c.contains_key(&keccak256(kept)));
    }

    #[test]
    fn a_contract_created_again_in_the_block_keeps_nothing_of_the_first() {
        let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
        let one = "0x0000000000000000000000000000000000000000000000000000000000000001";
        let code = "0xe61c8bfa9fe203356df44cebf4bef5906f9131d54aaeaf64251a083a5fbc7af7";
        let x = "0x1047f735bd66a19689e78a710a2fa5de4cadf0ef";
        // Created and self-destructed by the first transaction (Erigon keeps it in post),
        // created again at the same address by the second (its constructor deploying one).
        let t = json!([
            {"txHash": "0x01", "result": {"pre": {},
                "post": {x: {"codeHash": code, "nonce": 1, "storage": {zero: one}}}}},
            {"txHash": "0x02", "result": {"pre": {},
                "post": {x: {"codeHash": code, "nonce": 2, "storage": {one: one}}}}}
        ]);
        // Paid in between: in the third transaction's pre, bare.
        let paid = json!([
            {"txHash": "0x01", "result": {"pre": {},
                "post": {x: {"codeHash": code, "nonce": 1, "storage": {zero: one}}}}},
            {"txHash": "0x02", "result": {"pre": {}, "post": {x: {"balance": "0x5"}}}},
            {"txHash": "0x03", "result": {"pre": {x: {"balance": "0x5"}},
                "post": {x: {"codeHash": code, "nonce": 1, "storage": {one: one}}}}}
        ]);
        let s = |v: &str| keccak256(word(&json!(v)).unwrap());
        for t in [t, paid] {
            let c = &trace_changes(&t).unwrap()[&keccak256(x.parse::<Address>().unwrap())];
            // Cleared, not wiped: the database holds nothing for it.
            assert!(!c.wipe);
            assert_eq!(c.slots.len(), 1);
            assert_eq!(c.slots[&s(one)], Some(vec![1]));
        }
    }

    #[tokio::test]
    async fn a_block_drops_the_contracts_it_created_that_are_gone_at_its_end() {
        let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
        let code = "0xe61c8bfa9fe203356df44cebf4bef5906f9131d54aaeaf64251a083a5fbc7af7";
        let gone = "0x1047f735bd66a19689e78a710a2fa5de4cadf0ef";
        let kept = "0x3d2d6a2fb6c186f2fc45e496606719c1e1b729eb";
        let trace = json!([{"txHash": "0x01", "result": {"pre": {}, "post": {
            gone: {"codeHash": code, "nonce": 1, "storage": {zero: code}},
            kept: {"codeHash": code, "nonce": 1, "storage": {zero: code}}}}}]);
        // The trace, each created contract's nonce at the block's end (in address order),
        // then the system calls' eleven slots.
        let mut responses = vec![trace, json!("0x0"), json!("0x1")];
        responses.extend(std::iter::repeat_n(json!(zero), 11));
        let erigon = crate::chain::mocked(&responses);
        let (_, changes, vanished) = block_changes(&erigon, 26_524_765, B256::ZERO, 1_700_000_000)
            .await
            .unwrap();
        let (gone, kept) = (
            gone.parse::<Address>().unwrap(),
            kept.parse::<Address>().unwrap(),
        );
        assert_eq!(vanished, vec![gone]);
        assert!(!changes.contains_key(&keccak256(gone)));
        assert!(changes.contains_key(&keccak256(kept)));
    }

    /// The four blocks whose contracts gave the replay storage of accounts that do not
    /// exist (2026-12-14), against a live Erigon archive.
    #[tokio::test]
    #[ignore = "needs a live Erigon archive (ETH2SWARM_ERIGON)"]
    async fn the_four_blocks_drop_their_vanished_contracts() {
        let url = std::env::var("ETH2SWARM_ERIGON").expect("ETH2SWARM_ERIGON");
        let erigon = alloy::providers::ProviderBuilder::new()
            .connect_http(url.parse().unwrap())
            .erased();
        for (n, a) in [
            (26_524_765u64, "0x1047f735bd66a19689e78a710a2fa5de4cadf0ef"),
            (26_526_831, "0x6cea505584f63f39fbfe79cedd7c30504d72d41c"),
            (26_526_836, "0xeb93341cfe84d01e0830fa4088683e417aca024c"),
            (26_526_840, "0xa31875600b68a2bfbd80a335b105ce1994146381"),
        ] {
            let b = call(
                &erigon,
                "eth_getBlockByNumber",
                json!([format!("{n:#x}"), false]),
            )
            .await
            .unwrap();
            let ts = u64::from_str_radix(
                b["timestamp"].as_str().unwrap().trim_start_matches("0x"),
                16,
            )
            .unwrap();
            let (_, changes, vanished) = block_changes(&erigon, n, word(&b["hash"]).unwrap(), ts)
                .await
                .unwrap();
            let a: Address = a.parse().unwrap();
            assert!(!changes.contains_key(&keccak256(a)), "block {n}: {a} kept");
            assert!(vanished.contains(&a), "block {n}: {a} not found gone");
        }
    }

    #[test]
    fn the_check_wipes_accounts_the_dump_does_not_have_only_when_asked() {
        use ethswarm_verify::state1::account::{Account, EMPTY_CODE};
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("e2s-wipeabsent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = B256::repeat_byte(9);
        // A dump of `block` of these accounts (sorted; the state root is not checked here).
        let write_dump = |name: &str, block: u64, accounts: &[(B256, B256, u64)]| {
            let path = dir.join(name);
            let mut f = std::fs::File::create(&path).unwrap();
            for (k, storage_root, nonce) in accounts {
                let slim = Account {
                    nonce: *nonce,
                    balance: U256::ZERO,
                    storage_root: *storage_root,
                    code_hash: EMPTY_CODE,
                }
                .slim_rlp();
                f.write_all(k.as_slice()).unwrap();
                f.write_all(&[slim.len() as u8]).unwrap();
                f.write_all(&slim).unwrap();
            }
            drop(f);
            let st = super::super::dump::DumpState {
                block,
                root: Some(root),
                offset: std::fs::metadata(&path).unwrap().len(),
                accounts: accounts.len() as u64,
                last_key: accounts.last().map(|(k, _, _)| *k),
                done: true,
            };
            std::fs::write(
                path.with_extension("bin.state.json"),
                serde_json::to_vec(&st).unwrap(),
            )
            .unwrap();
            path
        };
        let slot = |v: u8| super::super::storage::ContractChange {
            wipe: false,
            slots: [(keccak256([v]), Some(vec![v]))].into_iter().collect(),
        };
        let hash = B256::repeat_byte(7);
        // Stores of block 7 with `kept`, and with `gone`, which a dump lacks (0), has bare
        // (1), or has with a nonce and no storage (2: a live contract, never wiped).
        for i in 0..3u64 {
            let store = Store::open(&dir.join(format!("s{i}.redb")), 1 << 24).unwrap();
            let (kept, gone) = (keccak256([1u8]), keccak256([2u8]));
            let changes: Changes = [(kept, slot(5)), (gone, slot(6))].into_iter().collect();
            let layer = store.view(&[]).apply(&changes).unwrap();
            let kept_root = layer.roots[&kept];
            store.commit_block(&layer, 7, hash).unwrap();
            let mut accounts = vec![(kept, kept_root, 1)];
            if i > 0 {
                accounts.push((gone, EMPTY_ROOT, i - 1));
                accounts.sort();
            }
            let path = write_dump(&format!("d{i}.bin"), 7, &accounts);
            let e = check(&store, &path, root, false).unwrap_err().to_string();
            assert!(e.contains(&gone.to_string()), "{e}");
            // Of another block: refused before anything is read, let alone wiped.
            let other = write_dump(&format!("o{i}.bin"), 8, &accounts);
            let e = check(&store, &other, root, true).unwrap_err().to_string();
            assert!(e.contains("is of block 8"), "{e}");
            if i == 2 {
                assert!(check(&store, &path, root, true).is_err());
                continue;
            }
            assert_eq!(check(&store, &path, root, true).unwrap(), 1);
            // Wiped and committed at the same block: a plain check passes now.
            assert_eq!(store.at().unwrap(), Some((7, hash)));
            assert_eq!(check(&store, &path, root, false).unwrap(), 1);
        }
        // Beside another difference nothing is wiped, and the account is named.
        {
            let store = Store::open(&dir.join("s3.redb"), 1 << 24).unwrap();
            let (kept, gone) = (keccak256([1u8]), keccak256([2u8]));
            let changes: Changes = [(kept, slot(5)), (gone, slot(6))].into_iter().collect();
            store
                .commit_block(&store.view(&[]).apply(&changes).unwrap(), 7, hash)
                .unwrap();
            let path = write_dump("d3.bin", 7, &[(kept, B256::repeat_byte(1), 1)]);
            let e = check(&store, &path, root, true).unwrap_err().to_string();
            assert!(
                e.contains(&format!("{gone}: not in the dump, would be wiped")),
                "{e}"
            );
            let e = check(&store, &path, root, false).unwrap_err().to_string();
            assert!(e.contains(&format!("{gone}: not in the dump, ours")), "{e}");
        }
        // More than WIPE_ABSENT_MAX: refused, nothing wiped.
        {
            let store = Store::open(&dir.join("s4.redb"), 1 << 24).unwrap();
            let changes: Changes = (0..=WIPE_ABSENT_MAX as u8)
                .map(|i| (keccak256([100 + i]), slot(i + 1)))
                .collect();
            store
                .commit_block(&store.view(&[]).apply(&changes).unwrap(), 7, hash)
                .unwrap();
            let path = write_dump("d4.bin", 7, &[]);
            let e = check(&store, &path, root, true).unwrap_err().to_string();
            assert!(e.contains("more than 16"), "{e}");
            let e = check(&store, &path, root, false).unwrap_err().to_string();
            assert!(e.contains("not in the dump, ours"), "{e}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_system_slots_are_the_rings_and_the_queues_heads() {
        let s = system_slots(100, 8191 + 5);
        assert_eq!(s.len(), 11);
        assert_eq!(s[0], (BEACON_ROOTS, B256::from(U256::from(5))));
        assert_eq!(s[1], (BEACON_ROOTS, B256::from(U256::from(5 + 8191))));
        assert_eq!(s[2], (HISTORY, B256::from(U256::from(99))));
    }

    #[test]
    fn a_loaded_file_gives_the_roots_of_its_slots() {
        let dir = std::env::temp_dir().join(format!("e2s-sload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut file = vec![];
        let mut truth = BTreeMap::new();
        for (i, n) in [(1u8, 3u64), (2, 5000), (3, 1)] {
            let key = keccak256([i]);
            let mut slots: Vec<(B256, Vec<u8>)> = (0..n)
                .map(|j| {
                    (
                        keccak256((j + 1000 * i as u64).to_be_bytes()),
                        vec![1 + (j % 200) as u8, 7],
                    )
                })
                .collect();
            slots.sort();
            file.extend_from_slice(key.as_slice());
            file.extend_from_slice(&n.to_be_bytes());
            for (k, v) in &slots {
                file.extend_from_slice(k.as_slice());
                file.push(v.len() as u8);
                file.extend_from_slice(v);
            }
            let root = ethswarm_verify::state1::trie::streamed_root(
                slots.iter().map(|(k, v)| Ok((*k, rlp::bytes(v)))),
            )
            .unwrap();
            truth.insert(key, root);
        }
        let bin = dir.join("storage.bin");
        std::fs::write(&bin, &file).unwrap();
        let store = Store::open(&dir.join("s.redb"), 1 << 24).unwrap();
        let h = B256::repeat_byte(7);
        assert!(load(&store, &bin, file.len() as u64, (7, h), 1.0).unwrap());
        assert_eq!(store.at().unwrap(), Some((7, h)));
        let mut got = BTreeMap::new();
        store
            .for_each_root(|k, r| {
                got.insert(k, r);
                Ok(())
            })
            .unwrap();
        assert_eq!(got, truth);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
