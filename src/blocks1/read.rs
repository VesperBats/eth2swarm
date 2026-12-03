//! Reading blocks1 back and verifying it (`docs/blocks1.md`, "Reading a header"): a header
//! from its period record and `historical_summaries`, or by walking parent hashes from a
//! finalized header the light client verified; then its body and receipts against it.

use alloy::consensus::{Header, ReceiptEnvelope};
use alloy::primitives::{Address, B256, keccak256};
use alloy::rlp::Decodable;
use anyhow::{Context, Result, ensure};

use super::beacon::{ChainSpec, ENTRY_SIZE, Entry, SLOTS_PER_PERIOD};
use super::layout::{
    Anchor, GROUP_BLOCKS, GroupRecord, HeaderRecord, OriginRecord, PeriodRecord, group_id,
    header_id, origin_id, period_id,
};
use super::receipts;
use crate::chain::{Body, check_body};
use crate::swarm::bmt::CHUNK_SIZE;
use crate::swarm::file::{ChunkSource, read_leaf, read_leaves};
use crate::swarm::soc::{self, soc_address};

/// The largest body, receipts or group file read whole.
const MAX_FILE: u64 = 64 << 20;

/// What the light client (`lc1`) has verified, which every check ends at.
pub struct Trusted<'a> {
    /// A finalized execution block the light client verified, by number and hash, that
    /// blocks1 already holds: the walk starts from its header record. The follower lags
    /// finality by a few blocks, so a caller whose newest finalized block is not published yet
    /// waits, or passes an earlier finalized block its light client verified.
    pub finalized: (u64, B256),
    /// `block_summary_root` of every `historical_summaries` entry, from Capella's period on.
    pub block_summary_roots: &'a [B256],
}

/// A verified header and its record.
#[derive(Debug)]
pub struct Verified {
    pub hash: B256,
    pub header: Header,
    pub record: HeaderRecord,
    /// How it was verified.
    pub by: By,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// Its period record and `historical_summaries`.
    Period,
    /// Parent hashes from the finalized block.
    Walk,
}

/// Reads one owner's blocks1 on one chain from `src`.
pub struct Reader<S> {
    src: S,
    owner: Address,
    chain_id: u64,
    spec: ChainSpec,
}

impl<S: ChunkSource> Reader<S> {
    pub fn new(src: S, owner: Address, chain_id: u64) -> Result<Self> {
        Ok(Self {
            src,
            owner,
            chain_id,
            spec: ChainSpec::for_chain(chain_id)?,
        })
    }

    /// The payload of the owner's SOC `id`, its signature checked.
    async fn soc(&self, id: B256) -> Result<Vec<u8>> {
        let address = soc_address(&id, &self.owner);
        let raw = self.src.chunk(address).await?;
        soc::verify(&raw, &address, &self.owner)
    }

