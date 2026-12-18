//! A huge contract's storage-base objects (docs/state1-storage.md), streamed from the
//! storage database instead of built from all its slots in memory: mainnet's largest, XEN,
//! has about 175 M slots, which [`super::storage_base::large_objects`] holds with their keys,
//! its `16^D` depth-`D` references and every record, some 50 GB. Here the slots are read
//! twice, in key order: once for the cut (the entry bytes and the branch check of
//! [`super::storage_base::bits_of`]), once for the records, one bucket at a time
//! ([`super::storage_base::bucket_objects`], as `large_objects` does). The depth-`D`
//! references go to a spill file in [`std::env::temp_dir`] (`TMPDIR`, which must be on
//! disk, not a tmpfs; at `D` = 7 about 9 GB) and are read back for the path records; memory
//! holds one bucket's slots and the `16^(D − 1)` references above them (at `D` = 7 about
//! 0.5 GB). The objects are the in-memory ones, in the same order, which the tests check.

use super::storage::{Contract, Store};
use super::storage_base::{
    MAX_BITS, Object, SMALL_BYTES, Slot, bits_for, bucket_objects, entry_len, large_objects, prefix,
};
use alloy::primitives::{B256, keccak256};
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::state1::account::EMPTY_ROOT;
use ethswarm_verify::state1::rlp;
use ethswarm_verify::state1::trie::{NodeRef, branch_rlp, streamed_root};
use std::io::{BufReader, BufWriter, Read, Seek, Write};

/// The depths a cut can reach: `MAX_BITS` / 4, and one for the check below it.
const DEPTHS: usize = MAX_BITS as usize / 4 + 1;

fn nibble(k: &B256, i: usize) -> u8 {
    let byte = k[i / 2];
    if i.is_multiple_of(2) {
        byte >> 4
    } else {
        byte & 15
    }
}

/// [`super::storage_base::first_non_branch`] over keys that come one at a time, in order:
/// at each depth `k`, every group of keys sharing `k` nibbles must have first and last key
/// differ at nibble `k`.
#[derive(Default)]
struct BranchCheck {
    prev: Option<B256>,
    /// Nibble `k` of the first key of the current group at depth `k`.
    first: [u8; DEPTHS],
    fails: [bool; DEPTHS],
}

impl BranchCheck {
    fn push(&mut self, key: B256) {
        let Some(prev) = self.prev else {
            for k in 0..DEPTHS {
                self.first[k] = nibble(&key, k);
            }
            self.prev = Some(key);
            return;
        };
        // The nibbles `prev` and `key` share: groups at depths up to it go on.
        let common = (0..DEPTHS)
            .find(|&i| nibble(&prev, i) != nibble(&key, i))
            .unwrap_or(DEPTHS);
        for k in common + 1..DEPTHS {
            self.close(k, &prev);
            self.first[k] = nibble(&key, k);
        }
        self.prev = Some(key);
    }

    fn close(&mut self, k: usize, last: &B256) {
        if self.first[k] == nibble(last, k) {
            self.fails[k] = true;
        }
    }

    /// The first depth below `depth` with a non-branch node.
    fn first_non_branch(mut self, depth: usize) -> Option<usize> {
        if let Some(last) = self.prev {
            for k in 0..DEPTHS {
                self.close(k, &last);
            }
        }
        (0..depth).find(|&k| self.fails[k])
    }
}

/// A contract's slots, all in memory: for one found small, or cut at 0 bits.
pub fn load(store: &Store, c: &Contract) -> Result<Vec<Slot>> {
    let mut slots = vec![];
    store.for_each_slot(c, |k, v| {
        slots.push((k, v.to_vec()));
        Ok(())
    })?;
    Ok(slots)
}

