//! What the publisher checks before it lists a dataset: its first records are there, signed
//! by the owner named, and say what the entry says; its batches live, and until when.

use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::addr::tip;
use ethswarm_verify::blocks1::layout as blocks1;
use ethswarm_verify::catalog::{Coverage, Dataset, Entry, Status};
use ethswarm_verify::chain::ChainSpec;
use ethswarm_verify::control1::{layout as control1, read};
use ethswarm_verify::lc1::record::{Kind, Object, Record, identifier};
use ethswarm_verify::lc1::verify::optimistic_block;
use ethswarm_verify::state1::records as state1;
use ethswarm_verify::{addr, tx1};
use futures::StreamExt;

use crate::addr::layout::{HeadRecord, UNIT_BLOCKS};
use crate::swarm::bee::Bee;
use crate::swarm::soc::{self, soc_address};

/// Slots back from the clock in which a live head must have written an optimistic record.
const HEAD_SLOTS: u64 = 64;

/// Every entry checked (records through `read`, batches at `bee`, which must know them),
/// with its `paid_until` set.
pub async fn entries(read: &Bee, bee: &Bee, list: &[Entry], now: u64) -> Result<Vec<Entry>> {
    let mut out = Vec::with_capacity(list.len());
    for e in list {
        let mut e = e.clone();
        async {
            records(read, &e, now).await?;
            if !e.rolling {
                e.paid_until = Some(paid_until(bee, &e.batches, now).await?);
            }
            Ok::<_, anyhow::Error>(())
        }
        .await
        .with_context(|| super::label(&e))?;
        out.push(e);
    }
    Ok(out)
}

/// The day (UTC, since 1970) the first of `batches` runs out at the current price.
async fn paid_until(bee: &Bee, batches: &[B256], now: u64) -> Result<u64> {
    let mut first = u64::MAX;
    for id in batches {
        let hex = alloy::hex::encode(id);
        let info = bee
            .batch_answer(id)
            .await?
            .with_context(|| format!("the node knows no batch {hex}: expired, or not its own"))?;
        ensure!(
            info.exists && info.ttl > 0,
            "batch {hex} has run out (or the node does not say when it does)"
        );
        first = first.min(now + info.ttl as u64);
    }
    Ok(first / 86_400)
}

struct Records<'a> {
    bee: &'a Bee,
    entry: &'a Entry,
}

impl Records<'_> {
    /// The payload of the owner's SOC `id`, or `None` when the node does not have it. Its
    /// kind must be one the entry lists.
    async fn if_any(&self, id: B256) -> Result<Option<Vec<u8>>> {
        let Some(payload) = self.of_any_kind(id).await? else {
            return Ok(None);
        };
        let kind = *payload.get(4).context("no record")?;
        ensure!(
            self.entry.kinds.contains(&u64::from(kind)),
            "it holds a record of kind {kind}, which `kinds` does not list"
        );
        Ok(Some(payload))
    }

    /// The same for a record beside the entry's own, of a kind it need not list.
    async fn of_any_kind(&self, id: B256) -> Result<Option<Vec<u8>>> {
        let address = soc_address(&id, &self.entry.owner);
        let Some(raw) = self.bee.get_chunk_if_any(&address).await? else {
            return Ok(None);
        };
        soc::verify(&raw, &address, &self.entry.owner).map(Some)
    }

    async fn soc(&self, id: B256, what: &str) -> Result<Vec<u8>> {
        self.if_any(id)
            .await
            .with_context(|| format!("reading {what}"))?
            .with_context(|| format!("{what} is not there"))
    }
}

