//! `site-publish`: uploads a website (a directory) chunk by chunk, with a Mantaray manifest
//! built here ([`crate::swarm::bzz::write`]), and points a sequence feed at it. It works
//! against Wasp, which takes no `/bzz` uploads, and against Bee alike (`POST /chunks`,
//! `POST /soc`), and the site gets the same reference on both: what is tested on one node is
//! byte for byte what another serves.
//!
//! Every run is a resume: chunks are content-addressed, and no feed update is written when the
//! feed's newest already names the site.

use std::collections::BTreeMap;
use std::path::Path;

use alloy::primitives::{B256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, TryStreamExt};

use crate::swarm::bee::{BEE_FACTORY_CHAIN, Bee};
use crate::swarm::bzz::{self, Feed, write::Manifest};
use crate::swarm::file::{chunk_wire, file_tree};
use crate::swarm::soc;

/// Chunk uploads in flight.
const CONCURRENCY: usize = 16;
/// The largest site read (the webapp is a few MB).
const MAX_SITE: u64 = 512 << 20;

/// A site built in memory: its manifest's reference and every chunk, each once.
pub struct Site {
    pub reference: B256,
    pub files: usize,
    /// Wire form (`span ‖ payload`) by address.
    pub chunks: BTreeMap<B256, Vec<u8>>,
}