/// The contract's bucket bits as [`super::storage_base::bits_of`] gives them, in one pass
/// over its slots; `None` for a contract that is small
/// ([`super::storage_base::entry`]).
pub fn bits(store: &Store, c: &Contract) -> Result<Option<u32>> {
    let (mut bytes, mut check) = (0u64, BranchCheck::default());
    store.for_each_slot(c, |k, v| {
        bytes += entry_len(v);
        check.push(k);
        Ok(())
    })?;
    if bytes <= SMALL_BYTES {
        return Ok(None);
    }
    let bits = bits_for(bytes);
    Ok(Some(
        match check.first_non_branch(bits.div_ceil(4) as usize) {
            Some(k) => bits.min(4 * k as u32),
            None => bits,
        },
    ))
}

/// The contract's storage root from its slots, streamed: for a contract without cached
/// subtrees.
pub fn root(store: &Store, c: &Contract) -> Result<B256> {
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(B256, Vec<u8>)>>(1 << 12);
        let reader = s.spawn(move || {
            store.for_each_slot(c, |k, v| {
                tx.send(Ok((k, rlp::bytes(v))))
                    .map_err(|_| anyhow::anyhow!("the root stopped reading"))
            })
        });
        let root = streamed_root(rx);
        let read = reader
            .join()
            .map_err(|_| anyhow::anyhow!("slot reader panicked"))?;
        // A failed root is the cause (it stops the reader); a read that failed under a
        // root that did not ended the stream early, so the root is wrong: the read's error.
        let root = root?;
        read?;
        Ok(root)
    })
}

/// The references at depth `D` written to the spill file: a tag, then a hash or a node.
fn write_ref(w: &mut impl Write, r: &NodeRef) -> Result<()> {
    match r {
        NodeRef::Empty => w.write_all(&[0])?,
        NodeRef::Hash(h) => {
            w.write_all(&[1])?;
            w.write_all(h.as_slice())?;
        }
        NodeRef::Inline(n) => {
            w.write_all(&[2, u8::try_from(n.len())?])?;
            w.write_all(n)?;
        }
    }
    Ok(())
}

fn read_ref(r: &mut impl Read) -> Result<NodeRef> {
    let mut tag = [0u8; 1];
    r.read_exact(&mut tag)?;
    Ok(match tag[0] {
        0 => NodeRef::Empty,
        1 => {
            let mut h = [0u8; 32];
            r.read_exact(&mut h)?;
            NodeRef::Hash(B256::from(h))
        }
        2 => {
            let mut len = [0u8; 1];
            r.read_exact(&mut len)?;
            let mut n = vec![0u8; len[0] as usize];
            r.read_exact(&mut n)?;
            NodeRef::Inline(n)
        }
        t => bail!("spill: tag {t}"),
    })
}

fn branch_ref(group: &[NodeRef; 16]) -> NodeRef {
    if group.iter().all(|r| *r == NodeRef::Empty) {
        NodeRef::Empty
    } else {
        NodeRef::of(&branch_rlp(group))
    }
}

fn root_of(r: &NodeRef) -> B256 {
    match r {
        NodeRef::Empty => EMPTY_ROOT,
        NodeRef::Hash(h) => *h,
        NodeRef::Inline(n) => keccak256(n),
    }
}

/// The spill files' name: this, the process id, `-`, the account key.
const SPILL: &str = "ethswarm-storage-huge-";

