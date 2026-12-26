//! `control follow`: the state brought forward by one unit of 64 finalized blocks at a time,
//! and what is published of it (`docs/control-index.md`, "Following").
//!
//! A unit is: read its blocks' storage changes and the owners their logs name, read the
//! contracts the changes concern again at the unit's last block, move the state and decide the unit's head in one transaction, then put
//! the parts the head needs and the head. What is put follows from the saved state alone, so
//! a run stopped anywhere puts the same bytes again; the state moves on only once the head is
//! put.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt};
use tracing::info;

use super::build::{Built, Output, Part, Scan, build, sorted};
use super::chain::{Block, Chain, Changes, Transfers};
use super::detect::{Detector, Reading, Touched};
use super::layout::{BASE, Entry, HeadRecord, bucket_id, head_id, origin_id, part_id};
use super::state::{Plan, Seed, State, owned};
use crate::addr::layout::UNIT_BLOCKS;
use crate::addr::slice::{SliceId, new_slice, units};
use crate::addr::stamps::life_units;
use crate::sink::{Object, Sink};

/// Units between two bases unless `--rebase-units` says otherwise: 30 days of 12 s blocks.
pub const REBASE_UNITS: u32 = 3375;
/// Contracts read at a time.
const READS: usize = 8;
/// Between two looks for a new finalized unit.
const POLL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Options {
    /// Units a base is used for before the next one.
    pub rebase_units: u32,
    /// Blocks read at a time.
    pub concurrency: usize,
    /// Stop after this many units of the chain; `None`: follow.
    pub to_unit: Option<u32>,
    /// The longest it catches up in one run.
    pub hours: Duration,
}

/// The contracts the changes concern, read again at block `at`; and the addresses met.
async fn read_again<C: Chain>(
    chain: &C,
    state: &State,
    changes: &Changes,
    at: B256,
) -> Result<(Vec<Address>, Vec<(Entry, Option<Reading>)>)> {
    let accounts: Vec<Address> = changes.keys().copied().collect();
    let mut known = BTreeSet::new();
    let mut again: Vec<(Address, Detector)> = Vec::new();
    for d in Detector::ALL {
        let rows = state.rows(&accounts, d.kind())?;
        let found = state.found(&accounts, d.kind())?;
        for ((a, row), found) in accounts.iter().zip(rows).zip(found) {
            if found.is_some() {
                known.insert(*a);
            }
            let before = row.or(found).map(|r| r.reading());
            if d.concerns(&changes[a], before.as_ref()) {
                again.push((*a, d));
            }
        }
    }
    let read = futures::stream::iter(again)
        .map(|(a, d)| async move {
            let r = d
                .read(|slot| chain.slot(at, a, slot))
                .await
                .with_context(|| format!("reading {a}"))?;
            Ok::<_, anyhow::Error>((
                Entry {
                    contract: a,
                    kind: d.kind(),
                },
                r,
            ))
        })
        .buffered(READS)
        .try_collect()
        .await?;
    Ok((known.into_iter().collect(), read))
}

/// The blocks up to and including the last of the unit the state's next block is in, checked
/// to be one chain on the state's block: the last one, what they changed, and the last owner
/// each contract's logs name.
async fn unit_changes<C: Chain>(
    chain: &C,
    state: &State,
    concurrency: usize,
) -> Result<(Block, Changes, Transfers)> {
    let first = state.meta().block + 1;
    let last = (first / UNIT_BLOCKS + 1) * UNIT_BLOCKS - 1;
    let mut blocks = std::pin::pin!(
        futures::stream::iter(first..=last)
            .map(|n| async move {
                let b = chain.block(n).await?;
                let (c, t) = futures::try_join!(chain.changes(&b), chain.transfers(&b))?;
                Ok::<_, anyhow::Error>((b, c, t))
            })
            .buffered(concurrency.max(1))
    );
    let mut parent = state.meta().hash;
    let mut all: BTreeMap<Address, Touched> = BTreeMap::new();
    let mut owners = Transfers::new();
    let mut end = None;
    while let Some((b, changes, transfers)) = blocks.try_next().await? {
        ensure!(
            b.parent == parent,
            "block {} is on {}, not on block {}'s hash {parent}: the node's chain is not the \
             state's",
            b.number,
            b.parent,
            b.number - 1
        );
        parent = b.hash;
        for (a, t) in changes {
            all.entry(a).or_default().merge(t);
        }
        owners.extend(transfers);
        end = Some(b);
    }
    Ok((end.context("a unit of no block")?, all, owners))
}

