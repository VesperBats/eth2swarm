//! tx1 as a dataset of the explorer follower (`crate::follow`): the follower hands it every
//! block from [`TxIndex::resume_from`]; the index logs the block's transaction hashes and, on
//! the last block of a unit, publishes the unit's slice and returns its head (and for the
//! first unit the origin) as records to write ahead. Merges are built from the index's own
//! entry log in its work directory, never from the node.
//!
//! A new index starts at the unit of the window's first block, as addr1's. The follower
//! fetches nothing before that block, so when it does not start a unit, tx1 fetches the
//! unit's earlier blocks itself, as addr1's backfill does. A transaction's hash is the
//! keccak256 of its EIP-2718 encoding, computed here: the node's `hash` field is not checked
//! against the body, the transactions root is.

use alloy::eips::Encodable2718;
use alloy::primitives::{Address, B256, keccak256};
use alloy::providers::Provider;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::layout::origin_id;
use super::publish::{Options, TxIndex, TxState};
use crate::addr::fetch::fetch_full_block;
use crate::addr::import::refuse_published;
use crate::addr::layout::UNIT_BLOCKS;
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
            // write-once. Best effort, as addr-import's (see there).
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
    async fn take(&mut self, block: &Block, sink: &Sink) -> Result<Vec<(B256, Vec<u8>)>> {
        let b = &block.block;
        let txs = tx_hashes(b);
        self.index
            .block(
                b.header.number,
                b.hash,
                b.header.parent_hash,
                b.header.timestamp,
                &txs,
                sink,
            )
            .await
    }
}

/// The block's transaction hashes in body order: the keccak256 of each transaction's
/// EIP-2718 encoding, which the transactions root checked, not the node's `hash` field.
fn tx_hashes(b: &crate::chain::VerifiedBlock) -> Vec<B256> {
    b.body
        .transactions
        .iter()
        .map(|t| keccak256(t.encoded_2718()))
        .collect()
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
            // The blocks of the first unit before the window's first block, which the follower
            // does not fetch: only for a new index (a resumed one starts at a unit).
            let mut records = Vec::new();
            let lead_in = if self.index.state().done == 0 {
                self.index
                    .resume_from()
                    .max(number.saturating_sub(UNIT_BLOCKS))..number
            } else {
                number..number
            };
            for n in lead_in {
                let earlier = fetch_full_block(&self.provider, n).await?;
                records.extend(self.take(&earlier, sink).await?);
            }
            records.extend(self.take(block, sink).await?);
            Ok(records
                .into_iter()
                .map(|(identifier, payload)| Prepared {
                    identifier,
                    payload,
                })
                .collect())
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

    use alloy::providers::ProviderBuilder;
    use alloy::signers::local::PrivateKeySigner;

    use super::*;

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
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tx1-dataset-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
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
