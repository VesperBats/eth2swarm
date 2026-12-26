//! The finalized blocks as the follower needs them: which storage each changed, and single
//! slots at a block. From a node with `debug_traceBlockByHash` (Erigon or geth) that still
//! has the state of the blocks asked for.

use std::collections::BTreeMap;
use std::future::Future;

use alloy::primitives::{Address, B256};
use alloy::providers::DynProvider;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::detect::Touched;
use super::safe::SINGLETON_SLOT;
use crate::state1::storage_replay::{call, word};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub number: u64,
    pub hash: B256,
    pub parent: B256,
    pub timestamp: u64,
}

/// The storage changes of a run of blocks, by contract.
pub type Changes = BTreeMap<Address, Touched>;

pub trait Chain: Sync {
    fn finalized(&self) -> impl Future<Output = Result<u64>> + Send;
    fn block(&self, number: u64) -> impl Future<Output = Result<Block>> + Send;
    fn changes(&self, block: &Block) -> impl Future<Output = Result<Changes>> + Send;
    /// Slot `slot` of `contract` at the end of block `at` (its hash).
    fn slot(
        &self,
        at: B256,
        contract: Address,
        slot: B256,
    ) -> impl Future<Output = Result<B256>> + Send;
}

pub struct Rpc(pub DynProvider);

fn number(v: &Value) -> Result<u64> {
    let s = v.as_str().with_context(|| format!("not a number: {v}"))?;
    u64::from_str_radix(s.trim_start_matches("0x"), 16).with_context(|| format!("a number: {s}"))
}

impl Rpc {
    pub async fn latest(&self) -> Result<Block> {
        self.header(json!("latest")).await
    }

    async fn header(&self, tag: Value) -> Result<Block> {
        let b = call(&self.0, "eth_getBlockByNumber", json!([tag, false])).await?;
        ensure!(b.is_object(), "the node has no block {tag}");
        Ok(Block {
            number: number(&b["number"])?,
            hash: word(&b["hash"])?,
            parent: word(&b["parentHash"])?,
            timestamp: number(&b["timestamp"])?,
        })
    }
}

impl Chain for Rpc {
    async fn finalized(&self) -> Result<u64> {
        Ok(self.header(json!("finalized")).await?.number)
    }

    async fn block(&self, n: u64) -> Result<Block> {
        let b = self.header(json!(format!("{n:#x}"))).await?;
        ensure!(b.number == n, "asked for block {n}, got {}", b.number);
        Ok(b)
    }

    async fn changes(&self, block: &Block) -> Result<Changes> {
        let trace = call(
            &self.0,
            "debug_traceBlockByHash",
            json!([block.hash, {"tracer": "prestateTracer",
                                "tracerConfig": {"diffMode": true, "disableCode": true}}]),
        )
        .await?;
        trace_changes(&trace).with_context(|| format!("the trace of block {}", block.number))
    }

    async fn slot(&self, at: B256, contract: Address, slot: B256) -> Result<B256> {
        word(
            &call(
                &self.0,
                "eth_getStorageAt",
                json!([contract, slot, {"blockHash": at}]),
            )
            .await?,
        )
    }
}

/// The storage a block's transactions changed, from their `prestateTracer` diffs: a slot set
/// to zero is in `pre` alone, a deleted account in `pre` alone. What the block's system calls
/// write is in no diff; those contracts are of no kind the index knows.
pub fn trace_changes(trace: &Value) -> Result<Changes> {
    let mut out = Changes::new();
    for tx in trace.as_array().context("a block trace is not a list")? {
        let r = &tx["result"];
        let side = |k: &str| {
            r[k].as_object()
                .with_context(|| format!("a diff without {k}"))
        };
        let (pre, post) = (side("pre")?, side("post")?);
        for (account, v, after) in pre
            .iter()
            .map(|(a, v)| (a, v, false))
            .chain(post.iter().map(|(a, v)| (a, v, true)))
        {
            let gone = !after && !post.contains_key(account);
            let slots = v["storage"].as_object().filter(|s| !s.is_empty());
            if !gone && slots.is_none() {
                continue;
            }
            let a: Address = account
                .parse()
                .with_context(|| format!("address {account}"))?;
            let t = out.entry(a).or_default();
            t.gone |= gone;
            for (slot, value) in slots.into_iter().flatten() {
                let slot = word(&json!(slot))?;
                t.slots.insert(slot);
                if after && slot == SINGLETON_SLOT {
                    t.slot0.insert(word(value)?);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::U256;

    #[test]
    fn a_trace_gives_slots_set_and_cleared_and_deleted_accounts() {
        let w = |n: u64| B256::from(U256::from(n));
        let a = |n: u8| format!("0x{}", format!("{n:02x}").repeat(20));
        let trace = json!([
            {"result": {
                "pre": {a(1): {"balance": "0x1", "storage": {"0x0000000000000000000000000000000000000000000000000000000000000005": "0x07"}},
                        a(2): {"nonce": 1}},
                "post": {a(1): {"storage": {w(0).to_string(): w(9).to_string()}},
                         a(3): {"balance": "0x5"}}}},
            {"result": {"pre": {}, "post": {a(1): {"storage": {w(0).to_string(): w(8).to_string()}}}}}
        ]);
        let c = trace_changes(&trace).unwrap();
        assert_eq!(c.len(), 2, "a balance alone is no change: {c:?}");
        let one = &c[&Address::repeat_byte(1)];
        assert_eq!(one.slots, [w(0), w(5)].into());
        assert_eq!(one.slot0, [w(8), w(9)].into());
        assert!(!one.gone);
        assert!(c[&Address::repeat_byte(2)].gone);
        assert!(trace_changes(&json!([{"error": "x"}])).is_err());
    }

    #[tokio::test]
    async fn the_node_is_asked_by_block_hash() {
        let block = json!({"number": "0x40", "hash": B256::repeat_byte(1),
                           "parentHash": B256::repeat_byte(2), "timestamp": "0x10"});
        let rpc = Rpc(crate::chain::mocked(&[
            block.clone(),
            json!([]),
            json!("0x0000000000000000000000000000000000000000000000000000000000000001"),
            block,
        ]));
        let b = rpc.block(64).await.unwrap();
        assert_eq!((b.number, b.timestamp), (64, 16));
        assert!(rpc.changes(&b).await.unwrap().is_empty());
        let v = rpc.slot(b.hash, Address::ZERO, B256::ZERO).await.unwrap();
        assert_eq!(v, B256::from(U256::from(1)));
        assert!(rpc.block(65).await.is_err(), "another block than asked");
    }
}
