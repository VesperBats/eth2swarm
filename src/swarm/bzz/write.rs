//! Writing Mantaray 0.2 manifests on the client, chunk by chunk, so that a site can be
//! uploaded through `POST /chunks` to any node (Wasp takes no `/bzz` uploads) and gets the
//! same reference wherever it goes.
//!
//! The layout is Bee's and bee-js's, as [`parse_node`](super::parse_node) reads it: a zero
//! obfuscation key, 32-byte references, forks in byte order, prefixes of at most 30 bytes, the
//! metadata as JSON padded with newlines to a multiple of 32 bytes. Nothing is random and
//! nothing is erasure-coded (each node is stored as a plain chunk tree), so the same paths,
//! entries and metadata, added in the same order, always give the same reference
//! (`site-publish` adds them in name order). The order can matter where a path is longer than
//! 30 bytes below the node it forks from. As in Bee, a new fork takes the first 30 bytes: added
//! first, such a path is cut at 30 bytes, and a path added later that parts from it within
//! them splits that fork where they part, which keeps the cut at 30 (`a×10 b×25` then
//! `a×10 c`: forks of 10, 20 and 5 bytes). Added after the shorter one, its rest below the
//! split is a fork of its own (10, then 25).

use std::collections::BTreeMap;

use alloy::primitives::{B256, keccak256};
use anyhow::{Result, ensure};

use super::{Feed, MAX_PATH, PREFIX_MAX, TYPE_METADATA, VERSION_02};
use crate::swarm::file::{ChunkSink, file_tree};

/// The fork leads to a node with an entry (a file, or `/` with the root's metadata).
const TYPE_VALUE: u8 = 0x02;
/// The fork leads to a node with forks of its own.
const TYPE_EDGE: u8 = 0x04;
/// The fork's prefix holds a `/` after its first byte (Bee: `bytes.IndexRune(path, '/') > 0`).
const TYPE_PATH_SEPARATOR: u8 = 0x08;

#[derive(Default)]
struct TrieNode {
    entry: Option<B256>,
    metadata: BTreeMap<String, String>,
    /// By the prefix's first byte: the prefix and the node it leads to.
    forks: BTreeMap<u8, (Vec<u8>, TrieNode)>,
}

/// A manifest being built: paths with their entries and metadata.
#[derive(Default)]
pub struct Manifest {
    root: TrieNode,
}

impl Manifest {
    /// Adds `path` with its entry (a file reference; zero for `/`, which carries the root's
    /// metadata) and the metadata of the fork that leads to it. A path is added once.
    pub fn add(
        &mut self,
        path: &[u8],
        entry: B256,
        metadata: BTreeMap<String, String>,
    ) -> Result<()> {
        ensure!(
            !path.is_empty() && path.len() <= MAX_PATH,
            "a path of {} bytes",
            path.len()
        );
        let node = insert(&mut self.root, path);
        ensure!(
            node.entry.is_none(),
            "path {:?} added twice",
            String::from_utf8_lossy(path)
        );
        node.entry = Some(entry);
        node.metadata = metadata;
        Ok(())
    }

    /// Hands every chunk of the manifest's nodes to `out` (each node as a file, children before
    /// their parent) and returns the root reference.
    pub fn save(&self, out: &mut ChunkSink) -> Result<B256> {
        save(&self.root, out)
    }
}

/// The node at `path` below `node`, made (and existing forks split) as needed.
fn insert<'a>(node: &'a mut TrieNode, path: &[u8]) -> &'a mut TrieNode {
    if path.is_empty() {
        return node;
    }
    let first = path[0];
    let common = match node.forks.get(&first) {
        None => {
            let n = path.len().min(PREFIX_MAX);
            let (_, child) = node
                .forks
                .entry(first)
                .or_insert((path[..n].to_vec(), TrieNode::default()));
            return insert(child, &path[n..]);
        }
        Some((prefix, _)) => prefix.iter().zip(path).take_while(|(a, b)| a == b).count(),
    };
    let (prefix, _) = &node.forks[&first];
    if common < prefix.len() {
        // The path leaves the prefix part way: a node in between takes the prefix's rest.
        let (prefix, child) = node.forks.remove(&first).unwrap();
        let mut mid = TrieNode::default();
        mid.forks
            .insert(prefix[common], (prefix[common..].to_vec(), child));
        node.forks.insert(first, (prefix[..common].to_vec(), mid));
    }
    let (_, child) = node.forks.get_mut(&first).unwrap();
    insert(child, &path[common..])
}