/// The head for `units`, the state having just reached them: none while the index has not
/// begun and more finalized units are there to catch up with.
fn plan(state: &State, end: &Block, caught_up: bool, o: &Options) -> Result<Option<Plan>> {
    let units = u32::try_from((end.number + 1) / UNIT_BLOCKS)?;
    let (first, base) = match &state.meta().plan {
        Some(p) if units - p.base >= o.rebase_units => (p.first, units),
        Some(p) => (p.first, p.base),
        None if caught_up => (units, units),
        None => return Ok(None),
    };
    let head = HeadRecord {
        base,
        units,
        last_block_hash: end.hash,
        last_block_timestamp: end.timestamp,
        kinds: state.meta().kinds(),
    }
    .encode();
    Ok(Some(Plan { first, base, head }))
}

/// Builds `part` of the head the state is at. `scan` borrows the state, so what is built is
/// of the state's block.
pub fn build_part(
    state: &State,
    base: u32,
    part: SliceId,
    emit: &mut dyn FnMut(Output) -> Result<()>,
) -> Result<Built> {
    let kinds = state.meta().kinds();
    let p = Part {
        base,
        part,
        last_block_hash: state.meta().hash,
        unresolved: if part == BASE {
            state.unresolved()?.1
        } else {
            0
        },
        kinds: &kinds,
    };
    if part == BASE {
        build(&p, &|take| state.scan_all(take), None, emit)
    } else {
        let from = base + u32::try_from(units(part).start)?;
        let scan = sorted(state.since(from)?);
        build(&p, &scan as &Scan, None, emit)
    }
}

/// Publishes what the state's head needs and does not have yet, and the head.
async fn publish(state: &mut State, sink: &Sink, chain_id: u64) -> Result<()> {
    let (Some(plan), Some(units)) = (state.meta().plan.clone(), state.meta().units()) else {
        return Ok(());
    };
    if state.meta().published == Some(units) {
        return Ok(());
    }
    let save = |state: &mut State, published: Option<u32>| {
        sink.save(|saved| {
            state.save(|m| {
                let t = m
                    .target
                    .as_mut()
                    .expect("a target is set before publishing");
                t.begun = true;
                saved.record(&mut t.export_len, &mut t.batches);
                if published.is_some() {
                    m.published = published;
                }
            })
        })
    };
    let part = if plan.base == units {
        BASE
    } else {
        new_slice((units - plan.base) as u64)
    };
    // The head goes to the permanent batch whatever the part goes to: a full one stops here.
    sink.stamp(None).await?;
    // The batch is chosen, and recorded, before anything is stamped with it.
    let life = (part != BASE)
        .then(|| life_units(part, (units - plan.base) as u64))
        .flatten();
    let stamp = sink.stamp(life).await?;
    save(state, None)?;
    // A thread builds, this task puts: a base is more than memory should hold.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Output>(64);
    let (from, base) = (state.clone(), plan.base);
    let builder = tokio::task::spawn_blocking(move || {
        build_part(&from, base, part, &mut |out| {
            tx.blocking_send(out).ok().context("the upload stopped")
        })
    });
    let mut w = sink.writer(stamp);
    while let Some(out) = rx.recv().await {
        w.put(match out {
            Output::File(reference, data) => Object::File { reference, data },
            Output::Bucket(k, payload) => Object::Soc {
                identifier: bucket_id(chain_id, plan.base, part, k),
                payload,
            },
        })
        .await?;
    }
    let built = builder.await.context("building a part panicked")??;
    w.finish().await?;
    sink.put(
        Object::Soc {
            identifier: part_id(chain_id, plan.base, part),
            payload: built.record.encode(),
        },
        stamp,
    )
    .await?;
    let n = (units - plan.first) as u64;
    sink.put_record(head_id(chain_id, n), plan.head.clone())
        .await?;
    if n == 0 {
        // A copy of the first head: what a reader looks for first is there last.
        sink.put_record(origin_id(chain_id), plan.head).await?;
    }
    save(state, Some(units))?;
    info!(
        "control1: head {n}, {units} units on base {}: part {part:?} with {} entries of {} \
         controllers in {} buckets",
        plan.base, built.record.entries, built.record.controllers, built.record.bucket_count
    );
    Ok(())
}

