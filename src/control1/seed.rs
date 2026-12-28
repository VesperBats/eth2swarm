//! `control seed`: the first state (`docs/control-index.md`, "The first state"). It reads a
//! copy of state1's storage database for the contracts of the kinds that are found there,
//! then the chain's logs for their addresses, which that database has only as hashes, and for
//! the owners `OwnershipTransferred` names. Every phase keeps its place in the
//! state, so a stopped run goes on.

use std::path::Path;
use std::time::Instant;

use alloy::primitives::{Address, B256, address, keccak256};
use alloy::providers::{DynProvider, Provider};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tracing::info;

use super::chain::{Chain, Rpc, Transfers, transfer};
use super::detect::{Detector, MARKS};
use super::ownable;
use super::state::{Seed, State};
use crate::state1::erigon::next_address;
use crate::state1::storage::Store;
use crate::state1::storage_replay::call;

/// Contracts read between two saves of the scan's place.
const SCAN_SAVE: u64 = 200_000;
/// Accounts per page of the walk (Erigon's own cap).
const WALK_PAGE: u64 = 8192;

pub struct Options {
    /// `--accept-unresolved`.
    pub accept: u64,
    /// The first block whose logs a new pass reads.
    pub logs_from: u64,
    /// The most blocks one `eth_getLogs` asks for.
    pub logs_range: u64,
    /// Addresses to try.
    pub addresses: Vec<Address>,
    /// Walk all accounts for what the logs leave open.
    pub walk: bool,
    /// A pass later than the state's reads the logs, and walks, from the start again; any
    /// other goes on with the state's.
    pub pass: u32,
    /// When to stop, between two saves.
    pub until: Instant,
}

fn full(v: &[u8]) -> B256 {
    B256::left_padding_from(v)
}

/// Phase 1: every contract of a covered kind in the database, by account key.
pub async fn scan(db: &Store, state: &mut State, until: Instant) -> Result<()> {
    let Seed::Scan(mut from) = state.meta().seed else {
        return Ok(());
    };
    let (mut read, mut hits, begun) = (0u64, 0u64, Instant::now());
    let marks = MARKS.map(keccak256);
    let view = db.view(&[]);
    loop {
        let mut some = Vec::new();
        let (mut n, mut last) = (0u64, None);
        db.for_each_contract_at_slots(&from, &marks, |key, v| {
            n += 1;
            last = Some(key);
            let v = v.map(full);
            some.extend(
                Detector::ALL
                    .into_iter()
                    .filter(|d| d.marked(&v))
                    .map(|d| (key, d)),
            );
            Ok(n < SCAN_SAVE)
        })?;
        let mut found = Vec::new();
        for (key, d) in some {
            let c = view.contract_of(&key)?.context("a contract just read")?;
            let read = d
                .read(async |slot| {
                    Ok(view
                        .slot_of(&c, &keccak256(slot))?
                        .map_or(B256::ZERO, |v| full(&v)))
                })
                .await?;
            if let Some(r) = read {
                found.push((key, d.kind(), r));
            }
        }
        read += n;
        hits += found.len() as u64;
        let next = last.and_then(after);
        let seed = match next {
            Some(k) if n == SCAN_SAVE => Seed::Scan(k),
            _ => Seed::Resolve {
                logs_from: 0,
                walk: None,
            },
        };
        state.add_found(&found, seed.clone())?;
        info!(
            "control1 seed: {read} contracts read, {hits} of a covered kind ({:.0} s)",
            begun.elapsed().as_secs_f64()
        );
        match seed {
            Seed::Scan(_) if Instant::now() >= until => return Ok(()),
            Seed::Scan(k) => from = k,
            _ => return Ok(()),
        }
    }
}

/// The key after `k`, `None` after the last.
fn after(k: B256) -> Option<B256> {
    use alloy::primitives::U256;
    U256::from_be_bytes(k.0)
        .checked_add(U256::from(1))
        .map(B256::from)
}

/// The addresses a log of a proxy factory may name as its new proxy: `ProxyCreation(address)`
/// (up to 1.2.0) and `ProxyCreation(address,address)` have it in the data's first word, and
/// from 1.4.1 on in the first indexed topic. The caller keeps the ones that hash to a contract
/// found, so whoever emitted the log cannot mislead it.
fn proxies(log: &Value) -> Vec<Address> {
    let word = |s: &str| {
        let b = alloy::hex::decode(s).ok()?;
        (b.len() >= 32 && b[..12].iter().all(|x| *x == 0)).then(|| Address::from_slice(&b[12..32]))
    };
    [&log["data"], &log["topics"][1]]
        .into_iter()
        .filter_map(|v| v.as_str().and_then(word))
        .collect()
}

