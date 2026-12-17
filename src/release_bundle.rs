//! A release built once and uploaded as it is to several nodes (`site-bundle`, `site-upload`):
//! a site's chunks ([`crate::site_publish::build`]), and optionally a feed's manifest and one
//! signed feed update naming the site, written to a directory. Every node it goes to (the
//! mainnet Bee, Wasp) gets the same bytes, so both serve the same reference at the same feed
//! index, with the same timestamp, and Wasp needs nothing from a Bee (docs/wasp.md).
//!
//! The update's index is chosen once, when the bundle is built: the node named then (the
//! mainnet Bee) is asked for the feed's newest, and `--feed-after` refuses a node that sees
//! less than the newest index already used (the release log's, an earlier bundle's). A
//! finished bundle (one with `release.json`) is never built again, so a release that stopped
//! is resumed by uploading the same bundle; an unfinished one is removed and built again.
//!
//! Layout: `release.json` (what the bundle holds), `chunks.bin` (every content-addressed
//! chunk, `u32` length (big-endian) ‖ `span ‖ payload`), and with a feed `feed-update.bin`
//! (the SOC as `GET /chunks` returns it: `identifier ‖ signature ‖ span ‖ payload`).

use std::io::Write;
use std::path::Path;

use alloy::primitives::{Address, B256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};

use crate::site_publish::{self, Site};
use crate::swarm::bee::Bee;
use crate::swarm::bmt::cac_address;
use crate::swarm::bzz::{self, ChunkProbe, Feed};
use crate::swarm::soc;

/// Chunk uploads in flight.
const CONCURRENCY: usize = 16;
const META: &str = "release.json";
const CHUNKS: &str = "chunks.bin";
const UPDATE: &str = "feed-update.bin";

/// What a bundle holds (`release.json`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Meta {
    pub site: B256,
    pub files: usize,
    pub chunks: usize,
    /// keccak256 of `chunks.bin`: a chunk changed on disk hashes to another address, valid
    /// in itself, so the file as a whole is checked.
    pub chunks_hash: B256,
    pub feed: Option<FeedMeta>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FeedMeta {
    pub owner: Address,
    pub topic: B256,
    pub manifest: B256,
    pub index: u64,
    pub timestamp: u64,
}

/// A bundle read back and checked.
pub struct Bundle {
    pub meta: Meta,
    /// Wire form (`span ‖ payload`) of every chunk.
    pub chunks: Vec<Vec<u8>>,
    /// The feed update's SOC wire form.
    pub update: Option<Vec<u8>>,
}

/// The newest index of `feed` that `node` holds, refused when it is below `after` (the release
/// log's newest): a node that does not see the newest update yet would have the bundle
/// write a second version of an index.
pub async fn next_index<P: ChunkProbe>(node: &P, feed: &Feed, after: Option<u64>) -> Result<u64> {
    let newest = feed.latest(node, None).await?.map(|(i, _)| i);
    if let Some(after) = after {
        ensure!(
            newest.is_some_and(|n| n >= after),
            "the node's newest update of the feed is {}, below update {after} (--feed-after: \
             the release log's newest, or an earlier bundle's): the node does not see it yet, \
             or that bundle was never uploaded",
            newest.map_or("none".to_string(), |n| n.to_string())
        );
    }
    match newest {
        Some(n) => n.checked_add(1).context("the feed has no index left"),
        None => Ok(0),
    }
}

/// Whether `out` holds a bundle already. A directory that holds only a bundle's other files
/// (`chunks.bin`, `feed-update.bin`, or nothing) is a build that stopped, never read or
/// uploaded: it is removed, and the bundle is built again. Any other directory is refused,
/// never removed.
pub fn exists(out: &Path) -> Result<bool> {
    if out.join(META).exists() {
        return Ok(true);
    }
    if !out.exists() {
        return Ok(false);
    }
    let mut names = Vec::new();
    for e in std::fs::read_dir(out).with_context(|| format!("reading {}", out.display()))? {
        names.push(e?.file_name().to_string_lossy().into_owned());
    }
    ensure!(
        names.iter().all(|n| n == CHUNKS || n == UPDATE),
        "{} exists and is no bundle (it holds {names:?}): choose another --out",
        out.display()
    );
    for n in &names {
        std::fs::remove_file(out.join(n))?;
    }
    std::fs::remove_dir(out)
        .with_context(|| format!("removing the unfinished bundle {}", out.display()))?;
    Ok(false)
}

