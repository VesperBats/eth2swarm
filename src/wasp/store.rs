//! Wasp's chunk store: plain files, sharded by postage bucket.
//!
//! A chunk lives in the shard of its bucket (the first 16 bits of its address, as
//! `swarm::postage::bucket`), so the store has 65,536 shards; at 200 million chunks each holds
//! about 3,000. A shard is two append-only files under `chunks/<ab>/<abcd>`:
//!
//! * `.dat`: records `len (u32 LE) ‖ address(32) ‖ chunk`, the chunk as `GET /chunks` returns
//!   it. A record names its address, so an entry never returns another chunk's data.
//! * `.idx`: entries of [`ENTRY`] bytes, `address(32) ‖ offset in .dat (u64 LE) ‖ batch slot
//!   (u16 LE)`. An entry says that the batch in that slot stamped the chunk, and where its
//!   data is.
//!
//! A lookup reads the shard's index and takes the last entry for the address: a chunk written
//! again with other data (a SOC replaced under the same address) is appended, and the newest
//! wins; a content-addressed chunk keeps its record ([`Store::put_content`]). Nothing is ever
//! rewritten in place, and no index is held in memory, so the store scales with the disk, not
//! the RAM.
//!
//! Crash safety: the data is appended before its index entry, so an entry never points to data
//! that was not written first (with `sync`, not even after a power loss). A torn index entry at
//! the end of a file is ignored by readers and cut off by the next write to that shard; a torn
//! data record without an entry is dead space.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use alloy::primitives::B256;

use crate::swarm::postage::bucket;

/// Bytes per index entry.
pub const ENTRY: usize = 32 + 8 + 2;
/// Bytes before a record's chunk: its length (u32 LE) and its address.
const RECORD_HEAD: usize = 4 + 32;
/// Shards: one per postage bucket.
pub const SHARDS: usize = 1 << 16;
/// The largest chunk stored: a SOC (`id(32) ‖ sig(65) ‖ span(8) ‖ payload(4096)`).
pub const MAX_CHUNK: usize = 32 + 65 + 8 + 4096;

/// What [`Store::put`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Put {
    /// One more chunk in the batch's bucket: the batch had not stamped this chunk before, and
    /// its bucket had room (a full mutable bucket takes the chunk uncounted).
    pub stamped: bool,
    /// The chunk's data was written (new, or different from what the address held).
    pub written: bool,
}

pub struct Store {
    root: PathBuf,
    /// One lock per shard, held by writers only.
    locks: Vec<Mutex<()>>,
    sync: bool,
}

struct Entry {
    address: B256,
    offset: u64,
    slot: u16,
}

fn entries(index: &[u8]) -> impl Iterator<Item = Entry> + '_ {
    // A torn entry at the end is not whole, and `as_chunks` leaves it out.
    index.as_chunks::<ENTRY>().0.iter().map(|e| Entry {
        address: B256::from_slice(&e[..32]),
        offset: u64::from_le_bytes(e[32..40].try_into().unwrap()),
        slot: u16::from_le_bytes(e[40..42].try_into().unwrap()),
    })
}

fn read_or_empty(path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        r => r,
    }
}