fn save(node: &TrieNode, out: &mut ChunkSink) -> Result<B256> {
    // The obfuscation key: zero, so the node is stored as it is.
    let mut d = vec![0u8; 32];
    d.extend_from_slice(&keccak256(VERSION_02.as_bytes())[..31]);
    d.push(32);
    d.extend_from_slice(node.entry.unwrap_or_default().as_slice());
    let mut bitmap = [0u8; 32];
    for b in node.forks.keys() {
        bitmap[*b as usize / 8] |= 1 << (b % 8);
    }
    d.extend_from_slice(&bitmap);
    for (prefix, child) in node.forks.values() {
        let reference = save(child, out)?;
        let mut t = 0;
        if child.entry.is_some() {
            t |= TYPE_VALUE;
        }
        if !child.forks.is_empty() {
            t |= TYPE_EDGE;
        }
        if prefix[1..].contains(&b'/') {
            t |= TYPE_PATH_SEPARATOR;
        }
        if !child.metadata.is_empty() {
            t |= TYPE_METADATA;
        }
        d.push(t);
        d.push(prefix.len() as u8);
        let mut p = prefix.clone();
        p.resize(PREFIX_MAX, 0);
        d.extend_from_slice(&p);
        d.extend_from_slice(reference.as_slice());
        if !child.metadata.is_empty() {
            let mut m = serde_json::to_vec(&child.metadata)?;
            while (m.len() + 2) % 32 != 0 {
                m.push(b'\n');
            }
            ensure!(
                m.len() <= u16::MAX as usize,
                "metadata of {} bytes",
                m.len()
            );
            d.extend_from_slice(&(m.len() as u16).to_be_bytes());
            d.extend_from_slice(&m);
        }
    }
    file_tree(&d, out)
}

/// The feed manifest of `feed` as bee-js's `createFeedManifest` writes it: `/` with the
/// feed's owner, topic and type. Returns its reference; its chunks go to `out`.
pub fn feed_manifest(feed: &Feed, out: &mut ChunkSink) -> Result<B256> {
    let mut m = Manifest::default();
    m.add(
        b"/",
        B256::ZERO,
        BTreeMap::from([
            (
                "swarm-feed-owner".to_string(),
                alloy::hex::encode(feed.owner),
            ),
            (
                "swarm-feed-topic".to_string(),
                alloy::hex::encode(feed.topic),
            ),
            ("swarm-feed-type".to_string(), "Sequence".to_string()),
        ]),
    )?;
    m.save(out)
}

#[cfg(test)]
mod tests {
    use super::super::tests::Mem;
    use super::super::{Feed, lookup, lookup_file, parse_node, root_metadata};
    use super::*;
    use crate::swarm::file::chunk_wire;
    use alloy::primitives::Address;

    fn save_into(m: &Manifest, mem: &Mem) -> B256 {
        m.save(&mut |_, span, payload| {
            mem.put(chunk_wire(span, payload));
            Ok(())
        })
        .unwrap()
    }

    fn meta(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn writes_the_webapp_feed_manifest_byte_for_byte_as_bee_js() {
        // The production feed manifest that ENS names (docs/mainnet-run.md), written by
        // bee-js: the test `parses_the_webapp_feed_manifest_as_bee_wrote_it` holds its bytes.
        let feed = Feed {
            owner: "0xf234bf24d08b794704a2ef11d60ffe967a904d16"
                .parse::<Address>()
                .unwrap(),
            topic: keccak256("eth2swarm-webapp"),
        };
        let r = feed_manifest(&feed, &mut |_, _, _| Ok(())).unwrap();
        assert_eq!(
            r,
            "8a7201176f051d2cbb84ab7eccf4d940c9d4b13949fe7fba9f14dd0360e0b251"
                .parse::<B256>()
                .unwrap()
        );
    }

    #[tokio::test]
    async fn every_path_reads_back_with_its_metadata() {
        let mem = Mem::default();
        let mut m = Manifest::default();
        let long = "v/0123456789abcdef/src/a-file-name-of-more-than-thirty-bytes.mjs";
        let paths = [
            "index.html",
            "src/main.mjs",
            "src/main.mjs.map",
            "src/mail.mjs",
            long,
            "v/0123456789abcdef/x.css",
            "v/0123456789abcdee/style.css",
            "a",
            "a/b",
        ];
        let mut refs = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            let r = mem.file(format!("file {i}").as_bytes());
            refs.push(r);
            m.add(p.as_bytes(), r, meta(&[("Filename", p)])).unwrap();
        }
        m.add(
            b"/",
            B256::ZERO,
            meta(&[("website-index-document", "index.html")]),
        )
        .unwrap();
        let root = save_into(&m, &mem);

        for (p, r) in paths.iter().zip(&refs) {
            let (e, md) = lookup_file(&mem, root, p.as_bytes())
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{p}"));
            assert_eq!((e, md["Filename"].as_str()), (*r, *p));
        }
        for missing in [
            "",
            "src/",
            "src/main",
            "v/0123456789abcdef/",
            "b",
            "index.htm",
        ] {
            assert!(
                lookup_file(&mem, root, missing.as_bytes())
                    .await
                    .unwrap()
                    .is_none(),
                "{missing:?}"
            );
        }
        assert_eq!(
            root_metadata(&mem, root).await.unwrap()["website-index-document"],
            "index.html"
        );
        // A split leaves a node without an entry where two paths part.
        let (node, _) = lookup(&mem, root, b"v/0123456789abcdef/")
            .await
            .unwrap()
            .unwrap();
        assert!(node.entry.is_none());
        let lens: Vec<usize> = node.forks.iter().map(|f| f.prefix.len()).collect();
        assert_eq!(lens, vec![11, 5]);
        // A path longer than a prefix takes a chain of nodes, 30 bytes per fork.
        let (node, _) = lookup(&mem, root, b"v/0123456789abcdef/src/a-file-")
            .await
            .unwrap()
            .unwrap();
        let lens: Vec<usize> = node.forks.iter().map(|f| f.prefix.len()).collect();
        assert_eq!(lens, vec![30]);
    }

