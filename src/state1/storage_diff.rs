//! What a block changed of the contracts' storage, for the slices' storage sections
//! (docs/state1-storage.md, *Slices*): per contract its form before and after, and its
//! changed slots with both values. Beside it, the small codes the block gave accounts, for
//! section 8 (*Small codes*).
//!
//! A contract's form (small, or large cut at `b` bits) is kept in the storage database
//! beside its slots ([`super::storage::FormRow`]), and changes by the re-cut rule of
//! *Choosing `b`*, evaluated at every block's end, so that the follower and a backfill over
//! the same blocks agree. Reading every slot of a large contract at every block is not
//! possible, so the rule is evaluated from what a block can change:
//!
//! - The entry bytes are kept, so `bits_for` of them (the *candidate*) costs nothing. While
//!   every node above the cut is a branch, the rule's `b` lies between the smaller of the
//!   candidate and the current `b`, and the candidate.
//! - So with a candidate 4 bits or more below, the contract is cut again at it (or small).
//! - With one 4 bits or more above, the nodes between the two cuts decide. They are read
//!   when the candidate passes the highest one evaluated so far (kept with the form, over a
//!   re-cut for the shape too), not at every block after.
//! - A node above the cut can stop being a branch only on the path of a slot that came or
//!   went: those are checked, and the rule evaluated in full when one did.

use super::sidecar::Check;
use super::storage::{Changes, FormRow, Layer, View};
use super::storage_base::{SMALL_BYTES, bits_for, entry_len};
use alloy::primitives::{B256, U256, keccak256};
use anyhow::{Context, Result, ensure};
use ethswarm_verify::state1::codes::is_packed;
use ethswarm_verify::state1::sslice::{ContractDelta, Form, SlotDelta};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// A contract's storage before and after a range of blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractDiff {
    pub start: Form,
    pub end: Form,
    /// One of the blocks removed the account with the slots it held, and left it none. It may
    /// hold slots again at the end: the slice's writer looks (`storage_slices.rs`), so that
    /// the flag is the same however the blocks are grouped.
    pub gone: bool,
    /// The slots that differ: their values before and after.
    pub slots: BTreeMap<B256, (U256, U256)>,
}

/// A range's changed contracts, by account key.
pub type StorageDiff = BTreeMap<B256, ContractDiff>;

/// The small codes ([`is_packed`]) a range's blocks gave accounts, by hash.
pub type Codes = BTreeMap<B256, Vec<u8>>;

/// What the slices are made of: a block's changed storage and its small codes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    pub storage: StorageDiff,
    pub codes: Codes,
}

fn form(row: Option<&FormRow>) -> Form {
    row.map_or(Form::Small, |r| Form::Large(r.b))
}

fn value(v: &[u8]) -> U256 {
    U256::from_be_slice(v)
}

fn len(v: &U256) -> u64 {
    if v.is_zero() {
        0
    } else {
        33 + v.byte_len() as u64
    }
}

/// What `layer` (the application of `changes` over `before`) changed, and the forms it
/// leaves, which are put into the layer.
pub fn block_diff(before: &View, layer: &mut Layer, changes: &Changes) -> Result<StorageDiff> {
    let mut out = StorageDiff::new();
    let mut forms = BTreeMap::new();
    let after = before.over(layer);
    for (key, ch) in changes {
        let had = before.contract_of(key)?;
        let mut slots: BTreeMap<B256, (U256, U256)> = BTreeMap::new();
        if let Some(c) = had.filter(|_| ch.wipe) {
            for (k, v) in before.range(&c, 0, 0)? {
                slots.insert(k, (value(&v), U256::ZERO));
            }
        }
        for (k, v) in &ch.slots {
            let start = match had {
                Some(c) => before.slot_of(&c, k)?.map_or(U256::ZERO, |v| value(&v)),
                None => U256::ZERO,
            };
            slots.insert(*k, (start, v.as_deref().map_or(U256::ZERO, value)));
        }
        slots.retain(|_, (s, e)| s != e);
        let row = before.form(key)?;
        let next = next_form(row, ch.wipe, key, &slots, &after)?;
        if next != row {
            forms.insert(*key, next);
        }
        let (start, end) = (form(row.as_ref()), form(next.as_ref()));
        if slots.is_empty() && start == end {
            continue;
        }
        out.insert(
            *key,
            ContractDiff {
                start,
                end,
                gone: ch.wipe && after.contract_of(key)?.is_none(),
                slots,
            },
        );
    }
    layer.forms = forms;
    Ok(out)
}

