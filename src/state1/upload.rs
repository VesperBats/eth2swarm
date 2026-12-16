//! Uploads a staged state1 base to a Bee node (docs/state1.md, *Publishing*, the upload
//! after the build's four steps): the bucket and node records, the path records and the
//! crown through the sink, the head record, a check that every one of them can be fetched
//! back, and the origin last.
//!
//! Before anything is sent, header `S` is fetched from the RPC node and verified, and its hash
//! and state root must be the ones the base was built for (the builder checked the records
//! against that state root), and the batch must take the whole base.
//!
//! Resumable (`.claude/agent/long-jobs.md`): `upload.json` in the staging directory records,
//! after every group of [`GROUP`] records stored, the file and byte offset reached, then
//! whether the head is stored, how far the fetch-back check got, and whether the origin is
//! stored. A resume continues from there and sends the group in progress again, byte for
//! byte (every record is deterministic, and SOC signatures are too). A stop loses at most one
//! group, seconds of work. The head and origin are the staged ones, which the build fixed
//! before the upload began, so a resume publishes exactly those.

use super::base::{BaseSpec, load_done, staged_at};
use crate::addr::io::write_atomic;
use crate::addr::stamps::{GRACE_DAYS, SLOT_SECS, Stamps};
use crate::sink::{Object, Sink};
use crate::swarm::bee::Bee;
use crate::swarm::postage::BucketLoad;
use crate::swarm::soc;
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use futures::stream::{self, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Records stored, or checked, between two saves of the state.
pub const GROUP: usize = 4096;

/// [`GROUP`], or for a test `ETH2SWARM_STATE1_GROUP` (a small base still in several groups).
pub(super) fn group() -> usize {
    match std::env::var("ETH2SWARM_STATE1_GROUP")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
    {
        Some(n) => {
            eprintln!("state1 upload: groups of {n} records (ETH2SWARM_STATE1_GROUP, a test's)");
            n
        }
        None => GROUP,
    }
}

/// Stops the upload at `name` when `ETH2SWARM_STATE1_FAILPOINT` names it (the end-to-end
/// test's interrupt, `.claude/agent/long-jobs.md`).
fn failpoint(name: &str) -> Result<()> {
    match std::env::var("ETH2SWARM_STATE1_FAILPOINT") {
        Ok(v) if v == name => bail!("failpoint {name}"),
        _ => Ok(()),
    }
}

/// The staged files sent through the sink, in order (a flat cut has only the first).
const FILES: [&str; 3] = ["buckets.bin", "paths.bin", "crown.bin"];

/// Where an upload stands, saved in `upload.json` beside the staged files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadState {
    pub spec: BaseSpec,
    pub owner: Address,
    pub batch: B256,
    /// The staged files' lengths when the upload began: a rebuild after it is refused.
    pub lens: Vec<u64>,
    /// The file (an index into the cut's files) and byte offset the upload continues at, and
    /// the records stored before it.
    pub file: usize,
    pub offset: u64,
    pub stored: u64,
    pub head: bool,
    /// The fetch-back check: the file (the cut's files, then `head.bin`) and byte offset it
    /// continues at, and the records checked before it.
    pub check_file: usize,
    pub check_offset: u64,
    pub checked: u64,
    pub origin: bool,
}

impl UploadState {
    fn save(&self, dir: &Path) -> Result<()> {
        write_atomic(&dir.join("upload.json"), &serde_json::to_vec_pretty(self)?)
    }
}

/// The staged files of a cut, in upload order.
fn files(spec: &BaseSpec) -> &'static [&'static str] {
    if spec.mainnet_cut {
        &FILES
    } else {
        &FILES[..1]
    }
}

/// The one record of `head.bin` or `origin.bin`.
fn single(dir: &Path, name: &str) -> Result<(B256, Vec<u8>)> {
    let mut it = staged_at(&dir.join(name), 0)?;
    let (id, payload, _) = it.next().with_context(|| format!("{name} is empty"))??;
    ensure!(it.next().is_none(), "{name} holds more than one record");
    Ok((id, payload))
}

