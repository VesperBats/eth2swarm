//! The Merkle-Patricia trie that state1 rebuilds: nibble paths, hex-prefix encoding, node
//! references, the node of a subtree built from its sorted leaves, and the decoding of a node
//! (Ethereum Yellow Paper, appendix D).
//!
//! Every key in the state trie is 32 bytes (64 nibbles), so no branch carries a value and
//! the only values are those of the leaves.

use super::rlp;
use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};

/// The 64 nibbles of a key, high nibble first.
pub fn nibbles(key: &B256) -> [u8; 64] {
    let mut out = [0u8; 64];
    for (i, b) in key.iter().enumerate() {
        out[2 * i] = b >> 4;
        out[2 * i + 1] = b & 0x0f;
    }
    out
}

/// The hex-prefix encoding of a nibble path, flagged as a leaf's or an extension's.
pub fn hex_prefix(path: &[u8], leaf: bool) -> Vec<u8> {
    let flag = if leaf { 2 } else { 0 };
    let mut out = Vec::with_capacity(path.len() / 2 + 1);
    let rest = if path.len() % 2 == 1 {
        out.push(((flag + 1) << 4) | path[0]);
        &path[1..]
    } else {
        out.push(flag << 4);
        path
    };
    for pair in rest.chunks(2) {
        out.push((pair[0] << 4) | pair[1]);
    }
    out
}

/// Decodes a hex-prefix path, returning the nibbles and whether it is a leaf's.
pub fn decode_hex_prefix(b: &[u8]) -> Result<(Vec<u8>, bool)> {
    ensure!(!b.is_empty(), "trie: empty hex-prefix path");
    let flag = b[0] >> 4;
    ensure!(flag <= 3, "trie: hex-prefix flag {flag}");
    let leaf = flag >= 2;
    let mut path = Vec::with_capacity(2 * b.len());
    if flag & 1 == 1 {
        path.push(b[0] & 0x0f);
    } else {
        ensure!(b[0] & 0x0f == 0, "trie: hex-prefix padding not zero");
    }
    for &x in &b[1..] {
        path.push(x >> 4);
        path.push(x & 0x0f);
    }
    Ok((path, leaf))
}

/// How a parent refers to a child: nothing, the hash of the child's RLP, or the RLP itself
/// when it is shorter than 32 bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum NodeRef {
    #[default]
    Empty,
    Hash(B256),
    Inline(Vec<u8>),
}

impl NodeRef {
    /// The reference to a node with this RLP.
    pub fn of(node_rlp: &[u8]) -> Self {
        if node_rlp.len() < 32 {
            Self::Inline(node_rlp.to_vec())
        } else {
            Self::Hash(keccak256(node_rlp))
        }
    }

    /// The reference as an item of its parent's list.
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Empty => rlp::bytes(&[]),
            Self::Hash(h) => rlp::bytes(h.as_slice()),
            Self::Inline(n) => n.clone(),
        }
    }

    /// Decodes an item of a parent's list.
    pub fn decode(item: &[u8]) -> Result<Self> {
        match rlp::item(item)?.0 {
            rlp::Item::Bytes([]) => Ok(Self::Empty),
            rlp::Item::Bytes(b) if b.len() == 32 => Ok(Self::Hash(B256::from_slice(b))),
            rlp::Item::Bytes(b) => bail!("trie: child reference of {} bytes", b.len()),
            rlp::Item::List(_) => {
                ensure!(
                    item.len() < 32,
                    "trie: inline child of {} bytes",
                    item.len()
                );
                Ok(Self::Inline(item.to_vec()))
            }
        }
    }
}

/// The RLP of a leaf node.
pub fn leaf_rlp(path: &[u8], value: &[u8]) -> Vec<u8> {
    rlp::list(&[&rlp::bytes(&hex_prefix(path, true)), &rlp::bytes(value)])
}

/// The RLP of an extension node.
pub fn extension_rlp(path: &[u8], child: &NodeRef) -> Vec<u8> {
    rlp::list(&[&rlp::bytes(&hex_prefix(path, false)), &child.encode()])
}

/// The RLP of a branch node with no value.
pub fn branch_rlp(children: &[NodeRef; 16]) -> Vec<u8> {
    let items: Vec<Vec<u8>> = children
        .iter()
        .map(NodeRef::encode)
        .chain([rlp::bytes(&[])])
        .collect();
    let refs: Vec<&[u8]> = items.iter().map(Vec::as_slice).collect();
    rlp::list(&refs)
}

