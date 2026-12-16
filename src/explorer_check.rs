//! `explorer-check`: read a published explorer window back from a Bee node the way a client
//! does, from the light client's anchor down to single transactions, and verify everything
//! it reads (`scripts/bee-factory-week.sh`, which loads a window into bee-factory).
//!
//! 1. lc1: the walk of `lc1-check`, from the anchor to the newest finality record before the
//!    clock (or `--at`), then the verified `historical_summaries`.
//! 2. blocks1: the end record, checked through its period record against those summaries,
//!    then every `--every`th block of the window (and its first and last): the header through
//!    its period record, the body and the receipts against the header.
//! 3. tx1: up to `--txs-per-block` transactions of each of those blocks looked up by hash:
//!    the origin, the newest head, every slice of its cover, the hash's bucket in each, the
//!    pages of a paged bucket; the answer must name the block and position the body has.
//!
//! addr1 has its own readers (`addr-verify`, `addr-lookup --against-chain`).

use alloy::primitives::{Address, B256};
use alloy::transports::http::reqwest::Url;
use anyhow::{Context, Result, bail, ensure};

use crate::addr::layout::{HeadRecord, PAGE_SIZE, UNIT_BLOCKS};
use crate::addr::lookup::newest_update;
use crate::blocks1::read::{By, Reader};
use crate::swarm::bee::Bee;
use crate::swarm::file::read_leaves;
use crate::swarm::soc::{self, soc_address};
use crate::tx::layout::{TxSliceRecord, bucket_id, head_id, origin_id, slice_id};
use crate::tx::lookup::{BucketHit, bucket, bucket_candidates, paged_candidates, slices};

pub struct Args {
    pub owner: Address,
    pub anchor: (u64, B256),
    pub beacon: Url,
    pub at: Option<u64>,
    pub every: u64,
    pub txs_per_block: usize,
}

/// What the check read.
#[derive(Debug, Default)]
pub struct Summary {
    pub first_block: u64,
    pub last_block: u64,
    pub blocks: u64,
    pub by_period: u64,
    pub by_walk: u64,
    pub transactions: u64,
    pub receipts: u64,
    pub tx_lookups: u64,
    pub tx_slices: usize,
    /// Checked blocks outside tx1's units: it covers whole units of 64 blocks, so it may
    /// start before blocks1's first block and end before its last.
    pub tx_uncovered: u64,
}

