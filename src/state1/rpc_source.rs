//! The follower's blocks from our own nodes (never a public endpoint): the headers and the
//! accounts each block changed, as [`super::follow::Source`].
//!
//! - **Headers and finality**: geth.
//! - **What a block changed**: Erigon's `debug_traceBlockByHash` with the prestate tracer
//!   in diff mode (code left out; one block's answer is a few hundred KB): each
//!   transaction's changed nonce, balance, code hash and slots, an account in `pre` and
//!   not in `post` deleted, and so a contract the block created that is gone at its end
//!   ([`mark_vanished`]). Outside its transactions a block pays its withdrawals (from its
//!   body) and writes the system contracts' slots (read at its end,
//!   [`super::storage_replay::block_changes`]).
//! - **Storage roots**: the follower's own storage tries ([`super::storage`]): the
//!   database at the finalized block, and a layer for each block above it, by hash. No
//!   proof from a node is needed, so the follower catches up from any block Erigon holds.
//!
//! An account missed or a wrong value cannot pass unseen: the working copy rebuilds the
//! state root of every block and refuses one that differs from the header's.

use super::follow::{Header, Source};
use super::storage::{Changes, Layer, Store};
use super::storage_replay::{block_changes, call, nonce_of, word};
use super::work::{Edit, Fields};
use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::providers::DynProvider;
use anyhow::{Context, Result, ensure};
use ethswarm_verify::chain::ChainSpec;
use ethswarm_verify::state1::account::EMPTY_CODE;
use futures::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

pub struct RpcSource {
    rt: tokio::runtime::Handle,
    /// Erigon, for the traces and the system contracts' slots.
    trace: DynProvider,
    /// Geth, for the headers and finality.
    headers: DynProvider,
    spec: ChainSpec,
    storage: Store,
    /// The storage layers of the blocks above the database's, by hash: number, parent,
    /// layer.
    layers: HashMap<B256, (u64, B256, Layer)>,
}

fn num(v: &Value, field: &str) -> Result<u64> {
    let s = v[field]
        .as_str()
        .with_context(|| format!("no {field} in {v}"))?;
    Ok(u64::from_str_radix(s.trim_start_matches("0x"), 16)?)
}

fn hash(v: &Value, field: &str) -> Result<B256> {
    v[field]
        .as_str()
        .with_context(|| format!("no {field} in {v}"))?
        .parse()
        .with_context(|| format!("{field} in {v}"))
}

/// The fields each account's transactions changed, from a block's prestate diff trace, in
/// order. Storage roots are left to the storage tries.
pub fn trace_fields(trace: &Value) -> Result<BTreeMap<B256, Fields>> {
    let mut out: BTreeMap<B256, Fields> = BTreeMap::new();
    for tx in trace.as_array().context("a block trace is not a list")? {
        let r = &tx["result"];
        let (pre, post) = (
            r["pre"].as_object().context("a diff without pre")?,
            r["post"].as_object().context("a diff without post")?,
        );
        for a in pre.keys().chain(post.keys()) {
            let key = keccak256(
                a.parse::<Address>()
                    .with_context(|| format!("address {a}"))?,
            );
            let f = out.entry(key).or_default();
            let Some(after) = post.get(a) else {
                // Deleted: whatever it held is gone.
                super::storage_replay::check_deleted(a, &pre[a])?;
                *f = Fields {
                    wipe: true,
                    ..Fields::default()
                };
                continue;
            };
            // Only an account not in `pre`: one there may keep a balance that `post` leaves
            // out (an EIP-7702 delegation paid for by another account).
            if !pre.contains_key(a) && nonce_of(&after["nonce"])? >= 1 {
                // Created by this transaction, so nothing before it counts: also not what an
                // earlier transaction left for a contract Erigon kept in `post` although it
                // self-destructed there ([`mark_vanished`]).
                *f = Fields {
                    wipe: true,
                    ..Fields::default()
                };
            }
            if let Some(n) = after.get("nonce") {
                f.nonce = Some(nonce_of(n)?);
            }
            if let Some(b) = after.get("balance") {
                let b: U256 = b.as_str().context("a balance")?.parse()?;
                f.balance = Some(b);
            }
            if let Some(c) = after.get("codeHash") {
                // Erigon gives zero for no code.
                let c = word(c)?;
                f.code_hash = Some(if c == B256::ZERO { EMPTY_CODE } else { c });
            }
        }
    }
    Ok(out)
}

