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

    /// Decodes an item of a parent's list. An embedded child must itself decode as a node.
    pub fn decode(item: &[u8]) -> Result<Self> {
        let (decoded, rest) = rlp::item(item)?;
        ensure!(
            rest.is_empty(),
            "trie: trailing bytes after a child reference"
        );
        match decoded {
            rlp::Item::Bytes([]) => Ok(Self::Empty),
            rlp::Item::Bytes(b) if b.len() == 32 => Ok(Self::Hash(B256::from_slice(b))),
            rlp::Item::Bytes(b) => bail!("trie: child reference of {} bytes", b.len()),
            rlp::Item::List(_) => {
                ensure!(
                    item.len() < 32,
                    "trie: inline child of {} bytes",
                    item.len()
                );
                Node::decode(item)?;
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
    ensure!(
        entries.iter().all(|e| !e.1.is_empty()),
        "trie: a leaf with an empty value"
    );
    // Each key's nibbles, once.
    let leaves: Vec<([u8; 64], &[u8])> =
        entries.iter().map(|(k, v)| (nibbles(k), &v[..])).collect();
    if let (Some(first), Some(last)) = (leaves.first(), leaves.last()) {
        ensure!(
            first.0[..depth] == last.0[..depth],
            "trie: keys below one node differ in their first {depth} nibbles"
        );
    }
    Ok(build(&leaves, depth))
}

fn build(leaves: &[([u8; 64], &[u8])], depth: usize) -> Option<Vec<u8>> {
    let (first, last) = (leaves.first()?, leaves.last()?);
    if leaves.len() == 1 {
        return Some(leaf_rlp(&first.0[depth..], first.1));
    }
    // Sorted keys: what the first and the last share, all of them share.
    let common = (depth..64).take_while(|&i| first.0[i] == last.0[i]).count();
    if common > 0 {
        let child = build(leaves, depth + common).expect("non-empty");
        return Some(extension_rlp(
            &first.0[depth..depth + common],
            &NodeRef::of(&child),
        ));
    }
    let mut children: [NodeRef; 16] = Default::default();
    let mut start = 0;
    while start < leaves.len() {
        let nib = leaves[start].0[depth];
        let end = start
            + leaves[start..]
                .iter()
                .take_while(|e| e.0[depth] == nib)
                .count();
        let child = build(&leaves[start..end], depth + 1).expect("non-empty");
        children[nib as usize] = NodeRef::of(&child);
        start = end;
    }
    Some(branch_rlp(&children))
}

/// The root of a whole trie built from its leaves in strictly ascending key order, one at a
/// time, in memory bounded by the depth: a storage trie of any size (XEN's has tens of
/// millions of slots). The same nodes as [`subtree_rlp`], embedded children included.
pub fn streamed_root<I>(leaves: I) -> Result<B256>
where
    I: IntoIterator<Item = Result<(B256, Vec<u8>)>>,
{
    let mut it = leaves.into_iter();
    let first = match it.next() {
        None => return Ok(super::account::EMPTY_ROOT),
        Some(l) => checked(l?)?,
    };
    let mut s = Stream {
        it: &mut it,
        last: first.0,
        ahead: None,
    };
    let node = s.node(0, first)?;
    ensure!(s.ahead.is_none(), "trie: a leaf after the whole trie");
    Ok(keccak256(node.rlp()))
}

fn checked((k, v): (B256, Vec<u8>)) -> Result<([u8; 64], Vec<u8>)> {
    ensure!(!v.is_empty(), "trie: a leaf with an empty value");
    Ok((nibbles(&k), v))
}

/// A node not yet encoded: a leaf or extension can still grow its path upwards.
enum Pending {
    Leaf(Vec<u8>, Vec<u8>),
    Extension(Vec<u8>, NodeRef),
    Branch(Vec<u8>),
}

impl Pending {
    fn rlp(&self) -> Vec<u8> {
        match self {
            Self::Leaf(path, value) => leaf_rlp(path, value),
            Self::Extension(path, child) => extension_rlp(path, child),
            Self::Branch(rlp) => rlp.clone(),
        }
    }

    /// The node one nibble higher, as the only child of a branch that is not one.
    fn below(self, nib: u8) -> Self {
        match self {
            Self::Leaf(path, v) => Self::Leaf([&[nib][..], &path].concat(), v),
            Self::Extension(path, c) => Self::Extension([&[nib][..], &path].concat(), c),
            Self::Branch(rlp) => Self::Extension(vec![nib], NodeRef::of(&rlp)),
        }
    }
}

struct Stream<'a, I> {
    it: &'a mut I,
    /// The key of the last leaf read.
    last: [u8; 64],
    /// The next leaf, read but not yet placed.
    ahead: Option<([u8; 64], Vec<u8>)>,
}

impl<I: Iterator<Item = Result<(B256, Vec<u8>)>>> Stream<'_, I> {
    /// The next leaf if it shares the first `depth` nibbles with `key`, taken.
    fn take_under(&mut self, key: &[u8; 64], depth: usize) -> Result<Option<([u8; 64], Vec<u8>)>> {
        if self.ahead.is_none()
            && let Some(l) = self.it.next()
        {
            let l = checked(l?)?;
            ensure!(l.0 > self.last, "trie: keys not strictly ascending");
            self.last = l.0;
            self.ahead = Some(l);
        }
        match &self.ahead {
            Some((k, _)) if k[..depth] == key[..depth] => Ok(self.ahead.take()),
            _ => Ok(None),
        }
    }

    /// The node at `depth` of every leaf that shares `first`'s first `depth` nibbles,
    /// `first` among them, taken from the stream.
    fn node(&mut self, depth: usize, first: ([u8; 64], Vec<u8>)) -> Result<Pending> {
        let key = first.0;
        let Some(second) = self.take_under(&key, depth)? else {
            return Ok(Pending::Leaf(key[depth..].to_vec(), first.1));
        };
        // Two or more: their children at `depth`, by nibble. `second` is put back, so that
        // the child of `first` takes it if it shares the nibble.
        self.ahead = Some(second);
        let mut children: Vec<(u8, Pending)> = Vec::new();
        let mut lead = Some(first);
        while let Some(l) = lead {
            let nib = l.0[depth];
            children.push((nib, self.node(depth + 1, l)?));
            lead = self.take_under(&key, depth)?;
        }
        if children.len() == 1 {
            let (nib, child) = children.pop().expect("one child");
            return Ok(child.below(nib));
        }
        let mut refs: [NodeRef; 16] = Default::default();
        for (nib, child) in children {
            refs[nib as usize] = NodeRef::of(&child.rlp());
        }
        Ok(Pending::Branch(branch_rlp(&refs)))
    }
}