/// The first topics of the logs read: `ProxyCreation` in either form, `AdminChanged`, which a
/// proxy emits itself, and `OwnershipTransferred`.
fn topics() -> [B256; 4] {
    [
        keccak256("ProxyCreation(address)"),
        keccak256("ProxyCreation(address,address)"),
        admin_changed(),
        ownable::TRANSFERRED,
    ]
}

fn admin_changed() -> B256 {
    keccak256("AdminChanged(address,address)")
}

/// An old `OwnershipTransferred` of mainnet (asked of an archive node on 2026-12-26), a sample:
/// not known to be the first, and it says nothing about the blocks before it. A node that has dropped its oldest logs may
/// answer with an empty list, and nothing else would show that owners are missing.
const OLD_LOG: (u64, Address) = (
    3_600_927,
    address!("0x2ab66030ad84fb99b7bf376fafc05175c044f0a2"),
);

/// Whether a pass that began at block `since` and has the logs from `next` on to read needs
/// a node that has [`OLD_LOG`]: also when it goes on past it, perhaps with another node.
fn needs_old_logs(chain_id: u64, since: u64, next: u64, end: u64) -> bool {
    chain_id == 1 && next <= end && (since..=end).contains(&OLD_LOG.0)
}

async fn has_old_logs(rpc: &DynProvider) -> Result<()> {
    let (n, contract) = OLD_LOG;
    let filter = json!([{"fromBlock": format!("{n:#x}"), "toBlock": format!("{n:#x}"),
                         "topics": [ownable::TRANSFERRED]}]);
    let logs = call(rpc, "eth_getLogs", filter).await?;
    let has = logs.as_array().is_some_and(|l| {
        l.iter()
            .any(|l| matches!(transfer(l), Ok(Some((a, _))) if a == contract))
    });
    ensure!(
        has,
        "the node does not have block {n}'s logs: the owners need every log since the chain's \
         start (docs/control-index.md, \"The first state\")"
    );
    Ok(())
}

/// Phase 2: the logs up to the state's block: the owners they name, and the addresses of the
/// contracts found.
async fn resolve_logs(rpc: &DynProvider, state: &mut State, o: &Options) -> Result<()> {
    let (mut step, begun, mut all) = (o.logs_range.max(1), Instant::now(), 0);
    let mut last_info = Instant::now();
    while let Seed::Resolve { logs_from, walk } = state.meta().seed.clone() {
        let (from, end) = (logs_from, state.meta().block);
        if from > end || Instant::now() >= o.until {
            break;
        }
        let to = (from + step - 1).min(end);
        let filter = json!([{"fromBlock": format!("{from:#x}"), "toBlock": format!("{to:#x}"),
                             "topics": [topics()]}]);
        // A node that finds a range too large says so with an error: a smaller one then, and
        // one block's logs with the usual retries.
        let logs: Value = if to == from {
            call(rpc, "eth_getLogs", filter).await?
        } else {
            match rpc
                .raw_request::<_, Value>("eth_getLogs".into(), &filter)
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("logs of blocks {from}..={to}: {e:#}; asking for half");
                    step = (to - from).div_ceil(2);
                    continue;
                }
            }
        };
        let (mut candidates, mut owners) = (Vec::new(), Transfers::new());
        for log in logs
            .as_array()
            .with_context(|| format!("logs of blocks {from}..={to}: {logs}"))?
        {
            // In the chain's order: the last one of a contract counts.
            if let Some((contract, owner)) = transfer(log)? {
                owners.insert(contract, owner);
            }
            // The new proxy a factory's log names, and whoever emitted the log: a proxy emits
            // `AdminChanged` itself, and the owner's event of the code behind it.
            candidates.extend(proxies(log));
            let by = log["address"].as_str();
            candidates.extend(by.and_then(|a| a.parse::<Address>().ok()));
        }
        all += state.resolve(
            &candidates,
            &owners,
            Seed::Resolve {
                logs_from: to + 1,
                walk,
            },
        )?;
        step = (step * 2).min(o.logs_range.max(1));
        if last_info.elapsed().as_secs() >= 60 {
            last_info = Instant::now();
            info!(
                "control1 seed: logs to block {to} of {end}, {all} addresses found ({:.0} s)",
                begun.elapsed().as_secs_f64()
            );
        }
    }
    Ok(())
}