/// Takes the contracts in `vanished` (created in the block and gone at its end,
/// [`super::storage_replay::block_changes`]) as what is left of them at the block's end,
/// whatever the trace's `post` gave them (Erigon keeps a contract created and
/// self-destructed in one transaction there): no nonce, code or storage, and the balance
/// read at the block's end, withdrawals included. A zero balance removes the account.
pub fn mark_vanished(fields: &mut BTreeMap<B256, Fields>, vanished: &[(Address, U256)]) {
    for (a, balance) in vanished {
        fields.insert(
            keccak256(a),
            Fields {
                wipe: true,
                balance: Some(*balance),
                ..Fields::default()
            },
        );
    }
}

impl RpcSource {
    pub fn new(
        rt: tokio::runtime::Handle,
        trace: DynProvider,
        headers: DynProvider,
        chain: u64,
        storage: Store,
    ) -> Result<Self> {
        // Withdrawals in ether and the system contracts as on mainnet: Gnosis (100) pays
        // withdrawals otherwise, and would fail at its first root check.
        ensure!(
            chain == 1,
            "state1 follow: chain {chain} is not supported, mainnet only"
        );
        let spec = ChainSpec::known(chain)
            .with_context(|| format!("state1 follow: no beacon chain parameters for {chain}"))?;
        Ok(Self {
            rt,
            trace,
            headers,
            spec,
            storage,
            layers: HashMap::new(),
        })
    }

    fn block(&self, tag: Value) -> Result<Value> {
        let b = self.rt.block_on(call(
            &self.headers,
            "eth_getBlockByNumber",
            json!([tag, false]),
        ))?;
        ensure!(b.is_object(), "no block {tag}");
        Ok(b)
    }

    /// The storage layers from the database's block to block `number - 1` (`parent`),
    /// oldest first.
    fn layers_below(&self, number: u64, parent: B256) -> Result<Vec<&Layer>> {
        let (base, base_hash) = self.storage.at()?.context("the storage has no block")?;
        let mut out = vec![];
        let (mut n, mut h) = (number - 1, parent);
        while n > base {
            let (ln, lp, l) = self
                .layers
                .get(&h)
                .with_context(|| format!("state1 follow: no storage of block {n} ({h})"))?;
            ensure!(
                *ln == n,
                "state1 follow: the storage of {h} is of block {ln}"
            );
            out.push(l);
            (n, h) = (n - 1, *lp);
        }
        ensure!(
            n == base && h == base_hash,
            "state1 follow: block {number} is not above the storage's block {base}"
        );
        out.reverse();
        Ok(out)
    }

    /// The storage roots after block `h`: from a new layer over its parent's, or, for the
    /// database's own block (a stop between finalizing the storage and the copy), from
    /// the database.
    fn storage_roots(&mut self, h: &Header, changes: &Changes) -> Result<BTreeMap<B256, B256>> {
        let (base, base_hash) = self.storage.at()?.context("the storage has no block")?;
        if h.number == base {
            ensure!(
                h.hash == base_hash,
                "state1 follow: block {} is not the storage's",
                h.number
            );
            let view = self.storage.view(&[]);
            return changes
                .keys()
                .map(|k| Ok((*k, view.contract_root(k)?)))
                .collect();
        }
        let layer = {
            let below = self.layers_below(h.number, h.parent)?;
            self.storage.view(&below).apply(changes)?
        };
        let roots = layer.roots.clone();
        self.layers.insert(h.hash, (h.number, h.parent, layer));
        Ok(roots)
    }
}

impl Source for RpcSource {
    fn finalized(&mut self) -> Result<u64> {
        num(&self.block(json!("finalized"))?, "number")
    }

    /// The lower of the two nodes' heads, so that both hold the block.
    fn head(&mut self) -> Result<u64> {
        let g = self
            .rt
            .block_on(call(&self.headers, "eth_blockNumber", json!([])))?;
        let e = self
            .rt
            .block_on(call(&self.trace, "eth_blockNumber", json!([])))?;
        let n = |v: &Value| -> Result<u64> {
            Ok(u64::from_str_radix(
                v.as_str()
                    .context("a block number")?
                    .trim_start_matches("0x"),
                16,
            )?)
        };
        Ok(n(&g)?.min(n(&e)?))
    }

    fn header(&mut self, number: u64) -> Result<Header> {
        let b = self.block(json!(format!("{number:#x}")))?;
        let timestamp = num(&b, "timestamp")?;
        Ok(Header {
            number: num(&b, "number")?,
            hash: hash(&b, "hash")?,
            parent: hash(&b, "parentHash")?,
            state_root: hash(&b, "stateRoot")?,
            slot: self
                .spec
                .slot_at(timestamp)
                .context("a block before the beacon chain")?,
        })
    }