impl Store {
    /// The store under `root` (created if missing). With `sync`, every write is flushed to
    /// disk before it is acknowledged.
    pub fn open(root: &Path, sync: bool) -> io::Result<Self> {
        fs::create_dir_all(root.join("chunks"))?;
        if sync {
            // The 256 shard directories, made and flushed once with the path down to them.
            for d in 0..256 {
                fs::create_dir_all(root.join("chunks").join(format!("{d:02x}")))?;
            }
            File::open(root.join("chunks"))?.sync_all()?;
            File::open(root)?.sync_all()?;
            if let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) {
                File::open(parent)?.sync_all()?;
            }
        }
        Ok(Self {
            root: root.to_path_buf(),
            locks: (0..SHARDS).map(|_| Mutex::new(())).collect(),
            sync,
        })
    }

    fn shard_path(&self, shard: usize, ext: &str) -> PathBuf {
        self.root
            .join("chunks")
            .join(format!("{:02x}", shard >> 8))
            .join(format!("{shard:04x}.{ext}"))
    }

    /// Reads the record at `offset` of a shard's data file, if it is the record of `address`
    /// (an entry left pointing past the data by a crash may later find another chunk's record,
    /// or the middle of one, at its offset).
    fn read_record(&self, data: &File, offset: u64, address: &B256) -> io::Result<Option<Vec<u8>>> {
        let size = data.metadata()?.len();
        let mut head = [0u8; RECORD_HEAD];
        if offset.saturating_add(RECORD_HEAD as u64) > size {
            return Ok(None);
        }
        data.read_exact_at(&mut head, offset)?;
        let len = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        if head[4..] != address[..] || len > MAX_CHUNK || offset + (RECORD_HEAD + len) as u64 > size
        {
            return Ok(None);
        }
        let mut chunk = vec![0u8; len];
        data.read_exact_at(&mut chunk, offset + RECORD_HEAD as u64)?;
        Ok(Some(chunk))
    }

    /// The chunk at `address`: the record its newest index entry points to (for a SOC the last
    /// upload, for a content-addressed chunk the one it keeps).
    pub fn get(&self, address: &B256) -> io::Result<Option<Vec<u8>>> {
        let shard = bucket(address);
        let index = read_or_empty(&self.shard_path(shard, "idx"))?;
        let Some(last) = entries(&index).filter(|e| e.address == *address).last() else {
            return Ok(None);
        };
        let data = match File::open(self.shard_path(shard, "dat")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            r => r?,
        };
        self.read_record(&data, last.offset, address)
    }

    /// Stores `chunk` at `address`, stamped by the batch in `slot`. When that batch has not
    /// stamped the address before, `stamp` is called first: it counts the chunk in the batch's
    /// bucket (`true`), takes it uncounted (`false`), or refuses it, and then nothing is
    /// written. If the record or the entry cannot be written after a counted stamp, `unstamp`
    /// takes the count back; once the entry is written, a failed flush (`sync`) is reported but
    /// keeps the stamp, and the client's retry finds the chunk stored.
    /// Uploading the same chunk again with the same batch writes nothing.
    pub fn put<E: From<io::Error>>(
        &self,
        address: &B256,
        slot: u16,
        chunk: &[u8],
        stamp: impl FnOnce() -> Result<bool, E>,
        unstamp: impl FnOnce(),
    ) -> Result<Put, E> {
        self.put_as(|_, _| true, address, slot, chunk, stamp, unstamp)
    }

    /// [`Store::put`] for a content-addressed chunk: other bytes with the address of a stored
    /// record (the payload with zeros added or cut off) are the same chunk to the BMT, so they
    /// replace the stored record only where `replaces(stored, new)` says so; otherwise only
    /// the stamp is added.
    pub fn put_content<E: From<io::Error>>(
        &self,
        address: &B256,
        slot: u16,
        chunk: &[u8],
        replaces: impl FnOnce(&[u8], &[u8]) -> bool,
        stamp: impl FnOnce() -> Result<bool, E>,
        unstamp: impl FnOnce(),
    ) -> Result<Put, E> {
        self.put_as(replaces, address, slot, chunk, stamp, unstamp)
    }

    fn put_as<E: From<io::Error>>(
        &self,
        replaces: impl FnOnce(&[u8], &[u8]) -> bool,
        address: &B256,
        slot: u16,
        chunk: &[u8],
        stamp: impl FnOnce() -> Result<bool, E>,
        unstamp: impl FnOnce(),
    ) -> Result<Put, E> {
        assert!(chunk.len() <= MAX_CHUNK, "chunk of {} bytes", chunk.len());
        let shard = bucket(address);
        let _guard = self.locks[shard].lock().unwrap_or_else(|p| p.into_inner());
        let idx_path = self.shard_path(shard, "idx");
        let index = read_or_empty(&idx_path)?;
        let mut last = None;
        let mut stamped_before = false;
        for e in entries(&index).filter(|e| e.address == *address) {
            stamped_before |= e.slot == slot;
            last = Some(e.offset);
        }
        let dat_path = self.shard_path(shard, "dat");
        fs::create_dir_all(idx_path.parent().unwrap())?;
        let mut data = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&dat_path)?;
        // The record the new entry points to: the stored one if it holds these bytes, or if
        // these may not replace it.
        let same = match last {
            Some(offset) => {
                let stored = self.read_record(&data, offset, address)?;
                stored
                    .is_some_and(|stored| stored == chunk || !replaces(&stored, chunk))
                    .then_some(offset)
            }
            None => None,
        };
        if same.is_some() && stamped_before {
            return Ok(Put {
                stamped: false,
                written: false,
            });
        }
        let counted = !stamped_before && stamp()?;
        let idx = match self.append(&mut data, &idx_path, &index, address, slot, chunk, same) {
            Ok(idx) => idx,
            // No whole entry was written: the stamp is not recorded anywhere.
            Err(e) => {
                if counted {
                    unstamp();
                }
                return Err(e.into());
            }
        };
        // The entry is in the file: a failed flush no longer takes the stamp back.
        if self.sync {
            idx.sync_data()?;
        }
        Ok(Put {
            stamped: counted,
            written: same.is_none(),
        })
    }

    /// Appends the chunk's record (unless `same` names one with its data) and its index entry,
    /// returning the index file, not flushed yet.
    #[allow(clippy::too_many_arguments)]
    fn append(
        &self,
        data: &mut File,
        idx_path: &Path,
        index: &[u8],
        address: &B256,
        slot: u16,
        chunk: &[u8],
        same: Option<u64>,
    ) -> io::Result<File> {
        let offset = match same {
            // Only the stamp is new: the entry points to the data already there.
            Some(offset) => offset,
            None => {
                let offset = data.seek(SeekFrom::End(0))?;
                let mut record = Vec::with_capacity(RECORD_HEAD + chunk.len());
                record.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
                record.extend_from_slice(address.as_slice());
                record.extend_from_slice(chunk);
                data.write_all(&record)?;
                if self.sync {
                    data.sync_data()?;
                }
                offset
            }
        };
        let mut idx = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(idx_path)?;
        // A torn entry left by a crash is cut off, so that entries stay aligned.
        let whole = (index.len() - index.len() % ENTRY) as u64;
        if whole != index.len() as u64 {
            idx.set_len(whole)?;
        }
        // With `sync`, a shard's first entry waits until the shard's files are in their
        // directory (tried again at each put while the index is empty).
        if self.sync && whole == 0 {
            File::open(idx_path.parent().unwrap())?.sync_all()?;
        }
        let mut entry = [0u8; ENTRY];
        entry[..32].copy_from_slice(address.as_slice());
        entry[32..40].copy_from_slice(&offset.to_le_bytes());
        entry[40..].copy_from_slice(&slot.to_le_bytes());
        idx.seek(SeekFrom::Start(whole))?;
        idx.write_all(&entry)?;
        Ok(idx)
    }

    /// The chunks each batch slot has stamped, per bucket, counted from the indexes (after an
    /// unclean shutdown). `threads` shards are read at a time.
    pub fn count_stamps(&self, threads: usize) -> io::Result<HashMap<u16, Vec<u32>>> {
        let threads = threads.max(1);
        let parts: Vec<io::Result<HashMap<u16, Vec<u32>>>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    s.spawn(move || {
                        let mut counts: HashMap<u16, Vec<u32>> = HashMap::new();
                        for shard in (t..SHARDS).step_by(threads) {
                            let path = self.shard_path(shard, "idx");
                            let mut index = Vec::new();
                            match File::open(&path) {
                                Ok(mut f) => f.read_to_end(&mut index)?,
                                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                                Err(e) => return Err(e),
                            };
                            let pairs: HashSet<(B256, u16)> =
                                entries(&index).map(|e| (e.address, e.slot)).collect();
                            for (_, slot) in pairs {
                                counts.entry(slot).or_insert_with(|| vec![0; SHARDS])[shard] += 1;
                            }
                        }
                        Ok(counts)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut total: HashMap<u16, Vec<u32>> = HashMap::new();
        for part in parts {
            for (slot, counts) in part? {
                let t = total.entry(slot).or_insert_with(|| vec![0; SHARDS]);
                for (a, b) in t.iter_mut().zip(counts) {
                    *a += b;
                }
            }
        }
        Ok(total)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn ok() -> Result<bool, io::Error> {
        Ok(true)
    }

    fn none() {}

    #[test]
    fn put_get_and_stamp_once_per_batch() {
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        let a = B256::repeat_byte(0xab);
        assert_eq!(store.get(&a).unwrap(), None);
        let p = store.put(&a, 0, b"one", ok, none).unwrap();
        assert!(p.stamped && p.written);
        assert_eq!(store.get(&a).unwrap().as_deref(), Some(&b"one"[..]));
        // Again with the same batch: nothing happens, and `stamp` is not called.
        let p = store
            .put(
                &a,
                0,
                b"one",
                || -> Result<bool, io::Error> { panic!("stamped twice") },
                none,
            )
            .unwrap();
        assert!(!p.stamped && !p.written);
        // Another batch stamps it too, without writing the data again.
        let p = store.put(&a, 1, b"one", ok, none).unwrap();
        assert!(p.stamped && !p.written);
        // New data under the same address: the newest wins (a SOC replaced).
        let p = store.put(&a, 1, b"two", ok, none).unwrap();
        assert!(!p.stamped && p.written);
        assert_eq!(store.get(&a).unwrap().as_deref(), Some(&b"two"[..]));
        let counts = store.count_stamps(3).unwrap();
        let bucket = bucket(&a);
        assert_eq!((counts[&0][bucket], counts[&1][bucket]), (1, 1));
        assert_eq!(counts[&0].iter().sum::<u32>(), 1);
    }

    #[test]
    fn content_chunk_keeps_its_first_record() {
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        let a = B256::repeat_byte(7);
        let ok = || Ok::<_, io::Error>(true);
        let none = || {};
        // Only "ok" replaces, and only "bad".
        let rule = |stored: &[u8], new: &[u8]| stored == b"bad" && new == b"ok";
        store.put_content(&a, 0, b"leaf", rule, ok, none).unwrap();
        // Other bytes for the address: stamped with another batch, not stored.
        let p = store.put_content(&a, 1, b"leaf\0", rule, ok, none).unwrap();
        assert!(p.stamped && !p.written);
        assert_eq!(store.get(&a).unwrap().unwrap(), b"leaf");
        assert_eq!(store.count_stamps(1).unwrap().len(), 2);
        let b = B256::repeat_byte(8);
        store.put_content(&b, 0, b"bad", rule, ok, none).unwrap();
        // Another record that may not replace it changes nothing; the one that may, does.
        let p = store.put_content(&b, 0, b"worse", rule, ok, none).unwrap();
        assert!(!p.written);
        let p = store.put_content(&b, 0, b"ok", rule, ok, none).unwrap();
        assert!(p.written);
        assert_eq!(store.get(&b).unwrap().unwrap(), b"ok");
    }

    #[test]
    fn a_refused_stamp_writes_nothing() {
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        let a = B256::repeat_byte(1);
        let e = store
            .put(&a, 0, b"x", || Err(io::Error::other("full")), none)
            .unwrap_err();
        assert_eq!(e.to_string(), "full");
        assert_eq!(store.get(&a).unwrap(), None);
    }

    #[test]
    fn a_torn_index_entry_is_ignored_then_cut_off() {
        let dir = tempdir();
        let store = Store::open(&dir, true).unwrap();
        let a = B256::repeat_byte(2);
        store.put(&a, 0, b"first", ok, none).unwrap();
        let idx = store.shard_path(bucket(&a), "idx");
        let mut f = OpenOptions::new().append(true).open(&idx).unwrap();
        f.write_all(&[7u8; 10]).unwrap();
        assert_eq!(store.get(&a).unwrap().as_deref(), Some(&b"first"[..]));
        let b = {
            let mut b = a;
            b.0[31] = 9;
            b
        };
        store.put(&b, 0, b"second", ok, none).unwrap();
        assert_eq!(fs::metadata(&idx).unwrap().len(), 2 * ENTRY as u64);
        assert_eq!(store.get(&b).unwrap().as_deref(), Some(&b"second"[..]));
        assert_eq!(store.get(&a).unwrap().as_deref(), Some(&b"first"[..]));
    }

    #[test]
    fn an_entry_past_the_data_is_missing_not_garbage() {
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        let a = B256::repeat_byte(3);
        store.put(&a, 0, b"data", ok, none).unwrap();
        let dat = store.shard_path(bucket(&a), "dat");
        OpenOptions::new()
            .write(true)
            .open(&dat)
            .unwrap()
            .set_len(0)
            .unwrap();
        assert_eq!(store.get(&a).unwrap(), None);
        // Another chunk's record is written exactly where the lost one was: still not `a`'s.
        let mut b = a;
        b.0[31] = 9;
        store.put(&b, 0, b"data", ok, none).unwrap();
        assert_eq!(store.get(&a).unwrap(), None);
        assert_eq!(store.get(&b).unwrap().as_deref(), Some(&b"data"[..]));
    }

    /// A fresh directory in the temp directory, removed when dropped.
    pub(crate) struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn tempdir() -> TempDir {
        let dir = std::env::temp_dir().join(format!(
            "wasp-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// Throughput of the store: `WASP_BENCH_CHUNKS` 4 KiB chunks (4.1 GB in the temp directory
    /// at a million) written, then read back. Without the variable it does nothing, so that
    /// `cargo test --release -- --ignored` stays harmless:
    /// `WASP_BENCH_CHUNKS=1000000 cargo test --release wasp_store_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn wasp_store_bench() {
        let Ok(n) = std::env::var("WASP_BENCH_CHUNKS") else {
            println!("WASP_BENCH_CHUNKS is not set: nothing to measure");
            return;
        };
        let n: u64 = n
            .parse()
            .expect("WASP_BENCH_CHUNKS: a whole number of chunks");
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        let addr = |i: u64| alloy::primitives::keccak256(i.to_le_bytes());
        let chunk = vec![7u8; 4104];
        let t = std::time::Instant::now();
        for i in 0..n {
            store.put(&addr(i), 0, &chunk, ok, none).unwrap();
        }
        let w = t.elapsed();
        let t = std::time::Instant::now();
        for i in (0..n).step_by(7) {
            assert!(store.get(&addr(i)).unwrap().is_some());
        }
        let r = t.elapsed();
        println!(
            "{n} chunks: {:.0} writes/s, {:.0} reads/s",
            n as f64 / w.as_secs_f64(),
            (n / 7) as f64 / r.as_secs_f64()
        );
    }
}
