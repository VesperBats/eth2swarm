//! The object of an lc1 fill record (kind 34, [docs/lc1-postage.md](../../../../docs/lc1-postage.md),
//! *Fill records*): how full each postage batch is, as the publisher's Bee node reports it.
//! Not provable: no contract holds it, the node that stamps the chunks counts them. A reader
//! shows it as the publisher's word, signed with its key like every record.
//!
//! Layout, integers big-endian:
//!
//! | Field | Size | Meaning |
//! |---|---|---|
//! | `at` | 8 | unix seconds when the publisher's Bee node was asked (its figures are no older) |
//! | `count` | 2 | batches that follow, at most [`BATCHES_MAX`] |
//! | `batches` | 39 each | `id (32) ‖ depth (1) ‖ bucket_depth (1) ‖ immutable (1) ‖ utilization (4)` |
//!
//! `utilization` is the number of chunks in the batch's fullest bucket (Bee's
//! `utilization`); a bucket holds `2^(depth − bucket_depth)`. An immutable batch takes no
//! more chunks once any one bucket is full, whatever the others hold, so the fullest bucket
//! is the figure that matters, not an average.

use alloy_primitives::B256;
use anyhow::{Result, ensure};

/// Bytes of one batch's entry.
const ENTRY_LEN: usize = 39;

/// The most batches a fill record lists: the object stays inline in its SOC.
pub const BATCHES_MAX: usize = 100;

/// One batch's fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchFill {
    pub id: B256,
    pub depth: u8,
    pub bucket_depth: u8,
    /// Bee's `immutableFlag`, false where it sends none. For reference only: the explorer
    /// takes mutability from the chain.
    pub immutable: bool,
    /// Chunks in the fullest bucket.
    pub utilization: u32,
}

impl BatchFill {
    /// Chunks one bucket holds. For figures the format refuses (`check`) it does not panic:
    /// a bucket depth at or above the depth gives 1, a difference of 64 or more `u64::MAX`.
    pub fn bucket_capacity(&self) -> u64 {
        1u64.checked_shl(u32::from(self.depth.saturating_sub(self.bucket_depth)))
            .unwrap_or(u64::MAX)
    }
}

/// A kind-34 object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    /// Unix seconds when the publisher's Bee node was asked.
    pub at: u64,
    pub batches: Vec<BatchFill>,
}

impl Fill {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            self.batches.len() <= BATCHES_MAX,
            "a fill record of {} batches, at most {BATCHES_MAX}",
            self.batches.len()
        );
        let mut out = Vec::with_capacity(10 + ENTRY_LEN * self.batches.len());
        out.extend_from_slice(&self.at.to_be_bytes());
        out.extend_from_slice(&(self.batches.len() as u16).to_be_bytes());
        for b in &self.batches {
            check(b)?;
            out.extend_from_slice(b.id.as_slice());
            out.push(b.depth);
            out.push(b.bucket_depth);
            out.push(u8::from(b.immutable));
            out.extend_from_slice(&b.utilization.to_be_bytes());
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        ensure!(buf.len() >= 10, "a fill object of {} bytes", buf.len());
        let at = u64::from_be_bytes(buf[..8].try_into()?);
        let count = u16::from_be_bytes(buf[8..10].try_into()?) as usize;
        ensure!(
            count <= BATCHES_MAX,
            "a fill record of {count} batches, at most {BATCHES_MAX}"
        );
        let rest = &buf[10..];
        ensure!(
            rest.len() == count * ENTRY_LEN,
            "a fill record of {count} batches in {} bytes",
            rest.len()
        );
        let batches = rest
            .as_chunks::<ENTRY_LEN>()
            .0
            .iter()
            .map(|e| {
                ensure!(e[34] <= 1, "an immutable flag of {}", e[34]);
                let b = BatchFill {
                    id: B256::from_slice(&e[..32]),
                    depth: e[32],
                    bucket_depth: e[33],
                    immutable: e[34] == 1,
                    utilization: u32::from_be_bytes(e[35..39].try_into()?),
                };
                check(&b)?;
                Ok(b)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Fill { at, batches })
    }
}

/// What the format allows: a bucket depth below the depth (PostageStamp's own rule), at
/// most 2^32 chunks a bucket, and no more chunks than a bucket holds.
fn check(b: &BatchFill) -> Result<()> {
    ensure!(
        b.bucket_depth < b.depth && b.depth - b.bucket_depth <= 32,
        "batch {}: depth {} with bucket depth {}",
        b.id,
        b.depth,
        b.bucket_depth
    );
    ensure!(
        u64::from(b.utilization) <= b.bucket_capacity(),
        "batch {}: {} chunks in a bucket of {}",
        b.id,
        b.utilization,
        b.bucket_capacity()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill() -> Fill {
        Fill {
            at: 1_765_350_000,
            batches: vec![
                BatchFill {
                    id: B256::repeat_byte(0x63),
                    depth: 22,
                    bucket_depth: 16,
                    immutable: true,
                    utilization: 49,
                },
                BatchFill {
                    id: B256::repeat_byte(0xe0),
                    depth: 20,
                    bucket_depth: 16,
                    immutable: false,
                    utilization: 16,
                },
            ],
        }
    }

    /// The same bytes are decoded by lc1.mjs's `decodeFill` (crates/wasm/js/test/lc1-fill.test.mjs).
    const GOLDEN: &str = "0000000069391a700002636363636363636363636363636363636363636363636363636363636363636316100100000031e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e014100000000010";

    #[test]
    fn round_trips() {
        let f = fill();
        let buf = f.encode().unwrap();
        assert_eq!(alloy_primitives::hex::encode(&buf), GOLDEN);
        assert_eq!(buf.len(), 10 + 2 * ENTRY_LEN);
        assert_eq!(Fill::decode(&buf).unwrap(), f);
        assert_eq!(f.batches[0].bucket_capacity(), 64);
        let empty = Fill {
            at: 1,
            batches: vec![],
        };
        assert_eq!(Fill::decode(&empty.encode().unwrap()).unwrap(), empty);
    }

    #[test]
    fn refuses_what_the_format_does_not_allow() {
        let buf = fill().encode().unwrap();
        assert!(Fill::decode(&buf[..buf.len() - 1]).is_err());
        assert!(Fill::decode(&[buf.clone(), vec![0]].concat()).is_err());
        assert!(Fill::decode(&buf[..9]).is_err());
        // More chunks than the bucket holds.
        let mut over = buf.clone();
        over[10 + 35..10 + 39].copy_from_slice(&65u32.to_be_bytes());
        assert!(Fill::decode(&over).is_err());
        // A bucket depth not below the depth.
        let mut deep = buf.clone();
        deep[10 + 33] = 22;
        assert!(Fill::decode(&deep).is_err());
        // An immutable flag that is not 0 or 1.
        let mut flag = buf.clone();
        flag[10 + 34] = 2;
        assert!(Fill::decode(&flag).is_err());
        // Too many batches, before anything is read.
        let mut many = buf;
        many[8..10].copy_from_slice(&101u16.to_be_bytes());
        assert!(Fill::decode(&many).is_err());
        let too_many = Fill {
            at: 1,
            batches: vec![fill().batches[0]; BATCHES_MAX + 1],
        };
        assert!(too_many.encode().is_err());
    }

    #[test]
    fn fits_inline() {
        let most = Fill {
            at: 1,
            batches: vec![fill().batches[0]; BATCHES_MAX],
        };
        assert!(most.encode().unwrap().len() <= super::super::record::INLINE_MAX);
    }
}
