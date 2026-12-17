//! addr1 as a dataset of the explorer follower (`crate::follow`): the address index,
//! published per 64-block unit by the same code `addr-import` uses ([`import::prepare_unit`],
//! [`import::backfill`]), so that its output is the same.
//!
//! The follower hands it every block; on the last block of a unit it publishes that unit's
//! slices (fetching the unit's blocks, and traces with `--traces`, itself) and returns the
//! unit's head, and for the index's first unit also the origin, as records to write ahead.
//! The head is the one `addr-import` would publish: once the follower has saved it, the
//! state counts it as published, since a resumed follower publishes every saved record
//! before it goes on.

use std::path::Path;

use alloy::primitives::B256;
use alloy::providers::Provider;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::detect::role;
use super::fetch::Traces;
use super::import::{self, Ctx, MergeWorker, State};
use super::layout::{HeadRecord, L_MAX, UNIT_BLOCKS, head_id, origin_id};
use crate::follow::{Block, BoxFuture, Dataset, OpenDataset, Prepared};
use crate::sink::Sink;

/// Merges of this level and above are built in the background (`addr-import`'s default).
const DEFER_LEVEL: u8 = 6;
/// Bytes of one sort buffer (`addr-import`'s default; two builders can hold one each). A
/// flag in M4.
const SORT_BUFFER: usize = 512 << 20;

/// What the follower saves for addr1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// The index's state, as `addr-import` keeps it; `None` until its first unit is
    /// published.
    index: Option<State>,
}

pub struct Addr1<P> {
    ctx: Ctx<P>,
    chain_id: u64,
    first_unit: u64,
    roles: u8,
    state: Option<State>,
    merges: MergeWorker,
}

impl<P: Provider + Clone + 'static> Addr1<P> {
    /// Opens addr1 for the follower: a new index from the unit of the window's first block,
    /// or the one its saved state describes. `traces` takes `TRACE` from `trace_block`.
    pub async fn open(o: OpenDataset<'_, P>, sink: &Sink, traces: bool) -> Result<Self> {
        let traces = Traces::rpc(traces);
        let roles = role::mask(traces.detects());
        let first_unit = o.from / UNIT_BLOCKS;
        let saved: Saved = match o.saved {
            None | Some(serde_json::Value::Null) => Saved { index: None },
            Some(v) => serde_json::from_value(v).context("reading addr1's saved state")?,
        };
        if let Some(s) = &saved.index {
            ensure!(
                s.chain_id == o.chain_id
                    && s.owner == o.signer.address()
                    && s.first_unit == first_unit
                    && s.roles == roles,
                "addr1's saved index is for chain {}, owner {}, from unit {}, roles {:#04x}; \
                 this run is for chain {}, owner {}, from unit {first_unit}, roles {roles:#04x}",
                s.chain_id,
                s.owner,
                s.first_unit,
                s.roles,
                o.chain_id,
                o.signer.address()
            );
            ensure!(
                s.prepared.is_none() && !s.backfilling,
                "addr1's saved index has an unpublished head or backfill: the follower saves \
                 neither"
            );
        }
        if saved.index.is_none()
            && let Some(bee) = o.bee
        {
            import::refuse_published_origin(bee, o.chain_id, o.signer.address()).await?;
        }
        let ctx = Ctx::for_follower(
            o.provider.clone(),
            sink.clone(),
            o.signer,
            o.chain_id,
            first_unit,
            traces,
            o.concurrency,
            o.work_dir.join(super::export::SORT_DIR),
            SORT_BUFFER,
        )?;
        let merges = MergeWorker::new(
            saved
                .index
                .as_ref()
                .map(|s| s.schedule.unbuilt())
                .unwrap_or_default(),
        );
        let mut me = Self {
            ctx,
            chain_id: o.chain_id,
            first_unit,
            roles,
            state: saved.index,
            merges,
        };
        // Merges listed as pending but not built (the previous run stopped): built again.
        if let Some(s) = &me.state {
            me.merges.kick(&me.ctx, s)?;
        }
        Ok(me)
    }

    /// Publishes the unit that completes `n` units and returns its head (and for the first,
    /// the origin) as records.
    async fn unit(&mut self, n: u64, end: B256) -> Result<Vec<Prepared>> {
        // On a failure the dataset keeps the state it had.
        let state = match self.state.clone() {
            Some(mut s) => {
                ensure!(
                    n == s.units + 1,
                    "addr1 has {} units, the follower hands it the end of unit {}",
                    s.units,
                    n - 1
                );
                import::prepare_unit(
                    &self.ctx,
                    &mut s,
                    &mut self.merges,
                    n,
                    Some(end),
                    DEFER_LEVEL,
                    L_MAX,
                )
                .await?;
                s
            }
            None => {
                ensure!(
                    n == self.first_unit + 1,
                    "addr1 starts at unit {}, the follower hands it the end of unit {}",
                    self.first_unit,
                    n - 1
                );
                import::backfill_slices(n, self.first_unit, L_MAX)?;
                // The work directory is not read: the follower saves addr1's state.
                import::backfill(
                    &self.ctx,
                    n,
                    self.roles,
                    Path::new(""),
                    None,
                    None,
                    Some(end),
                )
                .await?
            }
        };
        let mut state = state;
        let head: HeadRecord = state
            .prepared
            .take()
            .context("a unit without a prepared head")?;
        let index = head.units - state.n0;
        let payload = head.encode();
        let mut records = vec![Prepared::new(
            head_id(self.chain_id, index),
            payload.clone(),
        )?];
        if index == 0 {
            records.push(Prepared::new(origin_id(self.chain_id), payload)?);
        }
        // Published by the follower before anything after it (see the module's doc).
        state.units = head.units;
        state.batches.clear();
        state.export_len = None;
        self.state = Some(state);
        Ok(records)
    }
}

impl<P: Provider + Clone + 'static> Dataset for Addr1<P> {
    fn name(&self) -> &'static str {
        "addr1"
    }

    fn resume_from(&self) -> u64 {
        let next_unit = self.state.as_ref().map_or(self.first_unit, |s| s.units);
        next_unit * UNIT_BLOCKS
    }

    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        _sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async move {
            let number = block.block.header.number;
            if !(number + 1).is_multiple_of(UNIT_BLOCKS) {
                // A merge that finished meanwhile is recorded, and a failed one reported.
                if let Some(s) = self.state.as_mut() {
                    self.merges.collect(&self.ctx, s, false).await?;
                }
                return Ok(Vec::new());
            }
            // Published from the unit's blocks fetched again, tied to the block the follower
            // verified (issue 177), as tx1's are.
            self.unit((number + 1) / UNIT_BLOCKS, block.block.hash)
                .await
        })
    }

    fn finish<'a>(&'a mut self, _sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async move {
            // As `addr-import` ends a run: the merges are built, and stay listed until the
            // next head.
            if let Some(s) = self.state.as_mut() {
                while self.merges.len() > 0 {
                    self.merges.collect(&self.ctx, s, true).await?;
                }
            }
            Ok(Vec::new())
        })
    }

    fn state(&self) -> serde_json::Value {
        serde_json::to_value(Saved {
            index: self.state.clone(),
        })
        .expect("addr1's state serializes")
    }
}
