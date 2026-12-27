//! `ethswarm control …` (`docs/control-index.md`, "Commands").

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256};
use alloy::providers::DynProvider;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};

use super::build::Output;
use super::chain::{Chain, Rpc, Said};
use super::layout::{BASE, HeadRecord, origin_id};
use super::state::{Seed, State};
use super::verify::{IndexReader, Store, check_chain, check_sample, knows};
use super::{follow, safe, seed};
use crate::addr::export::{self, DirLock, ExportLog, ExportMeta};
use crate::addr::import::refuse_published;
use crate::addr::layout::UNIT_BLOCKS;
use crate::addr::stamps::{GRACE_DAYS, SLOT_SECS, Stamps};
use crate::sink::Sink;
use crate::swarm::bee::Bee;
use crate::swarm::file::file_chunks;
use crate::swarm::postage::MIN_DEPTH;

const LOCK: &str = "control1.lock";

/// Where the index is read from.
#[derive(clap::Args, Debug)]
pub struct Source {
    /// Address of the SOC owner (the publisher's key). Not with --out, which names it.
    #[arg(long, env = "ETH2SWARM_OWNER", required_unless_present = "out")]
    owner: Option<Address>,
    /// Chain ID used in the SOC identifiers.
    #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
    chain_id: u64,
    /// Read an export (`control follow --out`) instead of --bee.
    #[arg(long)]
    out: Option<PathBuf>,
    /// The head announcing this many units (default: the newest one for the finalized block
    /// of --rpc).
    #[arg(long)]
    units: Option<u32>,
}

#[derive(clap::Subcommand)]
#[allow(clippy::large_enum_variant)] // made once, by clap
pub enum Command {
    /// Begin the index's state from a copy of state1's storage database: find every Safe on a
    /// listed singleton and every EIP-1967 proxy with an admin; then read the logs of --rpc
    /// for their addresses, and for the owners OwnershipTransferred names. Goes on where a
    /// stopped run was.
    Seed {
        /// A COPY of the storage database (`state1-storage`). Never the live follower's own:
        /// opening it takes its lock and writes to it. Not read any more once the scan is done.
        #[arg(long)]
        storage_copy: PathBuf,
        /// The state directory.
        #[arg(long)]
        state: PathBuf,
        /// Chain ID of the index.
        #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
        chain_id: u64,
        /// The first block whose logs a pass reads: 0 but for a trial, since owners named only
        /// before it are missing, and not counted; such a state is followed into an export
        /// only. The node must have the logs from there on.
        #[arg(long, default_value_t = 0)]
        logs_from: u64,
        /// The most blocks asked for in one eth_getLogs; halved when the node refuses
        /// (Erigon's own limit is 1000).
        #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
        logs_range: u64,
        /// A file of addresses to try, one a line, for contracts no log names.
        #[arg(long)]
        addresses: Option<PathBuf>,
        /// Look through every account of the node (debug_accountRange, in pages) for the
        /// addresses the logs leave open: hours on mainnet, and only Erigon's answer is read.
        /// The node needs the state of the database's block.
        #[arg(long)]
        walk_accounts: bool,
        /// Go on with at most this many contracts left out for want of an address. The base
        /// states how many they are.
        #[arg(long, default_value_t = 0)]
        accept_unresolved: u64,
        /// Which pass over the logs and the accounts this is: a number higher than the last
        /// starts both from the beginning again, after a run with too high a --logs-from or
        /// against a node without the old logs. Any other goes on with the last pass.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=1_000_000))]
        pass: u32,
        /// Stop after this many hours (at most 8), with an error status: the same command goes on.
        #[arg(long, default_value_t = 7.5)]
        hours: f64,
        /// The storage database's cache, in MiB.
        #[arg(long, default_value_t = 1024)]
        cache_mib: usize,
    },
    /// Follow the finalized blocks of --rpc (traces of each block, and storage at its unit's
    /// last block) and publish: the first base once caught up, then a slice and a head per
    /// unit of 64 blocks, and a new base every --rebase-units.
    Follow {
        /// The state directory `control seed` made.
        #[arg(long)]
        state: PathBuf,
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Postage batch (immutable) on --bee for the bases, the heads and the origin, and for
        /// the slices no lower batch outlives. Never defaulted, never bought.
        #[arg(long, required_unless_present = "out")]
        batch: Option<B256>,
        /// A batch for the slices, which die as later ones replace them (repeatable).
        #[arg(long = "lower-batch", requires = "batch")]
        lower_batches: Vec<B256>,
        /// Days a lower batch must outlive a slice.
        #[arg(long, default_value_t = GRACE_DAYS)]
        grace_days: u64,
        /// Seconds per block of the chain.
        #[arg(long, default_value_t = SLOT_SECS, value_parser = clap::value_parser!(u64).range(1..))]
        slot_secs: u64,
        /// Export the records to this directory instead of a Bee node, for `addr-upload`.
        #[arg(long, conflicts_with_all = ["batch", "lower_batches"])]
        out: Option<PathBuf>,
        /// Stop cleanly once a batch's fullest bucket is this full (a share, 0 to 1), as
        /// `follow --max-fill`: an immutable batch refuses the chunk that overflows a bucket.
        #[arg(long, default_value_t = 0.9, value_parser = crate::share)]
        max_fill: f64,
        /// Units of 64 blocks between two bases (3375: 30 days of mainnet).
        #[arg(long, default_value_t = follow::REBASE_UNITS, value_parser = clap::value_parser!(u32).range(1..))]
        rebase_units: u32,
        /// Stop once this many units of the chain are published, instead of following.
        #[arg(long)]
        to_unit: Option<u32>,
        /// Stop after this many hours of catching up (at most 8), with an error status: the same
        /// command goes on. Not counted are the first base's upload (about 30,000 chunks), what
        /// a stopped run left to upload, and following at the chain's end.
        #[arg(long, default_value_t = 7.5)]
        hours: f64,
        /// Blocks read from --rpc at a time.
        #[arg(long, default_value_t = 4)]
        rpc_concurrency: usize,
        /// Records uploaded in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
    },
    /// What an address controls, as the index says.
    Lookup {
        address: Address,
        #[command(flatten)]
        source: Source,
        /// Check each entry against --rpc's newest state.
        #[arg(long)]
        check: bool,
    },
    /// Read back everything one head names and check it: every bucket and file, the counts
    /// and roots, and each part's last block against --rpc.
    Verify {
        #[command(flatten)]
        source: Source,
        /// Also read the contract of every n-th entry from --rpc, at the last block of the
        /// entry's part (0: none).
        #[arg(long, default_value_t = 0)]
        sample: u64,
    },
    /// What the state holds and what a base of it takes, built in memory (nothing is
    /// published).
    Stats {
        /// The state directory.
        #[arg(long)]
        state: PathBuf,
        /// Also what the slice of the pairs that began in this unit or later takes.
        #[arg(long)]
        since: Option<u32>,
    },
}

