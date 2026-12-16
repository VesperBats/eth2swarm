//! tx1 as a dataset of the explorer follower (`crate::follow`): the follower hands it every
//! block from [`TxIndex::resume_from`]; the index logs the block's transaction hashes and, on
//! the last block of a unit, publishes the unit's slice and returns its head (and for the
//! first unit the origin) as records to write ahead. Merges are built from the index's own
//! entry log in its work directory, never from the node.
//!
//! A new index starts at the unit of the window's first block, as addr1's. The follower
//! fetches nothing before that block, so when it does not start a unit, tx1 fetches the
//! unit's earlier blocks itself ([`lead_in`]), as addr1's backfill does. A transaction's hash
//! is the keccak256 of its EIP-2718 encoding, computed here ([`tx_hashes`]): the node's `hash`
//! field is not checked against the body, the transactions root is.

use std::ops::Range;

use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::fetch::{fetch_with_retry, tx_hashes};
use super::layout::origin_id;
use super::publish::{Options, TxIndex, TxState};
use crate::addr::import::refuse_published;
use crate::addr::layout::UNIT_BLOCKS;
use crate::chain::VerifiedBlock;
use crate::follow::{Block, BoxFuture, Dataset, OpenDataset, Prepared};
use crate::sink::Sink;

/// Merges of this level and above are built in the background (addr1's default).
const DEFER_LEVEL: u8 = 6;
/// Bytes of one sort buffer.
const SORT_BUFFER: usize = 256 << 20;

/// What the follower saves for tx1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    chain_id: u64,
    owner: Address,
    index: TxState,
}

pub struct Tx1<P> {
    provider: P,
    chain_id: u64,
    owner: Address,
    index: TxIndex,
}

impl<P: Provider + Clone + 'static> Tx1<P> {
    /// Opens tx1 for the follower: a new index from the unit of the window's first block, or
    /// the one its saved state describes.
    pub async fn open(o: OpenDataset<'_, P>) -> Result<Self> {
        let owner = o.signer.address();
        let saved: Option<Saved> = match o.saved {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(serde_json::from_value(v).context("reading tx1's saved state")?),
        };
        match &saved {
            Some(s) => ensure!(
                s.chain_id == o.chain_id
                    && s.owner == owner
                    && s.index.first_unit == o.from / UNIT_BLOCKS,
                "tx1's saved index is for chain {}, owner {}, from unit {}; this window is for \
                 chain {}, owner {owner}, from unit {}",
                s.chain_id,
                s.owner,
                s.index.first_unit,
                o.chain_id,
                o.from / UNIT_BLOCKS
            ),
            // A new index must not reuse a key that published one already: its origin is
            // write-once. A miss lets it start, as addr-import's (see there).
            None => {
                if let Some(bee) = o.bee {
                    refuse_published(bee, "a tx1 index", origin_id(o.chain_id), o.chain_id, owner)
                        .await?;
                }
            }
        }
        let sort_dir = o.work_dir.join("sort");
        std::fs::create_dir_all(&sort_dir)
            .with_context(|| format!("creating {}", sort_dir.display()))?;
        let index = TxIndex::open(
            Options {
                chain_id: o.chain_id,
                defer_level: DEFER_LEVEL,
                sort_dir,
                sort_buffer: SORT_BUFFER,
            },
            &o.work_dir,
            saved.map(|s| s.index),
            o.from,
        )?;
        Ok(Self {
            provider: o.provider.clone(),
            chain_id: o.chain_id,
            owner,
            index,
        })
    }
}

impl<P> Tx1<P> {
    /// Hands one block to the index.
    async fn take(&mut self, b: &VerifiedBlock, sink: &Sink) -> Result<Vec<(B256, Vec<u8>)>> {
        self.index
            .block(
                b.header.number,
                b.hash,
                b.header.parent_hash,
                b.header.timestamp,
                &tx_hashes(&b.body),
                sink,
            )
            .await
    }
}

