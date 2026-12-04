//! Reading Swarm files through their chunk trees, from a node.
//!
//! The chunker and the chunk checks are in `ethswarm_verify::file` (no I/O), re-exported
//! here; this module adds the walks that fetch chunks.

use std::future::Future;

use alloy::primitives::B256;
use anyhow::{Result, ensure};

pub use ethswarm_verify::file::*;

use super::bmt::CHUNK_SIZE;

/// Fetches a chunk by address (wire form).
pub trait ChunkSource: Clone + Send + Sync + 'static {
    fn chunk(&self, address: B256) -> impl Future<Output = Result<Vec<u8>>> + Send;
}

impl ChunkSource for crate::swarm::bee::Bee {
    async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
        self.get_chunk(&address).await
    }
}

/// A chunk source that keeps the intermediate chunks it has fetched: a walk to several leaves
/// of one file reads the path above them once.
#[derive(Clone)]
pub struct CachedChunks<S> {
    inner: S,
    cache: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<B256, Vec<u8>>>>,
}

impl<S> CachedChunks<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            cache: Default::default(),
        }
    }
}

impl<S: ChunkSource> ChunkSource for CachedChunks<S> {
    async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
        if let Some(w) = self.cache.lock().unwrap().get(&address) {
            return Ok(w.clone());
        }
        let w = self.inner.chunk(address).await?;
        // Intermediate chunks (span above one chunk) only: leaves are read once.
        if w.len() >= 8 && u64::from_le_bytes(w[..8].try_into().unwrap()) > CHUNK_SIZE as u64 {
            self.cache.lock().unwrap().insert(address, w.clone());
        }
        Ok(w)
    }
}

/// The span of the file under `root`: its size.
pub async fn file_span<S: ChunkSource>(src: &S, root: B256) -> Result<u64> {
    Ok(checked_chunk(&src.chunk(root).await?, &root, None)?.0)
}

/// Reads the file under `root` leaf by leaf through its chunk tree, handing each leaf to
/// `leaf` in order, `concurrency` leaves fetched at a time; every chunk is checked against its
/// address, its span against its parent's, and the root's against `max_span`. Returns the
/// file's size. Memory is one tree path and the leaves in flight, whatever the file's size.
pub async fn read_leaves<S: ChunkSource>(
    src: &S,
    root: B256,
    max_span: u64,
    concurrency: usize,
    leaf: &mut (dyn FnMut(Vec<u8>) -> Result<()> + Send),
) -> Result<u64> {
    let (span, payload) = checked_chunk(&src.chunk(root).await?, &root, None)?;
    ensure!(
        span <= max_span,
        "file {root} of {span} bytes, above the {max_span} read"
    );
    walk(src, span, payload, concurrency.max(1), leaf).await?;
    Ok(span)
}

/// The leaves below a checked chunk, in order.
fn walk<'a, S: ChunkSource>(
    src: &'a S,
    span: u64,
    payload: Vec<u8>,
    concurrency: usize,
    leaf: &'a mut (dyn FnMut(Vec<u8>) -> Result<()> + Send),
) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        if span <= CHUNK_SIZE as u64 {
            return leaf(payload);
        }
        let children: Vec<(B256, u64)> = payload
            .chunks(32)
            .map(B256::from_slice)
            .zip(child_spans(span))
            .collect();
        if child_cap(span) == CHUNK_SIZE as u64 {
            // The children are leaves: fetched in parallel, handed out in order.
            for group in children.chunks(concurrency) {
                let mut set = tokio::task::JoinSet::new();
                for (i, (address, s)) in group.iter().copied().enumerate() {
                    let src = src.clone();
                    set.spawn(async move {
                        let wire = src.chunk(address).await?;
                        Ok::<_, anyhow::Error>((i, checked_chunk(&wire, &address, Some(s))?.1))
                    });
                }
                let mut got: Vec<Option<Vec<u8>>> = vec![None; group.len()];
                while let Some(done) = set.join_next().await {
                    let (i, p) =
                        done.map_err(|e| anyhow::anyhow!("a chunk read panicked: {e}"))??;
                    got[i] = Some(p);
                }
                for p in got {
                    leaf(p.expect("every leaf of the group was read"))?;
                }
            }
        } else {
            for (address, s) in children {
                let (s, p) = checked_chunk(&src.chunk(address).await?, &address, Some(s))?;
                walk(src, s, p, concurrency, leaf).await?;
            }
        }
        Ok(())
    })
}

