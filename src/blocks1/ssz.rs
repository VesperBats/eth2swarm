//! Hash tree roots of beacon blocks from their SSZ bytes, driven by a schema per fork: what
//! the follower needs to build an execution block's branch to its beacon block root
//! (`docs/blocks1.md`, "Publishing", step 6).
//!
//! Only hashing: the bytes come from a beacon node, untrusted. `period::build` checks the roots
//! of a whole period against its `block_summary_root` before a branch is used, so a schema
//! error stops the follower rather than publish a wrong proof. A caller outside it must check
//! the roots it computes itself.

use std::sync::LazyLock;

use alloy::primitives::B256;
use anyhow::{Result, bail, ensure};

use super::beacon::{Fork, VectorTree, sha256_pair};

/// An SSZ type, as far as hashing needs it.
#[derive(Debug, Clone)]
pub enum Ty {
    /// An unsigned integer of this many bytes.
    Uint(usize),
    /// A fixed byte vector (roots, addresses, keys, signatures, the logs bloom).
    Bytes(usize),
    Container(Vec<Ty>),
    /// `List[T, limit]`.
    List(Box<Ty>, usize),
    /// `Vector[T, n]`.
    Vector(Box<Ty>, usize),
    /// `Bitlist[limit]`.
    Bitlist(usize),
    /// `Bitvector[n]`.
    Bitvector(usize),
    /// `ByteList[limit]` (`List[byte, limit]`).
    ByteList(usize),
}

use Ty::*;

impl Ty {
    /// The fixed size, or `None` for a variable-size type.
    pub fn fixed_size(&self) -> Option<usize> {
        match self {
            Uint(n) | Bytes(n) => Some(*n),
            Bitvector(n) => Some(n.div_ceil(8)),
            Vector(t, n) => t.fixed_size().map(|s| s * n),
            Container(fs) => fs.iter().map(Ty::fixed_size).sum(),
            List(..) | Bitlist(_) | ByteList(_) => None,
        }
    }

    fn is_basic(&self) -> bool {
        matches!(self, Uint(_))
    }
}

/// `zero_hashes[i]`: the root of a subtree of depth `i` of zero chunks, for every depth a
/// `usize` limit can reach.
fn zero_hash(depth: usize) -> B256 {
    static ZERO: LazyLock<[B256; 65]> = LazyLock::new(|| {
        let mut z = [B256::ZERO; 65];
        for i in 1..z.len() {
            z[i] = sha256_pair(&z[i - 1], &z[i - 1]);
        }
        z
    });
    ZERO[depth]
}

/// Merkleizes `chunks` padded to the next power of two of `limit` chunks.
pub fn merkleize(chunks: &[B256], limit: usize) -> Result<B256> {
    ensure!(
        chunks.len() <= limit.max(1),
        "{} chunks above a limit of {limit}",
        chunks.len()
    );
    let depth = limit.max(1).next_power_of_two().trailing_zeros() as usize;
    let mut level: Vec<B256> = chunks.to_vec();
    for d in 0..depth {
        if !level.len().is_multiple_of(2) {
            level.push(zero_hash(d));
        }
        level = level.chunks(2).map(|p| sha256_pair(&p[0], &p[1])).collect();
        if level.is_empty() {
            level.push(zero_hash(d + 1));
        }
    }
    Ok(if level.is_empty() {
        zero_hash(depth)
    } else {
        level[0]
    })
}

fn mix_in_length(root: &B256, len: usize) -> B256 {
    let mut l = B256::ZERO;
    l[..8].copy_from_slice(&(len as u64).to_le_bytes());
    sha256_pair(root, &l)
}

/// Bytes cut into 32-byte chunks, the last zero-padded.
fn pack(bytes: &[u8]) -> Vec<B256> {
    bytes
        .chunks(32)
        .map(|c| {
            let mut b = B256::ZERO;
            b[..c.len()].copy_from_slice(c);
            b
        })
        .collect()
}

