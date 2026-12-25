//! Storage slots and contract code of a proven account (docs/state-on-swarm.md, *Storage
//! tries* and *Code*): what a reader checks once the account itself is proven against the
//! state root (by `ethswarm-verify`'s `read`, or `vread` at a version; by [`walk_proof`] for
//! an `eth_getProof` list), whatever record carries the nodes, slots or code.
//!
//! - A slot's value is proven against the account's `storageRoot`: the key in the storage
//!   trie is `keccak256(slot)`, the leaf's value the RLP of the value as an unsigned
//!   integer. A slot with no leaf holds zero; a zero is never stored, so a leaf that decodes
//!   to zero is refused.
//! - A storage trie can be proven in two ways: a walk down the key's path, node by node
//!   ([`SlotWalk`], or [`slot_from_proof`] for an `eth_getProof` list), or the whole trie
//!   rebuilt from all of its slots ([`WholeStorage`]), which also proves every slot it does
//!   not hold zero.
//! - Code is proven by its hash: `keccak256(code) == codeHash` ([`check_code`]). An account
//!   with the empty code hash has no code, and needs no fetch ([`code_needed`]).
//!
//! Nothing here parses a record: these checks hold whatever carries the nodes, slots or
//! code. `ethswarm-verify`'s `sread` reads them from state1's records
//! (docs/state1-storage.md), and `lc1::postage` from `eth_getProof` lists.

use super::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use super::rlp;
use super::trie::{NodeWalk, NotATrie, Walk, streamed_root, walk_proof};
use alloy_primitives::{B256, U256, keccak256};
use anyhow::{Context, Result, ensure};

/// The key of a slot in the storage trie: `keccak256(slot)`, the slot as 32 big-endian
/// bytes.
pub fn slot_key(slot: &B256) -> B256 {
    keccak256(slot)
}

/// Decodes a storage leaf's value: the RLP of a non-zero unsigned integer of at most 32
/// bytes, in its canonical form.
pub fn slot_value(leaf: &[u8]) -> Result<U256> {
    let be = rlp::as_uint(leaf, 32).context("storage: slot value")?;
    ensure!(!be.is_empty(), "storage: a leaf holding zero");
    Ok(U256::from_be_slice(be))
}

/// The leaf value of a slot holding `value`, or `None` for zero (no leaf).
pub fn slot_leaf(value: U256) -> Option<Vec<u8>> {
    (!value.is_zero()).then(|| rlp::uint(&value.to_be_bytes::<32>()))
}

/// The value of `slot` in the storage trie whose root is `storage_root`, proven by `proof`
/// (the RLP of the nodes on the key's path, as geth's `eth_getProof` lists them; empty for
/// the empty trie). Zero when the proof shows no leaf.
pub fn slot_from_proof(storage_root: B256, slot: &B256, proof: &[Vec<u8>]) -> Result<U256> {
    walk_proof(storage_root, &slot_key(slot), proof)?
        .map_or(Ok(U256::ZERO), |leaf| slot_value(&leaf))
}

/// What a [`SlotWalk`] needs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkNeed {
    /// The RLP of the storage-trie node whose keccak256 is this hash.
    Node(B256),
    /// The slot's value, zero when it has no leaf.
    Done(U256),
}

/// One slot of a proven account, read without I/O: the walk of [`NodeWalk`] down the
/// account's storage trie. It asks for one node at a time by its hash; the caller fetches
/// it and feeds its RLP, until it answers. A refused node is not taken, and the read asks
/// for the same hash again: worth another copy only when the refusal does not carry
/// [`NotATrie`] (a hash that does not match). For storage kept as nodes by hash; state1
/// keeps it in records and reads it with `ethswarm-verify`'s `sread`, and `eth_getProof`
/// lists use [`slot_from_proof`], so this is the walk a node-by-hash source would use.
#[derive(Debug, Clone)]
pub struct SlotWalk {
    walk: NodeWalk,
}

impl SlotWalk {
    /// A read of `slot` of `account`, which the caller has proven against a state root.
    pub fn new(account: &Account, slot: &B256) -> Self {
        Self::at_root(account.storage_root, slot)
    }

    /// A read of `slot` in the storage trie whose root is `storage_root`.
    pub fn at_root(storage_root: B256, slot: &B256) -> Self {
        Self {
            walk: NodeWalk::new(storage_root, &slot_key(slot)),
        }
    }

    /// What the read needs next. [`SlotWalk::feed`] already refuses a leaf that holds no
    /// slot value, so this never fails; the `Result` is a guard, never a reason to retry.
    pub fn next(&self) -> Result<WalkNeed> {
        match self.walk.next() {
            Walk::Node(h) => Ok(WalkNeed::Node(h)),
            Walk::Done(None) => Ok(WalkNeed::Done(U256::ZERO)),
            Walk::Done(Some(leaf)) => slot_value(&leaf).map(WalkNeed::Done),
        }
    }

