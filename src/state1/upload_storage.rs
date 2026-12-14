//! Uploads the storage and code records of a state1 base (docs/state1-storage.md) to a Bee
//! node, beside a base whose account records `state1-upload` has published from the same
//! staging directory: the code's content-addressed chunks first (`code-chunks.bin`), then the
//! code records that name them (`code-records.bin`), then the storage records
//! (`storage.bin`), then a check that every one of them can be fetched back.
//!
//! The account base's upload must be done (`upload.json`, its origin stored): the storage and
//! code records are read through accounts the base proves, and are stamped with the base's
//! batch under the base's owner (docs/state1-storage.md: code is "stamped on the new base's
//! batch"). Both stagings must be done (`storage-build.json`, `code-build.json`).
//!
//! Resumable (`.claude/agent/long-jobs.md`), as `state1-upload`: `upload-storage.json` records,
//! after every group of [`super::upload::GROUP`] objects stored or checked, the file and byte
//! offset reached. A resume sends the group in progress again, byte for byte (chunks are
//! content-addressed and SOC signatures deterministic). A stop loses at most one group.

use super::base::{load_done, staged_at};
use super::upload::{UploadState, fetch_back, lock};
use crate::addr::io::write_atomic;
use crate::addr::stamps::{GRACE_DAYS, SLOT_SECS, Stamps};
use crate::sink::{Object, Sink};
use crate::swarm::bee::Bee;
use crate::swarm::postage::BucketLoad;
use crate::swarm::soc;
use alloy::primitives::{Address, B256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use futures::stream::{self, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The staged files, in upload order, and whether each holds chunks (`address ‖ length ‖
/// span ‖ data`) rather than records (`identifier ‖ length ‖ payload`).
const FILES: [(&str, bool); 3] = [
    ("code-chunks.bin", true),
    ("code-records.bin", false),
    ("storage.bin", false),
];

/// Where an upload of the storage and code stands, saved in `upload-storage.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageUploadState {
    pub owner: Address,
    pub batch: B256,
    /// The files' lengths when the upload began: a restaging after it is refused.
    pub lens: Vec<u64>,
    pub file: usize,
    pub offset: u64,
    pub stored: u64,
    pub check_file: usize,
    pub check_offset: u64,
    pub checked: u64,
    pub done: bool,
}

impl StorageUploadState {
    fn save(&self, dir: &Path) -> Result<()> {
        write_atomic(
            &dir.join("upload-storage.json"),
            &serde_json::to_vec_pretty(self)?,
        )
    }
}

/// Whether the staging that writes `json` in `dir` is done.
fn staging_done(dir: &Path, json: &str, command: &str) -> Result<()> {
    let p = dir.join(json);
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&p).with_context(|| format!("reading {} ({command})", p.display()))?,
    )
    .with_context(|| format!("reading {}", p.display()))?;
    ensure!(
        v["done"].as_bool() == Some(true),
        "the staging in {} is not done: run {command} to finish it",
        dir.display()
    );
    Ok(())
}

/// The address an object of `file` is stored under: a chunk's own, a record's SOC address.
fn address(chunk: bool, id: &B256, owner: &Address) -> B256 {
    if chunk {
        *id
    } else {
        soc::soc_address(id, owner)
    }
}

/// Uploads the staged storage and code records in `dir` to `bee`, signed by `signer`, with
/// the batch and owner of the base's own upload there. Resumes an upload that stopped.
pub async fn upload_storage(
    bee: &Bee,
    dir: &Path,
    signer: PrivateKeySigner,
    concurrency: usize,
) -> Result<StorageUploadState> {
    let _upload = lock(dir, "upload.lock", "another state1-upload")?;
    let _build = lock(dir, "build.lock", "a state1-build or a state1-select")?;
    load_done(dir)?;
    let base: UploadState = serde_json::from_slice(
        &std::fs::read(dir.join("upload.json"))
            .with_context(|| format!("{}: the account base is not uploaded", dir.display()))?,
    )
    .context("reading upload.json")?;
    ensure!(
        base.origin,
        "the account base in {} is not uploaded to its end (no origin): finish state1-upload \
         first",
        dir.display()
    );
    let owner = signer.address();
    ensure!(
        base.owner == owner,
        "the account base in {} is uploaded under owner {}, not {owner}",
        dir.display(),
        base.owner
    );
    staging_done(dir, "storage-build.json", "state1-storage-stage")?;
    staging_done(dir, "code-build.json", "state1-code-stage")?;
    send(bee, dir, signer, base.batch, concurrency).await
}

