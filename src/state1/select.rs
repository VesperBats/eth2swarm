//! A part of a staged mainnet-cut base, for a node that cannot hold the whole of it
//! (bee-factory's demo, docs/state1.md, *A part of the base*): the records of the keys whose
//! first nibble is `nibble`, one sixteenth of the key space, and the crown, head and origin
//! unchanged.
//!
//! `state1-select` copies those records from a done build into a new staging directory that
//! `state1-upload` takes like any other. Kept are the bucket records of the 2^19 buckets
//! under the nibble with the node records of each split one (staged just before it), and
//! the 2^16 path records under it. Every record is the whole base's, byte for byte: an
//! account in the part is proved against the state root exactly as in the whole, and one
//! outside it finds no path record.
//!
//! Not a long job: it reads the staged base once (tens of GB, minutes), writes the part
//! under temporary names, syncs it and renames it into place, `build.json` last. A stopped
//! run leaves no `build.json` in the part and is run again whole.

use super::base::{BuildState, load_done, staged_at};
use super::upload::lock;
use crate::addr::io::write_atomic;
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::format::HEADER_LEN;
use ethswarm_verify::state1::records::{
    Body, Bucket, Cut, KIND_BUCKET, KIND_NODE, KIND_PATH, PathRec,
};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// What a part holds, saved in `select.json` beside its staged files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selected {
    /// The keys' first nibble, 0 to 15.
    pub nibble: u8,
    /// The staging directory it was taken from.
    pub from: String,
    pub buckets: u64,
    pub nodes: u64,
    pub paths: u64,
}

fn kind(payload: &[u8]) -> Result<u8> {
    ensure!(
        payload.len() > HEADER_LEN,
        "a staged record of {} bytes",
        payload.len()
    );
    Ok(payload[4])
}

fn put(w: &mut impl Write, id: &[u8], payload: &[u8]) -> Result<u64> {
    w.write_all(id)?;
    w.write_all(&u16::try_from(payload.len())?.to_be_bytes())?;
    w.write_all(payload)?;
    Ok(34 + payload.len() as u64)
}