/// A decoded node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Leaf { path: Vec<u8>, value: Vec<u8> },
    Extension { path: Vec<u8>, child: NodeRef },
    Branch { children: Box<[NodeRef; 16]> },
}

impl Node {
    /// Decodes a node of the state trie, refusing what a canonical trie of 32-byte keys
    /// does not have and the node itself shows: a branch with a value (no key ends in a
    /// branch) or with fewer than two children, an extension with an empty path, to nothing
    /// or to an embedded node that is not a branch, a leaf with an empty value, an embedded
    /// child that is not a node, and every non-canonical RLP form. Two checks need the
    /// node's place and are the walk's: path lengths against the depth, and a hashed
    /// extension child that must be a branch. Embedded children are accepted, as storage
    /// tries have them; the account trie has none (docs/state1.md), and refusing them there
    /// is the account reader's check.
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
/// its path in order (as geth's `eth_getProof` returns them). Returns the leaf's value, or
/// `None` when the proof shows the key is absent. Every node must be the one its parent
/// names, and a node below an extension must be a branch. The empty trie is proven by an
/// empty proof, as geth gives it (other clients may answer with the node `0x80`, which is
/// refused). The walk is [`NodeWalk`]'s, fed the proof's nodes in order.
pub fn walk_proof(root: B256, key: &B256, proof: &[Vec<u8>]) -> Result<Option<Vec<u8>>> {
    if root == super::account::EMPTY_ROOT {
        ensure!(proof.is_empty(), "trie: proof nodes for the empty trie");
    }
    let mut walk = NodeWalk::new(root, key);
    let mut nodes = proof.iter();
    loop {
        match walk.next() {
            Walk::Done(value) => {
                ensure!(
                    nodes.next().is_none(),
                    "trie: proof goes on past where the walk ends"
                );
                return Ok(value);
            }
            Walk::Node(_) => {
                let n = nodes
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("trie: proof ends early"))?;
                walk.feed(n)?;
            }
        }
    }
}