/// The form of the contract after a block that changed `slots` of it (this module's rule);
/// `None`: small.
fn next_form(
    row: Option<FormRow>,
    wipe: bool,
    key: &B256,
    slots: &BTreeMap<B256, (U256, U256)>,
    after: &View,
) -> Result<Option<FormRow>> {
    if slots.is_empty() {
        return Ok(row);
    }
    let Some(c) = after.contract_of(key)? else {
        return Ok(None);
    };
    let row = match row {
        Some(r) if !wipe => r,
        // Small before, or new: few slots, unless this block added many.
        _ => {
            let bytes: u64 = after
                .range(&c, 0, 0)?
                .iter()
                .map(|(_, v)| entry_len(v))
                .sum();
            if bytes <= SMALL_BYTES {
                return Ok(None);
            }
            return after.form_by_rule(&c, bytes).map(Some);
        }
    };
    let (gone, new) = slots
        .values()
        .fold((0, 0), |(a, b), (s, e)| (a + len(s), b + len(e)));
    let bytes = (row.bytes + new)
        .checked_sub(gone)
        .with_context(|| format!("state1 storage: contract {key} loses more than it holds"))?;
    let cand = bits_for(bytes) as u8;
    // The nodes above the cut on the paths of the slots that came or went.
    let moved = slots
        .iter()
        .filter(|(_, (s, e))| s.is_zero() != e.is_zero())
        .map(|(k, _)| k);
    let collapsed = !after.branches_above(&c, row.b.div_ceil(4), moved)?;
    if collapsed || cand + 4 <= row.b {
        if bytes <= SMALL_BYTES {
            return Ok(None);
        }
        let mut r = after.form_by_rule(&c, bytes)?;
        // Cut again for its shape, not its size: the highest candidate checked stays. With
        // the current one a slot that comes and goes at a size boundary would cut the
        // contract again at every block; for its size it has to change 16-fold in between.
        if cand + 4 > row.b {
            r.cand = r.cand.max(row.cand);
        }
        return Ok(Some(r));
    }
    if cand >= row.b + 4 && cand > row.cand {
        let r = after.form_by_rule(&c, bytes)?;
        if r.b >= row.b + 4 {
            return Ok(Some(r));
        }
        return Ok(Some(FormRow { bytes, cand, ..row }));
    }
    Ok(Some(FormRow { bytes, ..row }))
}

impl ContractDiff {
    /// This diff, then `newer`, the next blocks' of the same contract.
    fn then(&mut self, newer: ContractDiff) {
        self.end = newer.end;
        self.gone |= newer.gone;
        for (k, (s, e)) in newer.slots {
            self.slots
                .entry(k)
                .and_modify(|x| x.1 = e)
                .or_insert((s, e));
        }
        self.slots.retain(|_, (s, e)| s != e);
    }

    /// Whether it says nothing, to a merge with another range's diff either.
    fn nothing(&self) -> bool {
        self.slots.is_empty() && self.start == self.end && !self.gone
    }

    pub fn delta(self, account: B256) -> ContractDelta {
        ContractDelta {
            account,
            start: self.start,
            end: self.end,
            gone: self.gone,
            slots: self
                .slots
                .into_iter()
                .map(|(key, (start, end))| SlotDelta { key, start, end })
                .collect(),
        }
    }
}

