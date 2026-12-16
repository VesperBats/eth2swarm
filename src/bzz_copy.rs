//! `bzz-copy`: copies a website (a Mantaray manifest, or a feed manifest and its releases)
//! chunk by chunk from one node to another, so that the other serves it under the same
//! references: what `/bzz/<reference>/` reads, the parity chunks of erasure-coded files (best
//! effort) and, for a feed, every update up to the newest.
//!
//! Chunks the target holds are read from it, so a run after a complete one reads the source
//! only for what is new: with a feed, the update after the newest the target has. For a feed,
//! the newest update the target holds is checked first, and stored again from the source when
//! it no longer passes the owner's signature check. Then the newest release's content is
//! copied (and walked again on every run), then the older releases the target lacks (one with
//! a chunk on neither node skipped; not with `--newest-only`), then their updates, oldest
//! first: the target resolves the feed to its new newest release only once that is
//! complete. A repair of a damaged chunk is read back. Every run is a resume.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use alloy::primitives::B256;
use anyhow::{Context, Result};

use crate::swarm::bee::Bee;
use crate::swarm::bzz::{self, ChunkProbe, Feed, Piece, WithChunk};
use crate::swarm::file::ChunkSource;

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

/// Marks any error from either node but a missing chunk (a 404, Bee's `read chunk failed`):
/// one that does not answer, another status, an oversized answer, a chunk from the source that
/// does not hash to its address, the target refusing or misstoring a chunk. A run stops on it, so that the
/// next tries again; `--newest-only` gets a feed past an older release whose content keeps
/// failing (not past an older update that cannot be read).
#[derive(Debug)]
struct Stop;

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a node's answer stops the run")
    }
}

fn is_stop(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Stop>().is_some()
}

impl Copying {
    /// A chunk from the source, checked against its address: a chunk on neither node is a
    /// [`bzz::Missing`]; a wrong answer is the source's or the line's fault, not the
    /// content's (a [`Stop`]: the next run asks again).
    async fn fetch_source(&self, address: B256) -> Result<Vec<u8>> {
        let w = match self.from.get_chunk_if_any(&address).await {
            Ok(w) => w,
            Err(e) => return Err(e.context(Stop)),
        }
        .ok_or(bzz::Missing(address))
        .context("on neither node")?;
        check_cac(&w, address).context(Stop)?;
        Ok(w)
    }

    /// A chunk as the target holds it, repaired when damaged on its disk (Wasp does not check
    /// what it reads back). Bytes that do not hash are replaced by the source's (checked to
    /// hash); bytes that hash but disagree with their span only by a copy that agrees (Wasp's
    /// `replaces` follows the same two rules), and are kept otherwise. Bytes that do not hash
    /// and that the source lacks are a missing chunk (a [`bzz::Missing`]: an older release
    /// with one is skipped and listed). A chunk kept so is read from the source again on
    /// every run.
    async fn checked_target(&self, address: B256, w: Vec<u8>) -> Result<Vec<u8>> {
        let hashes = check_cac(&w, address).is_ok();
        if hashes && crate::wasp::plain_well_formed(&w) != Some(false) {
            return Ok(w);
        }
        let fresh = match self.fetch_source(address).await {
            Ok(f) => Some(f),
            Err(e) if bzz::is_missing(&e) => None,
            Err(e) => return Err(e.context(format!("chunk {address} is damaged on the target"))),
        };
        match fresh {
            Some(f) if !hashes || crate::wasp::plain_well_formed(&f) == Some(true) => {
                tracing::warn!("chunk {address} is damaged on the target: copied again");
                self.store(address, f.clone()).await?;
                repaired(self, address, &f).await?;
                Ok(f)
            }
            None if !hashes => Err(anyhow::Error::new(bzz::Missing(address))
                .context("damaged on the target and not on the source")),
            _ => {
                tracing::warn!(
                    "chunk {address} disagrees with its span on the target, and the source has no better copy: kept"
                );
                Ok(w)
            }
        }
    }

