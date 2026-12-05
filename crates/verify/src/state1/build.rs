//! Builds a bucket's records, splitting it where its accounts do not fit one record
//! (docs/state1.md, *Split buckets*), and the references the levels above it take. The
//! publisher (part 4) streams buckets through this; the reader's tests build bases with it.

use super::account::Account;
use super::records::{Body, Bucket, Cut, MAX_RECORD, NodeRec, id, in_bucket, leaves_size};
use super::trie::{Node, NodeRef, branch_rlp, nibbles, subtree_rlp};
use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};

/// An account under its key.
pub type Entry = (B256, Account);
/// Accounts by key, sorted.
pub type Accounts = Vec<Entry>;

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
/// is empty (an empty slot). A group with exactly one child is refused: no branch node has
/// fewer than two children, so such a trie breaks the structural requirement.
pub fn group_ref(group: &[B256; 16]) -> Result<B256> {
    match group.iter().filter(|h| **h != B256::ZERO).count() {
        0 => Ok(B256::ZERO),
        1 => bail!("state1: a branch node with one child (the structural requirement)"),
        _ => {
            let children: [NodeRef; 16] = std::array::from_fn(|i| stored_ref(group[i]));
            Ok(keccak256(branch_rlp(&children)))
        }
    }
}

/// The leaves of a trie: each key with its account's full encoding.
pub fn trie_entries(accounts: &[(B256, Account)]) -> Vec<(B256, Vec<u8>)> {
    accounts.iter().map(|(k, a)| (*k, a.full_rlp())).collect()
}

/// The stored reference to an account-trie node with this RLP: zero for no node. The
/// account trie embeds no node (every one is at least 32 bytes), so a shorter one is
/// refused, by the builder and the reader alike.
pub fn stored_of(rlp: Option<&[u8]>) -> Result<B256> {
    match rlp {
        None => Ok(B256::ZERO),
        Some(rlp) => {
            ensure!(
                rlp.len() >= 32,
                "state1: an account-trie node shorter than 32 bytes"
            );
            Ok(keccak256(rlp))
        }
    }
}

/// The stored reference to the node at `depth` that holds `accounts` (all sharing their
/// first `depth` nibbles).
pub fn stored(accounts: &[(B256, Account)], depth: usize) -> Result<B256> {
    stored_of(subtree_rlp(&trie_entries(accounts), depth)?.as_deref())
}

/// A built bucket: its records, by identifier, and the references of its top nodes (the
/// two depth-6 nodes in the mainnet cut, the root in the flat cut).
pub struct BuiltBucket {
    pub records: Vec<(B256, Vec<u8>)>,
    pub tops: Vec<NodeRef>,
    /// Whether it took the split form.
    pub split: bool,
}

/// Each top node of a bucket: its path and its accounts (a contiguous range, the keys being
/// sorted).
pub(crate) fn halves(
    cut: Cut,
    prefix: u32,
    accounts: &[(B256, Account)],
) -> Vec<(Vec<u8>, &[Entry])> {
    match cut {
        Cut::Flat => vec![(vec![], accounts)],
        Cut::Mainnet => {
            let six = prefix << 1;
            let path = |h: u32| -> Vec<u8> {
                (0..6)
                    .rev()
                    .map(|i| (((six | h) >> (4 * i)) & 0xf) as u8)
                    .collect()
            };
            let low = (six & 0xf) as u8;
            let mid = accounts.partition_point(|(k, _)| nibbles(k)[5] == low);
            vec![(path(0), &accounts[..mid]), (path(1), &accounts[mid..])]
        }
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
    let depth = match cut {
        Cut::Mainnet => 6,
        Cut::Flat => 0,
    };
    let split = leaves_size(4, accounts) > MAX_RECORD;
    let mut records = Vec::new();
    let mut tops = Vec::new();
    let mut nodes = Vec::new();
    for (path, below) in halves(cut, prefix, accounts) {
        let rlp = subtree_rlp(&trie_entries(below), depth)?;
        tops.push(stored_ref(stored_of(rlp.as_deref())?));
        if split {
            if let Some(r) = &rlp {
                children(chain, s, &path, r, below, &mut records)?;
            }
            nodes.push(rlp.unwrap_or_default());
        }
    }
    let body = if split {
        Body::Nodes(nodes)
    } else {
        Body::Leaves(accounts.to_vec())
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
                // The accounts are sorted, so those below the child are a range.
                let d = path.len();
                let start = accounts.partition_point(|(k, _)| nibbles(k)[d] < nib as u8);
                let end = accounts.partition_point(|(k, _)| nibbles(k)[d] <= nib as u8);
                node_record(chain, s, &child, &accounts[start..end], out)?;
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
        id::node(chain, s, path)?,
        NodeRec {
            path: path.to_vec(),
            body,
        }
        .encode()?,
    ));
    Ok(())
}