/// The elements of a list or vector of `t` in `data`.
fn elements<'a>(t: &Ty, data: &'a [u8]) -> Result<Vec<&'a [u8]>> {
    match t.fixed_size() {
        Some(size) => {
            ensure!(
                size > 0 && data.len().is_multiple_of(size),
                "{} bytes of {size}-byte elements",
                data.len()
            );
            Ok(data.chunks(size).collect())
        }
        None => {
            if data.is_empty() {
                return Ok(vec![]);
            }
            ensure!(data.len() >= 4, "offset table truncated");
            let first = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
            ensure!(
                first.is_multiple_of(4) && first <= data.len() && first > 0,
                "first offset {first}"
            );
            let offsets: Vec<usize> = (0..first / 4)
                .map(|i| u32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap()) as usize)
                .chain(std::iter::once(data.len()))
                .collect();
            offsets
                .windows(2)
                .map(|w| {
                    ensure!(w[0] <= w[1] && w[1] <= data.len(), "offsets out of order");
                    Ok(&data[w[0]..w[1]])
                })
                .collect()
        }
    }
}

/// The serialized fields of a container.
pub fn fields<'a>(fs: &[Ty], data: &'a [u8]) -> Result<Vec<&'a [u8]>> {
    let mut fixed = Vec::with_capacity(fs.len());
    let mut pos = 0;
    // Each field's fixed part: its bytes, or the offset of a variable one.
    for f in fs {
        let size = f.fixed_size().unwrap_or(4);
        ensure!(pos + size <= data.len(), "container truncated");
        fixed.push(&data[pos..pos + size]);
        pos += size;
    }
    let offsets: Vec<(usize, usize)> = fs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.fixed_size().is_none())
        .map(|(i, _)| (i, u32::from_le_bytes(fixed[i].try_into().unwrap()) as usize))
        .collect();
    if let Some((_, first)) = offsets.first() {
        ensure!(
            *first == pos,
            "first offset {first}, fixed part ends at {pos}"
        );
    } else {
        ensure!(
            pos == data.len(),
            "{} bytes after a fixed container",
            data.len() - pos
        );
    }
    let mut out = fixed;
    for (k, (i, start)) in offsets.iter().enumerate() {
        let end = offsets.get(k + 1).map(|o| o.1).unwrap_or(data.len());
        ensure!(start <= &end && end <= data.len(), "offsets out of order");
        out[*i] = &data[*start..end];
    }
    Ok(out)
}

/// The hash tree root of `data` as a `t`.
pub fn root(t: &Ty, data: &[u8]) -> Result<B256> {
    Ok(match t {
        Uint(n) | Bytes(n) => {
            ensure!(data.len() == *n, "{} bytes for {n}", data.len());
            merkleize(&pack(data), n.div_ceil(32))?
        }
        Bitvector(n) => {
            ensure!(
                data.len() == n.div_ceil(8),
                "bitvector of {} bytes",
                data.len()
            );
            // The bits past `n` in the last byte are zero in a canonical encoding.
            ensure!(
                n % 8 == 0 || data[data.len() - 1] >> (n % 8) == 0,
                "bitvector[{n}] with bits set past its length"
            );
            merkleize(&pack(data), n.div_ceil(256))?
        }
        ByteList(limit) => {
            ensure!(
                data.len() <= *limit,
                "byte list of {} above {limit}",
                data.len()
            );
            mix_in_length(&merkleize(&pack(data), limit.div_ceil(32))?, data.len())
        }
        Bitlist(limit) => {
            let (&last, _) = data
                .split_last()
                .ok_or_else(|| anyhow::anyhow!("empty bitlist"))?;
            ensure!(last != 0, "bitlist without its length bit");
            let bits = (data.len() - 1) * 8 + (7 - last.leading_zeros() as usize);
            ensure!(bits <= *limit, "bitlist of {bits} above {limit}");
            let mut bytes = data.to_vec();
            let i = bytes.len() - 1;
            bytes[i] ^= 1 << (bits % 8);
            if bits.is_multiple_of(8) {
                bytes.pop();
            }
            mix_in_length(&merkleize(&pack(&bytes), limit.div_ceil(256))?, bits)
        }
        Container(fs) => {
            let roots = fields(fs, data)?
                .iter()
                .zip(fs)
                .map(|(d, f)| root(f, d))
                .collect::<Result<Vec<_>>>()?;
            merkleize(&roots, roots.len())?
        }
        Vector(e, n) => {
            let es = elements(e, data)?;
            ensure!(es.len() == *n, "vector of {} elements, not {n}", es.len());
            if e.is_basic() {
                merkleize(&pack(data), (n * e.fixed_size().unwrap()).div_ceil(32))?
            } else {
                let roots = es.iter().map(|d| root(e, d)).collect::<Result<Vec<_>>>()?;
                merkleize(&roots, *n)?
            }
        }
        List(e, limit) => {
            let es = elements(e, data)?;
            ensure!(es.len() <= *limit, "list of {} above {limit}", es.len());
            let r = if e.is_basic() {
                merkleize(&pack(data), (limit * e.fixed_size().unwrap()).div_ceil(32))?
            } else {
                let roots = es.iter().map(|d| root(e, d)).collect::<Result<Vec<_>>>()?;
                merkleize(&roots, *limit)?
            };
            mix_in_length(&r, es.len())
        }
    })
}

