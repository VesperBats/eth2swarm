use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::swarm::file::{chunk_wire, file_tree};
use alloy::hex;
use alloy::signers::local::PrivateKeySigner;

/// Chunks in memory, by address (wire form).
#[derive(Clone, Default)]
pub(crate) struct Mem(pub Arc<Mutex<HashMap<B256, Vec<u8>>>>);

impl Mem {
    pub(crate) fn put(&self, wire: Vec<u8>) -> B256 {
        let a = cac_address(
            u64::from_le_bytes(wire[..8].try_into().unwrap()),
            &wire[8..],
        );
        self.0.lock().unwrap().insert(a, wire);
        a
    }

    /// Stores a file as Bee does without erasure coding; returns its reference.
    pub(crate) fn file(&self, data: &[u8]) -> B256 {
        file_tree(data, &mut |a, span, payload| {
            self.0.lock().unwrap().insert(a, chunk_wire(span, payload));
            Ok(())
        })
        .unwrap()
    }

    pub(crate) fn soc(&self, address: B256, wire: Vec<u8>) {
        self.0.lock().unwrap().insert(address, wire);
    }
}

impl ChunkSource for Mem {
    async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
        self.0
            .lock()
            .unwrap()
            .get(&address)
            .cloned()
            .with_context(|| format!("chunk {address} not found"))
    }
}

impl ChunkProbe for Mem {
    async fn chunk_if_any(&self, address: B256) -> Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().get(&address).cloned())
    }
}

/// A Mantaray 0.2 node in Bee's layout, with `key` as obfuscation key.
pub(crate) fn node_bytes(
    key: [u8; 32],
    entry: Option<B256>,
    forks: &[(u8, &[u8], B256, &str)],
) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend_from_slice(&keccak256(VERSION_02.as_bytes())[..31]);
    d.push(32);
    d.extend_from_slice(entry.unwrap_or_default().as_slice());
    let mut bitmap = [0u8; 32];
    let mut forks = forks.to_vec();
    forks.sort_by_key(|f| f.1[0]);
    for f in &forks {
        bitmap[f.1[0] as usize / 8] |= 1 << (f.1[0] % 8);
    }
    d.extend_from_slice(&bitmap);
    for (t, prefix, r, meta) in forks {
        let t = if meta.is_empty() {
            t
        } else {
            t | TYPE_METADATA
        };
        d.push(t);
        d.push(prefix.len() as u8);
        let mut p = prefix.to_vec();
        p.resize(PREFIX_MAX, 0);
        d.extend_from_slice(&p);
        d.extend_from_slice(r.as_slice());
        if !meta.is_empty() {
            // Padded with newlines to a multiple of 32 bytes, as Bee does.
            let mut m = meta.as_bytes().to_vec();
            while (m.len() + 2) % 32 != 0 {
                m.push(b'\n');
            }
            d.extend_from_slice(&(m.len() as u16).to_be_bytes());
            d.extend_from_slice(&m);
        }
    }
    for (i, b) in d.iter_mut().enumerate() {
        *b ^= key[i % 32];
    }
    let mut out = key.to_vec();
    out.extend_from_slice(&d);
    out
}

const VALUE: u8 = 0x02;
const EDGE: u8 = 0x04;

