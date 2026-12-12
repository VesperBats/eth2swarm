//! lc1 records: identifiers and payloads ([docs/lc1.md](../../../../docs/lc1.md)).
//!
//! | SOC identifier                           | kind | object                          |
//! |------------------------------------------|------|---------------------------------|
//! | `keccak256("eth:<chain>:lc1:update:<p>")`     | 16 | `LightClientUpdate`             |
//! | `keccak256("eth:<chain>:lc1:finality:<e>")`   | 17 | `LightClientFinalityUpdate`     |
//! | `keccak256("eth:<chain>:lc1:optimistic:<s>")` | 18 | `LightClientOptimisticUpdate`   |
//! | `keccak256("eth:<chain>:lc1:summaries:<p>")`  | 19 | [`SummariesProof`]              |
//! | `keccak256("eth:<chain>:lc1:bootstrap:<p>")`  | 20 | `LightClientBootstrap`          |
//! | `keccak256("eth:<chain>:lc1:postage:<h>")`    | 31 | [`StorageProof`](super::postage::StorageProof) |
//! | `keccak256("eth:<chain>:lc1:fill:<h>")`       | 34 | [`Fill`](super::fill::Fill)     |
//! | `keccak256("eth:<chain>:lc1:batches:<h>")`    | 46 | [`BatchList`](super::batches::BatchList) |
//!
//! Every payload is `"E2S" ‖ 0x01 ‖ kind ‖ key ‖ fork_version ‖ storage ‖ length ‖ object`,
//! integers big-endian. The object is inline when it fits in the SOC, else the reference of
//! a Swarm file holding it. This module only encodes and decodes: verifying the SSZ objects
//! against a sync committee is the light-client verifier's job.

use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};
use sha2::{Digest, Sha256};

use crate::bmt::CHUNK_SIZE;
use crate::file::{ChunkSink, file_tree};
use crate::format::{Reader, header};

/// Bytes before the object: header (5), key (8), fork version (4), storage (1), length (4).
pub const PREFIX_LEN: usize = 22;

/// The largest object that is stored inline: a SOC payload holds at most one chunk.
pub const INLINE_MAX: usize = CHUNK_SIZE - PREFIX_LEN;

/// The most a reader fetches for a light-client object (an update or a bootstrap is about
/// 27 KB, a finality update about 2 KB).
pub const OBJECT_MAX: usize = 1 << 16;

/// The largest summaries object a reader fetches: some 65,000 periods of entries, against
/// about 1,200 on mainnet today.
pub const SUMMARIES_MAX: usize = 4 << 20;

/// The most a reader fetches for an object of `kind`. A record's `length` is the
/// publisher's word, and publishers are untrusted: a few equal chunks make a file of any
/// span, so a reader checks `length` against this before it reads the file.
pub fn object_max(kind: Kind) -> usize {
    match kind {
        Kind::Summaries => SUMMARIES_MAX,
        Kind::Postage => POSTAGE_MAX,
        _ => OBJECT_MAX,
    }
}

/// The largest postage object a reader fetches: some 25 KB for PostageStamp's globals and
/// seven batches (docs/lc1-postage.md).
pub const POSTAGE_MAX: usize = 1 << 20;

/// The index of `historical_summaries` among `BeaconState`'s fields, Capella to Fulu. The
/// branch's path follows from it and the depth only while `BeaconState` is a plain
/// container: Gloas makes it a progressive one (EIP-7688), which moves the generalized
/// index. Summaries records of a Gloas state are not specified yet (docs/lc1.md).
pub const SUMMARIES_FIELD_INDEX: u64 = 27;

/// The list limit of `historical_summaries` (`HISTORICAL_ROOTS_LIMIT`), as a tree depth.
const SUMMARIES_LIMIT_DEPTH: u32 = 24;

/// Branch depths a summaries record may carry: 5 for Capella to Deneb (28 state fields),
/// 6 from Electra on, up to 8 for later forks that add fields.
const BRANCH_DEPTHS: std::ops::RangeInclusive<usize> = 5..=8;