/// The diff over adjacent ranges, oldest first.
pub fn union<'a>(diffs: impl IntoIterator<Item = &'a StorageDiff>) -> StorageDiff {
    let mut out = StorageDiff::new();
    for d in diffs {
        for (k, c) in d {
            match out.get_mut(k) {
                Some(o) => o.then(c.clone()),
                None => {
                    out.insert(*k, c.clone());
                }
            }
        }
    }
    out.retain(|_, c| !c.nothing());
    out
}

/// What is read or merged one item at a time.
pub type Items<'a, T> = Box<dyn Iterator<Item = Result<T>> + 'a>;

/// A stream of contracts' diffs, by account key.
pub type Stream<'a> = Items<'a, (B256, ContractDiff)>;

/// Two adjacent ranges' diffs merged, one contract of each in memory at a time.
pub fn merged<'a>(older: Stream<'a>, newer: Stream<'a>) -> Stream<'a> {
    let (mut a, mut b) = (older.peekable(), newer.peekable());
    Box::new(
        std::iter::from_fn(move || {
            let order = match (a.peek(), b.peek()) {
                (None, None) => return None,
                (Some(Err(_)), _) | (Some(Ok(_)), None) => std::cmp::Ordering::Less,
                (None, Some(_)) | (_, Some(Err(_))) => std::cmp::Ordering::Greater,
                (Some(Ok((x, _))), Some(Ok((y, _)))) => x.cmp(y),
            };
            match order {
                std::cmp::Ordering::Less => a.next(),
                std::cmp::Ordering::Greater => b.next(),
                std::cmp::Ordering::Equal => match (a.next()?, b.next()?) {
                    (Ok((k, mut x)), Ok((_, y))) => {
                        x.then(y);
                        Some(Ok((k, x)))
                    }
                    (Err(e), _) | (_, Err(e)) => Some(Err(e)),
                },
            }
        })
        .filter(|r| !matches!(r, Ok((_, c)) if c.nothing())),
    )
}

/// The small codes of adjacent ranges.
pub fn union_codes<'a>(all: impl IntoIterator<Item = &'a Codes>) -> Codes {
    let mut out = Codes::new();
    for (h, c) in all.into_iter().flatten() {
        out.entry(*h).or_insert_with(|| c.clone());
    }
    out
}

/// A stream of small codes, by hash.
pub type CodeStream<'a> = Items<'a, (B256, Vec<u8>)>;

/// Two ranges' small codes merged, a code of both once.
pub fn merged_codes<'a>(older: CodeStream<'a>, newer: CodeStream<'a>) -> CodeStream<'a> {
    let (mut a, mut b) = (older.peekable(), newer.peekable());
    Box::new(std::iter::from_fn(move || {
        let order = match (a.peek(), b.peek()) {
            (None, None) => return None,
            (Some(Err(_)), _) | (Some(Ok(_)), None) => std::cmp::Ordering::Less,
            (None, Some(_)) | (_, Some(Err(_))) => std::cmp::Ordering::Greater,
            (Some(Ok((x, _))), Some(Ok((y, _)))) => x.cmp(y),
        };
        match order {
            std::cmp::Ordering::Less => a.next(),
            std::cmp::Ordering::Greater => b.next(),
            std::cmp::Ordering::Equal => {
                b.next();
                a.next()
            }
        }
    }))
}

// A diff file: a 2 if small codes are in it (a file from before they were packed has no such
// byte, and none), then contracts by account key, each `1 ‖ key ‖ start ‖ end ‖ gone ‖ u32 count`
// and its slots (`key ‖ length ‖ value` twice over, before and after), ended by a 0 byte,
// then, in one with small codes, those by hash, each `length ‖ code`, ended by a 0 byte, the u64 offset of
// the first of them; then the keccak256 of everything before. A form is `b`, or 0xff for
// small.

const SMALL: u8 = 0xff;
/// The first byte of a file with small codes: a contract's is 1, the end mark's 0.
const WITH_CODES: u8 = 2;

