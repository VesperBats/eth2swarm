//! The transactions of a block range, from a node, for tx1: every body is checked against its
//! header's `transactionsRoot` ([`crate::chain::fetch_verified_block`]) and every hash is
//! computed here from the transaction's EIP-2718 encoding, never taken from the node.

use alloy::eips::eip2718::Encodable2718;
use alloy::primitives::{B256, keccak256};
use alloy::providers::Provider;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

use crate::addr::fetch::{is_retryable, retry_policy};
use crate::chain::{VerifiedBlock, fetch_verified_block};

/// [`fetch_verified_block`], asked again after a transport failure, with addr1's attempts and
/// pauses (`addr::fetch`), so that one dropped connection does not lose a long range.
pub(crate) async fn fetch_with_retry<P: Provider>(
    provider: &P,
    number: u64,
) -> Result<VerifiedBlock> {
    let mut attempt = 1;
    loop {
        match fetch_verified_block(provider, number).await {
            Ok(b) => return Ok(b),
            Err(e) if is_retryable(&e) && attempt < retry_policy(&e, attempt).0 => {
                let (max, pause) = retry_policy(&e, attempt);
                tracing::warn!("block {number}, attempt {attempt}/{max}: {e:#}");
                tokio::time::sleep(pause).await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// One block's transaction hashes, in body order, with the hashes that link it to its
/// neighbours.
#[derive(Debug, Clone)]
pub struct BlockTxs {
    pub number: u64,
    pub hash: B256,
    pub parent_hash: B256,
    pub txs: Vec<B256>,
}

/// A body's transaction hashes in body order: the keccak256 of each transaction's EIP-2718
/// encoding, which the transactions root covers, not the node's `hash` field, which nothing
/// checks.
pub fn tx_hashes(body: &crate::chain::Body) -> Vec<B256> {
    body.transactions
        .iter()
        .map(|tx| keccak256(tx.encoded_2718()))
        .collect()
}

/// Fetches every block in `blocks`, up to `concurrency` in flight, and hands them to `sink` in
/// block order. Each block must be the child of the one before it.
pub async fn fetch_block_txs<P>(
    provider: &P,
    blocks: std::ops::RangeInclusive<u64>,
    concurrency: usize,
    mut sink: impl FnMut(BlockTxs) -> Result<()>,
) -> Result<()>
where
    P: Provider + Clone + 'static,
{
    let concurrency = concurrency.max(1);
    let (mut next_spawn, end) = (*blocks.start(), *blocks.end());
    let mut next_emit = next_spawn;
    let mut waiting: BTreeMap<u64, BlockTxs> = BTreeMap::new();
    let mut prev_hash: Option<B256> = None;
    let mut set = tokio::task::JoinSet::new();
    while next_emit <= end {
        while set.len() < concurrency
            && next_spawn <= end
            && next_spawn - next_emit < 2 * concurrency as u64
        {
            let (p, n) = (provider.clone(), next_spawn);
            set.spawn(async move {
                let b = fetch_with_retry(&p, n).await?;
                anyhow::Ok(BlockTxs {
                    number: n,
                    hash: b.hash,
                    parent_hash: b.header.parent_hash,
                    txs: tx_hashes(&b.body),
                })
            });
            next_spawn += 1;
        }
        let done = set
            .join_next()
            .await
            .expect("a fetch is in flight while blocks remain")
            .context("block fetch task panicked")??;
        waiting.insert(done.number, done);
        while let Some(b) = waiting.remove(&next_emit) {
            if let Some(prev) = prev_hash {
                ensure!(
                    b.parent_hash == prev,
                    "block {}: parent {} is not block {}'s hash {prev} (reorg or mixed sources?)",
                    b.number,
                    b.parent_hash,
                    b.number - 1
                );
            }
            prev_hash = Some(b.hash);
            next_emit += 1;
            sink(b)?;
        }
    }
    Ok(())
}
