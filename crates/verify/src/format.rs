//! The common header of every record the datasets write, and a big-endian field reader.
//!
//! Every record payload starts with `MAGIC ‖ VERSION ‖ kind` (5 bytes); the fields after it
//! are big-endian. The block store and the address index build on the same header
//! (`ethswarm`'s `layout` module).

use alloy_primitives::B256;
use anyhow::{Result, ensure};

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

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    pub fn hash(&mut self) -> Result<B256> {
        Ok(B256::from_slice(self.take(32)?))
    }
}