// The containers of the consensus specs, Bellatrix to Fulu.

const ROOT: Ty = Bytes(32);
const U64: Ty = Uint(8);

fn sig() -> Ty {
    Bytes(96)
}
fn pubkey() -> Ty {
    Bytes(48)
}
fn address() -> Ty {
    Bytes(20)
}
fn list(t: Ty, limit: usize) -> Ty {
    List(Box::new(t), limit)
}

fn checkpoint() -> Ty {
    Container(vec![U64, ROOT])
}
fn attestation_data() -> Ty {
    Container(vec![U64, U64, ROOT, checkpoint(), checkpoint()])
}
fn signed_header() -> Ty {
    Container(vec![Container(vec![U64, U64, ROOT, ROOT, ROOT]), sig()])
}

fn body(fork: Fork) -> Ty {
    let electra = fork >= Fork::Electra;
    // MAX_VALIDATORS_PER_COMMITTEE, times MAX_COMMITTEES_PER_SLOT from Electra.
    let per_attestation = if electra { 2048 * 64 } else { 2048 };
    let indexed = Container(vec![list(U64, per_attestation), attestation_data(), sig()]);
    let mut attestation = vec![Bitlist(per_attestation), attestation_data(), sig()];
    if electra {
        attestation.push(Bitvector(64));
    }
    let withdrawal = Container(vec![U64, U64, address(), U64]);
    let mut payload = vec![
        ROOT,                             // parent_hash
        address(),                        // fee_recipient
        ROOT,                             // state_root
        ROOT,                             // receipts_root
        Bytes(256),                       // logs_bloom
        ROOT,                             // prev_randao
        U64,                              // block_number
        U64,                              // gas_limit
        U64,                              // gas_used
        U64,                              // timestamp
        ByteList(32),                     // extra_data
        Uint(32),                         // base_fee_per_gas
        ROOT,                             // block_hash
        list(ByteList(1 << 30), 1 << 20), // transactions
    ];
    if fork >= Fork::Capella {
        payload.push(list(withdrawal, 16));
    }
    if fork >= Fork::Deneb {
        payload.extend([U64, U64]); // blob_gas_used, excess_blob_gas
    }
    let mut fields = vec![
        sig(),                                                       // randao_reveal
        Container(vec![ROOT, U64, ROOT]),                            // eth1_data
        ROOT,                                                        // graffiti
        list(Container(vec![signed_header(), signed_header()]), 16), // proposer_slashings
        list(
            Container(vec![indexed.clone(), indexed]),
            if electra { 1 } else { 2 },
        ), // attester_slashings
        list(Container(attestation), if electra { 8 } else { 128 }), // attestations
        list(
            Container(vec![
                Vector(Box::new(ROOT), 33),
                Container(vec![pubkey(), ROOT, U64, sig()]),
            ]),
            16,
        ), // deposits
        list(Container(vec![Container(vec![U64, U64]), sig()]), 16), // voluntary_exits
        Container(vec![Bitvector(512), sig()]),                      // sync_aggregate
        Container(payload),                                          // execution_payload
    ];
    if fork >= Fork::Capella {
        fields.push(list(
            Container(vec![Container(vec![U64, pubkey(), address()]), sig()]),
            16,
        )); // bls_to_execution_changes
    }
    if fork >= Fork::Deneb {
        fields.push(list(Bytes(48), 4096)); // blob_kzg_commitments
    }
    if electra {
        fields.push(Container(vec![
            list(Container(vec![pubkey(), ROOT, U64, sig(), U64]), 8192),
            list(Container(vec![address(), pubkey(), U64]), 16),
            list(Container(vec![address(), pubkey(), pubkey()]), 2),
        ])); // execution_requests
    }
    Container(fields)
}