/// Sends the three staged files in `dir` with `batch`, then fetches every object back;
/// resumes from `upload-storage.json`. The caller has checked the staging and the base.
async fn send(
    bee: &Bee,
    dir: &Path,
    signer: PrivateKeySigner,
    batch: B256,
    concurrency: usize,
) -> Result<StorageUploadState> {
    let owner = signer.address();
    let lens = FILES
        .iter()
        .map(|(f, _)| Ok(std::fs::metadata(dir.join(f))?.len()))
        .collect::<Result<Vec<u64>>>()?;

    let path = dir.join("upload-storage.json");
    let saved: Option<StorageUploadState> = if path.exists() {
        Some(
            serde_json::from_slice(&std::fs::read(&path)?)
                .context("reading upload-storage.json")?,
        )
    } else {
        None
    };
    if let Some(s) = &saved {
        ensure!(
            s.lens == lens && s.owner == owner && s.batch == batch,
            "{} holds an upload of other staged files, owner or batch: files staged again \
             after their upload began are not uploaded",
            dir.display()
        );
    }
    let resumed = saved.is_some();
    let mut state = saved.unwrap_or(StorageUploadState {
        owner,
        batch,
        lens,
        file: 0,
        offset: 0,
        stored: 0,
        check_file: 0,
        check_offset: 0,
        checked: 0,
        done: false,
    });
    if state.done {
        eprintln!(
            "state1 storage and code already uploaded: {} objects",
            state.stored
        );
        return Ok(state);
    }
    let stamps = Stamps::open(bee.clone(), batch, Vec::new(), GRACE_DAYS, SLOT_SECS).await?;
    check_capacity(bee, dir, owner, batch, resumed).await?;
    state.save(dir)?;
    let sink = Sink::bee(bee.clone(), Arc::new(stamps), signer, concurrency);
    let group = super::upload::group();

    // 1. Every object, file by file, group by group.
    let mut report = Instant::now();
    while state.file < FILES.len() {
        let (name, chunk) = FILES[state.file];
        let mut objects = staged_at(&dir.join(name), state.offset)?;
        loop {
            let mut w = sink.writer(sink.stamp(None).await?);
            let (mut n, mut end) = (0u64, state.offset);
            for r in objects.by_ref().take(group) {
                let (id, payload, after) = r?;
                w.put(if chunk {
                    Object::Chunk {
                        address: id,
                        wire: payload,
                    }
                } else {
                    Object::Soc {
                        identifier: id,
                        payload,
                    }
                })
                .await?;
                (n, end) = (n + 1, after);
            }
            w.finish().await?;
            if n == 0 {
                break;
            }
            state.offset = end;
            state.stored += n;
            state.save(dir)?;
            if report.elapsed() >= Duration::from_secs(60) {
                eprintln!(
                    "state1 storage upload: {} objects stored, {name} at byte {}",
                    state.stored, state.offset
                );
                report = Instant::now();
            }
        }
        state.file += 1;
        state.offset = 0;
        state.save(dir)?;
    }

    // 2. Every object can be fetched back as staged.
    while state.check_file < FILES.len() {
        let (name, chunk) = FILES[state.check_file];
        let mut objects = staged_at(&dir.join(name), state.check_offset)?;
        loop {
            let some = objects.by_ref().take(group).collect::<Result<Vec<_>>>()?;
            let Some(end) = some.last().map(|r| r.2) else {
                break;
            };
            let n = some.len() as u64;
            let sink = &sink;
            stream::iter(some)
                .map(|(id, payload, _)| async move {
                    if chunk {
                        chunk_back(bee, sink, id, payload).await
                    } else {
                        fetch_back(bee, sink, id, payload).await
                    }
                })
                .buffer_unordered(concurrency.max(1))
                .try_collect::<Vec<()>>()
                .await?;
            state.check_offset = end;
            state.checked += n;
            state.save(dir)?;
            if report.elapsed() >= Duration::from_secs(60) {
                eprintln!(
                    "state1 storage upload: {} objects fetched back, {name} at byte {}",
                    state.checked, state.check_offset
                );
                report = Instant::now();
            }
        }
        state.check_file += 1;
        state.check_offset = 0;
        state.save(dir)?;
    }
    state.done = true;
    state.save(dir)?;
    Ok(state)
}

/// Fetches chunk `address` back and checks it is the staged one; one Bee does not have is
/// sent again and fetched once more.
async fn chunk_back(bee: &Bee, sink: &Sink, address: B256, wire: Vec<u8>) -> Result<()> {
    let raw = match bee.get_chunk_if_any(&address).await {
        Ok(Some(raw)) => raw,
        Ok(None) => {
            eprintln!("state1 storage upload: chunk {address} not found, sending it again");
            sink.put(
                Object::Chunk {
                    address,
                    wire: wire.clone(),
                },
                sink.stamp(None).await?,
            )
            .await?;
            bee.get_chunk(&address)
                .await
                .with_context(|| format!("fetching chunk {address} back, sent again"))?
        }
        Err(e) => return Err(e).with_context(|| format!("fetching chunk {address} back")),
    };
    ensure!(
        raw == wire,
        "chunk {address} fetched back is not the staged one"
    );
    Ok(())
}