    fn changes(&mut self, h: &Header) -> Result<Vec<(B256, Edit)>> {
        let (trace, headers, at, n) = (self.trace.clone(), self.headers.clone(), h.hash, h.number);
        let (b, (t, storage, _), vanished) = self.rt.block_on(async move {
            let b = call(&headers, "eth_getBlockByHash", json!([at, false])).await?;
            ensure!(hash(&b, "hash")? == at, "geth has no block {at}");
            let ts = num(&b, "timestamp")?;
            // By hash on Erigon too: a node on another fork fails here.
            let changes = block_changes(&trace, n, at, ts).await?;
            // What is left of each contract gone by the block's end: its balance there.
            let trace = &trace;
            let vanished: Vec<(Address, U256)> = futures::stream::iter(changes.2.iter().copied())
                .map(|a| async move {
                    let v = call(trace, "eth_getBalance", json!([a, {"blockHash": at}])).await?;
                    let b: U256 = v.as_str().context("a balance")?.parse()?;
                    Ok::<_, anyhow::Error>((a, b))
                })
                .buffered(8)
                .try_collect()
                .await?;
            Ok::<_, anyhow::Error>((b, changes, vanished))
        })?;
        let mut fields = trace_fields(&t)?;
        for (k, root) in self.storage_roots(h, &storage)? {
            fields.entry(k).or_default().storage_root = Some(root);
        }
        for w in b["withdrawals"].as_array().into_iter().flatten() {
            let a: Address = w["address"].as_str().context("a withdrawal")?.parse()?;
            let gwei = num(w, "amount")?;
            fields.entry(keccak256(a)).or_default().add +=
                U256::from(gwei) * U256::from(1_000_000_000u64);
        }
        // Last: the balances read at the block's end hold its withdrawals already.
        mark_vanished(&mut fields, &vanished);
        Ok(fields
            .into_iter()
            .map(|(k, f)| (k, Edit::Fields(f)))
            .collect())
    }

