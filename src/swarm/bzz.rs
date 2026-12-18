//! Reading what Bee's `/bzz` serves: Mantaray manifests (version 0.2, Bee 2.x), sequence
//! feeds behind a feed manifest, and files whose chunk trees may carry erasure-coding parities
//! (`Swarm-Redundancy-Level` above 0, which Bee 2.8.3 applies to `/bzz` uploads by default).
//!
//! Used by Wasp's `GET /bzz` and by `bzz-copy`; nothing here decodes parities: a file is read
//! from its data chunks, and the parity chunks are only named (for a copy).

use std::collections::BTreeMap;
use std::future::Future;

use alloy::primitives::{Address, B256, keccak256};
use anyhow::{Context, Result, bail, ensure};

use super::bmt::{CHUNK_SIZE, cac_address};
use super::file::ChunkSource;
use super::soc;

/// A chunk that no node at hand holds: the error a [`ChunkSource`] returns for it, so that a
/// caller can tell a missing chunk from a failure to read one.
#[derive(Debug)]
pub struct Missing(pub B256);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "chunk {} not found", self.0)
    }
}

impl std::error::Error for Missing {}

/// Whether `e` is, or was caused by, a [`Missing`] chunk.
pub fn is_missing(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Missing>())
}

/// A chunk by address, or `None` when the node does not have it.
pub trait ChunkProbe: Clone + Send + Sync + 'static {
    fn chunk_if_any(&self, address: B256) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send;
}

impl ChunkProbe for super::bee::Bee {
    async fn chunk_if_any(&self, address: B256) -> Result<Option<Vec<u8>>> {
        self.get_chunk_if_any(&address).await
    }
}

/// The largest manifest node read (a node is stored as a file; Bee's are a few KiB).
const MAX_NODE: u64 = 1 << 20;
/// Path bytes a lookup follows at most (each step consumes at least one).
const MAX_PATH: usize = 4096;
/// Sequence feed indexes probed at most when looking for the newest update: 2·64 probes.
const MAX_FEED_INDEX: u64 = 1 << 62;

// ---------------------------------------------------------------------------------------
// Files with or without erasure coding.

/// Parity references an intermediate chunk of a full set of children holds at each
/// redundancy level, unencrypted (Bee's `redundancy.Level.GetParities(128)`): the data
/// children per intermediate chunk are 128 less these.
/// Level 1 is pinned to a file Bee 2.8.3 wrote (`the_erasure_coded_layout_is_bees`); levels
/// 2 to 4 rest on Bee's source alone.
fn max_parities(level: u8) -> Result<u64> {
    Ok(match level {
        0 => 0,
        1 => 9,
        2 => 21,
        3 => 31,
        4 => 90,
        _ => bail!("redundancy level {level} is unknown"),
    })
}

/// A span as stored, split into its redundancy level (the top byte, `0x80 | level`, which
/// Bee sets on the intermediate chunks of an erasure-coded file) and the byte count.
fn split_span(raw: u64) -> Result<(u8, u64)> {
    let top = (raw >> 56) as u8;
    let span = raw & ((1 << 56) - 1);
    match top {
        0 => Ok((0, span)),
        t if t & 0x80 != 0 => Ok((t & 0x7f, span)),
        t => bail!("span top byte {t:#x} is neither 0 nor a redundancy level"),
    }
}

/// A chunk of a file's tree, checked against its address: its stored span split, and its payload.
fn checked(wire: &[u8], address: &B256) -> Result<(u8, u64, Vec<u8>)> {
    ensure!(
        wire.len() >= 8 && wire.len() <= 8 + CHUNK_SIZE,
        "chunk {address} of {} bytes",
        wire.len()
    );
    let raw = u64::from_le_bytes(wire[..8].try_into().unwrap());
    ensure!(
        cac_address(raw, &wire[8..]) == *address,
        "chunk does not hash to {address}"
    );
    let (level, span) = split_span(raw)?;
    Ok((level, span, wire[8..].to_vec()))
}

/// Bytes each data child of an intermediate chunk of `span` bytes covers, with `branches`
/// data children per chunk.
fn child_cap(span: u64, branches: u64) -> u64 {
    let mut cap = CHUNK_SIZE as u64;
    while cap.saturating_mul(branches) < span {
        cap *= branches;
    }
    cap
}