/// Leaf `i` of the file under `root`, walking down from the root: one chunk per tree level,
/// each checked. An `i` past the file's last leaf is an error.
pub async fn read_leaf<S: ChunkSource>(src: &S, root: B256, i: u64) -> Result<Vec<u8>> {
    let (mut span, mut payload) = checked_chunk(&src.chunk(root).await?, &root, None)?;
    let leaves = span.div_ceil(CHUNK_SIZE as u64).max(1);
    ensure!(i < leaves, "leaf {i} of a file of {leaves} leaves");
    let mut offset = i * CHUNK_SIZE as u64;
    while span > CHUNK_SIZE as u64 {
        let cap = child_cap(span);
        let k = (offset / cap) as usize;
        let address = B256::from_slice(&payload[32 * k..32 * k + 32]);
        let s = child_spans(span)[k];
        (span, payload) = checked_chunk(&src.chunk(address).await?, &address, Some(s))?;
        offset -= k as u64 * cap;
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::bmt::cac_address;

    /// Deterministic test data.
    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    /// Chunks by address: span and payload.
    type Chunks = std::collections::HashMap<B256, (u64, Vec<u8>)>;

    /// Every chunk the tree hands out, by address, how many it handed out (identical chunks
    /// included), and the root.
    fn tree(d: &[u8]) -> (Chunks, usize, B256) {
        let mut chunks = std::collections::HashMap::new();
        let mut n = 0;
        let mut t = ChunkTree::default();
        let mut out = |a: B256, span: u64, p: &[u8]| {
            chunks.insert(a, (span, p.to_vec()));
            n += 1;
            Ok(())
        };
        for leaf in d.chunks(CHUNK_SIZE) {
            t.push_leaf(leaf, &mut out).unwrap();
        }
        let root = t.finish(&mut out).unwrap();
        (chunks, n, root)
    }

    /// Chunks in memory, as a node serves them.
    #[derive(Clone, Default)]
    struct Store(std::sync::Arc<std::collections::HashMap<B256, Vec<u8>>>);

    impl ChunkSource for Store {
        async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
            self.0
                .get(&address)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no chunk {address}"))
        }
    }

    fn store(d: &[u8]) -> (Store, B256) {
        let (chunks, _, root) = tree(d);
        let wire = chunks
            .into_iter()
            .map(|(a, (span, p))| (a, chunk_wire(span, &p)))
            .collect();
        (Store(std::sync::Arc::new(wire)), root)
    }

    #[tokio::test]
    async fn a_file_is_read_leaf_by_leaf_through_its_tree() {
        for len in [
            1usize,
            4096,
            4097,
            128 * 4096,
            128 * 4096 + 1,
            300 * 4096 + 7,
        ] {
            let d: Vec<u8> = (0..len)
                .map(|i| (i * 7 % 253) as u8 ^ (i / 4096) as u8)
                .collect();
            let (src, root) = store(&d);
            let mut back = Vec::new();
            let span = read_leaves(&src, root, u64::MAX, 8, &mut |l| {
                back.extend(l);
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!((span, &back), (len as u64, &d), "length {len}");
            assert_eq!(file_span(&src, root).await.unwrap(), len as u64);
            let leaves = len.div_ceil(4096) as u64;
            for i in [0, leaves / 2, leaves - 1] {
                let start = i as usize * 4096;
                let want = &d[start..(start + 4096).min(len)];
                assert_eq!(
                    read_leaf(&src, root, i).await.unwrap(),
                    want,
                    "length {len}, leaf {i}"
                );
            }
            assert!(read_leaf(&src, root, leaves).await.is_err());
        }
        // A file above the limit, a chunk under the wrong address: refused.
        let (src, root) = store(&[1u8; 5000]);
        assert!(
            read_leaves(&src, root, 4999, 8, &mut |_| Ok(()))
                .await
                .is_err()
        );
        let mut bad = (*src.0).clone();
        let leaf = cac_address(4096, &[1u8; 4096]);
        bad.insert(leaf, chunk_wire(4096, &[2u8; 4096]));
        let bad = Store(std::sync::Arc::new(bad));
        assert!(
            read_leaves(&bad, root, u64::MAX, 8, &mut |_| Ok(()))
                .await
                .is_err()
        );
    }

    /// The reader on the trees of the two-levels-up vectors (a reference carried two levels
    /// up, the shape of any spill file above 256 MB): 64 MiB, minutes in a debug build:
    /// `cargo test --release -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn files_two_levels_up_are_read_leaf_by_leaf() {
        for len in [67108865usize, 67112961] {
            let d = data(len);
            let (src, root) = store(&d);
            let mut back = Vec::with_capacity(len);
            read_leaves(&src, root, u64::MAX, 16, &mut |l| {
                back.extend(l);
                Ok(())
            })
            .await
            .unwrap();
            assert!(back == d, "length {len}");
            let leaves = len.div_ceil(4096) as u64;
            for i in [0, 16383, 16384, leaves - 1] {
                let start = i as usize * 4096;
                let want = &d[start..(start + 4096).min(len)];
                assert!(
                    read_leaf(&src, root, i).await.unwrap() == want,
                    "length {len}, leaf {i}"
                );
            }
        }
    }
}
