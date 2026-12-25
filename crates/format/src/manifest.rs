//! Mantaray 0.2 manifest nodes (Bee 2.x), without I/O: what a manifest names at a path is
//! found node by node, each read as a file checked against its reference.

use std::collections::BTreeMap;

use alloy_primitives::{B256, keccak256};
use anyhow::{Context, Result, ensure};

pub const VERSION_02: &str = "mantaray:0.2";
pub const TYPE_METADATA: u8 = 0x10;
/// The most bytes of a path one fork holds.
pub const PREFIX_MAX: usize = 30;

/// One manifest node: its entry (a file reference, if it holds one) and its forks.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub entry: Option<B256>,
    pub forks: Vec<Fork>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fork {
    pub node_type: u8,
    pub prefix: Vec<u8>,
    pub reference: B256,
    pub metadata: BTreeMap<String, String>,
}

/// Parses a Mantaray 0.2 node (Bee 2.x): obfuscation key, version hash, reference size, entry,
/// fork bitmap, then each fork (type, prefix, reference, metadata). Encrypted references
/// (64 bytes) are refused.
pub fn parse_node(data: &[u8]) -> Result<Node> {
    ensure!(data.len() >= 64, "manifest node of {} bytes", data.len());
    let key = &data[..32];
    let mut d = data[32..].to_vec();
    if key.iter().any(|b| *b != 0) {
        for (i, b) in d.iter_mut().enumerate() {
            *b ^= key[i % 32];
        }
    }
    ensure!(
        d[..31] == keccak256(VERSION_02.as_bytes())[..31],
        "not a Mantaray 0.2 node"
    );
    let ref_size = d[31] as usize;
    ensure!(
        ref_size == 0 || ref_size == 32,
        "manifest references of {ref_size} bytes (encrypted?) are not supported"
    );
    let mut at = 32;
    let take = |at: &mut usize, n: usize| -> Result<&[u8]> {
        ensure!(d.len() - *at >= n, "manifest node cut short");
        let s = &d[*at..*at + n];
        *at += n;
        Ok(s)
    };
    let entry = take(&mut at, ref_size)?;
    let entry = (ref_size == 32 && entry.iter().any(|b| *b != 0)).then(|| B256::from_slice(entry));
    let bitmap = take(&mut at, 32)?.to_vec();
    let count: u32 = bitmap.iter().map(|b| b.count_ones()).sum();
    ensure!(
        count == 0 || ref_size == 32,
        "manifest node with forks but no reference size"
    );
    let mut forks = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let node_type = take(&mut at, 1)?[0];
        let len = take(&mut at, 1)?[0] as usize;
        ensure!(
            (1..=PREFIX_MAX).contains(&len),
            "fork prefix of {len} bytes"
        );
        let prefix = take(&mut at, PREFIX_MAX)?[..len].to_vec();
        let reference = B256::from_slice(take(&mut at, 32)?);
        let mut metadata = BTreeMap::new();
        if node_type & TYPE_METADATA != 0 {
            let n = u16::from_be_bytes(take(&mut at, 2)?.try_into().unwrap()) as usize;
            let raw = take(&mut at, n)?;
            let text = std::str::from_utf8(raw)
                .context("fork metadata is not UTF-8")?
                .trim_end_matches('\n');
            if !text.is_empty() {
                metadata = serde_json::from_str(text).context("fork metadata is not a JSON map")?;
            }
        }
        ensure!(
            bitmap[prefix[0] as usize / 8] & (1 << (prefix[0] % 8)) != 0,
            "fork {:?} is not in the node's bitmap",
            String::from_utf8_lossy(&prefix)
        );
        forks.push(Fork {
            node_type,
            prefix,
            reference,
            metadata,
        });
    }
    Ok(Node { entry, forks })
}

/// Where a lookup goes from a node.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// The manifest names no file at the path.
    Absent,
    /// The path ends here: the file it names.
    File(B256),
    /// Read the node `reference` next, with the path's last `rest` bytes.
    Next { reference: B256, rest: usize },
}

/// One step of looking `path` up, from the node `data` (its file, already checked against
/// its reference). Each step takes at least one byte of the path.
pub fn step(data: &[u8], path: &[u8]) -> Result<Step> {
    let node = parse_node(data)?;
    let Some(first) = path.first() else {
        return Ok(node.entry.map_or(Step::Absent, Step::File));
    };
    Ok(match node.forks.iter().find(|f| f.prefix[0] == *first) {
        Some(f) if path.starts_with(&f.prefix) => Step::Next {
            reference: f.reference,
            rest: path.len() - f.prefix.len(),
        },
        _ => Step::Absent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A node without obfuscation: an entry and forks of `(prefix, reference)`.
    fn node(entry: Option<B256>, forks: &[(&[u8], B256)]) -> Vec<u8> {
        let mut d = vec![0; 32];
        d.extend_from_slice(&keccak256(VERSION_02.as_bytes())[..31]);
        d.push(32);
        d.extend_from_slice(entry.unwrap_or_default().as_slice());
        let mut bitmap = [0u8; 32];
        for (p, _) in forks {
            bitmap[p[0] as usize / 8] |= 1 << (p[0] % 8);
        }
        d.extend_from_slice(&bitmap);
        for (p, r) in forks {
            d.extend_from_slice(&[2, p.len() as u8]);
            let mut prefix = p.to_vec();
            prefix.resize(PREFIX_MAX, 0);
            d.extend_from_slice(&prefix);
            d.extend_from_slice(r.as_slice());
        }
        d
    }

    #[test]
    fn steps_towards_a_file() {
        let (a, b) = (B256::repeat_byte(1), B256::repeat_byte(2));
        let root = node(None, &[(b"/", a), (b"catalog", b)]);
        let next = |reference, rest| Step::Next { reference, rest };
        assert_eq!(step(&root, b"catalog.json").unwrap(), next(b, 5));
        assert_eq!(step(&root, b"/").unwrap(), next(a, 0));
        for absent in [&b""[..], b"cat", b"catalags", b"x"] {
            assert_eq!(step(&root, absent).unwrap(), Step::Absent);
        }
        let leaf = node(Some(a), &[]);
        assert_eq!(step(&leaf, b"").unwrap(), Step::File(a));
        assert_eq!(step(&leaf, b"x").unwrap(), Step::Absent);
        assert!(step(&root[..root.len() - 1], b"/").is_err());
        assert!(step(&[0; 128], b"/").is_err());
    }
}