/// Removes the spill files of runs that are gone (killed: a spill is removed when dropped),
/// up to about 9 GB each. Where `/proc` tells which processes run (Linux), else none.
fn remove_leftovers(dir: &std::path::Path) {
    if !std::path::Path::new("/proc/self").exists() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix(SPILL))
            .and_then(|n| n.split_once('-'))
            .and_then(|(pid, _)| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A spill file, removed when dropped.
struct Spill {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl Spill {
    fn new(account: &B256) -> Result<Self> {
        let dir = std::env::temp_dir();
        remove_leftovers(&dir);
        let path = dir.join(format!("{SPILL}{}-{account}", std::process::id()));
        // A leftover under this name (a killed run whose pid this one has again) goes, and
        // the file is created anew, never an existing one opened: not one planted here.
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        Ok(Self { path, file })
    }
}

impl Drop for Spill {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// [`large_objects`] of contract `c` (account key `account`) cut at `bits`, from its slots
/// streamed: the same objects in the same order. Returns the storage root they rebuild.
pub fn objects(
    store: &Store,
    account: B256,
    c: &Contract,
    bits: u32,
    emit: &mut dyn FnMut(Object) -> Result<()>,
) -> Result<B256> {
    let depth = bits.div_ceil(4) as usize;
    if depth == 0 {
        // One bucket: no path records, nothing to stream.
        return large_objects(account, &load(store, c)?, bits, emit);
    }
    let spill = Spill::new(&account)?;
    let mut out = BufWriter::with_capacity(1 << 22, &spill.file);
    // The references at depth `D − 1`, in prefix order; the current group of 16 below.
    let mut above: Vec<NodeRef> = Vec::with_capacity(1 << (4 * (depth - 1)));
    let mut group: Vec<NodeRef> = Vec::with_capacity(16);
    let (mut next, mut mine): (u64, Vec<Slot>) = (0, vec![]);
    let mut bucket = |b: u64, mine: &[Slot], emit: &mut dyn FnMut(Object) -> Result<()>| {
        for r in bucket_objects(account, mine, bits, b, emit)? {
            write_ref(&mut out, &r)?;
            group.push(r);
            if group.len() == 16 {
                let g: [NodeRef; 16] = std::mem::take(&mut group)
                    .try_into()
                    .expect("16 references");
                above.push(branch_ref(&g));
            }
        }
        anyhow::Ok(())
    };
    store.for_each_slot(c, |k, v| {
        let p = prefix(&k, bits);
        while next < p {
            bucket(next, &mine, emit)?;
            mine.clear();
            next += 1;
        }
        mine.push((k, v.to_vec()));
        Ok(())
    })?;
    while next < 1 << bits {
        bucket(next, &mine, emit)?;
        mine.clear();
        next += 1;
    }
    drop(bucket);
    ensure!(
        group.is_empty() && above.len() == 1 << (4 * (depth - 1)),
        "storage: {account}: {} references above depth {depth}, {} left over",
        above.len(),
        group.len()
    );
    out.flush()?;
    drop(out);
    // The branch nodes above depth `D − 1`, as `large_objects` builds them: groups[k][p] are
    // the children of the node at the k-nibble prefix p; the deepest groups are spilled.
    let mut groups: Vec<Vec<[NodeRef; 16]>> = vec![vec![]; depth - 1];
    let mut below = above;
    for k in (0..depth - 1).rev() {
        let level: Vec<[NodeRef; 16]> = below
            .chunks(16)
            .map(|c| std::array::from_fn(|j| c[j].clone()))
            .collect();
        below = level.iter().map(branch_ref).collect();
        groups[k] = level;
    }
    let root = root_of(&below[0]);
    let mut file = &spill.file;
    file.rewind()?;
    let mut spilled = BufReader::with_capacity(1 << 22, file);
    for q in 0..1u64 << (4 * (depth - 1)) {
        let mut path: Vec<[NodeRef; 16]> = (0..depth - 1)
            .map(|k| groups[k][(q >> (4 * (depth - 1 - k))) as usize].clone())
            .collect();
        let mut deepest: [NodeRef; 16] = Default::default();
        for r in &mut deepest {
            *r = read_ref(&mut spilled)?;
        }
        path.push(deepest);
        emit(Object::Path {
            account,
            bits: bits as u8,
            prefix: q,
            groups: path,
        })?;
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state1::storage::{Changes, ContractChange};
    use crate::state1::storage_base::{base_objects, base_objects_upto, first_non_branch};

    /// `n` slots of contract `c`; `mask` keeps the key's first byte's bits it sets and
    /// clears the rest (shared nibbles, for the branch check), `fill` its other bits.
    fn keys(c: u32, n: u32, mask: u8, fill: u8) -> Vec<B256> {
        let mut ks: Vec<B256> = (0..n)
            .map(|i| {
                let mut k = keccak256([c.to_be_bytes(), i.to_be_bytes()].concat());
                k[0] = (k[0] & mask) | fill;
                k
            })
            .collect();
        ks.sort();
        ks.dedup();
        ks
    }

    #[test]
    fn the_streamed_branch_check_is_first_non_branch() {
        let cases = [
            keys(1, 1, 0xff, 0),
            keys(2, 2, 0xff, 0),
            keys(3, 5000, 0xff, 0),
            keys(4, 5000, 0x0f, 0xa0),
            keys(5, 5000, 0xf0, 0x03),
            keys(6, 300, 0x00, 0x77),
            keys(7, 40, 0xff, 0),
        ];
        for ks in cases {
            for depth in 0..DEPTHS {
                let mut c = BranchCheck::default();
                for k in &ks {
                    c.push(*k);
                }
                assert_eq!(
                    c.first_non_branch(depth),
                    first_non_branch(&ks, depth),
                    "{} keys, depth {depth}",
                    ks.len()
                );
            }
        }
    }

    /// Contracts of every form: small, large without cached subtrees, large with them at
    /// several cuts, cut lower by the branch check at nibble 0 and at nibble 1.
    fn store(dir: &std::path::Path) -> Store {
        let store = Store::open(&dir.join("db.redb"), 64 << 20).unwrap();
        let mut changes = Changes::new();
        let forms: [(u32, u8, u8); 8] = [
            (3, 0xff, 0),
            (300, 0xff, 0),
            (5000, 0xff, 0),
            (20000, 0xff, 0),
            (3000, 0x0f, 0xa0),
            (6000, 0xf0, 0x03),
            (40, 0xff, 0),
            (9000, 0xff, 0),
        ];
        for (c, (n, mask, fill)) in forms.into_iter().enumerate() {
            let c = c as u32;
            let slots = keys(c, n, mask, fill)
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k, Some(vec![1, (i % 250) as u8 + 1, c as u8])))
                .collect();
            // Account keys in the first 2^16 account buckets; two share a bucket.
            let mut a = keccak256(c.to_be_bytes());
            a[0] = 0;
            if c == 7 {
                a[1] = 0x42;
                a[2] = 0;
            }
            if c == 6 {
                a[1] = 0x42;
                a[2] = 0x01;
            }
            changes.insert(a, ContractChange { wipe: false, slots });
        }
        let layer = store.view(&[]).apply(&changes).unwrap();
        store.commit_block(&layer, 3, B256::repeat_byte(3)).unwrap();
        store
    }

    #[test]
    fn streamed_contracts_emit_the_in_memory_objects() {
        let dir = std::env::temp_dir().join(format!("storage-huge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = store(&dir);
        const TO: u32 = 1 << 16;
        let run = |huge: Option<u64>| {
            let mut all = vec![];
            let next = match huge {
                None => base_objects(&store, 0, TO, || true, &mut |o| {
                    all.push(o);
                    Ok(())
                }),
                Some(h) => base_objects_upto(&store, 0, TO, h, || true, &mut |o| {
                    all.push(o);
                    Ok(())
                }),
            }
            .unwrap();
            assert_eq!(next, TO);
            all
        };
        let memory = run(None);
        let paths = memory
            .iter()
            .filter(|o| matches!(o, Object::Path { .. }))
            .count();
        assert!(paths > 256, "a cut of three levels: {paths} path records");
        // Every contract streamed, and only the largest.
        assert_eq!(run(Some(0)), memory);
        assert_eq!(run(Some(5000)), memory);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_streamed_root_and_slots_are_the_contracts() {
        // The streamed root of a contract without cached subtrees is its slots'.
        let dir = std::env::temp_dir().join(format!("storage-huge-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = store(&dir);
        let mut checked = 0;
        store
            .for_each_contract_slots(&B256::ZERO, |_, c, slots| {
                let want = streamed_root(slots.iter().map(|(k, v)| Ok((*k, rlp::bytes(v)))))?;
                assert_eq!(root(&store, &c)?, want);
                assert_eq!(load(&store, &c)?, slots);
                checked += 1;
                Ok(true)
            })
            .unwrap();
        assert_eq!(checked, 8);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
