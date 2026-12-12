//! The object of an lc1 batch-list record (kind 46, [docs/lc1-postage.md](../../../../docs/lc1-postage.md),
//! *Batch lists*): the postage batches a release's funding table shows, each with the
//! dataset it serves, as the publisher names them. Written beside each interval's postage
//! record under the same key, it lists the batches that record proves, so a reader that
//! takes its list from here always finds them proven. The list is the publisher's word,
//! signed with its key like every record; the balances stay proven.
//!
//! Layout:
//!
//! | Field | Size | Meaning |
//! |---|---|---|
//! | `count` | 1 | batches that follow, at most [`BATCHES_MAX`] |
//! | `batches` | each | `id (32) ‖ flags (1) ‖ label_length (1) ‖ label` |
//!
//! `flags` bit 0: a rolling batch (docs/rolling-batches.md), which the publisher replaces by
//! itself and nobody needs to top up; the other bits are 0. `label` is 1 to [`LABEL_MAX`]
//! bytes of ASCII letters, digits, space, `_`, `.` and `-` (the release config's
//! `funding.batches[].dataset`). An ID is listed once.

use std::collections::HashSet;

use alloy_primitives::B256;
use anyhow::{Result, ensure};

/// The most batches a list holds: the object stays inline in its SOC (48 × 74 + 1 bytes).
pub const BATCHES_MAX: usize = 48;

/// The longest label, in bytes.
pub const LABEL_MAX: usize = 40;

/// `flags` bit 0.
const ROLLING: u8 = 1;

/// One listed batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedBatch {
    pub id: B256,
    /// The dataset it serves, as the funding table shows it (`blocks1`, `head`).
    pub label: String,
    /// A rolling batch: replaced by the publisher by itself, never to be topped up.
    pub rolling: bool,
}

/// A kind-46 object.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BatchList {
    pub batches: Vec<ListedBatch>,
}

/// Whether `label` is one the format allows.
pub fn label_ok(label: &str) -> bool {
    (1..=LABEL_MAX).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'.' | b'-'))
}

impl BatchList {
    /// Checks what the format allows: the count, each label, no ID twice.
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.batches.len() <= BATCHES_MAX,
            "a batch list of {} batches, at most {BATCHES_MAX}",
            self.batches.len()
        );
        let mut seen = HashSet::new();
        for b in &self.batches {
            ensure!(
                label_ok(&b.label),
                "batch {}: the label {:?} is not 1 to {LABEL_MAX} letters, digits, spaces, _ . -",
                b.id,
                b.label
            );
            ensure!(seen.insert(b.id), "batch {} is listed twice", b.id);
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.check()?;
        let mut out = vec![self.batches.len() as u8];
        for b in &self.batches {
            out.extend_from_slice(b.id.as_slice());
            out.push(if b.rolling { ROLLING } else { 0 });
            out.push(b.label.len() as u8);
            out.extend_from_slice(b.label.as_bytes());
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        ensure!(!buf.is_empty(), "an empty batch list object");
        let count = usize::from(buf[0]);
        ensure!(
            count <= BATCHES_MAX,
            "a batch list of {count} batches, at most {BATCHES_MAX}"
        );
        let mut rest = &buf[1..];
        let mut batches = Vec::with_capacity(count);
        for i in 0..count {
            ensure!(rest.len() >= 34, "batch list entry {i} truncated");
            let flags = rest[32];
            ensure!(
                flags & !ROLLING == 0,
                "batch list entry {i}: flags {flags:#04x}"
            );
            let len = usize::from(rest[33]);
            ensure!(
                rest.len() >= 34 + len,
                "batch list entry {i}: label truncated"
            );
            let label = std::str::from_utf8(&rest[34..34 + len])?.to_string();
            batches.push(ListedBatch {
                id: B256::from_slice(&rest[..32]),
                label,
                rolling: flags & ROLLING != 0,
            });
            rest = &rest[34 + len..];
        }
        ensure!(
            rest.is_empty(),
            "{} bytes after the batch list's {count} entries",
            rest.len()
        );
        let list = BatchList { batches };
        list.check()?;
        Ok(list)
    }

    /// The IDs, in order.
    pub fn ids(&self) -> Vec<B256> {
        self.batches.iter().map(|b| b.id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> BatchList {
        BatchList {
            batches: vec![
                ListedBatch {
                    id: B256::repeat_byte(0x99),
                    label: "head".into(),
                    rolling: false,
                },
                ListedBatch {
                    id: B256::repeat_byte(0x3f),
                    label: "lc1 Gnosis".into(),
                    rolling: true,
                },
            ],
        }
    }

    /// The same bytes are decoded by lc1.mjs's `decodeBatches` (crates/wasm/js/test/lc1-batches.test.mjs).
    const GOLDEN: &str = "0299999999999999999999999999999999999999999999999999999999999999990004686561643f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f010a6c633120476e6f736973";

    #[test]
    fn round_trips() {
        let l = list();
        let buf = l.encode().unwrap();
        assert_eq!(alloy_primitives::hex::encode(&buf), GOLDEN);
        assert_eq!(BatchList::decode(&buf).unwrap(), l);
        let empty = BatchList::default();
        assert_eq!(BatchList::decode(&empty.encode().unwrap()).unwrap(), empty);
        // The largest list stays inline (a SOC holds 4,096 bytes).
        let full = BatchList {
            batches: (0..BATCHES_MAX)
                .map(|i| ListedBatch {
                    id: B256::repeat_byte(i as u8),
                    label: "x".repeat(LABEL_MAX),
                    rolling: false,
                })
                .collect(),
        };
        assert!(full.encode().unwrap().len() <= 4096);
    }

    #[test]
    fn refuses_what_the_format_does_not_allow() {
        let buf = list().encode().unwrap();
        assert!(BatchList::decode(&buf[..buf.len() - 1]).is_err());
        assert!(BatchList::decode(&[buf.clone(), vec![0]].concat()).is_err());
        assert!(BatchList::decode(&[]).is_err());
        // A flag bit that means nothing.
        let mut flag = buf.clone();
        flag[1 + 32] = 2;
        assert!(BatchList::decode(&flag).is_err());
        // A label the format does not allow.
        let mut label = buf.clone();
        label[1 + 34] = b'/';
        assert!(BatchList::decode(&label).is_err());
        // Too many.
        let mut many = buf;
        many[0] = 49;
        assert!(BatchList::decode(&many).is_err());
        // An ID twice, an empty or long label.
        let mut twice = list();
        twice.batches[1].id = twice.batches[0].id;
        assert!(twice.encode().is_err());
        let mut empty = list();
        empty.batches[0].label.clear();
        assert!(empty.encode().is_err());
        let mut long = list();
        long.batches[0].label = "x".repeat(LABEL_MAX + 1);
        assert!(long.encode().is_err());
    }
}