    async fn file(&self, root: B256) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        read_leaves(&self.src, root, MAX_FILE, 16, &mut |leaf| {
            out.extend(leaf);
            Ok(())
        })
        .await
        .with_context(|| format!("file {root}"))?;
        Ok(out)
    }

    pub async fn origin(&self) -> Result<OriginRecord> {
        OriginRecord::decode(
            &self
                .soc(origin_id(self.chain_id))
                .await
                .context("reading the origin")?,
        )
    }

    /// Header record `n`, decoded and checked to hold block `n` under the anchor its era
    /// needs. Not yet tied to the chain: that is [`Reader::verify`]'s.
    pub async fn record(&self, n: u64) -> Result<(HeaderRecord, Header, B256)> {
        let rec = HeaderRecord::decode(
            &self
                .soc(header_id(self.chain_id, n))
                .await
                .with_context(|| format!("reading header record {n}"))?,
        )?;
        let header = decode_header(&rec.header_rlp)?;
        ensure!(
            header.number == n,
            "header record {n} holds block {}",
            header.number
        );
        let anchor = self.spec.anchor_for(n, header.timestamp)?;
        ensure!(
            rec.anchor == anchor,
            "header record {n} names anchor {:?}, its era's is {anchor:?}",
            rec.anchor
        );
        let hash = keccak256(&rec.header_rlp);
        Ok((rec, header, hash))
    }

    /// Block `n`'s header, verified: by its period record if its period is closed and the
    /// record exists, else by walking parent hashes from the finalized block.
    pub async fn verify(&self, n: u64, trusted: &Trusted<'_>) -> Result<Verified> {
        let (finalized, _) = trusted.finalized;
        ensure!(
            n <= finalized,
            "block {n} is after the finalized block {finalized}"
        );
        let (record, header, hash) = self.record(n).await?;
        if record.anchor == Anchor::HistoricalSummaries {
            let slot = self.spec.slot_of(header.timestamp)?;
            let period = slot / SLOTS_PER_PERIOD;
            let index = period - self.spec.capella_period;
            if let Some(root) = trusted.block_summary_roots.get(index as usize) {
                // A period record or proof not written yet, or not retrievable, is not a
                // failure: the walk below still verifies the block. A proof that is there and
                // does not hold is.
                if let Ok((rec, leaf)) = self.period_entry(period, slot).await {
                    self.check_entry(&rec, &leaf, n, &hash, slot, root)?;
                    return Ok(Verified {
                        hash,
                        header,
                        record,
                        by: By::Period,
                    });
                }
            }
        }
        let walked = self.walk(trusted.finalized, n).await?;
        ensure!(
            walked == hash,
            "block {n}: header record hashes to {hash}, the chain from the finalized block \
             says {walked}"
        );
        Ok(Verified {
            hash,
            header,
            record,
            by: By::Walk,
        })
    }

    /// Period record `period` and the leaf of its proofs file that holds `slot`'s entry:
    /// retrieval only, nothing verified.
    async fn period_entry(&self, period: u64, slot: u64) -> Result<(PeriodRecord, Vec<u8>)> {
        let rec = PeriodRecord::decode(&self.soc(period_id(self.chain_id, period)).await?, period)?;
        let offset = (slot % SLOTS_PER_PERIOD) as usize * ENTRY_SIZE;
        let leaf = read_leaf(&self.src, rec.proofs_ref, (offset / CHUNK_SIZE) as u64)
            .await
            .with_context(|| format!("period {period} proofs"))?;
        Ok((rec, leaf))
    }

    fn check_entry(
        &self,
        rec: &PeriodRecord,
        leaf: &[u8],
        n: u64,
        hash: &B256,
        slot: u64,
        block_summary_root: &B256,
    ) -> Result<()> {
        ensure!(
            rec.anchor == Anchor::HistoricalSummaries,
            "period {} names anchor {:?}, its era's is historical summaries",
            rec.period,
            rec.anchor
        );
        ensure!(
            (rec.first_block..=rec.last_block).contains(&n),
            "period {} holds blocks {} to {}, not {n}",
            rec.period,
            rec.first_block,
            rec.last_block
        );
        let at = (slot % SLOTS_PER_PERIOD) as usize * ENTRY_SIZE % CHUNK_SIZE;
        ensure!(
            leaf.len() >= at + ENTRY_SIZE,
            "period {} proofs file too short",
            rec.period
        );
        let fork = self
            .spec
            .fork_at(slot)
            .with_context(|| format!("slot {slot} before Bellatrix"))?;
        let entry = Entry::decode(&leaf[at..at + ENTRY_SIZE], rec.anchor, fork)?
            .with_context(|| format!("period {} has no entry for slot {slot}", rec.period))?;
        entry
            .verify_summaries(hash, slot, fork, block_summary_root)
            .with_context(|| format!("block {n}"))
    }

    /// The hash of block `n`, from walking parent hashes back from `from` (a number and a hash
    /// the caller trusts), through group files where the group is complete and header records
    /// elsewhere.
    pub async fn walk(&self, from: (u64, B256), n: u64) -> Result<B256> {
        let (mut at, want) = from;
        ensure!(n <= at, "a walk from block {at} back to {n}");
        let (_, header, hash) = self.record(at).await.with_context(|| {
            format!("block {at}, where the walk starts, is not in blocks1 (yet)")
        })?;
        ensure!(
            hash == want,
            "header record {at} hashes to {hash}, the trusted hash is {want}"
        );
        // The hash of block `at`, and the parent hash it names.
        let (mut hash, mut parent) = (hash, header.parent_hash);
        while at > n {
            let before = at - 1;
            let group = before / GROUP_BLOCKS;
            // A group is complete, and its record written, once a later block is published;
            // its record may still be missing right after its last block, then the header
            // records serve.
            let headers = if (group + 1) * GROUP_BLOCKS <= at {
                self.group_headers(group).await.ok()
            } else {
                None
            };
            match headers {
                Some(hs) => {
                    // Oldest first; each one the parent of the next, the last the parent of
                    // block `at`.
                    for h in hs.iter().rev() {
                        let (number, h_hash) = (h.0.number, h.1);
                        ensure!(
                            h_hash == parent,
                            "group {group}: block {number} hashes to {h_hash}, its child names \
                             {parent}"
                        );
                        (at, hash, parent) = (number, h_hash, h.0.parent_hash);
                        if at == n {
                            break;
                        }
                    }
                }
                None => {
                    let (_, header, h) = self.record(before).await?;
                    ensure!(
                        h == parent,
                        "header record {before} hashes to {h}, its child names {parent}"
                    );
                    (at, hash, parent) = (before, h, header.parent_hash);
                }
            }
        }
        Ok(hash)
    }

    /// The headers of group `group`, oldest first, with their hashes; numbered as the record
    /// says, and each the parent of the next.
    async fn group_headers(&self, group: u64) -> Result<Vec<(Header, B256)>> {
        let rec = GroupRecord::decode(&self.soc(group_id(self.chain_id, group)).await?, group)?;
        let file = self.file(rec.headers_ref).await?;
        let mut buf = file.as_slice();
        let mut out: Vec<(Header, B256)> = Vec::with_capacity(rec.count as usize);
        while !buf.is_empty() {
            let start = buf;
            let h = Header::decode(&mut buf).context("group file: a header")?;
            let rlp = &start[..start.len() - buf.len()];
            let hash = keccak256(rlp);
            ensure!(
                alloy::rlp::encode(&h) == rlp,
                "group {group}: header {} not in canonical RLP",
                h.number
            );
            let expected = rec.first_block + out.len() as u64;
            ensure!(
                h.number == expected,
                "group {group}: block {} where {expected} belongs",
                h.number
            );
            if let Some((_, prev)) = out.last() {
                ensure!(
                    h.parent_hash == *prev,
                    "group {group}: block {} does not follow",
                    h.number
                );
            }
            out.push((h, hash));
        }
        ensure!(
            out.len() == rec.count as usize,
            "group {group}: {} headers, its record says {}",
            out.len(),
            rec.count
        );
        Ok(out)
    }

    /// The body of a verified block, checked against its header.
    pub async fn body(&self, v: &Verified) -> Result<Body> {
        let data = self.file(v.record.body_ref).await?;
        let mut buf = data.as_slice();
        let body = Body::decode(&mut buf).context("decoding the body")?;
        ensure!(buf.is_empty(), "{} bytes after the body", buf.len());
        check_body(&v.header, &body)?;
        Ok(body)
    }

    /// The receipts of a verified block, their blooms rebuilt, checked against its header.
    pub async fn receipts(&self, v: &Verified) -> Result<Vec<ReceiptEnvelope>> {
        let r = receipts::decode(&self.file(v.record.receipts_ref).await?)?;
        receipts::check(&v.header, &r)?;
        Ok(r)
    }
}