/// The RLP of the node at `depth` nibbles that holds `entries`: keys in strictly ascending
/// order that share their first `depth` nibbles, with each leaf's value. `None` when there
/// are no entries (the slot is empty).
pub fn subtree_rlp(entries: &[(B256, Vec<u8>)], depth: usize) -> Result<Option<Vec<u8>>> {
    ensure!(depth <= 64, "trie: depth {depth}");
    for w in entries.windows(2) {
        ensure!(w[0].0 < w[1].0, "trie: keys not strictly ascending");
    }
    if let (Some(first), Some(last)) = (entries.first(), entries.last()) {
        ensure!(
            nibbles(&first.0)[..depth] == nibbles(&last.0)[..depth],
            "trie: keys below one node differ in their first {depth} nibbles"
        );
    }
    Ok(build(entries, depth))
}

fn build(entries: &[(B256, Vec<u8>)], depth: usize) -> Option<Vec<u8>> {
    let (first, last) = (entries.first()?, entries.last()?);
    let a = nibbles(&first.0);
    if entries.len() == 1 {
        return Some(leaf_rlp(&a[depth..], &first.1));
    }
    let b = nibbles(&last.0);
    // Sorted keys: what the first and the last share, all of them share.
    let common = (depth..64).take_while(|&i| a[i] == b[i]).count();
    if common > 0 {
        let child = build(entries, depth + common).expect("non-empty");
        return Some(extension_rlp(
            &a[depth..depth + common],
            &NodeRef::of(&child),
        ));
    }
    let mut children: [NodeRef; 16] = Default::default();
    let mut start = 0;
    while start < entries.len() {
        let nib = nibbles(&entries[start].0)[depth];
        let end = start
            + entries[start..]
                .iter()
                .take_while(|e| nibbles(&e.0)[depth] == nib)
                .count();
        let child = build(&entries[start..end], depth + 1).expect("non-empty");
        children[nib as usize] = NodeRef::of(&child);
        start = end;
    }
    Some(branch_rlp(&children))
}

/// A decoded node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Leaf { path: Vec<u8>, value: Vec<u8> },
    Extension { path: Vec<u8>, child: NodeRef },
    Branch { children: Box<[NodeRef; 16]> },
}

impl Node {
    /// Decodes a node of the state trie, refusing every node a canonical trie of 32-byte
    /// keys does not have: a branch with a value (no key ends in a branch) or with fewer than
    /// two children, an extension with an empty path, to nothing or to an inline node that is
    /// not a branch (a leaf or an extension below it would have been merged into it), a leaf
    /// with an empty value, and every non-canonical RLP form. Path lengths are checked
    /// against the depth by the walk, which knows it.
    pub fn decode(node_rlp: &[u8]) -> Result<Self> {
        let items = rlp::list_items(node_rlp)?;
        match items.len() {
            2 => {
                let (path, leaf) = decode_hex_prefix(rlp::as_bytes(items[0])?)?;
                if leaf {
                    let value = rlp::as_bytes(items[1])?.to_vec();
                    ensure!(!value.is_empty(), "trie: leaf with an empty value");
                    Ok(Self::Leaf { path, value })
                } else {
                    ensure!(!path.is_empty(), "trie: extension with an empty path");
                    let child = NodeRef::decode(items[1])?;
                    ensure!(child != NodeRef::Empty, "trie: extension to nothing");
                    if let NodeRef::Inline(n) = &child {
                        ensure!(
                            matches!(Self::decode(n)?, Self::Branch { .. }),
                            "trie: extension to a node that is not a branch"
                        );
                    }
                    Ok(Self::Extension { path, child })
                }
            }
            17 => {
                ensure!(
                    rlp::as_bytes(items[16])?.is_empty(),
                    "trie: branch with a value"
                );
                let mut children: [NodeRef; 16] = Default::default();
                for (c, item) in children.iter_mut().zip(&items[..16]) {
                    *c = NodeRef::decode(item)?;
                }
                let n = children.iter().filter(|c| **c != NodeRef::Empty).count();
                ensure!(n >= 2, "trie: branch with {n} children");
                Ok(Self::Branch {
                    children: Box::new(children),
                })
            }
            n => bail!("trie: node of {n} items"),
        }
    }
}

