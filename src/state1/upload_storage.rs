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

use super::base::{BaseSpec, load_done, staged_at};
use super::code_stage::CodeState;
use super::storage_stage::StageState;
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Set once a test's miss was taken.
static MISSED: AtomicBool = AtomicBool::new(false);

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

/// Reads the state a staging wrote in `dir` (`json`), as `command` names it.
fn read_state<T: serde::de::DeserializeOwned>(dir: &Path, json: &str, command: &str) -> Result<T> {
    let p = dir.join(json);
    serde_json::from_slice(
        &std::fs::read(&p).with_context(|| format!("reading {} ({command})", p.display()))?,
    )
    .with_context(|| format!("reading {}", p.display()))
}

/// The length of `name` in `dir`.
fn len(dir: &Path, name: &str) -> Result<u64> {
    Ok(std::fs::metadata(dir.join(name))
        .with_context(|| {
            format!(
                "the staged file {} is missing or unreadable (written by {})",
                dir.join(name).display(),
                if name == "storage.bin" {
                    "state1-storage-stage"
                } else {
                    "state1-code-stage"
                }
            )
        })?
        .len())
}

/// Checks that both stagings in `dir` are done, of the base's chain and block, and that the
/// staged files are exactly what they recorded; returns the code hashes left out for their
/// length (`too_long`).
fn check_stagings(dir: &Path, spec: &BaseSpec) -> Result<Vec<B256>> {
    let st: StageState = read_state(dir, "storage-build.json", "state1-storage-stage")?;
    let begun = dir.join("upload-storage.json").exists();
    ensure!(
        st.done,
        "the storage staging in {} is not done: run state1-storage-stage to finish it",
        dir.display()
    );
    ensure!(
        st.rule == super::storage_stage::rule(),
        "the storage in {} was staged under {}, this binary cuts by {}: {}",
        dir.display(),
        if st.rule.is_empty() {
            "an unrecorded rule"
        } else {
            &st.rule
        },
        super::storage_stage::rule(),
        if begun {
            "its upload began, so resume it with the binary that began it"
        } else {
            "stage it again from the start"
        }
    );
    ensure!(
        (st.chain, st.block) == (spec.chain, spec.block),
        "the storage in {} is staged for block {} of chain {}, the base is of block {} of \
         chain {}",
        dir.display(),
        st.block,
        st.chain,
        spec.block,
        spec.chain
    );
    ensure!(
        len(dir, "storage.bin")? == st.offset,
        "storage.bin in {} is not the length its staging recorded ({})",
        dir.display(),
        st.offset
    );
    let code: CodeState = read_state(dir, "code-build.json", "state1-code-stage")?;
    ensure!(
        code.done,
        "the code staging in {} is not done: run state1-code-stage to finish it",
        dir.display()
    );
    let cs = code.spec.as_ref().context("code-build.json has no spec")?;
    ensure!(
        (cs.chain, cs.block, cs.state_root) == (spec.chain, spec.block, spec.state_root),
        "the code in {} is staged for block {} of chain {} (state root {}), the base is of \
         block {} of chain {} (state root {})",
        dir.display(),
        cs.block,
        cs.chain,
        cs.state_root,
        spec.block,
        spec.chain,
        spec.state_root
    );
    ensure!(
        len(dir, "code-records.bin")? == code.out_records
            && len(dir, "code-chunks.bin")? == code.out_chunks,
        "the code files in {} are not the lengths their staging recorded",
        dir.display()
    );
    Ok(code.too_long)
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
///
/// Code longer than EIP-170's limit has no record form, and the code staging leaves it out
/// (`too_long`): the upload refuses unless `allow_too_long`, so the owner decides.
pub async fn upload_storage(
    bee: &Bee,
    dir: &Path,
    signer: PrivateKeySigner,
    batch: B256,
    concurrency: usize,
    allow_too_long: bool,
) -> Result<StorageUploadState> {
    ensure!(
        dir.join("build.json").is_file(),
        "{} is not a staging directory of state1-build (no build.json)",
        dir.display()
    );
    let _upload = lock(
        dir,
        "upload.lock",
        "another state1-upload or a state1-upload-storage",
    )?;
    let _build = lock(
        dir,
        "build.lock",
        "a state1-build, state1-select, state1-upload or state1-upload-storage",
    )?;
    // No staging may rewrite its files while they are sent.
    let _storage = lock(
        dir,
        "storage.lock",
        "a state1-storage-stage or a state1-upload-storage",
    )?;
    let _code = lock(
        dir,
        "code.lock",
        "a state1-code-stage or a state1-upload-storage",
    )?;
    let spec = load_done(dir)?.spec;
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
    ensure!(
        base.spec == spec,
        "{} holds the upload of another base than its build.json: the storage and code are \
         checked against the build, so they go only under that base's own upload",
        dir.display()
    );
    ensure!(
        batch == base.batch,
        "the account base in {} is stamped with batch {}; --batch {batch} would stamp its \
         storage and code elsewhere",
        dir.display(),
        base.batch
    );
    let owner = signer.address();
    ensure!(
        base.owner == owner,
        "the account base in {} is uploaded under owner {}, not {owner}",
        dir.display(),
        base.owner
    );
    // A finished upload is reported as such, whatever binary reads it now.
    // (Of these same files, owner and batch: a restaging after it goes on to the checks,
    // which refuse it.)
    // A missing file goes on to the checks, which name the staging to run.
    let now = FILES
        .iter()
        .map(|(f, _)| len(dir, f))
        .collect::<Result<Vec<u64>>>()
        .ok();
    if let Ok(b) = std::fs::read(dir.join("upload-storage.json"))
        && let Ok(s) = serde_json::from_slice::<StorageUploadState>(&b)
        && s.done
        // Its files, or files removed since (a finished upload needs them no more).
        && now.as_ref().is_none_or(|n| n == &s.lens)
        && s.owner == signer.address()
        && s.batch == batch
    {
        eprintln!(
            "state1 storage and code already uploaded: {} objects",
            s.stored
        );
        return Ok(s);
    }
    let too_long = check_stagings(dir, &spec)?;
    if !too_long.is_empty() {
        ensure!(
            allow_too_long,
            "{} code hashes of the base are longer than EIP-170 allows and have no record (the \
             first: {}): readers of those accounts get no code. Pass --allow-too-long to upload \
             the rest",
            too_long.len(),
            too_long[0]
        );
        eprintln!(
            "state1 storage upload: {} code hashes left out for their length (--allow-too-long)",
            too_long.len()
        );
    }
    send(bee, dir, signer, base.batch, concurrency, &Stop::default()).await
}

/// Where a test stops the upload: after this many saved groups of each phase.
#[derive(Default)]
struct Stop {
    stored: Option<u64>,
    checked: Option<u64>,
    group: Option<usize>,
    /// The first chunk checked acts as if Bee did not have it.
    miss: bool,
}

/// Sends the three staged files in `dir` with `batch`, then fetches every object back;
/// resumes from `upload-storage.json`. The caller has checked the staging and the base.
async fn send(
    bee: &Bee,
    dir: &Path,
    signer: PrivateKeySigner,
    batch: B256,
    concurrency: usize,
    stop: &Stop,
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
    // Only before the first group: a resumed upload passed this check on the same files,
    // owner and batch (pinned by `lens`: a staging is deterministic, so files of the same
    // lengths under the same recorded staging states are taken as the same files), and on a resume the check could not
    // refuse anyway (an immutable bucket never holds more than its bound), so it would only
    // read every staged file again.
    if !resumed {
        check_capacity(bee, dir, owner, batch).await?;
    }
    state.save(dir)?;
    let sink = Sink::bee(bee.clone(), Arc::new(stamps), signer, concurrency);
    let group = stop.group.unwrap_or_else(super::upload::group);
    let (mut stored_groups, mut checked_groups) = (0u64, 0u64);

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
            stored_groups += 1;
            ensure!(stop.stored != Some(stored_groups), "stopped (test)");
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
                    let missed = stop.miss && chunk && !MISSED.swap(true, Ordering::Relaxed);
                    if chunk {
                        chunk_back(bee, sink, id, payload, missed).await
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
            checked_groups += 1;
            ensure!(stop.checked != Some(checked_groups), "stopped (test)");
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
async fn chunk_back(
    bee: &Bee,
    sink: &Sink,
    address: B256,
    wire: Vec<u8>,
    missed: bool,
) -> Result<()> {
    let raw = match bee.get_chunk_if_any(&address).await {
        Ok(Some(raw)) if !missed => raw,
        Ok(_) => {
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
/// among them). Run before the first group only.
async fn check_capacity(bee: &Bee, dir: &Path, owner: Address, batch: B256) -> Result<()> {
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
    if let Some(o) = crate::addr::export::overflow(load.counts(), &have, false) {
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

    fn records(n: u8, k: u8) -> Vec<(B256, Vec<u8>)> {
        (0..n)
            .map(|i| (B256::repeat_byte(k + i), vec![k, i, 7]))
            .collect()
    }

    #[tokio::test]
    async fn the_storage_and_code_go_to_the_node_and_come_back_after_stops() {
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
        write(&dir.join("code-chunks.bin"), &chunks);
        write(&dir.join("code-records.bin"), &records(2, 0x10));
        write(&dir.join("storage.bin"), &records(3, 0x20));
        let signer = PrivateKeySigner::random();
        let owner = signer.address();
        // Groups of one object: stopped after the third stored, then after the first
        // fetched back; each resume goes on from what upload-storage.json saved.
        let at = |stored, checked| Stop {
            stored,
            checked,
            group: Some(1),
            miss: false,
        };
        let run = |stop| send(&bee, &dir, signer.clone(), batch, 2, stop);
        let (first, second, last, none) = (
            at(Some(3), None),
            at(None, Some(1)),
            // The last resume checks from the second chunk on: it is taken as missing and
            // sent again.
            Stop {
                miss: true,
                ..at(None, None)
            },
            Stop::default(),
        );
        assert!(run(&first).await.is_err());
        let saved: StorageUploadState =
            serde_json::from_slice(&std::fs::read(dir.join("upload-storage.json")).unwrap())
                .unwrap();
        assert_eq!((saved.file, saved.stored, saved.checked), (1, 3, 0));
        assert!(run(&second).await.is_err());
        let s = run(&last).await.unwrap();
        assert!(MISSED.load(Ordering::Relaxed));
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
        // Done: a further run sends nothing; files staged again are refused.
        assert_eq!(run(&none).await.unwrap(), s);
        write(&dir.join("storage.bin"), &records(4, 0x20));
        let e = run(&none).await.unwrap_err();
        assert!(e.to_string().contains("staged again"), "{e}");
    }

    #[test]
    fn stagings_of_another_block_or_length_are_refused() {
        let dir = crate::wasp::tests::tempdir();
        let spec = BaseSpec {
            chain: 1,
            block: 7,
            block_hash: B256::ZERO,
            state_root: B256::repeat_byte(3),
            mainnet_cut: true,
        };
        let storage = |block: u64, offset: u64, done: bool| {
            let st = StageState {
                chain: 1,
                rule: super::super::storage_stage::rule(),
                block,
                offset,
                counts: Default::default(),
                done,
            };
            std::fs::write(
                dir.join("storage-build.json"),
                serde_json::to_vec(&st).unwrap(),
            )
            .unwrap();
        };
        let code = |block: u64, too_long: Vec<B256>| {
            let c = CodeState {
                spec: Some(super::super::code_stage::CodeSpec {
                    chain: 1,
                    block,
                    state_root: B256::repeat_byte(3),
                    erigon_block: 5,
                    erigon_code_len: 0,
                }),
                out_records: 6,
                out_chunks: 0,
                too_long,
                done: true,
                ..Default::default()
            };
            std::fs::write(dir.join("code-build.json"), serde_json::to_vec(&c).unwrap()).unwrap();
        };
        std::fs::write(dir.join("storage.bin"), [0u8; 4]).unwrap();
        std::fs::write(dir.join("code-records.bin"), [0u8; 6]).unwrap();
        std::fs::write(dir.join("code-chunks.bin"), []).unwrap();
        let err = |want: &str| {
            let e = check_stagings(&dir, &spec).unwrap_err().to_string();
            assert!(e.contains(want), "{e}");
        };
        storage(7, 4, false);
        code(7, vec![]);
        err("not done");
        // A storage.bin cut under another rule (here: none recorded).
        let mut st: StageState =
            serde_json::from_slice(&std::fs::read(dir.join("storage-build.json")).unwrap())
                .unwrap();
        st.rule = String::new();
        st.done = true;
        std::fs::write(
            dir.join("storage-build.json"),
            serde_json::to_vec(&st).unwrap(),
        )
        .unwrap();
        err("an unrecorded rule");
        storage(8, 4, true);
        err("block 8");
        storage(7, 5, true);
        err("not the length");
        storage(7, 4, true);
        code(9, vec![]);
        err("block 9");
        code(7, vec![B256::repeat_byte(1)]);
        assert_eq!(
            check_stagings(&dir, &spec).unwrap(),
            vec![B256::repeat_byte(1)]
        );
    }

    /// A fabricated staging directory: a done flat-cut base of block 7 uploaded under
    /// `owner` with `batch` (origin stored or not), and done stagings of its storage and
    /// code (`too_long` as given).
    fn staging_dir(
        dir: &Path,
        owner: Address,
        batch: B256,
        origin: bool,
        too_long: Vec<B256>,
    ) -> BaseSpec {
        let spec = BaseSpec {
            chain: 1,
            block: 7,
            block_hash: B256::repeat_byte(4),
            state_root: B256::repeat_byte(3),
            mainnet_cut: false,
        };
        write(&dir.join("buckets.bin"), &records(2, 0x40));
        write(&dir.join("head.bin"), &records(1, 0x50));
        write(&dir.join("origin.bin"), &records(1, 0x60));
        let build = super::super::base::BuildState {
            spec: spec.clone(),
            dump_accounts: 0,
            dump_len: 0,
            dump_last_key: None,
            next_bucket: 0,
            accounts: 0,
            dump_offset: 0,
            buckets_offset: std::fs::metadata(dir.join("buckets.bin")).unwrap().len(),
            records: 2,
            splits: 0,
            root_checked: true,
            done: true,
        };
        std::fs::write(dir.join("build.json"), serde_json::to_vec(&build).unwrap()).unwrap();
        let base = UploadState {
            spec: spec.clone(),
            owner,
            batch,
            lens: vec![],
            file: 1,
            offset: 0,
            stored: 4,
            head: true,
            check_file: 2,
            check_offset: 0,
            checked: 3,
            origin,
        };
        std::fs::write(dir.join("upload.json"), serde_json::to_vec(&base).unwrap()).unwrap();
        write(&dir.join("code-chunks.bin"), &[]);
        write(&dir.join("code-records.bin"), &records(2, 0x10));
        write(&dir.join("storage.bin"), &records(3, 0x20));
        let len = |f: &str| std::fs::metadata(dir.join(f)).unwrap().len();
        let st = StageState {
            chain: 1,
            rule: super::super::storage_stage::rule(),
            block: 7,
            offset: len("storage.bin"),
            counts: Default::default(),
            done: true,
        };
        std::fs::write(
            dir.join("storage-build.json"),
            serde_json::to_vec(&st).unwrap(),
        )
        .unwrap();
        let c = CodeState {
            spec: Some(super::super::code_stage::CodeSpec {
                chain: 1,
                block: 7,
                state_root: spec.state_root,
                erigon_block: 5,
                erigon_code_len: 0,
            }),
            out_records: len("code-records.bin"),
            out_chunks: 0,
            too_long,
            done: true,
            ..Default::default()
        };
        std::fs::write(dir.join("code-build.json"), serde_json::to_vec(&c).unwrap()).unwrap();
        spec
    }

    #[tokio::test]
    async fn the_command_refuses_no_origin_another_batch_or_owner_or_long_code_then_runs() {
        let node = crate::wasp::tests::tempdir();
        let bee = crate::wasp::tests::start_default(node.to_path_buf()).await;
        let batch = bee.default_batch("test").await.unwrap();
        let signer = PrivateKeySigner::random();
        let owner = signer.address();
        let refused = |origin: bool,
                       too_long: Vec<B256>,
                       key: PrivateKeySigner,
                       b: B256,
                       allow: bool,
                       want: &'static str| {
            let bee = bee.clone();
            async move {
                let dir = crate::wasp::tests::tempdir();
                staging_dir(&dir, owner, batch, origin, too_long);
                let e = upload_storage(&bee, &dir, key, b, 1, allow)
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(e.contains(want), "{want}: {e}");
                assert!(!dir.join("upload-storage.json").exists(), "{want}");
            }
        };
        refused(false, vec![], signer.clone(), batch, false, "no origin").await;
        refused(
            true,
            vec![],
            signer.clone(),
            B256::repeat_byte(9),
            false,
            "would stamp",
        )
        .await;
        refused(
            true,
            vec![],
            PrivateKeySigner::random(),
            batch,
            false,
            "is uploaded under owner",
        )
        .await;
        refused(
            true,
            vec![B256::repeat_byte(1)],
            signer.clone(),
            batch,
            false,
            "--allow-too-long",
        )
        .await;
        // The upload of another base than the build: refused.
        {
            let dir = crate::wasp::tests::tempdir();
            staging_dir(&dir, owner, batch, true, vec![]);
            let mut base: UploadState =
                serde_json::from_slice(&std::fs::read(dir.join("upload.json")).unwrap()).unwrap();
            base.spec.block = 8;
            std::fs::write(dir.join("upload.json"), serde_json::to_vec(&base).unwrap()).unwrap();
            let e = upload_storage(&bee, &dir, signer.clone(), batch, 1, false)
                .await
                .unwrap_err()
                .to_string();
            assert!(e.contains("another base"), "{e}");
        }
        // A staged file missing: the staging to run is named, not a bare path.
        {
            let dir = crate::wasp::tests::tempdir();
            staging_dir(&dir, owner, batch, true, vec![]);
            std::fs::remove_file(dir.join("code-chunks.bin")).unwrap();
            let e = upload_storage(&bee, &dir, signer.clone(), batch, 1, false)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                e.contains("state1-code-stage") && e.contains("code-chunks.bin"),
                "{e}"
            );
        }
        // Allowed: the run goes to the end through the command.
        let dir = crate::wasp::tests::tempdir();
        staging_dir(&dir, owner, batch, true, vec![B256::repeat_byte(1)]);
        let s = upload_storage(&bee, &dir, signer.clone(), batch, 1, true)
            .await
            .unwrap();
        assert!(s.done);
        // Finished: reported as such, even when a later binary cuts by another rule.
        let mut st: StageState =
            serde_json::from_slice(&std::fs::read(dir.join("storage-build.json")).unwrap())
                .unwrap();
        st.rule = String::new();
        std::fs::write(
            dir.join("storage-build.json"),
            serde_json::to_vec(&st).unwrap(),
        )
        .unwrap();
        assert_eq!(
            upload_storage(&bee, &dir, signer.clone(), batch, 1, true)
                .await
                .unwrap(),
            s
        );
        // Files staged again after it are refused, not reported as uploaded.
        st.rule = super::super::storage_stage::rule();
        std::fs::write(
            dir.join("storage-build.json"),
            serde_json::to_vec(&st).unwrap(),
        )
        .unwrap();
        write(&dir.join("code-records.bin"), &records(3, 0x10));
        let e = upload_storage(&bee, &dir, signer.clone(), batch, 1, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("not the lengths") || e.contains("staged again"),
            "{e}"
        );
        // Its files removed after it: still reported as uploaded.
        std::fs::remove_file(dir.join("storage.bin")).unwrap();
        assert!(
            upload_storage(&bee, &dir, signer, batch, 1, true)
                .await
                .unwrap()
                .done
        );
        assert_eq!((s.stored, s.checked), (5, 5));
        let (id, payload) = &records(3, 0x20)[2];
        let a = soc::soc_address(id, &owner);
        let raw = bee.get_chunk(&a).await.unwrap();
        assert_eq!(&soc::verify(&raw, &a, &owner).unwrap(), payload);
    }

    #[tokio::test]
    async fn a_directory_that_is_not_a_staging_directory_is_left_alone() {
        let dir = crate::wasp::tests::tempdir();
        let bee = Bee::new("http://127.0.0.1:1/".parse().unwrap()).unwrap();
        let e = upload_storage(&bee, &dir, PrivateKeySigner::random(), B256::ZERO, 1, false)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("not a staging directory"), "{e:#}");
        assert!(!dir.join("upload.lock").exists());
    }
}