/// What a walk over a file hands out.
pub enum Piece {
    /// A leaf's payload, in file order.
    Leaf(Vec<u8>),
    /// A parity chunk's address (not read).
    Parity(B256),
}

/// Whether the file under `root` is erasure-coded: its root chunk's span carries a redundancy
/// level (a top byte `0x80 | level`).
pub fn is_coded(root_chunk: &[u8]) -> bool {
    root_chunk.len() >= 8 && root_chunk[7] & 0x80 != 0
}

/// Walks the file under `root` in order, handing out its leaves and its parity references;
/// every chunk read is checked against its address and its span against its parent's. A file
/// above `max_span` bytes is refused before anything below the root is read. Returns the size.
pub async fn walk_file<S: ChunkSource>(
    src: &S,
    root: B256,
    max_span: u64,
    out: &mut (dyn FnMut(Piece) -> Result<()> + Send),
) -> Result<u64> {
    let (level, span, payload) = checked(&src.chunk(root).await?, &root)?;
    ensure!(
        span <= max_span,
        "file {root} of {span} bytes, above the {max_span} read"
    );
    let branches = 128 - max_parities(level)?;
    walk(src, root, span, payload, branches, out).await?;
    Ok(span)
}

fn walk<'a, S: ChunkSource>(
    src: &'a S,
    address: B256,
    span: u64,
    payload: Vec<u8>,
    branches: u64,
    out: &'a mut (dyn FnMut(Piece) -> Result<()> + Send),
) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        if span <= CHUNK_SIZE as u64 {
            ensure!(
                payload.len() as u64 == span,
                "leaf {address} of {} bytes states span {span}",
                payload.len()
            );
            return out(Piece::Leaf(payload));
        }
        let cap = child_cap(span, branches);
        let n = span.div_ceil(cap) as usize;
        // Without erasure coding, exactly the references the span needs (as `checked_chunk`
        // wants them); with it, parities after them.
        let fits = if branches == 128 {
            payload.len() == 32 * n
        } else {
            payload.len() >= 32 * n && payload.len() <= 32 * 128
        };
        ensure!(
            payload.len().is_multiple_of(32) && fits,
            "intermediate chunk {address} of span {span} has {} bytes of references, for {n} children",
            payload.len()
        );
        let refs: Vec<B256> = payload.chunks(32).map(B256::from_slice).collect();
        for (i, child) in refs[..n].iter().enumerate() {
            let want = if i + 1 < n {
                cap
            } else {
                span - cap * (n as u64 - 1)
            };
            let (_, s, p) = checked(&src.chunk(*child).await?, child)?;
            ensure!(
                s == want,
                "chunk {child} spans {s} bytes, its parent says {want}"
            );
            walk(src, *child, s, p, branches, out).await?;
        }
        for parity in &refs[n..] {
            out(Piece::Parity(*parity))?;
        }
        Ok(())
    })
}

/// The whole file under `root`, at most `max_span` bytes.
pub async fn read_file<S: ChunkSource>(src: &S, root: B256, max_span: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    walk_file(src, root, max_span, &mut |p| {
        if let Piece::Leaf(l) = p {
            data.extend_from_slice(&l);
        }
        Ok(())
    })
    .await?;
    Ok(data)
}

// ---------------------------------------------------------------------------------------
// Mantaray 0.2.

const VERSION_02: &str = "mantaray:0.2";
const TYPE_METADATA: u8 = 0x10;
const PREFIX_MAX: usize = 30;

/// One manifest node: its entry (a file reference, if it holds one) and its forks.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub entry: Option<B256>,
    pub forks: Vec<Fork>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fork {
    pub node_type: u8,
    pub prefix: Vec<u8>,
    pub reference: B256,
    pub metadata: BTreeMap<String, String>,
}