/// Refuses an upload the batch cannot take (`.claude/agent/postage.md`): every object of the
/// three files, counted per bucket, on top of what the batch holds (the base's records
/// among them).
async fn check_capacity(
    bee: &Bee,
    dir: &Path,
    owner: Address,
    batch: B256,
    resumed: bool,
) -> Result<()> {
    let mut load = BucketLoad::default();
    for (name, chunk) in FILES {
        for r in staged_at(&dir.join(name), 0)? {
            let (id, _, _) = r?;
            load.add(&address(chunk, &id, &owner));
        }
    }
    let have = bee
        .buckets(&batch)
        .await
        .with_context(|| format!("reading the fill of batch {batch}"))?;
    if let Some(o) = crate::addr::export::overflow(load.counts(), &have, resumed) {
        bail!(
            "batch {batch} cannot take the storage and code in {}: its bucket {:#06x} would \
             hold {} chunks, and holds at most {} ({} there now, {} of these). Nothing more is \
             uploaded",
            dir.display(),
            o.bucket,
            o.total,
            have.upper_bound,
            o.have,
            o.new
        );
    }
    eprintln!(
        "state1 storage upload: {} chunks, fullest bucket {}; batch {batch} takes them",
        load.chunks(),
        load.fullest()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::soc;

    /// A staged file of `objects` (`identifier ‖ u16 length ‖ payload`).
    fn write(path: &Path, objects: &[(B256, Vec<u8>)]) {
        let mut f = Vec::new();
        for (id, payload) in objects {
            f.extend_from_slice(id.as_slice());
            f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            f.extend_from_slice(payload);
        }
        std::fs::write(path, f).unwrap();
    }

    #[tokio::test]
    async fn the_storage_and_code_go_to_the_node_and_come_back() {
        let node = crate::wasp::tests::tempdir();
        let bee = crate::wasp::tests::start_default(node.to_path_buf()).await;
        let batch = bee.default_batch("test").await.unwrap();
        let dir = crate::wasp::tests::tempdir();
        // Two code chunks, two code records and three storage records.
        let chunks: Vec<(B256, Vec<u8>)> = [b"code one".to_vec(), b"code two".to_vec()]
            .into_iter()
            .map(|d| {
                let wire = ethswarm_verify::file::chunk_wire(d.len() as u64, &d);
                (crate::swarm::bmt::cac_address(d.len() as u64, &d), wire)
            })
            .collect();
        let records = |n: u8, k: u8| -> Vec<(B256, Vec<u8>)> {
            (0..n)
                .map(|i| (B256::repeat_byte(k + i), vec![k, i, 7]))
                .collect()
        };
        write(&dir.join("code-chunks.bin"), &chunks);
        write(&dir.join("code-records.bin"), &records(2, 0x10));
        write(&dir.join("storage.bin"), &records(3, 0x20));
        let signer = PrivateKeySigner::random();
        let owner = signer.address();
        let s = send(&bee, &dir, signer.clone(), batch, 2).await.unwrap();
        assert!(s.done);
        assert_eq!((s.stored, s.checked), (7, 7));
        for (address, wire) in &chunks {
            assert_eq!(&bee.get_chunk(address).await.unwrap(), wire);
        }
        for (id, payload) in records(3, 0x20) {
            let a = soc::soc_address(&id, &owner);
            let raw = bee.get_chunk(&a).await.unwrap();
            assert_eq!(soc::verify(&raw, &a, &owner).unwrap(), payload);
        }
        // Done: a second run sends nothing; files staged again are refused.
        assert_eq!(send(&bee, &dir, signer.clone(), batch, 2).await.unwrap(), s);
        write(&dir.join("storage.bin"), &records(4, 0x20));
        let e = send(&bee, &dir, signer, batch, 2).await.unwrap_err();
        assert!(e.to_string().contains("staged again"), "{e}");
    }

    #[tokio::test]
    async fn an_unfinished_base_or_staging_is_refused() {
        let dir = crate::wasp::tests::tempdir();
        let bee = Bee::new("http://127.0.0.1:1/".parse().unwrap()).unwrap();
        // No build.json: not a staging directory of a done build.
        let e = upload_storage(&bee, &dir, PrivateKeySigner::random(), 1)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("build.json"), "{e:#}");
        std::fs::write(dir.join("storage-build.json"), br#"{"done": false}"#).unwrap();
        let e = staging_done(&dir, "storage-build.json", "state1-storage-stage").unwrap_err();
        assert!(e.to_string().contains("not done"), "{e}");
        std::fs::write(dir.join("storage-build.json"), br#"{"done": true}"#).unwrap();
        staging_done(&dir, "storage-build.json", "state1-storage-stage").unwrap();
    }
}
