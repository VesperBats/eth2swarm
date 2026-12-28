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
    /// `ProgressiveContainer` with every field active (EIP-7495), Gloas's containers.
    ProgressiveContainer(Vec<Ty>),
    /// `ProgressiveList[T]` (EIP-7916): no limit in the tree.
    ProgressiveList(Box<Ty>),
    /// `ProgressiveBitlist`.
    ProgressiveBitlist,
}

use Ty::*;

impl Ty {
    /// The fixed size, or `None` for a variable-size type.
    pub fn fixed_size(&self) -> Option<usize> {
        match self {
            Uint(n) | Bytes(n) => Some(*n),
            Bitvector(n) => Some(n.div_ceil(8)),
            Vector(t, n) => t.fixed_size().map(|s| s * n),
            Container(fs) | ProgressiveContainer(fs) => fs.iter().map(Ty::fixed_size).sum(),
            List(..) | Bitlist(_) | ByteList(_) | ProgressiveList(_) | ProgressiveBitlist => None,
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

/// The roots of the subtrees of a progressive tree over `chunks` (EIP-7916): the first holds
/// one chunk, each next one four times as many, the last padded with zero chunks.
fn progressive_subtrees(chunks: &[B256]) -> Result<Vec<B256>> {
    let mut roots = Vec::new();
    let (mut rest, mut width) = (chunks, 1usize);
    while !rest.is_empty() {
        let (head, tail) = rest.split_at(width.min(rest.len()));
        roots.push(merkleize(head, width)?);
        rest = tail;
        width = width.saturating_mul(4);
    }
    Ok(roots)
}

/// The root of a progressive tree from its subtrees' roots, from subtree `from` on: each
/// node is its subtree on the left and the rest of the tree on the right, a zero chunk
/// after the last.
fn progressive_root(subtrees: &[B256], from: usize) -> B256 {
    subtrees[from.min(subtrees.len())..]
        .iter()
        .rev()
        .fold(B256::ZERO, |rest, subtree| sha256_pair(subtree, &rest))
}

/// `merkleize_progressive` (EIP-7916).
fn merkleize_progressive(chunks: &[B256]) -> Result<B256> {
    Ok(progressive_root(&progressive_subtrees(chunks)?, 0))
}

/// The chunk a progressive container of `n` fields, all active, mixes in: its
/// `active_fields` bitvector (EIP-7495).
fn active_fields(n: usize) -> Result<B256> {
    ensure!(n <= 256, "a progressive container of {n} fields");
    let mut c = B256::ZERO;
    for i in 0..n {
        c[i / 8] |= 1 << (i % 8);
    }
    Ok(c)
}

/// The root of a progressive container from its fields' roots, and the siblings of field
/// `index` bottom up: inside its subtree, the rest of the tree after it, the subtrees
/// before it (nearest first), and the active fields.
fn progressive_container_branch(fields: &[B256], index: usize) -> Result<(B256, Vec<B256>)> {
    ensure!(
        index < fields.len(),
        "field {index} of {} in a progressive container",
        fields.len()
    );
    let subtrees = progressive_subtrees(fields)?;
    // Subtree `k` starts at field (4^k − 1) / 3 and holds 4^k of them.
    let (mut k, mut start, mut width) = (0, 0, 1);
    while index >= start + width {
        start += width;
        width *= 4;
        k += 1;
    }
    let end = (start + width).min(fields.len());
    let mut out = branch(&fields[start..end], width, index - start)?;
    out.push(progressive_root(&subtrees, k + 1));
    out.extend(subtrees[..k].iter().rev());
    let active = active_fields(fields.len())?;
    out.push(active);
    Ok((sha256_pair(&progressive_root(&subtrees, 0), &active), out))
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

/// A bitlist's bits without its length bit, and how many they are.
fn bitlist(data: &[u8]) -> Result<(Vec<u8>, usize)> {
    let (&last, _) = data
        .split_last()
        .ok_or_else(|| anyhow::anyhow!("empty bitlist"))?;
    ensure!(last != 0, "bitlist without its length bit");
    let bits = (data.len() - 1) * 8 + (7 - last.leading_zeros() as usize);
    let mut bytes = data.to_vec();
    let i = bytes.len() - 1;
    bytes[i] ^= 1 << (bits % 8);
    if bits.is_multiple_of(8) {
        bytes.pop();
    }
    Ok((bytes, bits))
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
            let (bytes, bits) = bitlist(data)?;
            ensure!(bits <= *limit, "bitlist of {bits} above {limit}");
            mix_in_length(&merkleize(&pack(&bytes), limit.div_ceil(256))?, bits)
        }
        ProgressiveBitlist => {
            let (bytes, bits) = bitlist(data)?;
            mix_in_length(&merkleize_progressive(&pack(&bytes))?, bits)
        }
        ProgressiveContainer(fs) => {
            let roots = fields(fs, data)?
                .iter()
                .zip(fs)
                .map(|(d, f)| root(f, d))
                .collect::<Result<Vec<_>>>()?;
            sha256_pair(
                &merkleize_progressive(&roots)?,
                &active_fields(roots.len())?,
            )
        }
        ProgressiveList(e) => {
            let es = elements(e, data)?;
            let r = if e.is_basic() {
                merkleize_progressive(&pack(data))?
            } else {
                let roots = es.iter().map(|d| root(e, d)).collect::<Result<Vec<_>>>()?;
                merkleize_progressive(&roots)?
            };
            mix_in_length(&r, es.len())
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

// The containers of the consensus specs, Bellatrix to Gloas.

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

fn plist(t: Ty) -> Ty {
    ProgressiveList(Box::new(t))
}

/// Gloas's `ExecutionPayloadBid` (consensus-specs v1.7.3, `specs/gloas/beacon-chain.md`).
fn bid() -> Ty {
    ProgressiveContainer(vec![
        ROOT,             // parent_block_hash
        ROOT,             // parent_block_root
        ROOT,             // block_hash
        ROOT,             // prev_randao
        address(),        // fee_recipient
        U64,              // gas_limit
        U64,              // builder_index
        U64,              // slot
        U64,              // value
        U64,              // execution_payment
        plist(Bytes(48)), // blob_kzg_commitments
        ROOT,             // execution_requests_root
    ])
}

/// Gloas's `BeaconBlockBody`: a progressive container (EIP-7688) without a payload; it
/// carries a builder's bid, the payload attestations and the parent payload's requests.
fn gloas_body() -> Ty {
    let indexed = ProgressiveContainer(vec![plist(U64), attestation_data(), sig()]);
    let attestation = ProgressiveContainer(vec![
        ProgressiveBitlist,
        attestation_data(),
        sig(),
        Bitvector(64),
    ]);
    let payload_attestation = ProgressiveContainer(vec![
        Bitvector(512),                               // PTC_SIZE
        Container(vec![ROOT, U64, Uint(1), Uint(1)]), // PayloadAttestationData
        sig(),
    ]);
    let requests = ProgressiveContainer(vec![
        plist(Container(vec![pubkey(), ROOT, U64, sig(), U64])), // deposits
        plist(Container(vec![address(), pubkey(), U64])),        // withdrawals
        plist(Container(vec![address(), pubkey(), pubkey()])),   // consolidations
        plist(Container(vec![pubkey(), ROOT, U64, sig()])),      // builder_deposits
        plist(Container(vec![address(), pubkey()])),             // builder_exits
    ]);
    ProgressiveContainer(vec![
        sig(),                                                    // randao_reveal
        Container(vec![ROOT, U64, ROOT]),                         // eth1_data
        ROOT,                                                     // graffiti
        plist(Container(vec![signed_header(), signed_header()])), // proposer_slashings
        plist(Container(vec![indexed.clone(), indexed])),         // attester_slashings
        plist(attestation),                                       // attestations
        plist(Container(vec![
            Vector(Box::new(ROOT), 33),
            Container(vec![pubkey(), ROOT, U64, sig()]),
        ])), // deposits
        plist(Container(vec![Container(vec![U64, U64]), sig()])), // voluntary_exits
        Container(vec![Bitvector(512), sig()]),                   // sync_aggregate
        plist(Container(vec![
            Container(vec![U64, pubkey(), address()]),
            sig(),
        ])), // bls_to_execution_changes
        Container(vec![bid(), sig()]),                            // signed_execution_payload_bid
        plist(payload_attestation),                               // payload_attestations
        requests,                                                 // parent_execution_requests
    ])
}

/// Index of `signed_execution_payload_bid` in Gloas's body, and of `parent_block_hash` and
/// `block_hash` in the bid.
const BID_FIELD: usize = 10;
const BID_PARENT_HASH_FIELD: usize = 0;
const BID_BLOCK_HASH_FIELD: usize = 2;

/// Index of `execution_payload` in the body, and of `block_hash` in the payload.
const PAYLOAD_FIELD: usize = 9;
const BLOCK_HASH_FIELD: usize = 12;
const BLOCK_NUMBER_FIELD: usize = 6;

/// A beacon block, hashed: its root, and the branch from its execution block hash to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashedBlock {
    pub slot: u64,
    pub root: B256,
    /// The payload's block number (zero before the Merge); `None` in Gloas, whose bid names
    /// none.
    pub execution_block_number: Option<u64>,
    /// The hash of the slot's execution block (zero before the Merge): the payload's, and in
    /// Gloas the bid's, a block that is on the chain only if a later bid builds on it.
    pub execution_block_hash: B256,
    /// Gloas: the bid's `parent_block_hash`, the execution block the bid builds on, which
    /// is what `execution_branch` proves there. `None` before Gloas.
    pub parent_block_hash: Option<B256>,
    /// Bottom up, as [`super::beacon::branch_root`] takes it at the fork's
    /// [`Fork::execution_gindex`]: from `execution_block_hash`, in Gloas from
    /// `parent_block_hash`.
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
    match fork {
        Fork::Gloas => return hash_gloas_block(ssz),
        Fork::Later => bail!("blocks of a fork after Gloas are not hashed: no layout for them"),
        _ => {}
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
        execution_block_number: Some(u64::from_le_bytes(payload[BLOCK_NUMBER_FIELD].try_into()?)),
        execution_block_hash: B256::from_slice(payload[BLOCK_HASH_FIELD]),
        parent_block_hash: None,
        execution_branch,
    })
}

/// Hashes a Gloas `SignedBeaconBlock`: its root, and the branch from its bid's
/// `parent_block_hash` to it (generalized index 25,384).
fn hash_gloas_block(ssz: &[u8]) -> Result<HashedBlock> {
    let ProgressiveContainer(body_fields) = gloas_body() else {
        unreachable!()
    };
    let block_fields = [
        U64,
        U64,
        ROOT,
        ROOT,
        ProgressiveContainer(body_fields.clone()),
    ];
    let signed = fields(&[Container(block_fields.to_vec()), sig()], ssz)?;
    let block = fields(&block_fields, signed[0])?;
    let slot = u64::from_le_bytes(block[0].try_into()?);
    let body = fields(&body_fields, block[4])?;
    let ProgressiveContainer(bid_fields) = bid() else {
        unreachable!()
    };
    let signed_bid = fields(&[bid(), sig()], body[BID_FIELD])?;
    let bid = fields(&bid_fields, signed_bid[0])?;
    let bid_roots = bid
        .iter()
        .zip(&bid_fields)
        .map(|(d, f)| root(f, d))
        .collect::<Result<Vec<_>>>()?;
    let (bid_root, mut execution_branch) =
        progressive_container_branch(&bid_roots, BID_PARENT_HASH_FIELD)?;
    // `message` is field 0 of the signed bid: its sibling is the signature's root.
    let signature_root = root(&sig(), signed_bid[1])?;
    execution_branch.push(signature_root);
    let signed_bid_root = sha256_pair(&bid_root, &signature_root);
    let body_roots = body
        .iter()
        .zip(&body_fields)
        .enumerate()
        .map(|(i, (d, f))| match i {
            BID_FIELD => Ok(signed_bid_root),
            _ => root(f, d),
        })
        .collect::<Result<Vec<_>>>()?;
    let (body_root, in_body) = progressive_container_branch(&body_roots, BID_FIELD)?;
    execution_branch.extend(in_body);
    let block_roots = [
        root(&U64, block[0])?,
        root(&U64, block[1])?,
        root(&ROOT, block[2])?,
        root(&ROOT, block[3])?,
        body_root,
    ];
    execution_branch.extend(branch(&block_roots, 8, 4)?);
    Ok(HashedBlock {
        slot,
        root: merkleize(&block_roots, 5)?,
        execution_block_number: None,
        execution_block_hash: B256::from_slice(bid[BID_BLOCK_HASH_FIELD]),
        parent_block_hash: Some(B256::from_slice(bid[BID_PARENT_HASH_FIELD])),
        execution_branch,
    })
}

/// The slot and the `block_summary_root`s of `historical_summaries` of a `BeaconState` in SSZ
/// (`/eth/v2/debug/beacon/states/<id>`, which every client serves), from Capella to Gloas. Only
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
    // Gloas: `latest_execution_payload_header` (an offset) became `latest_block_hash` (32
    // bytes), which moves `historical_summaries`' offset by 28; after `proposer_lookahead`
    // come `builders` (offset), `next_withdrawal_builder_index`,
    // `execution_payload_availability` (8,192 bits), `builder_pending_payments` (64 of 52
    // bytes), `builder_pending_withdrawals`, `latest_execution_payload_bid` and
    // `payload_expected_withdrawals` (offsets) and `ptc_window` (96 committees of 512
    // indices). Serialized as a container; only its hashing is progressive.
    const GLOAS_TAIL: usize = 4 + 8 + 1024 + 64 * 52 + 4 + 4 + 4 + 96 * 512 * 8;
    let (at, fixed, next) = match fork {
        Fork::Capella | Fork::Deneb => (at, at + 4, None),
        Fork::Electra => (at, at + 4 + 48 + 12, Some(at + 4 + 48)),
        Fork::Fulu => (at, at + 4 + 48 + 12 + 512, Some(at + 4 + 48)),
        Fork::Gloas => (
            at + 28,
            at + 28 + 4 + 48 + 12 + 512 + GLOAS_TAIL,
            Some(at + 28 + 4 + 48),
        ),
        f => bail!("a {} state: blocks1 reads Capella to Gloas", f.name()),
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
        // Gloas: the offset 28 bytes later, a fixed part of 3,134,845 bytes (the size of a
        // Sepolia state of 2026-12-28, whose first offset it is).
        let gloas = at + 28;
        let fixed = 3_134_845;
        let s = fake_state(fixed, gloas, Some(gloas + 52));
        let (slot, roots) = state_summaries(Fork::Gloas, &s).unwrap();
        assert_eq!((slot, roots.len()), (7, 2));
        assert!(state_summaries(Fork::Fulu, &s).is_err());
        // Cut off, or summaries that are not whole.
        let s = fake_state(at + 576, at, Some(at + 52));
        assert!(state_summaries(Fork::Fulu, &s[..at]).is_err());
        let mut bad = s.clone();
        bad[at + 52..at + 56].copy_from_slice(&((at + 576 + 100) as u32).to_le_bytes());
        assert!(state_summaries(Fork::Fulu, &bad).is_err());
    }

    /// Sepolia beacon blocks of Gloas as the owner's Nimbus (v26.11.2) served them on
    /// 2026-12-28, with the block roots its headers endpoint gave. The payload of slot
    /// 11,890,371 was withheld: the block of slot 11,890,372 builds on the payload of slot
    /// 11,890,370 again.
    const SEPOLIA: &[(u64, &str)] = &[
        (
            11_890_369,
            "0x65b2b1002465be50e9255e2e1e78773649f5f95d4585c552dbd922dd12ec4157",
        ),
        (
            11_890_370,
            "0xce315c7024e75f0be8d33c9d1e8ffdeb19f72bafd33be94ff62ec9f6a44be60a",
        ),
        (
            11_890_371,
            "0x60fe1ed8522918519c76ff804050fd64aa2519a82f620388caa5bf2d1c608651",
        ),
        (
            11_890_372,
            "0xc9c50c022a326de4dbedb7542b99dca9a8d0c57a448ab6e7ae21fc0e1462f95d",
        ),
        (
            11_890_373,
            "0xc405bb60dce61d5f71e2d06f773c7d006835f4bc5cef94522bf8bab88ea1945f",
        ),
    ];

    /// `testdata/blocks1/beacon-sepolia-<slot>.ssz`.
    pub(crate) fn sepolia_fixture(slot: u64) -> Vec<u8> {
        std::fs::read(format!(
            "{}/testdata/blocks1/beacon-sepolia-{slot}.ssz",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// The five Sepolia blocks, hashed.
    pub(crate) fn sepolia_blocks() -> Vec<HashedBlock> {
        SEPOLIA
            .iter()
            .map(|(slot, _)| hash_signed_block(Fork::Gloas, &sepolia_fixture(*slot)).unwrap())
            .collect()
    }

    #[test]
    fn gloas_blocks_hash_to_their_roots_and_prove_their_bids_parent() {
        let blocks = sepolia_blocks();
        for (h, (slot, want)) in blocks.iter().zip(SEPOLIA) {
            assert_eq!(h.slot, *slot);
            assert_eq!(h.root, want.parse::<B256>().unwrap(), "slot {slot}");
            assert_eq!(h.execution_block_number, None);
            let parent = h.parent_block_hash.unwrap();
            assert_eq!(h.execution_branch.len(), 14);
            assert_eq!(
                branch_root(&parent, &h.execution_branch, Fork::Gloas.execution_gindex()).unwrap(),
                h.root,
                "slot {slot}"
            );
            // The branch proves the parent, not the bid's own block.
            assert_ne!(
                branch_root(
                    &h.execution_block_hash,
                    &h.execution_branch,
                    Fork::Gloas.execution_gindex()
                )
                .unwrap(),
                h.root
            );
        }
        // Each bid builds on the bid before it, except after the withheld payload of slot
        // 11,890,371: slot 11,890,372 names the payload of slot 11,890,370 again, and no
        // block names 11,890,371's.
        let parent = |i: usize| blocks[i].parent_block_hash.unwrap();
        assert_eq!(parent(1), blocks[0].execution_block_hash);
        assert_eq!(parent(2), blocks[1].execution_block_hash);
        assert_eq!(parent(3), blocks[1].execution_block_hash);
        assert_eq!(parent(4), blocks[3].execution_block_hash);
        assert!(
            blocks
                .iter()
                .all(|b| b.parent_block_hash != Some(blocks[2].execution_block_hash))
        );
    }

    #[test]
    fn malformed_gloas_blocks_are_errors() {
        let ssz = sepolia_fixture(11_890_372);
        for n in 0..ssz.len() {
            assert!(
                hash_signed_block(Fork::Gloas, &ssz[..n]).is_err(),
                "cut at {n}"
            );
        }
        let len = ssz.len() as u32;
        for at in (0..600).step_by(4) {
            for v in [0, len, len + 1, u32::MAX] {
                let mut b = ssz.clone();
                b[at..at + 4].copy_from_slice(&v.to_le_bytes());
                let _ = hash_signed_block(Fork::Gloas, &b);
            }
        }
        assert!(hash_signed_block(Fork::Fulu, &ssz).is_err());
    }

    #[test]
    fn progressive_trees() {
        let c = |b: u8| B256::repeat_byte(b);
        // No chunk: a zero chunk. One: the chunk and a zero rest. Then subtrees of 1 and 4.
        assert_eq!(merkleize_progressive(&[]).unwrap(), B256::ZERO);
        assert_eq!(
            merkleize_progressive(&[c(1)]).unwrap(),
            sha256_pair(&c(1), &B256::ZERO)
        );
        let four = merkleize(&[c(2), c(3)], 4).unwrap();
        assert_eq!(
            merkleize_progressive(&[c(1), c(2), c(3)]).unwrap(),
            sha256_pair(&c(1), &sha256_pair(&four, &B256::ZERO))
        );
        // Every field's branch leads to the container's root, at the index the specs give
        // the 13-field body's field 10 (2,856 = 357 · 8 under the bid, so 357 here).
        let fields: Vec<B256> = (1..=13).map(c).collect();
        for i in 0..fields.len() {
            let (root, b) = progressive_container_branch(&fields, i).unwrap();
            let (k, start) = match i {
                0 => (0u32, 0),
                1..=4 => (1, 1),
                _ => (2, 5),
            };
            // Mix-in (0), `k` steps right, one left, then the leaf in its subtree of 4^k.
            let prefix = (1u64 << (k + 2)) + (((1 << k) - 1) << 1);
            let gindex = (prefix << (2 * k)) + (i - start) as u64;
            assert_eq!(branch_root(&fields[i], &b, gindex).unwrap(), root, "{i}");
            if i == 10 {
                assert_eq!(gindex, 357);
            }
        }
        assert!(progressive_container_branch(&fields, 13).is_err());
        let mut active = B256::ZERO;
        active[0] = 0xff;
        active[1] = 0x1f;
        assert_eq!(active_fields(13).unwrap(), active);
        // An empty progressive bitlist is its length bit alone.
        assert_eq!(
            root(&ProgressiveBitlist, &[1]).unwrap(),
            mix_in_length(&B256::ZERO, 0)
        );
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
        // Another fork's schema on these bytes, Gloas's included, and a fork without a layout
        // are refused.
        assert!(hash_signed_block(Fork::Deneb, &ssz).is_err());
        assert!(hash_signed_block(Fork::Gloas, &ssz).is_err());
        let e = hash_signed_block(Fork::Later, &ssz)
            .unwrap_err()
            .to_string();
        assert!(e.contains("after Gloas"), "{e}");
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
            assert_eq!(h.execution_block_number, Some(*number), "slot {slot}");
            assert_eq!(h.parent_block_hash, None);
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
