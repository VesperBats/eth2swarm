//! The object of an lc1 postage record (kind 31, [docs/lc1-postage.md](../../../../docs/lc1-postage.md)):
//! storage slots of one contract, proven against the state root of a finalized execution
//! block, and the finality update that finalizes that block.
//!
//! Layout, integers big-endian:
//!
//! | Field | Size | Meaning |
//! |---|---|---|
//! | `update_length` | 4 | length of the next field |
//! | `finality_update` | `update_length` | SSZ `LightClientFinalityUpdate` |
//! | `header_length` | 4 | length of the next field |
//! | `header` | `header_length` | RLP of the finalized execution block's header |
//! | `contract` | 20 | the contract whose storage is proven |
//! | `node_count` | 2 | trie nodes that follow |
//! | `nodes` | | each `length (2) ‖ RLP`, every node once |
//! | `account_path` | | `count (1) ‖ index (2) · count`: the account proof, root first |
//! | `slot_count` | 2 | slots that follow |
//! | `slots` | | each `slot (32) ‖ count (1) ‖ index (2) · count`, the storage proof |
//!
//! A path lists the nodes of `nodes` in the order `eth_getProof` returns them; nodes
//! shared by several proofs are stored once. This module encodes, decodes and checks the
//! trie proofs against a block hash; that the finality update verifies, and finalizes
//! that block, is the light-client verifier's part.

use alloy_consensus::Header;
use alloy_primitives::{Address, B256, U256, keccak256};
use alloy_rlp::Decodable;
use anyhow::{Context, Result, ensure};

use crate::format::Reader;
use crate::state1::account::Account;
use crate::state1::{rlp, trie};

/// PostageStamp on Gnosis Chain, the contract Bee 2.x uses (docs/explorer-funding.md).
pub const POSTAGE_STAMP: Address =
    alloy_primitives::address!("45a1502382541cd610cc9068e88727426b696293");

/// The most trie nodes a record holds, and the most slots: a reader checks the counts
/// before it allocates.
pub const NODES_MAX: usize = 4096;
pub const SLOTS_MAX: usize = 1024;
/// Nodes on one path: a key has 64 nibbles, so a valid proof has at most 65.
const PATH_MAX: usize = 65;

/// A kind-31 object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageProof {
    pub finality_update: Vec<u8>,
    /// RLP of the execution block header whose hash the finalized header names.
    pub header: Vec<u8>,
    pub contract: Address,
    pub nodes: Vec<Vec<u8>>,
    pub account_path: Vec<u16>,
    pub slots: Vec<(B256, Vec<u16>)>,
}

/// What a [`StorageProof`] proves, once its block hash is the finalized one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenStorage {
    pub block_number: u64,
    pub block_hash: B256,
    pub timestamp: u64,
    pub contract: Address,
    /// The slots in the record's order with their values (0 for a slot the proof shows
    /// absent).
    pub slots: Vec<(B256, U256)>,
}

impl ProvenStorage {
    /// The value of `slot`, if the record proves it.
    pub fn get(&self, slot: &B256) -> Option<U256> {
        self.slots.iter().find(|(s, _)| s == slot).map(|(_, v)| *v)
    }
}