/// A site: `/` (index document), `index.html`, `a/b.css` and `a/c.js` (one edge node `a/`).
pub(crate) fn site(mem: &Mem, key: [u8; 32], index: &[u8]) -> B256 {
    let html = mem.file(index);
    let css = mem.file(b"body{}");
    let js = mem.file(&vec![7u8; 9000]);
    let leaf = |e: B256| mem.file(&node_bytes(key, Some(e), &[]));
    let slash = mem.file(&node_bytes(key, None, &[]));
    let a = mem.file(&node_bytes(
        key,
        None,
        &[
            (
                VALUE,
                b"b.css",
                leaf(css),
                r#"{"Content-Type":"text/css","Filename":"b.css"}"#,
            ),
            (VALUE, b"c.js", leaf(js), r#"{"Filename":"c.js"}"#),
        ],
    ));
    mem.file(&node_bytes(
        key,
        None,
        &[
            (
                VALUE,
                b"/",
                slash,
                r#"{"website-index-document":"index.html"}"#,
            ),
            (
                VALUE,
                b"index.html",
                leaf(html),
                r#"{"Content-Type":"text/html; charset=utf-8","Filename":"index.html"}"#,
            ),
            (EDGE, b"a/", a, ""),
        ],
    ))
}

/// A feed manifest for `feed`, as bee-js's `createFeedManifest` writes it.
pub(crate) fn feed_manifest(mem: &Mem, feed: &Feed) -> B256 {
    let meta = format!(
        r#"{{"swarm-feed-owner":"{}","swarm-feed-topic":"{}","swarm-feed-type":"Sequence"}}"#,
        hex::encode(feed.owner),
        hex::encode(feed.topic)
    );
    let slash = mem.file(&node_bytes([0; 32], None, &[]));
    mem.file(&node_bytes([0; 32], None, &[(VALUE, b"/", slash, &meta)]))
}

/// Update `index` of the feed of `signer`, a v1 payload (`timestamp ‖ reference`); returns
/// its address and wire form.
pub(crate) fn update(
    signer: &PrivateKeySigner,
    feed: &Feed,
    index: u64,
    target: B256,
) -> (B256, Vec<u8>) {
    let mut payload = 1_700_000_000u64.to_be_bytes().to_vec();
    payload.extend_from_slice(target.as_slice());
    let s = soc::sign(signer, feed.identifier(index), payload).unwrap();
    (feed.address(index), s.wire())
}

#[test]
fn parses_the_webapp_feed_manifest_as_bee_wrote_it() {
    let wire = hex::decode("800100000000000000000000000000000000000000000000000000000000000000000000000000005768b3b6a7db56d21d1abff40d41cebfc83448fed8d7e9b06ec0d3b073f28f200000000000000000000000000000000000000000000000000000000000000000000000000080000000000000000000000000000000000000000000000000000012012f00000000000000000000000000000000000000000000000000000000008504f2a107ca940beafc4ce2f6c9a9f0968c62a5b5893ff0e4e1e2983048d27600be7b22737761726d2d666565642d6f776e6572223a2266323334626632346430386237393437303461326566313164363066666539363761393034643136222c22737761726d2d666565642d746f706963223a2232333463343262633734653461616431623862326466653133616334633631633061633531383836613565623732643762323030316262346433616434633731222c22737761726d2d666565642d74797065223a2253657175656e6365227d0a0a0a0a0a0a0a0a0a0a0a0a").unwrap();
    assert_eq!(
        cac_address(384, &wire[8..]),
        "8a7201176f051d2cbb84ab7eccf4d940c9d4b13949fe7fba9f14dd0360e0b251"
            .parse::<B256>()
            .unwrap()
    );
    let node = parse_node(&wire[8..]).unwrap();
    assert_eq!(node.entry, None);
    assert_eq!(node.forks.len(), 1);
    assert_eq!(node.forks[0].prefix, b"/");
    let feed = Feed::from_metadata(&node.forks[0].metadata)
        .unwrap()
        .unwrap();
    assert_eq!(
        feed.owner,
        "0xf234bf24d08b794704a2ef11d60ffe967a904d16"
            .parse::<Address>()
            .unwrap()
    );
    // bee-js's Topic.fromString: the keccak256 of the string.
    assert_eq!(feed.topic, keccak256("eth2swarm-webapp"));
}

#[tokio::test]
async fn looks_up_files_with_and_without_obfuscation() {
    for key in [[0u8; 32], [0x5a; 32]] {
        let mem = Mem::default();
        let root = site(&mem, key, b"<html>hi</html>");
        assert_eq!(
            root_metadata(&mem, root).await.unwrap()["website-index-document"],
            "index.html"
        );
        let (f, meta) = lookup_file(&mem, root, b"index.html")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            read_file(&mem, f, 1 << 20).await.unwrap(),
            b"<html>hi</html>"
        );
        assert_eq!(meta["Content-Type"], "text/html; charset=utf-8");
        let (f, _) = lookup_file(&mem, root, b"a/c.js").await.unwrap().unwrap();
        assert_eq!(read_file(&mem, f, 1 << 20).await.unwrap(), vec![7u8; 9000]);
        assert!(lookup_file(&mem, root, b"a/").await.unwrap().is_none());
        assert!(lookup_file(&mem, root, b"a/d.js").await.unwrap().is_none());
        assert!(
            lookup_file(&mem, root, b"index.htm")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            lookup_file(&mem, root, b"index.html2")
                .await
                .unwrap()
                .is_none()
        );
        let (nodes, files) = manifest_refs(&mem, root).await.unwrap();
        assert_eq!((nodes.len(), files.len()), (6, 3));
    }
}

