//! A slice's section 8, the small codes (docs/state1-storage.md, *Small codes*): every code
//! of at most [`MAX_PACKED_CODE`] bytes that the slice's blocks gave an account, packed by
//! code hash into as few records as their bytes need, instead of one code record each. An
//! EIP-7702 delegation is a code of 23 bytes, and every target makes another one.
//!
//! The records are a search tree over the code hashes. Its **leaves** hold the codes in
//! ascending order of their hash, each filled before the next is begun; the hashes are not
//! written, since a reader computes them. An **index** names its children, one height lower
//! and numbered without a gap, by a separator between each two. The one record at the top,
//! the **root**, has an identifier of its own, so a reader starts there knowing nothing but
//! the slice; most slices are a root that is a leaf. Whoever picks the codes picks their
//! hashes too, but not how full a record is: a crowded range of hashes costs no more than
//! any other (which a cut by hash prefix, as the other sections have, could not say).
//!
//! Nothing proves the tree. A code found is checked by its hash, and one that is not there
//! is looked for in its code record, where every longer code is.

use super::read::Fetch;
use super::records::{MAX_RECORD, end, finish, reader};
use crate::format::{HEADER_LEN, header};
use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};

/// `CodeTreeRecord`: a leaf or an index of a tree of small codes.
pub const KIND_CODE_TREE: u8 = 48;

/// The longest code a tree holds; a longer one has a code record of its own
/// (`super::storage::CodeRec`), and no code has both in a slice.
pub const MAX_PACKED_CODE: usize = 255;

/// The most heights a tree has. An index names at least 119 children (a separator is at
/// most 32 bytes), so a tree of five heights holds more leaves than a slice has codes.
const MAX_HEIGHT: u8 = 8;

/// Whether `code` belongs in the tree: not empty, and at most [`MAX_PACKED_CODE`] bytes.
pub fn is_packed(code: &[u8]) -> bool {
    (1..=MAX_PACKED_CODE).contains(&code.len())
}

/// The identifiers of a tree's records.
pub mod id {
    use super::*;

    /// The root of section 8 of the level-`k` slice whose last block has hash `h`.
    pub fn root(chain: u64, k: u8, h: &B256) -> B256 {
        keccak256(format!("eth:{chain}:state1:slice:{k}:{h:#x}:8"))
    }

    /// Record `i` at `height` (0 for a leaf) below the root.
    pub fn at(chain: u64, k: u8, h: &B256, height: u8, i: u32) -> B256 {
        keccak256(format!(
            "eth:{chain}:state1:slice:{k}:{h:#x}:8:{height}:{i}"
        ))
    }
}

/// A record of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeTree {
    /// Height 0: codes in ascending order of their hash. Empty only as the root of a slice
    /// without a small code.
    Leaf(Vec<(B256, Vec<u8>)>),
    /// Height 1 and up: the number of its first child, and between each two children the
    /// separator: at or below the first hash under the right one, above every hash under
    /// the left one, as byte strings.
    Index {
        height: u8,
        first: u32,
        separators: Vec<Vec<u8>>,
    },
}

/// The bytes before a leaf's codes: the header, the height and the count.
const LEAF_HEAD: usize = HEADER_LEN + 1 + 2;
/// The bytes before an index's separators: a leaf's, and the first child's number.
const INDEX_HEAD: usize = LEAF_HEAD + 4;

impl CodeTree {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut buf = header(KIND_CODE_TREE);
        match self {
            Self::Leaf(codes) => {
                buf.push(0);
                buf.extend(u16::try_from(codes.len())?.to_be_bytes());
                for (_, c) in codes {
                    buf.push(u8::try_from(c.len())?);
                    buf.extend(c);
                }
            }
            Self::Index {
                height,
                first,
                separators,
            } => {
                buf.push(*height);
                buf.extend(first.to_be_bytes());
                buf.extend(u16::try_from(separators.len())?.to_be_bytes());
                for s in separators {
                    buf.push(u8::try_from(s.len())?);
                    buf.extend(s);
                }
            }
        }
        let rec = finish(buf)?;
        ensure!(
            Self::decode(&rec)? == *self,
            "state1: a code tree record that does not read back"
        );
        Ok(rec)
    }

    /// Decodes a record of the tree, refusing an empty code, codes or separators out of
    /// order, and a height over the limit. An index may have one child, the last of its
    /// height.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = reader(buf, KIND_CODE_TREE)?;
        let height = r.u8()?;
        let t = if height == 0 {
            let count = r.u16()? as usize;
            let mut codes: Vec<(B256, Vec<u8>)> = Vec::with_capacity(count.min(r.0.len() / 2));
            for _ in 0..count {
                let len = r.u8()? as usize;
                ensure!(len > 0, "state1: an empty code in a code tree");
                let code = r.take(len)?;
                let hash = keccak256(code);
                ensure!(
                    codes.last().is_none_or(|(l, _)| *l < hash),
                    "state1: codes out of order in a code tree"
                );
                codes.push((hash, code.to_vec()));
            }
            Self::Leaf(codes)
        } else {
            ensure!(
                height <= MAX_HEIGHT,
                "state1: a code tree of height {height}"
            );
            let first = r.u32()?;
            let count = r.u16()? as usize;
            ensure!(
                first.checked_add(count as u32).is_some(),
                "state1: a code tree index from child {first} on"
            );
            let mut separators: Vec<Vec<u8>> = Vec::with_capacity(count.min(r.0.len() / 2));
            for _ in 0..count {
                let len = r.u8()? as usize;
                ensure!(
                    (1..=32).contains(&len),
                    "state1: a code tree separator of {len} bytes"
                );
                let s = r.take(len)?;
                ensure!(
                    separators.last().is_none_or(|l| &l[..] < s),
                    "state1: separators out of order in a code tree"
                );
                separators.push(s.to_vec());
            }
            Self::Index {
                height,
                first,
                separators,
            }
        };
        end(&r)?;
        Ok(t)
    }
}