/// A node the walk refuses although its hash is the one asked for: its bytes are fixed by
/// the hash, so another copy is the same and the trie under this root is not one the walk
/// can read. Carried as the context of such a refusal; any other refusal (a hash that does
/// not match) concerns the copy fed, and another copy may be right. It is the refusal
/// itself, its message the whole of the refusal's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotATrie(pub String);

impl NotATrie {
    /// Marks `e` as a refusal that every copy of the node would meet.
    pub fn mark(e: anyhow::Error) -> anyhow::Error {
        anyhow::Error::new(NotATrie(format!("{e:#}")))
    }
}

impl std::fmt::Display for NotATrie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotATrie {}

/// What a [`NodeWalk`] needs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Walk {
    /// The RLP of the node whose keccak256 is this hash.
    Node(B256),
    /// The leaf's value, or `None` when the key is proven absent.
    Done(Option<Vec<u8>>),
}

/// The walk of [`walk_proof`] without I/O: it asks for one node at a time by its hash
/// ([`Walk::Node`]), the caller fetches it from wherever nodes are kept and hands its RLP to
/// [`NodeWalk::feed`], until the walk answers with [`Walk::Done`]. Embedded children are
/// followed without asking. A refused node is not taken: the walk stays where it was and
/// asks for the same hash again. Only a node whose hash does not match is worth fetching
/// elsewhere; a refusal carrying [`NotATrie`] will come again from any copy.
#[derive(Debug, Clone)]
pub struct NodeWalk {
    key: [u8; 64],
    /// The nibbles of the key above the node asked for.
    depth: usize,
    /// The hash of the node asked for, or the walk's answer.
    state: WalkState,
    /// Whether the node asked for is the child of an extension (so must be a branch).
    below_extension: bool,
}

#[derive(Debug, Clone)]
enum WalkState {
    Want(B256),
    Done(Option<Vec<u8>>),
}

impl NodeWalk {
    /// A walk of `key` down the trie whose root hash is `root`. The empty trie's root
    /// proves every key absent at once.
    pub fn new(root: B256, key: &B256) -> Self {
        let state = if root == super::account::EMPTY_ROOT {
            WalkState::Done(None)
        } else {
            WalkState::Want(root)
        };
        Self {
            key: nibbles(key),
            depth: 0,
            state,
            below_extension: false,
        }
    }

    /// What the walk needs next.
    pub fn next(&self) -> Walk {
        match &self.state {
            WalkState::Want(h) => Walk::Node(*h),
            WalkState::Done(v) => Walk::Done(v.clone()),
        }
    }

    /// Takes the RLP of the node [`NodeWalk::next`] asked for, and follows the key through
    /// it and through any embedded nodes below it.
    pub fn feed(&mut self, node_rlp: &[u8]) -> Result<()> {
        let WalkState::Want(h) = self.state else {
            bail!("trie: a node fed to a finished walk");
        };
        ensure!(
            keccak256(node_rlp) == h,
            "trie: proof node is not the one its parent names"
        );
        (|| {
            // Below the root a node shorter than 32 bytes is embedded, never hashed.
            ensure!(
                self.depth == 0 || node_rlp.len() >= 32,
                "trie: a node of {} bytes referenced by hash",
                node_rlp.len()
            );
            let mut next = self.clone();
            next.descend(node_rlp.to_vec())?;
            *self = next;
            Ok(())
        })()
        .map_err(NotATrie::mark)
    }