pub async fn run(bee: &Bee, a: Args, log: &mut dyn FnMut(String)) -> Result<Summary> {
    // 1. lc1
    let spec = crate::lc1::source::BeaconApi::new(a.beacon.as_str())?
        .chain_spec()
        .await?;
    let chain_id = spec.chain_id;
    let now = match a.at {
        Some(t) => t,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    };
    let now_slot = spec.slot_at(now).context("the chain has not started")?;
    let lc1 = crate::lc1::read::Reader {
        bee: bee.clone(),
        owner: a.owner,
        chain_id,
    };
    let walk = crate::lc1::read::check(&lc1, &spec, a.anchor, now_slot, log)
        .await
        .context("lc1")?;
    let roots = walk.block_summary_roots;
    ensure!(
        !roots.is_empty(),
        "lc1 gave no historical_summaries (a Gloas state?)"
    );
    log(format!(
        "lc1: finalized slot {}, {} closed periods",
        walk.finalized_slot,
        roots.len()
    ));

    // 2. blocks1
    let r = Reader::new(bee.clone(), a.owner, chain_id)?;
    let origin = r.origin().await.context("blocks1 origin")?;
    let (last, hash) = r.ended(&roots).await.context("blocks1 end")?;
    let first = origin.first_block;
    log(format!("blocks1: blocks {first}..={last}, ended at {hash}"));
    let trusted = r.trusted((last, hash), true, &roots).await?;
    let mut s = Summary {
        first_block: first,
        last_block: last,
        ..Default::default()
    };
    let every = a.every.max(1);
    let mut picks: Vec<u64> = (first..=last).step_by(every as usize).collect();
    if picks.last() != Some(&last) {
        picks.push(last);
    }
    let tx = TxReader {
        bee: bee.clone(),
        owner: a.owner,
        chain_id,
    };
    let head = tx.newest_head(last).await.context("tx1 head")?;
    let cover = slices(&head);
    s.tx_slices = cover.len();
    // tx1 covers whole units: from the head's first block to the end of its last unit.
    let covered = head.first_block()..head.units * UNIT_BLOCKS;
    log(format!(
        "tx1: head of {} units from block {}, {} slices to read",
        head.units,
        head.first_block(),
        cover.len()
    ));
    // The head's last block is blocks1's: the index was built from the same chain.
    let last_tx = head.last_block();
    let v = r
        .verify(last_tx, &trusted)
        .await
        .with_context(|| format!("blocks1: block {last_tx}, tx1's last"))?;
    ensure!(
        v.hash == head.last_block_hash,
        "tx1's head names block {last_tx} {}, blocks1 holds {}",
        head.last_block_hash,
        v.hash
    );
    let mut descriptors = std::collections::HashMap::new();
    for &(l, i) in &cover {
        descriptors.insert((l, i), tx.slice(l, i).await?);
    }

    for n in picks {
        let v = r
            .verify(n, &trusted)
            .await
            .with_context(|| format!("blocks1: block {n}"))?;
        match v.by {
            By::Period => s.by_period += 1,
            By::Walk => s.by_walk += 1,
        }
        let body = r
            .body(&v)
            .await
            .with_context(|| format!("blocks1: body of {n}"))?;
        let receipts = r
            .receipts(&v)
            .await
            .with_context(|| format!("blocks1: receipts of {n}"))?;
        let hashes = crate::tx::fetch::tx_hashes(&body);
        ensure!(
            receipts.len() == hashes.len(),
            "block {n}: {} receipts for {} transactions",
            receipts.len(),
            hashes.len()
        );
        s.blocks += 1;
        s.transactions += hashes.len() as u64;
        s.receipts += receipts.len() as u64;

        // 3. tx1: the first, the last and evenly spread ones between.
        if !covered.contains(&n) {
            s.tx_uncovered += 1;
            continue;
        }
        let k = a.txs_per_block.min(hashes.len());
        for j in 0..k {
            let pos = if k == 1 {
                0
            } else {
                j * (hashes.len() - 1) / (k - 1)
            };
            let t = hashes[pos];
            let hits = tx.lookup(&cover, &descriptors, &t).await?;
            ensure!(
                hits.contains(&(n, pos as u32)),
                "tx1: {t} (block {n}, position {pos}) not found; candidates {hits:?}"
            );
            s.tx_lookups += 1;
        }
        if s.blocks.is_multiple_of(50) {
            log(format!(
                "checked {} blocks (at {n}), {} transactions looked up",
                s.blocks, s.tx_lookups
            ));
        }
    }
    Ok(s)
}

/// A tx1 client against Bee (`docs/tx-index.md`, "Client lookup").
struct TxReader {
    bee: Bee,
    owner: Address,
    chain_id: u64,
}

impl TxReader {
    async fn soc(&self, id: B256) -> Result<Vec<u8>> {
        let address = soc_address(&id, &self.owner);
        let raw = self.bee.get_chunk(&address).await?;
        soc::verify(&raw, &address, &self.owner)
    }

    /// The newest head, aiming at the unit of block `last`.
    async fn newest_head(&self, last: u64) -> Result<HeadRecord> {
        let origin = HeadRecord::decode(
            &self
                .soc(origin_id(self.chain_id))
                .await
                .context("reading the tx1 origin")?,
        )?;
        let aim = ((last + 1) / UNIT_BLOCKS).saturating_sub(origin.units);
        let (n, miss) = newest_update(aim, |n| async move {
            Ok(self
                .soc(head_id(self.chain_id, n))
                .await
                .map(|_| ())
                .map_err(|e| format!("{e:#}")))
        })
        .await?;
        if let Some(why) = miss {
            bail!("tx1: the head for block {last} (update {aim}) is missing, newest is {n}: {why}");
        }
        let head = HeadRecord::decode(&self.soc(head_id(self.chain_id, n)).await?)?;
        ensure!(
            head.units == origin.units + n && head.first_unit == origin.first_unit,
            "tx1 head update {n} does not continue the origin"
        );
        Ok(head)
    }

    async fn slice(&self, l: u8, i: u32) -> Result<TxSliceRecord> {
        let rec = TxSliceRecord::decode(
            &self
                .soc(slice_id(self.chain_id, l, i))
                .await
                .with_context(|| format!("reading tx1 slice ({l}, {i})"))?,
        )?;
        ensure!(
            (rec.level, rec.index) == (l, i),
            "tx1 slice ({l}, {i}) holds the descriptor of ({}, {})",
            rec.level,
            rec.index
        );
        Ok(rec)
    }