async fn records(bee: &Bee, e: &Entry, now: u64) -> Result<()> {
    let r = Records { bee, entry: e };
    match (&e.coverage, e.dataset) {
        (Coverage::Blocks { first, last }, Dataset::Blocks1) => {
            let o = blocks1::OriginRecord::decode(
                &r.soc(blocks1::origin_id(e.chain), "its origin").await?,
            )?;
            ensure!(
                o.first_block == *first,
                "it starts at block {}, not {first}",
                o.first_block
            );
            let Some(last) = last else { return Ok(()) };
            r.soc(blocks1::header_id(e.chain, *last), "its last block")
                .await?;
            if e.status == Status::Ended {
                let end = blocks1::EndRecord::decode(
                    &r.soc(blocks1::end_id(e.chain), "its end record").await?,
                )?;
                ensure!(
                    end.last_block == *last,
                    "it ends at block {}, not {last}",
                    end.last_block
                );
            }
        }
        (Coverage::Blocks { first, last }, Dataset::Control1) => {
            let raw = r.soc(control1::origin_id(e.chain), "its origin").await?;
            let o = read::origin(&raw)?;
            ensure!(
                o.last_block() == *first,
                "its first base is of block {}, not {first}",
                o.last_block()
            );
            let Some(last) = last else { return Ok(()) };
            ensure!(
                (last + 1) % UNIT_BLOCKS == 0,
                "last {last} is not the end of a unit"
            );
            let n = (last + 1) / UNIT_BLOCKS - o.units as u64;
            let id = control1::head_id(e.chain, n);
            read::head(&o, n, &r.soc(id, "its last head").await?)?;
        }
        (Coverage::Blocks { first, last }, d) => {
            let (origin, head): (B256, fn(u64, u64) -> B256) = if d == Dataset::Tx1 {
                (tx1::layout::origin_id(e.chain), tx1::layout::head_id)
            } else {
                (addr::layout::origin_id(e.chain), addr::layout::head_id)
            };
            let o = HeadRecord::decode(&r.soc(origin, "its origin").await?)?;
            ensure!(
                o.first_block() == *first,
                "it starts at block {}, not {first}",
                o.first_block()
            );
            let Some(last) = last else { return Ok(()) };
            ensure!(
                (last + 1) % UNIT_BLOCKS == 0 && *last >= o.last_block(),
                "last {last} is not the end of one of its units"
            );
            let n = (last + 1) / UNIT_BLOCKS - o.units;
            // Update 0 is the origin.
            if n > 0 {
                let h = HeadRecord::decode(&r.soc(head(e.chain, n), "its last head").await?)?;
                ensure!(
                    h.last_block() == *last && h.first_unit == o.first_unit,
                    "its head {n} ends at block {}, not {last}",
                    h.last_block()
                );
            }
        }
        (Coverage::Periods { first }, _) => {
            let id = |p| identifier(e.chain, Kind::Update, p);
            let what = format!("the update of period {first}");
            Record::decode_expected(&r.soc(id(*first), &what).await?, Kind::Update, *first)?;
            // Only a record that is there says something: a miss may be the node's.
            if let Some(before) = first.checked_sub(1)
                && r.if_any(id(before)).await?.is_some()
            {
                bail!("it holds period {before} too: firstPeriod is the oldest");
            }
        }
        (Coverage::State { base, .. }, _) => {
            let o =
                state1::Origin::decode(&r.soc(state1::id::origin(e.chain), "its origin").await?)?;
            ensure!(
                o.block == *base,
                "its base is block {}, not {base}",
                o.block
            );
            let h = state1::Head::decode(
                &r.soc(state1::id::head(e.chain, &o.block_hash), "its base's head")
                    .await?,
            )?;
            ensure!(
                h.block == *base,
                "its base's head is of block {}, not {base}",
                h.block
            );
        }
        (Coverage::Newest, d) => {
            let unknown = || format!("chain {}: its slots are not known", e.chain);
            let spec = &ChainSpec::known(e.chain).with_context(unknown)?;
            let slot = spec.slot_at(now).with_context(unknown)?;
            // Misses are routine (a skipped slot, a record on its way): asked together, once.
            let quick = bee.clone().with_retries(1);
            let r = &Records {
                bee: &quick,
                entry: e,
            };
            let mut reads = futures::stream::iter(slot.saturating_sub(HEAD_SLOTS)..=slot)
                .map(|s| async move {
                    let id = identifier(e.chain, Kind::Optimistic, s);
                    if d != Dataset::Addr1Tip {
                        let Some(p) = r.if_any(id).await? else {
                            return Ok(false);
                        };
                        Record::decode_expected(&p, Kind::Optimistic, s)?;
                        return Ok::<_, anyhow::Error>(true);
                    }
                    // The tip index names its anchors by block hash: that of a block the
                    // same owner's optimistic record names.
                    let Some(p) = r.of_any_kind(id).await? else {
                        return Ok(false);
                    };
                    let o = Record::decode_expected(&p, Kind::Optimistic, s)?;
                    let Object::Inline(ssz) = &o.object else {
                        bail!("the optimistic update of slot {s} is not in its record");
                    };
                    let (n, hash) = optimistic_block(spec, ssz)?;
                    let id = tip::anchor_id(e.chain, tip::TIP_ROLES, &hash);
                    let Some(p) = r.if_any(id).await? else {
                        return Ok(false);
                    };
                    let anchor = tip::Anchor::decode(&p, tip::TIP_ROLES, &hash, n)?;
                    // And one bucket of its newest piece, which every piece has.
                    let pieces = anchor.pieces();
                    let piece = pieces.first().context("an anchor without pieces")?;
                    let id = tip::bucket_id(e.chain, tip::TIP_ROLES, piece.level, &piece.hash, 0);
                    let what = format!("bucket 0 of the tip index's block {}", piece.last);
                    tip::Bucket::decode(&r.soc(id, &what).await?, tip::TIP_ROLES, piece, 0)?;
                    Ok(true)
                })
                .buffer_unordered(8);
            // One record is enough; a read that failed is told only if none is found.
            let mut failed = None;
            while let Some(read) = reads.next().await {
                match read {
                    Ok(true) => return Ok(()),
                    Ok(false) => {}
                    Err(e) => failed = Some(e),
                }
            }
            let what = match d {
                Dataset::Addr1Tip => "anchor of a block",
                _ => "head record",
            };
            let none = format!("no {what} of the last {HEAD_SLOTS} slots");
            return Err(match failed {
                Some(e) => e.context(none),
                None => anyhow::anyhow!(none),
            });
        }
    }
    Ok(())
}