/// Parses a Mantaray 0.2 node (Bee 2.x): obfuscation key, version hash, reference size, entry,
/// fork bitmap, then each fork (type, prefix, reference, metadata). Encrypted references
/// (64 bytes) are refused.
pub fn parse_node(data: &[u8]) -> Result<Node> {
    ensure!(data.len() >= 64, "manifest node of {} bytes", data.len());
    let key = &data[..32];
    let mut d = data[32..].to_vec();
    if key.iter().any(|b| *b != 0) {
        for (i, b) in d.iter_mut().enumerate() {
            *b ^= key[i % 32];
        }
    }
    ensure!(
        d[..31] == keccak256(VERSION_02.as_bytes())[..31],
        "not a Mantaray 0.2 node"
    );
    let ref_size = d[31] as usize;
    ensure!(
        ref_size == 0 || ref_size == 32,
        "manifest references of {ref_size} bytes (encrypted?) are not supported"
    );
    let mut at = 32;
    let take = |at: &mut usize, n: usize| -> Result<&[u8]> {
        ensure!(*at + n <= d.len(), "manifest node cut short");
        let s = &d[*at..*at + n];
        *at += n;
        Ok(s)
    };
    let entry = take(&mut at, ref_size)?;
    let entry = (ref_size == 32 && entry.iter().any(|b| *b != 0)).then(|| B256::from_slice(entry));
    let bitmap = take(&mut at, 32)?.to_vec();
    let count: u32 = bitmap.iter().map(|b| b.count_ones()).sum();
    ensure!(
        count == 0 || ref_size == 32,
        "manifest node with forks but no reference size"
    );
    let mut forks = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let node_type = take(&mut at, 1)?[0];
        let len = take(&mut at, 1)?[0] as usize;
        ensure!(
            (1..=PREFIX_MAX).contains(&len),
            "fork prefix of {len} bytes"
        );
        let prefix = take(&mut at, PREFIX_MAX)?[..len].to_vec();
        let reference = B256::from_slice(take(&mut at, 32)?);
        let mut metadata = BTreeMap::new();
        if node_type & TYPE_METADATA != 0 {
            let n = u16::from_be_bytes(take(&mut at, 2)?.try_into().unwrap()) as usize;
            let raw = take(&mut at, n)?;
            let text = std::str::from_utf8(raw)
                .context("fork metadata is not UTF-8")?
                .trim_end_matches('\n');
            if !text.is_empty() {
                metadata = serde_json::from_str(text).context("fork metadata is not a JSON map")?;
            }
        }
        ensure!(
            bitmap[prefix[0] as usize / 8] & (1 << (prefix[0] % 8)) != 0,
            "fork {:?} is not in the node's bitmap",
            String::from_utf8_lossy(&prefix)
        );
        forks.push(Fork {
            node_type,
            prefix,
            reference,
            metadata,
        });
    }
    Ok(Node { entry, forks })
}

pub async fn load_node<S: ChunkSource>(src: &S, reference: B256) -> Result<Node> {
    parse_node(&read_file(src, reference, MAX_NODE).await?)
        .with_context(|| format!("manifest node {reference}"))
}

/// The node at `path` below the manifest `root`, with the metadata of the fork that leads to
/// it; `None` when no such path exists.
pub async fn lookup<S: ChunkSource>(
    src: &S,
    root: B256,
    path: &[u8],
) -> Result<Option<(Node, BTreeMap<String, String>)>> {
    ensure!(path.len() <= MAX_PATH, "path of {} bytes", path.len());
    let mut node = load_node(src, root).await?;
    let mut metadata = BTreeMap::new();
    let mut rest = path;
    while !rest.is_empty() {
        let Some(fork) = node.forks.iter().find(|f| f.prefix[0] == rest[0]) else {
            return Ok(None);
        };
        if !rest.starts_with(&fork.prefix) {
            return Ok(None);
        }
        rest = &rest[fork.prefix.len()..];
        metadata = fork.metadata.clone();
        node = load_node(src, fork.reference).await?;
    }
    Ok(Some((node, metadata)))
}

/// The file at `path`: its reference and its fork's metadata (`Content-Type`, `Filename`).
pub async fn lookup_file<S: ChunkSource>(
    src: &S,
    root: B256,
    path: &[u8],
) -> Result<Option<(B256, BTreeMap<String, String>)>> {
    Ok(lookup(src, root, path)
        .await?
        .and_then(|(node, meta)| node.entry.map(|e| (e, meta))))
}

/// The metadata of the manifest's root path `/` (website documents, feed).
pub async fn root_metadata<S: ChunkSource>(
    src: &S,
    root: B256,
) -> Result<BTreeMap<String, String>> {
    Ok(lookup(src, root, b"/")
        .await?
        .map(|(_, meta)| meta)
        .unwrap_or_default())
}

/// What a manifest names: its file references and the parity references of its nodes' chunk
/// trees, each once.
pub struct ManifestRefs {
    pub files: Vec<B256>,
    pub node_parities: Vec<B256>,
}