fn decode_header(rlp: &[u8]) -> Result<Header> {
    let mut buf = rlp;
    let h = Header::decode(&mut buf).context("decoding a header")?;
    ensure!(buf.is_empty(), "{} bytes after a header", buf.len());
    ensure!(alloy::rlp::encode(&h) == rlp, "header not in canonical RLP");
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::super::beacon::{Fork, VectorTree, branch_root};
    use super::super::publish::{Obj, Publisher, State};
    use super::*;
    use alloy::consensus::proofs::calculate_receipt_root;
    use alloy::primitives::Bloom;
    use alloy::signers::local::PrivateKeySigner;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// Chunks in memory, as a node serves them.
    #[derive(Clone, Default)]
    struct Store(Arc<Mutex<HashMap<B256, Vec<u8>>>>);

    impl ChunkSource for Store {
        async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
            self.0
                .lock()
                .unwrap()
                .get(&address)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no chunk {address}"))
        }
    }

    impl Store {
        fn put(&self, signer: &PrivateKeySigner, o: Obj) {
            let mut m = self.0.lock().unwrap();
            match o {
                Obj::File { data, .. } => {
                    crate::swarm::file::file_tree(&data, &mut |a, span, p| {
                        m.insert(a, crate::swarm::file::chunk_wire(span, p));
                        Ok(())
                    })
                    .unwrap();
                }
                Obj::Soc {
                    identifier,
                    payload,
                } => {
                    let s = soc::sign(signer, identifier, payload).unwrap();
                    m.insert(soc_address(&identifier, &signer.address()), s.wire());
                }
            }
        }
        fn remove_soc(&self, owner: Address, id: B256) {
            self.0.lock().unwrap().remove(&soc_address(&id, &owner));
        }
    }

    /// First slot of the period the test chain lives in (Fulu).
    const SLOT0: u64 = 1_700 * SLOTS_PER_PERIOD;

    /// Block `number` at `slot`, empty, after `parent`.
    fn block(number: u64, slot: u64, parent: B256) -> (Header, Body) {
        let body = Body {
            transactions: vec![],
            ommers: vec![],
            withdrawals: Some(Default::default()),
        };
        let header = Header {
            number,
            parent_hash: parent,
            timestamp: ChainSpec::mainnet().genesis_time + 12 * slot,
            transactions_root: alloy::consensus::proofs::calculate_transaction_root::<
                alloy::consensus::TxEnvelope,
            >(&[]),
            ommers_hash: body.calculate_ommers_root(),
            withdrawals_root: body.calculate_withdrawals_root(),
            receipts_root: calculate_receipt_root::<ReceiptEnvelope>(&[]),
            logs_bloom: Bloom::ZERO,
            // Every field a Fulu header has, so that it decodes as it was encoded.
            base_fee_per_gas: Some(7),
            blob_gas_used: Some(0),
            excess_blob_gas: Some(0),
            parent_beacon_block_root: Some(B256::repeat_byte(2)),
            requests_hash: Some(B256::repeat_byte(3)),
            ..Default::default()
        };
        (header, body)
    }

    /// 200 blocks from 24,000,030, one per slot from `SLOT0`, published into a store; returns
    /// it, the owner, and every block's hash.
    fn chain() -> (Store, PrivateKeySigner, Vec<B256>) {
        let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(5)).unwrap();
        let store = Store::default();
        let mut p = Publisher::new(1, State::default()).unwrap();
        let mut parent = B256::repeat_byte(0xaa);
        let mut hashes = Vec::new();
        for i in 0..200 {
            let (h, b) = block(24_000_030 + i, SLOT0 + i, parent);
            let planned = p.block(&h, &b, &[]).unwrap();
            for stage in planned.stages {
                stage.into_iter().for_each(|o| store.put(&signer, o));
            }
            p.commit(planned.state);
            parent = keccak256(alloy::rlp::encode(&h));
            hashes.push(parent);
        }
        (store, signer, hashes)
    }

    fn reader(store: &Store, signer: &PrivateKeySigner) -> Reader<Store> {
        Reader::new(store.clone(), signer.address(), 1).unwrap()
    }

    #[tokio::test]
    async fn walks_through_groups_and_records() {
        let (store, signer, hashes) = chain();
        let r = reader(&store, &signer);
        let first = 24_000_030;
        let top = (first + 199, hashes[199]);
        for n in [
            first + 199,
            first + 150,
            first + 97,
            first + 34,
            first + 33,
            first,
        ] {
            let got = r.walk(top, n).await.unwrap();
            assert_eq!(got, hashes[(n - first) as usize], "block {n}");
        }
        // A group record missing: the header records serve.
        store.remove_soc(signer.address(), group_id(1, (first + 100) / GROUP_BLOCKS));
        assert_eq!(r.walk(top, first + 40).await.unwrap(), hashes[40]);
        // From a hash the record does not have.
        assert!(r.walk((top.0, B256::ZERO), first).await.is_err());
        let trusted = Trusted {
            finalized: top,
            block_summary_roots: &[],
        };
        let v = r.verify(first + 5, &trusted).await.unwrap();
        assert_eq!((v.hash, v.by), (hashes[5], By::Walk));
        assert!(r.body(&v).await.unwrap().transactions.is_empty());
        assert!(r.receipts(&v).await.unwrap().is_empty());
        assert_eq!(r.origin().await.unwrap().first_block, first);
    }

    #[tokio::test]
    async fn a_forged_record_is_caught_by_the_walk() {
        let (store, signer, hashes) = chain();
        let first = 24_000_030;
        let (h, b) = block(first + 10, SLOT0 + 10, B256::repeat_byte(1));
        let p = Publisher::new(1, State::default()).unwrap();
        for stage in p.block(&h, &b, &[]).unwrap().stages {
            stage.into_iter().for_each(|o| store.put(&signer, o));
        }
        // The owner signed a header record for block 10 that is not the chain's: the record
        // checks out on its own, and only the walk from the finalized block refuses it.
        let r = reader(&store, &signer);
        let trusted = Trusted {
            finalized: (first + 199, hashes[199]),
            block_summary_roots: &[],
        };
        let e = r.verify(first + 10, &trusted).await.unwrap_err();
        assert!(
            format!("{e:#}").contains("the chain from the finalized block"),
            "{e:#}"
        );
    }

    #[tokio::test]
    async fn a_closed_period_proves_without_a_walk() {
        let (store, signer, hashes) = chain();
        let first = 24_000_030;
        // A made-up beacon chain for the period: each block's beacon root from a made-up
        // execution branch, then the period's block roots.
        let fork = Fork::Fulu;
        let branch: Vec<B256> = (0..12u64).map(|i| keccak256(i.to_be_bytes())).collect();
        let mut roots: Vec<B256> = (0..SLOTS_PER_PERIOD)
            .map(|i| keccak256((i + 7).to_be_bytes()))
            .collect();
        for (i, h) in hashes.iter().enumerate() {
            roots[i] = branch_root(h, &branch, fork.execution_gindex()).unwrap();
        }
        let mut entries = vec![None; SLOTS_PER_PERIOD as usize];
        let tree = VectorTree::new(&roots);
        let summary = tree.root();
        for (i, _) in hashes.iter().enumerate() {
            entries[i] = Some(Entry {
                beacon_block_root: roots[i],
                roots_branch: tree.branch(i),
                execution_branch: branch.clone(),
            });
        }
        // The publisher's state after the chain: rebuilt from the store's last block.
        let p = Publisher::new(
            1,
            State {
                origin: Some((first, hashes[0])),
                last: Some((first + 199, hashes[199])),
                group: vec![],
            },
        )
        .unwrap();
        for stage in p.period(1_700, &entries, (first, first + 199)).unwrap() {
            stage.into_iter().for_each(|o| store.put(&signer, o));
        }
        let r = reader(&store, &signer);
        let mut summaries = vec![B256::ZERO; (1_700 - 758) as usize];
        summaries.push(summary);
        let trusted = Trusted {
            finalized: (first + 199, hashes[199]),
            block_summary_roots: &summaries,
        };
        for i in [0, 77, 199] {
            let v = r.verify(first + i, &trusted).await.unwrap();
            assert_eq!(
                (v.hash, v.by),
                (hashes[i as usize], By::Period),
                "block {i}"
            );
        }
        // Another summary root: refused, not walked around.
        let mut wrong = summaries.clone();
        *wrong.last_mut().unwrap() = B256::repeat_byte(3);
        let trusted = Trusted {
            finalized: (first + 199, hashes[199]),
            block_summary_roots: &wrong,
        };
        assert!(r.verify(first + 77, &trusted).await.is_err());
        // The period record missing: walked.
        store.remove_soc(signer.address(), period_id(1, 1_700));
        let trusted = Trusted {
            finalized: (first + 199, hashes[199]),
            block_summary_roots: &summaries,
        };
        assert_eq!(r.verify(first + 77, &trusted).await.unwrap().by, By::Walk);
    }
}
