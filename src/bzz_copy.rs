//! `bzz-copy`: copies a website (a Mantaray manifest, or a feed manifest and its newest
//! update's content) chunk by chunk from one node to another, so that the other serves it
//! under the same references: what `/bzz/<reference>/` reads, the parity chunks of
//! erasure-coded files (best effort) and, for a feed, every update up to the newest.
//!
//! Chunks the target holds are read from it, so a run after a complete one reads the source
//! only for what is new: with a feed, the update after the newest the target has. The feed's
//! updates are copied last, so a target that has the source's newest update has its content.
//! Every run is a resume.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use alloy::primitives::B256;
use anyhow::{Context, Result};

use crate::swarm::bee::Bee;
use crate::swarm::bzz::{self, ChunkProbe, Feed, Piece, WithChunk};
use crate::swarm::file::ChunkSource;
use crate::swarm::soc::{self, SignedSoc};

/// Files copied at most this large (the webapp's largest, its wasm, is a few MB).
const MAX_FILE: u64 = 256 << 20;
/// Attempts at a chunk the source may not have (a feed update, a parity): Bee answers
/// `500 read chunk failed` both for a chunk that does not exist and for one it could not
/// retrieve this time, so one answer is not enough to call it missing.
const SOURCE_PROBES: u32 = 3;

/// Reads a chunk from the target, else from the source, and then stores it on the target.
#[derive(Clone)]
struct Copying {
    from: Bee,
    /// The source, asked SOURCE_PROBES times: for feed updates and parities.
    from_probe: Bee,
    to: Bee,
    /// The target, asked once: a chunk it lacks is the common case, not worth retrying.
    to_probe: Bee,
    batch: B256,
    copied: Arc<AtomicU64>,
}

impl ChunkSource for Copying {
    async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
        if let Some(w) = self.to_probe.get_chunk_if_any(&address).await? {
            return Ok(w);
        }
        let w = self
            .from
            .get_chunk_if_any(&address)
            .await?
            .with_context(|| format!("chunk {address} is on neither node"))?;
        // The walks check every chunk against its address before using it; checked here
        // too, since a chunk is stored before its walk sees it.
        anyhow::ensure!(
            w.len() >= 8
                && crate::swarm::bmt::cac_address(
                    u64::from_le_bytes(w[..8].try_into().unwrap()),
                    &w[8..]
                ) == address,
            "chunk {address} from the source does not hash to its address"
        );
        let got = self.to.upload_chunk(&self.batch, w.clone()).await?;
        anyhow::ensure!(got == address, "the target stored chunk {address} as {got}");
        self.copied.fetch_add(1, Ordering::Relaxed);
        Ok(w)
    }
}

pub struct Report {
    pub copied: u64,
    pub parities_missing: u64,
    pub feed: Option<(u64, B256)>,
}

/// Copies the site at `reference` from `from` to `to`, stamping with `batch` on `to`.
/// `to` must be Wasp: a Bee node answers `GET /chunks` for chunks it does not hold by
/// fetching them from the network, so the copy would take them as present.
pub async fn run(from: Bee, to: Bee, batch: B256, reference: B256) -> Result<Report> {
    let health = to.get_value("health").await?;
    let version = health["version"].as_str().unwrap_or_default();
    anyhow::ensure!(
        version.ends_with("-wasp"),
        "{} reports version {version:?}, not Wasp's: bzz-copy copies to Wasp only",
        to.base_url()
    );
    let c = Copying {
        from_probe: from.clone().with_retries(SOURCE_PROBES),
        from,
        to_probe: to.clone().with_retries(1),
        to,
        batch,
        copied: Default::default(),
    };
    let mut missing = 0;
    let meta = bzz::root_metadata(&c, reference)
        .await
        .with_context(|| format!("reading manifest {reference}"))?;
    let feed = match Feed::from_metadata(&meta)? {
        None => {
            missing += copy_site(&c, reference, None).await?;
            None
        }
        Some(feed) => {
            bzz::manifest_refs(&c, reference).await?;
            Some(copy_feed(&c, &feed, &mut missing).await?)
        }
    };
    Ok(Report {
        copied: c.copied.load(Ordering::Relaxed),
        parities_missing: missing,
        feed,
    })
}