/// Every manifest node below `root` (itself included), read once each (at most a million),
/// and what it names.
pub async fn manifest_refs<S: ChunkSource>(src: &S, root: B256) -> Result<ManifestRefs> {
    let (mut nodes, mut files, mut node_parities) = (vec![root], Vec::new(), Vec::new());
    let mut seen = std::collections::HashSet::from([root]);
    let mut seen_files = std::collections::HashSet::new();
    let mut i = 0;
    while i < nodes.len() {
        let mut data = Vec::new();
        walk_file(src, nodes[i], MAX_NODE, &mut |p| {
            match p {
                Piece::Leaf(l) => data.extend_from_slice(&l),
                Piece::Parity(a) => node_parities.push(a),
            }
            Ok(())
        })
        .await
        .with_context(|| format!("manifest node {}", nodes[i]))?;
        let node = parse_node(&data).with_context(|| format!("manifest node {}", nodes[i]))?;
        if let Some(e) = node.entry
            && seen_files.insert(e)
        {
            files.push(e);
        }
        for f in node.forks {
            if seen.insert(f.reference) {
                nodes.push(f.reference);
            }
        }
        i += 1;
        ensure!(
            nodes.len() <= 1 << 20,
            "manifest {root} of over a million nodes"
        );
    }
    Ok(ManifestRefs {
        files,
        node_parities,
    })
}

// ---------------------------------------------------------------------------------------
// Sequence feeds.

/// A feed a feed manifest names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Feed {
    pub owner: Address,
    pub topic: B256,
}

impl Feed {
    /// The feed of a manifest's root metadata, if it names one (`swarm-feed-owner`,
    /// `swarm-feed-topic`, `swarm-feed-type`; only `Sequence` feeds are read).
    pub fn from_metadata(meta: &BTreeMap<String, String>) -> Result<Option<Self>> {
        let (Some(owner), Some(topic)) =
            (meta.get("swarm-feed-owner"), meta.get("swarm-feed-topic"))
        else {
            return Ok(None);
        };
        let kind = meta
            .get("swarm-feed-type")
            .map_or("Sequence", String::as_str);
        ensure!(
            kind.eq_ignore_ascii_case("sequence"),
            "{kind} feeds are not supported, only Sequence"
        );
        let owner: Address = owner
            .parse()
            .with_context(|| format!("feed owner {owner}"))?;
        let topic = alloy::hex::decode(topic.strip_prefix("0x").unwrap_or(topic))
            .ok()
            .filter(|t| t.len() == 32)
            .with_context(|| format!("feed topic {topic}"))?;
        Ok(Some(Self {
            owner,
            topic: B256::from_slice(&topic),
        }))
    }

    /// The SOC identifier of update `index`: `keccak256(topic ‖ index as 8 bytes big-endian)`.
    pub fn identifier(&self, index: u64) -> B256 {
        let mut buf = [0u8; 40];
        buf[..32].copy_from_slice(self.topic.as_slice());
        buf[32..].copy_from_slice(&index.to_be_bytes());
        keccak256(buf)
    }

    /// The address of update `index`.
    pub fn address(&self, index: u64) -> B256 {
        soc::soc_address(&self.identifier(index), &self.owner)
    }

    /// The newest update at or after `from` (whose update must exist, when given): the last
    /// index before the first missing one, found by doubling and then halving the step, as
    /// updates are written without gaps. `None` when update `from` (0 if none given) is missing.
    pub async fn latest<P: ChunkProbe>(
        &self,
        src: &P,
        from: Option<u64>,
    ) -> Result<Option<(u64, Vec<u8>)>> {
        let start = from.unwrap_or(0).min(MAX_FEED_INDEX);
        let Some(mut best) = src.chunk_if_any(self.address(start)).await? else {
            return Ok(None);
        };
        let (mut lo, mut step) = (start, 1u64);
        // Doubling: the first missing index above lo.
        let mut hi = loop {
            let i = lo.saturating_add(step).min(MAX_FEED_INDEX);
            if i == lo {
                return Ok(Some((lo, best)));
            }
            match src.chunk_if_any(self.address(i)).await? {
                Some(w) => {
                    (lo, best) = (i, w);
                    step = step.saturating_mul(2);
                }
                None => break i,
            }
        };
        // Halving between the last found and the first missing.
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            match src.chunk_if_any(self.address(mid)).await? {
                Some(w) => (lo, best) = (mid, w),
                None => hi = mid,
            }
        }
        Ok(Some((lo, best)))
    }
}