/// Writes the bundle of `site` to `out`, which must not hold one, with `feed` (key, topic and
/// the update's index) signed at `timestamp`. `out` is made with `create_dir`, which fails if
/// it exists (two builds at once: one fails), and `release.json` is written last: a bundle
/// without it is unfinished ([`exists`]).
pub fn write(
    out: &Path,
    site: &Site,
    feed: Option<(&PrivateKeySigner, &str, u64)>,
    timestamp: u64,
) -> Result<Meta> {
    ensure!(
        !exists(out)?,
        "{} holds a bundle: a bundle is built once; upload it with site-upload",
        out.display()
    );
    let mut chunks: Vec<Vec<u8>> = site.chunks.values().cloned().collect();
    let mut update = None;
    let feed_meta = match feed {
        Some((key, topic, index)) => {
            let f = site_publish::feed_of(key, topic);
            let (manifest, more) = site_publish::feed_manifest(&f)?;
            chunks.extend(more.into_values());
            let mut payload = timestamp.to_be_bytes().to_vec();
            payload.extend_from_slice(site.reference.as_slice());
            update = Some(soc::sign(key, f.identifier(index), payload)?.wire());
            Some(FeedMeta {
                owner: f.owner,
                topic: f.topic,
                manifest,
                index,
                timestamp,
            })
        }
        None => None,
    };
    chunks.sort();
    chunks.dedup();
    let mut body = Vec::new();
    for c in &chunks {
        body.extend_from_slice(&(c.len() as u32).to_be_bytes());
        body.extend_from_slice(c);
    }
    let meta = Meta {
        site: site.reference,
        files: site.files,
        chunks: chunks.len(),
        chunks_hash: keccak256(&body),
        feed: feed_meta,
    };
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir(out).with_context(|| format!("creating {}", out.display()))?;
    put(&out.join(CHUNKS), &body)?;
    if let Some(u) = &update {
        put(&out.join(UPDATE), u)?;
    }
    std::fs::File::open(out)?.sync_all()?;
    put(&out.join(META), &serde_json::to_vec_pretty(&meta)?)?;
    std::fs::File::open(out)?.sync_all()?;
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(meta)
}