/// The `Content-Type` of a file by its extension: those of Go's `mime` package, which Bee's
/// tar upload uses, for the types a website ships; anything else is
/// `application/octet-stream`.
pub fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "text/xml; charset=utf-8",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// The files below `dir`, as (path with `/` separators, full path), in path order. Entries
/// whose name starts with `.` are left out (a build's marker file, say); a symbolic link or
/// a name that is not UTF-8 is refused.
fn files(dir: &Path) -> Result<Vec<(String, std::path::PathBuf)>> {
    let mut out = Vec::new();
    let mut todo = vec![(String::new(), dir.to_path_buf())];
    while let Some((prefix, d)) = todo.pop() {
        for e in std::fs::read_dir(&d).with_context(|| format!("reading {}", d.display()))? {
            let e = e?;
            let name = e.file_name();
            let name = name
                .to_str()
                .with_context(|| format!("a name that is not UTF-8 in {}", d.display()))?;
            if name.starts_with('.') {
                continue;
            }
            let path = format!("{prefix}{name}");
            let t = e.file_type()?;
            if t.is_dir() {
                todo.push((format!("{path}/"), e.path()));
            } else if t.is_file() {
                out.push((path, e.path()));
            } else {
                bail!("{} is neither a file nor a directory", e.path().display());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Builds the site in `dir`: every file (see [`files`]) as a plain chunk tree, with
/// `Content-Type` and `Filename` in its fork's metadata, and `/` naming the index document
/// (and the error document, if given), which must be files of the site.
pub fn build(dir: &Path, index: &str, error: Option<&str>) -> Result<Site> {
    let files = files(dir)?;
    ensure!(!files.is_empty(), "{} holds no files", dir.display());
    let mut chunks = BTreeMap::new();
    let mut sink = |a: B256, span: u64, payload: &[u8]| {
        chunks.insert(a, chunk_wire(span, payload));
        Ok(())
    };
    let mut manifest = Manifest::default();
    let mut total = 0u64;
    for (path, full) in &files {
        // The size before the read: a stray large file is refused, not loaded.
        let len = std::fs::metadata(full)
            .with_context(|| format!("reading {}", full.display()))?
            .len();
        total += len;
        ensure!(
            total <= MAX_SITE,
            "the site is larger than {MAX_SITE} bytes"
        );
        let data = std::fs::read(full).with_context(|| format!("reading {}", full.display()))?;
        ensure!(
            data.len() as u64 == len,
            "the size of {} changed while it was read",
            full.display()
        );
        ensure!(!data.is_empty(), "{} is empty", full.display());
        let r = file_tree(&data, &mut sink)?;
        let name = path.rsplit('/').next().unwrap();
        manifest.add(
            path.as_bytes(),
            r,
            BTreeMap::from([
                ("Content-Type".to_string(), content_type(name).to_string()),
                ("Filename".to_string(), name.to_string()),
            ]),
        )?;
    }
    let mut root = BTreeMap::new();
    for (key, doc) in [
        ("website-index-document", Some(index)),
        ("website-error-document", error),
    ] {
        let Some(doc) = doc else { continue };
        ensure!(
            files.iter().any(|(p, _)| p == doc),
            "{key} {doc} is no file of the site"
        );
        root.insert(key.to_string(), doc.to_string());
    }
    manifest.add(b"/", B256::ZERO, root)?;
    let reference = manifest.save(&mut sink)?;
    Ok(Site {
        reference,
        files: files.len(),
        chunks,
    })
}

/// A sequence feed by its owner's key and topic string (bee-js's `Topic.fromString`: the
/// keccak256 of the string).
pub fn feed_of(key: &PrivateKeySigner, topic: &str) -> Feed {
    Feed {
        owner: key.address(),
        topic: keccak256(topic.as_bytes()),
    }
}

/// The feed manifest of `feed` (as bee-js writes it) and its chunks.
pub fn feed_manifest(feed: &Feed) -> Result<(B256, BTreeMap<B256, Vec<u8>>)> {
    let mut chunks = BTreeMap::new();
    let r = bzz::write::feed_manifest(feed, &mut |a, span, payload| {
        chunks.insert(a, chunk_wire(span, payload));
        Ok(())
    })?;
    Ok((r, chunks))
}

/// What a run did.
#[derive(Debug, PartialEq)]
pub struct Published {
    pub chunks: usize,
    /// The feed manifest, the newest update's index, and whether this run wrote it.
    pub feed: Option<(B256, u64, bool)>,
}

/// Uploads every chunk of `site` to `bee` on `batch` (immutable), and with `feed` its
/// manifest and, unless the feed's newest update names the site already, the next update
/// (v1, `timestamp ‖ reference`, as bee-js's `uploadReference` writes). A feed is written
/// only on a test stack, a node reporting chain 1337 (Wasp, bee-factory); see below.
pub async fn publish(
    bee: &Bee,
    batch: B256,
    site: &Site,
    feed: Option<(&PrivateKeySigner, &str)>,
) -> Result<Published> {
    // A feed has one publisher, through one node. Bee answers a chunk it cannot reach as it
    // answers a missing one, so a Bee on a real network that cannot retrieve the newest update
    // yet takes the one before for the newest, and a run would write a second version of that
    // index. On Wasp a missing update is missing: its store answers for itself
    // (bee-factory is a disposable stack: a second version there harms nothing).
    // Refused before anything is uploaded.
    if feed.is_some() {
        let chain = bee.wallet_chain().await?;
        ensure!(
            chain == BEE_FACTORY_CHAIN,
            "the node reports chain {chain}: site-publish writes a feed only on a test stack \
             (chain {BEE_FACTORY_CHAIN}: Wasp, bee-factory); publish without --feed-topic"
        );
    }
    let info = bee.immutable_batch(&batch, "the batch (--batch)").await?;
    ensure!(info.usable, "the batch {batch} is not usable");
    let mut more = BTreeMap::new();
    let feed = match feed {
        Some((key, topic)) => {
            let f = feed_of(key, topic);
            let manifest;
            (manifest, more) = feed_manifest(&f)?;
            Some((key, f, manifest))
        }
        None => None,
    };
    let count = site.chunks.len() + more.len();
    // One copy per upload in flight, not of the whole site.
    futures::stream::iter(site.chunks.iter().chain(more.iter()))
        .map(|(a, w)| async move {
            let a = *a;
            let got = bee
                .upload_chunk(&batch, w.clone())
                .await
                .with_context(|| format!("uploading chunk {a}"))?;
            ensure!(got == a, "the node stored chunk {a} as {got}");
            Ok::<_, anyhow::Error>(())
        })
        .buffer_unordered(CONCURRENCY)
        .try_collect::<()>()
        .await?;
    let Some((key, f, manifest)) = feed else {
        return Ok(Published {
            chunks: count,
            feed: None,
        });
    };
    // The newest update: on Wasp a missing one is missing; bee-factory is disposable (see the
    // check above).
    let next = match f.latest(bee, None).await? {
        Some((i, wire)) => {
            if bzz::wrapped(&f, i, &wire)?.address == site.reference {
                return Ok(Published {
                    chunks: count,
                    feed: Some((manifest, i, false)),
                });
            }
            i.checked_add(1).context("the feed has no index left")?
        }
        None => 0,
    };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let mut payload = secs.to_be_bytes().to_vec();
    payload.extend_from_slice(site.reference.as_slice());
    let update = soc::sign(key, f.identifier(next), payload)?;
    let got = bee.upload_soc(&batch, &f.owner, &update).await?;
    ensure!(
        got == f.address(next),
        "the node stored feed update {next} as {got}"
    );
    // Read back: the node resolves the feed to this site now.
    let (i, wire) = f
        .latest(bee, Some(next))
        .await?
        .context("the feed update just written is not there")?;
    let named = bzz::wrapped(&f, i, &wire)?.address;
    ensure!(
        i == next && named == site.reference,
        "after writing update {next}, the node's newest is {i}, naming {named}"
    );
    Ok(Published {
        chunks: count,
        feed: Some((manifest, next, true)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::bmt::cac_address;
    use crate::swarm::bzz::{lookup_file, root_metadata, tests::Mem};

    fn address_of(wire: &[u8]) -> B256 {
        cac_address(
            u64::from_le_bytes(wire[..8].try_into().unwrap()),
            &wire[8..],
        )
    }

    fn site_dir() -> impl std::ops::Deref<Target = std::path::PathBuf> {
        let d = crate::wasp::tests::tempdir();
        let p = d.to_path_buf();
        std::fs::create_dir_all(p.join("v/abc/wasm")).unwrap();
        std::fs::write(p.join("index.html"), b"<html>v1</html>").unwrap();
        std::fs::write(p.join("v/abc/style.css"), b"body{}").unwrap();
        std::fs::write(p.join("v/abc/wasm/m.wasm"), vec![1u8; 10_000]).unwrap();
        std::fs::write(p.join(".e2s-explorer-build"), b"").unwrap();
        d
    }

    #[tokio::test]
    async fn builds_a_site_whose_files_read_back_with_their_types() {
        let d = site_dir();
        let site = build(&d.to_path_buf(), "index.html", None).unwrap();
        assert_eq!(site.files, 3);
        let mem = Mem::default();
        for w in site.chunks.values() {
            assert_eq!(mem.put(w.clone()), address_of(w));
        }
        let meta = root_metadata(&mem, site.reference).await.unwrap();
        assert_eq!(meta["website-index-document"], "index.html");
        assert!(!meta.contains_key("website-error-document"));
        let (_, m) = lookup_file(&mem, site.reference, b"v/abc/wasm/m.wasm")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(m["Content-Type"], "application/wasm");
        assert_eq!(m["Filename"], "m.wasm");
        // The marker file is left out.
        assert!(
            lookup_file(&mem, site.reference, b".e2s-explorer-build")
                .await
                .unwrap()
                .is_none()
        );
        // The same directory, the same reference.
        assert_eq!(
            build(&d.to_path_buf(), "index.html", None)
                .unwrap()
                .reference,
            site.reference
        );
    }

    #[test]
    fn refuses_an_index_or_error_document_the_site_lacks() {
        let d = site_dir();
        assert!(build(&d.to_path_buf(), "missing.html", None).is_err());
        assert!(build(&d.to_path_buf(), "index.html", Some("404.html")).is_err());
        assert!(build(&d.to_path_buf(), "index.html", Some("index.html")).is_ok());
    }

    #[test]
    fn leaves_out_dot_names_and_refuses_links_and_empty_files() {
        let d = site_dir();
        let p = d.to_path_buf();
        std::fs::create_dir_all(p.join(".git")).unwrap();
        std::fs::write(p.join(".git/HEAD"), b"ref").unwrap();
        let names: Vec<String> = files(&p).unwrap().into_iter().map(|(n, _)| n).collect();
        assert_eq!(
            names,
            ["index.html", "v/abc/style.css", "v/abc/wasm/m.wasm"]
        );
        std::os::unix::fs::symlink(p.join("index.html"), p.join("link.html")).unwrap();
        assert!(build(&p, "index.html", None).is_err());
        std::fs::remove_file(p.join("link.html")).unwrap();
        std::fs::write(p.join("empty.txt"), b"").unwrap();
        assert!(build(&p, "index.html", None).is_err());
        std::fs::remove_file(p.join("empty.txt")).unwrap();
        assert!(build(&p, "index.html", None).is_ok());
    }

    #[test]
    fn content_types_by_extension() {
        assert_eq!(content_type("a.MJS"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(content_type("x.woff2"), "font/woff2");
        assert_eq!(content_type("LICENSE"), "application/octet-stream");
    }
}