/// Follows `key` from the node whose hash is `root` through `proof`, the RLP of the nodes on
/// its path in order (as `eth_getProof` returns them). Returns the leaf's value, or `None`
/// when the proof shows the key is absent. Every node must be the one its parent names. The
/// empty trie is proven by an empty proof.
pub fn walk_proof(root: B256, key: &B256, proof: &[Vec<u8>]) -> Result<Option<Vec<u8>>> {
    if root == super::account::EMPTY_ROOT {
        ensure!(proof.is_empty(), "trie: proof nodes for the empty trie");
        return Ok(None);
    }
    let key = nibbles(key);
    let mut want = NodeRef::Hash(root);
    let mut depth = 0;
    let mut nodes = proof.iter();
    loop {
        let node_rlp = match &want {
            NodeRef::Empty => return Ok(None),
            NodeRef::Hash(h) => {
                let n = nodes
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("trie: proof ends early"))?;
                ensure!(
                    keccak256(n) == *h,
                    "trie: proof node is not the one its parent names"
                );
                n.clone()
            }
            NodeRef::Inline(n) => n.clone(),
        };
        match Node::decode(&node_rlp)? {
            Node::Leaf { path, value } => {
                ensure!(
                    path.len() == 64 - depth,
                    "trie: leaf path of {} nibbles at depth {depth}",
                    path.len()
                );
                ensure!(nodes.next().is_none(), "trie: proof goes on past a leaf");
                return Ok((key[depth..] == path[..]).then_some(value));
            }
            Node::Extension { path, child } => {
                // A branch must follow, so the path ends before the key does.
                ensure!(
                    depth + path.len() < 64,
                    "trie: extension past the key at depth {depth}"
                );
                if key[depth..depth + path.len()] != path[..] {
                    ensure!(
                        nodes.next().is_none(),
                        "trie: proof goes on past a diverging extension"
                    );
                    return Ok(None);
                }
                depth += path.len();
                want = child;
            }
            Node::Branch { children } => {
                ensure!(depth < 64, "trie: branch below a full key");
                want = children[key[depth] as usize].clone();
                depth += 1;
                if want == NodeRef::Empty {
                    ensure!(
                        nodes.next().is_none(),
                        "trie: proof goes on past an empty slot"
                    );
                    return Ok(None);
                }
            }
        }
    }
}