#[test]
fn refuses_what_is_not_a_mantaray_02_node() {
    assert!(parse_node(&[0u8; 200]).is_err());
    let mut n = node_bytes([0; 32], None, &[(VALUE, b"x", B256::ZERO, "")]);
    n.truncate(n.len() - 1);
    assert!(parse_node(&n).is_err());
}

/// An erasure-coded file as Bee 2.8.3 builds one at redundancy level 1: 119 data children
/// per intermediate chunk, parity references after them, `0x80 | level` in the top byte of
/// every intermediate chunk's span.
fn coded_file(mem: &Mem, data: &[u8]) -> (B256, Vec<B256>) {
    const LEVEL: u64 = 0x81 << 56;
    let mut parities = Vec::new();
    let mut level: Vec<(B256, u64)> = data
        .chunks(CHUNK_SIZE)
        .map(|c| (mem.put(chunk_wire(c.len() as u64, c)), c.len() as u64))
        .collect();
    let mut n = 0u8;
    while level.len() > 1 {
        level = level
            .chunks(119)
            .map(|group| {
                let span: u64 = group.iter().map(|(_, s)| s).sum();
                let mut payload: Vec<u8> = group.iter().flat_map(|(a, _)| a.0).collect();
                // Parity chunks: stored, as Bee stores them, but never read.
                for _ in 0..3 {
                    n += 1;
                    let p = mem.put(chunk_wire(4096, &[n; 4096]));
                    parities.push(p);
                    payload.extend_from_slice(p.as_slice());
                }
                (mem.put(chunk_wire(span | LEVEL, &payload)), span)
            })
            .collect();
    }
    (level[0].0, parities)
}

#[tokio::test]
async fn reads_erasure_coded_files_from_their_data_chunks() {
    let mem = Mem::default();
    let data: Vec<u8> = (0..(119 * 4096 * 2 + 5000))
        .map(|i| (i % 251) as u8)
        .collect();
    let (root, parities) = coded_file(&mem, &data);
    assert_eq!(read_file(&mem, root, 1 << 30).await.unwrap(), data);
    let mut seen = Vec::new();
    walk_file(&mem, root, 1 << 30, &mut |p| {
        if let Piece::Parity(a) = p {
            seen.push(a);
        }
        Ok(())
    })
    .await
    .unwrap();
    seen.sort();
    let mut want = parities;
    want.sort();
    assert_eq!(seen, want);
    assert!(read_file(&mem, root, 1000).await.is_err());
}

#[tokio::test]
async fn finds_the_newest_feed_update() {
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: keccak256("t"),
    };
    let mem = Mem::default();
    assert!(feed.latest(&mem, None).await.unwrap().is_none());
    for newest in [0u64, 1, 2, 12, 64, 1000] {
        for i in 0..=newest {
            let (a, w) = update(&signer, &feed, i, B256::repeat_byte(i as u8));
            mem.soc(a, w);
        }
        let (i, w) = feed.latest(&mem, None).await.unwrap().unwrap();
        assert_eq!(i, newest);
        let got = wrapped(&feed, i, &w).unwrap();
        assert_eq!(
            (got.address, got.version),
            (B256::repeat_byte(newest as u8), "v1")
        );
        assert_eq!(
            feed.latest(&mem, Some(newest / 2))
                .await
                .unwrap()
                .unwrap()
                .0,
            newest
        );
    }
    // Any other payload is a v2 update: the content's root chunk itself.
    let s = soc::sign(
        &signer,
        feed.identifier(7),
        b"a root chunk of the site".to_vec(),
    )
    .unwrap();
    let got = wrapped(&feed, 7, &s.wire()).unwrap();
    assert_eq!(got.version, "v2");
    assert_eq!(got.address, cac_address(24, b"a root chunk of the site"));
    assert_eq!(&got.chunk.unwrap()[8..], b"a root chunk of the site");
    // An update signed by someone else is refused.
    let other = PrivateKeySigner::random();
    let (_, w) = update(&other, &feed, 0, B256::ZERO);
    assert!(wrapped(&feed, 0, &w).is_err());
}