/// Index of `execution_payload` in the body, and of `block_hash` in the payload.
const PAYLOAD_FIELD: usize = 9;
const BLOCK_HASH_FIELD: usize = 12;
const BLOCK_NUMBER_FIELD: usize = 6;

/// A beacon block, hashed: its root, and the branch from its execution block hash to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashedBlock {
    pub slot: u64,
    pub root: B256,
    /// The payload's block number and hash (zeros before the Merge).
    pub execution_block_number: u64,
    pub execution_block_hash: B256,
    /// Bottom up, as [`super::beacon::branch_root`] takes it at the fork's
    /// [`Fork::execution_gindex`].
    pub execution_branch: Vec<B256>,
}

/// The siblings of leaf `index` in the tree over `leaves` padded to `width` (a power of two).
fn branch(leaves: &[B256], width: usize, index: usize) -> Result<Vec<B256>> {
    ensure!(
        width.is_power_of_two() && index < width && leaves.len() <= width,
        "a branch to leaf {index} of {} in a tree of {width}",
        leaves.len()
    );
    let mut padded = leaves.to_vec();
    padded.resize(width, B256::ZERO);
    Ok(VectorTree::new(&padded).branch(index))
}

/// Hashes a `SignedBeaconBlock` of `fork` from its SSZ bytes.
pub fn hash_signed_block(fork: Fork, ssz: &[u8]) -> Result<HashedBlock> {
    if fork == Fork::Gloas {
        bail!("Gloas blocks are not hashed yet");
    }
    let body_ty = body(fork);
    let block_ty = Container(vec![U64, U64, ROOT, ROOT, body_ty.clone()]);
    let signed = fields(&[block_ty.clone(), sig()], ssz)?;
    let block = fields(
        match &block_ty {
            Container(fs) => fs,
            _ => unreachable!(),
        },
        signed[0],
    )?;
    let slot = u64::from_le_bytes(block[0].try_into()?);
    let Container(body_fields) = &body_ty else {
        unreachable!()
    };
    let body = fields(body_fields, block[4])?;
    let Container(payload_fields) = &body_fields[PAYLOAD_FIELD] else {
        unreachable!()
    };
    let payload = fields(payload_fields, body[PAYLOAD_FIELD])?;
    let payload_roots = payload
        .iter()
        .zip(payload_fields)
        .map(|(d, f)| root(f, d))
        .collect::<Result<Vec<_>>>()?;
    // The payload is hashed once: its root is its fields' roots merkleized, as `root` would.
    let body_roots = body
        .iter()
        .zip(body_fields)
        .enumerate()
        .map(|(i, (d, f))| match i {
            PAYLOAD_FIELD => merkleize(&payload_roots, payload_roots.len()),
            _ => root(f, d),
        })
        .collect::<Result<Vec<_>>>()?;
    let body_root = merkleize(&body_roots, body_roots.len())?;
    let block_roots = [
        root(&U64, block[0])?,
        root(&U64, block[1])?,
        root(&ROOT, block[2])?,
        root(&ROOT, block[3])?,
        body_root,
    ];
    let block_root = merkleize(&block_roots, 5)?;

    let mut execution_branch = branch(
        &payload_roots,
        payload_roots.len().next_power_of_two(),
        BLOCK_HASH_FIELD,
    )?;
    execution_branch.extend(branch(
        &body_roots,
        body_roots.len().next_power_of_two(),
        PAYLOAD_FIELD,
    )?);
    execution_branch.extend(branch(&block_roots, 8, 4)?);
    Ok(HashedBlock {
        slot,
        root: block_root,
        execution_block_number: u64::from_le_bytes(payload[BLOCK_NUMBER_FIELD].try_into()?),
        execution_block_hash: B256::from_slice(payload[BLOCK_HASH_FIELD]),
        execution_branch,
    })
}