    /// Takes the RLP of the node [`SlotWalk::next`] asked for.
    pub fn feed(&mut self, node_rlp: &[u8]) -> Result<()> {
        let mut walk = self.walk.clone();
        walk.feed(node_rlp)?;
        // A leaf that is no slot value refuses the node that holds it, so the read never
        // ends on a value it cannot give.
        if let Walk::Done(Some(leaf)) = walk.next() {
            slot_value(&leaf).map_err(NotATrie::mark)?;
        }
        self.walk = walk;
        Ok(())
    }
}

/// A whole storage trie, rebuilt from all of its slots and proven against a storage root:
/// every slot it holds has that value, every other slot holds zero. For a small contract
/// whose storage comes whole in one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WholeStorage {
    /// By key (`keccak256(slot)`), strictly ascending; no zero values.
    slots: Vec<(B256, U256)>,
}

impl WholeStorage {
    /// Rebuilds the trie of `slots` (each key `keccak256(slot)` with its value, in strictly
    /// ascending key order, none zero) and checks its root is `storage_root`.
    pub fn prove(storage_root: B256, slots: Vec<(B256, U256)>) -> Result<Self> {
        let leaves = slots.iter().map(|(k, v)| {
            slot_leaf(*v)
                .map(|leaf| (*k, leaf))
                .ok_or_else(|| anyhow::anyhow!("storage: slot {k} holding zero"))
        });
        let root = streamed_root(leaves)?;
        ensure!(
            root == storage_root,
            "storage: the slots rebuild root {root}, not the storage root {storage_root}"
        );
        Ok(Self { slots })
    }

    /// The value of `slot` (not its key): zero when the trie holds no leaf for it.
    pub fn get(&self, slot: &B256) -> U256 {
        self.get_key(&slot_key(slot))
    }

    /// The value of the slot whose key (the keccak256 of its position) is `key`.
    pub fn get_key(&self, key: &B256) -> U256 {
        self.slots
            .binary_search_by(|(k, _)| k.cmp(key))
            .map_or(U256::ZERO, |i| self.slots[i].1)
    }