/// Phase 3, when asked for: every account of the node, for the contracts no log names.
async fn resolve_walk(rpc: &DynProvider, state: &mut State, o: &Options) -> Result<()> {
    let (mut last_info, mut found) = (Instant::now(), 0);
    let mut open = state.some_open()?;
    while let Seed::Resolve { logs_from, walk } = state.meta().seed.clone() {
        let Some(from) = walk.unwrap_or(Some(Address::ZERO)) else {
            break;
        };
        if !open || Instant::now() >= o.until {
            break;
        }
        let r = call(
            rpc,
            "debug_accountRange",
            json!([
                format!("{:#x}", state.meta().block),
                from,
                WALK_PAGE,
                true,
                true
            ]),
        )
        .await?;
        let page: Vec<Address> = r["accounts"]
            .as_object()
            .with_context(|| format!("debug_accountRange from {from}: no accounts in {r}"))?
            .keys()
            .map(|a| a.parse().with_context(|| format!("an account: {a}")))
            .collect::<Result<_>>()?;
        let next = match r["next"].as_str() {
            Some(n) if !n.is_empty() => Some(next_address(n)?),
            _ => None,
        };
        ensure!(
            next.is_none_or(|n| n > from),
            "debug_accountRange from {from} goes on at {next:?}"
        );
        let new = state.resolve(
            &page,
            &Transfers::new(),
            Seed::Resolve {
                logs_from,
                walk: Some(next),
            },
        )?;
        if new > 0 {
            found += new;
            open = state.some_open()?;
        }
        if last_info.elapsed().as_secs() >= 60 {
            last_info = Instant::now();
            info!("control1 seed: accounts walked to {from}, {found} addresses found");
        }
    }
    Ok(())
}