    fn descend(&mut self, mut node_rlp: Vec<u8>) -> Result<()> {
        let key = self.key;
        loop {
            let node = Node::decode(&node_rlp)?;
            ensure!(
                !self.below_extension || matches!(node, Node::Branch { .. }),
                "trie: an extension to a node that is not a branch"
            );
            self.below_extension = matches!(node, Node::Extension { .. });
            let depth = self.depth;
            let child = match node {
                Node::Leaf { path, value } => {
                    ensure!(
                        path.len() == 64 - depth,
                        "trie: leaf path of {} nibbles at depth {depth}",
                        path.len()
                    );
                    self.state = WalkState::Done((key[depth..] == path[..]).then_some(value));
                    return Ok(());
                }
                Node::Extension { path, child } => {
                    // A branch must follow, so the path ends before the key does.
                    ensure!(
                        depth + path.len() < 64,
                        "trie: extension past the key at depth {depth}"
                    );
                    if key[depth..depth + path.len()] != path[..] {
                        self.state = WalkState::Done(None);
                        return Ok(());
                    }
                    self.depth += path.len();
                    child
                }
                Node::Branch { children } => {
                    ensure!(depth < 64, "trie: branch below a full key");
                    self.depth += 1;
                    children[key[depth] as usize].clone()
                }
            };
            match child {
                NodeRef::Empty => {
                    self.state = WalkState::Done(None);
                    return Ok(());
                }
                NodeRef::Hash(h) => {
                    self.state = WalkState::Want(h);
                    return Ok(());
                }
                NodeRef::Inline(n) => node_rlp = n,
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
    fn the_streamed_root_is_alloy_tries_and_subtree_rlps() {
        // Short values next to keys that share all but a nibble: embedded leaves and
        // branches, as in a storage trie.
        for (n, seed) in [(0, 0), (1, 1), (2, 2), (3, 3), (17, 4), (200, 5), (3000, 6)] {
            let entries: Vec<(B256, Vec<u8>)> = keys(n, seed)
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k, vec![i as u8 | 1; 1 + i % 3]))
                .collect();
            let streamed = streamed_root(entries.iter().cloned().map(Ok)).unwrap();
            assert_eq!(streamed, reference_root(&entries), "{n} keys");
            assert_eq!(
                streamed,
                root_hash(subtree_rlp(&entries, 0).unwrap().as_deref()),
                "{n} keys"
            );
        }
        let two = keys(2, 9);
        let back = [(two[1], vec![1]), (two[0], vec![1])];
        assert!(streamed_root(back.iter().cloned().map(Ok)).is_err());
        let three = keys(3, 10);
        let mut sorted = three.clone();
        sorted.sort();
        let jumbled = [sorted[0], sorted[2], sorted[1]].map(|k| Ok((k, vec![1])));
        assert!(streamed_root(jumbled).is_err());
        let same = [(two[0], vec![1]), (two[0], vec![2])];
        assert!(streamed_root(same.iter().cloned().map(Ok)).is_err());
        assert!(streamed_root([Ok((two[0], vec![]))]).is_err());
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
        let err = walk_proof(keccak256(&ext), &B256::ZERO, &[ext]).unwrap_err();
        assert!(err.to_string().contains("extension past the key"), "{err}");
    }

    #[test]
    fn only_a_node_that_is_not_the_one_asked_for_is_worth_another_copy() {
        let key = B256::repeat_byte(0xab);
        // The hash matches, the walk cannot take the node: every copy is the same.
        let short = leaf_rlp(&nibbles(&key)[1..], b"v");
        let mut walk = NodeWalk::new(keccak256(&short), &key);
        let err = walk.feed(&short).unwrap_err();
        assert!(err.is::<NotATrie>(), "{err:#}");
        assert_eq!(format!("{err:#}"), err.to_string(), "one message, once");
        let bad = vec![0xc0 | 3, 1, 2];
        let mut walk = NodeWalk::new(keccak256(&bad), &key);
        assert!(walk.feed(&bad).unwrap_err().is::<NotATrie>());
        // Another node than the one asked for, and a node fed to a finished walk: unmarked.
        let full = leaf_rlp(&nibbles(&key), b"v");
        let mut walk = NodeWalk::new(keccak256(&full), &key);
        assert!(!walk.feed(&short).unwrap_err().is::<NotATrie>());
        walk.feed(&full).unwrap();
        assert_eq!(walk.next(), Walk::Done(Some(b"v".to_vec())));
        assert!(!walk.feed(&full).unwrap_err().is::<NotATrie>());
    }

    /// The nodes on `key`'s path through the trie of `entries`, as a proof lists them: the
    /// root, then every node its parent references by hash.
    fn proof_for(entries: &[(B256, Vec<u8>)], key: &B256) -> Vec<Vec<u8>> {
        let k = nibbles(key);
        let (mut out, mut d, mut ents) = (vec![], 0, entries.to_vec());
        while let Some(rlp) = subtree_rlp(&ents, d).unwrap() {
            if out.is_empty() || rlp.len() >= 32 {
                out.push(rlp.clone());
            }
            match Node::decode(&rlp).unwrap() {
                Node::Leaf { .. } => break,
                Node::Extension { path, .. } if k[d..d + path.len()] == path[..] => d += path.len(),
                Node::Extension { .. } => break,
                Node::Branch { .. } => {
                    ents.retain(|(e, _)| nibbles(e)[d] == k[d]);
                    d += 1;
                }
            }
        }
        out
    }

    fn key_with_last(nibble: u8) -> B256 {
        B256::with_last_byte(nibble)
    }

    #[test]
    fn walk_proof_follows_extensions_embedded_nodes_and_leaves() {
        // Two keys that differ in their last nibble: an extension of 63 nibbles, a branch at
        // depth 63 and two leaves with empty paths. Short values embed the branch and both
        // leaves in the extension; long ones hash them.
        for value_len in [1usize, 40] {
            let entries: Vec<(B256, Vec<u8>)> = (0..2u8)
                .map(|i| (key_with_last(i), vec![i + 1; value_len]))
                .collect();
            let root = root_hash(subtree_rlp(&entries, 0).unwrap().as_deref());
            let proofs: Vec<_> = entries
                .iter()
                .map(|(k, _)| proof_for(&entries, k))
                .collect();
            assert_eq!(proofs[0].len(), if value_len == 1 { 1 } else { 3 });
            for ((k, v), p) in entries.iter().zip(&proofs) {
                assert_eq!(walk_proof(root, k, p).unwrap().as_ref(), Some(v));
            }
            // Leaving the extension, and an empty slot of the branch.
            let mut off = key_with_last(0);
            off.0[10] = 0x40;
            let empty_slot = key_with_last(2);
            for absent in [off, empty_slot] {
                let p = proof_for(&entries, &absent);
                assert_eq!(walk_proof(root, &absent, &p).unwrap(), None, "{absent}");
                // One node more is refused.
                let mut longer = p.clone();
                longer.push(proofs[0].last().unwrap().clone());
                assert!(walk_proof(root, &absent, &longer).is_err());
            }
        }
        // A root branch over two leaves; a key that shares only its first nibble with one.
        let mut a = B256::repeat_byte(0x11);
        let mut b = B256::repeat_byte(0x22);
        a.0[31] = 1;
        b.0[31] = 2;
        let entries = vec![(a, vec![7u8; 40]), (b, vec![8u8; 40])];
        let root = root_hash(subtree_rlp(&entries, 0).unwrap().as_deref());
        let mut other = a;
        other.0[5] = 0x99;
        let p = proof_for(&entries, &other);
        assert_eq!(p.len(), 2, "the branch and the leaf of a");
        assert_eq!(walk_proof(root, &other, &p).unwrap(), None);
        let mut longer = p.clone();
        longer.push(p[1].clone());
        assert!(walk_proof(root, &other, &longer).is_err(), "past a leaf");
        // A leaf of 3 bytes named by hash instead of embedded is refused.
        let small = leaf_rlp(&[], &[1]);
        assert_eq!(small.len(), 3);
        let mut two: [NodeRef; 16] = Default::default();
        two[0] = NodeRef::Hash(keccak256(&small));
        two[1] = NodeRef::Hash(keccak256(&small));
        let branch = branch_rlp(&two);
        let ext = extension_rlp(&[0; 63], &NodeRef::of(&branch));
        let err = walk_proof(keccak256(&ext), &B256::ZERO, &[ext, branch, small]).unwrap_err();
        assert!(err.to_string().contains("referenced by hash"), "{err}");
        assert!(
            subtree_rlp(&[(B256::ZERO, vec![])], 0).is_err(),
            "a leaf with an empty value"
        );
        // An extension whose hashed child is a leaf is refused.
        let leaf = leaf_rlp(&[5; 62], &[9u8; 40]);
        let ext = extension_rlp(&[1, 2], &NodeRef::of(&leaf));
        let key = B256::from_slice(&[0x12; 32]);
        let err = walk_proof(keccak256(&ext), &key, &[ext, leaf]).unwrap_err();
        assert!(err.to_string().contains("not a branch"), "{err}");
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
        // An embedded child that is not a node, and trailing bytes after a reference.
        let mut bad: [NodeRef; 16] = Default::default();
        bad[0] = NodeRef::Inline(vec![0xc0]);
        bad[1] = NodeRef::Hash(B256::ZERO);
        assert!(Node::decode(&branch_rlp(&bad)).is_err());
        assert!(NodeRef::decode(&[0x80, 0x00]).is_err());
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