struct Hashing<W> {
    io: W,
    h: alloy::primitives::Keccak256,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.io.write(buf)?;
        self.h.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.io.flush()
    }
}

fn form_byte(f: Form) -> u8 {
    match f {
        Form::Small => SMALL,
        Form::Large(b) => b,
    }
}

fn byte_form(b: u8) -> Form {
    if b == SMALL {
        Form::Small
    } else {
        Form::Large(b)
    }
}

fn encode_contract(key: &B256, c: &ContractDiff) -> Result<Vec<u8>> {
    let mut b = Vec::with_capacity(40 + 48 * c.slots.len());
    b.push(1);
    b.extend_from_slice(key.as_slice());
    b.extend([form_byte(c.start), form_byte(c.end), c.gone as u8]);
    b.extend(u32::try_from(c.slots.len())?.to_be_bytes());
    for (k, (s, e)) in &c.slots {
        b.extend_from_slice(k.as_slice());
        for v in [s, e] {
            let v = v.to_be_bytes_trimmed_vec();
            b.push(v.len() as u8);
            b.extend(v);
        }
    }
    Ok(b)
}

fn read_array<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

/// The next contract, `None` at the end mark.
fn read_contract(r: &mut impl Read) -> Result<Option<(B256, ContractDiff)>> {
    let [tag] = read_array(r)?;
    if tag == 0 {
        return Ok(None);
    }
    ensure!(tag == 1, "a storage diff file with tag {tag}");
    let key = B256::from(read_array::<32>(r)?);
    let [start, end, gone] = read_array(r)?;
    let count = u32::from_be_bytes(read_array(r)?);
    let mut slots = BTreeMap::new();
    for _ in 0..count {
        let k = B256::from(read_array::<32>(r)?);
        let mut two = [U256::ZERO; 2];
        for v in &mut two {
            let [n] = read_array(r)?;
            ensure!(n <= 32, "a storage diff file with a value of {n} bytes");
            let mut b = vec![0u8; n as usize];
            r.read_exact(&mut b)?;
            *v = U256::from_be_slice(&b);
        }
        slots.insert(k, (two[0], two[1]));
    }
    ensure!(
        slots.len() == count as usize,
        "a storage diff file with a slot twice"
    );
    Ok(Some((
        key,
        ContractDiff {
            start: byte_form(start),
            end: byte_form(end),
            gone: gone != 0,
            slots,
        },
    )))
}

/// Writes a diff file, to a temporary name renamed when whole. With no `codes` it is of the
/// form from before they were packed, which an older build reads too.
pub fn write(path: &Path, contracts: Stream, codes: Option<CodeStream>) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let f = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    let mut w = Hashing {
        io: BufWriter::with_capacity(1 << 20, f),
        h: alloy::primitives::Keccak256::new(),
    };
    if codes.is_some() {
        w.write_all(&[WITH_CODES])?;
    }
    let mut last = None;
    let mut offset = 2u64;
    for c in contracts {
        let (k, c) = c?;
        ensure!(
            last.is_none_or(|l| l < k),
            "storage diffs out of order at {k}"
        );
        last = Some(k);
        let b = encode_contract(&k, &c)?;
        offset += b.len() as u64;
        w.write_all(&b)?;
    }
    w.write_all(&[0])?;
    if let Some(codes) = codes {
        let mut last = None;
        for c in codes {
            let (h, code) = c?;
            ensure!(
                last.is_none_or(|l| l < h),
                "small codes out of order at {h}"
            );
            ensure!(is_packed(&code), "code {h} is not a small one");
            last = Some(h);
            w.write_all(&[u8::try_from(code.len())?])?;
            w.write_all(&code)?;
        }
        w.write_all(&[0])?;
        w.write_all(&offset.to_be_bytes())?;
    }
    let Hashing { mut io, h } = w;
    io.write_all(h.finalize().as_slice())?;
    let f = io.into_inner().map_err(|e| e.into_error())?;
    f.sync_all()
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        File::open(dir).and_then(|d| d.sync_all())?;
    }
    Ok(())
}

