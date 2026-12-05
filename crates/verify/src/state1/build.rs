//! Builds a bucket's records, splitting it where its accounts do not fit one record
//! (docs/state1.md, *Split buckets*), and the references the levels above it take. The
//! publisher (part 4) streams buckets through this; the reader's tests build bases with it.

use super::account::Account;
use super::records::{Body, Bucket, Cut, MAX_RECORD, NodeRec, id, in_bucket, leaves_size, under};
use super::trie::{Node, NodeRef, branch_rlp, nibbles, subtree_rlp};
use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};

/// Accounts by key, sorted.
pub type Accounts = Vec<(B256, Account)>;

/// A reference as a record stores it: 32 zero bytes for an empty slot.
pub fn ref_bytes(r: &NodeRef) -> Result<B256> {
    match r {
        NodeRef::Empty => Ok(B256::ZERO),
        NodeRef::Hash(h) => Ok(*h),
        NodeRef::Inline(_) => bail!("state1: an account-trie node shorter than 32 bytes"),
    }
}

/// A stored reference read back.
pub fn stored_ref(h: B256) -> NodeRef {
    if h == B256::ZERO {
        NodeRef::Empty
    } else {
        NodeRef::Hash(h)
    }
}

/// The reference to the branch node whose children are `group`, or zero when every child
/// is empty (an empty slot: no branch node has fewer than two children).
pub fn group_ref(group: &[B256]) -> B256 {
    if group.iter().all(|h| *h == B256::ZERO) {
        return B256::ZERO;
    }
    let children: [NodeRef; 16] = std::array::from_fn(|i| stored_ref(group[i]));
    keccak256(branch_rlp(&children))
}

/// The leaves of a trie: each key with its account's full encoding.
pub fn trie_entries(accounts: &[(B256, Account)]) -> Vec<(B256, Vec<u8>)> {
    accounts.iter().map(|(k, a)| (*k, a.full_rlp())).collect()
}

/// The reference to the node at `depth` that holds `accounts` (all sharing their first
/// `depth` nibbles).
pub fn node_ref(accounts: &[(B256, Account)], depth: usize) -> Result<NodeRef> {
    match subtree_rlp(&trie_entries(accounts), depth)? {
        None => Ok(NodeRef::Empty),
        Some(rlp) => {
            ensure!(
                rlp.len() >= 32,
                "state1: an account-trie node shorter than 32 bytes"
            );
            Ok(NodeRef::Hash(keccak256(rlp)))
        }
    }
}

/// A built bucket: its records, by identifier, and the references of its top nodes (the
/// two depth-6 nodes in the mainnet cut, the root in the flat cut).
pub struct BuiltBucket {
    pub records: Vec<(B256, Vec<u8>)>,
    pub tops: Vec<NodeRef>,
    /// Whether it took the split form.
    pub split: bool,
}

/// The accounts of each top node of a bucket.
fn halves(cut: Cut, prefix: u32, accounts: &[(B256, Account)]) -> Vec<(Vec<u8>, Accounts)> {
    match cut {
        Cut::Flat => vec![(vec![], accounts.to_vec())],
        Cut::Mainnet => (0..2u32)
            .map(|h| {
                let six = (prefix << 1) | h;
                let path: Vec<u8> = (0..6)
                    .rev()
                    .map(|i| ((six >> (4 * i)) & 0xf) as u8)
                    .collect();
                let below = accounts
                    .iter()
                    .filter(|(k, _)| nibbles(k)[5] as u32 == six & 0xf)
                    .cloned()
                    .collect();
                (path, below)
            })
            .collect(),
    }
}

/// Builds the bucket of `prefix` (0 in the flat cut) from its accounts, sorted by key.
pub fn bucket(
    chain: u64,
    s: u64,
    cut: Cut,
    prefix: u32,
    accounts: &[(B256, Account)],
) -> Result<BuiltBucket> {
    for w in accounts.windows(2) {
        ensure!(w[0].0 < w[1].0, "state1: accounts not strictly ascending");
    }
    match cut {
        Cut::Mainnet => {
            ensure!(prefix < 1 << 23, "state1: bucket prefix {prefix}");
            ensure!(
                accounts.iter().all(|(k, _)| in_bucket(k, prefix)),
                "state1: an account outside its bucket"
            );
        }
        Cut::Flat => ensure!(prefix == 0, "state1: flat bucket prefix {prefix}"),
    }
    let tops_accounts = halves(cut, prefix, accounts);
    let depth = match cut {
        Cut::Mainnet => 6,
        Cut::Flat => 0,
    };
    let tops = tops_accounts
        .iter()
        .map(|(_, a)| node_ref(a, depth))
        .collect::<Result<Vec<_>>>()?;
    let mut records = Vec::new();
    let split = leaves_size(4, accounts) > MAX_RECORD;
    let body = if !split {
        Body::Leaves(accounts.to_vec())
    } else {
        let mut nodes = Vec::new();
        for (path, below) in &tops_accounts {
            match subtree_rlp(&trie_entries(below), depth)? {
                None => nodes.push(vec![]),
                Some(rlp) => {
                    children(chain, s, path, &rlp, below, &mut records)?;
                    nodes.push(rlp);
                }
            }
        }
        Body::Nodes(nodes)
    };
    records.push((
        id::bucket(chain, s, prefix),
        Bucket { prefix, body }.encode(cut)?,
    ));
    Ok(BuiltBucket {
        records,
        tops,
        split,
    })
}

/// The node records for the children of the node at `path` with this RLP.
fn children(
    chain: u64,
    s: u64,
    path: &[u8],
    rlp: &[u8],
    accounts: &[(B256, Account)],
    out: &mut Vec<(B256, Vec<u8>)>,
) -> Result<()> {
    match Node::decode(rlp)? {
        Node::Leaf { .. } => Ok(()),
        Node::Extension { path: k, .. } => {
            let child = [path, &k[..]].concat();
            node_record(chain, s, &child, accounts, out)
        }
        Node::Branch { children } => {
            for (nib, c) in children.iter().enumerate() {
                if *c == NodeRef::Empty {
                    continue;
                }
                let child = [path, &[nib as u8]].concat();
                let below: Vec<_> = accounts
                    .iter()
                    .filter(|(k, _)| under(k, &child))
                    .cloned()
                    .collect();
                node_record(chain, s, &child, &below, out)?;
            }
            Ok(())
        }
    }
}

fn node_record(
    chain: u64,
    s: u64,
    path: &[u8],
    accounts: &[(B256, Account)],
    out: &mut Vec<(B256, Vec<u8>)>,
) -> Result<()> {
    ensure!(
        !accounts.is_empty(),
        "state1: a node record with no account"
    );
    let body = if leaves_size(2 + path.len(), accounts) <= MAX_RECORD {
        Body::Leaves(accounts.to_vec())
    } else {
        let rlp = subtree_rlp(&trie_entries(accounts), path.len())?.expect("non-empty");
        children(chain, s, path, &rlp, accounts, out)?;
        Body::Nodes(vec![rlp])
    };
    out.push((
        id::node(chain, s, path),
        NodeRec {
            path: path.to_vec(),
            body,
        }
        .encode()?,
    ));
    Ok(())
}