impl StorageProof {
    /// Builds the object from `eth_getProof`'s answer: `account_proof` and, per slot, its
    /// proof, both as RLP nodes root first. Nodes are stored once.
    pub fn build(
        finality_update: Vec<u8>,
        header: Vec<u8>,
        contract: Address,
        account_proof: &[Vec<u8>],
        storage_proofs: &[(B256, Vec<Vec<u8>>)],
    ) -> Result<Self> {
        let mut nodes: Vec<Vec<u8>> = Vec::new();
        let mut index = std::collections::HashMap::<B256, u16>::new();
        let mut path_of = |proof: &[Vec<u8>]| -> Result<Vec<u16>> {
            ensure!(proof.len() <= PATH_MAX, "a proof of {} nodes", proof.len());
            proof
                .iter()
                .map(|n| {
                    let h = keccak256(n);
                    if let Some(i) = index.get(&h) {
                        return Ok(*i);
                    }
                    ensure!(nodes.len() < NODES_MAX, "more than {NODES_MAX} trie nodes");
                    ensure!(
                        n.len() <= u16::MAX as usize,
                        "a trie node of {} bytes",
                        n.len()
                    );
                    let i = nodes.len() as u16;
                    nodes.push(n.clone());
                    index.insert(h, i);
                    Ok(i)
                })
                .collect()
        };
        let account_path = path_of(account_proof)?;
        let slots = storage_proofs
            .iter()
            .map(|(slot, proof)| Ok((*slot, path_of(proof)?)))
            .collect::<Result<Vec<_>>>()?;
        ensure!(slots.len() <= SLOTS_MAX, "more than {SLOTS_MAX} slots");
        Ok(StorageProof {
            finality_update,
            header,
            contract,
            nodes,
            account_path,
            slots,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(!self.finality_update.is_empty(), "no finality update");
        ensure!(!self.header.is_empty(), "no execution header");
        ensure!(
            self.nodes.len() <= NODES_MAX,
            "{} trie nodes",
            self.nodes.len()
        );
        ensure!(self.slots.len() <= SLOTS_MAX, "{} slots", self.slots.len());
        let mut out = Vec::new();
        out.extend_from_slice(&u32::try_from(self.finality_update.len())?.to_be_bytes());
        out.extend_from_slice(&self.finality_update);
        out.extend_from_slice(&u32::try_from(self.header.len())?.to_be_bytes());
        out.extend_from_slice(&self.header);
        out.extend_from_slice(self.contract.as_slice());
        out.extend_from_slice(&(self.nodes.len() as u16).to_be_bytes());
        for n in &self.nodes {
            ensure!(!n.is_empty(), "an empty trie node");
            out.extend_from_slice(&u16::try_from(n.len())?.to_be_bytes());
            out.extend_from_slice(n);
        }
        let path = |out: &mut Vec<u8>, p: &[u16]| -> Result<()> {
            ensure!(p.len() <= PATH_MAX, "a path of {} nodes", p.len());
            out.push(p.len() as u8);
            for i in p {
                ensure!(
                    (*i as usize) < self.nodes.len(),
                    "path index {i} out of range"
                );
                out.extend_from_slice(&i.to_be_bytes());
            }
            Ok(())
        };
        path(&mut out, &self.account_path)?;
        out.extend_from_slice(&(self.slots.len() as u16).to_be_bytes());
        for (slot, p) in &self.slots {
            out.extend_from_slice(slot.as_slice());
            path(&mut out, p)?;
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader(buf);
        let n = r.u32()? as usize;
        let finality_update = r.take(n)?.to_vec();
        ensure!(
            !finality_update.is_empty(),
            "postage record without a finality update"
        );
        let n = r.u32()? as usize;
        let header = r.take(n)?.to_vec();
        ensure!(
            !header.is_empty(),
            "postage record without an execution header"
        );
        let contract = Address::from_slice(r.take(20)?);
        let count = r.u16()? as usize;
        ensure!(count <= NODES_MAX, "{count} trie nodes");
        let mut nodes = Vec::with_capacity(count);
        for _ in 0..count {
            let n = r.u16()? as usize;
            ensure!(n > 0, "an empty trie node");
            nodes.push(r.take(n)?.to_vec());
        }
        let path = |r: &mut Reader| -> Result<Vec<u16>> {
            let n = r.u8()? as usize;
            ensure!(n <= PATH_MAX, "a path of {n} nodes");
            (0..n)
                .map(|_| {
                    let i = r.u16()?;
                    ensure!((i as usize) < count, "path index {i} of {count} nodes");
                    Ok(i)
                })
                .collect()
        };
        let account_path = path(&mut r)?;
        let slot_count = r.u16()? as usize;
        ensure!(slot_count <= SLOTS_MAX, "{slot_count} slots");
        let mut slots = Vec::with_capacity(slot_count);
        for _ in 0..slot_count {
            let slot = r.hash()?;
            slots.push((slot, path(&mut r)?));
        }
        ensure!(r.0.is_empty(), "{} bytes after the slots", r.0.len());
        Ok(StorageProof {
            finality_update,
            header,
            contract,
            nodes,
            account_path,
            slots,
        })
    }

    fn path(&self, p: &[u16]) -> Vec<Vec<u8>> {
        p.iter().map(|i| self.nodes[*i as usize].clone()).collect()
    }

    /// Checks the proofs against the execution block `block_hash` (the finalized header's,
    /// from a verified finality update): the header hashes to it, the account proof reaches
    /// its state root, and each slot's proof the account's storage root.
    pub fn check(&self, block_hash: B256) -> Result<ProvenStorage> {
        ensure!(
            keccak256(&self.header) == block_hash,
            "the execution header is not block {block_hash}"
        );
        let header = Header::decode(&mut self.header.as_slice())
            .map_err(|e| anyhow::anyhow!("the execution header does not decode: {e}"))?;
        let account = trie::walk_proof(
            header.state_root,
            &keccak256(self.contract),
            &self.path(&self.account_path),
        )
        .context("the account proof")?
        .with_context(|| format!("{} is not in the state", self.contract))?;
        let account = Account::from_full(&account).context("the contract's account")?;
        let slots = self
            .slots
            .iter()
            .map(|(slot, p)| {
                let value = trie::walk_proof(account.storage_root, &keccak256(slot), &self.path(p))
                    .with_context(|| format!("the proof of slot {slot}"))?;
                let value = match value {
                    None => U256::ZERO,
                    Some(v) => U256::from_be_slice(rlp::as_uint(&v, 32)?),
                };
                Ok((*slot, value))
            })
            .collect::<Result<_>>()?;
        Ok(ProvenStorage {
            block_number: header.number,
            block_hash,
            timestamp: header.timestamp,
            contract: self.contract,
            slots,
        })
    }
}

/// PostageStamp's storage (storage-incentives v0.9.4, checked against the live contract on
/// 2026-12-09): `_paused` (bool), `bzzToken` and `minimumBucketDepth` packed in slot 1;
/// `batches` the mapping at slot 2; `totalOutPayment` slot 5; `lastPrice`,
/// `minimumValidityBlocks` and `lastUpdatedBlock` (uint64 each, from the low end) in slot 9.
pub mod stamp {
    use super::*;

    pub const SLOT_PAUSED: u64 = 1;
    pub const SLOT_BATCHES: u64 = 2;
    pub const SLOT_TOTAL_OUT: u64 = 5;
    pub const SLOT_PRICE: u64 = 9;

    pub fn slot(n: u64) -> B256 {
        B256::from(U256::from(n))
    }

    /// The first of a batch's three slots: `owner`, `depth`, `bucketDepth` and
    /// `immutableFlag` packed; `normalisedBalance` follows, then `lastUpdatedBlockNumber`.
    pub fn batch_slot(id: &B256) -> U256 {
        let mut pre = [0u8; 64];
        pre[..32].copy_from_slice(id.as_slice());
        pre[32..].copy_from_slice(slot(SLOT_BATCHES).as_slice());
        U256::from_be_bytes(keccak256(pre).0)
    }

    /// The slots a record proves for `batches`: the globals, then two per batch.
    pub fn slots(batches: &[B256]) -> Vec<B256> {
        let mut out = vec![slot(SLOT_PAUSED), slot(SLOT_TOTAL_OUT), slot(SLOT_PRICE)];
        for id in batches {
            let base = batch_slot(id);
            out.push(B256::from(base));
            out.push(B256::from(base + U256::from(1)));
        }
        out
    }

    /// One batch as of the proven block.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Batch {
        pub id: B256,
        /// Zero once the contract removed the batch (expired).
        pub owner: Address,
        pub depth: u8,
        pub immutable: bool,
        pub normalised_balance: U256,
        /// `normalisedBalance − currentTotalOutPayment()`, 0 once that is not above it:
        /// the contract's `remainingBalance`, per chunk.
        pub remaining: U256,
    }

    /// The contract's state that the funding display needs, as of the proven block.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Funding {
        pub block_number: u64,
        pub timestamp: u64,
        pub paused: bool,
        pub last_price: u64,
        pub total_out_payment: U256,
        pub batches: Vec<Batch>,
    }

    /// Whether `p` proves batch `id`'s slots (a publisher's record proves the batches it
    /// was told to, which may lag a release's list).
    pub fn proves(p: &ProvenStorage, id: &B256) -> bool {
        let base = batch_slot(id);
        [base, base + U256::from(1)]
            .iter()
            .all(|s| p.get(&B256::from(*s)).is_some())
    }

    /// Reads [`Funding`] from proven storage of PostageStamp. Every slot it needs must be
    /// in the record: a batch it does not prove is an error, not an expired batch.
    pub fn funding(p: &ProvenStorage, batches: &[B256]) -> Result<Funding> {
        ensure!(
            p.contract == POSTAGE_STAMP,
            "the record proves {}, not PostageStamp",
            p.contract
        );
        let get = |s: B256| p.get(&s).with_context(|| format!("slot {s} is not proven"));
        let packed = get(slot(SLOT_PRICE))?;
        let word = |v: U256, i: usize| -> u64 { v.as_limbs()[i] };
        let last_price = word(packed, 0);
        let last_updated = word(packed, 2);
        let total = get(slot(SLOT_TOTAL_OUT))?;
        // currentTotalOutPayment() at the proven block.
        let blocks = p
            .block_number
            .checked_sub(last_updated)
            .context("PostageStamp was updated after the proven block")?;
        let total_out_payment = total + U256::from(last_price) * U256::from(blocks);
        let paused = get(slot(SLOT_PAUSED))? & U256::from(0xff) != U256::ZERO;
        let batches = batches
            .iter()
            .map(|id| {
                let base = batch_slot(id);
                let first = get(B256::from(base))?;
                let balance = get(B256::from(base + U256::from(1)))?;
                let b = first.to_be_bytes::<32>();
                // From the low end: owner (20), depth (1), bucketDepth (1), immutable (1).
                Ok(Batch {
                    id: *id,
                    owner: Address::from_slice(&b[12..32]),
                    depth: b[11],
                    immutable: b[9] != 0,
                    normalised_balance: balance,
                    remaining: balance.saturating_sub(total_out_payment),
                })
            })
            .collect::<Result<_>>()?;
        Ok(Funding {
            block_number: p.block_number,
            timestamp: p.timestamp,
            paused,
            last_price,
            total_out_payment,
            batches,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::stamp::*;
    use super::*;
    use serde_json::Value;

    /// Gnosis Chain block 49,690,831: PostageStamp's proof as the nuc's Erigon served it,
    /// and what the contract's own getters answered at that block.
    fn fixture() -> Value {
        let path = format!(
            "{}/../../testdata/lc1/postage-gnosis-49690831.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn hex(v: &Value) -> Vec<u8> {
        alloy_primitives::hex::decode(v.as_str().unwrap()).unwrap()
    }

    fn proof(f: &Value) -> StorageProof {
        let nodes = |v: &Value| v.as_array().unwrap().iter().map(hex).collect::<Vec<_>>();
        let storage: Vec<(B256, Vec<Vec<u8>>)> = f["storageProof"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["key"].as_str().unwrap().parse().unwrap(),
                    nodes(&s["proof"]),
                )
            })
            .collect();
        StorageProof::build(
            vec![1, 2, 3],
            hex(&f["rawHeader"]),
            POSTAGE_STAMP,
            &nodes(&f["accountProof"]),
            &storage,
        )
        .unwrap()
    }

    fn batches(f: &Value) -> Vec<B256> {
        f["batches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b.as_str().unwrap().parse().unwrap())
            .collect()
    }

    #[test]
    fn the_slots_are_the_ones_erigon_proved() {
        let f = fixture();
        let keys: Vec<B256> = f["storageProof"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["key"].as_str().unwrap().parse().unwrap())
            .collect();
        assert_eq!(slots(&batches(&f)), keys);
    }

    #[test]
    fn proves_what_the_contract_answers() {
        let f = fixture();
        let p = proof(&f);
        let hash: B256 = f["hash"].as_str().unwrap().parse().unwrap();
        let proven = p.check(hash).unwrap();
        assert_eq!(proven.block_number, f["block"].as_u64().unwrap());
        let funding = funding(&proven, &batches(&f)).unwrap();
        let word = |v: &Value| U256::from_be_slice(&hex(v));
        assert_eq!(U256::from(funding.last_price), word(&f["lastPrice"]));
        assert_eq!(
            funding.total_out_payment,
            word(&f["currentTotalOutPayment"])
        );
        assert!(!funding.paused);
        for b in &funding.batches {
            match &f["remaining"][alloy_primitives::hex::encode(b.id)] {
                // remainingBalance reverts for a batch that does not exist.
                Value::Null => assert_eq!(b.owner, Address::ZERO),
                v => {
                    assert_ne!(b.owner, Address::ZERO);
                    assert!(b.immutable);
                    assert!(b.depth >= 17);
                    assert_eq!(b.remaining, word(v), "batch {}", b.id);
                }
            }
        }
        // Shared nodes are stored once.
        let all: usize = f["accountProof"].as_array().unwrap().len()
            + f["storageProof"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["proof"].as_array().unwrap().len())
                .sum::<usize>();
        assert!(p.nodes.len() < all);
    }

    #[test]
    fn round_trips_and_refuses_damage() {
        let f = fixture();
        let p = proof(&f);
        let bytes = p.encode().unwrap();
        assert_eq!(StorageProof::decode(&bytes).unwrap(), p);
        assert!(StorageProof::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(StorageProof::decode(&longer).is_err());

        let hash: B256 = f["hash"].as_str().unwrap().parse().unwrap();
        // Another block's hash.
        assert!(p.check(B256::repeat_byte(1)).is_err());
        // A node changed: its parent no longer names it.
        let mut bad = p.clone();
        let last = bad.slots[3].1.last().copied().unwrap() as usize;
        let n = bad.nodes[last].len();
        bad.nodes[last][n - 1] ^= 1;
        assert!(bad.check(hash).is_err());
        // A slot's path swapped with another's: the walk proves a different key.
        let mut swapped = p.clone();
        let (a, b) = (swapped.slots[3].1.clone(), swapped.slots[5].1.clone());
        swapped.slots[3].1 = b;
        swapped.slots[5].1 = a;
        assert!(swapped.check(hash).is_err());
        // A path index past the nodes.
        let mut out_of_range = p.clone();
        out_of_range.account_path[0] = out_of_range.nodes.len() as u16;
        assert!(out_of_range.encode().is_err());
    }

    #[test]
    fn a_batch_not_proven_is_an_error() {
        let f = fixture();
        let hash: B256 = f["hash"].as_str().unwrap().parse().unwrap();
        let proven = proof(&f).check(hash).unwrap();
        assert!(funding(&proven, &[B256::repeat_byte(7)]).is_err());
    }
}

/// The whole check on Gnosis Chain, as captured from the owner's nodes on 2026-12-09: a
/// Caplin bootstrap and finality update, and the Erigon head proof of the block that update
/// finalizes.
#[cfg(test)]
mod gnosis {
    use super::stamp::*;
    use super::*;
    use crate::chain::ChainSpec;
    use crate::lc1::verify::{NotNewEnough, Verifier};
    use serde_json::Value;

    fn testdata(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/../../testdata/lc1/gnosis/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn hex(v: &Value) -> Vec<u8> {
        alloy_primitives::hex::decode(v.as_str().unwrap()).unwrap()
    }

    fn setup() -> (ChainSpec, Verifier, StorageProof, Vec<B256>, u64) {
        let spec = ChainSpec::known(100).unwrap();
        let root: B256 = String::from_utf8(testdata("bootstrap.root"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let v = Verifier::from_bootstrap(&spec, &root, &testdata("bootstrap.ssz")).unwrap();
        let f: Value = serde_json::from_slice(&testdata("proof.json")).unwrap();
        let nodes = |v: &Value| v.as_array().unwrap().iter().map(hex).collect::<Vec<_>>();
        let storage: Vec<(B256, Vec<Vec<u8>>)> = f["storageProof"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["key"].as_str().unwrap().parse().unwrap(),
                    nodes(&s["proof"]),
                )
            })
            .collect();
        let finality = testdata("finality.ssz");
        let proof = StorageProof::build(
            finality,
            hex(&f["rawHeader"]),
            POSTAGE_STAMP,
            &nodes(&f["accountProof"]),
            &storage,
        )
        .unwrap();
        let batches = f["batches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b.as_str().unwrap().parse().unwrap())
            .collect();
        let j: Value = serde_json::from_slice(&testdata("finality.json")).unwrap();
        let attested: u64 = j["data"]["attested_header"]["beacon"]["slot"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        (spec, v, proof, batches, attested)
    }

    #[test]
    fn a_postage_record_verifies_end_to_end() {
        let (spec, mut v, proof, batches, attested) = setup();
        let interval = spec.postage_interval();
        assert_eq!(interval, 45);
        let key = spec.epoch_of(attested) / interval * interval;
        let (f, proven) = v.check_postage(key, attested + 2, &proof).unwrap();
        assert_eq!(f.attested_slot, attested);
        let funding = funding(&proven, &batches).unwrap();
        // The seven batches of the release, and one that does not exist.
        assert_eq!(funding.batches.len(), 8);
        assert!(batches.iter().all(|id| proves(&proven, id)));
        assert!(!proves(&proven, &B256::repeat_byte(7)));
        assert_eq!(
            funding
                .batches
                .iter()
                .filter(|b| b.owner == Address::ZERO)
                .count(),
            1
        );
        assert!(funding.last_price > 0);
        for b in funding.batches.iter().filter(|b| b.owner != Address::ZERO) {
            assert!(b.immutable && b.remaining > U256::ZERO, "batch {}", b.id);
        }
    }

    #[test]
    fn a_postage_record_is_refused_under_a_later_interval_or_before_its_time() {
        let (spec, mut v, proof, _, attested) = setup();
        let key = spec.epoch_of(attested) / 45 * 45;
        // Put under the next interval: attested before it.
        let err = v
            .check_postage(key + 45, attested + 45 * 16, &proof)
            .unwrap_err();
        assert!(err.is::<NotNewEnough>());
        // A clock before the attested slot.
        assert!(v.check_postage(key, attested - 1, &proof).is_err());
        // Another block's header: the finalized header names a different hash.
        let mut other = proof.clone();
        other.header[10] ^= 1;
        assert!(v.check_postage(key, attested + 2, &other).is_err());
    }
}