fn open_state(dir: &Path) -> Result<State> {
    State::open(dir)?
        .with_context(|| format!("{} holds no state: control seed first", dir.display()))
}

async fn open_sink(
    bee: &Bee,
    state: &State,
    key: PrivateKeySigner,
    (batch, lower, grace_days, slot_secs): (Option<B256>, Vec<B256>, u64, u64),
    out: Option<&Path>,
    (concurrency, max_fill): (usize, f64),
) -> Result<Sink> {
    let chain = state.meta().chain_id;
    let target = state.meta().target.as_ref();
    if let Some(dir) = out {
        let mut meta = ExportMeta::for_dataset("control1", chain, key.address());
        meta.trial = state.meta().late_logs().map(|n| {
            format!("its state was seeded with the logs from block {n} on, so owners are missing")
        });
        // A run stopped in its first unit left a log nothing counts on yet.
        let resume = target
            .and_then(|t| t.export_len)
            .or_else(|| export::unsaved(dir).then_some(0));
        return Ok(Sink::dir(ExportLog::open(dir, &meta, resume)?, key));
    }
    if !target.is_some_and(|t| t.begun) {
        refuse_published(bee, "control1", origin_id(chain), chain, key.address()).await?;
    }
    let batch = batch.context("--batch or --out")?;
    let stamps = Stamps::open(bee.clone(), batch, lower, grace_days, slot_secs).await?;
    Ok(Sink::bee_with_fill_limit(
        bee.clone(),
        Arc::new(stamps),
        key,
        concurrency,
        max_fill,
    ))
}