/// The record kinds of lc1, in the byte space the other datasets share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The best `LightClientUpdate` of a sync-committee period.
    Update = 16,
    /// The newest `LightClientFinalityUpdate` at the end of an epoch.
    Finality = 17,
    /// A `LightClientOptimisticUpdate` by signature slot (reserved for head following).
    Optimistic = 18,
    /// `historical_summaries` with its branch, see [`SummariesProof`].
    Summaries = 19,
    /// A `LightClientBootstrap` for the finalized header of the period's summaries record.
    Bootstrap = 20,
    /// Storage slots of a contract proven at a finalized execution block, with the finality
    /// update that finalizes it (docs/lc1-postage.md).
    Postage = 31,
    /// How full each postage batch is, as the publisher's Bee node reports it: its word,
    /// not a proof (docs/lc1-postage.md, *Fill records*).
    Fill = 34,
    /// The batches a funding table shows, with their datasets: the publisher's word, beside
    /// the postage record of the same key, which proves them (docs/lc1-postage.md, *Batch
    /// lists*).
    Batches = 46,
}

impl Kind {
    pub fn from_byte(b: u8) -> Result<Self> {
        Ok(match b {
            16 => Kind::Update,
            17 => Kind::Finality,
            18 => Kind::Optimistic,
            19 => Kind::Summaries,
            20 => Kind::Bootstrap,
            31 => Kind::Postage,
            34 => Kind::Fill,
            46 => Kind::Batches,
            _ => bail!("not an lc1 record kind: {b}"),
        })
    }

    /// The word in the identifier string.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Update => "update",
            Kind::Finality => "finality",
            Kind::Optimistic => "optimistic",
            Kind::Summaries => "summaries",
            Kind::Bootstrap => "bootstrap",
            Kind::Postage => "postage",
            Kind::Fill => "fill",
            Kind::Batches => "batches",
        }
    }
}

/// SOC identifier of the record `kind` with `key` (a period, an epoch or a slot).
pub fn identifier(chain_id: u64, kind: Kind, key: u64) -> B256 {
    keccak256(format!("eth:{chain_id}:lc1:{}:{key}", kind.label()))
}

/// Where a record's object is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object {
    /// In the SOC itself.
    Inline(Vec<u8>),
    /// In a Swarm file of `length` bytes. A reader checks `length` against the span of
    /// the file's root chunk before reading it.
    File { reference: B256, length: u32 },
}

/// One lc1 record, the payload of its SOC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    /// The `<p>`, `<e>` or `<s>` of the identifier.
    pub key: u64,
    /// The chain's fork version the object is encoded for.
    pub fork_version: [u8; 4],
    pub object: Object,
}