/// Locks `name` in `dir` for this process, or says which command holds it.
pub(crate) fn lock(dir: &Path, name: &str, what: &str) -> Result<std::fs::File> {
    let path = dir.join(name);
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!("{what} holds {}", path.display())
        }
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// Uploads the base staged in `dir` to `bee`, signed by `signer`, stamped with `batch` (on
/// bee-factory, by default the batch of an earlier run, else the node's first usable
/// immutable one). Resumes an upload of the same base.
pub async fn upload(
    provider: &impl Provider,
    bee: &Bee,
    dir: &Path,
    signer: PrivateKeySigner,
    batch: Option<B256>,
    concurrency: usize,
) -> Result<UploadState> {
    // No build may restage the files while they are sent, and one upload at a time.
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
    let build = load_done(dir)?;
    let spec = build.spec.clone();
    let owner = signer.address();
    let names = files(&spec);
    let lens = names
        .iter()
        .chain(&["head.bin", "origin.bin"])
        .map(|f| Ok(std::fs::metadata(dir.join(f))?.len()))
        .collect::<Result<Vec<u64>>>()?;

    // Header S, verified, must be the block the base was built for.
    let chain = provider
        .get_chain_id()
        .await
        .context("reading the chain ID")?;
    ensure!(
        chain == spec.chain,
        "the RPC node serves chain {chain}; the base is of chain {}",
        spec.chain
    );
    let header = crate::chain::fetch_verified_block(provider, spec.block).await?;
    ensure!(
        header.hash == spec.block_hash,
        "block {} has hash {}; the base was built for {}: build it again with the right \
         --block-hash",
        spec.block,
        header.hash,
        spec.block_hash
    );
    ensure!(
        header.header.state_root == spec.state_root,
        "block {} has state root {}; the base was built for {}",
        spec.block,
        header.header.state_root,
        spec.state_root
    );

    let state_path = dir.join("upload.json");
    let saved: Option<UploadState> = if state_path.exists() {
        Some(
            serde_json::from_slice(&std::fs::read(&state_path)?)
                .with_context(|| format!("reading {}", state_path.display()))?,
        )
    } else {
        None
    };
    if let Some(s) = &saved {
        ensure!(
            s.spec == spec && s.lens == lens,
            "{} was uploaded from another build of the base: a base whose upload began is not \
             built again",
            dir.display()
        );
        ensure!(
            s.owner == owner,
            "{} is uploaded under owner {}, not {owner}",
            dir.display(),
            s.owner
        );
    }
    let batch = match (batch, &saved) {
        (Some(b), Some(s)) => {
            ensure!(
                b == s.batch,
                "{} is uploaded with batch {}; --batch {b} would stamp the rest elsewhere",
                dir.display(),
                s.batch
            );
            b
        }
        (Some(b), None) => b,
        // Only bee-factory takes a batch by default; there the earlier run's.
        (None, saved) => {
            let first = bee
                .default_batch("state1-upload needs --batch <batch id>")
                .await?;
            saved.as_ref().map_or(first, |s| s.batch)
        }
    };
    // A saved state, even of offset 0, may have stored a group before its first save.
    let resumed = saved.is_some();
    let mut state = saved.unwrap_or(UploadState {
        spec: spec.clone(),
        owner,
        batch,
        lens,
        file: 0,
        offset: 0,
        stored: 0,
        head: false,
        check_file: 0,
        check_offset: 0,
        checked: 0,
        origin: false,
    });
    if state.origin {
        eprintln!(
            "state1 base of block {} already uploaded: {} records",
            spec.block, state.stored
        );
        return Ok(state);
    }
    let stamps = Stamps::open(bee.clone(), batch, Vec::new(), GRACE_DAYS, SLOT_SECS).await?;
    check_origin(bee, dir, spec.chain, owner).await?;
    check_capacity(bee, dir, names, owner, batch, resumed).await?;
    state.save(dir)?;
    let sink = Sink::bee(bee.clone(), Arc::new(stamps), signer, concurrency);
    let group = group();

    // 1. The records below the head, group by group.
    let mut report = Instant::now();
    while state.file < names.len() {
        let mut records = staged_at(&dir.join(names[state.file]), state.offset)?;
        loop {
            let mut w = sink.writer(sink.stamp(None).await?);
            let (mut n, mut end) = (0u64, state.offset);
            for r in records.by_ref().take(group) {
                let (identifier, payload, after) = r?;
                w.put(Object::Soc {
                    identifier,
                    payload,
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
            failpoint("stored-group")?;
            if report.elapsed() >= Duration::from_secs(60) {
                eprintln!(
                    "state1 upload: {} records stored, {} at byte {}",
                    state.stored, names[state.file], state.offset
                );
                report = Instant::now();
            }
        }
        state.file += 1;
        state.offset = 0;
        state.save(dir)?;
    }

    // 2. The head: everything before it is stored (the writers finished).
    if !state.head {
        let (id, payload) = single(dir, "head.bin")?;
        sink.put_record(id, payload).await?;
        state.stored += 1;
        state.head = true;
        state.save(dir)?;
        failpoint("head")?;
    }

    // 3. Everything before the origin can be fetched back, as signed and staged.
    let checked: Vec<&str> = names.iter().copied().chain(["head.bin"]).collect();
    while state.check_file < checked.len() {
        let mut records = staged_at(&dir.join(checked[state.check_file]), state.check_offset)?;
        loop {
            let some = records.by_ref().take(group).collect::<Result<Vec<_>>>()?;
            let Some(end) = some.last().map(|r| r.2) else {
                break;
            };
            let n = some.len() as u64;
            let sink = &sink;
            stream::iter(some)
                .map(|(id, payload, _)| async move { fetch_back(bee, sink, id, payload).await })
                .buffer_unordered(concurrency.max(1))
                .try_collect::<Vec<()>>()
                .await?;
            state.check_offset = end;
            state.checked += n;
            state.save(dir)?;
            failpoint("checked-group")?;
            if report.elapsed() >= Duration::from_secs(60) {
                eprintln!(
                    "state1 upload: {} records fetched back, {} at byte {}",
                    state.checked, checked[state.check_file], state.check_offset
                );
                report = Instant::now();
            }
        }
        state.check_file += 1;
        state.check_offset = 0;
        state.save(dir)?;
    }

    // 4. The origin, last: a reader that finds it may rely on the rest.
    let (id, payload) = single(dir, "origin.bin")?;
    sink.put_record(id, payload).await?;
    // Stored but not saved: the resume stores the same origin again.
    failpoint("origin")?;
    state.stored += 1;
    state.origin = true;
    state.save(dir)?;
    Ok(state)
}

/// Fetches record `id` back and checks it is the staged one, signed by the sink's owner. A
/// record Bee does not have is sent again (the same bytes into the same slot) and fetched
/// once more, so a resume can finish without the stored phase; a record that comes back
/// different stays fatal.
pub(super) async fn fetch_back(bee: &Bee, sink: &Sink, id: B256, payload: Vec<u8>) -> Result<()> {
    let owner = sink.owner();
    let address = soc::soc_address(&id, &owner);
    // The test's miss (`ETH2SWARM_STATE1_MISS=1`): the first record a run checks acts as if
    // Bee did not have it.
    let missed =
        std::env::var("ETH2SWARM_STATE1_MISS").is_ok_and(|v| v == "1") && MISSED.set(()).is_ok();
    let raw = match bee.get_chunk_if_any(&address).await {
        Ok(Some(raw)) if !missed => raw,
        Ok(_) => {
            eprintln!("state1 upload: record {id} (chunk {address}) not found, sending it again");
            sink.put(
                Object::Soc {
                    identifier: id,
                    payload: payload.clone(),
                },
                sink.stamp(None).await?,
            )
            .await?;
            bee.get_chunk(&address).await.with_context(|| {
                format!("fetching record {id} back (chunk {address}), sent again")
            })?
        }
        Err(e) => {
            return Err(e).with_context(|| format!("fetching record {id} back (chunk {address})"));
        }
    };
    let got = soc::verify(&raw, &address, &owner)
        .with_context(|| format!("record {id} fetched back (chunk {address})"))?;
    ensure!(
        got == payload,
        "record {id} fetched back (chunk {address}) is not the staged one"
    );
    Ok(())
}

/// Set once the test's miss was taken.
static MISSED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Refuses a key that published another state1 base: the origin's identifier names no block,
/// so a second base would write a second origin over the same SOC address (docs/state1.md,
/// *Identifiers*: a new dataset takes a new key). The staged origin found there is this base's
/// own, from an earlier run. Bee answers a missing chunk and one it cannot reach alike, so
/// only a found origin is conclusive; any other error stops the upload. A key whose earlier
/// base stopped before its origin is not found here: a new base takes a new key.
async fn check_origin(bee: &Bee, dir: &Path, chain: u64, owner: Address) -> Result<()> {
    let (id, staged) = single(dir, "origin.bin")?;
    let address = soc::soc_address(&id, &owner);
    let found = bee
        .get_chunk_if_any(&address)
        .await
        .with_context(|| format!("looking for an origin of owner {owner} (chunk {address})"))?;
    if let Some(raw) = found {
        let what = match soc::verify(&raw, &address, &owner) {
            Ok(p) if p == staged => return Ok(()),
            Ok(p) => match ethswarm_verify::state1::records::Origin::decode(&p) {
                Ok(o) => format!("the base of block {} ({})", o.block, o.block_hash),
                Err(e) => format!("an origin this version cannot read: {e:#}"),
            },
            Err(e) => format!("a chunk that does not verify: {e:#}"),
        };
        bail!(
            "owner {owner} already published a state1 base on chain {chain}: {what}. A new base \
             takes a new key"
        );
    }
    Ok(())
}

/// Refuses an upload the batch cannot take (`.claude/agent/postage.md`): every chunk of the
/// base, counted per bucket, on top of what the batch holds. A resumed upload stamps the
/// chunks it stored already into the same slots, so it counts the larger of the two: exact on
/// a batch that serves this base only, as `postage.md` asks (on bee-factory's shared default
/// batch a resume may pass and the batch refuse a chunk later).
async fn check_capacity(
    bee: &Bee,
    dir: &Path,
    names: &[&str],
    owner: Address,
    batch: B256,
    resumed: bool,
) -> Result<()> {
    let mut load = BucketLoad::default();
    for name in names.iter().chain(&["head.bin", "origin.bin"]) {
        for r in staged_at(&dir.join(name), 0)? {
            let (id, _, _) = r?;
            load.add(&soc::soc_address(&id, &owner));
        }
    }
    let have = bee
        .buckets(&batch)
        .await
        .with_context(|| format!("reading the fill of batch {batch}"))?;
    if let Some(o) = crate::addr::export::overflow(load.counts(), &have, resumed) {
        bail!(
            "batch {batch} cannot take the state1 base in {}: its bucket {:#06x} would hold {} \
             chunks, and holds at most {} ({} there now, {} of the base). Nothing more is \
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
        "state1 upload: the base stamps {} chunks, fullest bucket {}; batch {batch} takes them",
        load.chunks(),
        load.fullest()
    );
    Ok(())
}