fn reader(bee: &Bee, s: &Source) -> Result<IndexReader> {
    Ok(match &s.out {
        Some(dir) => {
            let (store, meta) = Store::export(dir)?;
            IndexReader {
                store,
                owner: meta.owner,
                chain_id: meta.chain_id,
            }
        }
        None => IndexReader {
            store: Store::Bee(bee.clone()),
            owner: s.owner.context("--owner")?,
            chain_id: s.chain_id,
        },
    })
}

async fn head(r: &IndexReader, chain: &Rpc, units: Option<u32>) -> Result<HeadRecord> {
    if let Some(u) = units {
        return r.head_at(u).await;
    }
    let finalized = chain.finalized().await?;
    let (head, miss) = r.newest_head(finalized).await?;
    if let Some(why) = miss {
        eprintln!(
            "note: the newest readable head is of {} units, not of block {finalized}: {why}",
            head.units
        );
    }
    Ok(head)
}

pub async fn run(bee: &Bee, rpc: DynProvider, command: Command) -> Result<()> {
    match command {
        Command::Seed {
            storage_copy,
            state,
            chain_id,
            logs_from,
            logs_range,
            addresses,
            walk_accounts,
            accept_unresolved,
            pass,
            hours,
            cache_mib,
        } => {
            let until = Instant::now() + step(hours)?;
            std::fs::create_dir_all(&state)?;
            let _lock = DirLock::acquire(&state, LOCK, "control command")?;
            let addresses = match addresses {
                Some(p) => std::fs::read_to_string(&p)
                    .with_context(|| format!("reading {}", p.display()))?
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| l.parse().with_context(|| format!("an address: {l}")))
                    .collect::<Result<_>>()?,
                None => Vec::new(),
            };
            let o = seed::Options {
                accept: accept_unresolved,
                logs_from,
                logs_range,
                addresses,
                walk: walk_accounts,
                pass,
                until,
            };
            served(&rpc, chain_id).await?;
            let cache = cache_mib << 20;
            let Some(s) = seed::run(&storage_copy, cache, &state, chain_id, rpc, &o).await? else {
                bail!("stopped after {hours} h, not done yet: run it again to go on");
            };
            println!("Seeded at block {} ({})", s.meta().block, s.meta().hash);
            print_counts(&s)
        }
        Command::Follow {
            state,
            key,
            batch,
            lower_batches,
            grace_days,
            slot_secs,
            out,
            max_fill,
            rebase_units,
            to_unit,
            hours,
            rpc_concurrency,
            concurrency,
        } => {
            let hours = step(hours)?;
            let _lock = DirLock::acquire(&state, LOCK, "control command")?;
            let mut s = open_state(&state)?;
            ensure!(
                matches!(s.meta().seed, Seed::Done { .. }),
                "the state is not seeded yet: run control seed until it is done"
            );
            served(&rpc, s.meta().chain_id).await?;
            let stamping = (batch, lower_batches, grace_days, slot_secs);
            let sink = open_sink(
                bee,
                &s,
                key,
                stamping,
                out.as_deref(),
                (concurrency, max_fill),
            )
            .await?;
            let o = follow::Options {
                rebase_units,
                concurrency: rpc_concurrency,
                to_unit,
                hours,
            };
            let chain = Rpc(rpc);
            let mut signals = crate::stop::StopSignals::new()?;
            tokio::select! {
                r = follow::run(&chain, &mut s, &sink, &o) => r?,
                // Cut off anywhere: a unit is saved whole or not at all, and what was put
                // without being saved is put again, the same.
                _ = signals.next() => eprintln!("stopped; the next run goes on from here"),
            }
            println!(
                "control1 of owner {}: state at block {}, {}",
                sink.owner(),
                s.meta().block,
                match s.meta().published {
                    Some(n) => format!("published to {n} units"),
                    None => "nothing published yet".into(),
                }
            );
            let batches = s.meta().target.iter().flat_map(|t| &t.batches);
            batches.for_each(|b| println!("  batch {b}"));
            Ok(())
        }
        Command::Lookup {
            address,
            source,
            check,
        } => {
            let r = reader(bee, &source)?;
            let chain = Rpc(rpc);
            let head = head(&r, &chain, source.units).await?;
            let found = r.lookup(address, &head).await?;
            for e in &found.entries {
                ensure!(
                    head.kinds.iter().any(|k| k.kind == e.kind),
                    "the index is malformed: an entry of kind {}, which its head does not cover",
                    e.kind
                );
            }
            // An entry of a kind or rule this build does not know is not judged by another.
            let (entries, unknown): (Vec<&super::layout::Entry>, Vec<_>) = found
                .entries
                .iter()
                .partition(|e: &&super::layout::Entry| knows(&head.kinds, e.kind));
            let newest = if check {
                Some(chain.latest().await?)
            } else {
                None
            };
            for e in &entries {
                let name = ethswarm_verify::control1::kind_name(e.kind).unwrap_or("unknown kind");
                let checked = if let Some(newest) = &newest {
                    check_entry(&chain, newest, address, e).await?
                } else {
                    String::new()
                };
                println!("{}  {name}{checked}", e.contract);
            }
            println!(
                "{address}: {} entries as of block {} (head of {} units on base {}; {} files read)",
                entries.len(),
                head.last_block(),
                head.units,
                head.base,
                found.files
            );
            if !unknown.is_empty() {
                println!(
                    "{} more of a kind or rule this build does not know are left out.",
                    unknown.len()
                );
            }
            println!(
                "Covered: {}. Contracts of other kinds, and entries the publisher left out, do \
                 not show here.",
                head.kinds
                    .iter()
                    .map(|k| format!(
                        "{} (rule {}{})",
                        ethswarm_verify::control1::kind_name(k.kind)
                            .map_or(format!("kind {}", k.kind), String::from),
                        k.rule,
                        if knows(&head.kinds, k.kind) {
                            ""
                        } else {
                            ", not known to this build"
                        }
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if found.unresolved > 0 {
                println!(
                    "The base leaves out {} contracts whose address its publisher did not know.",
                    found.unresolved
                );
            }
            Ok(())
        }
        Command::Verify { source, sample } => {
            let r = reader(bee, &source)?;
            let chain = Rpc(rpc);
            let head = head(&r, &chain, source.units).await?;
            let report = r.verify(&head, sample).await?;
            check_chain(&chain, &report).await?;
            let (contradicted, unknown) = check_sample(&chain, &report).await?;
            for p in &report.parts {
                println!(
                    "  {}: {} entries of {} controllers, buckets root {}",
                    if p.part == BASE {
                        format!("base {}", p.base)
                    } else {
                        format!("slice {:?}", p.part)
                    },
                    p.entries,
                    p.controllers,
                    p.buckets_root
                );
            }
            println!(
                "Verified the head of {} units (block {}): {} parts, {} buckets, {} files, {} \
                 entries, {} of them read from the chain",
                head.units,
                head.last_block(),
                report.parts.len(),
                report.buckets,
                report.files,
                report.entries,
                report.sample.len() as u64 - unknown
            );
            if unknown > 0 {
                println!(
                    "{unknown} more were not checked: the node did not run owner() to its end, or this \
                     build does not know the rule"
                );
            }
            if contradicted > 0 {
                println!(
                    "{contradicted} of the entries read are owners by an event that the contract's owner() \
                     did not answer then: the browser's proof refutes such an entry"
                );
            }
            Ok(())
        }
        Command::Stats { state, since } => {
            let _lock = DirLock::acquire(&state, LOCK, "control command")?;
            let s = open_state(&state)?;
            print_counts(&s)?;
            s.check()?;
            print_size(&s, "a base", None)?;
            if let Some(from) = since {
                print_size(&s, &format!("the pairs from unit {from} on"), Some(from))?;
            }
            Ok(())
        }
    }
}

/// `--hours` as every job here takes it (`.claude/agent/long-jobs.md`).
fn step(hours: f64) -> Result<Duration> {
    ensure!(hours > 0.0 && hours <= 8.0, "--hours {hours}: at most 8");
    Ok(Duration::from_secs_f64(hours * 3600.0))
}

async fn served(rpc: &DynProvider, chain_id: u64) -> Result<()> {
    use alloy::providers::Provider;
    let served = rpc.get_chain_id().await.context("querying the chain id")?;
    ensure!(
        served == chain_id,
        "the endpoint serves chain {served}, the state is of chain {chain_id}"
    );
    Ok(())
}

/// What the chain's state at block `newest` says of one entry of `address`.
async fn check_entry(
    chain: &Rpc,
    newest: &super::chain::Block,
    address: Address,
    e: &super::layout::Entry,
) -> Result<String> {
    let n = newest.number;
    let named = |what: &str, is: Option<Address>| match is {
        Some(a) if a == address => format!("  {what} at block {n}"),
        Some(a) => format!("  not at block {n}: its {what} is {a}"),
        None => format!("  not at block {n}: it names no {what}"),
    };
    match e.kind {
        super::SAFE_OWNER => {}
        super::PROXY_ADMIN => {
            let v = chain
                .slot(newest.hash, e.contract, super::admin::ADMIN_SLOT)
                .await?;
            return Ok(named("admin", super::admin::admin(&v)));
        }
        super::OWNER => {
            return match chain.owner(newest.hash, e.contract).await? {
                Said::NotRun(why) => Ok(format!("  not checked: owner() did not end: {why}")),
                Said::Owner(a) => Ok(named("owner", Some(a))),
                Said::Nothing => Ok(named("owner", None)),
            };
        }
        _ => return Ok("  not checked: a kind this build does not know".into()),
    }
    let mut values = [B256::ZERO; 4];
    for (v, slot) in values.iter_mut().zip(safe::check_slots(&address)) {
        *v = chain.slot(newest.hash, e.contract, slot).await?;
    }
    Ok(match safe::check(&address, &values) {
        safe::Check::Owner {
            singleton,
            owners,
            threshold,
        } => format!(
            "  owner at block {}: {threshold} of {owners}, Safe {}{}",
            newest.number,
            singleton.version,
            if singleton.l2 { " L2" } else { "" }
        ),
        safe::Check::NotListed => format!("  no Safe on a listed singleton at {}", newest.number),
        safe::Check::NotOwner { .. } => format!("  not an owner at block {}", newest.number),
    })
}

fn print_counts(s: &State) -> Result<()> {
    let c = s.counts()?;
    let kinds: Vec<_> = (c.kinds.iter())
        .map(|(k, n)| {
            let name = ethswarm_verify::control1::kind_name(*k).unwrap_or("unknown kind");
            format!("{n} {name}")
        })
        .collect();
    println!(
        "Block {}: {} contracts with controllers ({}), {} pairs; {} not set up, {} with a \
         broken list; {} without an address, {} of them with controllers",
        s.meta().block,
        c.whole,
        kinds.join(", "),
        c.pairs,
        c.not_set_up,
        c.broken,
        c.unresolved,
        c.unresolved_whole
    );
    if let Some(n) = s.meta().late_logs() {
        println!("The logs were read from block {n} on: owners named only before it are missing.");
    }
    Ok(())
}

/// Builds a part in memory and prints what it takes: the chunks are what a batch is sized by.
fn print_size(s: &State, what: &str, since: Option<u32>) -> Result<()> {
    let (mut chunks, mut bytes) = (1u64, 0u64); // the descriptor
    let mut emit = |out: Output| {
        let (n, len) = match out {
            Output::File(_, f) => (file_chunks(f.len()), f.len()),
            Output::Bucket(_, p) => (1, p.len()),
        };
        chunks += n as u64;
        bytes += len as u64;
        Ok(())
    };
    let kinds = s.meta().kinds();
    let part = super::build::Part {
        // The size does not depend on the unit; the state need not be at the end of one.
        base: u32::try_from(s.meta().block / UNIT_BLOCKS)?.max(1),
        part: BASE,
        last_block_hash: s.meta().hash,
        unresolved: 0,
        kinds: &kinds,
    };
    let b = match since {
        None => super::build::build(&part, &|t| s.scan_all(t), None, &mut emit)?,
        Some(from) => super::build::build(
            &part,
            &super::build::sorted(s.since(from)?),
            None,
            &mut emit,
        )?,
    };
    let depth = |n: u64| (n.max(1).next_power_of_two().trailing_zeros() as u8 + 2).max(MIN_DEPTH);
    println!(
        "{what}: {} entries of {} controllers in {} buckets ({} paged), {} spill files; {chunks} \
         chunks, {bytes} bytes of payload (a batch of its own: depth {} or more, see `stamps \
         plan` on an export)",
        b.record.entries,
        b.record.controllers,
        b.record.bucket_count,
        b.paged,
        b.spilled,
        depth(chunks).max(21)
    );
    Ok(())
}