    /// Stores a checked chunk on the target.
    async fn store(&self, address: B256, wire: Vec<u8>) -> Result<()> {
        let got = self
            .to
            .upload_chunk(&self.batch, wire)
            .await
            .context(Stop)?;
        if got != address {
            return Err(
                anyhow::anyhow!("the target stored chunk {address} as {got}").context(Stop),
            );
        }
        self.copied.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl ChunkSource for Copying {
    async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
        if let Some(w) = self
            .to_probe
            .get_chunk_if_any(&address)
            .await
            .context(Stop)?
        {
            return self.checked_target(address, w).await;
        }
        let w = self.fetch_source(address).await?;
        self.store(address, w.clone()).await?;
        Ok(w)
    }
}

/// A content-addressed chunk from the source, checked against its address before it is stored.
fn check_cac(wire: &[u8], address: B256) -> Result<()> {
    anyhow::ensure!(
        (8..=8 + crate::swarm::bmt::CHUNK_SIZE).contains(&wire.len())
            && crate::swarm::bmt::cac_address(
                u64::from_le_bytes(wire[..8].try_into().unwrap()),
                &wire[8..]
            ) == address,
        "chunk {address} from the source does not hash to its address"
    );
    Ok(())
}

#[derive(Debug)]
pub struct Report {
    pub copied: u64,
    pub parities_missing: u64,
    /// Older feed updates whose content was not (fully) copied: a chunk on neither node (or
    /// damaged on the target and not on the source, which then stays as it is), or content
    /// this tool cannot read. Their updates are stored; a later run does not retry.
    pub releases_skipped: Vec<u64>,
    pub feed: Option<(u64, B256)>,
}

/// Copies the site at `reference` from `from` to `to`, stamping with `batch` on `to`.
/// `to` must be Wasp: a Bee node answers `GET /chunks` for chunks it does not hold by
/// fetching them from the network, so the copy would take them as present.
/// With `newest_only`, a feed's older releases are not copied (their updates are).
pub async fn run(
    from: Bee,
    to: Bee,
    batch: B256,
    reference: B256,
    newest_only: bool,
) -> Result<Report> {
    let health = to.get_value("health").await?;
    let version = health["version"].as_str().unwrap_or_default();
    anyhow::ensure!(
        version.ends_with("-wasp"),
        "{} reports version {version:?}, not Wasp's: bzz-copy copies to Wasp only",
        to.base_url()
    );
    // Immutable batches only (.claude/agent/postage.md), checked before the first chunk.
    to.immutable_batch(&batch, "the batch (--batch)").await?;
    let c = Copying {
        from_probe: from.clone().with_retries(SOURCE_PROBES),
        from,
        to_probe: to.clone().with_retries(1),
        to,
        batch,
        copied: Default::default(),
    };
    let mut missing = 0;
    let mut skipped = Vec::new();
    let meta = bzz::root_metadata(&c, reference)
        .await
        .with_context(|| format!("reading manifest {reference}"))?;
    let feed = match Feed::from_metadata(&meta)? {
        None => {
            if newest_only {
                tracing::warn!("--newest-only has no effect on a manifest that names no feed");
            }
            missing += copy_site(&c, reference, None).await?;
            None
        }
        Some(feed) => {
            // The feed manifest itself, with its nodes' parities.
            missing += copy_site(&c, reference, None).await?;
            Some(copy_feed(&c, &feed, &mut missing, &mut skipped, newest_only).await?)
        }
    };
    Ok(Report {
        copied: c.copied.load(Ordering::Relaxed),
        parities_missing: missing,
        releases_skipped: skipped,
        feed,
    })
}

/// The manifest under `root` and every file it names, with the parities of both; returns
/// the parity chunks missing on both nodes, or damaged on the target and not on the source.
async fn copy_site(c: &Copying, root: B256, extra: Option<(B256, Arc<Vec<u8>>)>) -> Result<u64> {
    let src = WithChunk {
        inner: c.clone(),
        extra,
    };
    let refs = bzz::manifest_refs(&src, root).await?;
    let mut parities = refs.node_parities;
    for f in refs.files {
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
        // A parity's span need not describe its payload: the hash alone tells a sound one.
        let held = c.to_probe.get_chunk_if_any(&p).await.context(Stop)?;
        if held.as_ref().is_some_and(|w| check_cac(w, p).is_ok()) {
            continue;
        }
        let got = match c.from_probe.get_chunk_if_any(&p).await {
            Ok(w) => w,
            Err(e) => return Err(e.context(Stop)),
        };
        match got {
            Some(w) => {
                check_cac(&w, p).context(Stop)?;
                c.store(p, w.clone()).await?;
                // Over a damaged copy: read back, as for content chunks.
                if held.is_some() {
                    repaired(c, p, &w).await?;
                }
            }
            None => missing += 1,
        }
    }
    if missing > 0 {
        tracing::warn!(
            "{missing} parity chunks of {root} are on neither node, or damaged on the target and not on the source"
        );
    }
    Ok(missing)
}

/// Reads a repaired chunk back from the target (after `store` counted the upload in
/// `copied`): the repair took when the target now answers
/// the bytes stored. A Wasp of another build may keep its damaged copy; that is a [`Stop`].
async fn repaired(c: &Copying, address: B256, wire: &[u8]) -> Result<()> {
    let back = c.to_probe.get_chunk_if_any(&address).await.context(Stop)?;
    if back.as_deref() != Some(wire) {
        return Err(anyhow::anyhow!("the target kept its damaged copy of {address}").context(Stop));
    }
    Ok(())
}

/// Stores feed update `i` on the target (counted in `copied`); a refusal is a [`Stop`].
async fn store_update(c: &Copying, feed: &Feed, i: u64, wire: &[u8]) -> Result<()> {
    let got =
        c.to.upload_soc_wire(&c.batch, &feed.owner, wire)
            .await
            .context(Stop)?;
    if got != feed.address(i) {
        return Err(anyhow::anyhow!("the target stored feed update {i} as {got}").context(Stop));
    }
    c.copied.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// For a feed: the newest update the target holds, stored again when damaged there (counted in
/// `copied`); the newest update's content (always), the older releases' content the target
/// lacks (one with a chunk on neither node skipped; not with `newest_only`), then the updates the target lacks, oldest
/// first.
async fn copy_feed(
    c: &Copying,
    feed: &Feed,
    missing: &mut u64,
    skipped: &mut Vec<u64>,
    newest_only: bool,
) -> Result<(u64, B256)> {
    let held = feed.latest(&c.to_probe, None).await?;
    let have = held.as_ref().map(|(i, _)| *i);
    let (newest, wire) = feed
        .latest(&c.from_probe, have)
        .await?
        .with_context(|| match have {
            Some(i) => {
                format!("update {i} of the feed, which the target has, is not on the source")
            }
            None => "the feed has no update on the source".to_owned(),
        })?;
    let w = bzz::wrapped(feed, newest, &wire)?;
    // The newest update the target holds, as it holds it: one damaged on its disk (no longer
    // the owner's) is stored again from the source; a SOC upload replaces the record. One the
    // owner signed differently from the source's is valid, and kept. Before the newest
    // content is copied, which needs none of it: a failure there leaves the target's newest
    // release served.
    if let Some((h, held)) = &held
        && bzz::FeedUpdate::checked(feed, *h, held).is_err()
    {
        let fix = async {
            let good = if *h == newest {
                wire.clone()
            } else {
                c.from_probe
                    .chunk_if_any(feed.address(*h))
                    .await
                    .context(Stop)?
                    .with_context(|| {
                        format!("feed update {h} is damaged on the target and not on the source")
                    })?
            };
            bzz::FeedUpdate::checked(feed, *h, &good).context(Stop)?;
            tracing::warn!("feed update {h} is damaged on the target: stored again");
            store_update(c, feed, *h, &good).await?;
            repaired(c, feed.address(*h), &good).await
        };
        match fix.await {
            Ok(()) => {}
            // An older update the newer ones about to be stored supersede: a warning, never a
            // reason to hold the feed back.
            Err(e) if *h < newest => {
                tracing::warn!("feed update {h}, damaged on the target, not repaired: {e:#}")
            }
            Err(e) => return Err(e),
        }
    }
    // The newest update's content, always: a walk of it reads only the target once it is
    // complete there (on Wasp, some 450 local reads for the webapp), so a run never ends with
    // the newest update on the target and its content partly missing.
    let extra = w.chunk.clone().map(|ch| (w.address, Arc::new(ch)));
    *missing += copy_site(c, w.address, extra).await?;
    if have == Some(newest) {
        tracing::info!("feed at update {newest} on both nodes, with its content");
        return Ok((newest, w.address));
    }
    // Every update the target lacks is fetched and checked before any is stored.
    let mut updates = Vec::new();
    for i in have.map_or(0, |h| h + 1)..=newest {
        let wire = if i == newest {
            wire.clone()
        } else {
            match c.from_probe.chunk_if_any(feed.address(i)).await? {
                Some(w) => w,
                None => anyhow::bail!("feed update {i} is missing on the source, below {newest}"),
            }
        };
        bzz::FeedUpdate::checked(feed, i, &wire)?;
        updates.push((i, wire));
    }
    // The older releases, all before any update is stored. A release with a chunk on neither
    // node, or damaged on the target and not on the source (lost with an expired batch, or
    // one Bee failed to retrieve this time: the two look alike) or content this tool cannot read is skipped, warned about and listed in the
    // report; its update is stored, and a later run does not try it again. Anything else (a
    // node not answering, another status, a bad hash, Wasp refusing a chunk) stops the run
    // before any update is stored, so that the next run tries again.
    if newest_only && updates.len() > 1 {
        tracing::warn!(
            "--newest-only: the content of feed updates {} to {}, older than the newest, is not copied; once they are stored, a later run does not copy it either",
            updates[0].0,
            newest - 1
        );
    }
    for (i, wire) in &updates {
        if *i == newest || newest_only {
            continue;
        }
        let u = match bzz::wrapped(feed, *i, wire) {
            Ok(u) => u,
            Err(e) => {
                tracing::warn!("content of feed update {i}, not copied: {e:#}");
                skipped.push(*i);
                continue;
            }
        };
        let extra = u.chunk.clone().map(|ch| (u.address, Arc::new(ch)));
        match copy_site(c, u.address, extra).await {
            Ok(m) => *missing += m,
            Err(e) if is_stop(&e) => return Err(e.context(format!("copying feed update {i}"))),
            Err(e) => {
                tracing::warn!("content of feed update {i}, not (fully) copied: {e:#}");
                skipped.push(*i);
            }
        }
    }
    // The point of no return for what was skipped: once an update is stored, no later run
    // copies its content. Named here, before the first upload, so that a run that fails or
    // is stopped amid the uploads below still said it.
    if !skipped.is_empty() {
        tracing::warn!(
            "the content of feed updates {skipped:?} was not (fully) copied; once their updates are stored (next), no later run copies it"
        );
    }
    // Then the updates, oldest first: only SOC uploads, after every content copy above.
    for (i, wire) in updates {
        store_update(c, feed, i, &wire).await?;
    }
    Ok((newest, w.address))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copying(from: &str, to: &str) -> Copying {
        let bee = |u: &str| Bee::new(u.parse().unwrap()).unwrap().with_retries(1);
        Copying {
            from: bee(from),
            from_probe: bee(from),
            to: bee(to),
            to_probe: bee(to),
            batch: B256::ZERO,
            copied: Default::default(),
        }
    }

    /// A source that cannot be reached, or that answers a chunk with bytes that do not hash
    /// to its address, is a reason to stop; a chunk that two reachable nodes lack is content
    /// to skip.
    #[tokio::test]
    async fn tells_a_failing_node_from_a_missing_chunk() {
        // A node that answers 404 for every chunk but one, which it answers wrongly.
        let bad = B256::repeat_byte(2);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route(
                &format!("/chunks/{}", alloy::hex::encode(bad)),
                axum::routing::get(|| async { vec![1u8; 20] }),
            )
            .route(
                &format!("/chunks/{}", alloy::hex::encode(B256::repeat_byte(3))),
                axum::routing::get(|| async {
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        r#"{"code":500,"message":"internal error"}"#,
                    )
                }),
            )
            .fallback(|| async { (axum::http::StatusCode::NOT_FOUND, "{}") });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        // A target that holds nothing.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let empty = format!("http://{}/", listener.local_addr().unwrap());
        let app =
            axum::Router::new().fallback(|| async { (axum::http::StatusCode::NOT_FOUND, "{}") });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // Port 1: nothing listens there, so the connection is refused.
        let dead = "http://127.0.0.1:1/";
        let e = copying(dead, &empty)
            .chunk(B256::repeat_byte(1))
            .await
            .unwrap_err();
        assert!(is_stop(&e) && !bzz::is_missing(&e), "{e:#}");
        let e = copying(&url, &empty).chunk(bad).await.unwrap_err();
        assert!(is_stop(&e) && !bzz::is_missing(&e), "{e:#}");
        // A status other than a miss, from a node that answers.
        let e = copying(&url, &empty)
            .chunk(B256::repeat_byte(3))
            .await
            .unwrap_err();
        assert!(is_stop(&e) && !bzz::is_missing(&e), "{e:#}");
        let e = copying(&url, &empty)
            .chunk(B256::repeat_byte(1))
            .await
            .unwrap_err();
        assert!(bzz::is_missing(&e) && !is_stop(&e), "{e:#}");
    }
}