impl Record {
    /// The record for `object`: inline when it fits, else a file whose chunks go to `out`
    /// (leaves first, the root last), as Bee stores them for `POST /bytes`.
    pub fn build(
        kind: Kind,
        key: u64,
        fork_version: [u8; 4],
        object: &[u8],
        out: &mut ChunkSink,
    ) -> Result<Self> {
        ensure!(!object.is_empty(), "an empty lc1 object");
        let object = if object.len() <= INLINE_MAX {
            Object::Inline(object.to_vec())
        } else {
            let length = u32::try_from(object.len())?;
            Object::File {
                reference: file_tree(object, out)?,
                length,
            }
        };
        Ok(Record {
            kind,
            key,
            fork_version,
            object,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        // The common header of every dataset's records (`crate::format`).
        let mut out = header(self.kind as u8);
        out.reserve(CHUNK_SIZE - out.len());
        out.extend_from_slice(&self.key.to_be_bytes());
        out.extend_from_slice(&self.fork_version);
        match &self.object {
            Object::Inline(data) => {
                ensure!(
                    !data.is_empty() && data.len() <= INLINE_MAX,
                    "an inline lc1 object of {} bytes",
                    data.len()
                );
                out.push(0);
                out.extend_from_slice(&(data.len() as u32).to_be_bytes());
                out.extend_from_slice(data);
            }
            Object::File { reference, length } => {
                ensure!(*length > 0, "an empty lc1 object");
                out.push(1);
                out.extend_from_slice(&length.to_be_bytes());
                out.extend_from_slice(reference.as_slice());
            }
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        ensure!(
            buf.len() >= PREFIX_LEN,
            "lc1 record too short: {} bytes",
            buf.len()
        );
        let kind = Kind::from_byte(buf[4])?;
        // Magic and version of the common header (`crate::format`).
        Reader::new(buf, kind as u8)?;
        let key = u64::from_be_bytes(buf[5..13].try_into()?);
        let fork_version: [u8; 4] = buf[13..17].try_into()?;
        let length = u32::from_be_bytes(buf[18..22].try_into()?);
        ensure!(length > 0, "an empty lc1 object");
        let rest = &buf[PREFIX_LEN..];
        let object = match buf[17] {
            0 => {
                ensure!(
                    rest.len() == length as usize && rest.len() <= INLINE_MAX,
                    "inline object of {} bytes, length says {length}",
                    rest.len()
                );
                Object::Inline(rest.to_vec())
            }
            1 => {
                ensure!(rest.len() == 32, "file reference of {} bytes", rest.len());
                Object::File {
                    reference: B256::from_slice(rest),
                    length,
                }
            }
            s => bail!("unknown lc1 storage {s}"),
        };
        Ok(Record {
            kind,
            key,
            fork_version,
            object,
        })
    }

    /// Decodes and checks that the record is the one asked for: a record under an
    /// identifier must name that identifier's kind and key.
    pub fn decode_expected(buf: &[u8], kind: Kind, key: u64) -> Result<Self> {
        let r = Self::decode(buf)?;
        ensure!(
            r.kind == kind && r.key == key,
            "asked for lc1 {}:{key}, got {}:{}",
            kind.label(),
            r.kind.label(),
            r.key
        );
        Ok(r)
    }
}

/// The object of a kind-19 record: `historical_summaries` of the state of a finalized
/// header, the branch to that state's root, and the finality update that names the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummariesProof {
    /// SSZ `LightClientFinalityUpdate`; its finalized header is in the record's period.
    pub finality_update: Vec<u8>,
    /// From `hash_tree_root(historical_summaries)` up to the state root, leaf side first.
    pub branch: Vec<B256>,
    /// `(block_summary_root, state_summary_root)` per closed period since Capella.
    pub summaries: Vec<(B256, B256)>,
}

impl SummariesProof {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            !self.finality_update.is_empty() && self.finality_update.len() <= u32::MAX as usize,
            "a finality update of {} bytes",
            self.finality_update.len()
        );
        ensure!(
            BRANCH_DEPTHS.contains(&self.branch.len()),
            "summaries branch depth {}, expected {BRANCH_DEPTHS:?}",
            self.branch.len()
        );
        ensure!(
            self.summaries.len() <= 1 << SUMMARIES_LIMIT_DEPTH,
            "{} historical summaries, over the list limit",
            self.summaries.len()
        );
        let mut out = Vec::with_capacity(
            4 + self.finality_update.len()
                + 1
                + 32 * self.branch.len()
                + 4
                + 64 * self.summaries.len(),
        );
        out.extend_from_slice(&(self.finality_update.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.finality_update);
        out.push(self.branch.len() as u8);
        for b in &self.branch {
            out.extend_from_slice(b.as_slice());
        }
        out.extend_from_slice(&(self.summaries.len() as u32).to_be_bytes());
        for (block, state) in &self.summaries {
            out.extend_from_slice(block.as_slice());
            out.extend_from_slice(state.as_slice());
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader(buf);
        let update_len = r.u32()? as usize;
        let finality_update = r.take(update_len)?.to_vec();
        ensure!(
            !finality_update.is_empty(),
            "summaries record without a finality update"
        );
        let depth = r.u8()?;
        ensure!(
            BRANCH_DEPTHS.contains(&(depth as usize)),
            "summaries branch depth {depth}, expected {BRANCH_DEPTHS:?}"
        );
        let branch = (0..depth).map(|_| r.hash()).collect::<Result<_>>()?;
        let count = r.u32()? as usize;
        ensure!(
            count <= 1 << SUMMARIES_LIMIT_DEPTH,
            "{count} historical summaries, over the list limit"
        );
        ensure!(
            count.checked_mul(64) == Some(r.0.len()),
            "{count} summaries, {} bytes left",
            r.0.len()
        );
        let summaries =
            r.0.as_chunks::<64>()
                .0
                .iter()
                .map(|e| (B256::from_slice(&e[..32]), B256::from_slice(&e[32..])))
                .collect();
        Ok(SummariesProof {
            finality_update,
            branch,
            summaries,
        })
    }

    /// `hash_tree_root(historical_summaries)`: a `List[HistoricalSummary, 2**24]`.
    pub fn summaries_root(&self) -> B256 {
        let leaves: Vec<B256> = self
            .summaries
            .iter()
            .map(|(b, s)| sha256_pair(b, s))
            .collect();
        let mut root = merkleize(leaves, SUMMARIES_LIMIT_DEPTH);
        let mut len = [0u8; 32];
        len[..8].copy_from_slice(&(self.summaries.len() as u64).to_le_bytes());
        root = sha256_pair(&root, &B256::from(len));
        root
    }

    /// The state root the branch leads to. The caller compares it with the `state_root` of
    /// the finalized header, once the finality update's signature is verified.
    pub fn state_root(&self) -> B256 {
        let mut node = self.summaries_root();
        for (i, sibling) in self.branch.iter().enumerate() {
            node = if (SUMMARIES_FIELD_INDEX >> i) & 1 == 1 {
                sha256_pair(sibling, &node)
            } else {
                sha256_pair(&node, sibling)
            };
        }
        node
    }

    /// Checks that the list covers exactly the periods before `period`: a state in period
    /// `period` holds one entry for each period from `capella_period` to `period - 1`.
    pub fn check_count(&self, period: u64, capella_period: u64) -> Result<()> {
        let expected = period.checked_sub(capella_period).ok_or_else(|| {
            anyhow::anyhow!("period {period} is before Capella ({capella_period})")
        })?;
        ensure!(
            self.summaries.len() as u64 == expected,
            "{} historical summaries in period {period}, expected {expected}",
            self.summaries.len()
        );
        Ok(())
    }
}

fn sha256_pair(a: &B256, b: &B256) -> B256 {
    let mut h = Sha256::new();
    h.update(a);
    h.update(b);
    B256::from_slice(&h.finalize())
}

/// SSZ merkleization of `leaves` padded with zero subtrees to `2**depth` leaves. Callers
/// keep `leaves` within the limit (`encode` and `decode` check it).
fn merkleize(mut layer: Vec<B256>, depth: u32) -> B256 {
    assert!(layer.len() <= 1 << depth, "more leaves than the list limit");
    let mut zero = B256::ZERO;
    for _ in 0..depth {
        if layer.is_empty() {
            layer.push(zero);
        }
        if layer.len() % 2 == 1 {
            layer.push(zero);
        }
        layer = layer
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[a, b]| sha256_pair(a, b))
            .collect();
        zero = sha256_pair(&zero, &zero);
    }
    layer[0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::file_reference;

    #[test]
    fn identifiers_follow_the_spec() {
        assert_eq!(
            identifier(1, Kind::Update, 1927),
            keccak256("eth:1:lc1:update:1927")
        );
        assert_eq!(
            identifier(100, Kind::Finality, 42),
            keccak256("eth:100:lc1:finality:42")
        );
        assert_eq!(
            identifier(1, Kind::Bootstrap, 7),
            keccak256("eth:1:lc1:bootstrap:7")
        );
    }

    #[test]
    fn small_object_is_inline_and_round_trips() {
        let object = vec![0xab; INLINE_MAX];
        let mut chunks = 0;
        let r = Record::build(Kind::Finality, 9, [6, 0, 0, 0], &object, &mut |_, _, _| {
            chunks += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(chunks, 0);
        let bytes = r.encode().unwrap();
        assert_eq!(bytes.len(), CHUNK_SIZE);
        assert_eq!(
            &bytes[..PREFIX_LEN],
            &[
                b'E', b'2', b'S', 1, 17, 0, 0, 0, 0, 0, 0, 0, 9, 6, 0, 0, 0, 0, 0, 0, 0x0f, 0xea
            ]
        );
        assert_eq!(
            Record::decode_expected(&bytes, Kind::Finality, 9).unwrap(),
            r
        );
        assert!(Record::decode_expected(&bytes, Kind::Finality, 10).is_err());
        assert!(Record::decode_expected(&bytes, Kind::Update, 9).is_err());
    }

    #[test]
    fn large_object_is_a_file() {
        let object: Vec<u8> = (0..26_800u32).map(|i| i as u8).collect();
        let mut chunks = Vec::new();
        let r = Record::build(Kind::Update, 1927, [6, 0, 0, 0], &object, &mut |a, _, _| {
            chunks.push(a);
            Ok(())
        })
        .unwrap();
        // Seven leaves and a root.
        assert_eq!(chunks.len(), 8);
        let reference = file_reference(&object);
        assert_eq!(chunks.last(), Some(&reference));
        assert_eq!(
            r.object,
            Object::File {
                reference,
                length: 26_800
            }
        );
        let bytes = r.encode().unwrap();
        assert_eq!(bytes.len(), PREFIX_LEN + 32);
        assert_eq!(Record::decode(&bytes).unwrap(), r);
    }

    #[test]
    fn decode_rejects_malformed_records() {
        let good = Record {
            kind: Kind::Bootstrap,
            key: 3,
            fork_version: [5, 0, 0, 0],
            object: Object::Inline(vec![1, 2, 3]),
        }
        .encode()
        .unwrap();
        assert!(Record::decode(&good).is_ok());
        let mut bad = good.clone();
        bad[4] = 6; // addr1 head
        assert!(Record::decode(&bad).is_err());
        let mut bad = good.clone();
        bad[17] = 2; // unknown storage
        assert!(Record::decode(&bad).is_err());
        let mut bad = good.clone();
        bad.push(0); // trailing byte
        assert!(Record::decode(&bad).is_err());
        assert!(Record::decode(&good[..good.len() - 1]).is_err());
        let mut bad = good.clone();
        bad[3] = 2; // version
        assert!(Record::decode(&bad).is_err());
        // Records that decode would reject are not encoded either.
        let oversized = Record {
            kind: Kind::Finality,
            key: 1,
            fork_version: [6, 0, 0, 0],
            object: Object::Inline(vec![0; INLINE_MAX + 1]),
        };
        assert!(oversized.encode().is_err());
        let empty = Record {
            object: Object::Inline(Vec::new()),
            ..oversized
        };
        assert!(empty.encode().is_err());
    }

    fn synthetic_proof(count: usize, depth: usize) -> SummariesProof {
        SummariesProof {
            finality_update: vec![7; 2104],
            branch: (0..depth).map(|i| keccak256([i as u8])).collect(),
            summaries: (0..count)
                .map(|i| {
                    (
                        keccak256((i as u64).to_be_bytes()),
                        keccak256((i as u32).to_be_bytes()),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn summaries_proof_round_trips() {
        let p = synthetic_proof(1169, 6);
        let bytes = p.encode().unwrap();
        assert_eq!(bytes.len(), 4 + 2104 + 1 + 6 * 32 + 4 + 1169 * 64);
        assert_eq!(SummariesProof::decode(&bytes).unwrap(), p);
        assert!(SummariesProof::decode(&bytes[..bytes.len() - 1]).is_err());
        // Depths outside 5..=8 are neither written nor read.
        assert!(synthetic_proof(3, 4).encode().is_err());
        assert!(synthetic_proof(3, 9).encode().is_err());
        let mut shallow = synthetic_proof(3, 5).encode().unwrap();
        shallow[4 + 2104] = 4;
        assert!(SummariesProof::decode(&shallow).is_err());
        assert!(SummariesProof::decode(&[]).is_err());
        // A count whose byte length overflows, and one over the list limit.
        let mut huge = synthetic_proof(1, 5).encode().unwrap();
        let at = 4 + 2104 + 1 + 5 * 32;
        huge[at..at + 4].copy_from_slice(&0x0400_0001u32.to_be_bytes());
        assert!(SummariesProof::decode(&huge).is_err());
        let mut empty_update = synthetic_proof(1, 5);
        empty_update.finality_update.clear();
        assert!(empty_update.encode().is_err());
        p.check_count(758 + 1169, 758).unwrap();
        assert!(p.check_count(758 + 1168, 758).is_err());
        assert!(p.check_count(700, 758).is_err());
    }

    #[test]
    fn empty_summaries_root_is_the_empty_list_root() {
        // hash_tree_root of an empty List[_, 2**24]: the depth-24 zero hash mixed with 0.
        let mut zero = B256::ZERO;
        for _ in 0..24 {
            zero = sha256_pair(&zero, &zero);
        }
        let expected = sha256_pair(&zero, &B256::ZERO);
        assert_eq!(synthetic_proof(0, 6).summaries_root(), expected);
    }

    /// Mainnet, measured: Lodestar's `historical_summaries` of the finalized state at slot
    /// 15,788,992 (period 1,927, Fulu) and its branch, against that block's state root.
    #[test]
    fn mainnet_summaries_branch_reaches_the_state_root() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/lc1/summaries-mainnet-15788992.bin"
        ))
        .unwrap();
        let p = SummariesProof::decode(&bytes).unwrap();
        p.check_count(15_788_992 / 8192, 758).unwrap();
        assert_eq!(
            p.state_root().to_string(),
            "0xe9d3021c3f7a8d7c5b6077c619abcd1338756d4774718933fa665ba24042aa97"
        );
    }
}