/// What a feed update points at: the root chunk of the content, as its address and, for a
/// v2 update (the SOC wraps the content's root chunk itself), its wire form. A v1 update
/// (payload `timestamp(8) ‖ reference(32)`, what bee-js's `uploadReference` writes) names
/// only the reference.
#[derive(Clone)]
pub struct Wrapped {
    pub address: B256,
    pub chunk: Option<Vec<u8>>,
    pub version: &'static str,
}

/// The content a feed update (a SOC of `feed`, in wire form) points at. A payload of 40 bytes
/// is v1: read as v2 it would wrap a chunk of 40 bytes, which can be neither a manifest node
/// (64 bytes at least) nor an intermediate chunk (a multiple of 32), so no `/bzz` content.
pub fn wrapped(feed: &Feed, index: u64, wire: &[u8]) -> Result<Wrapped> {
    let u = FeedUpdate::checked(feed, index, wire)?;
    let payload = &u.chunk[8..];
    let span = u64::from_le_bytes(u.chunk[..8].try_into().unwrap());
    // A v1 update with an encrypted reference (8 + 64 bytes).
    ensure!(
        !(span == 72 && payload.len() == 72),
        "feed update {index} names an encrypted reference, which is not supported"
    );
    if span == 40 && payload.len() == 40 {
        return Ok(Wrapped {
            address: B256::from_slice(&payload[8..]),
            chunk: None,
            version: "v1",
        });
    }
    Ok(Wrapped {
        address: cac_address(span, payload),
        chunk: Some(u.chunk),
        version: "v2",
    })
}

/// A feed update (a SOC) split and checked: the owner signed it as update `index`. Unlike
/// `soc::parse`, the wrapped chunk may be an intermediate one (a v2 update of content whose
/// root spans more than a chunk, with a redundancy level in its span's top byte, too).
pub struct FeedUpdate {
    /// The wrapped chunk, `span ‖ payload`, its span as stored.
    pub chunk: Vec<u8>,
}

impl FeedUpdate {
    pub fn checked(feed: &Feed, index: u64, wire: &[u8]) -> Result<Self> {
        const HEAD: usize = soc::ID_LEN + soc::SIG_LEN;
        ensure!(
            (HEAD + 8..=HEAD + 8 + CHUNK_SIZE).contains(&wire.len()),
            "feed update {index} of {} bytes",
            wire.len()
        );
        let identifier = B256::from_slice(&wire[..soc::ID_LEN]);
        let signature: [u8; 65] = wire[soc::ID_LEN..HEAD].try_into().unwrap();
        let chunk = wire[HEAD..].to_vec();
        // A wrapped leaf (span up to one chunk, no redundancy byte) holds what its span says.
        let span = u64::from_le_bytes(chunk[..8].try_into().unwrap());
        ensure!(
            span > CHUNK_SIZE as u64 || span == (chunk.len() - 8) as u64,
            "feed update {index} wraps a chunk of span {span} with {} bytes",
            chunk.len() - 8
        );
        let cac = cac_address(
            u64::from_le_bytes(chunk[..8].try_into().unwrap()),
            &chunk[8..],
        );
        let signer = alloy::primitives::Signature::from_raw(&signature)
            .ok()
            .and_then(|s| {
                s.recover_address_from_msg(soc::signing_digest(&identifier, &cac).as_slice())
                    .ok()
            });
        ensure!(
            signer == Some(feed.owner) && identifier == feed.identifier(index),
            "feed update {index} is not signed by the feed's owner {}",
            feed.owner
        );
        Ok(Self { chunk })
    }
}

/// A source with one extra chunk in front of it (a v2 feed update's wrapped root chunk).
#[derive(Clone)]
pub struct WithChunk<S> {
    pub inner: S,
    pub extra: Option<(B256, std::sync::Arc<Vec<u8>>)>,
}

impl<S: ChunkSource> ChunkSource for WithChunk<S> {
    async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
        match &self.extra {
            Some((a, w)) if *a == address => Ok(w.as_ref().clone()),
            _ => self.inner.chunk(address).await,
        }
    }
}

pub mod write;

#[cfg(test)]
pub(crate) mod tests;
