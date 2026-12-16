//! The common header of every record the datasets write, and its big-endian field reader
//! and writer.
//!
//! Every record payload starts with `MAGIC ‖ VERSION ‖ kind` (5 bytes); the fields after it
//! are big-endian. The block store and the address index build on the same header
//! (`ethswarm`'s `layout` module).

use alloy_primitives::B256;
use anyhow::{Result, bail, ensure};

pub const MAGIC: &[u8; 3] = b"E2S";
pub const VERSION: u8 = 1;
/// Bytes of the header.
pub const HEADER_LEN: usize = 5;

/// The header of a record of `kind`.
pub fn header(kind: u8) -> Vec<u8> {
    let mut buf = MAGIC.to_vec();
    buf.extend([VERSION, kind]);
    buf
}

/// Writes a record: the header of its kind, then big-endian fields.
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn new(kind: u8) -> Self {
        Self(header(kind))
    }

    pub fn hash(&mut self, h: &B256) {
        self.0.extend_from_slice(h.as_slice());
    }

    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    pub fn u32(&mut self, v: u32) {
        self.0.extend(v.to_be_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.0.extend(v.to_be_bytes());
    }

    /// A list of at most 255 hashes, its length first.
    pub fn hashes(&mut self, hs: &[B256]) {
        self.0
            .push(u8::try_from(hs.len()).expect("proof longer than 255"));
        hs.iter().for_each(|h| self.hash(h));
    }

    /// A byte string of at most 64 KiB, its length first (u16).
    pub fn bytes(&mut self, b: &[u8]) {
        self.0.extend(
            u16::try_from(b.len())
                .expect("field over 64 KiB")
                .to_be_bytes(),
        );
        self.0.extend_from_slice(b);
    }
}

/// Reads the fields of a record in order, every read bounds-checked.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    /// A reader after the header, which must be a record of `kind`.
    pub fn new(buf: &'a [u8], kind: u8) -> Result<Self> {
        ensure!(
            buf.len() >= HEADER_LEN && &buf[..3] == MAGIC,
            "not an eth2swarm record"
        );
        ensure!(buf[3] == VERSION, "unsupported record version {}", buf[3]);
        ensure!(buf[4] == kind, "record kind {} (expected {kind})", buf[4]);
        Ok(Self(&buf[HEADER_LEN..]))
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(self.0.len() >= n, "record truncated");
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into()?))
    }

    pub fn hash(&mut self) -> Result<B256> {
        Ok(B256::from_slice(self.take(32)?))
    }

    /// A list written by [`Writer::hashes`].
    pub fn hashes(&mut self) -> Result<Vec<B256>> {
        let n = self.take(1)?[0];
        (0..n).map(|_| self.hash()).collect()
    }

    /// A byte string written by [`Writer::bytes`].
    pub fn bytes(&mut self) -> Result<Vec<u8>> {
        let n = self.u16()? as usize;
        Ok(self.take(n)?.to_vec())
    }

    /// Refuses bytes after the last field.
    pub fn finish(self) -> Result<()> {
        if !self.0.is_empty() {
            bail!("{} trailing bytes in record", self.0.len());
        }
        Ok(())
    }
}