    async fn lookup(
        &self,
        cover: &[(u8, u32)],
        descriptors: &std::collections::HashMap<(u8, u32), TxSliceRecord>,
        t: &B256,
    ) -> Result<Vec<(u64, u32)>> {
        let mut out = Vec::new();
        for s in cover {
            let rec = &descriptors[s];
            let k = bucket(rec, t);
            let payload = self
                .soc(bucket_id(self.chain_id, s.0, s.1, k))
                .await
                .with_context(|| format!("tx1 bucket {k} of slice {s:?}"))?;
            match bucket_candidates(rec, &payload, t)? {
                BucketHit::Candidates(c) => out.extend(c),
                BucketHit::Paged {
                    count,
                    pages,
                    pages_ref,
                } => {
                    let mut file = Vec::new();
                    read_leaves(
                        &self.bee,
                        pages_ref,
                        (pages as u64) * PAGE_SIZE as u64,
                        8,
                        &mut |leaf| {
                            file.extend(leaf);
                            Ok(())
                        },
                    )
                    .await
                    .with_context(|| format!("tx1 pages file {pages_ref}"))?;
                    out.extend(paged_candidates(rec, count, pages, &pages_ref, &file, t)?);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use alloy::primitives::keccak256;
    use alloy::signers::local::PrivateKeySigner;

    use super::*;
    use crate::lc1::read::tests::serve;
    use crate::swarm::file::{chunk_wire, file_tree};
    use crate::tx::build::build_with;

    const CHAIN: u64 = 1;

    fn put_soc(
        chunks: &mut HashMap<String, Vec<u8>>,
        key: &PrivateKeySigner,
        id: B256,
        p: Vec<u8>,
    ) {
        let soc = soc::sign(key, id, p).unwrap();
        let address = soc_address(&id, &key.address());
        chunks.insert(alloy::hex::encode(address), soc.wire());
    }

    fn head(units: u64) -> HeadRecord {
        HeadRecord {
            first_unit: 0,
            units,
            last_block_hash: B256::repeat_byte(units as u8),
            last_block_timestamp: units,
            pending: vec![],
        }
    }

    /// The paged arm of a lookup (one bucket, so its records need a pages file) and the newest
    /// head, with an update missing past it.
    #[tokio::test]
    async fn reads_a_paged_bucket_and_the_newest_head() {
        let key = PrivateKeySigner::random();
        let mut chunks = HashMap::new();
        // Origin: unit 0; update 1: units 0 and 1 (slice (1, 0)); update 2 is not there.
        put_soc(&mut chunks, &key, origin_id(CHAIN), head(1).encode());
        put_soc(&mut chunks, &key, head_id(CHAIN, 1), head(2).encode());
        let txs: Vec<(B256, u64, u32)> = (0..2 * UNIT_BLOCKS)
            .flat_map(|b| {
                (0..8u32).map(move |p| (keccak256((b * 100 + p as u64).to_be_bytes()), b, p))
            })
            .collect();
        let built = build_with(
            (1, 0),
            0,
            &txs,
            B256::repeat_byte(2),
            Some(1),
            usize::MAX / 2,
        )
        .unwrap();
        assert_eq!(built.paged, 1, "the one bucket is paged");
        put_soc(
            &mut chunks,
            &key,
            slice_id(CHAIN, 1, 0),
            built.record.encode(),
        );
        for (k, payload) in built.buckets.iter().enumerate() {
            put_soc(
                &mut chunks,
                &key,
                bucket_id(CHAIN, 1, 0, k as u32),
                payload.clone(),
            );
        }
        for (_, file) in &built.files {
            file_tree(file, &mut |address, span, payload| {
                chunks.insert(alloy::hex::encode(address), chunk_wire(span, payload));
                Ok(())
            })
            .unwrap();
        }
        let r = TxReader {
            bee: serve(Arc::new(chunks)).await,
            owner: key.address(),
            chain_id: CHAIN,
        };

        let h = r.newest_head(2 * UNIT_BLOCKS - 1).await.unwrap();
        assert_eq!(h.units, 2);
        let miss = r.newest_head(3 * UNIT_BLOCKS - 1).await.unwrap_err();
        assert!(
            format!("{miss:#}").contains("is missing, newest is 1"),
            "{miss:#}"
        );

        let cover = slices(&h);
        assert_eq!(cover, vec![(1, 0)]);
        let descriptors: HashMap<_, _> = [((1, 0), r.slice(1, 0).await.unwrap())].into();
        for (t, block, position) in txs.iter().step_by(37) {
            let hits = r.lookup(&cover, &descriptors, t).await.unwrap();
            assert!(hits.contains(&(*block, *position)), "{t} not found");
        }
        let absent = keccak256(b"not in the slice");
        assert!(
            r.lookup(&cover, &descriptors, &absent)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