    /// Short paths: the order they are added in does not matter (for long ones it can, as in
    /// Bee; see the module's doc and the next test).
    #[test]
    fn the_reference_of_short_paths_does_not_depend_on_the_order_they_are_added_in() {
        let entries: Vec<(String, B256)> = (0..40)
            .map(|i| (format!("d{}/f{i}.js", i % 3), keccak256([i as u8])))
            .collect();
        let build = |order: &mut dyn Iterator<Item = &(String, B256)>| {
            let mut m = Manifest::default();
            for (p, r) in order {
                m.add(p.as_bytes(), *r, meta(&[("Filename", p)])).unwrap();
            }
            m.save(&mut |_, _, _| Ok(())).unwrap()
        };
        let a = build(&mut entries.iter());
        let b = build(&mut entries.iter().rev());
        assert_eq!(a, b);
    }

    #[test]
    fn the_reference_of_long_paths_can_depend_on_the_order() {
        let long = format!("{}{}", "a".repeat(10), "b".repeat(25));
        let short = format!("{}c", "a".repeat(10));
        let build = |paths: [&str; 2]| {
            let mut m = Manifest::default();
            for p in paths {
                m.add(p.as_bytes(), keccak256(p), BTreeMap::new()).unwrap();
            }
            m.save(&mut |_, _, _| Ok(())).unwrap()
        };
        // Long first: a×10 | b×20 | b×5; short first: a×10 | b×25.
        assert_ne!(build([&long, &short]), build([&short, &long]));
    }

    #[test]
    fn refuses_a_path_twice_and_an_empty_path() {
        let mut m = Manifest::default();
        m.add(b"x/y", B256::ZERO, BTreeMap::new()).unwrap();
        assert!(m.add(b"x/y", B256::ZERO, BTreeMap::new()).is_err());
        assert!(m.add(b"", B256::ZERO, BTreeMap::new()).is_err());
        // A path that only a split node holds so far is new.
        m.add(b"x/", B256::ZERO, BTreeMap::new()).unwrap();
    }

    #[test]
    fn sets_the_fork_types_as_bee_does() {
        let mem = Mem::default();
        let mut m = Manifest::default();
        m.add(b"a/b", keccak256("1"), BTreeMap::new()).unwrap();
        m.add(b"a/c", keccak256("2"), meta(&[("k", "v")])).unwrap();
        m.add(b"/", B256::ZERO, meta(&[("k", "v")])).unwrap();
        let root = save_into(&m, &mem);
        let wire = mem.0.lock().unwrap()[&root].clone();
        let node = parse_node(&wire[8..]).unwrap();
        let types: Vec<(Vec<u8>, u8)> = node
            .forks
            .iter()
            .map(|f| (f.prefix.clone(), f.node_type))
            .collect();
        // `/`: a value with metadata (as in bee-js's feed manifest, 0x12); `a/`: an edge
        // whose prefix's `/` is not its first byte.
        assert_eq!(
            types,
            vec![
                (b"/".to_vec(), TYPE_VALUE | TYPE_METADATA),
                (b"a/".to_vec(), TYPE_EDGE | TYPE_PATH_SEPARATOR)
            ]
        );
    }
}