fn put(path: &Path, data: &[u8]) -> Result<()> {
    let mut f =
        std::fs::File::create(path).with_context(|| format!("writing {}", path.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

/// Reads the bundle in `dir` and checks it: every chunk hashes, the counts agree, the site's
/// and the feed manifest's root chunks are there, and the update is signed by the feed's
/// owner at its index and names the site.
pub fn read(dir: &Path) -> Result<Bundle> {
    let meta: Meta = serde_json::from_slice(
        &std::fs::read(dir.join(META)).with_context(|| format!("reading {}", dir.display()))?,
    )
    .context("parsing release.json")?;
    let body = std::fs::read(dir.join(CHUNKS))?;
    ensure!(
        keccak256(&body) == meta.chunks_hash,
        "chunks.bin is not the file the bundle was built with"
    );
    let mut chunks = Vec::new();
    let mut addresses = std::collections::BTreeSet::new();
    let mut rest = &body[..];
    while !rest.is_empty() {
        ensure!(rest.len() >= 4, "chunks.bin ends inside a length");
        let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        ensure!(
            (8..=8 + 4096).contains(&n) && rest.len() >= 4 + n,
            "chunks.bin holds a chunk of {n} bytes, or ends inside one"
        );
        let c = rest[4..4 + n].to_vec();
        addresses.insert(cac_address(
            u64::from_le_bytes(c[..8].try_into().unwrap()),
            &c[8..],
        ));
        chunks.push(c);
        rest = &rest[4 + n..];
    }
    ensure!(
        chunks.len() == meta.chunks && addresses.len() == chunks.len(),
        "chunks.bin holds {} chunks ({} distinct), release.json says {}",
        chunks.len(),
        addresses.len(),
        meta.chunks
    );
    ensure!(
        addresses.contains(&meta.site),
        "the site's root chunk is not in the bundle"
    );
    let update = match &meta.feed {
        Some(fm) => {
            ensure!(
                addresses.contains(&fm.manifest),
                "the feed manifest is not in the bundle"
            );
            let wire = std::fs::read(dir.join(UPDATE))?;
            let f = Feed {
                owner: fm.owner,
                topic: fm.topic,
            };
            let (manifest, _) = site_publish::feed_manifest(&f)?;
            ensure!(
                manifest == fm.manifest,
                "release.json names the feed manifest {}, the feed's is {manifest}",
                fm.manifest
            );
            let w = bzz::wrapped(&f, fm.index, &wire).context("the bundle's feed update")?;
            let parsed = soc::parse(&wire).context("the bundle's feed update")?;
            ensure!(
                parsed.payload.get(..8) == Some(&fm.timestamp.to_be_bytes()[..]),
                "the feed update's timestamp is not release.json's {}",
                fm.timestamp
            );
            ensure!(
                w.address == meta.site,
                "the bundle's feed update names {}, not the site {}",
                w.address,
                meta.site
            );
            Some(wire)
        }
        None => None,
    };
    Ok(Bundle {
        meta,
        chunks,
        update,
    })
}

/// What an upload did with the feed update.
#[derive(Debug, PartialEq)]
pub enum UpdateOutcome {
    None,
    Written,
    AlreadyThere,
}

/// What [`upload`] asks of the node before it sends anything: the batch usable and immutable,
/// no other update at the update's index, and the update before it there (no gap: feeds are
/// read as having none). Returns whether the node holds the update already. `site-upload
/// --check` runs only this, so a release checks every node before it goes to any.
pub async fn check(bee: &Bee, batch: B256, bundle: &Bundle) -> Result<bool> {
    let info = bee.immutable_batch(&batch, "the batch (--batch)").await?;
    ensure!(info.usable, "the batch {batch} is not usable");
    let feed = bundle.meta.feed.as_ref().zip(bundle.update.as_ref());
    let mut held = None;
    if let Some((fm, wire)) = feed {
        let f = Feed {
            owner: fm.owner,
            topic: fm.topic,
        };
        held = bee.chunk_if_any(f.address(fm.index)).await?;
        if let Some(h) = &held {
            ensure!(
                h == wire,
                "the node holds another update at index {} of the feed: the bundle is not \
                 uploaded there",
                fm.index
            );
        } else if fm.index > 0 {
            ensure!(
                bee.chunk_if_any(f.address(fm.index - 1)).await?.is_some(),
                "the node lacks update {} of the feed: update {} would leave a gap (a bundle \
                 of that release, uploaded first, fills it)",
                fm.index - 1,
                fm.index
            );
        }
    }
    Ok(held.is_some())
}

/// Uploads `bundle` to `bee` on `batch` (immutable), after [`check`]: every chunk, then the
/// feed update unless the node holds it already; with `pin`, pins the site and the feed
/// manifest on the node.
pub async fn upload(bee: &Bee, batch: B256, bundle: &Bundle, pin: bool) -> Result<UpdateOutcome> {
    let held = check(bee, batch, bundle).await?;
    let feed = bundle.meta.feed.as_ref().zip(bundle.update.as_ref());
    futures::stream::iter(bundle.chunks.iter().cloned())
        .map(|w| async move {
            let a = cac_address(u64::from_le_bytes(w[..8].try_into().unwrap()), &w[8..]);
            let got = bee
                .upload_chunk(&batch, w)
                .await
                .with_context(|| format!("uploading chunk {a}"))?;
            ensure!(got == a, "the node stored chunk {a} as {got}");
            Ok::<_, anyhow::Error>(())
        })
        .buffer_unordered(CONCURRENCY)
        .try_collect::<()>()
        .await?;
    if pin {
        bee.pin(&bundle.meta.site).await?;
        if let Some(fm) = &bundle.meta.feed {
            bee.pin(&fm.manifest).await?;
        }
    }
    let Some((fm, wire)) = feed else {
        return Ok(UpdateOutcome::None);
    };
    if held {
        return Ok(UpdateOutcome::AlreadyThere);
    }
    let f = Feed {
        owner: fm.owner,
        topic: fm.topic,
    };
    let got = bee.upload_soc_wire(&batch, &fm.owner, wire).await?;
    ensure!(
        got == f.address(fm.index),
        "the node stored feed update {} as {got}",
        fm.index
    );
    let Some(back) = bee.chunk_if_any(f.address(fm.index)).await? else {
        bail!("the feed update {} just written is not there", fm.index);
    };
    ensure!(
        &back == wire,
        "the node holds another update {} after writing it",
        fm.index
    );
    Ok(UpdateOutcome::Written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site() -> (impl std::ops::Deref<Target = std::path::PathBuf>, Site) {
        let d = crate::wasp::tests::tempdir();
        std::fs::create_dir_all(d.join("v")).unwrap();
        std::fs::write(d.join("index.html"), b"<html>r</html>").unwrap();
        std::fs::write(d.join("v/m.wasm"), vec![3u8; 7000]).unwrap();
        let s = site_publish::build(&d.to_path_buf(), "index.html", None).unwrap();
        (d, s)
    }

    #[test]
    fn writes_once_and_reads_back_checked() {
        let (_d, s) = site();
        let out = crate::wasp::tests::tempdir();
        let path = out.join("rel");
        let key = PrivateKeySigner::random();
        let meta = write(&path, &s, Some((&key, "t", 4)), 1_700_000_000).unwrap();
        let b = read(&path).unwrap();
        assert_eq!(b.meta, meta);
        let fm = meta.feed.as_ref().unwrap();
        assert_eq!(
            (fm.index, fm.timestamp, fm.owner),
            (4, 1_700_000_000, key.address())
        );
        assert_eq!(
            b.chunks.len(),
            s.chunks.len() + 1,
            "the feed manifest's one chunk"
        );
        // Built once: a second build is refused, and no temporary directory is left.
        assert!(write(&path, &s, Some((&key, "t", 4)), 1).is_err());
        let names: Vec<_> = std::fs::read_dir(out.to_path_buf())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["rel"]);

        // A changed chunk, a changed update and a short file are refused.
        let mut chunks = std::fs::read(path.join(CHUNKS)).unwrap();
        let n = chunks.len();
        chunks[n - 1] ^= 1;
        std::fs::write(path.join(CHUNKS), &chunks).unwrap();
        assert!(read(&path).is_err());
        chunks[n - 1] ^= 1;
        std::fs::write(path.join(CHUNKS), &chunks[..n - 1]).unwrap();
        assert!(read(&path).is_err());
        std::fs::write(path.join(CHUNKS), &chunks).unwrap();
        let mut u = std::fs::read(path.join(UPDATE)).unwrap();
        let m = u.len();
        u[m - 1] ^= 1;
        std::fs::write(path.join(UPDATE), &u).unwrap();
        assert!(read(&path).is_err());
    }

    #[test]
    fn an_unfinished_bundle_is_built_again_and_release_json_is_checked() {
        let (_d, s) = site();
        let out = crate::wasp::tests::tempdir();
        let path = out.join("rel");
        // A build that stopped before release.json: removed, and built again.
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(CHUNKS), b"partial").unwrap();
        let key = PrivateKeySigner::random();
        write(&path, &s, Some((&key, "t", 0)), 7).unwrap();
        read(&path).unwrap();
        // A directory that is no bundle is refused, and kept.
        let other = out.join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("key"), b"secret").unwrap();
        assert!(write(&other, &s, None, 0).is_err());
        assert!(other.join("key").exists());
        // A missing parent is made.
        write(&out.join("a/b"), &s, None, 0).unwrap();
        // release.json's timestamp and manifest must be the update's and the feed's.
        let good = std::fs::read(path.join(META)).unwrap();
        let mut m: Meta = serde_json::from_slice(&good).unwrap();
        m.feed.as_mut().unwrap().timestamp = 8;
        std::fs::write(path.join(META), serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(read(&path).is_err());
        let mut m: Meta = serde_json::from_slice(&good).unwrap();
        m.feed.as_mut().unwrap().manifest = s.reference;
        std::fs::write(path.join(META), serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(read(&path).is_err());
    }

    #[test]
    fn a_bundle_without_a_feed() {
        let (_d, s) = site();
        let out = crate::wasp::tests::tempdir();
        let meta = write(&out.join("rel"), &s, None, 0).unwrap();
        assert!(meta.feed.is_none());
        let b = read(&out.join("rel")).unwrap();
        assert!(b.update.is_none());
        assert_eq!(b.chunks.len(), s.chunks.len());
    }
}
