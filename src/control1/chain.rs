//! The finalized blocks as the follower needs them: which storage each changed, whom its logs
//! name as an owner, and single slots at a block. From a node with `debug_traceBlockByHash`
//! (Erigon or geth) that still has the state of the blocks asked for.

use std::collections::BTreeMap;
use std::future::Future;

use alloy::primitives::{Address, B256};
use alloy::providers::DynProvider;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::detect::Touched;
use super::ownable;
use super::safe::SINGLETON_SLOT;
use crate::state1::storage_replay::{call, call_unless, word};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub number: u64,
    pub hash: B256,
    pub parent: B256,
    pub timestamp: u64,
}

/// The storage changes of a run of blocks, by contract.
pub type Changes = BTreeMap<Address, Touched>;

/// The owner each contract's last `OwnershipTransferred` in a run of blocks names; `None`: it
/// gave the ownership up.
pub type Transfers = BTreeMap<Address, Option<Address>>;

/// What a contract's `owner()` came to on a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    Owner(Address),
    /// It ended without an address.
    Nothing,
    /// The node did not run it to its end, and why. It says nothing about the contract.
    NotRun(String),
}

pub trait Chain: Sync {
    fn finalized(&self) -> impl Future<Output = Result<u64>> + Send;
    fn block(&self, number: u64) -> impl Future<Output = Result<Block>> + Send;
    fn changes(&self, block: &Block) -> impl Future<Output = Result<Changes>> + Send;
    fn transfers(&self, block: &Block) -> impl Future<Output = Result<Transfers>> + Send;
    /// What `owner()` of `contract` answers at the end of block `at`.
    fn owner(&self, at: B256, contract: Address) -> impl Future<Output = Result<Said>> + Send;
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

    async fn transfers(&self, block: &Block) -> Result<Transfers> {
        let filter = json!([{"blockHash": block.hash, "topics": [ownable::TRANSFERRED]}]);
        let logs = call(&self.0, "eth_getLogs", filter).await?;
        let mut out = Transfers::new();
        for log in logs.as_array().context("logs are not a list")? {
            if let Some((contract, owner)) = transfer(log)? {
                out.insert(contract, owner);
            }
        }
        Ok(out)
    }