/// The shortest prefix of `next` that `last`, the hash before it, does not start with.
fn separator(last: &B256, next: &B256) -> Vec<u8> {
    let same = last.iter().zip(next.iter()).take_while(|(a, b)| a == b);
    next[..same.count() + 1].to_vec()
}

/// The node being filled at one height: `node`, its bytes so far, and the separator before
/// it (empty for the first).
struct Open {
    node: CodeTree,
    size: usize,
    before: Vec<u8>,
}

/// One height of the tree as it is written: how many nodes are closed, and the open one.
#[derive(Default)]
struct Height {
    closed: u32,
    open: Option<Open>,
}

/// Writes a tree from its codes in ascending order of their hash, each record as soon as it
/// is full, so that the codes need not be in memory.
struct Tree<'a> {
    chain: u64,
    level: u8,
    hash: &'a B256,
    heights: Vec<Height>,
}

impl Tree<'_> {
    /// Closes the open node at `height`, whose number its parent takes.
    fn close(
        &mut self,
        height: usize,
        sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let h = &mut self.heights[height];
        let Some(open) = h.open.take() else {
            bail!("state1: no open code tree record at height {height}")
        };
        let i = h.closed;
        h.closed = i
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("state1: too many code tree records"))?;
        let at = u8::try_from(height)?;
        sink(
            id::at(self.chain, self.level, self.hash, at, i),
            open.node.encode()?,
        )?;
        self.child(height + 1, i, open.before, sink)
    }

    /// Adds child `i`, with the separator before it, to the open index at `height`.
    fn child(
        &mut self,
        height: usize,
        i: u32,
        before: Vec<u8>,
        sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        if self.heights.len() == height {
            self.heights.push(Height::default());
        }
        if let Some(o) = &mut self.heights[height].open {
            if o.size + 1 + before.len() <= MAX_RECORD {
                let CodeTree::Index { separators, .. } = &mut o.node else {
                    bail!("state1: a leaf above a leaf")
                };
                o.size += 1 + before.len();
                separators.push(before);
                return Ok(());
            }
            self.close(height, sink)?;
        }
        self.heights[height].open = Some(Open {
            node: CodeTree::Index {
                height: u8::try_from(height)?,
                first: i,
                separators: vec![],
            },
            size: INDEX_HEAD,
            before,
        });
        Ok(())
    }
}

/// Writes section 8 of the slice of `level` whose last block has hash `hash`, from its small
/// codes in ascending order of their hash, each once. Every slice has a root, an empty leaf
/// where no block brought a small code.
pub fn section8(
    chain: u64,
    level: u8,
    hash: &B256,
    codes: impl Iterator<Item = Result<(B256, Vec<u8>)>>,
    sink: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
) -> Result<()> {
    let mut t = Tree {
        chain,
        level,
        hash,
        heights: vec![Height {
            closed: 0,
            open: Some(Open {
                node: CodeTree::Leaf(vec![]),
                size: LEAF_HEAD,
                before: vec![],
            }),
        }],
    };
    let mut last: Option<B256> = None;
    for c in codes {
        let (h, code) = c?;
        ensure!(
            is_packed(&code),
            "state1: code {h} of {} bytes in a code tree",
            code.len()
        );
        ensure!(
            last.is_none_or(|l| l < h),
            "state1: codes out of order for a code tree"
        );
        let before = last.map(|l| separator(&l, &h)).unwrap_or_default();
        last = Some(h);
        let full = |o: &Open| o.size + 1 + code.len() > MAX_RECORD;
        if t.heights[0].open.as_ref().is_some_and(full) {
            t.close(0, sink)?;
            t.heights[0].open = Some(Open {
                node: CodeTree::Leaf(vec![]),
                size: LEAF_HEAD,
                before,
            });
        }
        let Some(o) = &mut t.heights[0].open else {
            bail!("state1: no open leaf")
        };
        let CodeTree::Leaf(list) = &mut o.node else {
            bail!("state1: an index among the leaves")
        };
        o.size += 1 + code.len();
        list.push((h, code));
    }
    // From the leaves up: the first height with a single node is the root's.
    let mut height = 0;
    while t.heights[height].closed > 0 {
        t.close(height, sink)?;
        height += 1;
    }
    let Some(root) = t.heights[height].open.take() else {
        bail!("state1: a code tree without a root")
    };
    sink(id::root(chain, level, hash), root.node.encode()?)
}

