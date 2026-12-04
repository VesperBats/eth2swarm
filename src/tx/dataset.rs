//! tx1 as a dataset of the explorer follower (`crate::follow`): the follower hands it every
//! block from [`TxIndex::resume_from`]; the index logs the block's transaction hashes and, on
//! the last block of a unit, publishes the unit's slice and returns its head (and for the
//! first unit the origin) as records to write ahead. Merges are built from the index's own
//! entry log in its work directory, never from the node.

use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::layout::origin_id;
use super::publish::{Options, TxIndex, TxState};
use crate::addr::layout::HeadRecord;
use crate::follow::{Block, BoxFuture, Dataset, OpenDataset, Prepared};
use crate::sink::Sink;
use crate::swarm::soc;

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

pub struct Tx1 {
    chain_id: u64,
    owner: Address,
    index: TxIndex,
}

impl Tx1 {
    /// Opens tx1 for the follower: a new index from the unit of the window's first block, or
    /// the one its saved state describes.
    pub async fn open<P: Provider>(o: OpenDataset<'_, P>) -> Result<Self> {
        let owner = o.signer.address();
        let saved: Option<Saved> = match o.saved {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(serde_json::from_value(v).context("reading tx1's saved state")?),
        };
        match &saved {
            Some(s) => ensure!(
                s.chain_id == o.chain_id && s.owner == owner,
                "tx1's saved index is for chain {}, owner {}; this run is for chain {}, owner {owner}",
                s.chain_id,
                s.owner,
                o.chain_id
            ),
            None => {
                if let Some(bee) = o.bee {
                    refuse_published_origin(bee, o.chain_id, owner).await?;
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
            chain_id: o.chain_id,
            owner,
            index,
        })
    }
}

/// A new index must not reuse a key that published one already: its origin is write-once.
/// Best effort, as addr-import's: Bee answers a missing chunk and a failed retrieval alike, so
/// only finding the origin is conclusive.
async fn refuse_published_origin(
    bee: &crate::swarm::bee::Bee,
    chain_id: u64,
    owner: Address,
) -> Result<()> {
    let address = soc::soc_address(&origin_id(chain_id), &owner);
    match bee.get_chunk(&address).await {
        Ok(raw) => {
            let what =
                match soc::verify(&raw, &address, &owner).and_then(|p| HeadRecord::decode(&p)) {
                    Ok(origin) => format!("origin at {} units", origin.units),
                    Err(e) => format!("an origin this version cannot read: {e:#}"),
                };
            bail!(
                "owner {owner} already published a tx1 index on chain {chain_id} ({what}); \
                 restore the follower's state directory instead of starting over, or use another \
                 key"
            )
        }
        Err(e) => {
            tracing::warn!(
                "no tx1 origin found for owner {owner} on chain {chain_id}, starting a new index \
                 ({e:#})"
            );
            Ok(())
        }
    }
}

impl Dataset for Tx1 {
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
            let b = &block.block;
            // The body was checked against the header's transactions root; each hash is the
            // keccak256 of the transaction's EIP-2718 encoding.
            let txs: Vec<B256> = b.body.transactions.iter().map(|t| *t.tx_hash()).collect();
            let records = self
                .index
                .block(
                    b.header.number,
                    b.hash,
                    b.header.parent_hash,
                    b.header.timestamp,
                    &txs,
                    sink,
                )
                .await?;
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