/// Seeds the state in `dir` from the storage database in `db`, or goes on with it: `None` when
/// the time was up first.
pub async fn run(
    db: &Path,
    cache: usize,
    dir: &Path,
    chain_id: u64,
    rpc: DynProvider,
    o: &Options,
) -> Result<Option<State>> {
    let begun = State::open(dir)?;
    if let Some(s) = &begun {
        ensure!(
            s.meta().chain_id == chain_id,
            "the state is of chain {}, not {chain_id}",
            s.meta().chain_id
        );
    }
    let mut state = match begun {
        Some(s) if !matches!(s.meta().seed, Seed::Scan(_)) => s,
        begun => {
            ensure!(db.exists(), "no storage database at {}", db.display());
            let store = Store::open(db, cache)?;
            let (block, hash) = store
                .at()?
                .with_context(|| format!("{} is of no block yet", db.display()))?;
            let mut state = match begun {
                Some(s) => {
                    ensure!(
                        (s.meta().block, s.meta().hash) == (block, hash),
                        "{} is of block {block}, the state was begun at block {}",
                        db.display(),
                        s.meta().block
                    );
                    s
                }
                None => State::create(dir, chain_id, block, hash)?,
            };
            scan(&store, &mut state, o.until).await?;
            state
        }
    };
    ensure!(
        o.pass <= state.meta().pass || !matches!(state.meta().seed, Seed::Done { .. }),
        "the seed is done: --pass cannot reopen it; begin another state"
    );
    if matches!(state.meta().seed, Seed::Done { .. }) && (o.walk || !o.addresses.is_empty()) {
        // No error: a job started again after its end has nothing to do.
        tracing::warn!("the seed is done: no addresses are looked for any more");
    }
    if matches!(state.meta().seed, Seed::Resolve { .. }) {
        // The node must know the block, by the hash the database has: the addresses come
        // from it, and a node of another chain would name none.
        let b = Rpc(rpc.clone()).block(state.meta().block).await?;
        ensure!(
            b.hash == state.meta().hash,
            "the node's block {} is {}, the database's {}",
            b.number,
            b.hash,
            state.meta().hash
        );
        let another = o.pass > state.meta().pass;
        let (since, next) = match state.meta().seed {
            Seed::Resolve { logs_from, .. } if logs_from > 0 && !another => {
                (state.meta().logs_since.unwrap_or(0), logs_from)
            }
            _ => (o.logs_from, o.logs_from),
        };
        // A later pass keeps the owners of the ones before, but would call them missing.
        // Refused, and the node asked, before the running pass loses its place.
        ensure!(
            state.meta().logs_since.is_none_or(|n| since <= n),
            "--logs-from {since}: a pass before read the logs from block {} on, and a later one \
             begins no later",
            state.meta().logs_since.unwrap_or(0)
        );
        if needs_old_logs(chain_id, since, next, state.meta().block) {
            has_old_logs(&rpc).await?;
        }
        if another {
            state.save(|m| {
                m.seed = Seed::Resolve {
                    logs_from: 0,
                    walk: None,
                };
                m.pass = o.pass;
            })?;
        }
        if let Seed::Resolve { logs_from: 0, .. } = state.meta().seed {
            // Where the pass begins; a later run of it goes on from its place.
            state.save(|m| {
                m.logs_since = Some(o.logs_from);
                m.seed = Seed::Resolve {
                    logs_from: o.logs_from,
                    walk: None,
                };
            })?;
        }
        let seed = state.meta().seed.clone();
        info!(
            "control1 seed: pass {}, with the logs from block {} on, at {seed:?}",
            state.meta().pass,
            state.meta().logs_since.unwrap_or(0)
        );
        state.resolve(&o.addresses, &Transfers::new(), seed)?;
        resolve_logs(&rpc, &mut state, o).await?;
        if let Seed::Resolve { logs_from, .. } = state.meta().seed
            && logs_from <= state.meta().block
        {
            return Ok(None);
        }
        if o.walk {
            resolve_walk(&rpc, &mut state, o).await?;
        }
        if state.some_open()? && Instant::now() >= o.until {
            return Ok(None);
        }
        let (unresolved, left_out) = state.unresolved()?;
        let walked = matches!(
            state.meta().seed,
            Seed::Resolve {
                walk: Some(None),
                ..
            }
        );
        ensure!(
            left_out <= o.accept,
            "{unresolved} contracts have no address yet, {left_out} of them with controllers, \
             which a base would leave out (their account keys: {:?}, …). Give their addresses \
             with --addresses, {}read the logs and the accounts anew with --pass {}, or accept \
             the gap with --accept-unresolved {left_out}; the base states it",
            state.some_unresolved(5)?,
            if walked {
                ""
            } else {
                "look at every account with --walk-accounts, "
            },
            state.meta().pass + 1
        );
        state.save(|m| m.seed = Seed::Done { accepted: left_out })?;
    }
    if matches!(state.meta().seed, Seed::Scan(_)) {
        return Ok(None);
    }
    Ok(Some(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_is_read_from_either_form_of_the_event() {
        let w = |n: u8| format!("{}{}", "0".repeat(24), format!("{n:02x}").repeat(20));
        let a = Address::repeat_byte;
        let t = "0x00";
        // 1.0.0 to 1.2.0: the proxy alone; 1.3.0: with the singleton, both in the data.
        let old = json!({"topics": [t], "data": format!("0x{}", w(1))});
        assert_eq!(proxies(&old), vec![a(1)]);
        let v130 = json!({"topics": [t], "data": format!("0x{}{}", w(1), w(2))});
        assert_eq!(proxies(&v130), vec![a(1)]);
        // 1.4.1 and later: the proxy indexed, the singleton in the data.
        let v141 = json!({"topics": [t, format!("0x{}", w(1))], "data": format!("0x{}", w(2))});
        assert!(proxies(&v141).contains(&a(1)));
        let junk = json!({"topics": [t, format!("0x{}", "ff".repeat(32))], "data": "0x01"});
        assert!(proxies(&junk).is_empty());
        assert_eq!(
            topics()[1].to_string(),
            "0x4f51faf6c4561ff95f067657e43439f0f856d97c04d9ec9070a6199ad418e235"
        );
    }

    #[tokio::test]
    async fn a_node_without_the_old_logs_is_refused_whenever_a_pass_goes_on() {
        let end = 26_000_000;
        assert!(needs_old_logs(1, 0, 0, end));
        assert!(needs_old_logs(1, 0, 5_000_000, end), "gone on past the log");
        assert!(!needs_old_logs(1, 0, end + 1, end), "all read");
        assert!(!needs_old_logs(1, 4_000_000, 4_000_000, end), "a trial");
        assert!(!needs_old_logs(100, 0, 0, end), "another chain");
        let z = B256::ZERO;
        let log = json!({"address": OLD_LOG.1, "data": "0x",
                         "topics": [ownable::TRANSFERRED, z, z]});
        let rpc = crate::chain::mocked(&[json!([log]), json!([])]);
        has_old_logs(&rpc).await.unwrap();
        assert!(has_old_logs(&rpc).await.is_err());
    }

    #[test]
    fn the_key_after_the_last_is_none() {
        assert_eq!(after(B256::ZERO), Some(B256::with_last_byte(1)));
        assert_eq!(after(B256::repeat_byte(0xff)), None);
    }
}