/// The code with hash `want` in section 8 of a slice, `None` if it is not there. What the
/// tree says is not proved, only a code it gives.
pub fn find(
    chain: u64,
    level: u8,
    hash: &B256,
    want: &B256,
    fetch: &mut Fetch,
) -> Result<Option<Vec<u8>>> {
    let mut node = CodeTree::decode(&fetch(id::root(chain, level, hash))?)?;
    loop {
        let (below, i) = match node {
            CodeTree::Leaf(codes) => {
                return Ok(codes.into_iter().find(|(h, _)| h == want).map(|(_, c)| c));
            }
            CodeTree::Index {
                height,
                first,
                separators,
            } => {
                let i = separators.partition_point(|s| s[..] <= want[..]) as u32;
                (height - 1, first + i)
            }
        };
        node = CodeTree::decode(&fetch(id::at(chain, level, hash, below, i))?)?;
        let got = match &node {
            CodeTree::Leaf(codes) => {
                ensure!(!codes.is_empty(), "state1: an empty leaf below an index");
                0
            }
            CodeTree::Index { height, .. } => *height,
        };
        ensure!(
            got == below,
            "state1: a code tree record of height {got} at height {below}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const H: B256 = B256::repeat_byte(7);

    fn build(codes: &BTreeMap<B256, Vec<u8>>) -> BTreeMap<B256, Vec<u8>> {
        let mut out = BTreeMap::new();
        let it = codes.iter().map(|(h, c)| Ok((*h, c.clone())));
        section8(1, 3, &H, it, &mut |id, rec| {
            assert!(out.insert(id, rec).is_none(), "one identifier, one record");
            Ok(())
        })
        .unwrap();
        out
    }

    /// `n` codes of `len` bytes, by their hash.
    fn codes(n: u32, len: usize) -> BTreeMap<B256, Vec<u8>> {
        (0..n)
            .map(|i| {
                let mut c = vec![0xef; len];
                c[..4].copy_from_slice(&i.to_be_bytes());
                (keccak256(&c), c)
            })
            .collect()
    }

    fn look(recs: &BTreeMap<B256, Vec<u8>>, want: &B256) -> (Option<Vec<u8>>, usize) {
        let mut n = 0;
        let got = find(1, 3, &H, want, &mut |id| {
            n += 1;
            Ok(recs[&id].clone())
        });
        (got.unwrap(), n)
    }

    #[test]
    fn every_code_is_found_and_no_other() {
        // One leaf, two, one index, and an index above indexes.
        for (n, len, heights) in [(0, 23, 1), (170, 23, 1), (171, 23, 2), (40_000, 255, 3)] {
            let all = codes(n, len);
            let recs = build(&all);
            assert!(recs.values().all(|r| r.len() <= MAX_RECORD));
            for (h, c) in all.iter().step_by(all.len() / 500 + 1) {
                assert_eq!(look(&recs, h), (Some(c.clone()), heights), "{n} codes");
                // Its neighbours in the order of hashes: at the edges of the records too.
                let mut next = *h;
                next.0[31] ^= 1;
                assert_eq!(look(&recs, &next).0, None);
            }
            for h in [B256::ZERO, B256::repeat_byte(0xff)] {
                assert_eq!(look(&recs, &h).0, None);
            }
        }
    }

    #[test]
    fn an_index_of_one_child_is_read_like_any_other() {
        let all = codes(30_000, 255);
        let first = &build(&all)[&id::at(1, 3, &H, 1, 0)];
        let CodeTree::Index { separators, .. } = CodeTree::decode(first).unwrap() else {
            panic!("an index")
        };
        // One leaf more than the first index names, of 15 codes each.
        let n = 15 * (separators.len() + 1) + 1;
        let some: BTreeMap<_, _> = all.into_iter().take(n).collect();
        let recs = build(&some);
        let one = &recs[&id::at(1, 3, &H, 1, 1)];
        assert!(
            matches!(CodeTree::decode(one).unwrap(), CodeTree::Index { separators, .. } if separators.is_empty())
        );
        for (h, c) in some.iter().rev().take(40) {
            assert_eq!(look(&recs, h), (Some(c.clone()), 3));
        }
    }

    #[test]
    fn records_follow_the_bytes_of_the_codes() {
        for (n, len) in [(5_000u32, 23usize), (5_000, 45), (5_000, 255)] {
            let recs = build(&codes(n, len));
            // A leaf is full but for less than one more code.
            let per = (MAX_RECORD - LEAF_HEAD) / (1 + len);
            let leaves = (n as usize).div_ceil(per);
            assert_eq!(recs.len(), leaves + 1, "{n} codes of {len} bytes");
        }
    }

    #[test]
    fn a_crowded_range_of_hashes_costs_what_any_other_does() {
        // Codes whose hashes were searched for to share their first byte.
        let all: BTreeMap<B256, Vec<u8>> = codes(400_000, 23)
            .into_iter()
            .filter(|(h, _)| h[0] == 0x5a)
            .collect();
        assert!(all.len() > 1_300);
        let recs = build(&all);
        assert_eq!(recs.len(), all.len().div_ceil(170) + 1);
        for (h, c) in &all {
            assert_eq!(look(&recs, h).0.as_ref(), Some(c));
        }
    }

    #[test]
    fn separators_are_the_shortest_that_tell_two_hashes_apart() {
        let a = B256::repeat_byte(0x11);
        let mut b = a;
        b.0[4] = 0x12;
        assert_eq!(separator(&a, &b), vec![0x11, 0x11, 0x11, 0x11, 0x12]);
        let mut c = a;
        c.0[31] = 0x12;
        assert_eq!(separator(&a, &c), c.to_vec(), "all 32 bytes");
    }

    #[test]
    fn a_tree_that_is_not_one_is_refused() {
        let two: Vec<(B256, Vec<u8>)> = codes(2, 23).into_iter().collect();
        let leaf = |c: &[(B256, Vec<u8>)]| CodeTree::Leaf(c.to_vec()).encode();
        assert!(leaf(&two).is_ok());
        assert!(leaf(&[]).is_ok(), "a slice without small codes");
        assert!(leaf(&[two[1].clone(), two[0].clone()]).is_err());
        assert!(leaf(&[two[0].clone(), two[0].clone()]).is_err());
        assert!(leaf(&[(keccak256([]), vec![])]).is_err());
        let index = |height, first, s: &[&[u8]]| {
            CodeTree::Index {
                height,
                first,
                separators: s.iter().map(|s| s.to_vec()).collect(),
            }
            .encode()
        };
        assert!(index(1, 0, &[&[5], &[5, 1]]).is_ok());
        assert!(
            index(1, 0, &[]).is_ok(),
            "one child: the last of its height"
        );
        assert!(index(1, 0, &[&[5, 1], &[5]]).is_err());
        assert!(index(1, 0, &[&[]]).is_err());
        assert!(index(1, 0, &[&[5; 33]]).is_err());
        assert!(index(1, u32::MAX, &[&[5]]).is_err());
        assert!(index(MAX_HEIGHT + 1, 0, &[&[5]]).is_err());
        let mut long = leaf(&two).unwrap();
        long.push(0);
        assert!(CodeTree::decode(&long).is_err(), "trailing bytes");

        // Codes the section does not take.
        let write =
            |c: Vec<(B256, Vec<u8>)>| section8(1, 0, &H, c.into_iter().map(Ok), &mut |_, _| Ok(()));
        assert!(write(vec![two[1].clone(), two[0].clone()]).is_err());
        assert!(write(vec![(B256::ZERO, vec![1; 256])]).is_err());
        assert!(write(vec![(B256::ZERO, vec![])]).is_err());

        // A child of another height, or an empty one, below an index.
        let root = index(1, 0, &[&[0x80]]).unwrap();
        for child in [leaf(&[]).unwrap(), root.clone()] {
            let got = find(1, 3, &H, &two[0].0, &mut |i| {
                Ok(if i == id::root(1, 3, &H) {
                    root.clone()
                } else {
                    child.clone()
                })
            });
            assert!(got.is_err());
        }
    }

    #[test]
    fn identifiers_are_the_documents() {
        let h = format!("{H:#x}");
        assert_eq!(
            id::root(1, 3, &H),
            keccak256(format!("eth:1:state1:slice:3:{h}:8"))
        );
        assert_eq!(
            id::at(1, 3, &H, 1, 12),
            keccak256(format!("eth:1:state1:slice:3:{h}:8:1:12"))
        );
    }
}