/// The root hash of a whole trie whose node at depth 0 has this RLP (the root is always
/// hashed, even when shorter than 32 bytes), or the empty root.
pub fn root_hash(root_rlp: Option<&[u8]>) -> B256 {
    match root_rlp {
        Some(r) => keccak256(r),
        None => super::account::EMPTY_ROOT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_trie::{HashBuilder, Nibbles};

    #[test]
    fn hex_prefix_round_trips() {
        for path in [vec![], vec![1], vec![1, 2], vec![0xf, 0, 3]] {
            for leaf in [false, true] {
                assert_eq!(
                    decode_hex_prefix(&hex_prefix(&path, leaf)).unwrap(),
                    (path.clone(), leaf)
                );
            }
        }
        assert_eq!(hex_prefix(&[1, 2, 3, 4, 5], false), [0x11, 0x23, 0x45]);
        assert_eq!(
            hex_prefix(&[0, 1, 2, 3, 4, 5], false),
            [0x00, 0x01, 0x23, 0x45]
        );
        assert_eq!(hex_prefix(&[0xf, 1, 0xc, 0xb, 8], true), [0x3f, 0x1c, 0xb8]);
        assert!(decode_hex_prefix(&[0x01]).is_err(), "padding not zero");
        assert!(decode_hex_prefix(&[0x40]).is_err(), "flag 4");
    }

    /// Keys from a small deterministic generator, some sharing long prefixes so that
    /// extensions, inline nodes and deep branches all occur.
    fn keys(n: usize, seed: u64) -> Vec<B256> {
        let mut out: Vec<B256> = (0..n as u64)
            .map(|i| {
                let mut k = keccak256([seed.to_be_bytes(), (i / 3).to_be_bytes()].concat());
                if i % 3 != 0 {
                    // Share all but the last byte (or the last nibble) with a sibling.
                    let last = &mut k.0[31];
                    *last = if i % 3 == 1 {
                        last.wrapping_add(1)
                    } else {
                        *last ^ 0x01
                    };
                }
                k
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn reference_root(entries: &[(B256, Vec<u8>)]) -> B256 {
        let mut hb = HashBuilder::default();
        for (k, v) in entries {
            hb.add_leaf(Nibbles::unpack(k), v);
        }
        hb.root()
    }

    #[test]
    fn subtree_root_matches_alloy_trie() {
        for (n, seed) in [(0, 0), (1, 1), (2, 2), (3, 3), (17, 4), (200, 5), (1000, 6)] {
            let entries: Vec<(B256, Vec<u8>)> = keys(n, seed)
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k, vec![i as u8; 1 + i % 40]))
                .collect();
            let ours = root_hash(subtree_rlp(&entries, 0).unwrap().as_deref());
            assert_eq!(ours, reference_root(&entries), "{n} keys");
        }
    }

    #[test]
    fn a_subtree_below_the_root_is_the_node_its_parent_names() {
        let entries: Vec<(B256, Vec<u8>)> = keys(600, 7)
            .into_iter()
            .map(|k| (k, k[..20].to_vec()))
            .collect();
        let root = subtree_rlp(&entries, 0).unwrap().unwrap();
        let Node::Branch { children } = Node::decode(&root).unwrap() else {
            panic!("root is a branch")
        };
        for nib in 0..16u8 {
            let below: Vec<_> = entries
                .iter()
                .filter(|(k, _)| nibbles(k)[0] == nib)
                .cloned()
                .collect();
            let child = subtree_rlp(&below, 1).unwrap();
            let expect = child.as_deref().map(NodeRef::of).unwrap_or_default();
            assert_eq!(children[nib as usize], expect, "nibble {nib}");
        }
    }

    #[test]
    fn subtree_refuses_unsorted_or_foreign_keys() {
        let ks = keys(10, 8);
        let mut entries: Vec<(B256, Vec<u8>)> = ks.iter().map(|k| (*k, vec![1])).collect();
        entries.swap(0, 1);
        assert!(subtree_rlp(&entries, 0).is_err(), "unsorted");
        let mut a = B256::repeat_byte(0x11);
        let mut b = B256::repeat_byte(0x11);
        a.0[0] = 0x10;
        b.0[0] = 0x21;
        let foreign = [(a, vec![1]), (b, vec![1])];
        assert!(subtree_rlp(&foreign, 0).is_ok());
        assert!(subtree_rlp(&foreign, 1).is_err(), "first nibbles differ");
        assert!(
            subtree_rlp(&[(a, vec![1]), (a, vec![2])], 0).is_err(),
            "duplicate key"
        );
    }

    #[test]
    fn walk_proof_checks_paths_against_the_depth() {
        let key = B256::repeat_byte(0xab);
        assert_eq!(
            walk_proof(super::super::account::EMPTY_ROOT, &key, &[]).unwrap(),
            None
        );
        assert!(walk_proof(super::super::account::EMPTY_ROOT, &key, &[vec![0x80]]).is_err());
        // A single leaf at the root proves its key, and refuses a path one nibble short.
        let full = leaf_rlp(&nibbles(&key), b"v");
        assert_eq!(
            walk_proof(keccak256(&full), &key, &[full]).unwrap(),
            Some(b"v".to_vec())
        );
        let short = leaf_rlp(&nibbles(&key)[1..], b"v");
        assert!(walk_proof(keccak256(&short), &key, &[short]).is_err());
        // An extension that runs to the end of the key leaves no room for its branch.
        let mut two: [NodeRef; 16] = Default::default();
        two[0] = NodeRef::Hash(B256::ZERO);
        two[1] = NodeRef::Hash(B256::ZERO);
        let ext = extension_rlp(&[0; 64], &NodeRef::of(&branch_rlp(&two)));
        assert!(walk_proof(keccak256(&ext), &B256::ZERO, &[ext]).is_err());
    }

    #[test]
    fn node_decode_round_trips() {
        let leaf = leaf_rlp(&[1, 2, 3], b"value");
        assert_eq!(
            Node::decode(&leaf).unwrap(),
            Node::Leaf {
                path: vec![1, 2, 3],
                value: b"value".to_vec()
            }
        );
        let ext = extension_rlp(&[4, 5], &NodeRef::Hash(B256::repeat_byte(9)));
        assert_eq!(
            Node::decode(&ext).unwrap(),
            Node::Extension {
                path: vec![4, 5],
                child: NodeRef::Hash(B256::repeat_byte(9))
            }
        );
        let mut children: [NodeRef; 16] = Default::default();
        children[3] = NodeRef::Inline(leaf_rlp(&[7], b"x"));
        children[9] = NodeRef::Hash(B256::repeat_byte(1));
        let branch = branch_rlp(&children);
        assert_eq!(
            Node::decode(&branch).unwrap(),
            Node::Branch {
                children: Box::new(children)
            }
        );
        assert!(Node::decode(&extension_rlp(&[], &NodeRef::Hash(B256::ZERO))).is_err());
        let to_leaf = extension_rlp(&[1], &NodeRef::Inline(leaf_rlp(&[2], b"v")));
        assert!(
            Node::decode(&to_leaf).is_err(),
            "extension to an inline leaf"
        );
        let mut one: [NodeRef; 16] = Default::default();
        one[0] = NodeRef::Hash(B256::ZERO);
        assert!(
            Node::decode(&branch_rlp(&one)).is_err(),
            "branch with one child"
        );
        assert!(
            Node::decode(&leaf_rlp(&[1], b"")).is_err(),
            "leaf with an empty value"
        );
    }
}