    /// The number of non-zero slots.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the trie is empty (its root is the empty root).
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// The hash of the code to fetch for `account`, or `None` when it has none (the empty code
/// hash): its code is then the empty string, with no fetch.
pub fn code_needed(account: &Account) -> Option<B256> {
    (account.code_hash != EMPTY_CODE).then_some(account.code_hash)
}

/// Checks that `code` is the code whose hash is `code_hash` (the account's `codeHash`).
pub fn check_code(code_hash: B256, code: &[u8]) -> Result<()> {
    let got = keccak256(code);
    ensure!(
        got == code_hash,
        "code: {} bytes hashing to {got}, not the code hash {code_hash}",
        code.len()
    );
    Ok(())
}

/// Whether an account has storage: a storage root other than the empty trie's.
pub fn has_storage(account: &Account) -> bool {
    account.storage_root != EMPTY_ROOT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state1::trie::{Node, leaf_rlp, nibbles, root_hash, subtree_rlp};
    use std::collections::HashMap;

    /// A storage trie of `n` slots, 0 to n-1 with value i+1 (short values, so leaves are
    /// embedded where they fit): its root, its slots sorted by key, and every node by hash.
    type Trie = (B256, Vec<(B256, U256)>, HashMap<B256, Vec<u8>>);

    fn trie(n: u64) -> Trie {
        let mut slots: Vec<(B256, U256)> = (0..n)
            .map(|i| (slot_key(&B256::from(U256::from(i))), U256::from(i + 1)))
            .collect();
        slots.sort();
        let entries: Vec<(B256, Vec<u8>)> = slots
            .iter()
            .map(|(k, v)| (*k, slot_leaf(*v).unwrap()))
            .collect();
        let mut nodes = HashMap::new();
        collect(&entries, 0, &mut nodes);
        let root = root_hash(subtree_rlp(&entries, 0).unwrap().as_deref());
        (root, slots, nodes)
    }

    /// Every node of the subtree of `entries` at `depth`, by hash (embedded ones too).
    fn collect(entries: &[(B256, Vec<u8>)], depth: usize, out: &mut HashMap<B256, Vec<u8>>) {
        let Some(node) = subtree_rlp(entries, depth).unwrap() else {
            return;
        };
        out.insert(keccak256(&node), node.clone());
        match Node::decode(&node).unwrap() {
            Node::Leaf { .. } => {}
            Node::Extension { path, .. } => collect(entries, depth + path.len(), out),
            Node::Branch { .. } => {
                for nib in 0..16u8 {
                    let below: Vec<_> = entries
                        .iter()
                        .filter(|(k, _)| nibbles(k)[depth] == nib)
                        .cloned()
                        .collect();
                    collect(&below, depth + 1, out);
                }
            }
        }
    }

    fn read(root: B256, slot: u64, nodes: &HashMap<B256, Vec<u8>>) -> Result<U256> {
        let mut r = SlotWalk::at_root(root, &B256::from(U256::from(slot)));
        let mut fetched = 0;
        loop {
            match r.next()? {
                WalkNeed::Done(v) => return Ok(v),
                WalkNeed::Node(h) => {
                    r.feed(nodes.get(&h).expect("a node of the trie"))?;
                    fetched += 1;
                    assert!(fetched <= 65, "the walk ends");
                }
            }
        }
    }

    #[test]
    fn slot_read_walks_to_every_slot_and_proves_absence() {
        for n in [1u64, 2, 17, 300] {
            let (root, _, nodes) = trie(n);
            for i in 0..n {
                assert_eq!(read(root, i, &nodes).unwrap(), U256::from(i + 1), "{n}/{i}");
            }
            for absent in [n, n + 1, 1 << 40] {
                assert_eq!(read(root, absent, &nodes).unwrap(), U256::ZERO);
            }
        }
        // The empty trie answers at once.
        let r = SlotWalk::at_root(EMPTY_ROOT, &B256::ZERO);
        assert_eq!(r.next().unwrap(), WalkNeed::Done(U256::ZERO));
    }

    #[test]
    fn slot_read_refuses_a_wrong_node_and_keeps_its_place() {
        let (root, _, nodes) = trie(300);
        let mut r = SlotWalk::at_root(root, &B256::from(U256::from(5u64)));
        let WalkNeed::Node(h) = r.next().unwrap() else {
            panic!("the root first")
        };
        let mut wrong = nodes[&h].clone();
        let last = wrong.len() - 1;
        wrong[last] ^= 1;
        let err = r.feed(&wrong).unwrap_err();
        assert!(!err.is::<NotATrie>(), "another copy may be right: {err:#}");
        assert_eq!(r.next().unwrap(), WalkNeed::Node(h), "asks again");
        r.feed(&nodes[&h]).unwrap();
        assert_ne!(r.next().unwrap(), WalkNeed::Node(h));
    }

    #[test]
    fn a_leaf_holding_zero_or_a_non_canonical_value_is_refused() {
        assert!(slot_value(&[0x80]).is_err(), "zero");
        assert!(slot_value(&[0x82, 0, 1]).is_err(), "leading zero");
        assert!(
            slot_value(&[0x81, 0x05]).is_err(),
            "single byte with a prefix"
        );
        assert_eq!(slot_value(&[0x05]).unwrap(), U256::from(5u64));
        assert_eq!(slot_leaf(U256::ZERO), None);
        // A one-leaf trie whose leaf holds the RLP of zero.
        let key = slot_key(&B256::ZERO);
        let leaf = leaf_rlp(&nibbles(&key), &[0x80]);
        let root = keccak256(&leaf);
        let mut r = SlotWalk::at_root(root, &B256::ZERO);
        let err = r.feed(&leaf).unwrap_err();
        assert!(format!("{err:#}").contains("zero"), "{err:#}");
        assert!(err.is::<NotATrie>(), "every copy is the same: {err:#}");
        assert_eq!(r.next().unwrap(), WalkNeed::Node(root));
        assert!(slot_from_proof(root, &B256::ZERO, &[leaf]).is_err());
    }

    #[test]
    fn whole_storage_proves_every_slot() {
        for n in [0u64, 1, 2, 300] {
            let (root, slots, _) = trie(n);
            let all = WholeStorage::prove(root, slots.clone()).unwrap();
            assert_eq!(all.len(), n as usize);
            for i in 0..n {
                assert_eq!(all.get(&B256::from(U256::from(i))), U256::from(i + 1));
            }
            assert_eq!(all.get(&B256::from(U256::from(n))), U256::ZERO);
            if n > 0 {
                // One slot left out, one value changed, one zero slot added: all refused.
                assert!(WholeStorage::prove(root, slots[1..].to_vec()).is_err());
                let mut changed = slots.clone();
                changed[0].1 += U256::from(1u64);
                assert!(WholeStorage::prove(root, changed).is_err());
                let mut out_of_order = slots.clone();
                out_of_order.reverse();
                assert!(n == 1 || WholeStorage::prove(root, out_of_order).is_err());
            }
            let mut zero = slots.clone();
            zero.push((B256::repeat_byte(0xff), U256::ZERO));
            assert!(WholeStorage::prove(root, zero).is_err());
        }
    }

    #[test]
    fn code_is_checked_against_its_hash() {
        let code = [0x60u8, 0x00, 0x60, 0x00, 0xf3];
        let hash = keccak256(code);
        check_code(hash, &code).unwrap();
        assert!(check_code(hash, &code[..4]).is_err());
        check_code(EMPTY_CODE, &[]).unwrap();
        assert!(check_code(EMPTY_CODE, &[0]).is_err());
        let mut a = Account {
            nonce: 1,
            balance: U256::ZERO,
            storage_root: EMPTY_ROOT,
            code_hash: EMPTY_CODE,
        };
        assert_eq!(code_needed(&a), None);
        assert!(!has_storage(&a));
        a.code_hash = hash;
        assert_eq!(code_needed(&a), Some(hash));
    }
}