/// Follows the chain until stopped, or until `to_unit` units are published. Everything it
/// does can be cut off at any await: what is not saved is done again, with the same bytes.
pub async fn run<C: Chain>(chain: &C, state: &mut State, sink: &Sink, o: &Options) -> Result<()> {
    ensure!(o.rebase_units >= 1, "--rebase-units 0");
    ensure!(
        matches!(state.meta().seed, Seed::Done { .. }),
        "the state is not seeded yet: run control seed until it is done"
    );
    let chain_id = state.meta().chain_id;
    set_target(state, sink)?;
    if state.meta().plan.is_none()
        && let Some(units) = state.meta().units()
        && o.to_unit == Some(units)
    {
        // Already there, by catching up or as seeded: the first base is of this block.
        let end = chain.block(state.meta().block).await?;
        ensure!(
            end.hash == state.meta().hash,
            "block {} is {}, the state's is {}: not the state's chain",
            end.number,
            end.hash,
            state.meta().hash
        );
        let first = plan(state, &end, true, o)?;
        state.save(|m| m.plan = first)?;
    }
    // Before anything else: the block may have moved on without its head put.
    publish(state, sink, chain_id).await?;
    let mut behind = Instant::now();
    loop {
        let next = (state.meta().block + 1) / UNIT_BLOCKS + 1;
        if let Some(to) = o.to_unit
            && next > to as u64
        {
            ensure!(
                state.meta().published.is_some(),
                "the state is at block {}, past {to} units, and nothing is published yet: give a \
                 later --to-unit",
                state.meta().block
            );
            return Ok(());
        }
        let finalized = chain.finalized().await?;
        if finalized + 1 < next * UNIT_BLOCKS {
            tokio::time::sleep(POLL).await;
            // Waiting for the chain is not catching up, however long it takes.
            behind = Instant::now();
            continue;
        }
        let (end, changes, owners) = unit_changes(chain, state, o.concurrency).await?;
        let (known, mut read) = read_again(chain, state, &changes, end.hash).await?;
        read.extend(owned(&owners));
        let caught_up =
            finalized + 1 < (next + 1) * UNIT_BLOCKS || o.to_unit == Some(u32::try_from(next)?);
        let plan = plan(state, &end, caught_up, o)?;
        state.advance((end.number, end.hash), &known, &read, plan)?;
        if state.meta().plan.is_none() && next.is_multiple_of(64) {
            info!(
                "control1: catching up, {next} units of {}",
                (finalized + 1) / UNIT_BLOCKS
            );
        }
        publish(state, sink, chain_id).await?;
        if caught_up {
            behind = Instant::now();
            continue;
        }
        ensure!(
            behind.elapsed() < o.hours,
            "stopped after {:.1} h of catching up, at block {}, not done: run it again to go on",
            o.hours.as_secs_f64() / 3600.0,
            state.meta().block
        );
    }
}

/// Records where the index goes, once: heads of one index under two owners, or half in an
/// export, would be two indexes with holes.
fn set_target(state: &mut State, sink: &Sink) -> Result<()> {
    // A trial's: the base would claim owners it does not have, and nothing in it says so.
    if let Some(n) = state.meta().late_logs() {
        ensure!(
            sink.is_export(),
            "the state was seeded with the logs from block {n} on: owners named only before it \
             are missing, so it goes to an export (--out), not to a node"
        );
    }
    match &state.meta().target {
        // Until something may have been put, a trial with another key or target binds nothing.
        Some(t) if t.begun => ensure!(
            (t.owner, t.export) == (sink.owner(), sink.is_export()),
            "this state's index is published by {} {}; the run names {} {}",
            t.owner,
            if t.export {
                "to an export"
            } else {
                "to a node"
            },
            sink.owner(),
            if sink.is_export() {
                "and an export"
            } else {
                "and a node"
            },
        ),
        _ => {
            let target = super::state::Target {
                owner: sink.owner(),
                export: sink.is_export(),
                begun: false,
                export_len: None,
                batches: Vec::new(),
            };
            state.save(|m| m.target = Some(target))?;
        }
    }
    Ok(())
}