/// Copies the part of the done build in `from` whose keys start with `nibble` into `out`.
pub fn select(from: &Path, out: &Path, nibble: u8) -> Result<(BuildState, Selected)> {
    ensure!(nibble < 16, "the nibble is 0 to 15, not {nibble}");
    // The base read stays as it is while it is read (a build of it, restaging head and
    // origin, waits), and one select or upload works on the part at a time.
    ensure!(
        std::fs::canonicalize(from).ok() != std::fs::canonicalize(out).ok() || !out.exists(),
        "a part goes into another directory than its base"
    );
    ensure!(
        from.join("build.json").exists(),
        "{} holds no state1 build",
        from.display()
    );
    let _from = lock_shared(from)?;
    let whole = load_done(from)?;
    ensure!(
        whole.spec.mainnet_cut,
        "{} holds a flat cut: only a mainnet cut has parts",
        from.display()
    );
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    let _out = lock(
        out,
        "build.lock",
        "a state1-build, another state1-select, a state1-upload or a state1-upload-storage",
    )?;
    if out.join("build.json").exists() {
        let sj = out.join("select.json");
        let was: Selected = serde_json::from_slice(&std::fs::read(&sj).with_context(|| {
            format!("reading {}: {} is not a part", sj.display(), out.display())
        })?)
        .with_context(|| format!("reading {}", sj.display()))?;
        ensure!(
            was.nibble == nibble,
            "{} holds the part of nibble {:x}, not {nibble:x}",
            out.display(),
            was.nibble
        );
        let state = load_done(out)?;
        ensure!(
            state.spec == whole.spec,
            "{} holds a part of another base",
            out.display()
        );
        return Ok((state, was));
    }
    ensure!(
        !out.join("upload.json").exists(),
        "{} holds an upload but no part: a part is selected into a new directory",
        out.display()
    );
    let n = nibble as u32;
    let tmp = |name: &str| out.join(format!("{name}.tmp"));
    let create = |name: &str| -> Result<BufWriter<File>> {
        Ok(BufWriter::with_capacity(
            1 << 22,
            File::create(tmp(name)).with_context(|| format!("creating {}", tmp(name).display()))?,
        ))
    };

    // Buckets: a split bucket's node records come just before its bucket record, so they
    // wait until the bucket says whether the group is kept.
    let mut sel = Selected {
        nibble,
        from: from.display().to_string(),
        buckets: 0,
        nodes: 0,
        paths: 0,
    };
    let mut w = create("buckets.bin")?;
    let mut pending: Vec<([u8; 32], Vec<u8>)> = Vec::new();
    let mut offset = 0u64;
    let mut splits = 0u64;
    for r in staged_at(&from.join("buckets.bin"), 0)? {
        let (id, payload, _) = r?;
        match kind(&payload)? {
            KIND_NODE => pending.push((id.0, payload)),
            KIND_BUCKET => {
                let b = Bucket::decode(&payload, Cut::Mainnet)?;
                let split = matches!(b.body, Body::Nodes(_));
                ensure!(
                    split || pending.is_empty(),
                    "node records before the unsplit bucket {}",
                    b.prefix
                );
                if b.prefix >> 19 == n {
                    splits += split as u64;
                    for (nid, np) in pending.drain(..) {
                        offset += put(&mut w, &nid, &np)?;
                        sel.nodes += 1;
                    }
                    offset += put(&mut w, id.as_slice(), &payload)?;
                    sel.buckets += 1;
                } else {
                    pending.clear();
                }
            }
            k => bail!("a record of kind {k} in buckets.bin"),
        }
    }
    ensure!(
        pending.is_empty(),
        "buckets.bin ends with node records and no bucket"
    );
    ensure!(
        sel.buckets == 1 << 19,
        "{} buckets under nibble {nibble:x}, not 2^19",
        sel.buckets
    );
    w.flush()?;
    w.get_ref().sync_all()?;

    let mut w = create("paths.bin")?;
    for r in staged_at(&from.join("paths.bin"), 0)? {
        let (id, payload, _) = r?;
        ensure!(
            kind(&payload)? == KIND_PATH,
            "a record of another kind in paths.bin"
        );
        if PathRec::decode(&payload)?.prefix >> 16 == n {
            put(&mut w, id.as_slice(), &payload)?;
            sel.paths += 1;
        }
    }
    ensure!(
        sel.paths == 1 << 16,
        "{} path records under nibble {nibble:x}, not 2^16",
        sel.paths
    );
    w.flush()?;
    w.get_ref().sync_all()?;

    for f in ["crown.bin", "head.bin", "origin.bin"] {
        std::fs::copy(from.join(f), tmp(f))
            .with_context(|| format!("copying {}", from.join(f).display()))?;
        File::open(tmp(f))?.sync_all()?;
    }
    for f in [
        "buckets.bin",
        "paths.bin",
        "crown.bin",
        "head.bin",
        "origin.bin",
    ] {
        std::fs::rename(tmp(f), out.join(f))?;
    }
    // The dump's fields name the source the whole base was built from; the part counts no
    // accounts of its own.
    let state = BuildState {
        accounts: 0,
        buckets_offset: offset,
        records: sel.buckets + sel.nodes,
        splits,
        ..whole
    };
    write_atomic(&out.join("select.json"), &serde_json::to_vec_pretty(&sel)?)?;
    write_atomic(&out.join("build.json"), &serde_json::to_vec_pretty(&state)?)?;
    let state = load_done(out)?;
    Ok((state, sel))
}

/// A shared lock on the base's `build.lock`: selects read it side by side, and a build or
/// an upload of it (`state1-upload`, `state1-upload-storage`: they lock it exclusively) is
/// refused while one reads, and refuses one.
fn lock_shared(dir: &Path) -> Result<File> {
    let path = dir.join("build.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match f.try_lock_shared() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!(
                "a state1-build, a state1-upload or a state1-upload-storage holds {}",
                path.display()
            )
        }
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}