/// The blocks a new index (`new`) that takes block `next` next fetches itself before the
/// follower's block `number`: those of its first unit before the window's first block, which
/// the follower does not fetch. Empty from the window's second block on, for a window that
/// starts a unit, and for an index with a complete unit. A new index whose first unit was
/// not complete when the follower stopped starts at the window's first block again, and
/// fetches them again.
fn lead_in(next: u64, number: u64, new: bool) -> Range<u64> {
    if new {
        next.max(number.saturating_sub(UNIT_BLOCKS))..number
    } else {
        number..number
    }
}

impl<P: Provider + Clone + 'static> Dataset for Tx1<P> {
    fn name(&self) -> &'static str {
        "tx1"
    }

    fn resume_from(&self) -> u64 {
        self.index.resume_from()
    }

    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async move {
            let number = block.block.header.number;
            let mut records = Vec::new();
            let new = self.index.state().done == 0;
            for n in lead_in(self.index.next_block(), number, new) {
                let earlier = fetch_with_retry(&self.provider, n).await?;
                records.extend(self.take(&earlier, sink).await?);
            }
            records.extend(self.take(&block.block, sink).await?);
            records
                .into_iter()
                .map(|(identifier, payload)| Prepared::new(identifier, payload))
                .collect()
        })
    }

    fn finish<'a>(&'a mut self, sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async move {
            // The merges are built, and stay listed until the next head.
            self.index.finish(sink).await?;
            Ok(Vec::new())
        })
    }

    fn state(&self) -> serde_json::Value {
        serde_json::to_value(Saved {
            chain_id: self.chain_id,
            owner: self.owner,
            index: self.index.state().clone(),
        })
        .expect("tx1's state serializes")
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alloy::consensus::{Header, Signed, TxEnvelope, TxLegacy};
    use alloy::eips::Encodable2718;
    use alloy::primitives::{Signature, keccak256};
    use alloy::providers::ProviderBuilder;
    use alloy::signers::local::PrivateKeySigner;

    use super::*;
    use crate::addr::export::{self, ExportLog, ExportMeta, Records};
    use crate::tx::layout::{TxSliceRecord, bucket_id, head_id, slice_id};
    use crate::tx::lookup::find;

    fn open<'a, P: Provider>(
        provider: &'a P,
        signer: &'a PrivateKeySigner,
        chain_id: u64,
        from: u64,
        saved: Option<serde_json::Value>,
        work_dir: &Path,
    ) -> OpenDataset<'a, P> {
        OpenDataset {
            provider,
            bee: None,
            chain_id,
            signer,
            from,
            saved,
            work_dir: work_dir.to_path_buf(),
            beacon: None,
            concurrency: 1,
            end: None,
            stop: tokio::sync::watch::channel(false).1,
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tx1-dataset-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_lead_in_is_the_first_units_blocks_before_the_window() {
        // A new index at a block inside its first unit: the unit's blocks before it.
        assert_eq!(lead_in(640, 645, true), 640..645);
        // The block after it, the index having taken the lead-in and the window's first block.
        assert_eq!(lead_in(646, 646, true), 646..646);
        // A window that starts a unit.
        assert_eq!(lead_in(640, 640, true), 640..640);
        // The unit's last block: 63 blocks.
        assert_eq!(lead_in(640, 703, true), 640..703);
        // An index with a complete unit fetches nothing, whatever it is handed.
        assert_eq!(lead_in(704, 710, false), 710..710);
    }

    fn block(n: u64, txs: Vec<TxEnvelope>) -> Block {
        let header = Header {
            number: n,
            parent_hash: hash(n.wrapping_sub(1)),
            timestamp: n * 12,
            ..Default::default()
        };
        Block {
            block: VerifiedBlock {
                hash: hash(n),
                header,
                body: crate::chain::Body {
                    transactions: txs,
                    ommers: vec![],
                    withdrawals: None,
                },
                aura: None,
            },
            receipts: vec![],
        }
    }

    fn hash(n: u64) -> B256 {
        keccak256(format!("block-{n}"))
    }

    /// A legacy transaction whose cached hash, the one a node's `hash` field fills in, is
    /// `claimed`.
    fn tx(nonce: u64, claimed: B256) -> TxEnvelope {
        let tx = TxLegacy {
            nonce,
            ..Default::default()
        };
        TxEnvelope::Legacy(Signed::new_unchecked(
            tx,
            Signature::test_signature(),
            claimed,
        ))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn takes_a_unit_and_publishes_computed_hashes() {
        let provider = ProviderBuilder::new().connect_http("http://127.0.0.1:1".parse().unwrap());
        let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
        let root = tmp("unit");
        let out = root.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let sink = Sink::dir(
            ExportLog::open(&out, &ExportMeta::new(1, signer.address()), None).unwrap(),
            signer.clone(),
        );
        // A window that starts unit 10: the follower hands every block, nothing is fetched.
        let mut tx1 = Tx1::open(open(&provider, &signer, 1, 640, None, &root.join("work")))
            .await
            .unwrap();
        let liar = tx(0, B256::repeat_byte(0xee));
        let real = keccak256(liar.encoded_2718());
        assert_ne!(real, B256::repeat_byte(0xee));
        let mut records = Vec::new();
        for n in 640..704 {
            let txs = if n == 650 { vec![liar.clone()] } else { vec![] };
            records.extend(tx1.block(&block(n, txs), &sink).await.unwrap());
        }
        // The unit's head (update 0) and the origin, written ahead.
        let ids: Vec<B256> = records.iter().map(|r| r.identifier).collect();
        assert_eq!(ids, vec![head_id(1, 0), origin_id(1)]);
        assert_eq!(tx1.resume_from(), 704);
        // The slice holds the computed hash, not the claimed one.
        for r in records {
            sink.put_record(r.identifier, r.payload).await.unwrap();
        }
        let saved = sink.checkpoint().unwrap();
        sink.commit(&saved).unwrap();
        let crate::sink::Saved::Dir { export_len } = saved else {
            unreachable!()
        };
        let mut r = Records::open(&out, export::FORMAT, 0, export_len).unwrap();
        let mut socs = std::collections::HashMap::new();
        while let Some(rec) = r.next_record().unwrap() {
            if rec.kind == export::SOC {
                let soc = crate::swarm::soc::parse(&rec.data).unwrap();
                socs.insert(soc.identifier, soc.payload);
            }
        }
        let desc = TxSliceRecord::decode(&socs[&slice_id(1, 0, 10)]).unwrap();
        let buckets: Vec<Vec<u8>> = (0..desc.bucket_count)
            .map(|k| socs[&bucket_id(1, 0, 10, k)].clone())
            .collect();
        assert_eq!(find(&desc, &buckets, &[], &real).unwrap(), vec![(650, 0)]);
        assert!(
            find(&desc, &buckets, &[], &B256::repeat_byte(0xee))
                .unwrap()
                .is_empty()
        );
        // Resumed from its saved state, it goes on at the next unit.
        let state = tx1.state();
        drop(tx1);
        let tx1 = Tx1::open(open(
            &provider,
            &signer,
            1,
            640,
            Some(state),
            &root.join("work"),
        ))
        .await
        .unwrap();
        assert_eq!(tx1.resume_from(), 704);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_saved_index_opens_only_for_its_window() {
        // Nothing is fetched while opening an export's index.
        let provider = ProviderBuilder::new().connect_http("http://127.0.0.1:1".parse().unwrap());
        let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
        let other = PrivateKeySigner::from_bytes(&B256::repeat_byte(8)).unwrap();
        let root = tmp("window");
        let from = 64 * 10 + 5;
        let tx1 = Tx1::open(open(&provider, &signer, 1, from, None, &root))
            .await
            .unwrap();
        assert_eq!(tx1.resume_from(), 64 * 10);
        let saved = tx1.state();
        drop(tx1);
        // The state survives a save as JSON.
        let tx1 = Tx1::open(open(
            &provider,
            &signer,
            1,
            from,
            Some(saved.clone()),
            &root,
        ))
        .await
        .unwrap();
        assert_eq!(tx1.state(), saved);
        drop(tx1);
        for (chain, key, from) in [(5, &signer, from), (1, &other, from), (1, &signer, 64 * 11)] {
            let err = Tx1::open(open(
                &provider,
                key,
                chain,
                from,
                Some(saved.clone()),
                &root,
            ))
            .await
            .err()
            .unwrap();
            assert!(err.to_string().contains("this window is for"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