/// The next small code, `None` at the end mark.
fn read_code(r: &mut impl Read) -> Result<Option<(B256, Vec<u8>)>> {
    let [len] = read_array(r)?;
    if len == 0 {
        return Ok(None);
    }
    let mut code = vec![0u8; len as usize];
    r.read_exact(&mut code)?;
    Ok(Some((keccak256(&code), code)))
}

/// A diff file, read as streams.
pub struct DiffFile {
    path: PathBuf,
    /// Where the small codes begin; `None` in a file from before they were packed.
    codes: Option<u64>,
}

impl DiffFile {
    /// Opens it after one pass over it: its checksum. `check` is asked as it goes, and its
    /// error ends the pass.
    pub fn open(path: &Path, check: Check) -> Result<Self> {
        let f = File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let size = f.metadata()?.len();
        ensure!(size >= 33, "{} is cut", path.display());
        let mut r = BufReader::with_capacity(1 << 20, f);
        let mut h = alloy::primitives::Keccak256::new();
        let mut buf = vec![0u8; 1 << 16];
        let first = r.fill_buf()?[0];
        let with_codes = first == WITH_CODES;
        let tail = if with_codes { 40 } else { 32 };
        ensure!(size > tail, "{} is cut", path.display());
        let mut left = size - tail;
        while left > 0 {
            check()?;
            let n = left.min(buf.len() as u64) as usize;
            r.read_exact(&mut buf[..n])?;
            h.update(&buf[..n]);
            left -= n as u64;
        }
        let codes = if with_codes {
            let at = read_array::<8>(&mut r)?;
            h.update(at);
            Some(u64::from_be_bytes(at))
        } else {
            None
        };
        ensure!(
            h.finalize().0 == read_array::<32>(&mut r)?,
            "{} does not match its checksum",
            path.display()
        );
        Ok(Self {
            path: path.to_path_buf(),
            codes,
        })
    }

    /// What `next` reads from byte `at` on, until it says `None` or fails.
    fn items<'a, T: 'a>(
        &self,
        at: u64,
        next: impl Fn(&mut BufReader<File>) -> Result<Option<T>> + 'a,
    ) -> Items<'a, T> {
        let open = || -> Result<_> {
            let mut f = File::open(&self.path)?;
            f.seek(SeekFrom::Start(at))?;
            Ok(BufReader::with_capacity(1 << 20, f))
        };
        let mut r = match open() {
            Ok(r) => r,
            Err(e) => return Box::new(std::iter::once(Err(e))),
        };
        let mut done = false;
        Box::new(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let c = next(&mut r).transpose();
            done = !matches!(c, Some(Ok(_)));
            c
        }))
    }

    pub fn contracts(&self) -> Stream<'_> {
        self.items(self.codes.map_or(0, |_| 1), read_contract)
    }

    pub fn codes(&self) -> CodeStream<'_> {
        match self.codes {
            Some(at) => self.items(at, read_code),
            None => Box::new(std::iter::empty()),
        }
    }
}

/// The stream of a diff in memory.
pub fn stream(d: &StorageDiff) -> Stream<'_> {
    Box::new(d.iter().map(|(k, c)| Ok((*k, c.clone()))))
}

/// The stream of small codes in memory.
pub fn code_stream(codes: &Codes) -> CodeStream<'_> {
    Box::new(codes.iter().map(|(h, c)| Ok((*h, c.clone()))))
}

/// A whole diff file in memory: one block's.
pub fn read(path: &Path) -> Result<Kept> {
    let f = DiffFile::open(path, &|| Ok(()))?;
    Ok(Kept {
        storage: f.contracts().collect::<Result<_>>()?,
        codes: f.codes().collect::<Result<_>>()?,
    })
}