    /// Writes the block's storage layer into the database; the layers it leaves behind
    /// (other forks) are dropped.
    fn finalize(&mut self, number: u64, hash: B256) -> Result<()> {
        match self.layers.remove(&hash) {
            Some((n, _, layer)) => {
                ensure!(
                    n == number,
                    "state1 follow: the storage of {hash} is of block {n}"
                );
                self.storage.commit_block(&layer, number, hash)?;
            }
            // Written before a stop.
            None => ensure!(
                self.storage.at()? == Some((number, hash)),
                "state1 follow: no storage of the final block {number}"
            ),
        }
        self.layers.retain(|_, (n, _, _)| *n > number);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocks_changes_read_the_balance_left_to_a_vanished_contract() {
        let dir = std::env::temp_dir().join(format!("e2s-rpcvanish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hash = B256::repeat_byte(7);
        let storage = Store::open(&dir.join("s.redb"), 1 << 24).unwrap();
        storage
            .commit_block(&storage.view(&[]).apply(&Changes::new()).unwrap(), 7, hash)
            .unwrap();
        let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
        let code = "0xe61c8bfa9fe203356df44cebf4bef5906f9131d54aaeaf64251a083a5fbc7af7";
        let gone = "0x1047f735bd66a19689e78a710a2fa5de4cadf0ef";
        let kept = "0x3d2d6a2fb6c186f2fc45e496606719c1e1b729eb";
        let trace = json!([{"txHash": "0x01", "result": {"pre": {}, "post": {
            gone: {"codeHash": code, "nonce": 1, "balance": "0x5", "storage": {zero: code}},
            kept: {"codeHash": code, "nonce": 1}}}}]);
        // Erigon: the trace, each new account's nonce at the end (address order), the
        // system calls' eleven slots, then the vanished contract's balance there. The mock
        // answers in the order requests are sent, and `buffered` sends them in order.
        let mut answers = vec![trace, json!("0x0"), json!("0x1")];
        answers.extend(std::iter::repeat_n(json!(zero), 11));
        answers.push(json!("0x9"));
        let erigon = crate::chain::mocked(&answers);
        let geth = crate::chain::mocked(&[json!({
            "hash": hash, "number": "0x7", "timestamp": "0x6553f100",
            "withdrawals": [{"address": gone, "amount": "0x1"}]})]);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut source = RpcSource::new(rt.handle().clone(), erigon, geth, 1, storage).unwrap();
        let h = Header {
            number: 7,
            hash,
            parent: B256::ZERO,
            state_root: B256::ZERO,
            slot: 0,
        };
        let edits: BTreeMap<B256, Edit> = source.changes(&h).unwrap().into_iter().collect();
        let k = |a: &str| keccak256(a.parse::<Address>().unwrap());
        // Gone: what is left is the balance read at the end, withdrawal included once.
        assert_eq!(
            edits[&k(gone)],
            Edit::Fields(Fields {
                wipe: true,
                balance: Some(U256::from(9)),
                ..Fields::default()
            })
        );
        let Edit::Fields(f) = &edits[&k(kept)] else {
            panic!("fields")
        };
        assert_eq!(f.nonce, Some(1));
        drop(source);
        drop(rt);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_contract_gone_by_the_blocks_end_is_deleted_whatever_post_says() {
        let code = "0xe61c8bfa9fe203356df44cebf4bef5906f9131d54aaeaf64251a083a5fbc7af7";
        let gone = "0x1047f735bd66a19689e78a710a2fa5de4cadf0ef";
        let t = json!([{"txHash": "0x01", "result": {
            "pre": {}, "post": {gone: {"codeHash": code, "nonce": 1}}}}]);
        let mut f = trace_fields(&t).unwrap();
        let k = keccak256(gone.parse::<Address>().unwrap());
        assert_eq!(f[&k].nonce, Some(1));
        mark_vanished(&mut f, &[(gone.parse().unwrap(), U256::ZERO)]);
        assert_eq!(
            f[&k],
            Fields {
                wipe: true,
                balance: Some(U256::ZERO),
                ..Fields::default()
            }
        );
        // Created again by a later transaction, without value: nothing of the first is left.
        let t = json!([
            {"txHash": "0x01", "result": {"pre": {},
                "post": {gone: {"codeHash": code, "nonce": 1, "balance": "0x5"}}}},
            {"txHash": "0x02", "result": {"pre": {},
                "post": {gone: {"codeHash": code, "nonce": 2}}}}
        ]);
        assert_eq!(
            trace_fields(&t).unwrap()[&k],
            Fields {
                wipe: true,
                nonce: Some(2),
                code_hash: Some(code.parse().unwrap()),
                ..Fields::default()
            }
        );
        // Paid by an earlier transaction, then given its nonce: in that one's pre, so not
        // reset, and the balance `post` leaves out is kept (unlike the storage side's
        // `is_new`, which also takes such an account as new).
        let paid = json!([
            {"txHash": "0x01", "result": {"pre": {}, "post": {gone: {"balance": "0x5"}}}},
            {"txHash": "0x02", "result": {"pre": {gone: {"balance": "0x5"}},
                "post": {gone: {"codeHash": code, "nonce": 1}}}}
        ]);
        let p = &trace_fields(&paid).unwrap()[&k];
        assert!(!p.wipe);
        assert_eq!(p.balance, Some(U256::from(5)));
        assert_eq!(p.nonce, Some(1));
        // Paid later in the block: an account with that balance and nothing else.
        mark_vanished(&mut f, &[(gone.parse().unwrap(), U256::from(9))]);
        assert_eq!(f[&k].balance, Some(U256::from(9)));
        assert!(f[&k].wipe && f[&k].nonce.is_none() && f[&k].code_hash.is_none());
    }

    #[test]
    fn a_trace_gives_each_accounts_last_fields_and_deletions() {
        let a = "0x0668c9bf6a6936b9eb5a19f61c663070beff2f9b";
        let b = "0xc9f30372aaac51e655903de97d08a14df3cde889";
        let t = json!([
            {"txHash": "0x01", "result": {
                "pre": {a: {"balance": "0x1", "nonce": 2}, b: {"balance": "0x5"}},
                "post": {a: {"balance": "0x2", "nonce": 3,
                             "codeHash": "0x0000000000000000000000000000000000000000000000000000000000000000"}}}},
            {"txHash": "0x02", "result": {"pre": {a: {"balance": "0x2"}}, "post": {a: {"balance": "0x7"}}}}
        ]);
        let f = trace_fields(&t).unwrap();
        let ka = keccak256(a.parse::<Address>().unwrap());
        let kb = keccak256(b.parse::<Address>().unwrap());
        assert_eq!(
            f[&ka],
            Fields {
                nonce: Some(3),
                balance: Some(U256::from(7)),
                code_hash: Some(EMPTY_CODE),
                ..Fields::default()
            }
        );
        assert!(f[&kb].wipe);
        assert!(trace_fields(&json!([{"txHash": "0x03", "result": {}}])).is_err());
    }
}