    async fn owner(&self, at: B256, contract: Address) -> Result<Said> {
        let data = alloy::hex::encode_prefixed(ownable::OWNER_CALL);
        let params = json!([{"to": contract, "data": data}, {"blockHash": at}]);
        let ends = |code, m: &str| call_failed(code, m) || not_run(m);
        let mut said = call_unless(&self.0, "eth_call", params.clone(), ends).await?;
        if said.as_ref().is_err_and(|(_, m)| timed_out(m)) {
            // A busy node says it of any call: once more.
            said = call_unless(&self.0, "eth_call", params, ends).await?;
        }
        let v = match said {
            Ok(v) => v,
            Err((code, m)) if call_failed(code, &m) => return Ok(Said::Nothing),
            Err((_, m)) => return Ok(Said::NotRun(m)),
        };
        let v = v.as_str().context("a call's output")?;
        let owner = ownable::answer(&alloy::hex::decode(v)?);
        Ok(owner.map_or(Said::Nothing, Said::Owner))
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

/// Whether a node's error to `eth_call` is the code's own end (Erigon's and geth's words).
/// What [`not_run`] names is not.
fn call_failed(code: i64, message: &str) -> bool {
    let m = message.to_lowercase();
    code == 3
        || [
            "execution reverted",
            "invalid opcode: invalid",
            "opcode 0xfe not defined",
            "stack underflow",
            "stack limit reached",
            "invalid jump destination",
            "write protection",
            "return data out of bounds",
        ]
        .iter()
        .any(|w| m.contains(w))
}

/// Whether a node stopped a call at its time limit.
fn timed_out(message: &str) -> bool {
    message
        .to_lowercase()
        .contains("execution aborted (timeout")
}

/// Whether an error of a node says that it did not run the code to its end: its time or gas
/// limit, or an opcode it does not know ([`call_failed`] comes first).
fn not_run(message: &str) -> bool {
    let m = message.to_lowercase();
    timed_out(&m)
        || ["out of gas", "gas uint64 overflow", "invalid opcode"]
            .iter()
            .any(|w| m.contains(w))
}

/// Who an `OwnershipTransferred` log says owns the contract that emitted it, `None` inside
/// for nobody; `None` for a log that does not count ([`ownable::transferred`]).
pub fn transfer(log: &Value) -> Result<Option<(Address, Option<Address>)>> {
    let topics: Vec<B256> = log["topics"]
        .as_array()
        .context("a log without topics")?
        .iter()
        .map(word)
        .collect::<Result<_>>()?;
    let data = alloy::hex::decode(log["data"].as_str().context("a log without data")?)?;
    let Some(new) = ownable::transferred(&topics, &data) else {
        return Ok(None);
    };
    let contract = log["address"]
        .as_str()
        .context("a log without an address")?;
    Ok(Some((
        contract
            .parse()
            .with_context(|| format!("address {contract}"))?,
        Some(new).filter(|a| !a.is_zero()),
    )))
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

    #[tokio::test(start_paused = true)]
    async fn the_last_transfer_of_a_block_counts() {
        let a = Address::repeat_byte;
        let w = |n: u8| a(n).into_word();
        let log = |by: u8, new: B256| {
            json!({"address": a(by), "data": "0x", "logIndex": "0x0",
                   "topics": [ownable::TRANSFERRED, w(9), new]})
        };
        let block = Block {
            number: 1,
            hash: B256::ZERO,
            parent: B256::ZERO,
            timestamp: 0,
        };
        let rpc = Rpc(crate::chain::mocked(&[
            json!([
                log(1, w(2)),
                log(3, w(4)),
                log(1, w(5)),
                log(3, B256::ZERO),
                log(6, B256::repeat_byte(7))
            ]),
            json!(w(5)),
            json!("0x"),
        ]));
        let t = rpc.transfers(&block).await.unwrap();
        assert_eq!(t, [(a(1), Some(a(5))), (a(3), None)].into());
        assert_eq!(
            rpc.owner(B256::ZERO, a(1)).await.unwrap(),
            Said::Owner(a(5))
        );
        assert_eq!(rpc.owner(B256::ZERO, a(3)).await.unwrap(), Said::Nothing);
        assert!(
            rpc.owner(B256::ZERO, a(3)).await.is_err(),
            "no answer at all"
        );
        assert!(call_failed(3, "x") && call_failed(-32000, "execution reverted: no"));
        for m in [
            "execution aborted (timeout = 5s)",
            "out of gas",
            "invalid opcode: opcode 0xc not defined",
        ] {
            assert!(!call_failed(-32000, m) && not_run(m), "{m}");
        }
        // A node that failed once is asked again; what the code did is not.
        let asserter = alloy::transports::mock::Asserter::new();
        asserter.push_failure_msg("bad gateway");
        asserter.push_success(&json!(w(5)));
        asserter.push_failure_msg("invalid opcode: INVALID");
        // At its time limit a node is asked once more.
        asserter.push_failure_msg("execution aborted (timeout = 5s)");
        asserter.push_success(&json!(w(5)));
        asserter.push_failure_msg("execution aborted (timeout = 5s)");
        asserter.push_failure_msg("execution aborted (timeout = 5s)");
        let rpc = Rpc(alloy::providers::Provider::erased(
            alloy::providers::ProviderBuilder::new().connect_mocked_client(asserter),
        ));
        assert_eq!(
            rpc.owner(B256::ZERO, a(1)).await.unwrap(),
            Said::Owner(a(5))
        );
        assert_eq!(rpc.owner(B256::ZERO, a(1)).await.unwrap(), Said::Nothing);
        let said = rpc.owner(B256::ZERO, a(1)).await.unwrap();
        assert_eq!(said, Said::Owner(a(5)));
        let said = rpc.owner(B256::ZERO, a(1)).await.unwrap();
        assert!(matches!(said, Said::NotRun(_)), "{said:?}");
        assert!(rpc.owner(B256::ZERO, a(1)).await.is_err(), "no answer");
        assert!(!call_failed(
            -32000,
            "historical state 0x… is not available"
        ));
    }
}