/// The manifest under `root` and every file it names; returns the parity chunks missing
/// on both nodes.
async fn copy_site(c: &Copying, root: B256, extra: Option<(B256, Arc<Vec<u8>>)>) -> Result<u64> {
    let src = WithChunk {
        inner: c.clone(),
        extra,
    };
    let (_nodes, files) = bzz::manifest_refs(&src, root).await?;
    let mut parities = Vec::new();
    for f in files {
        bzz::walk_file(&src, f, MAX_FILE, &mut |p| {
            if let Piece::Parity(a) = p {
                parities.push(a);
            }
            Ok(())
        })
        .await
        .with_context(|| format!("copying file {f}"))?;
    }
    let mut missing = 0;
    for p in parities {
        if c.to_probe.get_chunk_if_any(&p).await?.is_some() {
            continue;
        }
        match c.from_probe.get_chunk_if_any(&p).await? {
            Some(w) => {
                anyhow::ensure!(
                    w.len() >= 8
                        && crate::swarm::bmt::cac_address(
                            u64::from_le_bytes(w[..8].try_into().unwrap()),
                            &w[8..]
                        ) == p,
                    "parity chunk {p} from the source does not hash to its address"
                );
                let got = c.to.upload_chunk(&c.batch, w).await?;
                anyhow::ensure!(got == p, "the target stored parity chunk {p} as {got}");
                c.copied.fetch_add(1, Ordering::Relaxed);
            }
            None => missing += 1,
        }
    }
    if missing > 0 {
        tracing::warn!("{missing} parity chunks of {root} are on neither node");
    }
    Ok(missing)
}

/// The feed's newest update's content, then every update up to it the target lacks.
async fn copy_feed(c: &Copying, feed: &Feed, missing: &mut u64) -> Result<(u64, B256)> {
    let have = feed.latest(&c.to_probe, None).await?.map(|(i, _)| i);
    let (newest, wire) = feed
        .latest(&c.from_probe, have)
        .await?
        .with_context(|| match have {
            Some(i) => {
                format!("update {i} of the feed, which the target has, is not on the source")
            }
            None => "the feed has no update on the source".to_owned(),
        })?;
    let w = content(c, feed, newest, &wire).await?;
    if have == Some(newest) {
        tracing::info!("feed at update {newest} on both nodes");
        return Ok((newest, w.address));
    }
    let extra = w.chunk.clone().map(|ch| (w.address, Arc::new(ch)));
    *missing += copy_site(c, w.address, extra).await?;
    // Older updates first, so that the target never shows a newest update whose content or
    // predecessors it lacks.
    for i in have.map_or(0, |h| h + 1)..=newest {
        let wire = if i == newest {
            wire.clone()
        } else {
            match c.from.chunk_if_any(feed.address(i)).await? {
                Some(w) => w,
                None => anyhow::bail!("feed update {i} is missing on the source, below {newest}"),
            }
        };
        let s = soc::parse(&wire)?;
        anyhow::ensure!(
            s.signer == Some(feed.owner) && s.identifier == feed.identifier(i),
            "feed update {i} on the source is not the owner's"
        );
        let signed = SignedSoc {
            identifier: s.identifier,
            signature: s.signature,
            payload: s.payload,
        };
        let got = c.to.upload_soc(&c.batch, &feed.owner, &signed).await?;
        anyhow::ensure!(
            got == feed.address(i),
            "the target stored feed update {i} as {got}"
        );
        c.copied.fetch_add(1, Ordering::Relaxed);
    }
    Ok((newest, w.address))
}

/// The reading of an update whose content exists: v1 if its reference is on either node,
/// else v2 ([`bzz::wrapped`]).
async fn content(c: &Copying, feed: &Feed, index: u64, wire: &[u8]) -> Result<bzz::Wrapped> {
    for w in bzz::wrapped(feed, index, wire)? {
        if w.chunk.is_some()
            || c.to_probe.get_chunk_if_any(&w.address).await?.is_some()
            || c.from_probe.get_chunk_if_any(&w.address).await?.is_some()
        {
            return Ok(w);
        }
    }
    unreachable!("wrapped() ends with the v2 reading, which carries its chunk")
}
