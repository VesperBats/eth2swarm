use alloy::primitives::keccak256;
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
        let m = manifest_refs(&mem, root).await.unwrap();
        assert_eq!((m.files.len(), m.node_parities.len()), (3, 0));
    }
}

#[test]
fn refuses_what_is_not_a_mantaray_02_node() {
    assert!(parse_node(&[0u8; 200]).is_err());
    let mut n = node_bytes([0; 32], None, &[(VALUE, b"x", B256::ZERO, "")]);
    n.truncate(n.len() - 1);
    assert!(parse_node(&n).is_err());
}

/// An erasure-coded file laid out as Bee 2.8.3 lays one out at redundancy level 1: 119 data
/// children per intermediate chunk, parity references after them, `0x80 | level` in the top
/// byte of every intermediate chunk's span. The parity count is simplified: Bee's 9 for a full
/// chunk (128 references, the reader's limit), else 3 (Bee's table gives 2 to 8 by the number
/// of data children); the reader never relies on it.
pub(crate) fn coded_file(mem: &Mem, data: &[u8]) -> (B256, Vec<B256>) {
    const LEVEL: u64 = 0x81 << 56;
    let mut parities = Vec::new();
    let mut level: Vec<(B256, u64)> = data
        .chunks(CHUNK_SIZE)
        .map(|c| (mem.put(chunk_wire(c.len() as u64, c)), c.len() as u64))
        .collect();
    let mut n = 0u32;
    while level.len() > 1 {
        level = level
            .chunks(119)
            .map(|group| {
                let span: u64 = group.iter().map(|(_, s)| s).sum();
                let mut payload: Vec<u8> = group.iter().flat_map(|(a, _)| a.0).collect();
                // Parity chunks: stored, as Bee stores them, but never read. A full chunk
                // gets Bee's 9 (128 references in all), any other 3.
                for _ in 0..if group.len() == 119 { 9 } else { 3 } {
                    n += 1;
                    let p = mem.put(chunk_wire(4096, &n.to_le_bytes().repeat(1024)));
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

/// The webapp's wasm as Bee 2.8.3 uploaded it with `/bzz` (release `5613d7ae…`, 2026-12-14):
/// its root chunk and its last data child, fetched from the nuc's Bee. They pin the layout to
/// Bee's, which [`coded_file`] only mirrors: `0x81` (level 1) in the span's top byte, 119 data
/// children per chunk, and the parity references after the data ones (Bee's medium erasure
/// table: 3 for 3 data shards, 6 for 37).
/// No reference after the first `data` (the parities) equals one of those (the data children).
fn trailing_refs_are_no_data_refs(payload: &[u8], data: usize) {
    let refs: Vec<&[u8]> = payload.chunks(32).collect();
    assert!(refs[data..].iter().all(|p| !refs[..data].contains(p)));
}

#[test]
fn the_erasure_coded_layout_is_bees() {
    let root: B256 = "29abd2049b24534807c33ab198b4a6f94694f24fe340e323af31e874d6e4b207"
        .parse()
        .unwrap();
    let (level, span, payload) = checked(&hex::decode("5b2a110000000081f87c7039c998ad6c80cf56e7cbbd70489819c74f71c91c7d915ac3361f3c9de1477ad5682302a1f46f35bd59ca7a86eb0ec5930345df081d505e336e58649a046831a8ee4f41c6bfb42b4f54fa026ecf89740f5f25fbe785f485cbc4e2598d80b16e322c88a23ac482b28b562b68ae25bb64501b3c9b9703586cabeba11029ef2be996762a5a2f31e7e71b98ba3abd5954b968b68b47a4ede0a68e67de4726b121828f00bce1ddbb4f590b93b203d3eec84f6bc87445de10fb3a831d2265e384").unwrap(), &root).unwrap();
    assert_eq!((level, span), (1, 1_124_955));
    let branches = 128 - max_parities(level).unwrap();
    assert_eq!(branches, 119);
    let cap = child_cap(span, branches);
    assert_eq!(cap, 119 * 4096);
    let data = span.div_ceil(cap) as usize;
    assert_eq!((data, payload.len() / 32 - data), (3, 3));
    trailing_refs_are_no_data_refs(&payload, data);
    let last = B256::from_slice(&payload[32 * (data - 1)..32 * data]);
    assert_eq!(
        last,
        "6831a8ee4f41c6bfb42b4f54fa026ecf89740f5f25fbe785f485cbc4e2598d80"
            .parse::<B256>()
            .unwrap()
    );
    let (level, span, payload) = checked(&hex::decode("5b4a0200000000813d09150b27f447d9d995f0d604bde9e6957ff64af10e7ff8d1bec44204c3da1d8c548fe3fd64c4df682ce617ec4b18494217c8260a428bc027656376eddec221651d38b6714280f2fa8ccd06b8dd7a58b2cc1742769fb84b051fd8530eeb5815307930dd78b2044cb73809e0f411e78c865bf8291b39e39086a4eaaecd24d0484fcf400ce6a9b2d692bb9729f12e889870941fa12248c9b42917d69e38b3a6c369533d9ddbddf409d0b2e9251a6dfc64e6732a91d41f8921d9d5e7d1d4f8c64344ce2c74cbcba483f1e04335ebda6f8af5378afe5f347de0fdb81a2dbbdcd13c6d7647f5c7a12c341ed8f9f33852ec743be40cebf27d759515ee4a6f09c30a8432acfd4e60ce43bad9dcc6f14a39db2cca0caad27dda43aa2aab6483725e87d656037c5a0122df6c5dbb76bc6e1f822f95e977ca099336dda9f38a31c3722d1f2f1acef95e7fdd72660e7070c165e9ea9962b8cfd16ef42d3f0b9092fc2be7fac7a134c7d709fd1409d7357d41f1a6c873de025a9e4708e55c072a1d6c03d37e049633fac436a2a29df862816a842d1b2f5e718bfcd4a403f1cf9a29d8150292d3b3fd1d374e97b4725291127b7d5fce0f289404ae7730a29a653f6281381cd8e123433b269af2f001ffbef6fc6096c3aab1f101a51ae5d411dc6fb15fd5211db7755c1517ff18a9b7745b4b854411a5a29e1d1b1a934e015a47f871ece58ffcfd7ba90c3e724b476242072401752cf1dd3e93be78da7f4dd7fa644b3eae996887661e3142d2c9c21f3c701a5c646f3a8fa33523501eab492474fbe4a45ce2585d6849cd8927c3b4f69e85767b38ca8cbc02227b9b788b7e70e39ce3f80f34ef0d1a5ec55694583b378c2d554c054d575a79c73e7887d30ae00d275a84542c1dd4592fc93f5ed8e8466fdf1729154847fb75f677c061cb58491c4c7db5cbac633928f89683d41ed241dac8d7f653dee2e54a21c73570ca537ff7ab544e11d1112ca1c2fccff3f267284243fa873e1be3eb732c39344ba7fb5292c782d428ca00016462a6faf46e6b6d822a6b52bb465f1f2a0dc62e28f009cf21c3293f2a98f4a64f1869592b10f361d8888d39e9b60672606d6c432a8c15e3556724a13a19308cbf2981ff15142add9e5f88675aaa9163eae48f897ca6a405c3a07f9c553b4e42585cde776c59447e30fac1e84277c3679630637901bfb848d78e4062a508410ffe242dbf7d4851e5d45a231d3ba7b2051ec21ed222279676101887e740b3b998377d893da9e2afcae63aae185369f94f8996ef4b5cbabfc74bf6d7504308427a70b51e23df9ad4da0f3e66709e9141c06ce726d16ebfeba20abb1c15554f01a5f515575c2e7d489f537fd5c32ff00c2cbd03a47588f3cecab923b72399a329800ccc2753f153e045531932ea1ad5b7ab214318f6cc2174c364b10214f5ca4d321f2dce913dd66d00e4418a7a973d654888c940e1546c6a0107e461b52ee3d1ee9cc768c477097cf68a8ce6d7548c6a01d21f26741ab2f6022a74ed96f18070864cd0f545ef465528d0390cc7775b14822ac5a470ab49bd59667abd9fa0847029c02d943f8a6811756cf3fd1d62c76dcf9b476743a51fc347c8fa47c1fb09e882e55ea66de604e52be846e618ea91c2c8fbc8b40c5d13a32b43e882375b18724fcf81dfc2b6589941d4d55e49c0e6fa77fc10a2057b5f28756655d1a98590f67630bcc9347722ac8d0ee5a6137e6f268a43a086d53b00b81e3262d5d842ac3c7c23d73688622c4b8aeda136ddea351beb815a01b5d4e49b564f4ab69d536cd879917225e6e087f9206a43cb1c44ba06a4be5cbcb06882c2e065933d98d1b29fbc40f440ba8aa4db4e00da51d378b616b97cb4525b2350b321770fc774114413b87f42bf5a1357e66f36811e8679b8b7af0e6e74495e51a163f90eff87f8b2cb").unwrap(), &last).unwrap();
    assert_eq!((level, span), (1, 1_124_955 - 2 * cap));
    let data = span.div_ceil(child_cap(span, branches)) as usize;
    assert_eq!((data, payload.len() / 32 - data), (37, 6));
    trailing_refs_are_no_data_refs(&payload, data);
}

#[tokio::test]
async fn manifest_refs_hands_out_the_parities_of_an_erasure_coded_node() {
    let mem = Mem::default();
    let leaf = mem.file(&node_bytes([0; 32], Some(mem.file(b"x")), &[]));
    // A root node of over one chunk (forks with metadata), stored erasure-coded.
    let names: Vec<Vec<u8>> = (b'A'..=b'Z')
        .chain(b'a'..=b'z')
        .map(|c| vec![c, b'.', b't'])
        .collect();
    let forks: Vec<(u8, &[u8], B256, &str)> = names
        .iter()
        .map(|n| {
            (
                VALUE,
                n.as_slice(),
                leaf,
                r#"{"Content-Type":"text/plain; charset=utf-8"}"#,
            )
        })
        .collect();
    let node = node_bytes([0; 32], None, &forks);
    assert!(node.len() > CHUNK_SIZE);
    let (root, parities) = coded_file(&mem, &node);
    let m = manifest_refs(&mem, root).await.unwrap();
    assert_eq!(m.files.len(), 1);
    assert_eq!(m.node_parities, parities);
}