/// The slot and the `block_summary_root`s of `historical_summaries` of a `BeaconState` in SSZ
/// (`/eth/v2/debug/beacon/states/<id>`, which every client serves), from Capella to Fulu. Only
/// read, not hashed: it is taken from `--beacon` as is
/// (`docs/blocks1.md`, *Beacon source*). The layout is checked through the first offset, which
/// must be the fork's fixed size.
pub fn state_summaries(fork: Fork, ssz: &[u8]) -> Result<(u64, Vec<B256>)> {
    // The fixed part up to `historical_summaries`' offset (field 27), in the mainnet preset
    // (another preset's state is refused by the length or the first-offset check), Capella's
    // fields:
    // genesis_time, genesis_validators_root, slot, fork, latest_block_header, block_roots,
    // state_roots, historical_roots (offset), eth1_data, eth1_data_votes (offset),
    // eth1_deposit_index, validators, balances (offsets), randao_mixes, slashings, the two
    // participations (offsets), justification_bits, three checkpoints, inactivity_scores
    // (offset), the two sync committees, latest_execution_payload_header (offset),
    // next_withdrawal_index, next_withdrawal_validator_index.
    const BEFORE: [usize; 27] = [
        8, 32, 8, 16, 112, 262_144, 262_144, 4, 72, 4, 8, 4, 4, 2_097_152, 65_536, 4, 4, 1, 40, 40,
        40, 4, 24_624, 24_624, 4, 8, 8,
    ];
    let at: usize = BEFORE.iter().sum();
    // Electra adds six u64s, then three lists (pending deposits, withdrawals and
    // consolidations); Fulu `proposer_lookahead` (64 u64s).
    let (fixed, next) = match fork {
        Fork::Capella | Fork::Deneb => (at + 4, None),
        Fork::Electra => (at + 4 + 48 + 12, Some(at + 4 + 48)),
        Fork::Fulu => (at + 4 + 48 + 12 + 512, Some(at + 4 + 48)),
        f => bail!("a {} state: blocks1 reads Capella to Fulu", f.name()),
    };
    ensure!(
        ssz.len() >= fixed,
        "a state of {} bytes, shorter than its fixed part",
        ssz.len()
    );
    let u32_at = |i: usize| u32::from_le_bytes(ssz[i..i + 4].try_into().expect("4 bytes")) as usize;
    // `historical_roots`, the first variable field: its offset is the fixed part's size.
    ensure!(
        u32_at(BEFORE[..7].iter().sum()) == fixed,
        "not a {} state: its first offset is not {fixed}",
        fork.name()
    );
    let start = u32_at(at);
    let end = next.map_or(ssz.len(), u32_at);
    ensure!(
        fixed <= start && start <= end && end <= ssz.len() && (end - start) % 64 == 0,
        "a state whose historical_summaries are not in its bytes ({start}..{end} of {})",
        ssz.len()
    );
    let slot = u64::from_le_bytes(ssz[40..48].try_into().expect("8 bytes"));
    let roots = ssz[start..end]
        .as_chunks::<64>()
        .0
        .iter()
        .map(|s| B256::from_slice(&s[..32]))
        .collect();
    Ok((slot, roots))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::beacon::branch_root;
    use super::*;

    /// A state with only the parts `state_summaries` reads: slot 7, the first offset and, from
    /// the `historical_summaries` offset at `at`, two summaries (block roots 1… and 2…) before
    /// the next offset; `fixed` bytes of fixed part.
    pub(crate) fn fake_state(fixed: usize, at: usize, next: Option<usize>) -> Vec<u8> {
        let mut s = vec![0u8; fixed + 128];
        s[40..48].copy_from_slice(&7u64.to_le_bytes());
        let first: usize = [8, 32, 8, 16, 112, 262_144, 262_144].iter().sum();
        s[first..first + 4].copy_from_slice(&(fixed as u32).to_le_bytes());
        s[at..at + 4].copy_from_slice(&(fixed as u32).to_le_bytes());
        if let Some(n) = next {
            s[n..n + 4].copy_from_slice(&((fixed + 128) as u32).to_le_bytes());
        }
        s[fixed..fixed + 32].copy_from_slice(&[1; 32]);
        s[fixed + 64..fixed + 96].copy_from_slice(&[2; 32]);
        s
    }

    #[test]
    fn a_states_summaries_are_read_per_fork() {
        let at = 2_736_649;
        for (fork, fixed, next) in [
            (Fork::Deneb, at + 4, None),
            (Fork::Electra, at + 64, Some(at + 52)),
            (Fork::Fulu, at + 576, Some(at + 52)),
        ] {
            let s = fake_state(fixed, at, next);
            let (slot, roots) = state_summaries(fork, &s).unwrap();
            assert_eq!(slot, 7);
            assert_eq!(
                roots,
                [B256::repeat_byte(1), B256::repeat_byte(2)],
                "{}",
                fork.name()
            );
            // Read as another fork, the first offset does not match.
            let other = if fork == Fork::Fulu {
                Fork::Electra
            } else {
                Fork::Fulu
            };
            assert!(state_summaries(other, &s).is_err());
        }
        // Cut off, or summaries that are not whole.
        let s = fake_state(at + 576, at, Some(at + 52));
        assert!(state_summaries(Fork::Fulu, &s[..at]).is_err());
        let mut bad = s.clone();
        bad[at + 52..at + 56].copy_from_slice(&((at + 576 + 100) as u32).to_le_bytes());
        assert!(state_summaries(Fork::Fulu, &bad).is_err());
    }

    #[test]
    fn zero_padding_matches_zero_hashes() {
        assert_eq!(merkleize(&[], 4).unwrap(), zero_hash(2));
        assert_eq!(
            merkleize(&[B256::ZERO], 1).unwrap(),
            B256::ZERO,
            "one chunk is its own root"
        );
        let a = B256::repeat_byte(1);
        assert_eq!(
            merkleize(&[a], 4).unwrap(),
            sha256_pair(&sha256_pair(&a, &B256::ZERO), &zero_hash(1))
        );
    }

    #[test]
    fn bitlists_drop_their_length_bit() {
        // Bits 1,0,1 and the length bit: 0b1101.
        let r = root(&Bitlist(2048), &[0b1101]).unwrap();
        let mut packed = B256::ZERO;
        packed[0] = 0b101;
        assert_eq!(r, mix_in_length(&merkleize(&[packed], 8).unwrap(), 3));
        // Eight bits: the length bit alone in the next byte, which is dropped.
        let r = root(&Bitlist(2048), &[0xff, 1]).unwrap();
        packed[0] = 0xff;
        assert_eq!(r, mix_in_length(&merkleize(&[packed], 8).unwrap(), 8));
        assert!(root(&Bitlist(2048), &[0xff, 0]).is_err());
    }

    /// Mainnet beacon blocks as the public Lodestar node served them on 2026-12-03, one per
    /// fork: slot, the block root its headers endpoint gave, and the execution block number.
    const BLOCKS: &[(Fork, u64, &str, u64)] = &[
        (
            Fork::Bellatrix,
            4_700_100,
            "0x287fa081d5bc8551ec3165b8fa4f4f07c6b4a545e2472598032cf2b37daf10ac",
            15_537_480,
        ),
        (
            Fork::Capella,
            6_209_600,
            "0x92a13e7c59d8e68a542a2ebbefa891ea08ea13baab950250e7cac539360d8ab4",
            17_034_921,
        ),
        (
            Fork::Deneb,
            8_626_200,
            "0xf63c847f2ace74d32cb4ad472626482c55c9ea53432d5616dd39c8b9716a967b",
            19_426_611,
        ),
        (
            Fork::Electra,
            11_649_100,
            "0xbfe2b2398b9a2d8f1303fb72481a8bbaa0db398df9b6fa1a241aae92c824ea46",
            22_431_155,
        ),
        (
            Fork::Fulu,
            13_164_600,
            "0x6dcba51812e7d8acfb494c02956a50be57411a37dc99f67342e02461f849e23c",
            23_935_741,
        ),
    ];

    /// `testdata/blocks1/beacon-<slot>.ssz`.
    pub(crate) fn fixture(slot: u64) -> Vec<u8> {
        std::fs::read(format!(
            "{}/testdata/blocks1/beacon-{slot}.ssz",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// Untrusted bytes give an error or a root, never a panic: a block cut at many lengths, and
    /// every 4-byte word of its head (where the offsets are) overwritten with edge values.
    #[test]
    fn malformed_blocks_are_errors() {
        let ssz = fixture(11_649_100);
        let mut cuts: Vec<usize> = (0..2048).collect();
        cuts.extend((2048..ssz.len()).step_by(4093));
        for n in cuts {
            assert!(
                hash_signed_block(Fork::Electra, &ssz[..n]).is_err(),
                "cut at {n}"
            );
        }
        let len = ssz.len() as u32;
        // The offsets of the signed block, the block and the body's fixed part sit on 4-byte
        // boundaries in the first 400 bytes.
        for at in (0..400).step_by(4) {
            for v in [0, len, len + 1, u32::MAX] {
                let mut b = ssz.clone();
                b[at..at + 4].copy_from_slice(&v.to_le_bytes());
                let _ = hash_signed_block(Fork::Electra, &b);
            }
        }
        // Another fork's schema on these bytes, and Gloas, are refused.
        assert!(hash_signed_block(Fork::Deneb, &ssz).is_err());
        let e = hash_signed_block(Fork::Gloas, &ssz)
            .unwrap_err()
            .to_string();
        assert!(e.contains("Gloas"), "{e}");
    }

    #[test]
    fn padding_bits_and_out_of_range_branches_are_errors() {
        assert!(root(&Bitvector(5), &[0b0001_1111]).is_ok());
        assert!(root(&Bitvector(5), &[0b0010_0000]).is_err());
        assert!(root(&Bitvector(8), &[0xff]).is_ok());
        let leaves = [B256::repeat_byte(1); 3];
        assert_eq!(branch(&leaves, 4, 3).unwrap().len(), 2);
        assert!(branch(&leaves, 4, 4).is_err());
        assert!(branch(&leaves, 2, 0).is_err());
        assert!(branch(&leaves, 3, 0).is_err());
    }

    #[test]
    fn mainnet_blocks_hash_to_their_roots() {
        for (fork, slot, want, number) in BLOCKS {
            let ssz = fixture(*slot);
            let h = hash_signed_block(*fork, &ssz).unwrap();
            assert_eq!(h.slot, *slot);
            assert_eq!(h.execution_block_number, *number, "slot {slot}");
            assert_eq!(h.root, want.parse::<B256>().unwrap(), "slot {slot}");
            assert_eq!(
                branch_root(
                    &h.execution_block_hash,
                    &h.execution_branch,
                    fork.execution_gindex()
                )
                .unwrap(),
                h.root
            );
        }
    }
}
